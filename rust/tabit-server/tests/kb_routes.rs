//! The notes page (`/kb`, `/api/kb/*`): who may read and change what, over
//! the phone's socket and this computer's own door, with Remote on and off.

use serde_json::{json, Value};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tabit_server::bridge::mock::MockBridge;
use tabit_server::{AppRouter, ChatService, ServerConfig, TabitBridge, TabitServer};

const OWNER: &str = "me@example.ts.net";

struct Srv {
    base: PathBuf,
    kb: PathBuf,
    sock: PathBuf,
    srv: TabitServer,
}

impl Drop for Srv {
    fn drop(&mut self) {
        self.srv.stop();
        let _ = fs::remove_dir_all(&self.base);
        let _ = fs::remove_dir(home()); // the last one out
    }
}

/// The notes must be below the home folder: these tests have one of their own.
fn home() -> PathBuf {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    HOME.get_or_init(|| {
        let h = std::env::temp_dir().join(format!("tabit-kbhome-{}", std::process::id()));
        std::env::set_var("HOME", &h);
        h
    })
    .clone()
}

fn start(label: &str, settings: Value, files_on: bool, send_on: bool, notes_only: bool) -> Srv {
    let base = home().join(label);
    let _ = fs::remove_dir_all(&base);
    let kb = base.join("kb");
    fs::create_dir_all(kb.join(".git")).unwrap();
    fs::write(kb.join("a.md"), "# First\nsee [[b]] ![p](p.png)").unwrap();
    fs::write(kb.join("b.md"), "# Second").unwrap();
    fs::write(kb.join("p.png"), b"\x89PNG").unwrap();
    fs::write(kb.join("x.html"), "<script>1</script>").unwrap();
    fs::write(kb.join(".git/config"), "[core]").unwrap();
    let mut b = MockBridge::new(base.clone());
    {
        let m = Arc::get_mut(&mut b).unwrap();
        (m.files_on, m.send_on) = (files_on, send_on);
    }
    let dir = b.config_dir();
    fs::create_dir_all(&dir).unwrap();
    let mut s = settings;
    s["kb_dir"] = json!(kb);
    fs::write(dir.join("settings.json"), s.to_string()).unwrap();
    for f in ["kb.html", "kb.js", "chat.html"] {
        fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(f), b.asset_dir().join(f)).unwrap();
    }
    let sock = base.join("s.sock");
    let b: Arc<dyn TabitBridge> = b;
    let chat = ChatService::new(Arc::clone(&b), sock.clone(), OWNER.into());
    let router = AppRouter::new(b, chat);
    let router = Arc::new(if notes_only { router.notes_only() } else { router });
    let cfg = ServerConfig {
        unix_sock: (!notes_only).then(|| sock.clone()),
        owner: OWNER.into(),
        local_bind: Some("127.0.0.1:0".into()),
        local_key: "k1".into(),
    };
    Srv { srv: TabitServer::start(router, cfg).unwrap(), base, kb, sock }
}

fn talk<S: Read + Write>(mut s: S, raw: String) -> (u16, String, String) {
    s.write_all(raw.as_bytes()).unwrap();
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out);
    let t = String::from_utf8_lossy(&out).into_owned();
    let (h, b) = t.split_once("\r\n\r\n").unwrap_or((&t, ""));
    (h.split_whitespace().nth(1).unwrap_or("0").parse().unwrap(), h.to_ascii_lowercase(), b.to_string())
}

fn raw(method: &str, path: &str, head: &str, body: Option<&str>) -> String {
    let b = body.unwrap_or("");
    format!("{method} {path} HTTP/1.1\r\nConnection: close\r\n{head}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{b}", b.len())
}

impl Srv {
    fn phone(&self, method: &str, path: &str, body: Option<&str>) -> (u16, String, String) {
        let s = UnixStream::connect(&self.sock).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        talk(s, raw(method, path, &format!("Host: tabit\r\nTailscale-User-Login: {OWNER}\r\nX-Tabit: 1\r\n"), body))
    }
    fn here(&self, method: &str, path: &str, body: Option<&str>) -> (u16, String, String) {
        let port = self.srv.local_port.unwrap();
        let s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        talk(s, raw(method, path, &format!("Host: 127.0.0.1:{port}\r\nCookie: tabit_key=k1\r\nX-Tabit: 1\r\n"), body))
    }
}

