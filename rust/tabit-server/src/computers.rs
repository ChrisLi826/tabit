//! The user's other computers in Tabit Chat: one list of chats for all of
//! them, and a way through this tabit to the chats on another one.
//!
//! Tailscale says which computers are the user's own; the ones where a tabit
//! answers are shown. This tabit asks theirs over the address that a phone
//! uses, so the other one needs nothing new, and lets us in because the
//! question comes from the same Tailscale login.
//!
//! - While no page looks at the list they are asked every five minutes, for
//!   the names of their tabs: an AI tab here can write to one there.
//! - Only computers on our own list are asked, never an address from a page.
//! - One hop: a question that came from another tabit is never passed on, or
//!   two of them would ask each other forever.
//! - What is typed goes through stdin, never in a program's arguments, and
//!   the asker's cookies and names are not passed on.
//!
//! A chat of another computer has that computer's name in front of its id:
//! `macbook-air~3f2a`.

use crate::http::{parse_query, pct_decode, pct_encode, split_target, HttpRequest, ResponseMeta, StreamRegistry, StreamWriter};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Between a computer's name and the id of what is on it.
pub const MARK: char = '~';
/// On every question to another tabit.
pub const HOP: &str = "X-Tabit-Peer";

/// How often Tailscale is asked which computers there are.
const LOOK: Duration = Duration::from_secs(60);
/// How often a computer with a tabit is asked for its chats, while a page looks.
const ASK: Duration = Duration::from_secs(4);
/// How often one without a tabit is tried again, and all of them are asked
/// while no page looks.
const TRY: Duration = Duration::from_secs(300);
/// Lost looks in a row before a computer counts as off.
const LOST: u32 = 2;
/// A computer not seen for this long is no longer shown.
const FORGET_S: f64 = 14.0 * 86400.0;
/// Seconds without a word on a live stream before it is given up.
const STALL_S: &str = "25";
/// The most one answer may hold (the biggest file a tabit gives out).
const MAX_ANSWER: u64 = 64 * 1024 * 1024;

/// One question to another tabit.
pub struct Ask<'a> {
    pub method: &'a str,
    /// Path and query.
    pub target: &'a str,
    pub headers: Vec<(&'a str, String)>,
    pub body: &'a [u8],
    /// None: as long as it goes on (a live stream).
    pub seconds: Option<u32>,
}

pub struct Answer {
    pub status: u16,
    /// Names in lower case.
    pub headers: Vec<(String, String)>,
    pub body: Box<dyn Read + Send>,
}

impl Answer {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    /// Status, headers and the start of the body from what a server sent.
    pub fn read(from: impl Read + Send + 'static) -> Option<Answer> {
        let mut r = BufReader::new(from);
        let mut line = String::new();
        r.read_line(&mut line).ok()?;
        let status = line.split_whitespace().nth(1)?.parse().ok()?;
        let mut headers = Vec::new();
        loop {
            line.clear();
            if r.read_line(&mut line).ok()? == 0 || line.trim_end().is_empty() {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                // a lone \r could end the line for a browser
                headers.push((k.trim().to_ascii_lowercase(), v.trim().replace(|c: char| c.is_control(), " ")));
            }
        }
        Some(Answer { status, headers, body: Box::new(r) })
    }

    fn all(self) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        self.body.take(MAX_ANSWER + 1).read_to_end(&mut out).ok()?;
        (out.len() as u64 <= MAX_ANSWER).then_some(out)
    }
}

/// The way to the other computers; tests have one of their own.
pub trait Wire: Send + Sync {
    /// `tailscale status --json`.
    fn status(&self) -> Option<Value>;
    /// None: no answer.
    fn ask(&self, host: &str, ask: &Ask) -> Option<Answer>;
}

/// `tailscale` and `curl`: nothing to build in, and both are here already.
pub struct Curl;

/// curl's words as they come; dropped, curl ends too.
struct Ends(Child, std::process::ChildStdout);

