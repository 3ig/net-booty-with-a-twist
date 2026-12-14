use std::net::UdpSocket;
use std::sync::atomic::{AtomicU64, Ordering};

use super::*;
use crate::power::{AGENT_FRESH_SECS, AGENT_STOP_SECS, WAKE_WINDOW_SECS};
use crate::store::{AgentStatus, ClientStatus, Request, Served, now};

const CID: &str = "000102030405060708090a0b0c0d0e0f";
const IP: &str = "10.0.0.9";
const MAC: &str = "aa:bb:cc:00:00:09";
const TOKEN: &str = "api-token";

fn key(n: u8) -> String {
    format!("{n:02x}").repeat(32)
}

/// A server in a temporary directory with a clock, pings and an ARP table
/// the test controls.
struct T {
    app: App,
    clock: Arc<AtomicU64>,
    /// Address -> TTL of its reply; absent: no reply. `None`: ping is not permitted.
    pings: Arc<Mutex<Option<HashMap<String, u8>>>>,
    arp: Arc<Mutex<HashMap<String, String>>>,
    dir: std::path::PathBuf,
}

impl Drop for T {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn setup(name: &str) -> T {
    let dir = std::env::temp_dir().join(format!("nbs-web-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::new(&dir);
    store.write_seed("current", &[7; 32]).unwrap();
    store.publish(47000, Some([172, 17, 0, 2]), false).unwrap();

    let clock = Arc::new(AtomicU64::new(now()));
    let pings = Arc::new(Mutex::new(Some(HashMap::new())));
    let arp: Arc<Mutex<HashMap<String, String>>> = Arc::new(Mutex::new(HashMap::new()));
    let mut monitor = Monitor::new(None);
    let c = clock.clone();
    monitor.clock = Box::new(move || c.load(Ordering::SeqCst));
    let p = pings.clone();
    monitor.pinger = Box::new(move |ip| match &*p.lock().unwrap() {
        Some(up) => Ok(up.get(ip).copied()),
        None => Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied)),
    });
    let a = arp.clone();
    monitor.arp = Box::new(move |ip| a.lock().unwrap().get(ip).cloned());
    let a = arp.clone();
    monitor.arp_ip = Box::new(move |mac| {
        a.lock().unwrap().iter().find(|(_, m)| m.as_str() == mac).map(|(i, _)| i.clone())
    });
    T { app: App::new(store, monitor, "secret".into(), Some(TOKEN.into())), clock, pings, arp, dir }
}

impl T {
    fn now(&self) -> u64 {
        self.clock.load(Ordering::SeqCst)
    }

    fn later(&self, secs: u64) {
        self.clock.fetch_add(secs, Ordering::SeqCst);
    }

