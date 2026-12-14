//! Power status by ICMP ping, and Wake-on-LAN.
//!
//! Each PC is pinged where its agent or boot app last talked from (or at
//! the address entered for it). What it is running comes from its agent
//! when it has one; otherwise it is inferred: the server's answer at its
//! last boot (if it asked during this power-on), plus a TTL hint (Windows
//! answers with 128, Linux with 64).
//!
//! Needs host networking (to reach the LAN with broadcasts and read the
//! host's ARP table). Pings go out over a raw ICMP socket, opened before
//! the server gives up root; without one an unprivileged ICMP socket is
//! tried, which needs the host's `net.ipv4.ping_group_range` to allow it.

use std::collections::HashMap;
use std::io::{self, Read};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Serialize;
use socket2::{Domain, Protocol, Socket, Type};

use crate::edit::{Changes, Error, Res, bad, normalize_mac};
use crate::store::{AgentStatus, Client, ClientStatus, Command};

pub const MISSES_FOR_OFF: u32 = 2;
pub const WAKE_WINDOW_SECS: u64 = 180;
/// An agent sends a heartbeat every few seconds and the responder records
/// one at least every 5 s: older than this, the agent is gone.
pub const AGENT_FRESH_SECS: u64 = 15;
/// After an agent says it is restarting or powering off, how long that is
/// shown before falling back to what ping says.
pub const GOING_DOWN_SECS: u64 = 120;
/// The same when the agent stopped without a command from here.
pub const AGENT_STOP_SECS: u64 = 30;
/// An agent key nobody accepted is offered on the page this long.
const NEW_KEY_SECS: u64 = 3600;
pub const WOL_PORT: u16 = 9;

// --- ping ----------------------------------------------------------------

fn checksum(data: &[u8]) -> u16 {
    let mut total: u32 =
        data.chunks(2).map(|c| u32::from(u16::from_be_bytes([c[0], c.get(1).copied().unwrap_or(0)]))).sum();
    while total >> 16 != 0 {
        total = (total & 0xFFFF) + (total >> 16);
    }
    !(total as u16)
}

pub fn echo_request(ident: u16, seq: u16) -> Vec<u8> {
    let mut p = vec![8, 0, 0, 0];
    p.extend_from_slice(&ident.to_be_bytes());
    p.extend_from_slice(&seq.to_be_bytes());
    p.extend_from_slice(b"netbooty");
    let sum = checksum(&p);
    p[2..4].copy_from_slice(&sum.to_be_bytes());
    p
}

/// TTL of a received packet if it is the echo reply from `ip` to our
/// request, else `None`. A raw socket delivers the IP header too; an
/// unprivileged ICMP socket on Linux does not (the TTL is then 0, unknown)
/// and rewrites the identifier, so `ident` is only checked when given.
pub fn parse_reply(packet: &[u8], ip: Ipv4Addr, ident: Option<u16>, seq: u16) -> Option<u8> {
    let (ttl, icmp) = if packet.first().is_some_and(|b| b >> 4 == 4) && packet.len() >= 28 {
        let ihl = usize::from(packet[0] & 0x0F) * 4;
        if packet[12..16] != ip.octets() {
            return None;
        }
        (packet[8], packet.get(ihl..ihl + 8)?)
    } else {
        (0, packet.get(..8)?)
    };
    let rid = u16::from_be_bytes([icmp[4], icmp[5]]);
    let rseq = u16::from_be_bytes([icmp[6], icmp[7]]);
    (icmp[0] == 0 && rseq == seq && ident.is_none_or(|i| i == rid)).then_some(ttl)
}

/// Pings over one ICMP socket. A raw socket sees every ICMP packet, so
/// replies are matched by identifier, sequence number and source.
pub struct Pinger {
    sock: Socket,
    raw: bool,
    ident: u16,
    seq: Mutex<u16>,
}