impl Read for Ends {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.1.read(buf)
    }
}

impl Drop for Ends {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Wire for Curl {
    fn status(&self) -> Option<Value> {
        use crate::tailscale::{Runner, SystemRunner};
        let argv = ["tailscale", "status", "--json"].map(String::from);
        let out = SystemRunner.run(&argv, &[], Duration::from_secs(5)).ok()?;
        serde_json::from_str(&out.stdout).ok()
    }

    fn ask(&self, host: &str, ask: &Ask) -> Option<Answer> {
        let mut c = Command::new("curl");
        // -N: a live stream comes line by line. HTTP/1.1 has a head that is
        // easy to read, and no "100 Continue" before it without Expect
        // -g: an address is taken as it is, [ ] and { } too
        c.args(["-q", "-g", "-s", "-N", "-i", "--http1.1", "--noproxy", "*", "--connect-timeout", "5", "-H", "Expect:", "-X", ask.method]);
        match ask.seconds {
            Some(s) => c.args(["--max-time", &s.to_string()]),
            // a live stream says "alive" every 10 seconds. One that says
            // nothing at all is a computer that went to sleep: end it, and
            // the page sees that and tries again
            None => c.args(["--speed-limit", "1", "--speed-time", STALL_S]),
        };
        for (k, v) in &ask.headers {
            c.args(["-H", &format!("{k}: {v}")]);
        }
        let sends = ask.method == "POST";
        if sends {
            c.args(["--data-binary", "@-"]);
        }
        c.arg(format!("https://{host}{}", ask.target));
        let mut child = c.stdin(if sends { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
        if let Some(mut i) = child.stdin.take() {
            let _ = i.write_all(ask.body);
        }
        let out = child.stdout.take()?;
        Answer::read(Ends(child, out))
    }
}

/// Another computer of the user's.
#[derive(Default)]
struct Pc {
    name: String,
    host: String,
    os: String,
    /// Its addresses in Tailscale.
    ips: Vec<String>,
    /// Tailscale sees it.
    up: bool,
    /// A tabit answered there, now or before.
    tabit: bool,
    lost: u32,
    seen: f64,
    /// What its AI tabs are called there (@name), in order.
    names: Vec<String>,
    /// Why its chats cannot be shown, in its own words.
    note: String,
    /// Its `/api/chats`, with our names for the ids.
    data: Option<Value>,
    hash: String,
    asked: Option<Instant>,
    asking: bool,
}

impl Pc {
    fn on(&self) -> bool {
        self.up && self.lost < LOST
    }

    fn due(&self, every: Duration) -> bool {
        let every = if self.tabit { every } else { TRY };
        self.up && !self.asking && self.asked.is_none_or(|t| t.elapsed() >= every)
    }
}

#[derive(Default)]
struct State {
    me: String,
    /// Our own name in Tailscale, as the others know us.
    my_id: String,
    pcs: BTreeMap<String, Pc>,
    looked: Option<Instant>,
    looking: bool,
}

pub struct Computers {
    wire: Arc<dyn Wire>,
    /// The computers known from before: name and when they were seen last.
    file: PathBuf,
    st: Mutex<State>,
}

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// The user's other computers in `tailscale status --json`: (id, name, host,
/// os, on), and our own (id, name). Not a phone, not a tagged machine, not one
/// that somebody else shared.
#[allow(clippy::type_complexity)]
fn own_computers(st: &Value) -> ((String, String), Vec<(String, String, String, String, bool)>) {
    let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let me = st.get("Self").cloned().unwrap_or(Value::Null);
    let user = me.get("UserID").and_then(Value::as_i64);
    let named = |p: &Value| {
        let host = text(p, "DNSName").trim_end_matches('.').to_string();
        let id = host.split('.').next().unwrap_or("").to_string();
        let name = Some(text(p, "HostName")).filter(|n| !n.is_empty() && n != "localhost").unwrap_or_else(|| id.clone());
        (id, name, host)
    };
    let mut out = Vec::new();
    for p in st.get("Peer").and_then(Value::as_object).into_iter().flat_map(|m| m.values()) {
        let is = |k: &str| p.get(k).and_then(Value::as_bool).unwrap_or(false);
        let tagged = p.get("Tags").and_then(Value::as_array).is_some_and(|t| !t.is_empty());
        let os = text(p, "OS");
        if user.is_none() || p.get("UserID").and_then(Value::as_i64) != user || tagged || is("ShareeNode") {
            continue;
        }
        if matches!(os.to_ascii_lowercase().as_str(), "ios" | "android" | "tvos") {
            continue;
        }
        let (id, name, host) = named(p);
        if !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') && host.contains('.') {
            out.push((id, name, host, os, is("Online")));
        }
    }
    let (my_id, my_name, _) = named(&me);
    ((my_id, my_name), out)
}

/// The addresses of the computer `host` in `tailscale status --json`.
fn ips_of(st: &Value, host: &str) -> Vec<String> {
    let peers = st.get("Peer").and_then(Value::as_object).into_iter().flat_map(|m| m.values());
    peers
        .filter(|p| p.get("DNSName").and_then(Value::as_str).is_some_and(|d| d.trim_end_matches('.') == host))
        .flat_map(|p| p.get("TailscaleIPs").and_then(Value::as_array).into_iter().flatten())
        .filter_map(|ip| ip.as_str().map(str::to_string))
        .collect()
}

/// The computer's name in front of an id of its own.
fn put_name(id: &mut Value, pc: &str) {
    if let Some(s) = id.as_str() {
        *id = json!(format!("{pc}{MARK}{s}"));
    }
}

/// The other computer's list as ours: its name in front of every id that a
/// page sends back. Its groups stay with it.
fn ours(mut data: Value, pc: &str) -> Value {
    let put = |v: &mut Value| put_name(v, pc);
    let planner = data.get("planner").cloned().unwrap_or(Value::Null);
    if let Some(all) = data.as_object_mut() {
        all.remove("groups");
    }
    let rows = data.get_mut("chats").and_then(Value::as_array_mut).into_iter().flatten();
    for r in rows {
        // its planner's chat lives in its own Planner
        if planner != json!("") && r.get("id") == Some(&planner) {
            r["default"] = json!(true);
        }
        if let Some(id) = r.get_mut("id") {
            put(id);
        }
        if let Some(id) = r.get_mut("tab").and_then(|t| t.get_mut("id")) {
            put(id);
        }
    }
    data
}

/// (chat id, @name) of each AI tab in a tabit's list; not its planner's.
fn tab_names(list: &Value) -> Vec<(String, String)> {
    let planner = list.get("planner").and_then(Value::as_str).unwrap_or("");
    let rows = list.get("chats").and_then(Value::as_array).into_iter().flatten();
    rows.filter(|r| r.get("tab").is_some_and(Value::is_object))
        .filter_map(|r| Some((r.get("id")?.as_str()?.to_string(), r.get("at")?.as_str()?.to_string())))
        .filter(|(id, at)| id != planner && !at.is_empty())
        .collect()
}

/// Which computer a request is for, and what to ask there; None: this one.
pub fn elsewhere(req: &HttpRequest) -> Option<(String, String)> {
    let (path, query) = split_target(&req.target);
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    let with = |p: String, q: &str| if q.is_empty() { p } else { format!("{p}?{q}") };
    // ...&pc=mac: the other tabit is asked without it
    let named = |path: &str, query: &str| {
        let pc = parse_query(query).remove("pc").filter(|p| !p.is_empty())?;
        let kept: Vec<&str> = query.split('&').filter(|kv| kv.split('=').next() != Some("pc")).collect();
        Some((pc, with(path.to_string(), &kept.join("&"))))
    };
    let post = req.method == "POST";
    match parts.as_slice() {
        // a new chat there, and what its form asks: the folders, the past
        // conversations. Before the ids: "sessions" is not one
        ["api", "chats"] | ["api", "chats", "sessions"] | ["api", "dirs", "new"] if post => named(&path, query),
        ["api", "dirs"] if !post => named(&path, query),
        ["api", kind @ ("chats" | "chat-groups" | "tabs"), id, rest @ ..] => {
            let id = pct_decode(id);
            let (pc, id) = id.split_once(MARK)?;
            let rest: String = rest.iter().map(|p| format!("/{p}")).collect();
            Some((pc.to_string(), with(format!("/api/{kind}/{}{rest}", pct_encode(id)), query)))
        }
        ["api", "file" | "upload"] | ["api", "desk", _] => named(&path, query),
        _ => None,
    }
}

impl Computers {
    pub fn new(wire: Arc<dyn Wire>, file: PathBuf) -> Arc<Self> {
        let mut st = State::default();
        let kept: Value = std::fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
        for (id, k) in kept.as_object().into_iter().flatten() {
            let seen = k.get("seen").and_then(Value::as_f64).unwrap_or(0.0);
            let name = k.get("name").and_then(Value::as_str).unwrap_or(id).to_string();
            let names = k.get("tabs").and_then(|t| serde_json::from_value(t.clone()).ok()).unwrap_or_default();
            st.pcs.insert(id.clone(), Pc { name, tabit: true, seen, names, ..Pc::default() });
        }
        Arc::new(Self { wire, file, st: Mutex::new(st) })
    }

