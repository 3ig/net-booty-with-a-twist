//! The UDP responder.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};

use anyhow::{Context, Result};
use netbooty_cfg::proto;

use crate::store::{
    AgentStatus, Client, MAX_REQUESTS, REQUEST_TTL_SECS, Request, Store, answer_for, hex, now, unhex,
};

/// How long a challenge is handed out before a new one replaces it. The one
/// before stays valid, so a heartbeat is accepted for at most twice this.
const CHALLENGE_SECS: u64 = 60;
/// An agent's status is written at least this often while it is alive.
const AGENT_SAVE_SECS: u64 = 5;

/// Challenges handed to agents, by client ID: what they must echo for their
/// next heartbeat to count as fresh. Kept in memory only: after a restart
/// each agent gets a new one with its first reply.
#[derive(Default)]
pub struct Challenges {
    by_client: HashMap<String, Challenge>,
}

struct Challenge {
    current: [u8; 8],
    previous: Option<[u8; 8]>,
    issued: u64,
}

impl Challenges {
    /// Whether `echo` is a challenge this client was given recently.
    fn fresh(&self, id: &str, echo: &[u8; 8], now: u64) -> bool {
        self.by_client.get(id).is_some_and(|c| {
            now.saturating_sub(c.issued) < 2 * CHALLENGE_SECS
                && (c.current == *echo || c.previous == Some(*echo))
        })
    }

    /// The challenge to put in a reply.
    fn issue(&mut self, id: &str, now: u64) -> Result<[u8; 8]> {
        let new = || -> Result<[u8; 8]> {
            let mut c = [0u8; 8];
            getrandom::fill(&mut c).map_err(|e| anyhow::anyhow!("getrandom: {e}"))?;
            Ok(c)
        };
        if self.by_client.len() > 4096 {
            self.by_client.retain(|_, c| now.saturating_sub(c.issued) < 2 * CHALLENGE_SECS);
        }
        match self.by_client.get_mut(id) {
            Some(c) if now.saturating_sub(c.issued) < CHALLENGE_SECS => Ok(c.current),
            Some(c) => {
                // Only the one before stays valid, and only if it is recent.
                c.previous = (now.saturating_sub(c.issued) < 2 * CHALLENGE_SECS).then_some(c.current);
                c.current = new()?;
                c.issued = now;
                Ok(c.current)
            }
            None => {
                let current = new()?;
                self.by_client.insert(id.into(), Challenge { current, previous: None, issued: now });
                Ok(current)
            }
        }
    }
}

/// Datagrams accepted per source address per second; the rest are dropped.
const RATE_PER_SEC: u32 = 20;

struct RateLimit {
    seen: HashMap<IpAddr, (u64, u32)>,
}

impl RateLimit {
    fn allow(&mut self, ip: IpAddr, now: u64) -> bool {
        if self.seen.len() > 4096 {
            self.seen.retain(|_, (sec, _)| *sec == now);
        }
        let e = self.seen.entry(ip).or_insert((now, 0));
        if e.0 != now {
            *e = (now, 0);
        }
        e.1 += 1;
        e.1 <= RATE_PER_SEC
    }
}

/// `pairing_code` is handed to `netbooty-setup pair --discover` on request.
pub fn serve(store: &Store, bind: Ipv4Addr, port: u16, pairing_code: &str) -> Result<()> {
    let sock = UdpSocket::bind((bind, port)).with_context(|| format!("binding udp/{port}"))?;
    println!("listening on {bind}:{port}/udp");
    let mut rate = RateLimit { seen: HashMap::new() };
    let mut challenges = Challenges::default();
    let mut buf = [0u8; 1500];
    loop {
        let (n, from) = match sock.recv_from(&mut buf) {
            Ok(x) => x,
            Err(e) => {
                eprintln!("receive failed: {e}");
                continue;
            }
        };
        if !rate.allow(from.ip(), now()) {
            continue;
        }
        let data = &buf[..n];
        let result = if let Some((cid, nonce)) = proto::parse_request(data) {
            handle_request(store, &sock, from, &cid, &nonce)
        } else if let Some(h) = proto::parse_heartbeat(data) {
            handle_heartbeat(store, &sock, from, &h, &mut challenges)
        } else if data == proto::DISCOVER {
            println!("discovery request from {}", from.ip());
            sock.send_to(&proto::offer(pairing_code), from).map(|_| ()).context("sending offer")
        } else if let Some(a) = proto::parse_announce(data) {
            record_request(store, from, &a.client_id, Some(a.hostname), a.targets)
        } else {
            Ok(())
        };
        if let Err(e) = result {
            eprintln!("error handling {from}: {e:#}");
        }
    }
}