impl Pinger {
    /// A raw socket (needs root or CAP_NET_RAW), else an unprivileged one.
    pub fn open() -> io::Result<Self> {
        let (sock, raw) = match Socket::new(Domain::IPV4, Type::RAW, Some(Protocol::ICMPV4)) {
            Ok(s) => (s, true),
            Err(_) => (Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::ICMPV4))?, false),
        };
        let mut id = [0u8; 2];
        getrandom::fill(&mut id).map_err(|e| io::Error::other(e.to_string()))?;
        Ok(Self { sock, raw, ident: u16::from_be_bytes(id) | 1, seq: Mutex::new(0) })
    }

    /// One echo request: the reply's TTL, or `None` without a reply.
    pub fn ping(&self, ip: Ipv4Addr, timeout: Duration) -> io::Result<Option<u8>> {
        let mut seq = self.seq.lock().unwrap_or_else(|e| e.into_inner());
        *seq = seq.wrapping_add(1);
        self.sock
            .send_to(&echo_request(self.ident, *seq), &SocketAddr::V4(SocketAddrV4::new(ip, 0)).into())?;
        let deadline = Instant::now() + timeout;
        let mut buf = [0u8; 1500];
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            self.sock.set_read_timeout(Some(left))?;
            let n = match (&self.sock).read(&mut buf) {
                Ok(n) => n,
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                    return Ok(None);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            if let Some(ttl) = parse_reply(&buf[..n], ip, self.raw.then_some(self.ident), *seq) {
                return Ok(Some(ttl));
            }
        }
    }
}

// --- ARP and Wake-on-LAN ---------------------------------------------------

const ARP_TABLE: &str = "/proc/net/arp";

/// Complete entries of the host's ARP table: (address, MAC).
fn arp_entries(path: &str) -> Vec<(String, String)> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    text.lines()
        .skip(1)
        .filter_map(|line| {
            let f: Vec<&str> = line.split_whitespace().collect();
            let flags = u32::from_str_radix(f.get(2)?.trim_start_matches("0x"), 16).ok()?;
            let mac = f.get(3)?.to_ascii_lowercase();
            (flags & 0x2 != 0 && mac != "00:00:00:00:00:00").then(|| (f[0].to_string(), mac))
        })
        .collect()
}

/// The host's ARP entry for `ip`, if complete.
pub fn arp_mac_in(path: &str, ip: &str) -> Option<String> {
    arp_entries(path).into_iter().find(|(i, _)| i == ip).map(|(_, m)| m)
}

/// The address the host's ARP table has for `mac`, if any.
pub fn arp_ip_in(path: &str, mac: &str) -> Option<String> {
    arp_entries(path).into_iter().find(|(_, m)| m == mac).map(|(i, _)| i)
}

pub fn magic_packet(mac: &str) -> Res<Vec<u8>> {
    let digits = normalize_mac(mac)?.replace(':', "");
    let bytes: Vec<u8> = (0..6).map(|i| u8::from_str_radix(&digits[i * 2..i * 2 + 2], 16).unwrap()).collect();
    let mut p = vec![0xFF; 6];
    for _ in 0..16 {
        p.extend_from_slice(&bytes);
    }
    Ok(p)
}

pub fn send_wol(mac: &str, addr: SocketAddr) -> Res<()> {
    let packet = magic_packet(mac)?;
    let send = || -> io::Result<()> {
        let s = UdpSocket::bind("0.0.0.0:0")?;
        s.set_broadcast(true)?;
        for _ in 0..3 {
            s.send_to(&packet, addr)?;
        }
        Ok(())
    };
    send().or_else(|e| bad(format!("could not send the wake-up packet: {e}")))
}

pub fn os_hint(ttl: Option<u8>) -> Option<&'static str> {
    match ttl {
        Some(1..=64) => Some("Linux"),
        Some(65..=128) => Some("Windows"),
        _ => None,
    }
}

// --- views -----------------------------------------------------------------

