//! Changes to `state.json` made from the web page and the API: each one is
//! checked, then written under a lock (read, modify, replace).

use std::net::Ipv4Addr;
use std::sync::Mutex;

use netbooty_cfg::config::valid_name;
use netbooty_cfg::proto::LAST_BOOTED;

use crate::store::{Client, Command, Once, State, Store, VERSION, hex, now};

/// How long a restart / power-off command waits for the agent to fetch it.
pub const COMMAND_SECS: u64 = 60;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// The request is wrong (HTTP 400).
    Bad(String),
    /// The PC lacks what the request needs: no agent, no boot app, no MAC (HTTP 409).
    Unsupported(String),
}

impl Error {
    pub fn message(&self) -> &str {
        match self {
            Error::Bad(m) | Error::Unsupported(m) => m,
        }
    }
}

impl From<anyhow::Error> for Error {
    fn from(e: anyhow::Error) -> Self {
        Error::Bad(format!("{e:#}"))
    }
}

pub type Res<T> = Result<T, Error>;

pub fn bad<T>(msg: impl Into<String>) -> Res<T> {
    Err(Error::Bad(msg.into()))
}

/// `n` random bytes as hex.
pub fn token_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    getrandom::fill(&mut b).expect("the OS random source");
    hex(&b)
}

/// `AA-BB-CC-DD-EE-FF`, `aabb.ccdd.eeff` etc. -> `aa:bb:cc:dd:ee:ff`.
pub fn normalize_mac(mac: &str) -> Res<String> {
    let digits: String = mac
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, ':' | '.' | '-'))
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let ok = digits.len() == 12
        && digits.bytes().all(|b| b.is_ascii_hexdigit())
        && digits != "0".repeat(12)
        && digits != "f".repeat(12);
    if !ok {
        return bad(format!("invalid MAC address {mac:?}"));
    }
    Ok(digits.as_bytes().chunks(2).map(|c| std::str::from_utf8(c).unwrap()).collect::<Vec<_>>().join(":"))
}

pub fn normalize_ip(ip: &str) -> Res<String> {
    let Ok(addr) = ip.trim().parse::<Ipv4Addr>() else {
        return bad(format!("invalid IPv4 address {ip:?}"));
    };
    if addr.is_unspecified() || addr.is_loopback() || addr.is_multicast() || addr.is_broadcast() {
        return bad(format!("{ip} is not a PC's address"));
    }
    Ok(addr.to_string())
}

fn check_target(client: &Client, target: &str) -> Res<()> {
    if target == LAST_BOOTED {
        return Ok(());
    }
    if !valid_name(target) {
        return bad(format!("invalid target name {target:?}"));
    }
    if !client.targets.is_empty() && !client.targets.iter().any(|t| t.eq_ignore_ascii_case(target)) {
        return bad(format!("{} has no target {target:?}", client.name));
    }
    Ok(())
}

fn check_pc(s: &State, cid: &str, name: &str, targets: &[String]) -> Res<()> {
    if name.is_empty() || name.len() > 63 {
        return bad("give the PC a name");
    }
    let wrong: Vec<&str> = targets.iter().filter(|t| !valid_name(t)).map(String::as_str).collect();
    if !wrong.is_empty() {
        return bad(format!("invalid target names: {}", wrong.join(", ")));
    }
    if s.clients.iter().any(|(k, c)| k != cid && c.name.eq_ignore_ascii_case(name)) {
        return bad(format!("a PC named {name:?} already exists"));
    }
    Ok(())
}

fn client<'a>(s: &'a mut State, cid: &str) -> Res<&'a mut Client> {
    s.clients.get_mut(cid).ok_or_else(|| Error::Bad("no such PC".into()))
}

fn is_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub struct Changes {
    pub store: Store,
    lock: Mutex<()>,
}

impl Changes {
    pub fn new(store: Store) -> Self {
        Self { store, lock: Mutex::new(()) }
    }