    fn st(&self) -> MutexGuard<'_, State> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn keep(&self, st: &State) {
        let all: serde_json::Map<String, Value> =
            st.pcs.iter().filter(|(_, p)| p.tabit).map(|(id, p)| (id.clone(), json!({ "name": p.name, "seen": p.seen.round(), "tabs": p.names }))).collect();
        let _ = tabit_core::config::write_json_atomic(&self.file, &Value::Object(all), Some(0o600));
    }

    /// What the list shows of the other computers. It never waits: it says
    /// what is known, and asks for news on threads. "busy": more comes soon.
    pub fn view(self: &Arc<Self>) -> Value {
        self.look(ASK);
        let st = self.st();
        let shown: Vec<Value> = st
            .pcs
            .iter()
            .filter(|(_, p)| p.tabit && (p.on() || now() - p.seen < FORGET_S))
            .map(|(id, p)| {
                let mut v = json!({ "id": id, "name": p.name, "os": p.os, "on": p.on(), "note": p.note, "data": p.data });
                if !p.on() {
                    v["seen"] = json!(p.seen.round());
                }
                v
            })
            .collect();
        // a first look, or one after something was done there
        let busy = st.looked.is_none() || st.pcs.values().any(|p| p.asking && (p.hash.is_empty() || p.asked.is_none()));
        // "new": this tabit can start a chat on them
        json!({ "me": st.me, "computers": shown, "busy": busy, "new": true })
    }