/// One approved PC: its entry in `state.json` joined with what the
/// responder recorded for it in `status.json`.
#[derive(Clone, Debug, Default)]
pub struct Pc {
    pub id: String,
    pub name: String,
    pub targets: Vec<String>,
    pub choice: Option<String>,
    /// The one-time choice, while the PC has not used it.
    pub once: Option<String>,
    pub last_seen: Option<u64>,
    pub from: Option<String>,
    pub last_answer: Option<String>,
    pub mac: Option<String>,
    pub ip: Option<String>,
    pub agent_keys: Vec<String>,
    pub agent: Option<AgentStatus>,
    pub command: Option<Command>,
}

impl Pc {
    pub fn new(id: &str, c: &Client, st: Option<&ClientStatus>) -> Self {
        let served = st.and_then(|s| s.once_served.as_ref());
        let once = c.once.as_ref().filter(|o| served.is_none_or(|s| s.id != o.id));
        Self {
            id: id.into(),
            name: c.name.clone(),
            targets: c.targets.clone(),
            choice: c.choice.clone(),
            once: once.map(|o| o.target.clone()),
            // An agent's heartbeat alone leaves these empty.
            last_seen: st.map(|s| s.last_seen).filter(|t| *t > 0),
            from: st.map(|s| s.from.clone()).filter(|f| !f.is_empty()),
            last_answer: st.filter(|s| s.last_seen > 0).map(|s| s.last_answer.clone()),
            mac: c.mac.clone(),
            ip: c.ip.clone(),
            agent_keys: c.agent_keys.clone(),
            agent: st.and_then(|s| s.agent.clone()),
            command: c.command.clone(),
        }
    }
}

/// What a PC's agent last reported, for the API.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct AgentView {
    pub seen: Option<u64>,
    pub online: bool,
    pub os: Option<String>,
    pub target: Option<String>,
    pub hostname: Option<String>,
    pub shutting_down: bool,
    pub keeps_order: bool,
    /// A key the PC's owner has not accepted: another OS's agent, a
    /// reinstalled one, or something pretending to be this PC.
    pub new_key: Option<String>,
    pub keys: usize,
}

impl AgentView {
    /// Connected and staying up: restart and power off work.
    pub fn usable(&self) -> bool {
        self.online && !self.shutting_down
    }
}

/// `None` for a PC without an agent.
pub fn agent_view(pc: &Pc, now: u64) -> Option<AgentView> {
    if pc.agent.is_none() && pc.agent_keys.is_empty() {
        return None;
    }
    let a = pc.agent.clone().unwrap_or_default();
    let text = |s: &str| (!s.is_empty()).then(|| s.to_string());
    let trusted = pc.agent_keys.contains(&a.key);
    let age = now.saturating_sub(a.seen);
    Some(AgentView {
        seen: (a.seen > 0).then_some(a.seen),
        online: trusted && a.seen > 0 && age < AGENT_FRESH_SECS,
        os: text(&a.os),
        target: text(&a.target),
        hostname: text(&a.hostname),
        shutting_down: trusted && a.shutting_down,
        keeps_order: a.keeps_order,
        new_key: (!a.key.is_empty() && !trusted && age < NEW_KEY_SECS).then(|| a.key.clone()),
        keys: pc.agent_keys.len(),
    })
}

#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
pub struct PowerView {
    /// unknown / on / off / waking / restarting / stopping / unavailable
    pub state: String,
    pub since: Option<u64>,
    pub ttl: Option<u8>,
    pub os_hint: Option<&'static str>,
    /// Target it runs: reported by its agent, else what it was told at
    /// boot ("" = it booted its own default). `None`: not known.
    pub running: Option<String>,
    pub asked_at: Option<u64>,
    pub wake_failed: bool,
    pub os: Option<String>,
    /// `running` comes from the PC's agent, not from a guess.
    pub reported: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// One line of text for API users; the page renders the fields itself.
    pub summary: String,
}

