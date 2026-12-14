//! NetBooty's LAN protocol (UDP).
//!
//! - **Request** (37 bytes), sent by NetBooty at boot, broadcast and
//!   optionally unicast: `"NBTY1" ‖ client_id[16] ‖ nonce[16]`.
//! - **Reply** (80 bytes) from the server: `target[16] ‖ signature[64]`, where
//!   the Ed25519 signature covers `"NBTY1-resp" ‖ client_id ‖ nonce ‖ target`.
//!   `target` is a NUL-padded name; all zeros means "no preference", and
//!   [`LAST_BOOTED`] means "whatever this PC last booted" (NetBooty
//!   remembers that itself). It is not a valid target name, so selectors
//!   that predate it reject the reply and boot their default.
//! - **Announce**, sent by `netbooty-setup pair --announce` so a PC shows up
//!   for approval with its name and targets before it ever boots NetBooty:
//!   `"NBTYA" ‖ client_id[16] ‖ len ‖ hostname ‖ count ‖ name[16]*count`.
//!   It is unauthenticated and only ever creates a pairing request.
//! - **Discover** (`"NBTYD1"`), broadcast by `netbooty-setup pair --discover`;
//!   servers answer with an **offer**: `"NBTYP1" ‖ pairing code`. The code
//!   holds only public data, and the user confirms its fingerprint against
//!   the server's web page before trusting it.
//! - **Heartbeat** (`"NBTYG1"`), sent every few seconds by the agent running
//!   in an OS: who it is, which OS is running, and the last command it
//!   carried out. Signed with the agent's own key, which the server pins.
//!   Layout: `"NBTYG1" ‖ client_id[16] ‖ nonce[16] ‖ echo[8] ‖ flags ‖
//!   done_id[8] ‖ target[16] ‖ len ‖ os ‖ len ‖ hostname ‖ agent_key[32] ‖
//!   signature[64]`, the signature covering `"NBTY1-agent"` and everything
//!   before it. `echo` repeats the challenge of the server's last reply,
//!   which is how the server knows the heartbeat is fresh.
//! - **Command** (`"NBTYC1"`, 87 bytes), the server's reply to a heartbeat:
//!   `"NBTYC1" ‖ action ‖ cmd_id[8] ‖ challenge[8] ‖ signature[64]`, signed
//!   with the pairing key over `"NBTY1-cmd" ‖ client_id ‖ nonce ‖ action ‖
//!   cmd_id ‖ challenge`. The agent only acts on a command for its own ID
//!   and the nonce of the heartbeat it just sent.

use alloc::string::String;
use alloc::vec::Vec;

use ed25519_compact::{KeyPair, PublicKey, Seed, Signature};

use crate::config::{NAME_LEN, name_bytes, name_from_bytes};

pub const MAGIC: &[u8; 5] = b"NBTY1";
pub const ANNOUNCE_MAGIC: &[u8; 5] = b"NBTYA";
pub const RESPONSE_CONTEXT: &[u8; 10] = b"NBTY1-resp";
pub const DEFAULT_PORT: u16 = crate::config::DEFAULT_PORT;
pub const REQUEST_LEN: usize = 37;
pub const REPLY_LEN: usize = 80;
pub const MAX_HOSTNAME: usize = 63;
pub const DISCOVER: &[u8; 6] = b"NBTYD1";
pub const OFFER_MAGIC: &[u8; 6] = b"NBTYP1";
const MAX_OFFER: usize = 512;
/// The server's choice "boot what this PC booted last time", as stored in
/// the server's state and sent in a reply's target field.
pub const LAST_BOOTED: &str = "@last";

/// A server's answer to [`DISCOVER`].
pub fn offer(pairing_code: &str) -> Vec<u8> {
    let mut b = Vec::with_capacity(6 + pairing_code.len());
    b.extend_from_slice(OFFER_MAGIC);
    b.extend_from_slice(pairing_code.as_bytes());
    b
}

/// The pairing code in an offer, if it is one.
pub fn parse_offer(b: &[u8]) -> Option<&str> {
    if b.len() > MAX_OFFER {
        return None;
    }
    core::str::from_utf8(b.strip_prefix(OFFER_MAGIC.as_slice())?).ok()
}