pub fn handle_request(
    store: &Store,
    sock: &UdpSocket,
    from: SocketAddr,
    cid: &[u8; 16],
    nonce: &[u8; 16],
) -> Result<()> {
    let id = hex(cid);
    let state = store.state()?;
    let Some(client) = state.clients.get(&id) else {
        return record_request(store, from, cid, None, Vec::new());
    };
    let now = now();
    let mut status = store.status()?;
    let entry = status.clients.entry(id).or_default();
    let (answer, served) = answer_for(client, Some(entry), now);
    let seed = store.signing_seed()?;
    let reply = match proto::sign_reply(&seed, cid, nonce, answer.as_deref()) {
        Some(r) => r,
        None => {
            eprintln!("{}: invalid target {:?} in state; answering no preference", client.name, answer);
            proto::sign_reply(&seed, cid, nonce, None).context("signing")?
        }
    };
    sock.send_to(&reply, from).with_context(|| format!("replying to {from}"))?;
    println!("answered {} ({}): {}", client.name, from.ip(), answer.as_deref().unwrap_or("no preference"));

    entry.last_seen = now;
    entry.from = from.ip().to_string();
    entry.last_answer = answer.unwrap_or_default();
    if let Some(s) = served {
        entry.once_served = Some(s);
    }
    store.save_status(&status)
}

/// The command to hand `client`'s agent, if one is waiting: not expired and
/// not the one the agent already carried out.
fn pending_command(client: &Client, done: &str, now: u64) -> Option<(proto::Action, [u8; 8])> {
    let c = client.command.as_ref()?;
    if now >= c.expires || c.id == done {
        return None;
    }
    Some((proto::Action::from_name(&c.action)?, unhex::<8>(&c.id)?))
}

