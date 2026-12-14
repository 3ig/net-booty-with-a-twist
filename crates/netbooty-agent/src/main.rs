//! NetBooty agent: runs inside an installed OS, tells the boot server which
//! OS is running, and restarts or powers off the PC when the server says so.
//!
//! It makes outbound UDP requests only and acts only on replies signed by
//! the paired server. It never chooses what boots next: to switch OS the
//! server stores a one-time choice and asks for a restart.

mod agent;
mod config;
mod firmware;
mod platform;

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use netbooty_cfg::pairing::fingerprint;
use netbooty_cfg::proto;

use config::{Config, hex};

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    /// Settings file (default: /etc/netbooty/agent.toml, or %ProgramData%\NetBooty\agent.toml).
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Pair with a NetBooty server and start the agent as a service.
    Install {
        /// The pairing code from the server's web page.
        code: String,
        /// This PC's ID on the server (32 hex digits), as shown on its web
        /// page. Default: the boot app's ID if it is installed here, else a
        /// new one, which then shows up on the server for approval.
        #[arg(long)]
        id: Option<String>,
        /// The boot target this OS is, e.g. `windows` (multi-boot PCs only).
        #[arg(long)]
        target: Option<String>,
        /// Keep the boot app first in the firmware's boot order.
        #[arg(long)]
        keep_first: bool,
        /// Don't ask to confirm the server's fingerprint.
        #[arg(long)]
        yes: bool,
        /// Only write the settings; don't install or start the service.
        #[arg(long)]
        no_service: bool,
    },
    /// Run the agent in the foreground.
    Run {
        /// Log restart and power-off commands instead of carrying them out,
        /// and leave the boot order alone.
        #[arg(long)]
        dry_run: bool,
    },
    /// Show the settings and whether the service runs.
    Status,
    /// Stop and remove the service and the settings.
    Uninstall,
    /// Entry point for the Windows service manager.
    #[command(hide = true)]
    Service,
}

static CONFIG_PATH: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

fn config_path() -> PathBuf {
    CONFIG_PATH.get().cloned().unwrap_or_else(Config::path)
}

fn settings(c: &Config) -> Result<agent::Settings> {
    let p = c.pairing()?;
    Ok(agent::Settings {
        client_id: c.client_id()?,
        seed: c.seed()?,
        keys: p.keys,
        server: p.server.map(Into::into),
        port: p.port,
        target: c.target.clone(),
        os: platform::truncate(&platform::os_name(), proto::MAX_OS).to_string(),
        hostname: platform::truncate(&platform::hostname(), proto::MAX_HOSTNAME).to_string(),
        keeps_order: c.keep_first,
        interval: Duration::from_secs(c.interval),
    })
}

fn keep_first() {
    match platform::vars().and_then(|v| firmware::keep_first(v.as_ref())) {
        Ok(Some(n)) => println!("moved NetBooty (Boot{n:04X}) back to the front of the boot order"),
        Ok(None) => {}
        Err(e) => eprintln!("boot order not checked: {e:#}"),
    }
}

fn run(stop: &AtomicBool, dry_run: bool) -> Result<()> {
    let c = Config::load(&config_path())?;
    let s = settings(&c)?;
    println!(
        "netbooty-agent {}: {} as {}{}",
        env!("CARGO_PKG_VERSION"),
        if s.os.is_empty() { "this OS" } else { &s.os },
        &c.client_id[..12.min(c.client_id.len())],
        if dry_run { " (dry run)" } else { "" }
    );
    let keep = c.keep_first && !dry_run;
    if keep {
        keep_first();
    }
    let mut before = || {
        if keep {
            keep_first();
        }
    };
    let mut a = agent::Agent::new(s)?;
    if dry_run {
        a.run(&mut platform::DryRun, stop, &mut before);
    } else {
        a.run(&mut platform::System, stop, &mut before);
    }
    Ok(())
}

/// The Windows service body: errors can only go to stderr.
fn service_body(stop: &AtomicBool) {
    if let Err(e) = run(stop, false) {
        eprintln!("netbooty-agent: {e:#}");
    }
}

fn confirm(question: &str) -> Result<bool> {
    print!("{question} [y/N] ");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(matches!(line.trim(), "y" | "Y" | "yes"))
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("getrandom: {e}"))?;
    Ok(b)
}

