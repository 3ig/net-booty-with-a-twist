//! The web page and the JSON API: pairing, approving PCs, choosing what
//! they boot, waking, restarting and powering them off.
//!
//! The page is static (`static/index.html` + `app.js`, built into the
//! binary) and works through the JSON API. Requests are handled by
//! [`App::handle`], which knows nothing about sockets; [`serve`] puts it
//! behind an HTTP listener.

use std::collections::HashMap;
use std::io::Read;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::edit::{Changes, Error, Res, bad, token_hex};
use crate::power::{AgentView, Monitor, Pc, PowerView, agent_view};
use crate::store::{REQUEST_TTL_SECS, Store};

const SESSION_SECS: u64 = 12 * 3600;
const COOKIE: &str = "netbooty_session";
const MAX_BODY: usize = 65536;
const WORKERS: usize = 8;
const CSP: &str = "default-src 'self'; frame-ancestors 'none'; form-action 'self'; base-uri 'none'";

const HTML: &str = "text/html; charset=utf-8";
const TEXT: &str = "text/plain; charset=utf-8";
const JSON: &str = "application/json";

/// The page's files: name, content type, content.
const STATIC: &[(&str, &str, &[u8])] = &[
    ("index.html", HTML, include_bytes!("../static/index.html")),
    ("app.js", "text/javascript; charset=utf-8", include_bytes!("../static/app.js")),
    ("app.css", "text/css; charset=utf-8", include_bytes!("../static/app.css")),
    ("favicon.svg", "image/svg+xml", include_bytes!("../static/favicon.svg")),
    ("manifest.webmanifest", "application/manifest+json", include_bytes!("../static/manifest.webmanifest")),
    ("icon-180.png", "image/png", include_bytes!("../static/icon-180.png")),
    ("icon-192.png", "image/png", include_bytes!("../static/icon-192.png")),
    ("icon-512.png", "image/png", include_bytes!("../static/icon-512.png")),
];

fn static_file(name: &str) -> Option<Resp> {
    STATIC.iter().find(|f| f.0 == name).map(|f| Resp::new(200, f.1, f.2.to_vec()))
}

pub struct Req {
    pub method: String,
    /// Without the query string.
    pub path: String,
    /// Header names in lower case.
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
    pub peer: String,
}

impl Req {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }
}

pub struct Resp {
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

impl Resp {
    fn new(status: u16, content_type: &str, body: impl Into<Vec<u8>>) -> Self {
        Self { status, headers: vec![("Content-Type", content_type.into())], body: body.into() }
    }

    fn json(status: u16, value: Value) -> Self {
        Self::new(status, JSON, value.to_string())
    }

    fn redirect(to: &str) -> Self {
        let mut r = Self::new(303, TEXT, "");
        r.headers.push(("Location", to.into()));
        r
    }