/// An agent's heartbeat: record what it reports and answer with a signed
/// command (usually "none") and the challenge for its next heartbeat.
///
/// What is recorded, and whether a command goes out, depends on two checks.
/// *Fresh*: it echoes a challenge this server issued recently, so it is not
/// a recording of an older heartbeat. *Trusted*: it is signed by a key the
/// web part pinned for this PC. An agent that fails either still gets a
/// reply, which is how it learns the challenge.
pub fn handle_heartbeat(
    store: &Store,
    sock: &UdpSocket,
    from: SocketAddr,
    h: &proto::Heartbeat,
    challenges: &mut Challenges,
) -> Result<()> {
    let id = hex(&h.client_id);
    let state = store.state()?;
    let Some(client) = state.clients.get(&id) else {
        let targets = if h.target.is_empty() { Vec::new() } else { vec![h.target.clone()] };
        let host = (!h.hostname.is_empty()).then(|| h.hostname.clone());
        return record_request(store, from, &h.client_id, host, targets);
    };
    let now = now();
    let fresh = challenges.fresh(&id, &h.echo, now);
    let challenge = challenges.issue(&id, now)?;
    let key = hex(&h.agent_key);
    let trusted = client.agent_keys.iter().any(|k| k.eq_ignore_ascii_case(&key));

    let mut command = proto::Command { action: proto::Action::None, cmd_id: [0; 8], challenge };
    if fresh {
        let mut status = store.status()?;
        let entry = status.clients.entry(id).or_default();
        let old = entry.agent.clone().unwrap_or_default();
        // What was carried out belongs to the PC, not to one agent: after a
        // restart the agent of whichever OS came up (another key, nothing
        // remembered) must not be handed the same command again. Only a
        // trusted agent can report one done; nobody can take that back.
        let done = match (trusted, h.done_id) {
            (true, d) if d != [0; 8] => hex(&d),
            _ => old.done.clone(),
        };
        let new = AgentStatus {
            seen: now,
            from: from.ip().to_string(),
            key,
            trusted,
            target: h.target.clone(),
            os: h.os.clone(),
            hostname: h.hostname.clone(),
            shutting_down: h.flags & proto::FLAG_SHUTTING_DOWN != 0,
            keeps_order: h.flags & proto::FLAG_KEEPS_ORDER != 0,
            done,
        };
        if trusted && let Some((action, cmd_id)) = pending_command(client, &new.done, now) {
            command.action = action;
            command.cmd_id = cmd_id;
            println!("telling {} ({}) to {}", client.name, from.ip(), action.name());
        }
        let changed = AgentStatus { seen: old.seen, ..new.clone() } != old;
        if changed || now.saturating_sub(old.seen) >= AGENT_SAVE_SECS {
            if changed && (old.key != new.key || old.target != new.target || !old.trusted && new.trusted) {
                println!(
                    "agent of {} ({}): {}{}",
                    client.name,
                    from.ip(),
                    if new.os.is_empty() { "running" } else { &new.os },
                    if trusted { "" } else { " (key not accepted yet)" }
                );
            }
            entry.agent = Some(new);
            store.save_status(&status)?;
        }
    }
    let reply = proto::sign_command(&store.signing_seed()?, &h.client_id, &h.nonce, &command);
    sock.send_to(&reply, from).with_context(|| format!("replying to {from}"))?;
    Ok(())
}

