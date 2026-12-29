//! The desktop view routes (`/api/desk/*`): their guards, input checks and
//! the frame's headers, through the real server on a unix socket.

use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tabit_server::bridge::mock::MockBridge;
use tabit_server::desk::{frame_hash, DeskInput, XK_CONTROL_L};
use tabit_server::{AppRouter, ChatService, ServerConfig, TabitBridge, TabitServer};

const OWNER: &str = "chris@example.ts.net";

fn temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("tabit-desk-{label}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

struct Resp {
    status: u16,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl Resp {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

fn request(sock: &Path, raw: &[u8]) -> Resp {
    let mut s = UnixStream::connect(sock).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s.write_all(raw).unwrap();
    let mut reader = BufReader::new(s);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let status = line.split_whitespace().nth(1).unwrap().parse().unwrap();
    let mut headers = HashMap::new();
    loop {
        let mut l = String::new();
        if reader.read_line(&mut l).unwrap() == 0 || l == "\r\n" {
            break;
        }
        if let Some((k, v)) = l.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let len: usize = headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body).unwrap();
    Resp { status, headers, body }
}

fn get(sock: &Path, target: &str) -> Resp {
    request(sock, format!("GET {target} HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {OWNER}\r\n\r\n").as_bytes())
}

fn post(sock: &Path, target: &str, body: &Value) -> Resp {
    let b = body.to_string();
    request(
        sock,
        format!(
            "POST {target} HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {OWNER}\r\nX-Tabit: 1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{b}",
            b.len()
        )
        .as_bytes(),
    )
}

struct Srv {
    base: PathBuf,
    sock: PathBuf,
    srv: TabitServer,
}

impl Drop for Srv {
    fn drop(&mut self) {
        self.srv.stop();
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn start(base: PathBuf, bridge: Arc<dyn TabitBridge>) -> Srv {
    let sock = base.join("remote.sock");
    let chat = ChatService::new(Arc::clone(&bridge), sock.clone(), OWNER.into());
    let router = Arc::new(AppRouter::new(bridge, chat));
    let srv = TabitServer::start(
        router,
        ServerConfig { unix_sock: Some(sock.clone()), owner: OWNER.into(), local_bind: None, local_key: "k".into() },
    )
    .unwrap();
    Srv { base, sock, srv }
}

fn mock(label: &str, send_on: bool, desk_on: bool) -> (Arc<MockBridge>, Srv) {
    let base = temp_dir(label);
    let mut b = MockBridge::new(base.clone());
    Arc::get_mut(&mut b).unwrap().send_on = send_on;
    if desk_on {
        *b.desk_why.lock().unwrap() = None;
    }
    let srv = start(base, b.clone());
    (b, srv)
}

const INPUTS: &[(&str, &str)] = &[
    ("/api/desk/tap", r#"{"x": 0.5, "y": 0.5}"#),
    ("/api/desk/scroll", r#"{"x": 0.5, "y": 0.5, "dy": 2}"#),
    ("/api/desk/type", r#"{"text": "hi"}"#),
    ("/api/desk/key", r#"{"key": "enter"}"#),
];

#[test]
fn desk_routes_need_typing_from_the_phone() {
    let (b, s) = mock("nosend", false, true);
    assert_eq!(get(&s.sock, "/api/desk/state").status, 403);
    assert_eq!(get(&s.sock, "/api/desk/frame").status, 403);
    for (path, body) in INPUTS {
        let r = post(&s.sock, path, &serde_json::from_str(body).unwrap());
        assert_eq!(r.status, 403, "{path}");
    }
    assert!(b.desk_inputs.lock().unwrap().is_empty());
    assert!(b.desk_frames.lock().unwrap().is_empty());
}

#[test]
fn desk_switch_off_gives_the_reason_and_403() {
    let (b, s) = mock("deskoff", true, false);
    let st = get(&s.sock, "/api/desk/state");
    assert_eq!(st.status, 200);
    assert_eq!(
        st.json(),
        json!({ "ok": false, "why": "the desktop view is off (Settings > Remote)", "w": 0, "h": 0, "ime": "", "here": false, "mac": cfg!(target_os = "macos") })
    );
    let f = get(&s.sock, "/api/desk/frame?w=960");
    assert_eq!(f.status, 403);
    assert_eq!(f.json(), json!({ "error": "the desktop view is off (Settings > Remote)" }));
    for (path, body) in INPUTS {
        let r = post(&s.sock, path, &serde_json::from_str(body).unwrap());
        assert_eq!(r.status, 403, "{path}");
        assert_eq!(r.json()["error"], "the desktop view is off (Settings > Remote)");
    }
    assert!(b.desk_inputs.lock().unwrap().is_empty());
    assert!(b.desk_frames.lock().unwrap().is_empty());
}

#[test]
fn desk_state_and_frame_when_on() {
    let (b, s) = mock("deskon", true, true);
    assert_eq!(
        get(&s.sock, "/api/desk/state").json(),
        json!({ "ok": true, "why": "", "w": 1920, "h": 1080, "ime": "xkb:us::eng", "here": false, "mac": cfg!(target_os = "macos") })
    );
    let jpeg = b.desk_jpeg.lock().unwrap().clone();
    let hash = frame_hash(&jpeg);
    let f = get(&s.sock, "/api/desk/frame?w=1280");
    assert_eq!(f.status, 200);
    assert_eq!(f.headers["content-type"], "image/jpeg");
    assert_eq!(f.headers["cache-control"], "no-store");
    assert_eq!(f.headers["x-desk-hash"], hash);
    assert_eq!(f.headers["x-desk-size"], "1920x1080");
    assert_eq!(f.body, jpeg);
    // the same picture again: 204, the headers, no body
    let same = get(&s.sock, &format!("/api/desk/frame?w=1280&have={hash}"));
    assert_eq!(same.status, 204);
    assert_eq!(same.headers["x-desk-hash"], hash);
    assert_eq!(same.headers["x-desk-size"], "1920x1080");
    assert!(same.body.is_empty());
    let other = get(&s.sock, "/api/desk/frame?have=0000");
    assert_eq!(other.status, 200);
    assert_eq!(other.body, jpeg);
    // default 960, floor 320, ceiling the screen width
    get(&s.sock, "/api/desk/frame?w=10");
    get(&s.sock, "/api/desk/frame?w=9999");
    get(&s.sock, "/api/desk/frame?w=0");
    assert_eq!(*b.desk_frames.lock().unwrap(), vec![1280, 1280, 960, 320, 1920, 320]);
    assert_eq!(get(&s.sock, "/api/desk/frame?w=wide").status, 400);
    assert_eq!(get(&s.sock, "/api/desk/nope").status, 404);
}

#[test]
fn desk_inputs_reach_the_bridge() {
    let (b, s) = mock("inputs", true, true);
    assert_eq!(post(&s.sock, "/api/desk/tap", &json!({"x": 0.25, "y": 0.75, "button": 3, "count": 2})).json(), json!({"ok": true}));
    assert_eq!(post(&s.sock, "/api/desk/scroll", &json!({"x": 0.5, "y": 0.5, "dy": -3})).json(), json!({"ok": true}));
    assert_eq!(post(&s.sock, "/api/desk/key", &json!({"key": "a", "mods": ["ctrl"]})).json(), json!({"ok": true}));
    assert_eq!(
        post(&s.sock, "/api/desk/type", &json!({"text": "pw中x"})).json(),
        json!({"ok": true, "missed": "中", "ime": "xkb:us::eng"})
    );
    let got = b.desk_inputs.lock().unwrap();
    assert!(matches!(got[0], DeskInput::Tap { x, y, button: 3, count: 2 } if x == 0.25 && y == 0.75));
    assert!(matches!(got[1], DeskInput::Scroll { dy: -3, .. }));
    assert!(matches!(&got[2], DeskInput::Key { keysym: 0x61, mods } if *mods == vec![XK_CONTROL_L]));
    assert!(matches!(&got[3], DeskInput::Type { text, .. } if text == "pw中x"));
    drop(got);
    // the key that switches the input method answers with the one now on
    assert_eq!(post(&s.sock, "/api/desk/key", &json!({"key": "ime"})).json(), json!({"ok": true, "ime": "xkb:us::eng"}));
}

#[test]
fn desk_live_sends_the_changed_parts() {
    let (b, s) = mock("live", true, true);
    let jpeg = b.desk_jpeg.lock().unwrap().clone();
    let f = get(&s.sock, "/api/desk/live");
    assert_eq!((f.status, f.headers["cache-control"].as_str()), (200, "no-store"));
    assert_eq!(f.headers["x-desk-id"], "p1");
    assert_eq!(f.headers["x-desk-size"], "1920x1080");
    assert_eq!(f.headers["x-desk-parts"], format!("0,0,64,64,{0};128,64,640,64,{0}", jpeg.len()));
    assert_eq!(f.body, [jpeg.clone(), jpeg].concat());
    let same = get(&s.sock, "/api/desk/live?have=p1&wait=9999999");
    assert_eq!((same.status, same.body.len()), (204, 0));
    get(&s.sock, "/api/desk/live?have=p1&wait=soon");
    assert_eq!(*b.desk_lives.lock().unwrap(), vec![(String::new(), 0), ("p1".into(), 15_000), ("p1".into(), 0)]);
    // off: no picture, and the bridge is not asked
    *b.desk_why.lock().unwrap() = Some("off".into());
    assert_eq!(get(&s.sock, "/api/desk/live").status, 403);
    assert_eq!(b.desk_lives.lock().unwrap().len(), 3);
}

#[test]
fn desk_state_knows_this_computer() {
    let (_b, s) = mock("here", true, true);
    let from = |ip: &str| {
        request(&s.sock, format!("GET /api/desk/state HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {OWNER}\r\nX-Forwarded-For: {ip}\r\n\r\n").as_bytes()).json()["here"].clone()
    };
    assert_eq!(from("127.0.0.1"), true);
    assert_eq!(from("::1"), true);
    // a phone, on the internet and in the tailnet
    assert_eq!(from("203.0.113.9"), false);
    assert_eq!(from("100.64.255.254"), false);
    assert_eq!(from("fd7a:115c:a1e0::ffff"), false);
    assert_eq!(from("not an address"), false);
    let r = get(&s.sock, "/api/desk/state");
    assert_eq!(r.json()["here"], false, "no address: not blocked");
}

#[test]
fn desk_bad_input_is_400() {
    let (b, s) = mock("bad", true, true);
    for (path, body) in [
        ("/api/desk/tap", json!({"x": 2, "y": 0})),
        ("/api/desk/tap", json!({"x": 0, "y": 0, "button": 9})),
        ("/api/desk/scroll", json!({"x": 0, "y": 0, "dy": 99})),
        ("/api/desk/type", json!({"text": "a".repeat(501)})),
        ("/api/desk/type", json!({})),
        ("/api/desk/key", json!({"key": "launch-missiles"})),
        ("/api/desk/key", json!({"key": "a", "mods": ["meta"]})),
    ] {
        assert_eq!(post(&s.sock, path, &body).status, 400, "{path} {body}");
    }
    assert_eq!(post(&s.sock, "/api/desk/nope", &json!({})).status, 404);
    // the text never comes back in an error
    let r = post(&s.sock, "/api/desk/type", &json!({"text": "secret-pw".repeat(60)}));
    assert_eq!(r.status, 400);
    assert!(!String::from_utf8_lossy(&r.body).contains("secret-pw"));
    assert!(b.desk_inputs.lock().unwrap().is_empty());
}

/// A bridge that has only what it must: the desktop view is the trait's
/// default, "not in this build".
struct NoDesk(PathBuf);

impl TabitBridge for NoDesk {
    fn snapshot(&self) -> Result<Value, (u16, Value)> {
        Ok(json!({}))
    }
    fn tab_screen(&self, _: &str, _: bool, _: usize, _: Option<u16>, _: Option<u16>) -> (u16, Value) {
        (404, json!({}))
    }
    fn tab_act(&self, _: &str, _: &str, _: &Value) -> (u16, Value) {
        (404, json!({}))
    }
    fn tab_manage(&self, _: &str, _: Option<&str>, _: &Value) -> (u16, Value) {
        (404, json!({}))
    }
    fn admin(&self, _: &str, _: &Value) -> (u16, Value) {
        (404, json!({}))
    }
    fn new_options(&self) -> Value {
        json!({})
    }
    fn tab_ops(&self, _: &str, _: Option<&str>, _: &Value) -> (u16, Value) {
        (404, json!({}))
    }
    fn send_enabled(&self) -> bool {
        true
    }
    fn files_enabled(&self) -> bool {
        false
    }
    fn share_dir(&self) -> PathBuf {
        self.0.clone()
    }
    fn upload_dir(&self) -> PathBuf {
        self.0.join("uploads")
    }
    fn config_dir(&self) -> PathBuf {
        self.0.clone()
    }
    fn planner_file(&self) -> PathBuf {
        self.0.join("planner.md")
    }
    fn planner_conf(&self) -> PathBuf {
        self.0.join("planner.json")
    }
}

#[test]
fn desk_default_bridge_has_no_desktop_view() {
    let base = temp_dir("default");
    let s = start(base.clone(), Arc::new(NoDesk(base)));
    let st = get(&s.sock, "/api/desk/state").json();
    assert_eq!(st["ok"], false);
    assert_eq!(st["why"], "the desktop view is not in this build");
    assert_eq!(get(&s.sock, "/api/desk/frame").status, 403);
    for (path, body) in INPUTS {
        assert_eq!(post(&s.sock, path, &serde_json::from_str(body).unwrap()).status, 403, "{path}");
    }
}