    fn with(mut self, name: &'static str, value: String) -> Self {
        self.headers.push((name, value));
        self
    }
}

/// Compares every byte whatever the first difference, so the time taken
/// does not tell how much of a password or token was right.
fn same(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    for i in 0..a.len().max(b.len()) {
        diff |= usize::from(a.get(i).copied().unwrap_or(0) ^ b.get(i).copied().unwrap_or(0));
    }
    diff == 0
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// One field of an `application/x-www-form-urlencoded` body.
fn form_field(body: &[u8], name: &str) -> Option<String> {
    let text = std::str::from_utf8(body).ok()?;
    let value = text.split('&').find_map(|pair| pair.split_once('=').filter(|(k, _)| *k == name))?.1;
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' => {
                let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 2;
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8(out).ok()
}

fn login_page(error: &str) -> String {
    let err = if error.is_empty() {
        String::new()
    } else {
        format!("<p class=err role=alert>{}</p>", escape(error))
    };
    format!(
        "<!doctype html><html lang=en><head><meta charset=utf-8>
<meta name=viewport content='width=device-width,initial-scale=1'><title>NetBooty</title>
<link rel=icon href=/static/favicon.svg><link rel=manifest href=/static/manifest.webmanifest>
<link rel=apple-touch-icon href=/static/icon-180.png>
<meta name=theme-color content=#f3f4f7 media='(prefers-color-scheme: light)'>
<meta name=theme-color content=#0d0f12 media='(prefers-color-scheme: dark)'>
<link rel=stylesheet href=/static/app.css></head><body class=login-page><main class=login>
<h1 class=brand><span class=brand-mark><svg class=icon viewBox='0 0 24 24' aria-hidden=true><path d='M12 3v9'/>
<path d='M6.3 6.8a8 8 0 1 0 11.4 0'/></svg></span><span>NetBooty</span></h1>
<p class=lead>Wake, restart and switch the PCs on your network</p>{err}
<form method=post action=/login class=stack>
<input type=password name=password placeholder=Password aria-label=Password autocomplete=current-password autofocus required>
<button class=primary>Log in</button></form></main></body></html>"
    )
}

/// The pairing code, pointing at the address this page was reached at when
/// the server only auto-detected its own address (which can be a
/// container-internal one). An explicitly configured address wins.
fn pairing_code(code: &str, configured: bool, host: Option<&str>) -> String {
    if configured {
        return code.into();
    }
    let hostname = host.unwrap_or("").rsplit_once(':').map_or(host.unwrap_or(""), |(h, _)| h);
    match hostname.parse::<Ipv4Addr>() {
        Ok(ip) if !ip.is_loopback() && !ip.is_unspecified() => {
            let mut parts: Vec<String> = code.split(':').take(4).map(str::to_string).collect();
            parts.push(ip.to_string());
            parts.join(":")
        }
        _ => code.into(),
    }
}

/// A PC with everything the page shows about it.
struct View {
    pc: Pc,
    power: PowerView,
    agent: Option<AgentView>,
}

impl View {
    // What the PC can do; these decide which buttons the page shows.
    /// A MAC address is known: Wake-on-LAN.
    fn can_wake(&self) -> bool {
        self.pc.mac.is_some()
    }
    /// It has boot targets: choose the OS.
    fn has_boot_app(&self) -> bool {
        !self.pc.targets.is_empty()
    }
    /// Its agent is connected: restart, power off.
    fn has_agent(&self) -> bool {
        self.agent.as_ref().is_some_and(AgentView::usable)
    }

    fn json(&self, now: u64) -> Value {
        let pc = &self.pc;
        let done = pc.agent.as_ref().map_or("", |a| a.done.as_str());
        let command =
            pc.command.as_ref().filter(|c| c.id != done && now < c.expires).map(|c| c.action.clone());
        json!({
            "id": pc.id, "name": pc.name, "targets": pc.targets, "choice": pc.choice, "once": pc.once,
            "last_seen": pc.last_seen, "from": pc.from, "last_answer": pc.last_answer,
            "mac": pc.mac, "ip": pc.ip,
            "power": self.power, "agent": self.agent, "command": command,
            "abilities": {"wake": self.can_wake(), "boot_app": self.has_boot_app(), "agent": self.has_agent()},
        })
    }
}

fn opt_str<'a>(data: &'a Value, key: &str) -> Res<Option<&'a str>> {
    match data.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(_) => bad(format!("{key} must be text")),
    }
}

fn opt_targets(data: &Value) -> Res<Option<Vec<String>>> {
    match data.get("targets") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(a)) => a
            .iter()
            .map(|t| {
                t.as_str().map(str::trim).ok_or_else(|| Error::Bad("targets must be a list of names".into()))
            })
            .filter(|t| !matches!(t, Ok("")))
            .map(|t| t.map(str::to_string))
            .collect::<Res<Vec<_>>>()
            .map(Some),
        Some(_) => bad("targets must be a list"),
    }
}

pub struct App {
    pub ch: Changes,
    pub monitor: Monitor,
    password: String,
    api_token: Option<String>,
    /// Session token -> when it ends. Sessions end when the server restarts.
    sessions: Mutex<HashMap<String, u64>>,
}

impl App {
    pub fn new(store: Store, monitor: Monitor, password: String, api_token: Option<String>) -> Self {
        Self { ch: Changes::new(store), monitor, password, api_token, sessions: Mutex::new(HashMap::new()) }
    }