    /// Now and then, with no page open: which computers there are, and what
    /// their tabs are called.
    pub fn nudge(self: &Arc<Self>) {
        self.look(TRY);
    }

    fn look(self: &Arc<Self>, every: Duration) {
        let first = {
            let mut st = self.st();
            let due = !st.looking && st.looked.is_none_or(|t| t.elapsed() >= every.max(LOOK));
            st.looking |= due;
            due
        };
        if first {
            let me = Arc::clone(self);
            std::thread::spawn(move || {
                me.took_status(me.wire.status());
                me.ask_due(every);
            });
        }
        self.ask_due(every);
    }

    /// The user's other computers, by their short names.
    pub fn ids(&self) -> Vec<String> {
        self.st().pcs.keys().cloned().collect()
    }

    /// Every AI tab on them, as a tab here writes to it: "pc/name".
    pub fn tabs(&self) -> Vec<String> {
        let st = self.st();
        st.pcs.iter().filter(|(_, p)| p.tabit).flat_map(|(id, p)| p.names.iter().map(move |n| format!("{id}/{n}"))).collect()
    }

    /// Type `text` into the tab `name` on `pc`, from the tab `me` here. It
    /// waits for the other computer. `hops`: how many such messages came
    /// before it with no word from the user.
    pub fn tell(&self, pc: &str, name: &str, me: &str, text: &str, hops: usize) -> Result<(), String> {
        let (host, pc_name, my_id) = {
            let st = self.st();
            let p = st.pcs.get(pc).ok_or("no such computer")?;
            (p.host.clone(), p.name.clone(), st.my_id.clone())
        };
        if host.is_empty() || my_id.is_empty() {
            return Err(format!("{pc_name} is off, or Tailscale is"));
        }
        let ask = |method: &str, target: &str, body: &[u8]| {
            let mut headers = vec![(HOP, "1".to_string())];
            if method == "POST" {
                headers.push(("X-Tabit", "1".into()));
                headers.push(("Content-Type", "application/json".into()));
            }
            let a = self.wire.ask(&host, &Ask { method, target, headers, body, seconds: Some(20) }).ok_or(format!("{pc_name} does not answer"))?;
            let status = a.status;
            let v: Value = a.all().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
            if status == 200 {
                return Ok(v);
            }
            Err(v.get("error").and_then(Value::as_str).map_or_else(|| format!("{pc_name} says {status}"), str::to_string))
        };
        // as its tabs are called now
        let list = ask("GET", "/api/chats", b"")?;
        let tabs = tab_names(&list);
        let Some((id, _)) = tabs.iter().find(|(_, n)| n == name) else {
            let have: Vec<String> = tabs.iter().take(12).map(|(_, n)| format!("@{pc}/{n}")).collect();
            return Err(format!("no such tab there. There are: {}", have.join(", ")));
        };
        let msg = json!({ "text": format!("[from @{my_id}/{me}]: {text}"), "hops": hops });
        ask("POST", &format!("/api/chats/{}/send", pct_encode(id)), msg.to_string().as_bytes()).map(|_| ())
    }

