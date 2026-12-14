//! The heartbeat loop: tell the server which OS is running, and carry out
//! the restart or power off it answers with.
//!
//! The agent only ever sends to the server and reads the reply to what it
//! just sent, so the PC needs no open port. A command counts only when it is
//! signed by a paired key for this PC and for the nonce of that heartbeat.

use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use netbooty_cfg::proto::{self, Action, Command, Heartbeat};

/// How long to wait for the reply to one heartbeat.
const REPLY_WAIT: Duration = Duration::from_millis(1000);

/// Carries out a command. The real one restarts the machine; tests and
/// `--dry-run` only record it.
pub trait Executor {
    fn run(&mut self, action: Action) -> Result<()>;
}

pub struct Settings {
    pub client_id: [u8; 16],
    /// The agent's own signing seed.
    pub seed: [u8; 32],
    /// The paired server keys (current, and the next one during a rotation).
    pub keys: Vec<[u8; 32]>,
    /// Where to send heartbeats; `None` broadcasts on the LAN.
    pub server: Option<Ipv4Addr>,
    pub port: u16,
    pub target: String,
    pub os: String,
    pub hostname: String,
    pub keeps_order: bool,
    pub interval: Duration,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    /// The server did not answer (or not with anything valid).
    NoReply,
    /// The server answered with a new challenge: send again right away, so
    /// the next heartbeat counts.
    Again,
    Idle,
    Ran(Action),
}

pub struct Agent {
    s: Settings,
    sock: UdpSocket,
    to: SocketAddr,
    echo: [u8; 8],
    done: [u8; 8],
    /// Set once a command ran or the agent is stopping: every later
    /// heartbeat says so.
    going_down: bool,
}

fn nonce() -> Result<[u8; 16]> {
    let mut n = [0u8; 16];
    getrandom::fill(&mut n).map_err(|e| anyhow::anyhow!("getrandom: {e}"))?;
    Ok(n)
}