    fn request(&self, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> Resp {
        let mut h: HashMap<String, String> =
            headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        h.entry("host".into()).or_insert_with(|| "192.168.1.10:8470".into());
        self.app.handle(&Req {
            method: method.into(),
            path: path.into(),
            headers: h,
            body: body.to_vec(),
            peer: "test".into(),
        })
    }

    /// An API call with the bearer token: (status, JSON).
    fn api(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        let auth = format!("Bearer {TOKEN}");
        let body = if method == "POST" { body.to_string() } else { String::new() };
        let r = self.request(method, &format!("/api{path}"), &[("authorization", &auth)], body.as_bytes());
        (r.status, serde_json::from_slice(&r.body).unwrap())
    }

    fn post(&self, path: &str, body: Value) -> Value {
        let (status, data) = self.api("POST", path, body);
        assert_eq!(status, 200, "{path}: {data}");
        data
    }

    fn state(&self) -> Value {
        self.api("GET", "/state", json!({})).1
    }

    /// The only PC, as the API shows it.
    fn pc(&self) -> Value {
        self.state()["pcs"][0].clone()
    }

    fn power(&self) -> String {
        self.pc()["power"]["state"].as_str().unwrap().to_string()
    }

    fn client(&self) -> crate::store::Client {
        self.app.ch.store.state().unwrap().clients[CID].clone()
    }

    fn status(&self, f: impl FnOnce(&mut ClientStatus)) {
        let store = &self.app.ch.store;
        let mut st = store.status().unwrap();
        f(st.clients.entry(CID.into()).or_default());
        store.save_status(&st).unwrap();
    }

    /// The PC's boot app asked the server now and was told `answer`.
    fn asked(&self, answer: &str) {
        let at = self.now();
        self.status(|s| {
            s.last_seen = at;
            s.from = IP.into();
            s.last_answer = answer.into();
        });
    }

    /// A heartbeat of the PC's agent arrived now.
    fn agent(&self, key: &str, target: &str, f: impl FnOnce(&mut AgentStatus)) {
        let seen = self.now();
        self.status(|s| {
            let done = s.agent.as_ref().map(|a| a.done.clone()).unwrap_or_default();
            let mut a = AgentStatus {
                seen,
                from: IP.into(),
                key: key.into(),
                target: target.into(),
                os: "CachyOS".into(),
                hostname: "pc".into(),
                done,
                ..AgentStatus::default()
            };
            f(&mut a);
            s.agent = Some(a);
        });
    }

    fn pairing_request(&self, hostname: &str, targets: &[&str]) {
        let store = &self.app.ch.store;
        let mut reqs = store.requests().unwrap();
        reqs.requests.insert(
            CID.into(),
            Request {
                first_seen: self.now(),
                last_seen: self.now(),
                from: IP.into(),
                hostname: Some(hostname.into()),
                targets: targets.iter().map(|t| t.to_string()).collect(),
            },
        );
        store.save_requests(&reqs).unwrap();
    }

    /// An approved PC with a boot app.
    fn approve(&self, targets: &[&str]) {
        self.pairing_request("pc", targets);
        self.post(&format!("/requests/{CID}/approve"), json!({"name": "pc", "targets": targets}));
    }

    fn up(&self, ttl: u8) {
        self.pings.lock().unwrap().as_mut().unwrap().insert(IP.into(), ttl);
    }

    fn down(&self) {
        self.pings.lock().unwrap().as_mut().unwrap().clear();
    }

    fn poll(&self) {
        self.app.monitor.poll(&self.app.ch).unwrap();
    }

    fn login(&self) -> String {
        let r = self.request("POST", "/login", &[], b"password=secret");
        assert_eq!(r.status, 303);
        let cookie = &r.headers.iter().find(|h| h.0 == "Set-Cookie").unwrap().1;
        assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"), "{cookie}");
        cookie.split(';').next().unwrap().to_string()
    }
}

fn header<'a>(r: &'a Resp, name: &str) -> Option<&'a str> {
    r.headers.iter().find(|h| h.0 == name).map(|h| h.1.as_str())
}

#[test]
fn login_required_and_wrong_password() {
    let t = setup("login");
    let r = t.request("GET", "/", &[], b"");
    assert_eq!((r.status, header(&r, "Location")), (303, Some("/login")));
    assert_eq!(t.request("GET", "/pairing.txt", &[], b"").status, 303);
    let r = t.request("GET", "/api/state", &[], b"");
    assert_eq!(r.status, 401);

    let r = t.request("POST", "/login", &[], b"password=wrong%21");
    assert_eq!(r.status, 401);
    assert!(header(&r, "Set-Cookie").is_none());
    assert!(String::from_utf8(r.body).unwrap().contains("Wrong password."));

    let cookie = t.login();
    assert_eq!(t.request("GET", "/", &[("cookie", &cookie)], b"").status, 200);
    assert_eq!(t.request("GET", "/api/state", &[("cookie", &cookie)], b"").status, 200);
    // A made-up session is not one.
    assert_eq!(t.request("GET", "/api/state", &[("cookie", "netbooty_session=abc")], b"").status, 401);

    let r = t.request("POST", "/logout", &[("cookie", &cookie)], b"");
    assert_eq!((r.status, header(&r, "Location")), (303, Some("/login")));
    assert_eq!(t.request("GET", "/api/state", &[("cookie", &cookie)], b"").status, 401);
}