    fn took_status(&self, status: Option<Value>) {
        let mut st = self.st();
        st.looking = false;
        st.looked = Some(Instant::now());
        // no answer (Tailscale is off): nobody is up
        let ((my_id, me), found) = status.as_ref().map(own_computers).unwrap_or_default();
        if !my_id.is_empty() {
            (st.my_id, st.me) = (my_id, me);
        }
        let listed: Vec<&String> = found.iter().map(|f| &f.0).collect();
        // one that left the account is not ours any more
        st.pcs.retain(|id, _| status.is_none() || listed.contains(&id));
        st.pcs.values_mut().for_each(|p| p.up = false);
        for (id, name, host, os, up) in found {
            let p = st.pcs.entry(id).or_default();
            p.ips = status.as_ref().map(|s| ips_of(s, &host)).unwrap_or_default();
            (p.name, p.host, p.os, p.up) = (name, host, os, up);
        }
    }

    fn ask_due(self: &Arc<Self>, every: Duration) {
        let due: Vec<(String, String, String)> = {
            let mut st = self.st();
            st.pcs
                .iter_mut()
                .filter(|(_, p)| p.due(every))
                .map(|(id, p)| {
                    p.asking = true;
                    (id.clone(), p.host.clone(), p.hash.clone())
                })
                .collect()
        };
        for (id, host, hash) in due {
            let me = Arc::clone(self);
            std::thread::spawn(move || {
                let headers = vec![(HOP, "1".to_string()), ("X-Have", if hash.is_empty() { "-".into() } else { hash })];
                let got = me.wire.ask(&host, &Ask { method: "GET", target: "/api/chats", headers, body: b"", seconds: Some(8) });
                let got = got.and_then(|a| {
                    let (status, hash) = (a.status, a.header("x-hash").unwrap_or("").to_string());
                    let json = a.header("content-type").is_some_and(|t| t.contains("json"));
                    let body = a.all()?;
                    Some((status, hash, if json { serde_json::from_slice(&body).unwrap_or(Value::Null) } else { Value::Null }))
                });
                me.took_list(&id, got);
            });
        }
    }