#[test]
fn off_means_off_everywhere() {
    let s = start("off", json!({ "kb_on": false }), true, true, false);
    for p in ["list", "state", "note?p=a.md", "search?q=x", "file?p=p.png"] {
        assert_eq!(s.phone("GET", &format!("/api/kb/{p}"), None).0, 403, "{p}");
        assert_eq!(s.here("GET", &format!("/api/kb/{p}"), None).0, 403, "{p}");
    }
    assert_eq!(s.here("POST", "/api/kb/sync", Some("{}")).0, 403);
}

#[test]
fn the_phone_needs_its_own_switches() {
    let s = start("phone", json!({ "kb_on": true }), false, false, false);
    assert_eq!(s.phone("GET", "/api/kb/list", None).0, 403, "files are off for the phone");
    assert_eq!(s.here("GET", "/api/kb/list", None).0, 200);
    drop(s);
    let s = start("phone2", json!({ "kb_on": true }), true, false, false);
    assert_eq!(s.phone("GET", "/api/kb/list", None).0, 200);
    for op in ["sync", "open"] {
        assert_eq!(s.phone("POST", &format!("/api/kb/{op}"), Some(r#"{"p":"a.md"}"#)).0, 403, "typing is off: {op}");
    }
    // no page of another site can post here
    let bare = raw("POST", "/api/kb/sync", &format!("Host: tabit\r\nTailscale-User-Login: {OWNER}\r\nOrigin: https://evil.example\r\n"), Some("{}"));
    assert_eq!(talk(UnixStream::connect(&s.sock).unwrap(), bare).0, 403);
}

#[test]
fn only_notes_and_their_pictures_are_served() {
    let s = start("read", json!({ "kb_on": true }), true, true, false);
    let (code, head, page) = s.phone("GET", "/kb", None);
    assert_eq!(code, 200);
    assert!(head.contains("content-security-policy:") && head.contains("referrer-policy: no-referrer") && page.contains("kb.js"));
    let (_, head, _) = s.phone("GET", "/chat", None);
    assert!(!head.contains("default-src"), "the chat page is as it was");
    let v: Value = serde_json::from_str(&s.phone("GET", "/api/kb/note?p=a.md", None).2).unwrap();
    assert!(v.to_string().contains("api/kb/file?p=p.png"));
    let (code, head, _) = s.phone("GET", "/api/kb/file?p=p.png", None);
    assert!(code == 200 && head.contains("image/png") && head.contains("nosniff"));
    for p in ["x.html", "a.md", ".git%2Fconfig", "..%2Fsettings.json", "%2Fetc%2Fpasswd", ""] {
        assert_eq!(s.phone("GET", &format!("/api/kb/file?p={p}"), None).0, 404, "{p}");
    }
    for p in ["..%2Fx.md", ".git%2Fconfig", "x.html", "%2Fetc%2Fhostname", "none.md"] {
        assert_eq!(s.phone("GET", &format!("/api/kb/note?p={p}"), None).0, 404, "{p}");
        assert_eq!(s.here("POST", "/api/kb/open", Some(&json!({ "p": p.replace("%2F", "/") }).to_string())).0, 404, "{p}");
    }
    assert_eq!(s.phone("GET", "/api/kb/none", None).0, 404);
    fs::remove_dir_all(&s.kb).unwrap();
    assert_eq!(s.phone("GET", "/api/kb/list", None).0, 404);
}

#[test]
fn without_remote_there_are_the_notes_and_nothing_else() {
    let s = start("only", json!({ "kb_on": true }), true, true, true);
    assert!(s.srv.unix_sock.is_none() && !s.sock.exists());
    for p in ["/kb", "/kb.js", "/api/kb/list", "/api/kb/state"] {
        assert_eq!(s.here("GET", p, None).0, 200, "{p}");
    }
    assert!(s.here("GET", "/api/kb/state", None).2.contains(r#""chat":false"#));
    for p in ["/", "/chat", "/terminal", "/settings.js", "/api/status", "/api/events", "/api/chats", "/api/new-options", "/api/desk/state", "/api/askpass/list", "/api/file?path=/etc/hostname", "/api/kbx/list"] {
        assert_eq!(s.here("GET", p, None).0, 404, "{p}");
    }
    for p in ["/api/tabs/x/send", "/api/tabs/new", "/api/admin/restart", "/api/admin/set", "/api/chats/new", "/api/askpass/ask", "/api/desk/type"] {
        assert_eq!(s.here("POST", p, Some("{}")).0, 404, "{p}");
    }
    // and still only with the key
    let port = s.srv.local_port.unwrap();
    let bare = raw("GET", "/api/kb/list", &format!("Host: 127.0.0.1:{port}\r\n"), None);
    assert_eq!(talk(TcpStream::connect(("127.0.0.1", port)).unwrap(), bare).0, 403);
}

#[test]
fn a_password_asks_before_it_is_kept() {
    let s = start("held", json!({ "kb_on": true }), true, true, false);
    let git = |a: &str| assert!(std::process::Command::new("sh").args(["-ec", a]).current_dir(&s.kb).status().unwrap().success(), "{a}");
    git("rm -r .git; git init -q; git config user.name t; git config user.email t@example.com; git config commit.gpgsign false; git add .; git commit -qm one");
    let state = || serde_json::from_str::<Value>(&s.phone("GET", "/api/kb/state", None).2).unwrap();
    assert_eq!(state().get("held"), None);
    fs::write(s.kb.join("wifi.md"), "**Password:** `hunter2hunter`\n").unwrap();
    assert_eq!(state()["held"], json!(["wifi.md"]));
    let (code, _, body) = s.phone("POST", "/api/kb/sync", Some("{}"));
    assert!(code == 409 && body.contains(r#""held":true"#) && body.contains("wifi.md may hold"), "{body}");
    assert_eq!(state()["changed"], 1);
    assert_eq!(s.phone("POST", "/api/kb/sync", Some(r#"{"anyway":true}"#)).0, 200);
    assert_eq!((state()["changed"].clone(), state().get("held")), (json!(0), None));
}

#[test]
fn a_phone_cannot_open_more_of_the_computer() {
    let s = start("hereonly", json!({ "kb_on": true }), true, true, false);
    for body in [r#"{"remote_desk":true}"#, r#"{"remote_files":true}"#, r#"{"ai_use_tmux":true,"remote_desk":true}"#, r#"{"remote_files":false}"#] {
        assert_eq!(s.phone("POST", "/api/admin/set", Some(body)).0, 403, "{body}");
        assert_eq!(s.phone("POST", "/api/admin/%73et", Some(body)).0, 403, "written another way: {body}");
        assert_eq!(s.here("POST", "/api/admin/set", Some(body)).0, 200, "{body}");
    }
    assert_eq!(s.phone("POST", "/api/admin/set", Some(r#"{"kb_ai":true}"#)).0, 200);
    let here = |r: (u16, String, String)| serde_json::from_str::<Value>(&r.2).unwrap()["here"].clone();
    assert_eq!(here(s.phone("GET", "/api/admin/state", None)), false);
    assert_eq!(here(s.here("GET", "/api/admin/state", None)), true);
    // the tidy-up is off: nothing to start
    assert_eq!(s.phone("POST", "/api/kb/tidy", Some("{}")).0, 409);
}

#[test]
fn notes_are_written_from_the_phone_only_with_typing_on() {
    let s = start("write", json!({ "kb_on": true }), true, false, false);
    let raw: Value = serde_json::from_str(&s.phone("GET", "/api/kb/raw?p=b.md", None).2).unwrap();
    let body = json!({ "p": "b.md", "text": "# Two\n", "have": raw["have"] }).to_string();
    let new = r#"{"dir":"","title":"Made here","tags":"a, #b","text":"hi"}"#;
    assert_eq!(s.phone("POST", "/api/kb/save", Some(&body)).0, 403);
    assert_eq!(s.phone("POST", "/api/kb/new", Some(new)).0, 403);
    assert_eq!(fs::read_to_string(s.kb.join("b.md")).unwrap(), "# Second");
    assert_eq!(s.here("POST", "/api/kb/save", Some(&body)).0, 200, "this computer needs no switch");
    drop(s);
    let s = start("write2", json!({ "kb_on": true }), true, true, false);
    let raw: Value = serde_json::from_str(&s.phone("GET", "/api/kb/raw?p=b.md", None).2).unwrap();
    let body = json!({ "p": "b.md", "text": "# Two\n", "have": raw["have"] }).to_string();
    assert_eq!(s.phone("POST", "/api/kb/save", Some(&body)).0, 200);
    assert_eq!(s.phone("POST", "/api/kb/save", Some(&body)).0, 409, "changed since");
    let v: Value = serde_json::from_str(&s.phone("POST", "/api/kb/new", Some(new)).2).unwrap();
    assert_eq!(v["p"], "made-here.md");
    assert!(fs::read_to_string(s.kb.join("made-here.md")).unwrap().contains("tags: [a, b]"));
    for p in ["../settings.json", ".git/config", "x.html"] {
        assert_eq!(s.phone("GET", &format!("/api/kb/raw?p={p}"), None).0, 404, "{p}");
        assert_eq!(s.phone("POST", "/api/kb/save", Some(&json!({ "p": p, "text": "x", "have": "0-0" }).to_string())).0, 404, "{p}");
    }
}