#[test]
fn page_and_static_files() {
    let t = setup("static");
    let cookie = t.login();
    let r = t.request("GET", "/", &[("cookie", &cookie)], b"");
    assert!(String::from_utf8_lossy(&r.body).contains("/static/app.js"));
    assert_eq!(header(&r, "Content-Type"), Some(HTML));
    assert_eq!(header(&r, "X-Frame-Options"), Some("DENY"));
    assert_eq!(header(&r, "Cache-Control"), Some("no-store"));
    assert!(header(&r, "Content-Security-Policy").unwrap().contains("default-src 'self'"));

    // The login page needs these before anyone is logged in.
    for (name, kind) in [
        ("app.css", "text/css"),
        ("app.js", "text/javascript"),
        ("favicon.svg", "image/svg+xml"),
        ("icon-192.png", "image/png"),
        ("manifest.webmanifest", "application/manifest+json"),
    ] {
        let r = t.request("GET", &format!("/static/{name}"), &[], b"");
        assert_eq!(r.status, 200, "{name}");
        assert!(header(&r, "Content-Type").unwrap().starts_with(kind), "{name}");
        assert!(!r.body.is_empty());
    }
    assert_eq!(t.request("GET", "/static/../web.rs", &[], b"").status, 404);
    assert_eq!(t.request("GET", "/static/nothing", &[], b"").status, 404);
    assert_eq!(t.request("GET", "/nothing", &[], b"").status, 404);
    assert_eq!(t.request("GET", "/healthz", &[], b"").body, b"ok\n");
    assert!(String::from_utf8(t.request("GET", "/login", &[], b"").body).unwrap().contains("name=password"));

    let r = t.request("GET", "/pairing.txt", &[("cookie", &cookie)], b"");
    assert!(String::from_utf8(r.body).unwrap().starts_with("netbooty-pair:1:47000:"));
}

#[test]
fn pair_approve_choose_once_edit() {
    let t = setup("pair");
    let s = t.state();
    assert_eq!(s["pcs"], json!([]));
    assert_eq!(s["pairing"]["fingerprints"].as_array().unwrap().len(), 1);

    t.pairing_request("gamer", &["windows", "linux"]);
    let r = &t.state()["requests"][0];
    assert_eq!(
        (r["id"].as_str(), r["hostname"].as_str(), r["match"].is_null()),
        (Some(CID), Some("gamer"), true)
    );

    assert_eq!(t.api("POST", &format!("/requests/{CID}/approve"), json!({"name": "", "targets": []})).0, 400);
    assert_eq!(t.api("POST", "/requests/xyz/approve", json!({"name": "pc"})).0, 400);
    let bad_target = json!({"name": "pc", "targets": ["has space"]});
    assert_eq!(t.api("POST", &format!("/requests/{CID}/approve"), bad_target).0, 400);
    t.post(
        &format!("/requests/{CID}/approve"),
        json!({"name": "gamer", "targets": ["windows", " linux ", ""]}),
    );

    let s = t.state();
    assert_eq!(s["requests"], json!([]));
    let pc = &s["pcs"][0];
    assert_eq!(pc["targets"], json!(["windows", "linux"]));
    assert_eq!(pc["choice"], "@last", "a new PC boots what it booted last");
    assert_eq!(pc["abilities"], json!({"wake": false, "boot_app": true, "agent": false}));
    assert_eq!(pc["agent"], Value::Null);

    // By name (any case) or by ID.
    t.post("/pcs/GAMER/choice", json!({"target": "linux"}));
    assert_eq!(t.pc()["choice"], "linux");
    assert_eq!(t.api("POST", "/pcs/gamer/choice", json!({"target": "beos"})).0, 400);
    assert_eq!(t.api("POST", "/pcs/nobody/choice", json!({"target": "linux"})).0, 400);
    t.post(&format!("/pcs/{CID}/choice"), json!({"target": null}));
    assert_eq!(t.pc()["choice"], Value::Null);

    t.post("/pcs/gamer/once", json!({"target": "windows"}));
    assert_eq!(t.pc()["once"], "windows");
    // Once the responder has served it, it is no longer pending.
    let id = t.client().once.unwrap().id;
    t.status(|s| s.once_served = Some(Served { id, at: 1 }));
    assert_eq!(t.pc()["once"], Value::Null);
    t.post("/pcs/gamer/once", json!({"target": "linux"}));
    t.post("/pcs/gamer/once", json!({"target": null}));
    assert_eq!(t.pc()["once"], Value::Null);

    // Renaming keeps the targets; dropping a target moves a choice of it to "last booted".
    t.post("/pcs/gamer/choice", json!({"target": "linux"}));
    t.post("/pcs/gamer/once", json!({"target": "linux"}));
    t.post("/pcs/gamer", json!({"name": "desk"}));
    assert_eq!(t.pc()["targets"], json!(["windows", "linux"]));
    t.post("/pcs/desk", json!({"targets": ["windows", "macos"]}));
    let pc = t.pc();
    assert_eq!(
        (pc["name"].as_str(), pc["choice"].as_str(), pc["once"].is_null()),
        (Some("desk"), Some("@last"), true)
    );
    assert_eq!(t.api("POST", "/pcs/desk", json!({"targets": "windows"})).0, 400);
    assert_eq!(t.api("POST", "/pcs/desk", json!({"name": ""})).0, 400);

    assert_eq!(t.api("DELETE", "/pcs/desk", json!({})).0, 200);
    assert_eq!(t.state()["pcs"], json!([]));
    // Still asking: it is a request again, until dismissed.
    assert_eq!(t.state()["requests"].as_array().unwrap().len(), 1);
    t.post(&format!("/requests/{CID}/dismiss"), json!({}));
    assert_eq!(t.state()["requests"], json!([]));
}