    fn took_list(&self, id: &str, got: Option<(u16, String, Value)>) {
        let mut st = self.st();
        let Some(p) = st.pcs.get_mut(id) else { return };
        p.asking = false;
        p.asked = Some(Instant::now());
        let before = (p.tabit, p.seen, p.names.clone());
        match got {
            Some((204, ..)) if p.data.is_some() => (p.lost, p.seen) = (0, now()),
            Some((200, hash, v)) if v.get("chats").is_some_and(Value::is_array) => {
                (p.tabit, p.lost, p.seen) = (true, 0, now());
                p.note.clear();
                p.names = tab_names(&v).into_iter().map(|(_, n)| n).collect();
                p.names.sort();
                p.data = Some(ours(v, id));
                // an older tabit sends no hash: any word that is not empty
                p.hash = if hash.is_empty() { "-".into() } else { hash };
            }
            // a tabit that does not show its chats: it says why
            Some((403, _, v)) if v.get("error").is_some_and(Value::is_string) => {
                (p.tabit, p.lost, p.seen) = (true, 0, now());
                (p.data, p.hash) = (None, "-".into());
                p.note = v["error"].as_str().unwrap_or("").chars().take(200).collect();
            }
            _ => {
                p.lost += 1;
                // the next answer is taken whole again
                p.hash.clear();
            }
        }
        // written when a computer is new, and at most once an hour after that
        if p.tabit && (!before.0 || p.seen - before.1 > 3600.0 || p.names != before.2) {
            self.keep(&st);
        }
    }