/// Remember an unknown PC so it can be approved (unless dismissed).
pub fn record_request(
    store: &Store,
    from: SocketAddr,
    cid: &[u8; 16],
    hostname: Option<String>,
    targets: Vec<String>,
) -> Result<()> {
    let id = hex(cid);
    let state = store.state()?;
    if state.clients.contains_key(&id) || state.dismissed.contains(&id) {
        return Ok(());
    }
    let now = now();
    let mut reqs = store.requests()?;
    // Drop expired ones and those approved or dismissed meanwhile.
    reqs.requests.retain(|k, r| {
        now.saturating_sub(r.last_seen) < REQUEST_TTL_SECS
            && !state.clients.contains_key(k)
            && !state.dismissed.contains(k)
    });
    let is_new = !reqs.requests.contains_key(&id);
    if is_new && reqs.requests.len() >= MAX_REQUESTS {
        let oldest = reqs.requests.iter().min_by_key(|(_, r)| r.last_seen).map(|(k, _)| k.clone());
        if let Some(k) = oldest {
            reqs.requests.remove(&k);
        }
    }
    let r =
        reqs.requests.entry(id.clone()).or_insert_with(|| Request { first_seen: now, ..Request::default() });
    r.last_seen = now;
    r.from = from.ip().to_string();
    if hostname.is_some() {
        r.hostname = hostname;
    }
    if !targets.is_empty() {
        r.targets = targets;
    }
    if is_new {
        println!("pairing request from {} (client {id})", from.ip());
    }
    store.save_requests(&reqs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Command, Once, State};
    use netbooty_cfg::pairing::Pairing;

    fn setup() -> (Store, UdpSocket, UdpSocket) {
        let dir = std::env::temp_dir().join(format!(
            "nbs-serve-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::new(&dir);
        store.write_seed("current", &[4; 32]).unwrap();
        let server = UdpSocket::bind("127.0.0.1:0").unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        client.set_read_timeout(Some(std::time::Duration::from_secs(2))).unwrap();
        (store, server, client)
    }

    #[test]
    fn approved_pc_gets_signed_answer_and_once_is_consumed() {
        let (store, server, client) = setup();
        let cid = [7u8; 16];
        let mut st = State::default();
        st.clients.insert(
            hex(&cid),
            Client {
                name: "pc".into(),
                targets: vec!["windows".into(), "linux".into()],
                choice: Some("linux".into()),
                once: Some(Once { id: "x".into(), target: "windows".into() }),
                ..Client::default()
            },
        );
        store.save_state(&st).unwrap();
        let keys = store.public_keys().unwrap();

        let from = client.local_addr().unwrap();
        handle_request(&store, &server, from, &cid, &[1; 16]).unwrap();
        let mut buf = [0u8; 128];
        let n = client.recv(&mut buf).unwrap();
        assert_eq!(
            proto::verify(&buf[..n], &cid, &[[1; 16]], &keys),
            Some(proto::Reply::Target("windows".into()))
        );
        let status = store.status().unwrap();
        let s = &status.clients[&hex(&cid)];
        assert_eq!(s.last_answer, "windows");
        assert_eq!(s.once_served.as_ref().unwrap().id, "x");
        // A newly approved PC is told to boot what it booted last.
        st.clients.insert(hex(&cid), Client::new("pc".into(), vec!["windows".into()]));
        store.save_state(&st).unwrap();
        handle_request(&store, &server, from, &cid, &[2; 16]).unwrap();
        let n = client.recv(&mut buf).unwrap();
        assert_eq!(proto::verify(&buf[..n], &cid, &[[2; 16]], &keys), Some(proto::Reply::LastBooted));
        // A pairing code from this store verifies too.
        let code = store.publish(47000, None, false).unwrap().pairing_code;
        assert_eq!(Pairing::decode(&code).unwrap().keys, keys);
        let _ = std::fs::remove_dir_all(&store.data);
    }

    #[test]
    fn unknown_pc_becomes_pairing_request_without_answer() {
        let (store, server, client) = setup();
        let cid = [9u8; 16];
        let from = client.local_addr().unwrap();
        handle_request(&store, &server, from, &cid, &[1; 16]).unwrap();
        client.set_read_timeout(Some(std::time::Duration::from_millis(200))).unwrap();
        assert!(client.recv(&mut [0u8; 128]).is_err(), "unknown PCs get no answer");
        let reqs = store.requests().unwrap();
        assert!(reqs.requests.contains_key(&hex(&cid)));
        // Announce adds hostname and targets.
        record_request(&store, from, &cid, Some("zaqbox".into()), vec!["windows".into()]).unwrap();
        let r = &store.requests().unwrap().requests[&hex(&cid)];
        assert_eq!(r.hostname.as_deref(), Some("zaqbox"));
        assert_eq!(r.targets, ["windows"]);
        // Dismissed PCs are not recorded again.
        let mut st = State::default();
        st.dismissed.push(hex(&[8u8; 16]));
        store.save_state(&st).unwrap();
        record_request(&store, from, &[8u8; 16], None, Vec::new()).unwrap();
        assert!(!store.requests().unwrap().requests.contains_key(&hex(&[8u8; 16])));
        let _ = std::fs::remove_dir_all(&store.data);
    }

    /// Send one heartbeat as the agent with `seed` and return the verified reply.
    fn beat(
        store: &Store,
        server: &UdpSocket,
        client: &UdpSocket,
        ch: &mut Challenges,
        seed: &[u8; 32],
        h: &proto::Heartbeat,
    ) -> Option<proto::Command> {
        let bytes = proto::heartbeat(seed, h).unwrap();
        let parsed = proto::parse_heartbeat(&bytes).unwrap();
        handle_heartbeat(store, server, client.local_addr().unwrap(), &parsed, ch).unwrap();
        let mut buf = [0u8; 128];
        let n = client.recv(&mut buf).ok()?;
        proto::verify_command(&buf[..n], &h.client_id, &h.nonce, &store.public_keys().unwrap())
    }

    #[test]
    fn agent_heartbeat_gets_a_command_once() {
        let (store, server, client) = setup();
        let cid = [6u8; 16];
        let id = hex(&cid);
        let seed = [3u8; 32];
        let key = hex(&proto::public_key(&seed));
        let mut st = State::default();
        st.clients.insert(id.clone(), Client::new("pc".into(), vec!["linux".into()]));
        st.clients.get_mut(&id).unwrap().command =
            Some(Command { id: "0102030405060708".into(), action: "restart".into(), expires: now() + 60 });
        store.save_state(&st).unwrap();
        let mut ch = Challenges::default();
        let mut h = proto::Heartbeat {
            client_id: cid,
            nonce: [1; 16],
            echo: [0; 8],
            flags: 0,
            done_id: [0; 8],
            target: "linux".into(),
            os: "Linux".into(),
            hostname: "pc".into(),
            agent_key: [0; 32],
        };

        // First contact: no echo yet, so nothing is recorded; the reply
        // carries the challenge.
        let r = beat(&store, &server, &client, &mut ch, &seed, &h).unwrap();
        assert_eq!(r.action, proto::Action::None);
        assert!(!store.status().unwrap().clients.contains_key(&id));

        // Fresh but the key is not pinned: recorded as untrusted, no command.
        h.echo = r.challenge;
        h.nonce = [2; 16];
        let r = beat(&store, &server, &client, &mut ch, &seed, &h).unwrap();
        assert_eq!(r.action, proto::Action::None);
        let a = store.status().unwrap().clients[&id].agent.clone().unwrap();
        assert_eq!((a.key.as_str(), a.trusted, a.target.as_str()), (key.as_str(), false, "linux"));

        // The web part pins the key: now the command goes out.
        st.clients.get_mut(&id).unwrap().agent_keys.push(key.clone());
        store.save_state(&st).unwrap();
        h.nonce = [3; 16];
        let r = beat(&store, &server, &client, &mut ch, &seed, &h).unwrap();
        assert_eq!((r.action, r.cmd_id), (proto::Action::Restart, [1, 2, 3, 4, 5, 6, 7, 8]));

        // Another agent key for the same PC gets nothing and cannot mark it done.
        let mut other = h.clone();
        other.nonce = [4; 16];
        other.done_id = r.cmd_id;
        let r2 = beat(&store, &server, &client, &mut ch, &[5; 32], &other).unwrap();
        assert_eq!(r2.action, proto::Action::None);
        assert_eq!(store.status().unwrap().clients[&id].agent.as_ref().unwrap().done, "");
        // ...so the command is still there for the trusted one.
        h.nonce = [14; 16];
        assert_eq!(
            beat(&store, &server, &client, &mut ch, &seed, &h).unwrap().action,
            proto::Action::Restart
        );

        // The agent reports it done (and that it is going down): not sent again.
        h.nonce = [5; 16];
        h.done_id = r.cmd_id;
        h.flags = proto::FLAG_SHUTTING_DOWN;
        let r = beat(&store, &server, &client, &mut ch, &seed, &h).unwrap();
        assert_eq!(r.action, proto::Action::None);
        let a = store.status().unwrap().clients[&id].agent.clone().unwrap();
        assert!(a.shutting_down && a.trusted);
        assert_eq!(a.done, "0102030405060708");
        // Still not after the agent restarts and has forgotten it.
        h.nonce = [6; 16];
        h.done_id = [0; 8];
        h.flags = 0;
        assert_eq!(beat(&store, &server, &client, &mut ch, &seed, &h).unwrap().action, proto::Action::None);

        // The PC restarted into its other OS, whose agent (another trusted
        // key) knows nothing of the command: it is not handed out again.
        let seed2 = [11u8; 32];
        st.clients.get_mut(&id).unwrap().agent_keys.push(hex(&proto::public_key(&seed2)));
        store.save_state(&st).unwrap();
        let mut second = h.clone();
        second.nonce = [7; 16];
        second.target = "windows".into();
        assert_eq!(
            beat(&store, &server, &client, &mut ch, &seed2, &second).unwrap().action,
            proto::Action::None
        );
        let a = store.status().unwrap().clients[&id].agent.clone().unwrap();
        assert_eq!((a.target.as_str(), a.done.as_str()), ("windows", "0102030405060708"));
        // Nor after an untrusted agent spoke in between.
        second.nonce = [8; 16];
        beat(&store, &server, &client, &mut ch, &[5; 32], &second).unwrap();
        h.nonce = [9; 16];
        assert_eq!(beat(&store, &server, &client, &mut ch, &seed, &h).unwrap().action, proto::Action::None);

        // A stale echo (a replayed heartbeat) changes nothing.
        let before = store.status().unwrap();
        let mut replay = h.clone();
        replay.echo = [9; 8];
        replay.os = "Other".into();
        beat(&store, &server, &client, &mut ch, &seed, &replay).unwrap();
        assert_eq!(store.status().unwrap(), before);
        let _ = std::fs::remove_dir_all(&store.data);
    }

    #[test]
    fn expired_commands_and_unknown_agents() {
        let c = |expires| Client {
            command: Some(Command { id: "00000000000000aa".into(), action: "poweroff".into(), expires }),
            ..Client::default()
        };
        assert_eq!(pending_command(&c(100), "", 99).map(|x| x.0), Some(proto::Action::PowerOff));
        assert_eq!(pending_command(&c(100), "", 100), None);
        assert_eq!(pending_command(&c(100), "00000000000000aa", 50), None);
        let bad = Client {
            command: Some(Command { id: "zz".into(), action: "format".into(), expires: 100 }),
            ..Client::default()
        };
        assert_eq!(pending_command(&bad, "", 50), None);

        // An agent of an unapproved PC becomes a pairing request and gets no reply.
        let (store, server, client) = setup();
        let h = proto::Heartbeat {
            client_id: [2; 16],
            nonce: [1; 16],
            echo: [0; 8],
            flags: 0,
            done_id: [0; 8],
            target: String::new(),
            os: "Windows 11".into(),
            hostname: "nas".into(),
            agent_key: [0; 32],
        };
        client.set_read_timeout(Some(std::time::Duration::from_millis(200))).unwrap();
        assert!(beat(&store, &server, &client, &mut Challenges::default(), &[1; 32], &h).is_none());
        let r = &store.requests().unwrap().requests[&hex(&[2u8; 16])];
        assert_eq!(r.hostname.as_deref(), Some("nas"));
        let _ = std::fs::remove_dir_all(&store.data);
    }

    #[test]
    fn challenges_rotate() {
        let mut ch = Challenges::default();
        let a = ch.issue("pc", 1000).unwrap();
        assert_eq!(ch.issue("pc", 1030).unwrap(), a);
        assert!(ch.fresh("pc", &a, 1030) && !ch.fresh("pc", &[0; 8], 1030) && !ch.fresh("other", &a, 1030));
        let b = ch.issue("pc", 1070).unwrap();
        assert_ne!(a, b);
        // The one before is still accepted, but not for ever.
        assert!(ch.fresh("pc", &a, 1075) && ch.fresh("pc", &b, 1075));
        assert!(!ch.fresh("pc", &b, 1070 + 2 * CHALLENGE_SECS));
        let c = ch.issue("pc", 1140).unwrap();
        assert!(!ch.fresh("pc", &a, 1141) && ch.fresh("pc", &b, 1141) && ch.fresh("pc", &c, 1141));
    }

    #[test]
    fn rate_limit() {
        let mut r = RateLimit { seen: HashMap::new() };
        let ip: IpAddr = "10.0.0.1".parse().unwrap();
        assert!((0..RATE_PER_SEC).all(|_| r.allow(ip, 5)));
        assert!(!r.allow(ip, 5));
        assert!(r.allow(ip, 6));
    }
}