#[derive(Clone, Debug)]
struct Power {
    state: &'static str, // unknown / on / off
    since: Option<u64>,
    ttl: Option<u8>,
    misses: u32,
    last_reply: u64,
    /// Last reply before the PC was last seen off: an answer the server
    /// gave after this belongs to the current power-on.
    down_after: u64,
    wake_at: Option<u64>,
}

impl Default for Power {
    fn default() -> Self {
        Self {
            state: "unknown",
            since: None,
            ttl: None,
            misses: 0,
            last_reply: 0,
            down_after: 0,
            wake_at: None,
        }
    }
}

type PingFn = Box<dyn Fn(&str) -> io::Result<Option<u8>> + Send + Sync>;
type LookupFn = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;

pub struct Monitor {
    pub pinger: PingFn,
    /// MAC address for an IP address, and the reverse, from the host's ARP table.
    pub arp: LookupFn,
    pub arp_ip: LookupFn,
    pub wol_addr: SocketAddr,
    pub clock: Box<dyn Fn() -> u64 + Send + Sync>,
    error: Mutex<Option<String>>,
    power: Mutex<HashMap<String, Power>>,
}

impl Monitor {
    pub fn new(pinger: Option<Pinger>) -> Self {
        let pinger: PingFn = match pinger {
            Some(p) => Box::new(move |ip| match ip.parse() {
                Ok(ip) => p.ping(ip, Duration::from_secs(1)),
                Err(_) => Ok(None),
            }),
            None => Box::new(|_| Err(io::Error::new(io::ErrorKind::PermissionDenied, "no ICMP socket"))),
        };
        Self {
            pinger,
            arp: Box::new(|ip| arp_mac_in(ARP_TABLE, ip)),
            arp_ip: Box::new(|mac| arp_ip_in(ARP_TABLE, mac)),
            wol_addr: SocketAddr::from((Ipv4Addr::BROADCAST, WOL_PORT)),
            clock: Box::new(crate::store::now),
            error: Mutex::new(None),
            power: Mutex::new(HashMap::new()),
        }
    }

    pub fn now(&self) -> u64 {
        (self.clock)()
    }

    fn power(&self) -> std::sync::MutexGuard<'_, HashMap<String, Power>> {
        self.power.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Where to ping a PC: where its agent or boot app last talked from,
    /// else the address entered for it, else the host's ARP entry for its MAC.
    fn address(&self, c: &Client, st: Option<&ClientStatus>) -> Option<String> {
        let agent = st.and_then(|s| s.agent.as_ref()).filter(|a| !a.from.is_empty());
        let asked = st.filter(|s| !s.from.is_empty());
        if let Some(a) = agent
            && a.seen >= asked.map_or(0, |s| s.last_seen)
        {
            return Some(a.from.clone());
        }
        asked
            .map(|s| s.from.clone())
            .or_else(|| agent.map(|a| a.from.clone()))
            .or_else(|| c.ip.clone())
            .or_else(|| c.mac.as_deref().and_then(|m| (self.arp_ip)(m)))
    }

    /// Pin the key of the first agent seen for a PC. Later keys (another
    /// OS on the same PC, a reinstall) are accepted on the web page.
    pub fn trust_first_agents(&self, ch: &Changes) -> Res<()> {
        let status = ch.store.status()?;
        let now = self.now();
        for (cid, c) in &ch.store.state()?.clients {
            let Some(a) = status.clients.get(cid).and_then(|s| s.agent.as_ref()) else {
                continue;
            };
            // Only one that is connected now: not what an agent that has
            // since been removed or forgotten left in the status file.
            if c.agent_keys.is_empty() && !a.key.is_empty() && now.saturating_sub(a.seen) < AGENT_FRESH_SECS {
                ch.trust_agent(cid, &a.key, true)?;
                eprintln!("trusting the first agent of {}", c.name);
            }
        }
        Ok(())
    }