    /// Pass a page's request on to the computer `pc` and its answer back.
    pub fn pass_on(self: &Arc<Self>, pc: &str, target: &str, req: &HttpRequest, writer: &mut StreamWriter, streams: &StreamRegistry, stop: &AtomicBool) {
        let known = self.st().pcs.get(pc).filter(|p| p.tabit).map(|p| (p.host.clone(), p.name.clone(), p.on(), p.ips.clone()));
        let Some((host, name, on, ips)) = known else {
            writer.send_json(404, &json!({ "error": "no such computer" }));
            return;
        };
        if !on || host.is_empty() {
            writer.send_json(503, &json!({ "error": format!("{name} is off") }));
            return;
        }
        let (path, _) = split_target(target);
        let live = req.method == "GET" && path.ends_with("/events");
        let desk = path.starts_with("/api/desk/");
        let mut headers = vec![(HOP, "1".to_string())];
        if req.method == "POST" {
            headers.push(("X-Tabit", "1".into()));
            headers.push(("Content-Type", if path == "/api/upload" { "application/octet-stream" } else { "application/json" }.into()));
        }
        // where a broken stream goes on
        if let Some(n) = req.header("Last-Event-ID").filter(|n| live && !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())) {
            headers.push(("Last-Event-ID", n.to_string()));
        }
        // a big file over a slow line has its time; a word typed does not
        let seconds = match (live, path.as_str()) {
            (true, _) => None,
            (_, "/api/upload" | "/api/file") => Some(300),
            // a click must not land late: the page gives up after 8 seconds
            _ if desk && req.method == "POST" => Some(7),
            _ => Some(30),
        };
        let got = self.wire.ask(&host, &Ask { method: &req.method, target, headers, body: &req.body, seconds });
        if req.method == "POST" && !desk {
            // its list has changed, most likely: the next look asks for it
            if let Some(p) = self.st().pcs.get_mut(pc) {
                p.asked = None;
            }
        }
        let Some(answer) = got else {
            writer.send_json(502, &json!({ "error": format!("{name} does not answer") }));
            return;
        };
        let ctype = answer.header("content-type").unwrap_or("application/octet-stream").to_string();
        if live && answer.status == 200 && ctype.starts_with("text/event-stream") {
            let kicked = streams.register();
            if writer.start_sse() {
                stream(answer, writer, || stop.load(Ordering::Relaxed) || kicked.load(Ordering::Relaxed));
            }
            streams.unregister(&kicked);
            return;
        }
        let status = answer.status;
        // what the other computer sends is shown under our own rules for a file,
        // whatever its answer says: a page from it must not act as tabit's own
        let kept = ["content-disposition", "x-desk-id", "x-desk-size", "x-desk-parts", "x-desk-hash"];
        let mut extra_headers = crate::http::file_headers();
        extra_headers.extend(answer.headers.iter().filter(|(k, _)| kept.contains(&k.as_str())).cloned());
        let Some(body) = answer.all() else {
            writer.send_json(502, &json!({ "error": format!("the answer of {name} was cut off") }));
            return;
        };
        if ctype.starts_with("application/json") {
            match serde_json::from_slice::<Value>(&body) {
                Ok(mut v) => {
                    if path == "/api/desk/state" && v.is_object() {
                        // whose it is: a tabit that knows no other computers
                        // answers with its own desktop, and does not say this
                        v["pc"] = json!(pc);
                        // it only sees that we ask: a page open on that very
                        // computer would click on itself
                        let from = req.header("X-Forwarded-For").and_then(|f| f.rsplit(',').next()).map(str::trim);
                        if from.is_some_and(|f| ips.iter().any(|ip| ip == f)) {
                            v["here"] = json!(true);
                        }
                    }
                    if path == "/api/chats" {
                        // a chat made there: our name for it, as in the list
                        if let Some(id) = v.pointer_mut("/chat/id") {
                            put_name(id, pc);
                        }
                    }
                    writer.send_json(status, &v);
                }
                Err(_) => writer.send_json(502, &json!({ "error": format!("the answer of {name} was cut off") })),
            }
            return;
        }
        let meta = ResponseMeta { status, ctype, extra_headers, body };
        if desk {
            writer.send_payload(&meta, &meta.body, false); // JPEG is packed already
        } else {
            writer.send_with_meta(meta);
        }
    }
}