#[test]
fn api_token_and_cross_site() {
    let t = setup("auth");
    let wrong = t.request("GET", "/api/state", &[("authorization", "Bearer nope")], b"");
    assert_eq!(wrong.status, 401);
    // A wrong token is refused even with a valid session.
    let cookie = t.login();
    let r = t.request("GET", "/api/state", &[("authorization", "Bearer nope"), ("cookie", &cookie)], b"");
    assert_eq!(r.status, 401);
    assert_eq!(t.api("GET", "/nothing", json!({})).0, 404);
    assert_eq!(t.api("POST", "/pcs", json!([1])).0, 400);
    let auth = format!("Bearer {TOKEN}");
    assert_eq!(t.request("POST", "/api/pcs", &[("authorization", &auth)], b"{not json").status, 400);

    // A page on another site cannot post with the browser's cookie...
    let body = json!({"name": "nas", "mac": MAC}).to_string();
    let evil = [("cookie", cookie.as_str()), ("origin", "http://evil.example")];
    let r = t.request("POST", "/api/pcs", &evil, body.as_bytes());
    assert_eq!(r.status, 403);
    assert_eq!(t.request("POST", "/logout", &evil, b"").status, 403);
    assert_eq!(t.state()["pcs"], json!([]));
    // ...this site can, and so can a client with the token.
    let own = [("cookie", cookie.as_str()), ("origin", "http://192.168.1.10:8470")];
    assert_eq!(t.request("POST", "/api/pcs", &own, body.as_bytes()).status, 200);
    let token = [("authorization", auth.as_str()), ("origin", "http://evil.example")];
    assert_eq!(t.request("POST", "/api/pcs/nas/mac", &token, b"{\"mac\":null}").status, 200);
}

#[test]
fn pairing_code_uses_the_address_the_page_was_reached_at() {
    let code = "netbooty-pair:1:47000:KEY:172.17.0.2";
    assert_eq!(
        pairing_code(code, false, Some("192.168.1.10:8470")),
        "netbooty-pair:1:47000:KEY:192.168.1.10"
    );
    assert_eq!(pairing_code(code, false, Some("192.168.1.10")), "netbooty-pair:1:47000:KEY:192.168.1.10");
    assert_eq!(
        pairing_code("netbooty-pair:1:47000:KEY", false, Some("10.0.0.1:80")),
        "netbooty-pair:1:47000:KEY:10.0.0.1"
    );
    for host in [Some("localhost:8470"), Some("127.0.0.1:8470"), Some("server.lan"), None] {
        assert_eq!(pairing_code(code, false, host), code, "{host:?}");
    }
    assert_eq!(pairing_code(code, true, Some("192.168.1.10:8470")), code, "a configured address wins");

    let t = setup("code");
    assert!(t.state()["pairing"]["code"].as_str().unwrap().ends_with(":192.168.1.10"));
}