impl Agent {
    pub fn new(s: Settings) -> Result<Self> {
        let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).context("opening a UDP socket")?;
        sock.set_broadcast(true)?;
        let to = SocketAddr::from((s.server.unwrap_or(Ipv4Addr::BROADCAST), s.port));
        Ok(Self { s, sock, to, echo: [0; 8], done: [0; 8], going_down: false })
    }

    /// Send one heartbeat and return the server's verified reply, if any.
    fn beat(&mut self) -> Result<Option<Command>> {
        let nonce = nonce()?;
        let mut flags = 0;
        if self.going_down {
            flags |= proto::FLAG_SHUTTING_DOWN;
        }
        if self.s.keeps_order {
            flags |= proto::FLAG_KEEPS_ORDER;
        }
        let h = Heartbeat {
            client_id: self.s.client_id,
            nonce,
            echo: self.echo,
            flags,
            done_id: self.done,
            target: self.s.target.clone(),
            os: self.s.os.clone(),
            hostname: self.s.hostname.clone(),
            agent_key: [0; 32],
        };
        let bytes = proto::heartbeat(&self.s.seed, &h).context("building the heartbeat")?;
        self.sock.send_to(&bytes, self.to).with_context(|| format!("sending to {}", self.to))?;
        let deadline = Instant::now() + REPLY_WAIT;
        let mut buf = [0u8; 256];
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            self.sock.set_read_timeout(Some(left))?;
            match self.sock.recv_from(&mut buf) {
                // Anything that is not a valid reply to this heartbeat is
                // ignored, and the wait goes on.
                Ok((n, _)) => {
                    if let Some(c) = proto::verify_command(&buf[..n], &self.s.client_id, &nonce, &self.s.keys)
                    {
                        self.echo = c.challenge;
                        return Ok(Some(c));
                    }
                }
                Err(e)
                    if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) =>
                {
                    return Ok(None);
                }
                Err(e) => return Err(e).context("waiting for the server's reply"),
            }
        }
    }

    /// One heartbeat, and the command if the reply carries a new one.
    pub fn step(&mut self, exec: &mut dyn Executor, before: &mut dyn FnMut()) -> Result<Step> {
        let echoed = self.echo;
        let Some(c) = self.beat()? else { return Ok(Step::NoReply) };
        if c.action != Action::None && c.cmd_id != self.done {
            self.done = c.cmd_id;
            self.going_down = true;
            before();
            // Tell the server it is being carried out, so it is not handed
            // out again and the web page can say what is happening.
            let _ = self.beat();
            if let Err(e) = exec.run(c.action) {
                // It did not happen: stop saying the PC is going down.
                self.going_down = false;
                return Err(e);
            }
            return Ok(Step::Ran(c.action));
        }
        Ok(if c.challenge != echoed { Step::Again } else { Step::Idle })
    }

    /// Run until `stop` is set, then say goodbye. `before` runs just before
    /// a command is carried out.
    pub fn run(&mut self, exec: &mut dyn Executor, stop: &AtomicBool, before: &mut dyn FnMut()) {
        let mut state = String::new();
        let mut note = |new: String| {
            if new != state {
                println!("{new}");
                state = new;
            }
        };
        let mut again = false;
        while !stop.load(Ordering::Relaxed) {
            let step = self.step(exec, before);
            match &step {
                Ok(Step::NoReply) => note(format!("no answer from the server at {}", self.to)),
                Ok(Step::Again | Step::Idle) => note(format!("connected to the server at {}", self.to)),
                Ok(Step::Ran(a)) => note(format!("server asked to {}: done", a.name())),
                Err(e) => note(format!("error: {e:#}")),
            }
            // One immediate resend at most, so a confused server cannot make
            // the agent spin.
            if matches!(step, Ok(Step::Again)) && !again {
                again = true;
                continue;
            }
            again = false;
            let until = Instant::now() + self.s.interval;
            while Instant::now() < until && !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(100).min(self.s.interval));
            }
        }
        self.going_down = true;
        let _ = self.beat();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::mpsc;

    const SERVER_SEED: [u8; 32] = [7; 32];
    const CID: [u8; 16] = [1; 16];

    #[derive(Default)]
    struct Recorder(Vec<Action>);
    impl Executor for Recorder {
        fn run(&mut self, action: Action) -> Result<()> {
            self.0.push(action);
            Ok(())
        }
    }

    /// A stand-in server on loopback: answers every heartbeat with the next
    /// scripted (action, cmd_id) and reports what it received.
    fn server(
        seed: [u8; 32],
        script: Vec<(Action, [u8; 8])>,
    ) -> (u16, mpsc::Receiver<Heartbeat>, Arc<AtomicBool>) {
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        sock.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
        let port = sock.local_addr().unwrap().port();
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        std::thread::spawn(move || {
            let mut script = script.into_iter();
            let mut buf = [0u8; 512];
            while !stop2.load(Ordering::Relaxed) {
                let Ok((n, from)) = sock.recv_from(&mut buf) else { continue };
                let Some(h) = proto::parse_heartbeat(&buf[..n]) else { continue };
                let (action, cmd_id) = script.next().unwrap_or((Action::None, [0; 8]));
                let c = Command { action, cmd_id, challenge: [9; 8] };
                // Junk first: the agent must skip it and keep waiting.
                sock.send_to(b"junk", from).unwrap();
                sock.send_to(&proto::sign_command(&seed, &h.client_id, &h.nonce, &c), from).unwrap();
                tx.send(h).unwrap();
            }
        });
        (port, rx, stop)
    }

    fn agent(port: u16) -> Agent {
        Agent::new(Settings {
            client_id: CID,
            seed: [3; 32],
            keys: vec![proto::public_key(&SERVER_SEED)],
            server: Some(Ipv4Addr::LOCALHOST),
            port,
            target: "linux".into(),
            os: "Test OS".into(),
            hostname: "pc".into(),
            keeps_order: false,
            interval: Duration::from_millis(10),
        })
        .unwrap()
    }

    #[test]
    fn runs_a_command_once_and_reports_it() {
        let id = [5u8; 8];
        let script = vec![
            (Action::None, [0; 8]),
            (Action::Restart, id),
            (Action::None, [0; 8]),
            (Action::Restart, id),
        ];
        let (port, rx, stop) = server(SERVER_SEED, script);
        let mut a = agent(port);
        let mut exec = Recorder::default();
        let mut before = 0;
        // First reply brings the challenge: send again right away.
        assert_eq!(a.step(&mut exec, &mut || before += 1).unwrap(), Step::Again);
        let first = rx.recv().unwrap();
        assert_eq!((first.echo, first.flags, first.target.as_str()), ([0; 8], 0, "linux"));
        assert_eq!(first.agent_key, proto::public_key(&[3; 32]));
        // The command runs, after a heartbeat that says so.
        assert_eq!(a.step(&mut exec, &mut || before += 1).unwrap(), Step::Ran(Action::Restart));
        assert_eq!(rx.recv().unwrap().echo, [9; 8]);
        let goodbye = rx.recv().unwrap();
        assert_eq!((goodbye.done_id, goodbye.flags), (id, proto::FLAG_SHUTTING_DOWN));
        // The same command again is not run twice.
        assert_eq!(a.step(&mut exec, &mut || before += 1).unwrap(), Step::Idle);
        assert_eq!((exec.0.as_slice(), before), ([Action::Restart].as_slice(), 1));
        stop.store(true, Ordering::Relaxed);
    }

    #[test]
    fn ignores_a_server_with_another_key() {
        let (port, rx, stop) = server([8; 32], vec![(Action::PowerOff, [5; 8])]);
        let mut a = agent(port);
        let mut exec = Recorder::default();
        assert_eq!(a.step(&mut exec, &mut || {}).unwrap(), Step::NoReply);
        assert!(rx.recv().is_ok() && exec.0.is_empty());
        stop.store(true, Ordering::Relaxed);
    }

    #[test]
    fn loop_stops_and_says_goodbye() {
        let (port, rx, server_stop) = server(SERVER_SEED, Vec::new());
        let mut a = agent(port);
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let t = std::thread::spawn(move || {
            let mut exec = Recorder::default();
            a.run(&mut exec, &stop2, &mut || {});
            exec.0
        });
        assert_eq!(rx.recv().unwrap().flags, 0);
        assert_eq!(rx.recv().unwrap().flags, 0);
        stop.store(true, Ordering::Relaxed);
        assert!(t.join().unwrap().is_empty());
        let goodbye = std::iter::from_fn(|| rx.recv_timeout(Duration::from_secs(2)).ok())
            .find(|h| h.flags == proto::FLAG_SHUTTING_DOWN);
        assert!(goodbye.is_some());
        server_stop.store(true, Ordering::Relaxed);
    }
}