/// Hand a live stream on as it comes, until one side ends it. The other
/// tabit says "alive" now and then, so a page that left is noticed.
fn stream(answer: Answer, writer: &mut StreamWriter, over: impl Fn() -> bool) {
    let mut body = answer.body;
    let mut buf = [0u8; 16 * 1024];
    while !over() {
        match body.read(&mut buf) {
            Ok(n) if n > 0 => {
                if !writer.write_sse_chunk(&buf[..n]) {
                    return;
                }
            }
            _ => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(method: &str, target: &str) -> HttpRequest {
        HttpRequest { method: method.into(), target: target.into(), headers: Default::default(), body: Vec::new() }
    }

    #[test]
    fn which_computer_a_request_is_for() {
        let to = |t: &str| elsewhere(&req("GET", t)).map(|(a, b)| format!("{a} {b}"));
        assert_eq!(to("/api/chats/mac~3f/events?tail=100&since=0").as_deref(), Some("mac /api/chats/3f/events?tail=100&since=0"));
        assert_eq!(to("/api/tabs/mac~tab%201/screen").as_deref(), Some("mac /api/tabs/tab%201/screen"));
        assert_eq!(to("/api/tabs/mac%7Etab-1/key").as_deref(), Some("mac /api/tabs/tab-1/key"));
        assert_eq!(to("/api/chat-groups/mac~g1").as_deref(), Some("mac /api/chat-groups/g1"));
        assert_eq!(to("/api/file?path=%2Fa%20b&pc=mac&render=1").as_deref(), Some("mac /api/file?path=%2Fa%20b&render=1"));
        assert_eq!(to("/api/upload?name=x~y.png&pc=mac").as_deref(), Some("mac /api/upload?name=x~y.png"));
        assert_eq!(to("/api/desk/live?have=a.1&wait=10000&pc=mac").as_deref(), Some("mac /api/desk/live?have=a.1&wait=10000"));
        assert_eq!(to("/api/desk/tap?pc=mac").as_deref(), Some("mac /api/desk/tap"));
        assert_eq!(to("/api/dirs?path=~%2Fa&pc=mac").as_deref(), Some("mac /api/dirs?path=~%2Fa"));
        let sent = |t: &str| elsewhere(&req("POST", t)).map(|(a, b)| format!("{a} {b}"));
        assert_eq!(sent("/api/chats?pc=mac").as_deref(), Some("mac /api/chats"));
        assert_eq!(sent("/api/chats/sessions?pc=mac").as_deref(), Some("mac /api/chats/sessions"));
        assert_eq!(sent("/api/dirs/new?pc=mac").as_deref(), Some("mac /api/dirs/new"));
        assert_eq!(sent("/api/chats/mac~3f/send").as_deref(), Some("mac /api/chats/3f/send"));
        for t in ["/api/chats", "/api/chats?pc=", "/api/chats/sessions", "/api/dirs/new", "/api/chats/account-colors?pc=mac", "/api/admin/set?pc=mac", "/api/new?pc=mac"] {
            assert_eq!(sent(t), None, "{t}");
        }
        // a list comes from /api/computers, with our names for the ids
        for t in ["/api/chats?pc=mac", "/api/dirs?path=~", "/api/desk/state", "/api/chats", "/api/chats/3f/events", "/api/file?path=~/a", "/api/file?path=a&pc=", "/api/admin/mac~x", "/api/kb/mac~x", "/api/desk/mac~x", "/mac~x", "/"] {
            assert_eq!(to(t), None, "{t}");
        }
    }

    #[test]
    fn only_the_users_own_computers() {
        let peer = |user: i64, name: &str, host: &str, os: &str, more: Value| {
            let mut v = json!({ "UserID": user, "HostName": name, "DNSName": host, "OS": os, "Online": true });
            for (k, x) in more.as_object().unwrap() {
                v[k] = x.clone();
            }
            v
        };
        let st = json!({ "Self": { "UserID": 7, "HostName": "desk", "DNSName": "desk.t.ts.net." }, "Peer": {
            "a": peer(7, "Ann's Mac", "mac.t.ts.net.", "macOS", json!({})),
            "b": peer(7, "localhost", "phone.t.ts.net.", "iOS", json!({})),
            "c": peer(8, "other", "other.t.ts.net.", "linux", json!({})),
            "d": peer(7, "server", "server.t.ts.net.", "linux", json!({ "Tags": ["tag:x"] })),
            "e": peer(7, "shared", "shared.u.ts.net.", "linux", json!({ "ShareeNode": true })),
            "f": peer(7, "localhost", "box.t.ts.net.", "linux", json!({ "Online": false })),
        } });
        let (me, mut got) = own_computers(&st);
        got.sort();
        assert_eq!(me, ("desk".to_string(), "desk".to_string()));
        let t = |a: &str, b: &str, c: &str, d: &str, e: bool| (a.to_string(), b.to_string(), c.to_string(), d.to_string(), e);
        assert_eq!(got, [t("box", "box", "box.t.ts.net", "linux", false), t("mac", "Ann's Mac", "mac.t.ts.net", "macOS", true)]);
        assert!(own_computers(&json!({ "Peer": { "a": peer(7, "x", "x.t.ts.net.", "linux", json!({})) } })).1.is_empty(), "who we are is not known");
    }
}