    fn sessions(&self) -> std::sync::MutexGuard<'_, HashMap<String, u64>> {
        self.sessions.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn views(&self) -> Res<Vec<View>> {
        let state = self.ch.store.state()?;
        let status = self.ch.store.status()?;
        let now = self.monitor.now();
        let mut out: Vec<View> = state
            .clients
            .iter()
            .map(|(id, c)| {
                let pc = Pc::new(id, c, status.clients.get(id));
                View { power: self.monitor.snapshot(&pc), agent: agent_view(&pc, now), pc }
            })
            .collect();
        out.sort_by(|a, b| a.pc.name.cmp(&b.pc.name));
        Ok(out)
    }

    fn view(&self, cid: &str) -> Res<View> {
        // An agent that connected a moment ago counts, also before the page's next refresh.
        self.monitor.trust_first_agents(&self.ch)?;
        self.views()?.into_iter().find(|v| v.pc.id == cid).ok_or_else(|| Error::Bad("no such PC".into()))
    }

    /// Queue a restart or power off; needs the PC's agent to be connected.
    fn command(&self, cid: &str, action: &str) -> Res<&'static str> {
        let v = self.view(cid)?;
        if !v.has_agent() {
            let why = if v.agent.is_some() {
                "its agent is not connected"
            } else {
                "it has no agent (install netbooty-agent on it)"
            };
            let what = if action == "restart" { "restart" } else { "power off" };
            return Err(Error::Unsupported(format!("cannot {what} {}: {why}", v.pc.name)));
        }
        if action == "restart"
            && let Some(running) = v.agent.as_ref().and_then(|a| a.target.as_deref())
            && v.pc.targets.iter().any(|t| t.eq_ignore_ascii_case(running))
        {
            // Restart means "the same OS again", whatever the PC boots by
            // default; switching is what `boot` is for.
            self.ch.set_once(cid, Some(running))?;
        }
        self.ch.set_command(cid, action)?;
        Ok(if action == "restart" { "restarting" } else { "stopping" })
    }

    /// Get the PC running `target`, from whatever state it is in. Returns
    /// (result, message): result is one of `already`, `restarting` (its
    /// agent restarts it into the target), `waking` (it was off) and
    /// `pending` (it is on without an agent: the choice waits for its next
    /// boot).
    fn boot(&self, cid: &str, target: Option<&str>) -> Res<(&'static str, String)> {
        let v = self.view(cid)?;
        let name = &v.pc.name;
        if !v.has_boot_app() {
            return Err(Error::Unsupported(format!(
                "{name} has no boot targets (the boot app is not installed on it)"
            )));
        }
        let Some(target) = target.filter(|t| v.pc.targets.iter().any(|x| x.eq_ignore_ascii_case(t))) else {
            return bad(format!(
                "{name} has no target {:?} (targets: {})",
                target.unwrap_or(""),
                v.pc.targets.join(", ")
            ));
        };
        if v.has_agent() {
            let running = v.agent.as_ref().and_then(|a| a.target.as_deref()).unwrap_or("");
            if running.eq_ignore_ascii_case(target) {
                return Ok(("already", format!("{name} is already running {target}")));
            }
            self.ch.set_once(cid, Some(target))?;
            self.ch.set_command(cid, "restart")?;
            return Ok(("restarting", format!("{name} is restarting into {target}")));
        }
        if matches!(v.power.state.as_str(), "on" | "restarting" | "stopping") {
            self.ch.set_once(cid, Some(target))?;
            return Ok((
                "pending",
                format!("{name} is on and has no agent: it boots {target} at its next restart"),
            ));
        }
        self.monitor.wake(&self.ch, cid, Some(target))?;
        Ok(("waking", format!("Waking {name} into {target}")))
    }

    /// Pending pairing requests, newest first; `match` names the PC already
    /// listed with the MAC address the request came from, if there is one.
    fn requests(&self) -> Res<Vec<Value>> {
        let state = self.ch.store.state()?;
        let now = self.monitor.now();
        let mut reqs: Vec<_> = self
            .ch
            .store
            .requests()?
            .requests
            .into_iter()
            .filter(|(id, r)| {
                !state.clients.contains_key(id)
                    && !state.dismissed.contains(id)
                    && now.saturating_sub(r.last_seen) <= REQUEST_TTL_SECS
            })
            .collect();
        reqs.sort_by_key(|r| std::cmp::Reverse(r.1.last_seen));
        Ok(reqs
            .into_iter()
            .map(|(id, r)| {
                let mac = (self.monitor.arp)(&r.from);
                let found = mac.and_then(|m| {
                    state.clients.iter().find(|(_, c)| c.mac.as_deref() == Some(&m)).map(|(id, _)| id.clone())
                });
                json!({"id": id, "first_seen": r.first_seen, "last_seen": r.last_seen, "from": r.from,
                       "hostname": r.hostname, "targets": r.targets, "match": found})
            })
            .collect())
    }

    fn code(&self, host: Option<&str>) -> Res<(Option<String>, Vec<String>)> {
        Ok(match self.ch.store.public()? {
            Some(p) => (Some(pairing_code(&p.pairing_code, p.server_ip_configured, host)), p.fingerprints),
            None => (None, Vec::new()),
        })
    }

    /// `Some(true/false)` for a Bearer token when one is configured, `None` without one.
    fn bearer(&self, req: &Req) -> Option<bool> {
        let token = self.api_token.as_deref()?;
        let given = req.header("authorization")?.strip_prefix("Bearer ")?;
        Some(same(given.trim().as_bytes(), token.as_bytes()))
    }

    fn logged_in(&self, req: &Req) -> bool {
        let Some(cookies) = req.header("cookie") else {
            return false;
        };
        let token = cookies.split(';').filter_map(|c| c.trim().split_once('=')).find(|(k, _)| *k == COOKIE);
        let now = crate::store::now();
        let mut sessions = self.sessions();
        sessions.retain(|_, end| *end > now);
        token.is_some_and(|(_, t)| sessions.contains_key(t))
    }

    pub fn handle(&self, req: &Req) -> Resp {
        let mut resp = self.route(req);
        for (name, value) in [
            ("Cache-Control", "no-store"),
            ("X-Frame-Options", "DENY"),
            ("X-Content-Type-Options", "nosniff"),
            ("Content-Security-Policy", CSP),
        ] {
            resp.headers.push((name, value.into()));
        }
        if req.method != "GET" || resp.status >= 400 {
            eprintln!("{} {} {} {}", req.peer, req.method, req.path, resp.status);
        }
        resp
    }

    fn route(&self, req: &Req) -> Resp {
        let api = req.path.starts_with("/api/");
        let read_only = matches!(req.method.as_str(), "GET" | "HEAD" | "OPTIONS");
        // Cookie-authenticated changes must come from this site (cookies
        // are also SameSite=Strict). Bearer-token clients are not browsers.
        if !read_only
            && self.bearer(req) != Some(true)
            && let Some(origin) = req.header("origin")
        {
            let netloc =
                origin.split_once("://").map_or(origin, |(_, rest)| rest).split('/').next().unwrap_or("");
            if Some(netloc) != req.header("host") {
                return if api {
                    Resp::json(403, json!({"error": "cross-site request refused"}))
                } else {
                    Resp::new(403, TEXT, "Cross-site request refused.\n")
                };
            }
        }
        if api {
            return self.api(req);
        }
        let get = matches!(req.method.as_str(), "GET" | "HEAD");
        match (req.method.as_str(), req.path.as_str()) {
            (_, "/healthz") if get => Resp::new(200, TEXT, "ok\n"),
            (_, "/login") if get => Resp::new(200, HTML, login_page("")),
            ("POST", "/login") => {
                let given = form_field(&req.body, "password").unwrap_or_default();
                if !same(given.as_bytes(), self.password.as_bytes()) {
                    // Slows down guessing.
                    #[cfg(not(test))]
                    std::thread::sleep(Duration::from_secs(1));
                    return Resp::new(401, HTML, login_page("Wrong password."));
                }
                let token = token_hex(32);
                self.sessions().insert(token.clone(), crate::store::now() + SESSION_SECS);
                Resp::redirect("/").with(
                    "Set-Cookie",
                    format!("{COOKIE}={token}; Path=/; Max-Age={SESSION_SECS}; HttpOnly; SameSite=Strict"),
                )
            }
            ("POST", "/logout") => {
                if let Some(cookies) = req.header("cookie") {
                    for (k, v) in cookies.split(';').filter_map(|c| c.trim().split_once('=')) {
                        if k == COOKIE {
                            self.sessions().remove(v);
                        }
                    }
                }
                Resp::redirect("/login")
                    .with("Set-Cookie", format!("{COOKIE}=; Path=/; Max-Age=0; HttpOnly; SameSite=Strict"))
            }
            (_, "/") if get => {
                if !self.logged_in(req) {
                    return Resp::redirect("/login");
                }
                static_file("index.html").expect("index.html is built in")
            }
            (_, "/pairing.txt") if get => {
                if !self.logged_in(req) {
                    return Resp::redirect("/login");
                }
                match self.code(req.header("host")) {
                    Ok((code, _)) => Resp::new(200, TEXT, format!("{}\n", code.unwrap_or_default())),
                    Err(e) => Resp::new(500, TEXT, format!("{}\n", e.message())),
                }
            }
            (_, path) if get && path.starts_with("/static/") => {
                static_file(&path["/static/".len()..]).unwrap_or_else(|| Resp::new(404, TEXT, "Not found.\n"))
            }
            _ => Resp::new(404, TEXT, "Not found.\n"),
        }
    }

    fn api(&self, req: &Req) -> Resp {
        let allowed = match self.bearer(req) {
            Some(ok) => ok,
            None => self.logged_in(req),
        };
        if !allowed {
            return Resp::json(401, json!({"error": "unauthorized"}));
        }
        match self.api_call(req) {
            Ok(Some(value)) => Resp::json(200, value),
            Ok(None) => Resp::json(404, json!({"error": "not found"})),
            Err(Error::Unsupported(m)) => Resp::json(409, json!({"error": m})),
            Err(Error::Bad(m)) => Resp::json(400, json!({"error": m})),
        }
    }

    fn api_call(&self, req: &Req) -> Res<Option<Value>> {
        let ch = &self.ch;
        let parts: Vec<&str> = req.path["/api/".len()..].trim_matches('/').split('/').collect();
        let data: Value = if req.method == "POST" && !req.body.is_empty() {
            serde_json::from_slice(&req.body)
                .or_else(|e| bad(format!("the request body is not JSON: {e}")))?
        } else {
            json!({})
        };
        if !data.is_object() {
            return bad("the request body must be a JSON object");
        }
        let done = Ok(Some(json!({"ok": true})));
        match (req.method.as_str(), parts.as_slice()) {
            ("GET", ["state"]) => {
                self.monitor.trust_first_agents(ch)?;
                let now = self.monitor.now();
                let (code, fingerprints) = self.code(req.header("host"))?;
                let pcs: Vec<Value> = self.views()?.iter().map(|v| v.json(now)).collect();
                Ok(Some(json!({
                    "now": now, "pcs": pcs, "requests": self.requests()?,
                    "pairing": {"code": code, "fingerprints": fingerprints},
                })))
            }
            ("POST", ["pcs"]) => {
                let name = opt_str(&data, "name")?.unwrap_or("").trim();
                let id = ch.add_pc(name, opt_str(&data, "mac")?.unwrap_or(""), opt_str(&data, "ip")?)?;
                Ok(Some(json!({"ok": true, "id": id})))
            }
            ("POST", ["pcs", key, "boot"]) => {
                let (result, message) =
                    self.boot(&ch.find_pc(key)?, data.get("target").and_then(Value::as_str))?;
                Ok(Some(json!({"ok": true, "result": result, "message": message})))
            }
            ("POST", ["pcs", key, "restart"]) => {
                Ok(Some(json!({"ok": true, "result": self.command(&ch.find_pc(key)?, "restart")?})))
            }
            ("POST", ["pcs", key, "off"]) => {
                Ok(Some(json!({"ok": true, "result": self.command(&ch.find_pc(key)?, "poweroff")?})))
            }
            ("POST", ["pcs", key, "ip"]) => {
                ch.set_ip(&ch.find_pc(key)?, opt_str(&data, "ip")?, false)?;
                done
            }
            ("POST", ["pcs", key, "mac"]) => {
                ch.set_mac(&ch.find_pc(key)?, opt_str(&data, "mac")?, false)?;
                done
            }
            ("POST", ["pcs", key, "agent", "accept"]) => {
                let cid = ch.find_pc(key)?;
                let new = self.view(&cid)?.agent.and_then(|a| a.new_key);
                let given = opt_str(&data, "key")?;
                match new {
                    Some(new) if given.is_none_or(|g| g == new) => ch.trust_agent(&cid, &new, false)?,
                    _ => return bad("no new agent key is waiting for this PC"),
                }
                done
            }
            ("POST", ["pcs", key, "agent", "forget"]) => {
                ch.forget_agents(&ch.find_pc(key)?)?;
                done
            }
            ("POST", ["pcs", key, "choice"]) => {
                ch.set_choice(&ch.find_pc(key)?, opt_str(&data, "target")?)?;
                done
            }
            ("POST", ["pcs", key, "once"]) => {
                ch.set_once(&ch.find_pc(key)?, opt_str(&data, "target")?)?;
                done
            }
            ("POST", ["pcs", key, "wake"]) => {
                self.monitor.wake(ch, &ch.find_pc(key)?, opt_str(&data, "target")?)?;
                done
            }
            ("POST", ["pcs", key]) => {
                ch.edit(&ch.find_pc(key)?, opt_str(&data, "name")?.map(str::trim), opt_targets(&data)?)?;
                done
            }
            ("DELETE", ["pcs", key]) => {
                ch.remove(&ch.find_pc(key)?)?;
                done
            }
            ("POST", ["requests", cid, "approve"]) => {
                let merge =
                    opt_str(&data, "merge")?.filter(|m| !m.is_empty()).map(|m| ch.find_pc(m)).transpose()?;
                let name = opt_str(&data, "name")?.unwrap_or("").trim();
                ch.approve(cid, name, opt_targets(&data)?.unwrap_or_default(), merge.as_deref())?;
                done
            }
            ("POST", ["requests", cid, "dismiss"]) => {
                ch.dismiss(cid)?;
                done
            }
            _ => Ok(None),
        }
    }
}