pub fn request(client_id: &[u8; 16], nonce: &[u8; 16]) -> [u8; REQUEST_LEN] {
    let mut r = [0u8; REQUEST_LEN];
    r[..5].copy_from_slice(MAGIC);
    r[5..21].copy_from_slice(client_id);
    r[21..].copy_from_slice(nonce);
    r
}

/// Split a request into (client_id, nonce); `None` if it is not one.
pub fn parse_request(b: &[u8]) -> Option<([u8; 16], [u8; 16])> {
    if b.len() != REQUEST_LEN || &b[..5] != MAGIC {
        return None;
    }
    Some((b[5..21].try_into().ok()?, b[21..].try_into().ok()?))
}

/// What the server answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    NoPreference,
    Target(String),
    LastBooted,
}

fn last_booted_bytes() -> [u8; NAME_LEN] {
    let mut b = [0u8; NAME_LEN];
    b[..LAST_BOOTED.len()].copy_from_slice(LAST_BOOTED.as_bytes());
    b
}

fn signed_message(client_id: &[u8; 16], nonce: &[u8; 16], target: &[u8; NAME_LEN]) -> [u8; 58] {
    let mut m = [0u8; 58];
    m[..10].copy_from_slice(RESPONSE_CONTEXT);
    m[10..26].copy_from_slice(client_id);
    m[26..42].copy_from_slice(nonce);
    m[42..].copy_from_slice(target);
    m
}

/// Public key for a 32-byte secret seed.
pub fn public_key(seed: &[u8; 32]) -> [u8; 32] {
    *KeyPair::from_seed(Seed::new(*seed)).pk
}

/// Build a signed reply. `target: None` means "no preference", and
/// [`LAST_BOOTED`] "what it booted last". `None` if the target name is invalid.
pub fn sign_reply(
    seed: &[u8; 32],
    client_id: &[u8; 16],
    nonce: &[u8; 16],
    target: Option<&str>,
) -> Option<[u8; REPLY_LEN]> {
    let t = match target {
        Some(LAST_BOOTED) => last_booted_bytes(),
        Some(name) => name_bytes(name)?,
        None => [0; NAME_LEN],
    };
    let kp = KeyPair::from_seed(Seed::new(*seed));
    let sig = kp.sk.sign(signed_message(client_id, nonce, &t), None);
    let mut r = [0u8; REPLY_LEN];
    r[..NAME_LEN].copy_from_slice(&t);
    r[NAME_LEN..].copy_from_slice(sig.as_ref());
    Some(r)
}

/// Verify a reply against every nonce this boot sent and every trusted key.
/// Returns `None` for anything that is not a valid, signed reply.
pub fn verify(reply: &[u8], client_id: &[u8; 16], nonces: &[[u8; 16]], keys: &[[u8; 32]]) -> Option<Reply> {
    if reply.len() != REPLY_LEN {
        return None;
    }
    let target: [u8; NAME_LEN] = reply[..NAME_LEN].try_into().ok()?;
    let last = target == last_booted_bytes();
    let name = if last { "" } else { name_from_bytes(&target)? };
    let sig = Signature::from_slice(&reply[NAME_LEN..]).ok()?;
    let valid = keys.iter().any(|k| {
        let pk = PublicKey::new(*k);
        nonces.iter().any(|n| pk.verify(signed_message(client_id, n, &target), &sig).is_ok())
    });
    if !valid {
        return None;
    }
    Some(if last {
        Reply::LastBooted
    } else if name.is_empty() {
        Reply::NoPreference
    } else {
        Reply::Target(String::from(name))
    })
}

/// A PC introducing itself for approval.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Announce {
    pub client_id: [u8; 16],
    pub hostname: String,
    pub targets: Vec<String>,
}

pub fn announce(a: &Announce) -> Option<Vec<u8>> {
    let host = a.hostname.as_bytes();
    if host.len() > MAX_HOSTNAME || a.targets.len() > crate::config::MAX_TARGETS {
        return None;
    }
    let mut b = Vec::with_capacity(23 + host.len() + a.targets.len() * NAME_LEN);
    b.extend_from_slice(ANNOUNCE_MAGIC);
    b.extend_from_slice(&a.client_id);
    b.push(host.len() as u8);
    b.extend_from_slice(host);
    b.push(a.targets.len() as u8);
    for t in &a.targets {
        b.extend_from_slice(&name_bytes(t)?);
    }
    Some(b)
}

