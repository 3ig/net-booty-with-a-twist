//! What differs between Linux and Windows: naming the OS, restarting and
//! powering off, the firmware's variables, and running as a service.

use std::process::Command;

use anyhow::{Context, Result, bail};
use netbooty_cfg::proto::Action;

use crate::agent::Executor;

pub const SERVICE: &str = if cfg!(windows) { "NetBootyAgent" } else { "netbooty-agent" };

fn run(cmd: &mut Command) -> Result<()> {
    let shown = format!("{cmd:?}");
    let status = cmd.status().with_context(|| format!("running {shown}"))?;
    if !status.success() {
        bail!("{shown} failed ({status})");
    }
    Ok(())
}

/// At most `max` bytes of `s`, cut at a character boundary.
pub fn truncate(s: &str, max: usize) -> &str {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Restarts or powers off this machine.
pub struct System;

/// Logs what it would do; for `run --dry-run`.
pub struct DryRun;

impl Executor for DryRun {
    fn run(&mut self, action: Action) -> Result<()> {
        println!("[dry run] would {} now", action.name());
        Ok(())
    }
}

#[cfg(unix)]
mod imp {
    use super::*;
    use crate::firmware::Vars;
    use std::path::{Path, PathBuf};

    const INSTALLED: &str = "/usr/local/sbin/netbooty-agent";
    const UNIT: &str = "/etc/systemd/system/netbooty-agent.service";
    const GLOBAL_GUID: &str = "8be4df61-93ca-11d2-aa0d-00e098032b8c";
    /// Non-volatile, boot services, runtime: what BootOrder is stored with.
    const NV_BS_RT: u32 = 7;

    /// `PRETTY_NAME` (or `NAME`) from an os-release file.
    pub fn parse_os_release(text: &str) -> Option<String> {
        let field = |key: &str| {
            text.lines().find_map(|l| {
                let v = l.strip_prefix(key)?.strip_prefix('=')?.trim();
                Some(v.trim_matches(|c| c == '"' || c == '\'').to_string())
            })
        };
        field("PRETTY_NAME").or_else(|| field("NAME")).filter(|s| !s.is_empty())
    }

    pub fn os_name() -> String {
        std::fs::read_to_string("/etc/os-release")
            .ok()
            .and_then(|t| parse_os_release(&t))
            .unwrap_or_else(|| std::env::consts::OS.into())
    }

    pub fn hostname() -> String {
        std::fs::read_to_string("/proc/sys/kernel/hostname")
            .or_else(|_| std::fs::read_to_string("/etc/hostname"))
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    }

    /// The boot app's client ID, when it was installed with `netbooty-setup`.
    pub fn boot_app_client_id() -> Option<String> {
        let text = std::fs::read_to_string("/etc/netbooty/netbooty.toml").ok()?;
        let table: toml::Table = toml::from_str(&text).ok()?;
        Some(table.get("client-id")?.as_str()?.to_string())
    }

    impl Executor for System {
        fn run(&mut self, action: Action) -> Result<()> {
            match action {
                Action::Restart => super::run(Command::new("systemctl").arg("reboot")),
                Action::PowerOff => super::run(Command::new("systemctl").arg("poweroff")),
                Action::None => Ok(()),
            }
        }
    }

    /// efivarfs: each file is a 4-byte attribute word, then the data.
    pub struct EfiVars(pub PathBuf);

    impl EfiVars {
        fn file(&self, name: &str) -> PathBuf {
            self.0.join(format!("{name}-{GLOBAL_GUID}"))
        }
    }

    impl Vars for EfiVars {
        fn get(&self, name: &str) -> Result<Option<Vec<u8>>> {
            match std::fs::read(self.file(name)) {
                Ok(d) => Ok(d.get(4..).map(<[u8]>::to_vec)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e).with_context(|| format!("reading the firmware variable {name}")),
            }
        }

        fn set(&self, name: &str, data: &[u8]) -> Result<()> {
            let p = self.file(name);
            // Existing variables are immutable on efivarfs. Best effort:
            // plain directories (tests) have no such flag.
            let _ = Command::new("chattr").arg("-i").arg(&p).output();
            let mut bytes = NV_BS_RT.to_le_bytes().to_vec();
            bytes.extend_from_slice(data);
            std::fs::write(&p, bytes)
                .with_context(|| format!("writing the firmware variable {name} (are you root?)"))
        }
    }

    pub fn vars() -> Result<Box<dyn Vars>> {
        let dir = Path::new("/sys/firmware/efi/efivars");
        if !dir.is_dir() {
            bail!("this system was not booted with UEFI ({} is missing)", dir.display());
        }
        Ok(Box::new(EfiVars(dir.into())))
    }

    pub fn is_admin() -> bool {
        Command::new("id").arg("-u").output().is_ok_and(|o| o.stdout.trim_ascii() == b"0")
    }

    pub fn unit() -> String {
        format!(
            "[Unit]\n\
             Description=NetBooty agent (reports the running OS; restarts or powers off when the boot server says so)\n\
             Wants=network-online.target\n\
             After=network-online.target\n\
             \n\
             [Service]\n\
             ExecStart={INSTALLED} run\n\
             Restart=always\n\
             RestartSec=5\n\
             \n\
             [Install]\n\
             WantedBy=multi-user.target\n"
        )
    }

    pub fn install_service() -> Result<()> {
        if !Path::new("/run/systemd/system").is_dir() {
            bail!("systemd is not running here: start `netbooty-agent run` at boot yourself");
        }
        let me = std::env::current_exe()?;
        if me != Path::new(INSTALLED) {
            // Replace by rename, so a running agent keeps its old file.
            let tmp = format!("{INSTALLED}.new");
            std::fs::copy(&me, &tmp).with_context(|| format!("copying to {tmp}"))?;
            super::run(Command::new("chmod").args(["755", &tmp]))?;
            std::fs::rename(&tmp, INSTALLED).with_context(|| format!("installing {INSTALLED}"))?;
        }
        std::fs::write(UNIT, unit()).with_context(|| format!("writing {UNIT}"))?;
        super::run(Command::new("systemctl").arg("daemon-reload"))?;
        super::run(Command::new("systemctl").args(["enable", "--quiet", SERVICE]))?;
        super::run(Command::new("systemctl").args(["restart", SERVICE]))
    }

    pub fn uninstall_service() -> Result<()> {
        let _ = Command::new("systemctl").args(["disable", "--now", "--quiet", SERVICE]).status();
        for f in [UNIT, INSTALLED] {
            match std::fs::remove_file(f) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    return Err(e).with_context(|| format!("removing {f}"));
                }
                _ => {}
            }
        }
        let _ = Command::new("systemctl").arg("daemon-reload").status();
        Ok(())
    }

    pub fn service_state() -> String {
        Command::new("systemctl")
            .args(["is-active", SERVICE])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "unknown".into())
    }

    /// Run `body` as the service. On Linux systemd just runs the process.
    pub fn run_service(_body: fn(&std::sync::atomic::AtomicBool)) -> Result<()> {
        bail!("`service` is for the Windows service manager; use `run`")
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use crate::firmware::Vars;
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use windows_service::service::{
        ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus, ServiceType,
    };
    use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, LUID};
    use windows_sys::Win32::Security::{
        AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED,
        TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows_sys::Win32::System::WindowsProgramming::{
        GetFirmwareEnvironmentVariableExW, SetFirmwareEnvironmentVariableExW,
    };

    const GLOBAL_GUID: &str = "{8BE4DF61-93CA-11D2-AA0D-00E098032B8C}";
    const NV_BS_RT: u32 = 7;
    const ERROR_ENVVAR_NOT_FOUND: u32 = 203;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn reg_value(name: &str) -> Option<String> {
        let out = Command::new("reg")
            .args(["query", "HKLM\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion", "/v", name])
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        let line = text.lines().find(|l| l.trim_start().starts_with(name))?;
        Some(line.split("REG_SZ").nth(1)?.trim().to_string())
    }

    pub fn os_name() -> String {
        // ProductName still says "Windows 10" on Windows 11; the build tells.
        let build: u32 = reg_value("CurrentBuild").and_then(|b| b.parse().ok()).unwrap_or(0);
        match reg_value("ProductName") {
            Some(p) if build >= 22000 => p.replacen("Windows 10", "Windows 11", 1),
            Some(p) => p,
            None => "Windows".into(),
        }
    }

    pub fn hostname() -> String {
        std::env::var("COMPUTERNAME").unwrap_or_default().to_lowercase()
    }

    pub fn boot_app_client_id() -> Option<String> {
        None
    }

    impl Executor for System {
        fn run(&mut self, action: Action) -> Result<()> {
            match action {
                Action::Restart => super::run(Command::new("shutdown").args(["/r", "/t", "0"])),
                Action::PowerOff => super::run(Command::new("shutdown").args(["/s", "/t", "0"])),
                Action::None => Ok(()),
            }
        }
    }

    /// Reading and writing firmware variables needs
    /// SeSystemEnvironmentPrivilege, which administrators and SYSTEM hold
    /// but must switch on.
    fn enable_privilege() -> Result<()> {
        unsafe {
            let mut token: HANDLE = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token) == 0 {
                bail!("OpenProcessToken failed ({})", GetLastError());
            }
            let mut luid = LUID { LowPart: 0, HighPart: 0 };
            let name = wide("SeSystemEnvironmentPrivilege");
            let mut ok = LookupPrivilegeValueW(std::ptr::null(), name.as_ptr(), &mut luid) != 0;
            if ok {
                let tp = TOKEN_PRIVILEGES {
                    PrivilegeCount: 1,
                    Privileges: [LUID_AND_ATTRIBUTES { Luid: luid, Attributes: SE_PRIVILEGE_ENABLED }],
                };
                AdjustTokenPrivileges(token, 0, &tp, 0, std::ptr::null_mut(), std::ptr::null_mut());
                // Succeeds even when the privilege is not held; the error code tells.
                ok = GetLastError() == 0;
            }
            CloseHandle(token);
            if !ok {
                bail!("could not enable SeSystemEnvironmentPrivilege (run as administrator)");
            }
        }
        Ok(())
    }

    pub struct FirmwareVars;

    impl Vars for FirmwareVars {
        fn get(&self, name: &str) -> Result<Option<Vec<u8>>> {
            let (n, g) = (wide(name), wide(GLOBAL_GUID));
            let mut buf = vec![0u8; 8192];
            let mut attrs = 0u32;
            let len = unsafe {
                GetFirmwareEnvironmentVariableExW(
                    n.as_ptr(),
                    g.as_ptr(),
                    buf.as_mut_ptr().cast(),
                    buf.len() as u32,
                    &mut attrs,
                )
            };
            if len == 0 {
                return match unsafe { GetLastError() } {
                    ERROR_ENVVAR_NOT_FOUND => Ok(None),
                    e => bail!("reading the firmware variable {name} failed ({e})"),
                };
            }
            buf.truncate(len as usize);
            Ok(Some(buf))
        }

        fn set(&self, name: &str, data: &[u8]) -> Result<()> {
            let (n, g) = (wide(name), wide(GLOBAL_GUID));
            let ok = unsafe {
                SetFirmwareEnvironmentVariableExW(
                    n.as_ptr(),
                    g.as_ptr(),
                    data.as_ptr().cast(),
                    data.len() as u32,
                    NV_BS_RT,
                )
            };
            if ok == 0 {
                bail!("writing the firmware variable {name} failed ({})", unsafe { GetLastError() });
            }
            Ok(())
        }
    }

    pub fn vars() -> Result<Box<dyn Vars>> {
        enable_privilege()?;
        Ok(Box::new(FirmwareVars))
    }

    pub fn is_admin() -> bool {
        // `net session` only succeeds in an elevated process.
        Command::new("net").arg("session").output().is_ok_and(|o| o.status.success())
    }

    fn installed() -> PathBuf {
        let base = std::env::var_os("ProgramFiles").unwrap_or_else(|| "C:\\Program Files".into());
        Path::new(&base).join("NetBooty").join("netbooty-agent.exe")
    }

    fn sc(args: &[&str]) -> Result<()> {
        super::run(Command::new("sc.exe").args(args).stdout(std::process::Stdio::null()))
    }

    pub fn install_service() -> Result<()> {
        let dest = installed();
        let me = std::env::current_exe()?;
        // Stop a running one first: its file cannot be replaced while it runs.
        let _ = Command::new("sc.exe").args(["stop", SERVICE]).output();
        std::thread::sleep(Duration::from_secs(1));
        if me != dest {
            std::fs::create_dir_all(dest.parent().unwrap())?;
            std::fs::copy(&me, &dest).with_context(|| format!("copying to {}", dest.display()))?;
        }
        let bin = format!("\"{}\" service", dest.display());
        if Command::new("sc.exe").args(["query", SERVICE]).output().is_ok_and(|o| o.status.success()) {
            sc(&["config", SERVICE, "binPath=", &bin, "start=", "auto"])?;
        } else {
            sc(&["create", SERVICE, "binPath=", &bin, "start=", "auto", "DisplayName=", "NetBooty agent"])?;
        }
        let _ = sc(&[
            "description",
            SERVICE,
            "Reports the running OS to the NetBooty boot server; restarts or powers off this PC when it says so.",
        ]);
        let _ = sc(&[
            "failure",
            SERVICE,
            "reset=",
            "86400",
            "actions=",
            "restart/5000/restart/5000/restart/60000",
        ]);
        sc(&["start", SERVICE])
    }

    pub fn uninstall_service() -> Result<()> {
        let _ = Command::new("sc.exe").args(["stop", SERVICE]).output();
        std::thread::sleep(Duration::from_secs(1));
        let _ = Command::new("sc.exe").args(["delete", SERVICE]).output();
        let dest = installed();
        if std::env::current_exe().ok().as_deref() != Some(dest.as_path()) {
            let _ = std::fs::remove_file(&dest);
            let _ = std::fs::remove_dir(dest.parent().unwrap());
        }
        Ok(())
    }

    pub fn service_state() -> String {
        let out = Command::new("sc.exe").args(["query", SERVICE]).output();
        let text = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
        text.lines()
            .find(|l| l.contains("STATE"))
            .and_then(|l| l.split_whitespace().last())
            .map_or_else(|| "not installed".into(), str::to_lowercase)
    }

    static BODY: std::sync::OnceLock<fn(&AtomicBool)> = std::sync::OnceLock::new();
    static STOP: AtomicBool = AtomicBool::new(false);

    windows_service::define_windows_service!(ffi_service_main, service_main);

    fn service_main(_args: Vec<OsString>) {
        let status = |state, accept| ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: state,
            controls_accepted: accept,
            exit_code: ServiceExitCode::Win32(0),
            checkpoint: 0,
            wait_hint: Duration::from_secs(5),
            process_id: None,
        };
        let handler = service_control_handler::register(SERVICE, |control| match control {
            ServiceControl::Stop | ServiceControl::Shutdown | ServiceControl::Preshutdown => {
                STOP.store(true, Ordering::Relaxed);
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            _ => ServiceControlHandlerResult::NotImplemented,
        });
        let Ok(handler) = handler else { return };
        let accept = ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN;
        let _ = handler.set_service_status(status(ServiceState::Running, accept));
        if let Some(body) = BODY.get() {
            body(&STOP);
        }
        let _ = handler.set_service_status(status(ServiceState::Stopped, ServiceControlAccept::empty()));
    }

    /// Hand the process to the Windows service manager and run `body` until
    /// it asks the service to stop.
    pub fn run_service(body: fn(&AtomicBool)) -> Result<()> {
        let _ = BODY.set(body);
        windows_service::service_dispatcher::start(SERVICE, ffi_service_main)
            .context("starting as a Windows service (this command is for the service manager; use `run`)")
    }
}