    /// Ping every PC once.
    pub fn poll(&self, ch: &Changes) -> Res<()> {
        self.trust_first_agents(ch)?;
        let clients = ch.store.state()?.clients;
        let status = ch.store.status()?;
        for (cid, c) in &clients {
            let st = status.clients.get(cid);
            let Some(ip) = self.address(c, st) else {
                continue;
            };
            let ttl = match (self.pinger)(&ip) {
                Ok(ttl) => ttl,
                Err(e) => {
                    let mut error = self.error.lock().unwrap_or_else(|e| e.into_inner());
                    if error.is_none() {
                        let text = format!(
                            "ping not permitted ({e}); start the server as root (as in the container), or allow \
                             it with net.ipv4.ping_group_range"
                        );
                        eprintln!("power monitor: {text}");
                        *error = Some(text);
                    }
                    return Ok(());
                }
            };
            *self.error.lock().unwrap_or_else(|e| e.into_inner()) = None;
            self.record(cid, ttl);
            if ttl.is_some()
                && c.mac.is_none()
                && let Some(mac) = (self.arp)(&ip)
            {
                ch.set_mac(cid, Some(&mac), true)?;
            }
            // A PC added by MAC only: keep the address found for it, since
            // the ARP entry goes away while the PC is off.
            let talked = st.is_some_and(|s| !s.from.is_empty());
            if ttl.is_some() && c.ip.is_none() && !talked {
                ch.set_ip(cid, Some(&ip), true)?;
            }
        }
        self.power().retain(|cid, _| clients.contains_key(cid));
        Ok(())
    }

    fn record(&self, cid: &str, ttl: Option<u8>) {
        let now = self.now();
        let mut power = self.power();
        let p = power.entry(cid.into()).or_default();
        if ttl.is_some() {
            if p.state != "on" {
                p.state = "on";
                p.since = Some(now);
            }
            p.misses = 0;
            p.ttl = ttl;
            p.last_reply = now;
            p.wake_at = None;
        } else {
            p.misses += 1;
            if p.misses >= MISSES_FOR_OFF && p.state != "off" {
                p.state = "off";
                p.since = Some(now);
                p.down_after = p.last_reply;
            }
        }
    }

    /// Power view of one PC.
    pub fn snapshot(&self, pc: &Pc) -> PowerView {
        let now = self.now();
        let agent = agent_view(pc, now);
        let (known, p) = {
            let power = self.power();
            (power.contains_key(&pc.id), power.get(&pc.id).cloned().unwrap_or_default())
        };
        let mut out = PowerView {
            state: p.state.into(),
            since: p.since,
            ttl: p.ttl,
            os_hint: os_hint(p.ttl),
            ..PowerView::default()
        };
        if let Some(a) = agent.as_ref().filter(|a| a.usable()) {
            // The agent's word beats ping (Windows does not answer ping by default).
            if p.state != "on" {
                out.since = a.seen;
            }
            out.state = "on".into();
            out.running = a.target.clone();
            out.os = a.os.clone();
            out.reported = true;
        } else if let Some(going) = going_down(pc, agent.as_ref(), p.state, now) {
            out.state = going.into();
            out.since = agent.and_then(|a| a.seen);
        } else {
            let error = self.error.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if error.is_some() {
                out.state = "unavailable".into();
                out.error = error;
            } else if !known && p.wake_at.is_none() {
                out.state = "unknown".into();
            } else if p.state == "on"
                && let Some(seen) = pc.last_seen.filter(|s| *s > p.down_after)
            {
                // "" = no preference: the PC booted its own default.
                out.running = Some(pc.last_answer.clone().unwrap_or_default());
                out.asked_at = Some(seen);
            }
            if let Some(wake_at) = p.wake_at
                && p.state != "on"
            {
                if now.saturating_sub(wake_at) < WAKE_WINDOW_SECS {
                    out.state = "waking".into();
                    out.since = Some(wake_at);
                } else {
                    out.wake_failed = true;
                }
            }
        }
        out.summary = summary(&out, pc, now);
        out
    }