pub fn parse_announce(b: &[u8]) -> Option<Announce> {
    if b.len() < 23 || &b[..5] != ANNOUNCE_MAGIC {
        return None;
    }
    let client_id = b[5..21].try_into().ok()?;
    let hlen = b[21] as usize;
    if hlen > MAX_HOSTNAME {
        return None;
    }
    let hostname = core::str::from_utf8(b.get(22..22 + hlen)?).ok()?;
    let count = *b.get(22 + hlen)? as usize;
    let rest = b.get(23 + hlen..)?;
    if count > crate::config::MAX_TARGETS || rest.len() != count * NAME_LEN {
        return None;
    }
    let targets = rest
        .as_chunks::<NAME_LEN>()
        .0
        .iter()
        .map(|c| name_from_bytes(c).filter(|n| !n.is_empty()).map(String::from))
        .collect::<Option<Vec<_>>>()?;
    Some(Announce { client_id, hostname: String::from(hostname), targets })
}

pub const HEARTBEAT_MAGIC: &[u8; 6] = b"NBTYG1";
pub const COMMAND_MAGIC: &[u8; 6] = b"NBTYC1";
pub const HEARTBEAT_CONTEXT: &[u8; 11] = b"NBTY1-agent";
pub const COMMAND_CONTEXT: &[u8; 9] = b"NBTY1-cmd";
pub const COMMAND_LEN: usize = 87;
pub const MAX_OS: usize = 32;
/// Heartbeat flag: the OS is about to restart or power off.
pub const FLAG_SHUTTING_DOWN: u8 = 1 << 0;
/// Heartbeat flag: this agent keeps the boot app first in BootOrder.
pub const FLAG_KEEPS_ORDER: u8 = 1 << 1;

/// What the server tells an agent to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    None,
    Restart,
    PowerOff,
}

impl Action {
    pub fn to_byte(self) -> u8 {
        match self {
            Action::None => 0,
            Action::Restart => 1,
            Action::PowerOff => 2,
        }
    }
    pub fn from_byte(b: u8) -> Option<Self> {
        Some(match b {
            0 => Action::None,
            1 => Action::Restart,
            2 => Action::PowerOff,
            _ => return None,
        })
    }
    /// Name used in the server's state file and API.
    pub fn name(self) -> &'static str {
        match self {
            Action::None => "none",
            Action::Restart => "restart",
            Action::PowerOff => "poweroff",
        }
    }
    pub fn from_name(s: &str) -> Option<Self> {
        Some(match s {
            "restart" => Action::Restart,
            "poweroff" => Action::PowerOff,
            _ => return None,
        })
    }
}

/// An agent's periodic report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Heartbeat {
    pub client_id: [u8; 16],
    pub nonce: [u8; 16],
    /// The challenge from the server's last reply (zeros before the first).
    pub echo: [u8; 8],
    pub flags: u8,
    /// ID of the last command carried out (zeros: none).
    pub done_id: [u8; 8],
    /// Boot target this OS is (empty on a PC without the boot app).
    pub target: String,
    /// Display name of the running OS.
    pub os: String,
    pub hostname: String,
    pub agent_key: [u8; 32],
}

/// Build a heartbeat signed with the agent's seed (`agent_key` is set from
/// it). `None` if a field is too long or the target name is invalid.
pub fn heartbeat(seed: &[u8; 32], h: &Heartbeat) -> Option<Vec<u8>> {
    let (os, host) = (h.os.as_bytes(), h.hostname.as_bytes());
    if os.len() > MAX_OS || host.len() > MAX_HOSTNAME {
        return None;
    }
    let target = if h.target.is_empty() { [0; NAME_LEN] } else { name_bytes(&h.target)? };
    let kp = KeyPair::from_seed(Seed::new(*seed));
    let mut b = Vec::with_capacity(170 + os.len() + host.len());
    b.extend_from_slice(HEARTBEAT_MAGIC);
    b.extend_from_slice(&h.client_id);
    b.extend_from_slice(&h.nonce);
    b.extend_from_slice(&h.echo);
    b.push(h.flags);
    b.extend_from_slice(&h.done_id);
    b.extend_from_slice(&target);
    b.push(os.len() as u8);
    b.extend_from_slice(os);
    b.push(host.len() as u8);
    b.extend_from_slice(host);
    b.extend_from_slice(kp.pk.as_ref());
    let mut msg = Vec::with_capacity(HEARTBEAT_CONTEXT.len() + b.len());
    msg.extend_from_slice(HEARTBEAT_CONTEXT);
    msg.extend_from_slice(&b);
    b.extend_from_slice(kp.sk.sign(&msg, None).as_ref());
    Some(b)
}