    /// Read-modify-write `state.json`; nothing is written when `f` fails.
    pub fn update<T>(&self, f: impl FnOnce(&mut State) -> Res<T>) -> Res<T> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut s = self.store.state()?;
        let out = f(&mut s)?;
        s.version = VERSION;
        self.store.save_state(&s)?;
        Ok(out)
    }

    /// An approved PC by its name or its ID.
    pub fn find_pc(&self, key: &str) -> Res<String> {
        let k = key.to_ascii_lowercase();
        let state = self.store.state()?;
        let hits: Vec<&String> = state
            .clients
            .iter()
            .filter(|(id, c)| **id == k || c.name.eq_ignore_ascii_case(&k))
            .map(|(id, _)| id)
            .collect();
        match hits.as_slice() {
            [one] => Ok((*one).clone()),
            _ => bad(format!("no PC {key:?}")),
        }
    }

    pub fn set_choice(&self, cid: &str, target: Option<&str>) -> Res<()> {
        self.update(|s| {
            let c = client(s, cid)?;
            if let Some(t) = target {
                check_target(c, t)?;
            }
            c.choice = target.map(str::to_string);
            Ok(())
        })
    }

    pub fn set_once(&self, cid: &str, target: Option<&str>) -> Res<()> {
        self.update(|s| {
            let c = client(s, cid)?;
            c.once = match target {
                None => None,
                Some(t) => {
                    check_target(c, t)?;
                    Some(Once { id: token_hex(8), target: t.into() })
                }
            };
            Ok(())
        })
    }

    pub fn set_mac(&self, cid: &str, mac: Option<&str>, only_if_unset: bool) -> Res<()> {
        let mac = mac.filter(|m| !m.is_empty()).map(normalize_mac).transpose()?;
        self.update(|s| {
            let c = client(s, cid)?;
            if !(only_if_unset && c.mac.is_some()) {
                c.mac = mac;
            }
            Ok(())
        })
    }

    pub fn set_ip(&self, cid: &str, ip: Option<&str>, only_if_unset: bool) -> Res<()> {
        let ip = ip.filter(|i| !i.is_empty()).map(normalize_ip).transpose()?;
        self.update(|s| {
            let c = client(s, cid)?;
            if !(only_if_unset && c.ip.is_some()) {
                c.ip = ip;
            }
            Ok(())
        })
    }

    /// A PC known only by its MAC address: plain Wake-on-LAN, nothing
    /// installed on it. Returns its new ID.
    pub fn add_pc(&self, name: &str, mac: &str, ip: Option<&str>) -> Res<String> {
        let mac = normalize_mac(mac)?;
        let ip = ip.filter(|i| !i.is_empty()).map(normalize_ip).transpose()?;
        let cid = token_hex(16);
        self.update(|s| {
            check_pc(s, &cid, name, &[])?;
            if s.clients.values().any(|c| c.mac.as_deref() == Some(&mac)) {
                return bad(format!("a PC with the MAC address {mac} already exists"));
            }
            s.clients
                .insert(cid.clone(), Client { name: name.into(), mac: Some(mac), ip, ..Client::default() });
            Ok(())
        })?;
        Ok(cid)
    }

    /// Queue a restart or power off for the PC's agent.
    pub fn set_command(&self, cid: &str, action: &str) -> Res<()> {
        if !matches!(action, "restart" | "poweroff") {
            return bad(format!("unknown action {action:?}"));
        }
        self.update(|s| {
            client(s, cid)?.command =
                Some(Command { id: token_hex(8), action: action.into(), expires: now() + COMMAND_SECS });
            Ok(())
        })
    }

    /// Pin an agent's public key (hex) for this PC. `only_first`: only if
    /// the PC has none yet.
    pub fn trust_agent(&self, cid: &str, key: &str, only_first: bool) -> Res<()> {
        if !is_hex(key, 64) {
            return bad("bad agent key");
        }
        self.update(|s| {
            let keys = &mut client(s, cid)?.agent_keys;
            if !keys.iter().any(|k| k == key) && !(only_first && !keys.is_empty()) {
                keys.push(key.into());
            }
            Ok(())
        })
    }

    pub fn forget_agents(&self, cid: &str) -> Res<()> {
        self.update(|s| {
            let c = client(s, cid)?;
            c.agent_keys.clear();
            c.command = None;
            Ok(())
        })
    }

    /// Approve a pairing request as a new PC, or (`merge`: an existing PC's
    /// ID) as that PC: it keeps its name, addresses and agents and takes
    /// over the request's ID and targets.
    pub fn approve(&self, cid: &str, name: &str, targets: Vec<String>, merge: Option<&str>) -> Res<()> {
        if !is_hex(cid, 32) {
            return bad("bad client id");
        }
        self.update(|s| {
            if let Some(merge) = merge {
                let Some(old) = s.clients.get(merge).cloned() else {
                    return bad("no such PC to merge into");
                };
                let name = if name.is_empty() { old.name.clone() } else { name.to_string() };
                check_pc(s, merge, &name, &targets)?;
                s.clients.remove(merge);
                let gained = !targets.is_empty() && old.targets.is_empty();
                let mut pc = Client { name, ..old };
                if !targets.is_empty() {
                    pc.targets = targets;
                }
                if gained {
                    pc.choice = Some(LAST_BOOTED.into());
                }
                s.clients.insert(cid.into(), pc);
            } else {
                check_pc(s, cid, name, &targets)?;
                // Without targets (an agent on a single-OS PC) there is nothing to choose.
                let choice = (!targets.is_empty()).then(|| LAST_BOOTED.to_string());
                s.clients
                    .insert(cid.into(), Client { name: name.into(), targets, choice, ..Client::default() });
            }
            s.dismissed.retain(|d| d != cid);
            Ok(())
        })
    }

    /// Rename a PC and/or replace its targets. A choice of a target that is
    /// no longer offered becomes "last booted"; such a pending one-shot is
    /// cleared.
    pub fn edit(&self, cid: &str, name: Option<&str>, targets: Option<Vec<String>>) -> Res<()> {
        self.update(|s| {
            let old = client(s, cid)?.clone();
            let name = name.map_or(old.name, str::to_string);
            let targets = targets.unwrap_or(old.targets);
            check_pc(s, cid, &name, &targets)?;
            let c = client(s, cid)?;
            if !targets.is_empty() {
                // (No targets: any target is allowed.)
                let keep = |t: &str| t == LAST_BOOTED || targets.iter().any(|x| x.eq_ignore_ascii_case(t));
                if c.choice.as_deref().is_some_and(|t| !keep(t)) {
                    c.choice = Some(LAST_BOOTED.into());
                }
                if c.once.as_ref().is_some_and(|o| !keep(&o.target)) {
                    c.once = None;
                }
            }
            c.name = name;
            c.targets = targets;
            Ok(())
        })
    }

    pub fn dismiss(&self, cid: &str) -> Res<()> {
        self.update(|s| {
            if !s.dismissed.iter().any(|d| d == cid) {
                s.dismissed.push(cid.into());
            }
            Ok(())
        })
    }

    pub fn remove(&self, cid: &str) -> Res<()> {
        self.update(|s| {
            s.clients.remove(cid);
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        assert_eq!(normalize_mac("AA-BB-CC-DD-EE-FF").unwrap(), "aa:bb:cc:dd:ee:ff");
        assert_eq!(normalize_mac("aabb.ccdd.eeff").unwrap(), "aa:bb:cc:dd:ee:ff");
        for wrong in ["", "aa:bb", "00:00:00:00:00:00", "ff:ff:ff:ff:ff:ff", "gg:bb:cc:dd:ee:ff"] {
            assert!(normalize_mac(wrong).is_err(), "{wrong}");
        }
        assert_eq!(normalize_ip(" 192.168.1.20 ").unwrap(), "192.168.1.20");
        for wrong in ["", "pc", "0.0.0.0", "127.0.0.1", "224.0.0.1", "255.255.255.255", "1.2.3"] {
            assert!(normalize_ip(wrong).is_err(), "{wrong}");
        }
    }
}