    /// Boot `target` once (`None`: its usual choice) and send the magic packet.
    pub fn wake(&self, ch: &Changes, cid: &str, target: Option<&str>) -> Res<()> {
        let state = ch.store.state()?;
        let Some(c) = state.clients.get(cid) else {
            return bad("no such PC");
        };
        let Some(mac) = &c.mac else {
            return Err(Error::Unsupported(format!(
                "no MAC address known for {}: enter it, or let the server see the PC switched on once",
                c.name
            )));
        };
        if let Some(t) = target {
            ch.set_once(cid, Some(t))?;
        }
        send_wol(mac, self.wol_addr)?;
        self.power().entry(cid.into()).or_default().wake_at = Some(self.now());
        Ok(())
    }
}

/// "restarting" or "stopping" for a while after the agent said it is going
/// down, until ping (or the agent, back up) says otherwise.
fn going_down(pc: &Pc, agent: Option<&AgentView>, state: &str, now: u64) -> Option<&'static str> {
    let agent = agent.filter(|a| a.shutting_down)?;
    let seen = agent.seen.unwrap_or(0);
    if now.saturating_sub(seen) > GOING_DOWN_SECS {
        return None;
    }
    let done = pc.agent.as_ref().map_or("", |a| a.done.as_str());
    let action = pc.command.as_ref().filter(|c| !c.id.is_empty() && c.id == done).map(|c| c.action.as_str());
    if action == Some("restart") {
        // Its boot app asked the server since: the restart is over, even
        // if the OS it came up in has no agent.
        return (pc.last_seen.unwrap_or(0) <= seen).then_some("restarting");
    }
    if state == "off" {
        return None;
    }
    // Without a power-off command it may only be the agent that stopped
    // (its service was stopped or updated): do not claim it for long.
    if action != Some("poweroff") && now.saturating_sub(seen) > AGENT_STOP_SECS {
        return None;
    }
    Some("stopping")
}

fn ago(ts: Option<u64>, now: u64) -> String {
    let Some(ts) = ts.filter(|t| *t > 0) else {
        return "never".into();
    };
    match now.saturating_sub(ts) {
        d if d < 60 => format!("{d}s ago"),
        d if d < 3600 => format!("{}m ago", d / 60),
        d if d < 86400 => format!("{}h ago", d / 3600),
        d => format!("{}d ago", d / 86400),
    }
}