/// Parse a heartbeat and check its signature against the key it carries.
/// The caller decides whether that key is one it trusts.
pub fn parse_heartbeat(b: &[u8]) -> Option<Heartbeat> {
    let body = b.strip_prefix(HEARTBEAT_MAGIC.as_slice())?;
    if b.len() > 512 || body.len() < 16 + 16 + 8 + 1 + 8 + NAME_LEN + 2 + 32 + 64 {
        return None;
    }
    let (signed, sig) = b.split_at(b.len() - 64);
    let mut at = 0;
    let mut take = |n: usize| {
        let s = body.get(at..at + n);
        at += n;
        s
    };
    let client_id = take(16)?.try_into().ok()?;
    let nonce = take(16)?.try_into().ok()?;
    let echo = take(8)?.try_into().ok()?;
    let flags = take(1)?[0];
    let done_id = take(8)?.try_into().ok()?;
    let target: [u8; NAME_LEN] = take(NAME_LEN)?.try_into().ok()?;
    let os_len = take(1)?[0] as usize;
    if os_len > MAX_OS {
        return None;
    }
    let os = core::str::from_utf8(take(os_len)?).ok()?;
    let host_len = take(1)?[0] as usize;
    if host_len > MAX_HOSTNAME {
        return None;
    }
    let hostname = core::str::from_utf8(take(host_len)?).ok()?;
    let agent_key: [u8; 32] = take(32)?.try_into().ok()?;
    if take(64)?.len() != 64 || at != body.len() {
        return None;
    }
    let mut msg = Vec::with_capacity(HEARTBEAT_CONTEXT.len() + signed.len());
    msg.extend_from_slice(HEARTBEAT_CONTEXT);
    msg.extend_from_slice(signed);
    PublicKey::new(agent_key).verify(&msg, &Signature::from_slice(sig).ok()?).ok()?;
    Some(Heartbeat {
        client_id,
        nonce,
        echo,
        flags,
        done_id,
        target: String::from(name_from_bytes(&target)?),
        os: String::from(os),
        hostname: String::from(hostname),
        agent_key,
    })
}

/// The server's reply to a heartbeat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Command {
    pub action: Action,
    /// Identifies this command so it runs once (zeros with [`Action::None`]).
    pub cmd_id: [u8; 8],
    /// To be echoed in the agent's next heartbeat.
    pub challenge: [u8; 8],
}

fn command_message(client_id: &[u8; 16], nonce: &[u8; 16], c: &Command) -> [u8; 58] {
    let mut m = [0u8; 58];
    m[..9].copy_from_slice(COMMAND_CONTEXT);
    m[9..25].copy_from_slice(client_id);
    m[25..41].copy_from_slice(nonce);
    m[41] = c.action.to_byte();
    m[42..50].copy_from_slice(&c.cmd_id);
    m[50..].copy_from_slice(&c.challenge);
    m
}

pub fn sign_command(
    seed: &[u8; 32],
    client_id: &[u8; 16],
    nonce: &[u8; 16],
    c: &Command,
) -> [u8; COMMAND_LEN] {
    let kp = KeyPair::from_seed(Seed::new(*seed));
    let sig = kp.sk.sign(command_message(client_id, nonce, c), None);
    let mut r = [0u8; COMMAND_LEN];
    r[..6].copy_from_slice(COMMAND_MAGIC);
    r[6] = c.action.to_byte();
    r[7..15].copy_from_slice(&c.cmd_id);
    r[15..23].copy_from_slice(&c.challenge);
    r[23..].copy_from_slice(sig.as_ref());
    r
}