/// Ping the PCs every `interval`, for as long as the server runs.
pub fn monitor_loop(app: &App, interval: Duration) {
    loop {
        if let Err(e) = app.monitor.poll(&app.ch) {
            eprintln!("power monitor: {}", e.message());
        }
        std::thread::sleep(interval);
    }
}

fn respond(app: &App, mut request: tiny_http::Request) {
    let mut body = Vec::new();
    let read = request.as_reader().take(MAX_BODY as u64 + 1).read_to_end(&mut body);
    let resp = if read.is_err() {
        Resp::new(400, TEXT, "Bad request.\n")
    } else if body.len() > MAX_BODY {
        Resp::new(413, TEXT, "Request too large.\n")
    } else {
        let url = request.url();
        let req = Req {
            method: request.method().as_str().to_ascii_uppercase(),
            path: url.split(['?', '#']).next().unwrap_or("").to_string(),
            headers: request
                .headers()
                .iter()
                .map(|h| (h.field.as_str().as_str().to_ascii_lowercase(), h.value.as_str().to_string()))
                .collect(),
            body,
            peer: request.remote_addr().map_or_else(|| "?".into(), |a| a.ip().to_string()),
        };
        app.handle(&req)
    };
    let mut out = tiny_http::Response::from_data(resp.body).with_status_code(resp.status);
    for (name, value) in resp.headers {
        if let Ok(h) = tiny_http::Header::from_bytes(name.as_bytes(), value.as_bytes()) {
            out.add_header(h);
        }
    }
    let _ = request.respond(out);
}

/// Listen on `addr` and answer requests on a few threads. Returns once
/// listening; the address is the one actually bound (port 0 picks one).
pub fn serve(app: Arc<App>, addr: SocketAddr) -> Result<SocketAddr> {
    let server = tiny_http::Server::http(addr)
        .map_err(|e| anyhow::anyhow!("{e}"))
        .with_context(|| format!("listening on {addr}"))?;
    let bound = server.server_addr().to_ip().context("not a TCP listener")?;
    let server = Arc::new(server);
    for _ in 0..WORKERS {
        let (server, app) = (server.clone(), app.clone());
        std::thread::spawn(move || {
            loop {
                match server.recv() {
                    Ok(request) => respond(&app, request),
                    Err(e) => eprintln!("web: {e}"),
                }
            }
        });
    }
    Ok(bound)
}

#[cfg(test)]
mod tests;