fn summary(p: &PowerView, pc: &Pc, now: u64) -> String {
    match p.state.as_str() {
        "unavailable" => format!("Power status unavailable: {}", p.error.as_deref().unwrap_or("")),
        "waking" => format!("◌ Waking… (sent {})", ago(p.since, now)),
        "restarting" => "◌ Restarting…".into(),
        "stopping" => "◌ Turning off…".into(),
        "off" => {
            let mut text = format!("○ Off since {}", ago(p.since, now));
            if p.wake_failed {
                text += " · did not wake: check Wake-on-LAN in the BIOS (ErP off) and the OS's network card settings";
            }
            text
        }
        "on" => {
            let mut parts = vec!["● On".to_string()];
            let running = p.running.as_deref().filter(|r| !r.is_empty());
            if p.reported {
                parts.push(match (running, p.os.as_deref()) {
                    (Some(r), Some(os)) => format!("running {r} ({os})"),
                    (Some(x), None) | (None, Some(x)) => format!("running {x}"),
                    (None, None) => "running an OS with the agent".into(),
                });
                return parts.join(" · ");
            }
            let asked = ago(p.asked_at, now);
            parts.push(match p.running.as_deref() {
                None => "running: unknown (did not ask the server this boot)".into(),
                Some(netbooty_cfg::proto::LAST_BOOTED) => {
                    format!("probably running what it booted before (asked at boot {asked})")
                }
                Some("") => format!("probably running its own default (asked at boot {asked})"),
                Some(r) => format!("probably running {r} (asked at boot {asked})"),
            });
            if let Some(hint) = p.os_hint {
                parts.push(format!("replies like {hint} (TTL {})", p.ttl.unwrap_or(0)));
            }
            parts.join(" · ")
        }
        _ if pc.from.is_none() && pc.ip.is_none() => {
            "Power: unknown until the server knows the PC's address (enter it, or switch the PC on once)"
                .into()
        }
        _ => "Power: checking…".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn echo_packets() {
        let req = echo_request(0x1234, 7);
        assert_eq!(req.len(), 16);
        assert_eq!(checksum(&req), 0, "a packet with its checksum sums to zero");

        let ip = Ipv4Addr::new(10, 0, 0, 9);
        let mut reply = vec![0x45, 0, 0, 36, 0, 0, 0, 0, 128, 1, 0, 0, 10, 0, 0, 9, 10, 0, 0, 1];
        reply.extend_from_slice(&[0, 0, 0, 0, 0x12, 0x34, 0, 7]);
        reply.extend_from_slice(b"netbooty");
        assert_eq!(parse_reply(&reply, ip, Some(0x1234), 7), Some(128));
        assert_eq!(parse_reply(&reply, ip, Some(0x1234), 8), None, "another sequence number");
        assert_eq!(parse_reply(&reply, ip, Some(0x9999), 7), None, "another process's ping");
        assert_eq!(parse_reply(&reply, Ipv4Addr::new(10, 0, 0, 8), Some(0x1234), 7), None, "another host");
        reply[20] = 8;
        assert_eq!(parse_reply(&reply, ip, Some(0x1234), 7), None, "an echo request, not a reply");
        // Without the IP header (unprivileged socket): no TTL, identifier not checked.
        assert_eq!(parse_reply(&[0, 0, 0, 0, 0xAB, 0xCD, 0, 7], ip, None, 7), Some(0));
        assert_eq!(parse_reply(&[], ip, None, 7), None);
    }

    #[test]
    fn helpers() {
        let p = magic_packet("AA-BB-CC-DD-EE-FF").unwrap();
        assert_eq!(p.len(), 102);
        assert_eq!(&p[..6], &[0xFF; 6]);
        assert_eq!(&p[96..], &[0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]);
        assert!(magic_packet("nonsense").is_err());

        assert_eq!(os_hint(Some(64)), Some("Linux"));
        assert_eq!(os_hint(Some(128)), Some("Windows"));
        assert_eq!(os_hint(Some(255)), None);
        assert_eq!(os_hint(Some(0)), None);
        assert_eq!(os_hint(None), None);

        let dir = std::env::temp_dir().join(format!("nbs-arp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("arp");
        std::fs::write(
            &path,
            "IP address       HW type     Flags       HW address            Mask     Device\n\
             10.0.0.9         0x1         0x2         AA:BB:CC:00:00:09     *        eth0\n\
             10.0.0.8         0x1         0x0         00:00:00:00:00:00     *        eth0\n",
        )
        .unwrap();
        let path = path.to_str().unwrap();
        assert_eq!(arp_mac_in(path, "10.0.0.9").as_deref(), Some("aa:bb:cc:00:00:09"));
        assert_eq!(arp_mac_in(path, "10.0.0.8"), None, "an incomplete entry");
        assert_eq!(arp_ip_in(path, "aa:bb:cc:00:00:09").as_deref(), Some("10.0.0.9"));
        assert_eq!(arp_mac_in("/nonexistent", "10.0.0.9"), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn real_ping_of_localhost() {
        // Skipped where ICMP sockets are not allowed (some CI sandboxes).
        let Ok(p) = Pinger::open() else {
            return;
        };
        match p.ping(Ipv4Addr::LOCALHOST, Duration::from_secs(1)) {
            Ok(ttl) => assert!(ttl.is_some(), "localhost did not answer"),
            Err(e) => eprintln!("ping not permitted here: {e}"),
        }
    }
}