/// Verify a command for this client and the nonce of the heartbeat just
/// sent, against the paired keys. `None` for anything else.
pub fn verify_command(
    reply: &[u8],
    client_id: &[u8; 16],
    nonce: &[u8; 16],
    keys: &[[u8; 32]],
) -> Option<Command> {
    if reply.len() != COMMAND_LEN || &reply[..6] != COMMAND_MAGIC {
        return None;
    }
    let c = Command {
        action: Action::from_byte(reply[6])?,
        cmd_id: reply[7..15].try_into().ok()?,
        challenge: reply[15..23].try_into().ok()?,
    };
    let sig = Signature::from_slice(&reply[23..]).ok()?;
    let msg = command_message(client_id, nonce, &c);
    keys.iter().any(|k| PublicKey::new(*k).verify(msg, &sig).is_ok()).then_some(c)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    const SEED: [u8; 32] = [7; 32];
    const CID: [u8; 16] = [1; 16];
    const NONCE: [u8; 16] = [2; 16];

    #[test]
    fn request_layout() {
        let r = request(&CID, &NONCE);
        assert_eq!(&r[..5], b"NBTY1");
        assert_eq!(parse_request(&r), Some((CID, NONCE)));
        assert_eq!(parse_request(&r[..36]), None);
        let mut bad = r;
        bad[0] = b'X';
        assert_eq!(parse_request(&bad), None);
    }

    #[test]
    fn signed_reply_round_trip() {
        let pk = public_key(&SEED);
        let r = sign_reply(&SEED, &CID, &NONCE, Some("windows")).unwrap();
        assert_eq!(verify(&r, &CID, &[NONCE], &[pk]), Some(Reply::Target("windows".into())));
        let none = sign_reply(&SEED, &CID, &NONCE, None).unwrap();
        assert_eq!(verify(&none, &CID, &[NONCE], &[pk]), Some(Reply::NoPreference));
        let last = sign_reply(&SEED, &CID, &NONCE, Some(LAST_BOOTED)).unwrap();
        assert_eq!(verify(&last, &CID, &[NONCE], &[pk]), Some(Reply::LastBooted));
        // Older selectors cannot parse it as a name, so they reject it.
        assert_eq!(name_from_bytes(&last[..NAME_LEN]), None);
        // Any nonce sent this boot is accepted; any trusted key is accepted.
        assert!(verify(&r, &CID, &[[9; 16], NONCE], &[[0; 32], pk]).is_some());
    }

    #[test]
    fn rejects_forgeries_and_replays() {
        let pk = public_key(&SEED);
        let r = sign_reply(&SEED, &CID, &NONCE, Some("windows")).unwrap();
        // Replay: a reply to an older nonce.
        assert_eq!(verify(&r, &CID, &[[3; 16]], &[pk]), None);
        // Meant for another PC.
        assert_eq!(verify(&r, &[5; 16], &[NONCE], &[pk]), None);
        // Signed by someone else.
        assert_eq!(verify(&r, &CID, &[NONCE], &[public_key(&[8; 32])]), None);
        // Target swapped after signing.
        let mut swapped = r;
        swapped[..16].copy_from_slice(&name_bytes("linux").unwrap());
        assert_eq!(verify(&swapped, &CID, &[NONCE], &[pk]), None);
        // Wrong size / junk.
        assert_eq!(verify(&r[..79], &CID, &[NONCE], &[pk]), None);
        assert_eq!(verify(&[0xFF; 80], &CID, &[NONCE], &[pk]), None);
        assert_eq!(verify(&r, &CID, &[NONCE], &[]), None);
        assert!(sign_reply(&SEED, &CID, &NONCE, Some("bad name")).is_none());
    }

    #[test]
    fn discovery_offer() {
        let o = offer("netbooty-pair:1:47000:abc");
        assert_eq!(parse_offer(&o), Some("netbooty-pair:1:47000:abc"));
        assert_eq!(parse_offer(b"NBTYX1abc"), None);
        assert_eq!(parse_offer(&[b'N'; 600]), None);
    }

    #[test]
    fn announce_round_trip() {
        let a = Announce {
            client_id: CID,
            hostname: "zaqbox".into(),
            targets: vec!["windows".into(), "linux".into()],
        };
        let b = announce(&a).unwrap();
        assert_eq!(parse_announce(&b), Some(a));
        assert_eq!(parse_announce(&b[..b.len() - 1]), None);
        assert_eq!(parse_announce(&request(&CID, &NONCE)), None);
    }

    fn sample_heartbeat() -> Heartbeat {
        Heartbeat {
            client_id: CID,
            nonce: NONCE,
            echo: [3; 8],
            flags: FLAG_KEEPS_ORDER,
            done_id: [4; 8],
            target: "cachyos".into(),
            os: "CachyOS Linux".into(),
            hostname: "pclinux".into(),
            agent_key: public_key(&[9; 32]),
        }
    }

    #[test]
    fn heartbeat_round_trip() {
        let h = sample_heartbeat();
        let b = heartbeat(&[9; 32], &h).unwrap();
        assert_eq!(parse_heartbeat(&b), Some(h.clone()));
        // No target (a PC without the boot app) and empty strings.
        let bare =
            Heartbeat { target: String::new(), os: String::new(), hostname: String::new(), ..h.clone() };
        assert_eq!(parse_heartbeat(&heartbeat(&[9; 32], &bare).unwrap()), Some(bare));
        // The key in the message is the signer's, whatever the caller put there.
        let other = heartbeat(&[8; 32], &h).unwrap();
        assert_eq!(parse_heartbeat(&other).unwrap().agent_key, public_key(&[8; 32]));
        assert!(heartbeat(&[9; 32], &Heartbeat { os: "x".repeat(33), ..h.clone() }).is_none());
        assert!(heartbeat(&[9; 32], &Heartbeat { target: "bad name".into(), ..h }).is_none());
    }

    #[test]
    fn heartbeat_rejects_tampering() {
        let b = heartbeat(&[9; 32], &sample_heartbeat()).unwrap();
        for i in 0..b.len() {
            let mut bad = b.clone();
            bad[i] ^= 1;
            assert_eq!(parse_heartbeat(&bad), None, "byte {i}");
        }
        assert_eq!(parse_heartbeat(&b[..b.len() - 1]), None);
        let mut long = b.clone();
        long.push(0);
        assert_eq!(parse_heartbeat(&long), None);
        assert_eq!(parse_heartbeat(&request(&CID, &NONCE)), None);
    }

    #[test]
    fn command_round_trip_and_forgeries() {
        let pk = public_key(&SEED);
        let c = Command { action: Action::Restart, cmd_id: [5; 8], challenge: [6; 8] };
        let r = sign_command(&SEED, &CID, &NONCE, &c);
        assert_eq!(r.len(), COMMAND_LEN);
        assert_eq!(verify_command(&r, &CID, &NONCE, &[[0; 32], pk]), Some(c));
        // Replay to a later heartbeat, another PC, another signer.
        assert_eq!(verify_command(&r, &CID, &[3; 16], &[pk]), None);
        assert_eq!(verify_command(&r, &[5; 16], &NONCE, &[pk]), None);
        assert_eq!(verify_command(&r, &CID, &NONCE, &[public_key(&[8; 32])]), None);
        assert_eq!(verify_command(&r, &CID, &NONCE, &[]), None);
        // "None" turned into "power off" after signing.
        let none = sign_command(
            &SEED,
            &CID,
            &NONCE,
            &Command { action: Action::None, cmd_id: [0; 8], challenge: [6; 8] },
        );
        let mut forged = none;
        forged[6] = Action::PowerOff.to_byte();
        assert_eq!(verify_command(&forged, &CID, &NONCE, &[pk]), None);
        // A boot reply is not a command and the other way round.
        assert_eq!(
            verify_command(&sign_reply(&SEED, &CID, &NONCE, None).unwrap(), &CID, &NONCE, &[pk]),
            None
        );
        assert_eq!(verify(&r, &CID, &[NONCE], &[pk]), None);
        assert_eq!(Action::from_byte(3), None);
        assert_eq!(Action::from_name(Action::PowerOff.name()), Some(Action::PowerOff));
    }
}