#[test]
fn on_off_and_what_it_runs() {
    let t = setup("power");
    t.approve(&["windows", "linux"]);
    assert_eq!(t.power(), "unknown");
    assert!(t.pc()["power"]["summary"].as_str().unwrap().contains("unknown until"));
    t.poll(); // no address yet: nothing to ping
    assert_eq!(t.power(), "unknown");

    t.asked("linux");
    t.up(64);
    t.later(5);
    t.poll();
    let p = &t.pc()["power"];
    assert_eq!(
        (p["state"].as_str(), p["running"].as_str(), p["os_hint"].as_str()),
        (Some("on"), Some("linux"), Some("Linux"))
    );
    assert_eq!(p["reported"], false);
    assert!(p["summary"].as_str().unwrap().contains("probably running linux"), "{p}");

    // One missed ping is not "off"; two are.
    t.down();
    t.later(15);
    t.poll();
    assert_eq!(t.power(), "on");
    t.later(15);
    t.poll();
    let p = &t.pc()["power"];
    assert_eq!((p["state"].as_str(), p["running"].is_null()), (Some("off"), true));

    // On again without asking the server (a boot from the firmware menu):
    // the old answer says nothing about this power-on.
    t.up(128);
    t.later(15);
    t.poll();
    let p = &t.pc()["power"];
    assert_eq!(
        (p["state"].as_str(), p["running"].is_null(), p["os_hint"].as_str()),
        (Some("on"), true, Some("Windows"))
    );
    // "" = it asked and was told nothing: its own default.
    t.asked("");
    assert_eq!(t.pc()["power"]["running"], "");
}

#[test]
fn mac_learned_once_and_ping_not_permitted() {
    let t = setup("mac");
    t.approve(&["windows"]);
    t.asked("windows");
    t.up(128);
    t.arp.lock().unwrap().insert(IP.into(), MAC.into());
    t.poll();
    assert_eq!(t.pc()["mac"], MAC);
    assert_eq!(t.pc()["abilities"]["wake"], true);
    assert_eq!(t.pc()["ip"], Value::Null, "it asks the server itself: no address is stored");

    // One entered by hand stays.
    t.post("/pcs/pc/mac", json!({"mac": "11-22-33-44-55-66"}));
    t.poll();
    assert_eq!(t.pc()["mac"], "11:22:33:44:55:66");
    assert_eq!(t.api("POST", "/pcs/pc/mac", json!({"mac": "nonsense"})).0, 400);

    *t.pings.lock().unwrap() = None;
    t.poll();
    let p = &t.pc()["power"];
    assert_eq!(p["state"], "unavailable");
    assert!(p["error"].as_str().unwrap().contains("ping not permitted"));
    *t.pings.lock().unwrap() = Some(HashMap::new());
    t.poll();
    assert_ne!(t.power(), "unavailable");
}

#[test]
fn wake_sets_once_sends_packet_and_times_out() {
    let mut t = setup("wake");
    let listener = UdpSocket::bind("127.0.0.1:0").unwrap();
    listener.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    t.app.monitor.wol_addr = listener.local_addr().unwrap();
    t.approve(&["windows", "linux"]);

    let (status, data) = t.api("POST", "/pcs/pc/wake", json!({}));
    assert_eq!(status, 409, "no MAC address yet: {data}");
    t.post("/pcs/pc/mac", json!({"mac": MAC}));
    assert_eq!(t.api("POST", "/pcs/pc/wake", json!({"target": "beos"})).0, 400);

    t.post("/pcs/pc/wake", json!({"target": "linux"}));
    let mut buf = [0u8; 200];
    let n = listener.recv(&mut buf).unwrap();
    assert_eq!(&buf[..n], crate::power::magic_packet(MAC).unwrap().as_slice());
    let pc = t.pc();
    assert_eq!((pc["once"].as_str(), pc["power"]["state"].as_str()), (Some("linux"), Some("waking")));

    // It never comes up.
    t.asked("linux");
    t.poll();
    t.poll();
    t.later(WAKE_WINDOW_SECS + 1);
    let p = &t.pc()["power"];
    assert_eq!((p["state"].as_str(), p["wake_failed"].as_bool()), (Some("off"), Some(true)));
    // It does: no more warning.
    t.up(64);
    t.poll();
    let p = &t.pc()["power"];
    assert_eq!((p["state"].as_str(), p["wake_failed"].as_bool()), (Some("on"), Some(false)));
}