fn install(
    code: String,
    id: Option<String>,
    target: Option<String>,
    keep_first: bool,
    yes: bool,
    no_service: bool,
) -> Result<()> {
    let path = config_path();
    let old = Config::load(&path).ok();
    let (old_id, new_id) = (old.as_ref().map(|c| c.client_id.clone()), id.is_some());
    let client_id = match id.or(old_id).or_else(platform::boot_app_client_id) {
        Some(id) => id.trim().to_ascii_lowercase(),
        None => hex(&random::<16>()?),
    };
    let c = Config {
        pairing: code.trim().to_string(),
        client_id,
        // A reinstall keeps the key the server already trusts.
        seed: match &old {
            Some(o) => o.seed.clone(),
            None => hex(&random::<32>()?),
        },
        target: target.or_else(|| old.as_ref().map(|o| o.target.clone())).unwrap_or_default(),
        keep_first: keep_first || old.as_ref().is_some_and(|o| o.keep_first),
        interval: old.as_ref().map_or(3, |o| o.interval),
    };
    c.check()?;
    let p = c.pairing()?;
    let fps: Vec<String> = p.keys.iter().map(fingerprint).collect();
    println!("Server key fingerprint: {}", fps.join(" / "));
    println!("Check that it matches the one on the server's web page.");
    if !yes && !confirm("Does it match?")? {
        bail!("not installed");
    }
    if !no_service && !platform::is_admin() {
        bail!(
            "installing the service needs {}",
            if cfg!(windows) { "an elevated prompt (Run as administrator)" } else { "root (use sudo)" }
        );
    }
    c.save(&path)?;
    println!("wrote {}", path.display());
    println!("PC id {}, agent key {}", c.client_id, &hex(&proto::public_key(&c.seed()?))[..16]);
    if no_service {
        println!("Not installing the service. Try it with: netbooty-agent run --dry-run");
    } else {
        platform::install_service()?;
        println!("The {} service is running.", platform::SERVICE);
    }
    if old.is_none() || new_id {
        println!("If this PC is not on the server yet, approve it on the server's web page.");
    }
    Ok(())
}

fn status() -> Result<()> {
    let path = config_path();
    let c = Config::load(&path)?;
    let p = c.pairing()?;
    println!("settings:    {}", path.display());
    println!("PC id:       {}", c.client_id);
    println!("agent key:   {}", hex(&proto::public_key(&c.seed()?)));
    println!(
        "server:      {} port {} (fingerprint {})",
        p.server.map_or("broadcast".into(), |ip| std::net::Ipv4Addr::from(ip).to_string()),
        p.port,
        p.keys.iter().map(fingerprint).collect::<Vec<_>>().join(" / ")
    );
    println!(
        "running OS:  {}{}",
        platform::os_name(),
        if c.target.is_empty() { String::new() } else { format!(" (target {})", c.target) }
    );
    println!("boot order:  {}", if c.keep_first { "keeps NetBooty first" } else { "not managed" });
    println!("service:     {}", platform::service_state());
    Ok(())
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    if let Some(p) = cli.config {
        let _ = CONFIG_PATH.set(p);
    }
    match cli.cmd {
        Cmd::Install { code, id, target, keep_first, yes, no_service } => {
            install(code, id, target, keep_first, yes, no_service)
        }
        Cmd::Run { dry_run } => {
            static STOP: AtomicBool = AtomicBool::new(false);
            ctrlc::set_handler(|| STOP.store(true, Ordering::Relaxed))
                .context("installing the signal handler")?;
            run(&STOP, dry_run)
        }
        Cmd::Status => status(),
        Cmd::Uninstall => {
            if !platform::is_admin() {
                bail!(
                    "uninstalling needs {}",
                    if cfg!(windows) { "an elevated prompt" } else { "root (use sudo)" }
                );
            }
            platform::uninstall_service()?;
            let path = config_path();
            match std::fs::remove_file(&path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
            println!(
                "Removed the service and {}. The PC stays on the server until you remove it there.",
                path.display()
            );
            Ok(())
        }
        Cmd::Service => platform::run_service(service_body),
    }
}
