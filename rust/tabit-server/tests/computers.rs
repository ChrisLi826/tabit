//! The user's other computers in Tabit Chat: two tabit servers side by side,
//! with a way between them that needs neither Tailscale nor curl.

use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tabit_server::bridge::mock::MockBridge;
use tabit_server::computers::{Answer, Ask, Computers, Wire};
use tabit_server::{AppRouter, ChatService, MirrorPoller, ServerConfig, TabitBridge, TabitServer};

const OWNER: &str = "me@example.com";
const KEY: &str = "kkkkkkkkkkkkkkkkkkkkkkkk";

/// Straight to the other server's socket, as Tailscale Serve would.
#[derive(Default)]
struct Fake {
    sock: Mutex<Option<PathBuf>>,
    status: Mutex<Value>,
    asked: Mutex<Vec<String>>,
    /// What a computer that means harm answers, to all but its list.
    evil: Mutex<Option<String>>,
    open: Arc<AtomicUsize>,
}

/// Counts the answers that are still read from.
struct Open(UnixStream, Arc<AtomicUsize>);
impl Read for Open {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(buf)
    }
}
impl Drop for Open {
    fn drop(&mut self) {
        self.1.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Wire for Fake {
    fn status(&self) -> Option<Value> {
        Some(self.status.lock().unwrap().clone())
    }

    fn ask(&self, host: &str, ask: &Ask) -> Option<Answer> {
        self.asked.lock().unwrap().push(format!("{} {host}{}", ask.method, ask.target));
        assert!(["mac.t.ts.net", "desk.t.ts.net"].contains(&host), "{host}");
        if let Some(e) = self.evil.lock().unwrap().clone().filter(|_| ask.target != "/api/chats") {
            self.open.fetch_add(1, Ordering::SeqCst);
            return Answer::read(std::io::Cursor::new(e.into_bytes()));
        }
        let mut s = UnixStream::connect(self.sock.lock().unwrap().as_ref()?).ok()?;
        let mut head = format!("{} {} HTTP/1.1\r\nHost: localhost\r\nTailscale-User-Login: {OWNER}\r\n", ask.method, ask.target);
        for (k, v) in &ask.headers {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        head.push_str(&format!("Content-Length: {}\r\n\r\n", ask.body.len()));
        s.write_all(head.as_bytes()).ok()?;
        s.write_all(ask.body).ok()?;
        self.open.fetch_add(1, Ordering::SeqCst);
        Answer::read(Open(s, Arc::clone(&self.open)))
    }
}

fn dir(label: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("tabit-pcs-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

struct Box_ {
    base: PathBuf,
    bridge: Arc<MockBridge>,
    chat: Arc<ChatService>,
    server: TabitServer,
    router: Arc<AppRouter>,
}

fn tabit(label: &str, wire: Option<Arc<Fake>>) -> Box_ {
    let base = dir(label);
    let bridge = MockBridge::new(base.clone());
    let sock = base.join("r.sock");
    let chat = ChatService::new(bridge.clone(), sock.clone(), OWNER.into());
    let mut router = AppRouter::new(bridge.clone(), chat.clone());
    // never the real Tailscale of the computer that runs the tests
    router.computers = Computers::new(wire.unwrap_or_default(), base.join("computers.json"));
    chat.set_computers(Arc::clone(&router.computers));
    bridge.computers_on.store(true, Ordering::Relaxed);
    let router = Arc::new(router);
    let server = TabitServer::start(
        Arc::clone(&router),
        ServerConfig { unix_sock: Some(sock), owner: OWNER.into(), local_bind: Some("127.0.0.1:0".into()), local_key: KEY.into() },
    )
    .unwrap();
    Box_ { base, bridge, chat, server, router }
}

fn open(t: &Box_, method: &str, target: &str, more: &str, body: &[u8]) -> TcpStream {
    let port = t.server.local_port.unwrap();
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let head = format!("{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nCookie: tabit_key={KEY}\r\n{more}Content-Length: {}\r\n\r\n", body.len());
    s.write_all(head.as_bytes()).unwrap();
    s.write_all(body).unwrap();
    s
}

fn ask(t: &Box_, method: &str, target: &str, more: &str, body: &[u8]) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let a = Answer::read(open(t, method, target, more, body)).expect("an answer");
    let (status, headers, mut out) = (a.status, a.headers, Vec::new());
    let mut from = a.body;
    let _ = from.read_to_end(&mut out); // refused before the body was read: cut off after the answer
    (status, headers, out)
}

fn get(t: &Box_, target: &str) -> (u16, Value) {
    let (s, _, b) = ask(t, "GET", target, "", b"");
    (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

fn post(t: &Box_, target: &str, body: Value) -> (u16, Value) {
    let (s, _, b) = ask(t, "POST", target, "X-Tabit: 1\r\nContent-Type: application/json\r\n", body.to_string().as_bytes());
    (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

/// Look until `ok` says yes, as a page does every few seconds.
fn look(t: &Box_, what: &str, ok: impl Fn(&Value) -> bool) -> Value {
    let end = Instant::now() + Duration::from_secs(12);
    loop {
        let (s, v) = get(t, "/api/computers");
        assert_eq!(s, 200);
        if ok(&v) {
            return v;
        }
        assert!(Instant::now() < end, "{what}: {v}");
        thread::sleep(Duration::from_millis(50));
    }
}

fn status(online: bool) -> Value {
    let mac = json!({ "UserID": 7, "HostName": "Ann's Mac", "DNSName": "mac.t.ts.net.", "OS": "macOS", "Online": online, "TailscaleIPs": ["100.64.0.9", "fd7a::9"] });
    json!({ "Self": { "UserID": 7, "HostName": "desk", "DNSName": "desk.t.ts.net." }, "Peer": { "a": mac } })
}

fn pair(label: &str) -> (Box_, Box_, Arc<Fake>) {
    let mac = tabit(&format!("{label}-mac"), None);
    let wire = Arc::new(Fake::default());
    *wire.sock.lock().unwrap() = Some(mac.base.join("r.sock"));
    *wire.status.lock().unwrap() = status(true);
    let desk = tabit(&format!("{label}-desk"), Some(Arc::clone(&wire)));
    (desk, mac, wire)
}

fn done(ts: [Box_; 2]) {
    for t in ts {
        t.server.stop();
        let _ = std::fs::remove_dir_all(&t.base);
    }
}

fn new_chat(t: &Box_, title: &str) -> String {
    let (s, v) = post(t, "/api/chats", json!({ "title": title, "cwd": t.base.display().to_string() }));
    assert_eq!(s, 200, "{v}");
    v["chat"]["id"].as_str().unwrap().to_string()
}

#[test]
fn the_other_computers_chats_are_listed_and_used_from_here() {
    let (desk, mac, wire) = pair("use");
    let here = new_chat(&desk, "on the desk");
    let there = new_chat(&mac, "on the mac");
    assert!(wire.asked.lock().unwrap().is_empty(), "nothing is asked while no page looks");

    let v = look(&desk, "the mac shows", |v| v["computers"][0]["data"]["chats"].is_array());
    assert_eq!((v["me"].as_str(), v["computers"].as_array().unwrap().len()), (Some("desk"), 1));
    let pc = &v["computers"][0];
    assert_eq!((pc["id"].as_str(), pc["name"].as_str(), pc["on"].as_bool()), (Some("mac"), Some("Ann's Mac"), Some(true)));
    let id = format!("mac~{there}");
    let row = pc["data"]["chats"].as_array().unwrap().iter().find(|c| c["title"] == "on the mac").expect("its chat");
    assert_eq!(row["id"], json!(id));
    // our own list is as it was: nothing of the other one in it
    let own = get(&desk, "/api/chats").1;
    assert!(own["chats"].as_array().unwrap().iter().all(|c| c["title"] != "on the mac") && own.get("computers").is_none());

    // read, renamed, and gone from the list there
    assert_eq!(get(&desk, &format!("/api/chats/{id}")).1["meta"]["title"], "on the mac");
    let (s, e) = post(&desk, &format!("/api/chats/{id}/edit"), json!({ "title": "new name" }));
    assert_eq!(s, 200, "{e}");
    look(&desk, "the new name", |v| v["computers"][0]["data"]["chats"].as_array().is_some_and(|c| c.iter().any(|c| c["title"] == "new name")));
    assert_eq!(get(&mac, &format!("/api/chats/{there}")).1["meta"]["title"], "new name");
    // the same words for an id that is only here, or nowhere
    assert_eq!(get(&desk, &format!("/api/chats/{here}")).1["meta"]["title"], "on the desk");
    assert_eq!(get(&desk, "/api/chats/mac~nosuch").0, 404);
    for t in ["/api/chats/other~x", "/api/chats/evil.example~x", "/api/chats/~x", "/api/file?path=/etc/hostname&pc=evil.example"] {
        assert_eq!(get(&desk, t).0, 404, "{t}");
    }
    assert!(wire.asked.lock().unwrap().iter().all(|a| a.contains(" mac.t.ts.net/")));
    // a page of another site may not write there either
    let (s, ..) = ask(&desk, "POST", &format!("/api/chats/{id}/edit"), "Content-Type: application/json\r\n", br#"{"title":"x"}"#);
    assert_eq!(s, 403);
    done([desk, mac]);
}

#[test]
fn a_new_chat_is_started_on_the_other_computer() {
    let (desk, mac, wire) = pair("new");
    let v = look(&desk, "the mac shows", |v| v["computers"][0]["data"].is_object());
    assert_eq!(v["new"], json!(true));
    let data = &v["computers"][0]["data"];
    // what the form asks for is that computer's own, its usage too
    for k in ["usage", "accounts", "clis", "models", "efforts"] {
        assert!(data[k].is_array(), "{k}: {data}");
    }
    assert!(data.get("groups").is_none());

    // its folders: seen, and a new one made
    let (s, v) = get(&desk, &format!("/api/dirs?path={}&pc=mac", mac.base.display()));
    assert_eq!(s, 200, "{v}");
    let (s, v) = post(&desk, "/api/dirs/new?pc=mac", json!({ "parent": mac.base.display().to_string(), "name": "work" }));
    assert_eq!(s, 200, "{v}");
    assert!(mac.base.join("work").is_dir() && !desk.base.join("work").exists());
    let (s, v) = post(&desk, "/api/chats/sessions?pc=mac", json!({ "cli": "nosuch", "cwd": "~" }));
    assert_eq!(s, 400, "its own answer comes back: {v}");

    let (s, v) = post(&desk, "/api/chats?pc=mac", json!({ "title": "made from the desk", "cwd": path_in(&mac, "work") }));
    assert_eq!(s, 200, "{v}");
    let id = v["chat"]["id"].as_str().unwrap().to_string();
    let there = id.strip_prefix("mac~").expect("the computer's name is in front").to_string();
    let titles = |t: &Box_| get(t, "/api/chats").1["chats"].as_array().unwrap().iter().filter(|c| c["title"] == "made from the desk").count();
    assert_eq!((titles(&mac), titles(&desk)), (1, 0));
    assert_eq!(get(&mac, &format!("/api/chats/{there}")).1["meta"]["title"], "made from the desk");
    assert_eq!(get(&desk, &format!("/api/chats/{id}")).1["meta"]["title"], "made from the desk");
    // what went over: no name of a computer, or the other one would look for it
    let asked = wire.asked.lock().unwrap().clone();
    assert!(asked.iter().any(|a| a == "POST mac.t.ts.net/api/chats"), "{asked:?}");
    assert!(asked.iter().all(|a| !a.contains("pc=")), "{asked:?}");

    // not a computer of ours, not from a page of another site, not when it is off here
    assert_eq!(post(&desk, "/api/chats?pc=evil.example", json!({ "title": "x" })).0, 404);
    assert_eq!(ask(&desk, "POST", "/api/chats?pc=mac", "Content-Type: application/json\r\n", b"{}").0, 403);
    desk.bridge.computers_on.store(false, Ordering::Relaxed);
    assert_eq!(post(&desk, "/api/chats?pc=mac", json!({ "title": "x" })).0, 404);
    assert_eq!(titles(&desk), 0);
    done([desk, mac]);
}

fn path_in(t: &Box_, name: &str) -> String {
    t.base.join(name).display().to_string()
}

#[test]
fn files_go_to_the_computer_of_the_chat() {
    let (desk, mac, _wire) = pair("files");
    look(&desk, "the mac shows", |v| v["computers"][0]["data"].is_object());
    let big = vec![7u8; 9 * 1024 * 1024];
    let up = "X-Tabit: 1\r\nContent-Type: application/octet-stream\r\n";
    let (s, _, b) = ask(&desk, "POST", "/api/upload?name=a%20b.bin&pc=mac", up, &big);
    let v: Value = serde_json::from_slice(&b).unwrap();
    assert_eq!(s, 200, "{v}");
    let path = PathBuf::from(v["path"].as_str().unwrap());
    assert!(path.starts_with(&mac.bridge.share), "{path:?}");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), big.len() as u64);
    // and one of its files is shown with what keeps a page in it from acting
    let page = mac.base.join("p.html");
    std::fs::write(&page, "<script>1</script>").unwrap();
    let target = format!("/api/file?path={}&render=1&pc=mac", page.display());
    let (s, h, b) = ask(&desk, "GET", &target, "", b"");
    assert_eq!((s, b.as_slice()), (200, &b"<script>1</script>"[..]));
    let csp = h.iter().find(|(k, _)| k == "content-security-policy").map(|(_, v)| v.as_str()).unwrap_or("");
    assert!(csp.contains("sandbox"), "{h:?}");
    done([desk, mac]);
}

/// A page from the other computer must not act as one of ours, whatever that
/// computer says about it.
#[test]
fn a_page_from_another_computer_never_runs_here() {
    let (desk, mac, wire) = pair("evil");
    look(&desk, "the mac shows", |v| v["computers"][0]["data"].is_object());
    let more = [
        "",
        "Content-Security-Policy: frame-ancestors 'self'\r\nX-Frame-Options: SAMEORIGIN\r\n",
        "Content-Security-Policy: default-src *\r\nX-Content-Type-Options: x\r\nCache-Control: max-age=9999\r\nSet-Cookie: tabit_key=x\r\n",
        "Content-Disposition: inline\rContent-Security-Policy: x\r\n",
    ];
    for (more, status) in more.iter().flat_map(|m| [(m, 200), (m, 404)]) {
        for ctype in ["text/html", "image/svg+xml", "text/event-stream", "application/xhtml+xml"] {
            *wire.evil.lock().unwrap() = Some(format!("HTTP/1.1 {status} OK\r\nContent-Type: {ctype}\r\n{more}\r\n<script>1</script>"));
            for t in ["/api/file?path=/x.html&render=1&pc=mac", "/api/chats/mac~x/page", "/api/tabs/mac~x/screen", "/api/desk/live?pc=mac", "/api/dirs?path=~&pc=mac"] {
                let (s, h, b) = ask(&desk, "GET", t, "", b"");
                let all = |name: &str| h.iter().filter(|(k, _)| k == name).map(|(_, v)| v.as_str()).collect::<Vec<_>>();
                assert_eq!((s, b.as_slice()), (status, &b"<script>1</script>"[..]), "{t}");
                let csp = all("content-security-policy");
                assert!(csp.len() == 1 && csp[0].starts_with("sandbox; default-src 'none'"), "{t} {more:?}: {h:?}");
                assert_eq!((all("x-content-type-options"), all("x-frame-options"), all("cache-control")), (vec!["nosniff"], vec!["SAMEORIGIN"], vec!["no-store"]), "{t}: {h:?}");
                assert!(all("set-cookie").is_empty(), "{h:?}");
            }
        }
    }
    // a control character in a header does not reach the page
    *wire.evil.lock().unwrap() = Some("HTTP/1.1 200 OK\r\nContent-Type: text/html\rX-A: b\r\n\r\nx".into());
    let mut raw = Vec::new();
    let _ = open(&desk, "GET", "/api/file?path=/x&pc=mac", "", b"").read_to_end(&mut raw);
    let raw = String::from_utf8_lossy(&raw).replace("\r\n", "\n");
    assert!(raw.contains("text/html X-A: b") && !raw.contains('\r'), "{raw}");
    done([desk, mac]);
}

#[test]
fn the_screen_of_the_other_computer_is_seen_and_used_from_here() {
    let (desk, mac, _wire) = pair("desk");
    look(&desk, "the mac shows", |v| v["computers"][0]["data"].is_object());
    // off there: it says why, and nothing is clicked
    assert_eq!(get(&desk, "/api/desk/state?pc=mac").1["ok"], false);
    assert_eq!(post(&desk, "/api/desk/tap?pc=mac", json!({ "x": 0.5, "y": 0.5 })).0, 403);
    *mac.bridge.desk_why.lock().unwrap() = None;
    let v = get(&desk, "/api/desk/state?pc=mac").1;
    assert_eq!((&v["ok"], &v["here"], &v["pc"]), (&json!(true), &json!(false), &json!("mac")), "{v}");
    let own = get(&desk, "/api/desk/state").1;
    assert_eq!((&own["ok"], own.get("pc")), (&json!(false), None), "our own is still off");

    // the picture comes as it is there, also to a page that takes gzip
    let (s, h, b) = ask(&desk, "GET", "/api/desk/live?have=&wait=0&pc=mac", "Accept-Encoding: gzip\r\n", b"");
    let head = |k: &str| h.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
    assert_eq!(s, 200);
    assert!(head("x-desk-id").is_some() && head("x-desk-size").is_some() && head("content-encoding").is_none(), "{h:?}");
    let bytes: usize = head("x-desk-parts").unwrap().split(';').map(|p| p.rsplit(',').next().unwrap().parse::<usize>().unwrap()).sum();
    assert_eq!(bytes, b.len());

    let (s, e) = post(&desk, "/api/desk/tap?pc=mac", json!({ "x": 0.5, "y": 0.5 }));
    assert_eq!(s, 200, "{e}");
    assert_eq!((mac.bridge.desk_inputs.lock().unwrap().len(), desk.bridge.desk_inputs.lock().unwrap().len()), (1, 0));
    // a page of another site may not click there
    assert_eq!(ask(&desk, "POST", "/api/desk/tap?pc=mac", "Content-Type: application/json\r\n", br#"{"x":0.5,"y":0.5}"#).0, 403);
    assert_eq!(mac.bridge.desk_inputs.lock().unwrap().len(), 1);

    // our page, open on the mac itself, asks for the mac's screen
    let from = |ip: &str| {
        let mut s = UnixStream::connect(desk.base.join("r.sock")).unwrap();
        s.write_all(format!("GET /api/desk/state?pc=mac HTTP/1.1\r\nHost: localhost\r\nTailscale-User-Login: {OWNER}\r\nX-Forwarded-For: {ip}\r\n\r\n").as_bytes()).unwrap();
        let (mut out, a) = (Vec::new(), Answer::read(s).unwrap());
        let mut body = a.body;
        body.read_to_end(&mut out).unwrap();
        serde_json::from_slice::<Value>(&out).unwrap()["here"].clone()
    };
    assert_eq!((from("100.64.0.9"), from("fd7a::9"), from("100.64.0.8")), (json!(true), json!(true), json!(false)));
    done([desk, mac]);
}

#[test]
fn a_live_chat_comes_through_and_ends_with_the_page() {
    let (desk, mac, wire) = pair("live");
    let there = new_chat(&mac, "on the mac");
    look(&desk, "the mac shows", |v| v["computers"][0]["data"].is_object());
    let settled = Instant::now() + Duration::from_secs(5);
    while wire.open.load(Ordering::SeqCst) > 0 && Instant::now() < settled {
        thread::sleep(Duration::from_millis(20));
    }
    let page = Answer::read(open(&desk, "GET", &format!("/api/chats/mac~{there}/events?tail=100&since=0"), "", b"")).unwrap();
    assert_eq!((page.status, page.header("content-type")), (200, Some("text/event-stream")));
    assert_eq!(wire.open.load(Ordering::SeqCst), 1);
    let mut lines = BufReader::new(page.body);
    let mut next = |want: &str| {
        let mut l = String::new();
        loop {
            l.clear();
            assert!(lines.read_line(&mut l).unwrap() > 0, "the stream ended before {want}");
            if l.contains(want) {
                return;
            }
        }
    };
    next("on the mac");
    // a word there is here at once, not when something fills up
    let say = |text: &str| mac.chat.emit_chat(&there, json!({ "t": "text", "text": text }).as_object().unwrap().clone());
    let t = Instant::now();
    say("a word from the mac");
    next("a word from the mac");
    assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
    // the page goes: the way to the other computer is closed too
    drop(lines);
    let end = Instant::now() + Duration::from_secs(10);
    while wire.open.load(Ordering::SeqCst) > 0 {
        say("is anybody there?"); // each word writes to the page that left
        assert!(Instant::now() < end, "the stream is still open");
        thread::sleep(Duration::from_millis(150));
    }
    done([desk, mac]);
}

#[test]
fn a_computer_that_is_off_or_says_no_is_shown_as_that() {
    let (desk, mac, wire) = pair("off");
    new_chat(&mac, "on the mac");
    look(&desk, "the mac shows", |v| v["computers"][0]["data"]["chats"].as_array().is_some_and(|c| !c.is_empty()));
    // it does not answer any more: its last chats stay, and it says since when
    let sock = wire.sock.lock().unwrap().take();
    let v = look(&desk, "off", |v| v["computers"][0]["on"] == false);
    assert!(v["computers"][0]["seen"].as_f64().unwrap() > 1e9 && v["computers"][0]["data"]["chats"].is_array());
    let (s, e) = post(&desk, "/api/chats/mac~x/send", json!({ "text": "hi" }));
    assert_eq!((s, e["error"].as_str()), (503, Some("Ann's Mac is off")));
    // back again
    *wire.sock.lock().unwrap() = sock;
    look(&desk, "on again", |v| v["computers"][0]["on"] == true);

    // another tabit of the same user starts and Tailscale sees nobody: known from before
    *wire.status.lock().unwrap() = status(false);
    let mut later = AppRouter::new(desk.bridge.clone(), desk.chat.clone());
    later.computers = Computers::new(wire.clone(), desk.base.join("computers.json"));
    let mut v = later.computers.view();
    for _ in 0..100 {
        if v["busy"] == false {
            break;
        }
        thread::sleep(Duration::from_millis(20));
        v = later.computers.view();
    }
    assert_eq!((v["computers"][0]["name"].as_str(), v["computers"][0]["on"].as_bool()), (Some("Ann's Mac"), Some(false)), "{v}");
    done([desk, mac]);
}

#[test]
fn a_question_goes_one_hop_only() {
    let (desk, mac, wire) = pair("hop");
    look(&desk, "the mac shows", |v| v["computers"][0]["data"].is_object());
    // what another tabit asks us is answered from here alone
    let n = wire.asked.lock().unwrap().len();
    let hop = "X-Tabit-Peer: 1\r\n";
    let (s, _, b) = ask(&desk, "GET", "/api/computers", hop, b"");
    assert_eq!((s, serde_json::from_slice::<Value>(&b).unwrap()["computers"].clone()), (200, json!([])));
    assert_eq!(ask(&desk, "GET", "/api/chats/mac~x", hop, b"").0, 404);
    assert_eq!(wire.asked.lock().unwrap().len(), n);
    // and an id with two names in it does not travel on
    assert_eq!(get(&desk, "/api/chats/mac~desk~x").0, 404);
    done([desk, mac]);
}

/// One side of a talk between AI tabs: a tab "claude" with a transcript, and
/// what the mirror keeps between its looks.
struct Side {
    b: Arc<dyn TabitBridge>,
    says: PathBuf,
    rosters: PathBuf,
    missed: HashMap<String, usize>,
    written: HashMap<String, String>,
    seen: HashSet<String>,
}

impl Side {
    fn new(t: &Box_, title: &str) -> Side {
        let says = t.base.join("says.jsonl");
        std::fs::write(&says, "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"go\"}}\n").unwrap();
        let mut tabs = t.bridge.tabs.lock().unwrap();
        let tab = tabs.get_mut("tab-1").unwrap();
        (tab.title, tab.transcript) = (title.into(), says.display().to_string());
        drop(tabs);
        Side { b: t.bridge.clone(), says, rosters: t.base.join("rosters"), missed: HashMap::new(), written: HashMap::new(), seen: HashSet::new() }
    }

    fn tick(&mut self, t: &Box_) {
        MirrorPoller::tick_once(&self.b, &t.chat, Some(&self.rosters), &mut self.missed, &mut self.written, &mut self.seen);
    }

    /// The AI in the tab says this.
    fn say(&mut self, t: &Box_, text: &str) {
        let line = json!({ "type": "assistant", "message": { "role": "assistant", "content": [{ "type": "text", "text": text }] } });
        let mut f = std::fs::OpenOptions::new().append(true).open(&self.says).unwrap();
        writeln!(f, "{line}").unwrap();
        self.tick(t);
    }

    fn roster(&self) -> String {
        std::fs::read_to_string(self.rosters.join("tab-1.roster")).unwrap_or_default()
    }
}

fn typed(t: &Box_) -> Vec<String> {
    t.bridge.sent.lock().unwrap().iter().filter(|(id, op, _)| id == "tab-1" && op == "send").map(|(_, _, x)| x.clone()).collect()
}

fn wait(what: &str, ok: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(8);
    while !ok() {
        assert!(Instant::now() < end, "{what}");
        thread::sleep(Duration::from_millis(30));
    }
}

fn events(t: &Box_, kind: &str) -> Vec<Value> {
    let id = t.chat.mirrored_targets()[0].0.clone();
    let all = t.chat.chat_history(false, &id, u64::MAX >> 1).1["events"].as_array().cloned().unwrap_or_default();
    all.into_iter().filter(|e| e["t"] == kind).collect()
}

#[test]
fn an_ai_tab_writes_to_one_on_another_computer_and_gets_an_answer() {
    let (desk, mac, _wire) = pair("talk");
    // the mac's own way back to the desk
    let back = Arc::new(Fake::default());
    *back.sock.lock().unwrap() = Some(desk.base.join("r.sock"));
    let peer = json!({ "UserID": 7, "HostName": "desk", "DNSName": "desk.t.ts.net.", "OS": "linux", "Online": true });
    *back.status.lock().unwrap() = json!({ "Self": { "UserID": 7, "HostName": "Ann's Mac", "DNSName": "mac.t.ts.net." }, "Peer": { "a": peer } });
    mac.chat.set_computers(Computers::new(back, mac.base.join("back.json")));
    let (mut d, mut m) = (Side::new(&desk, "Tabit Release"), Side::new(&mac, "Mac Build"));
    // both have their tab before they first look at each other
    for (s, t) in [(&mut d, &desk), (&mut m, &mac)] {
        t.bridge.computers_on.store(false, Ordering::Relaxed);
        s.tick(t);
        t.bridge.computers_on.store(true, Ordering::Relaxed);
    }
    for _ in 0..40 {
        d.tick(&desk);
        m.tick(&mac);
        if d.roster().contains("@mac/mac-build") && m.roster().contains("@desk/tabit-release") {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert!(d.roster().contains("You are the AI tab @tabit-release") && d.roster().contains("other computers there are: @mac/mac-build."), "{}", d.roster());
    assert!(m.roster().contains("@desk/tabit-release"), "{}", m.roster());
    // words between tool calls can come as a summary: the line has to be in the last ones
    assert!(d.roster().contains("last message of a turn") && d.roster().contains("Never between tool calls"), "{}", d.roster());

    // there, and marked with where it is from; the chat here shows that it went
    d.say(&desk, "All done here.\n@mac/mac-build: please build it\n@types/node: not a name");
    wait("the message is typed on the mac", || typed(&mac).len() == 1);
    assert_eq!(typed(&mac)[0], "[from @desk/tabit-release]: All done here.\n@mac/mac-build: please build it\n@types/node: not a name");
    wait("the relay shows", || events(&desk, "relay").iter().any(|e| e["to"] == "mac/mac-build"));
    // and back
    m.say(&mac, "@desk/tabit-release: it builds");
    wait("the answer is typed here", || typed(&desk).len() == 1);
    assert_eq!(typed(&desk)[0], "[from @mac/mac-build]: @desk/tabit-release: it builds");

    // they cannot go on for ever without the user: 6 in all
    for n in 0..5 {
        let (t, s, to) = if n % 2 == 0 { (&desk, &mut d, "@mac/mac-build: more") } else { (&mac, &mut m, "@desk/tabit-release: more") };
        s.say(t, to);
        thread::sleep(Duration::from_millis(300));
    }
    assert_eq!(typed(&desk).len() + typed(&mac).len(), 6, "{:?} {:?}", typed(&desk), typed(&mac));
    assert!(!events(&desk, "notice").is_empty(), "it says why it stopped");

    // a name that is not there is said, with those that are
    desk.chat.handle_chats_api("POST", &[&desk.chat.mirrored_targets()[0].0, "send"], &json!({ "text": "go on" }));
    d.say(&desk, "@mac/nobody: hello");
    wait("why it could not go", || events(&desk, "error").iter().any(|e| e["text"].as_str().is_some_and(|t| t.contains("@mac/nobody") && t.contains("@mac/mac-build"))));
    // switched off: such a line stays here, and no name is given out
    desk.bridge.computers_on.store(false, Ordering::Relaxed);
    let n = typed(&mac).len();
    d.say(&desk, "@mac/mac-build: hello");
    thread::sleep(Duration::from_millis(400));
    assert_eq!(typed(&mac).len(), n);
    assert!(!d.roster().contains("@mac/"));
    done([desk, mac]);
}

/// With the real Tailscale and curl, for a try by hand on a computer that has
/// another one with a tabit. It only looks, and prints numbers, no names:
///     cargo test -p tabit-server --test computers -- --ignored --nocapture
#[test]
#[ignore = "needs a real second computer"]
fn the_real_ones() {
    let me = tabit("real", None);
    let pcs = Computers::new(Arc::new(tabit_server::computers::Curl), me.base.join("real.json"));
    let t = Instant::now();
    let mut v = pcs.view();
    while (v["busy"] == true || v["computers"].as_array().unwrap().is_empty()) && t.elapsed() < Duration::from_secs(15) {
        thread::sleep(Duration::from_millis(50));
        v = pcs.view();
    }
    println!("found {} in {:?}", v["computers"].as_array().unwrap().len(), t.elapsed());
    for c in v["computers"].as_array().unwrap() {
        println!("  on {} os {} chats {:?} note {:?}", c["on"], c["os"], c["data"]["chats"].as_array().map(Vec::len), c["note"]);
    }
    let _ = &me.router;
    me.server.stop();
}