pub use imp::*;

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::firmware::Vars;

    #[test]
    fn os_release_names() {
        let text = "NAME=\"CachyOS Linux\"\nPRETTY_NAME=\"CachyOS\"\nID=cachyos\n";
        assert_eq!(parse_os_release(text).as_deref(), Some("CachyOS"));
        assert_eq!(parse_os_release("NAME='Alpine Linux'\n").as_deref(), Some("Alpine Linux"));
        assert_eq!(parse_os_release("ID=x\n"), None);
        assert_eq!(truncate("Größe", 3), "Gr");
        assert!(unit().contains("ExecStart=/usr/local/sbin/netbooty-agent run"));
    }

    #[test]
    fn efivarfs_layout() {
        let dir = std::env::temp_dir().join(format!("nba-efi-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let v = EfiVars(dir.clone());
        assert_eq!(v.get("BootOrder").unwrap(), None);
        v.set("BootOrder", &[7, 0, 1, 0]).unwrap();
        let raw = std::fs::read(dir.join("BootOrder-8be4df61-93ca-11d2-aa0d-00e098032b8c")).unwrap();
        assert_eq!(raw, [7, 0, 0, 0, 7, 0, 1, 0]);
        assert_eq!(v.get("BootOrder").unwrap(), Some(vec![7, 0, 1, 0]));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