#[test]
fn wake_only_pc() {
    let t = setup("wol");
    assert_eq!(t.api("POST", "/pcs", json!({"name": "nas"})).0, 400, "needs a MAC address");
    assert_eq!(t.api("POST", "/pcs", json!({"name": "nas", "mac": MAC, "ip": "127.0.0.1"})).0, 400);
    let id = t.post("/pcs", json!({"name": "nas", "mac": "AA-BB-CC-00-00-09"}))["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(id.len(), 32);
    assert_eq!(t.api("POST", "/pcs", json!({"name": "nas", "mac": "aa:bb:cc:00:00:10"})).0, 400, "same name");
    assert_eq!(t.api("POST", "/pcs", json!({"name": "nas2", "mac": MAC})).0, 400, "same MAC address");

    let pc = t.pc();
    assert_eq!(pc["abilities"], json!({"wake": true, "boot_app": false, "agent": false}));
    assert_eq!(
        (pc["mac"].as_str(), pc["choice"].is_null(), pc["targets"].as_array().unwrap().len()),
        (Some(MAC), true, 0)
    );
    // No boot app, no agent: these say so instead of doing nothing.
    for path in ["/pcs/nas/boot", "/pcs/nas/restart", "/pcs/nas/off"] {
        let (status, data) = t.api("POST", path, json!({"target": "windows"}));
        assert_eq!(status, 409, "{path}: {data}");
    }

    // Its address is found by its MAC while it is on, and kept for when it is off.
    t.poll();
    assert_eq!(t.power(), "unknown");
    t.arp.lock().unwrap().insert(IP.into(), MAC.into());
    t.up(64);
    t.poll();
    let pc = t.pc();
    assert_eq!((pc["ip"].as_str(), pc["power"]["state"].as_str()), (Some(IP), Some("on")));
    t.arp.lock().unwrap().clear();
    t.down();
    t.poll();
    t.poll();
    assert_eq!(t.power(), "off");

    t.post("/pcs/nas/ip", json!({"ip": "10.0.0.77"}));
    assert_eq!(t.pc()["ip"], "10.0.0.77");
    assert_eq!(t.api("POST", "/pcs/nas/ip", json!({"ip": "999.1.1.1"})).0, 400);
    t.post("/pcs/nas/ip", json!({"ip": null}));
    assert_eq!(t.pc()["ip"], Value::Null);
}

#[test]
fn agents_are_trusted_one_key_at_a_time() {
    let t = setup("agents");
    t.approve(&["cachyos", "windows"]);
    assert_eq!(t.pc()["agent"], Value::Null);

    // The first agent that connects is trusted, and its word is taken for what runs.
    t.agent(&key(1), "cachyos", |a| a.keeps_order = true);
    let pc = t.pc();
    assert_eq!(t.client().agent_keys, [key(1)]);
    assert_eq!(pc["abilities"]["agent"], true);
    let (a, p) = (&pc["agent"], &pc["power"]);
    assert_eq!(
        (a["online"].as_bool(), a["os"].as_str(), a["keys"].as_u64(), a["keeps_order"].as_bool()),
        (Some(true), Some("CachyOS"), Some(1), Some(true))
    );
    assert_eq!(
        (p["state"].as_str(), p["running"].as_str(), p["reported"].as_bool()),
        (Some("on"), Some("cachyos"), Some(true))
    );
    assert_eq!(p["summary"], "● On · running cachyos (CachyOS)");

    // Another key (the other OS, or an impostor) is not, until accepted on the page.
    t.agent(&key(2), "windows", |a| a.os = "Windows 11 Pro".into());
    let pc = t.pc();
    assert_eq!(
        (pc["abilities"]["agent"].as_bool(), pc["agent"]["new_key"].as_str()),
        (Some(false), Some(key(2).as_str()))
    );
    assert_eq!(pc["power"]["reported"], false);
    assert_eq!(t.api("POST", "/pcs/pc/restart", json!({})).0, 409);
    assert_eq!(t.api("POST", "/pcs/pc/agent/accept", json!({"key": key(3)})).0, 400, "not the key shown");
    t.post("/pcs/pc/agent/accept", json!({"key": key(2)}));
    let pc = t.pc();
    assert_eq!(
        (pc["abilities"]["agent"].as_bool(), pc["agent"]["keys"].as_u64(), pc["agent"]["new_key"].is_null()),
        (Some(true), Some(2), true)
    );
    assert_eq!(pc["power"]["running"], "windows");
    assert_eq!(t.api("POST", "/pcs/pc/agent/accept", json!({})).0, 400, "nothing is waiting");

    // Silent for a while: not connected.
    t.later(AGENT_FRESH_SECS + 1);
    let pc = t.pc();
    assert_eq!(
        (pc["abilities"]["agent"].as_bool(), pc["agent"]["online"].as_bool()),
        (Some(false), Some(false))
    );

    // Forgotten while gone: what it left behind is not trusted again...
    t.post("/pcs/pc/agent/forget", json!({}));
    t.pc();
    assert!(t.client().agent_keys.is_empty());
    // ...the next one that connects is.
    t.agent(&key(4), "cachyos", |_| {});
    t.pc();
    assert_eq!(t.client().agent_keys, [key(4)]);
}

#[test]
fn restart_and_off() {
    let t = setup("cmd");
    t.approve(&["cachyos", "windows"]);
    t.asked("cachyos");
    t.up(64);
    t.poll();
    let (status, data) = t.api("POST", "/pcs/pc/restart", json!({}));
    assert_eq!(status, 409);
    assert!(data["error"].as_str().unwrap().contains("no agent"), "{data}");

    t.agent(&key(1), "cachyos", |_| {});
    assert_eq!(t.post("/pcs/pc/restart", json!({}))["result"], "restarting");
    let c = t.client();
    let cmd = c.command.clone().unwrap();
    assert_eq!((cmd.action.as_str(), cmd.id.len()), ("restart", 16));
    assert!(cmd.expires > now());
    // A restart comes back in the OS that was running, not the default one.
    assert_eq!(c.once.unwrap().target, "cachyos");
    assert_eq!(t.pc()["command"], "restart");

    // The agent carries it out and says goodbye.
    t.agent(&key(1), "cachyos", |a| {
        a.done = cmd.id.clone();
        a.shutting_down = true;
    });
    let pc = t.pc();
    assert_eq!(
        (pc["power"]["state"].as_str(), pc["command"].is_null(), pc["abilities"]["agent"].as_bool()),
        (Some("restarting"), true, Some(false))
    );
    assert_eq!(pc["power"]["summary"], "◌ Restarting…");
    // Back up, with its agent:
    t.later(40);
    t.agent(&key(1), "cachyos", |_| {});
    assert_eq!(t.power(), "on");
    // Or back up in an OS without one: over once its boot app has asked.
    t.agent(&key(1), "cachyos", |a| a.shutting_down = true);
    assert_eq!(t.power(), "restarting");
    t.later(20);
    t.asked("windows");
    assert_eq!(t.power(), "on");

    t.agent(&key(1), "cachyos", |_| {});
    assert_eq!(t.post("/pcs/pc/off", json!({}))["result"], "stopping");
    let cmd = t.client().command.unwrap();
    assert_eq!(cmd.action, "poweroff");
    t.agent(&key(1), "cachyos", |a| {
        a.done = cmd.id.clone();
        a.shutting_down = true;
    });
    assert_eq!(t.power(), "stopping");
    t.later(AGENT_STOP_SECS + 5);
    assert_eq!(t.power(), "stopping", "a power off asked for here is shown until ping says off");
    t.down();
    t.poll();
    t.poll();
    assert_eq!(t.power(), "off");
}

#[test]
fn agent_stopping_without_a_command() {
    let t = setup("stop");
    t.approve(&["cachyos"]);
    t.asked("cachyos");
    t.up(64);
    t.poll();
    t.agent(&key(1), "cachyos", |_| {});
    t.pc();
    // Its service was stopped (or the PC was shut down by hand).
    t.agent(&key(1), "cachyos", |a| a.shutting_down = true);
    assert_eq!(t.power(), "stopping");
    t.later(AGENT_STOP_SECS + 1);
    assert_eq!(t.power(), "on", "still answering ping: only the agent stopped");

    // An untrusted agent's goodbye is not believed at all.
    t.agent(&key(9), "cachyos", |a| a.shutting_down = true);
    assert_eq!(t.power(), "on");
}

#[test]
fn boot_picks_the_right_way() {
    let mut t = setup("boot");
    let listener = UdpSocket::bind("127.0.0.1:0").unwrap();
    listener.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    t.app.monitor.wol_addr = listener.local_addr().unwrap();
    t.approve(&["cachyos", "windows"]);
    t.post("/pcs/pc/mac", json!({"mac": MAC}));
    let boot = |target: &str| t.api("POST", "/pcs/pc/boot", json!({"target": target}));
    assert_eq!(boot("beos").0, 400);
    assert_eq!(t.api("POST", "/pcs/pc/boot", json!({})).0, 400);

    // Off: wake it into the target.
    let (_, r) = boot("windows");
    assert_eq!(r["result"], "waking", "{r}");
    assert!(listener.recv(&mut [0u8; 200]).is_ok());
    assert_eq!(t.client().once.unwrap().target, "windows");

    // On without an agent: the choice waits for its next restart.
    t.asked("windows");
    t.up(128);
    t.poll();
    let (_, r) = boot("cachyos");
    assert_eq!(r["result"], "pending", "{r}");
    assert!(r["message"].as_str().unwrap().contains("next restart"));
    assert_eq!(t.client().once.unwrap().target, "cachyos");
    assert!(t.client().command.is_none());

    // On with an agent: nothing to do, or restart into the other one.
    t.agent(&key(1), "Windows", |_| {});
    let (_, r) = boot("windows");
    assert_eq!(r["result"], "already", "{r}");
    let (_, r) = boot("cachyos");
    assert_eq!(r["result"], "restarting", "{r}");
    let c = t.client();
    assert_eq!((c.once.unwrap().target.as_str(), c.command.unwrap().action.as_str()), ("cachyos", "restart"));
}

#[test]
fn approve_agent_only_and_merge() {
    let t = setup("merge");
    // An agent on a single-OS PC announces itself without targets.
    t.pairing_request("box", &[]);
    t.post(&format!("/requests/{CID}/approve"), json!({"name": "box", "targets": []}));
    let pc = t.pc();
    assert_eq!((pc["choice"].is_null(), pc["abilities"]["boot_app"].as_bool()), (true, Some(false)));
    assert_eq!(t.api("DELETE", "/pcs/box", json!({})).0, 200);

    // A PC listed by its MAC address later gets the boot app: the request
    // is offered as that PC and approved into it.
    let old = t.post("/pcs", json!({"name": "nas", "mac": MAC, "ip": "10.0.0.50"}))["id"]
        .as_str()
        .unwrap()
        .to_string();
    t.arp.lock().unwrap().insert(IP.into(), MAC.into());
    t.pairing_request("nas-host", &["windows", "linux"]);
    assert_eq!(t.state()["requests"][0]["match"], old.as_str());
    assert_eq!(
        t.api("POST", &format!("/requests/{CID}/approve"), json!({"name": "x", "merge": "nobody"})).0,
        400
    );
    t.post(
        &format!("/requests/{CID}/approve"),
        json!({"name": "", "targets": ["windows", "linux"], "merge": old}),
    );

    let s = t.state();
    assert_eq!(s["pcs"].as_array().unwrap().len(), 1);
    assert_eq!(s["requests"], json!([]));
    let pc = &s["pcs"][0];
    assert_eq!(
        (pc["id"].as_str(), pc["name"].as_str(), pc["mac"].as_str(), pc["ip"].as_str()),
        (Some(CID), Some("nas"), Some(MAC), Some("10.0.0.50"))
    );
    assert_eq!((pc["targets"].clone(), pc["choice"].as_str()), (json!(["windows", "linux"]), Some("@last")));
}

#[test]
fn over_http() {
    let t = setup("http");
    let app = Arc::new(App::new(Store::new(&t.dir), Monitor::new(None), "secret".into(), Some(TOKEN.into())));
    let addr = serve(app, "127.0.0.1:0".parse().unwrap()).unwrap();
    let send = |request: String| {
        use std::io::Write;
        let mut s = std::net::TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(request.as_bytes()).unwrap();
        let mut out = String::new();
        let _ = s.read_to_string(&mut out);
        out
    };
    let r = send("GET /healthz HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n".into());
    assert!(r.starts_with("HTTP/1.1 200") && r.ends_with("ok\n"), "{r}");
    let r = send(format!(
        "GET /api/state?x=1 HTTP/1.1\r\nHost: 10.1.2.3:8470\r\nAuthorization: Bearer {TOKEN}\r\nConnection: close\r\n\r\n"
    ));
    assert!(r.starts_with("HTTP/1.1 200") && r.contains(":10.1.2.3\""), "{r}");
    assert!(r.to_ascii_lowercase().contains("content-type: application/json"), "{r}");
    let body = "x".repeat(MAX_BODY + 10);
    let r = send(format!(
        "POST /login HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    ));
    assert!(r.starts_with("HTTP/1.1 413"), "{}", &r[..r.len().min(80)]);
}
