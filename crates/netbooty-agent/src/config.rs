//! The agent's settings file: `/etc/netbooty/agent.toml` on Linux,
//! `%ProgramData%\NetBooty\agent.toml` on Windows. It holds the agent's own
//! signing key, so it is readable by root / administrators only.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use netbooty_cfg::pairing::Pairing;
use serde::{Deserialize, Serialize};

fn default_interval() -> u64 {
    3
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Config {
    /// The server's pairing code: its keys, port and address.
    pub pairing: String,
    /// This PC's ID on the server (32 hex digits); the same for every OS on
    /// the PC and for its boot app.
    pub client_id: String,
    /// This agent's own signing seed (64 hex digits).
    pub seed: String,
    /// The boot target this OS is; empty on a PC without the boot app.
    #[serde(default)]
    pub target: String,
    /// Keep the boot app first in the firmware's boot order.
    #[serde(default)]
    pub keep_first: bool,
    /// Seconds between heartbeats.
    #[serde(default = "default_interval")]
    pub interval: u64,
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
    let s = s.trim();
    if s.len() != N * 2 || !s.is_ascii() {
        return None;
    }
    let mut out = [0u8; N];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

impl Config {
    pub fn path() -> PathBuf {
        if cfg!(windows) {
            let base = std::env::var_os("ProgramData").unwrap_or_else(|| "C:\\ProgramData".into());
            Path::new(&base).join("NetBooty").join("agent.toml")
        } else {
            "/etc/netbooty/agent.toml".into()
        }
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading {} (run `netbooty-agent install` first)", path.display()))?;
        let c: Self = toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        c.check()?;
        Ok(c)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let text = toml::to_string(self)?;
        #[cfg(unix)]
        {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            let tmp = path.with_extension("toml.tmp");
            let _ = std::fs::remove_file(&tmp);
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp)
                .with_context(|| format!("writing {}", tmp.display()))?;
            f.write_all(text.as_bytes())?;
            std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
        }
        #[cfg(not(unix))]
        {
            std::fs::write(path, text).with_context(|| format!("writing {}", path.display()))?;
            // ProgramData lets every user read by default; this file holds
            // the agent's key. Leave it to SYSTEM and Administrators (by
            // SID, so it works in any Windows language).
            let ok = std::process::Command::new("icacls")
                .arg(path)
                .args(["/inheritance:r", "/grant:r", "*S-1-5-18:F", "*S-1-5-32-544:F"])
                .output()
                .is_ok_and(|o| o.status.success());
            if !ok {
                eprintln!("warning: could not restrict access to {}", path.display());
            }
        }
        Ok(())
    }

    pub fn pairing(&self) -> Result<Pairing> {
        Pairing::decode(&self.pairing).map_err(|e| anyhow::anyhow!("bad pairing code: {e:?}"))
    }

    pub fn client_id(&self) -> Result<[u8; 16]> {
        unhex(&self.client_id).context("client-id must be 32 hex digits")
    }

    pub fn seed(&self) -> Result<[u8; 32]> {
        unhex(&self.seed).context("seed must be 64 hex digits")
    }

    pub fn check(&self) -> Result<()> {
        self.pairing()?;
        self.client_id()?;
        self.seed()?;
        if !self.target.is_empty() && !netbooty_cfg::config::valid_name(&self.target) {
            bail!("target {:?} must be 1-15 chars of [A-Za-z0-9._-]", self.target);
        }
        if self.interval == 0 || self.interval > 60 {
            bail!("interval must be 1 to 60 seconds");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Config {
        Config {
            pairing: Pairing { port: 47000, keys: vec![[1; 32]], server: Some([10, 0, 0, 5]) }.encode(),
            client_id: "ab".repeat(16),
            seed: "cd".repeat(32),
            target: "windows".into(),
            keep_first: true,
            interval: 3,
        }
    }

    #[test]
    fn round_trip_and_checks() {
        let dir = std::env::temp_dir().join(format!("nba-cfg-{}", std::process::id()));
        let path = dir.join("agent.toml");
        let c = sample();
        c.save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap(), c);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // Optional fields default.
        let text =
            format!("pairing = \"{}\"\nclient-id = \"{}\"\nseed = \"{}\"\n", c.pairing, c.client_id, c.seed);
        std::fs::write(&path, text).unwrap();
        let d = Config::load(&path).unwrap();
        assert_eq!((d.target.as_str(), d.keep_first, d.interval), ("", false, 3));
        let _ = std::fs::remove_dir_all(&dir);

        assert!(Config { client_id: "xyz".into(), ..sample() }.check().is_err());
        assert!(Config { seed: "00".into(), ..sample() }.check().is_err());
        assert!(Config { target: "bad name".into(), ..sample() }.check().is_err());
        assert!(Config { pairing: "hello".into(), ..sample() }.check().is_err());
        assert!(Config { interval: 0, ..sample() }.check().is_err());
        assert_eq!(unhex::<2>(&hex(&[0xab, 0x01])), Some([0xab, 0x01]));
    }
}
