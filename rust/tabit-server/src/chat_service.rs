//! Thread-safe Chat, Group & Planner service backed by `tabit-chat`
//! and bridged to `TabitBridge` for mirrored terminal tabs.

use crate::bridge::TabitBridge;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tabit_chat::log::{EventLog, MEM_EVENTS};
use tabit_chat::manager::{ChatRecord, ChatStore, GroupRecord, RouteOutcome};
use tabit_chat::planner::{planner_apply, planner_parse, PlannerError};
use tabit_chat::translate::{
    ai_label, ask_of, handoff_text, has_unanswered_user, mentions, quoted, slug, translate,
    unpaste, HANDOFF_SEP,
};

const MODES: &[&str] = &["ask", "edits", "plan", "bypass"];
const MODELS: &[&str] = &["", "opus", "sonnet", "haiku", "fable"];
const EFFORTS: &[&str] = &["", "low", "medium", "high", "xhigh", "max"];
const MIRROR_CLIS: &[&str] = &["claude", "codex", "grok", "agy"];
const MAX_SEND: usize = 20_000;

const TAB_MAX_HOPS: usize = 4;
const TAB_HOP_DECAY: Duration = Duration::from_secs(600);
const PLANNER_NOTE_BUDGET: usize = 2000;

fn now_epoch() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn format_today_utc_local() -> (String, String) {
    let mut t: libc::time_t = 0;
    unsafe {
        libc::time(&mut t);
    }
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        libc::localtime_r(&t, &mut tm);
    }
    let y = tm.tm_year + 1900;
    let m = tm.tm_mon + 1;
    let d = tm.tm_mday;
    let hh = tm.tm_hour;
    let mm = tm.tm_min;
    (
        format!("{y:04}-{m:02}-{d:02}"),
        format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}"),
    )
}

fn new_hex_id(prefix: &str, len: usize) -> String {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut raw = new_uuid_v4_like().replace('-', "");
    if raw.len() < len {
        raw.push_str(&format!("{seq:016x}"));
    }
    format!("{prefix}{}", &raw[..len])
}

fn new_uuid_v4_like() -> String {
    let mut bytes = [0u8; 16];
    if let Ok(mut f) = fs::File::open("/dev/urandom") {
        let _ = std::io::Read::read_exact(&mut f, &mut bytes);
    } else {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        bytes = nanos.to_le_bytes();
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15]
    )
}

fn expand_tilde(raw: &str) -> PathBuf {
    let home = std::env::var_os("HOME").unwrap_or_default();
    if raw == "~" {
        PathBuf::from(home)
    } else if let Some(rest) = raw.strip_prefix("~/") {
        PathBuf::from(home).join(rest)
    } else {
        PathBuf::from(raw)
    }
}

fn text_field(body: &Value, key: &str) -> String {
    body.get(key)
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

fn validate_look(body: &Value) -> Result<Map<String, Value>, String> {
    let mut out = Map::new();
    if let Some(val) = body.get("emoji") {
        let s = val.as_str().unwrap_or("").trim().to_string();
        if s.chars().count() > 8 || (!s.is_empty() && s.chars().all(|c| c.is_alphanumeric())) {
            return Err("the picture is one emoji".to_string());
        }
        out.insert("emoji".into(), json!(s));
    }
    if let Some(hue) = body.get("hue") {
        if hue.is_null() || hue == "" {
            out.insert("hue".into(), Value::Null);
        } else if let Some(n) = hue.as_i64() {
            if !(0..360).contains(&n) {
                return Err("the colour is a number from 0 to 359".to_string());
            }
            out.insert("hue".into(), json!(n));
        } else {
            return Err("the colour is a number from 0 to 359".to_string());
        }
    }
    Ok(out)
}

fn find_executable(name: &str) -> Option<PathBuf> {
    if name.contains('/') {
        let p = PathBuf::from(name);
        return p.is_file().then_some(p);
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join(name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

#[derive(Default)]
struct PendingAsk {
    ev: Value,
    tool_name: String,
    input: Value,
}

#[derive(Default)]
struct ChatRuntime {
    state: String,
    live: String,
    live_ver: u64,
    suggest: Vec<String>,
    pending: HashMap<String, PendingAsk>,
    queued: VecDeque<(String, String)>,
    tab_bg: Vec<Value>,
    pending_handoff: Option<String>,
    proc_stdin: Option<ChildStdin>,
    proc_pid: Option<u32>,
    expected_exit: bool,
}

impl ChatRuntime {
    fn new() -> Self {
        Self {
            state: "idle".to_string(),
            ..Self::default()
        }
    }
}

struct ChatState {
    store: ChatStore,
    rt: HashMap<String, ChatRuntime>,
    tab_hops: HashMap<String, (usize, Instant)>,
}

pub struct ChatService {
    bridge: Arc<dyn TabitBridge>,
    sock_path: PathBuf,
    owner: String,
    inner: Mutex<ChatState>,
    cond: Condvar,
    planner_io_lock: Mutex<()>,
}

impl ChatService {
    pub fn new(bridge: Arc<dyn TabitBridge>, sock_path: PathBuf, owner: String) -> Arc<Self> {
        let chats_dir = bridge.share_dir().join("chats");
        let _ = fs::create_dir_all(&chats_dir);
        let store = ChatStore::load(&chats_dir);
        let mut rt = HashMap::new();
        for id in store.chats.keys() {
            rt.insert(id.clone(), ChatRuntime::new());
        }
        Arc::new(Self {
            bridge,
            sock_path,
            owner,
            inner: Mutex::new(ChatState {
                store,
                rt,
                tab_hops: HashMap::new(),
            }),
            cond: Condvar::new(),
            planner_io_lock: Mutex::new(()),
        })
    }

    pub fn notify(&self) {
        self.cond.notify_all();
    }

    /// Emit an event into a chat log and wake SSE listeners immediately.
    pub fn emit_chat(&self, chat_id: &str, ev: Map<String, Value>) -> Option<Value> {
        let mut st = self.inner.lock().unwrap();
        let chat = st.store.chats.get_mut(chat_id)?;
        let out = chat.log.emit(ev);
        self.cond.notify_all();
        Some(out)
    }

    /// Snapshot `(chat_id, tab_id, cli)` of all active mirrored chats.
    pub fn mirrored_targets(&self) -> Vec<(String, String, String)> {
        let st = self.inner.lock().unwrap();
        let mut out = Vec::new();
        for c in st.store.chats.values() {
            if let Some(tid) = c
                .meta
                .get("tab")
                .and_then(|t| t.get("id"))
                .and_then(|v| v.as_str())
            {
                let cli = c
                    .meta
                    .get("tab")
                    .and_then(|t| t.get("cli"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("claude")
                    .to_string();
                out.push((c.id.clone(), tid.to_string(), cli));
            }
        }
        out
    }

    /// Synchronize mirrored chats against live AI tabs and return roster list
    /// `(tab_id, key, at_name, group, cli)` for Claude `.roster` hook generation.
    pub fn sync_mirrored_tabs(
        &self,
        tabs: &[Value],
        missed: &mut HashMap<String, usize>,
        gone_after: usize,
    ) -> Vec<(String, String, String, String, String)> {
        let mut st = self.inner.lock().unwrap();
        let mut live_ids = HashSet::new();
        let mut have_tab_to_cid: HashMap<String, String> = st
            .store
            .chats
            .iter()
            .filter_map(|(cid, c)| {
                c.meta
                    .get("tab")
                    .and_then(|t| t.get("id"))
                    .and_then(|v| v.as_str())
                    .map(|tid| (tid.to_string(), cid.clone()))
            })
            .collect();

        let mut changed = false;
        for tab in tabs {
            let Some(tid) = tab.get("id").and_then(|v| v.as_str()) else {
                continue;
            };
            live_ids.insert(tid.to_string());
            let title_raw = tab.get("title").and_then(|v| v.as_str()).unwrap_or("");
            let name: String = title_raw.chars().take(80).collect();
            let name = if name.is_empty() {
                "Tab".to_string()
            } else {
                name
            };
            let cli = tab.get("cli").and_then(|v| v.as_str()).unwrap_or("claude");
            let group = tab.get("group").and_then(|v| v.as_str()).unwrap_or("");
            let color = tab.get("color").and_then(|v| v.as_str()).unwrap_or("");
            let account = tab.get("account").and_then(|v| v.as_str()).unwrap_or("");
            let effort = tab.get("effort").and_then(|v| v.as_str()).unwrap_or("");

            if let Some(cid) = have_tab_to_cid.get(tid).cloned() {
                if let Some(chat) = st.store.chats.get_mut(&cid) {
                    let prev_model = chat
                        .meta
                        .get("tab")
                        .and_then(|t| t.get("model"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let want_tab = json!({
                        "id": tid,
                        "title": title_raw,
                        "group": group,
                        "color": color,
                        "account": account,
                        "cli": cli,
                        "effort": effort,
                        "model": prev_model,
                    });
                    if chat.meta.get("title").and_then(|v| v.as_str()) != Some(&name)
                        || chat.meta.get("tab") != Some(&want_tab)
                    {
                        chat.meta.insert("title".into(), json!(name));
                        chat.meta.insert("tab".into(), want_tab);
                        let _ = Self::save_meta(&chat.log.dir, &chat.meta);
                        changed = true;
                    }
                }
            } else {
                let cid = new_hex_id("", 12);
                let mut meta = Map::new();
                meta.insert("id".into(), json!(cid));
                meta.insert("title".into(), json!(name));
                meta.insert("titled".into(), json!(true));
                meta.insert("cwd".into(), json!("~"));
                meta.insert("mode".into(), json!("ask"));
                meta.insert("model".into(), json!(""));
                meta.insert("session".into(), json!(new_uuid_v4_like()));
                meta.insert("started".into(), json!(false));
                meta.insert("created".into(), json!(now_epoch()));
                meta.insert(
                    "tab".into(),
                    json!({
                        "id": tid,
                        "title": title_raw,
                        "group": group,
                        "color": color,
                        "account": account,
                        "cli": cli,
                        "effort": effort,
                        "model": "",
                    }),
                );
                let dir = self.bridge.share_dir().join("chats").join(&cid);
                if fs::create_dir_all(&dir).is_ok() && Self::save_meta(&dir, &meta).is_ok() {
                    let log = EventLog::load_from_dir(&dir);
                    st.store.chats.insert(
                        cid.clone(),
                        ChatRecord {
                            id: cid.clone(),
                            meta,
                            log,
                        },
                    );
                    st.rt.insert(cid.clone(), ChatRuntime::new());
                    have_tab_to_cid.insert(tid.to_string(), cid);
                    changed = true;
                }
            }
        }

        // Clean missing mirrored tabs after `gone_after` scans
        let existing: Vec<(String, String)> = have_tab_to_cid
            .iter()
            .map(|(tid, cid)| (tid.clone(), cid.clone()))
            .collect();
        for (tid, cid) in existing {
            if live_ids.contains(&tid) {
                missed.remove(&cid);
            } else {
                let n = missed.entry(cid.clone()).or_insert(0);
                *n += 1;
                if *n >= gone_after {
                    missed.remove(&cid);
                    st.rt.remove(&cid);
                    if let Some(chat) = st.store.chats.remove(&cid) {
                        let base = chat.log.dir.clone();
                        let mut retired = PathBuf::from(format!("{}.retired", base.display()));
                        if retired.exists() {
                            retired = PathBuf::from(format!(
                                "{}.retired.{}",
                                base.display(),
                                now_epoch() as u64
                            ));
                        }
                        let _ = fs::rename(&base, &retired);
                    }
                    changed = true;
                }
            }
        }

        if changed {
            self.cond.notify_all();
        }

        let name_to_cid = Self::tab_names_locked(&st);
        let cid_to_at: HashMap<String, String> =
            name_to_cid.into_iter().map(|(k, v)| (v, k)).collect();

        tabs.iter()
            .filter_map(|t| {
                let tid = t.get("id").and_then(|v| v.as_str())?;
                let key = t.get("key").and_then(|v| v.as_str()).unwrap_or("");
                let cli = t.get("cli").and_then(|v| v.as_str()).unwrap_or("claude");
                let group = t.get("group").and_then(|v| v.as_str()).unwrap_or("");
                let cid = have_tab_to_cid.get(tid)?;
                let at_name = cid_to_at.get(cid).cloned().unwrap_or_default();
                Some((
                    tid.to_string(),
                    key.to_string(),
                    at_name,
                    group.to_string(),
                    cli.to_string(),
                ))
            })
            .collect()
    }

    /// Update runtime status/background tasks for a mirrored chat; notifies SSE on change.
    pub fn update_mirror_runtime(&self, cid: &str, state: &str, bg: Vec<Value>) {
        let mut st = self.inner.lock().unwrap();
        let rt = st.rt.entry(cid.to_string()).or_insert_with(ChatRuntime::new);
        let mapped = match state {
            "working" => "working",
            "blocked" | "asking" => "blocked",
            "background" => "idle",
            _ => "idle",
        };
        if rt.state != mapped || rt.tab_bg != bg {
            rt.state = mapped.to_string();
            rt.tab_bg = bg;
            rt.live_ver += 1;
            self.cond.notify_all();
        }
    }

    /// Get persisted mirror `(path, offset, seen)` cursor for incremental JSONL tailing.
    pub fn mirror_cursor(&self, cid: &str) -> Option<(String, u64, HashMap<String, u64>)> {
        let st = self.inner.lock().unwrap();
        let chat = st.store.chats.get(cid)?;
        let mirror = chat.meta.get("mirror").and_then(|v| v.as_object());
        let path = mirror
            .and_then(|m| m.get("path"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let offset = mirror
            .and_then(|m| m.get("offset"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let seen = chat
            .meta
            .get("seen")
            .and_then(|v| v.as_object())
            .map(|obj| {
                obj.iter()
                    .filter_map(|(k, v)| v.as_u64().map(|n| (k.clone(), n)))
                    .collect()
            })
            .unwrap_or_default();
        Some((path, offset, seen))
    }

    /// Persist mirror cursor + emit newly translated transcript events atomically.
    pub fn commit_mirror_batch(
        &self,
        cid: &str,
        real_path: &str,
        new_offset: u64,
        seen: HashMap<String, u64>,
        notice: Option<&str>,
        events: Vec<Value>,
    ) {
        let mut st = self.inner.lock().unwrap();
        let mut clear_handoff = false;
        {
            let Some(chat) = st.store.chats.get_mut(cid) else {
                return;
            };
            chat.meta.insert(
                "mirror".into(),
                json!({ "path": real_path, "offset": new_offset, "queue": [] }),
            );
            let mut seen_obj = Map::new();
            for (k, v) in seen.into_iter().take(8) {
                seen_obj.insert(k, json!(v));
            }
            chat.meta.insert("seen".into(), Value::Object(seen_obj));
            let _ = Self::save_meta(&chat.log.dir, &chat.meta);

            if let Some(msg) = notice {
                let mut nev = Map::new();
                nev.insert("t".into(), json!("notice"));
                nev.insert("text".into(), json!(msg));
                chat.log.emit(nev);
            }
            for ev in events {
                if let Some(mut m) = ev.as_object().cloned() {
                    let is_user = m.get("t").and_then(|v| v.as_str()) == Some("user");
                    let is_replay = m.get("replay").and_then(|v| v.as_bool()) == Some(true);
                    if is_user && !is_replay {
                        let txt = m.get("text").and_then(|v| v.as_str()).unwrap_or("");
                        if !txt.trim_start().starts_with("[from @") {
                            clear_handoff = true;
                        }
                    }
                    if !is_replay {
                        m.remove("replay");
                    }
                    chat.log.emit(m);
                }
            }
        }
        if clear_handoff {
            st.tab_hops.remove(cid);
            if let Some(rt) = st.rt.get_mut(cid) {
                rt.pending_handoff = None;
            }
        }
        self.cond.notify_all();
    }

    pub fn handle_chats_api(
        self: &Arc<Self>,
        method: &str,
        parts: &[&str],
        body: &Value,
    ) -> (u16, Value) {
        if parts.is_empty() {
            return match method {
                "GET" => (200, self.listing_payload()),
                "POST" => {
                    if body.get("kind").and_then(|v| v.as_str()) == Some("tab") {
                        self.new_tab_chat(body)
                    } else {
                        self.create_chat(body)
                    }
                }
                _ => (405, json!({ "error": "GET or POST" })),
            };
        }

        if parts == ["sessions"] {
            if method != "POST" {
                return (405, json!({ "error": "POST" }));
            }
            let cli = body
                .get("cli")
                .and_then(|v| v.as_str())
                .unwrap_or("claude");
            if !MIRROR_CLIS.contains(&cli) {
                return (
                    400,
                    json!({ "error": format!("the AI is one of: {}", MIRROR_CLIS.join(", ")) }),
                );
            }
            let cwd_raw = body.get("cwd").and_then(|v| v.as_str()).unwrap_or("").trim();
            let cwd = expand_tilde(if cwd_raw.is_empty() { "~" } else { cwd_raw });
            return self.bridge.tab_ops(
                "sessions",
                None,
                &json!({ "cli": cli, "cwd": cwd.to_string_lossy() }),
            );
        }

        let cid = parts[0];
        let op = parts.get(1).copied().unwrap_or("");

        if method == "GET" {
            let st = self.inner.lock().unwrap();
            let Some(chat) = st.store.chats.get(cid) else {
                return (404, json!({ "error": "no such chat" }));
            };
            return match op {
                "" => (200, Self::chat_view_locked(chat, st.rt.get(cid))),
                "library" => (200, chat.library()),
                "bg" => {
                    let tasks = st.rt.get(cid).map(|r| r.tab_bg.clone()).unwrap_or_default();
                    (200, json!({ "tasks": tasks }))
                }
                "commands" => {
                    let cli = chat
                        .meta
                        .get("tab")
                        .and_then(|t| t.get("cli"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("claude");
                    (200, builtins_for_cli(chat.mirrored(), cli))
                }
                _ => (404, json!({ "error": "not found" })),
            };
        }

        if method != "POST" {
            return (405, json!({ "error": "POST" }));
        }

        if parts.len() >= 4 && op == "tabs" && parts[3] == "send" {
            if !self.bridge.send_enabled() {
                return (
                    403,
                    json!({ "error": "typing from the phone is off (Settings > Remote)" }),
                );
            }
            let tab_id = parts[2];
            let txt = text_field(body, "text");
            if txt.trim().is_empty() || txt.chars().count() > 8000 {
                return (400, json!({ "error": "text must be 1..8000 characters" }));
            }
            return self.bridge.tab_ops("send", Some(tab_id), &json!({ "text": txt }));
        }

        match op {
            "send" => self.send_chat(cid, body),
            "stop" => self.stop_chat(cid),
            "switch" => self.switch_ai(cid, &text_field(body, "cli")),
            "wake" => self.wake_chat(cid),
            "bg-stop" => (200, json!({ "ok": true })),
            "unqueue" => self.unqueue_chat(cid, &text_field(body, "key")),
            "answer" => self.answer_chat(cid, body),
            "reload" => self.reload_chat(cid),
            "edit" => self.edit_chat(cid, body),
            "delete" => self.delete_chat(cid),
            _ => (404, json!({ "error": "not found" })),
        }
    }

    pub fn chat_history(&self, is_group: bool, id: &str, before: u64) -> (u16, Value) {
        let st = self.inner.lock().unwrap();
        let evs = if is_group {
            let Some(g) = st.store.groups.get(id) else {
                return (404, json!({ "error": "no such group" }));
            };
            g.log.before(before, MEM_EVENTS)
        } else {
            let Some(c) = st.store.chats.get(id) else {
                return (404, json!({ "error": "no such chat" }));
            };
            c.log.before(before, MEM_EVENTS)
        };
        (200, json!({ "events": evs }))
    }

    pub fn exists(&self, is_group: bool, id: &str) -> bool {
        let st = self.inner.lock().unwrap();
        if is_group {
            st.store.groups.contains_key(id)
        } else {
            st.store.chats.contains_key(id)
        }
    }

    pub fn stream_events<F>(
        &self,
        is_group: bool,
        id: &str,
        since: u64,
        tail: Option<usize>,
        stop: &AtomicBool,
        kicked: &AtomicBool,
        mut write_chunk: F,
    ) where
        F: FnMut(&[u8]) -> bool,
    {
        let mut sent = since;
        let mut seen_ver: Option<u64> = None;
        let mut quiet = 0usize;
        let mut first = true;

        while !stop.load(Ordering::Relaxed) && !kicked.load(Ordering::Relaxed) {
            let payload = {
                let mut st = self.inner.lock().unwrap();
                if !first {
                    let cur = if is_group {
                        st.store.groups.get(id).map(|g| (g.log.seq, 0u64))
                    } else {
                        st.store.chats.get(id).map(|c| {
                            let lv = st.rt.get(id).map(|r| r.live_ver).unwrap_or(0);
                            (c.log.seq, lv)
                        })
                    };
                    let Some((seq, lv)) = cur else {
                        return;
                    };
                    if seq <= sent && Some(lv) == seen_ver {
                        let (guard, _) = self.cond.wait_timeout(st, Duration::from_secs(1)).unwrap();
                        st = guard;
                    }
                }
                if stop.load(Ordering::Relaxed) || kicked.load(Ordering::Relaxed) {
                    return;
                }

                if is_group {
                    let Some(g) = st.store.groups.get(id) else {
                        return;
                    };
                    let changed = g.log.seq > sent || seen_ver.is_none();
                    if first || changed {
                        let evs = g.log.since(sent, if first { tail } else { None });
                        let older = first
                            && tail.is_some()
                            && evs
                                .first()
                                .and_then(|e| e.get("seq").and_then(|v| v.as_u64()))
                                .is_some_and(|s| !g.log.before(s, 1).is_empty());
                        let mut view = Self::group_view_locked(&st, g);
                        sent = g.log.seq;
                        seen_ver = Some(0);
                        view["events"] = Value::Array(evs);
                        view["older"] = Value::Bool(older);
                        Some((sent, "chat", view))
                    } else {
                        None
                    }
                } else {
                    let Some(c) = st.store.chats.get(id) else {
                        return;
                    };
                    let lv = st.rt.get(id).map(|r| r.live_ver).unwrap_or(0);
                    let changed = c.log.seq > sent || Some(lv) != seen_ver;
                    if first || changed {
                        let evs = c.log.since(sent, if first { tail } else { None });
                        let older = first
                            && tail.is_some()
                            && evs
                                .first()
                                .and_then(|e| e.get("seq").and_then(|v| v.as_u64()))
                                .is_some_and(|s| !c.log.before(s, 1).is_empty());
                        let mut view = Self::chat_view_locked(c, st.rt.get(id));
                        sent = c.log.seq;
                        seen_ver = Some(lv);
                        view["events"] = Value::Array(evs);
                        view["older"] = Value::Bool(older);
                        Some((sent, "chat", view))
                    } else {
                        None
                    }
                }
            };

            if let Some((eid, kind, view)) = payload {
                let frame = format!("id: {eid}\nevent: {kind}\ndata: {view}\n\n");
                if !write_chunk(frame.as_bytes()) {
                    return;
                }
                first = false;
                quiet = 0;
                thread::sleep(Duration::from_millis(120));
            } else {
                quiet += 1;
                if quiet >= 10 {
                    if !write_chunk(b"event: alive\ndata: {}\n\n") {
                        return;
                    }
                    quiet = 0;
                }
            }
        }
    }

    pub fn handle_groups_api(
        self: &Arc<Self>,
        method: &str,
        parts: &[&str],
        body: &Value,
    ) -> (u16, Value) {
        if parts.is_empty() {
            return match method {
                "GET" => {
                    let st = self.inner.lock().unwrap();
                    (200, json!({ "groups": Self::group_listing_locked(&st) }))
                }
                "POST" => self.create_group(body),
                _ => (405, json!({ "error": "GET or POST" })),
            };
        }
        let gid = parts[0];
        let op = parts.get(1).copied().unwrap_or("");
        if method == "GET" && op.is_empty() {
            let st = self.inner.lock().unwrap();
            let Some(g) = st.store.groups.get(gid) else {
                return (404, json!({ "error": "no such group" }));
            };
            return (200, Self::group_view_locked(&st, g));
        }
        if method != "POST" {
            return (405, json!({ "error": "POST" }));
        }
        if !self.inner.lock().unwrap().store.groups.contains_key(gid) {
            return (404, json!({ "error": "no such group" }));
        }
        match op {
            "send" => self.send_group(gid, body),
            "stop" => self.stop_group(gid),
            "answer" => {
                let cid = text_field(body, "chat");
                self.answer_chat(&cid, body)
            }
            "edit" => {
                let title: String = text_field(body, "title")
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(80)
                    .collect();
                if title.is_empty() {
                    return (400, json!({ "error": "a title of 1 to 80 characters" }));
                }
                let mut st = self.inner.lock().unwrap();
                {
                    let Some(g) = st.store.groups.get_mut(gid) else {
                        return (404, json!({ "error": "no such group" }));
                    };
                    g.meta.insert("title".into(), json!(title));
                    g.meta.insert("updated".into(), json!(now_epoch()));
                    let _ = Self::save_meta(&g.log.dir, &g.meta);
                }
                let summary = Self::group_summary_locked(&st, &st.store.groups[gid]);
                self.cond.notify_all();
                (200, json!({ "group": summary }))
            }
            "members" => self.change_group_members(gid, body),
            "delete" => {
                let mut st = self.inner.lock().unwrap();
                if let Some(g) = st.store.groups.remove(gid) {
                    let _ = fs::remove_dir_all(&g.log.dir);
                }
                self.cond.notify_all();
                (200, json!({ "ok": true }))
            }
            _ => (404, json!({ "error": "not found" })),
        }
    }

    pub fn handle_planner_api(
        self: &Arc<Self>,
        method: &str,
        parts: &[&str],
        body: &Value,
    ) -> (u16, Value) {
        let look = || -> Value {
            let text = self.plan_read();
            let conf = self.plan_conf();
            let days = conf
                .get("done_days")
                .and_then(|v| v.as_i64())
                .filter(|&n| (1..=365).contains(&n))
                .unwrap_or(14);
            let name_raw = conf
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .replace(':', " ");
            let name: String = name_raw
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(40)
                .collect();
            let items = planner_parse(&text);
            json!({
                "items": items,
                "path": self.bridge.planner_file(),
                "manager": self.plan_manager(&conf),
                "done_days": days,
                "name": if name.is_empty() { "Me".to_string() } else { name },
            })
        };

        if method == "GET" && parts.is_empty() {
            return (200, look());
        }
        if method != "POST" || parts.len() != 1 {
            return (405, json!({ "error": "GET, or POST an action" }));
        }
        let op = parts[0];
        if op == "start" {
            let conf = self.plan_conf();
            if let Some(m) = self.plan_manager(&conf) {
                if m.get("gone").and_then(|v| v.as_bool()) == Some(false) {
                    return (200, look());
                }
            }
            let folder = self
                .bridge
                .planner_file()
                .parent()
                .unwrap_or_else(|| Path::new("/tmp"))
                .join("planner-chat");
            if let Err(e) = fs::create_dir_all(&folder) {
                return (500, json!({ "error": format!("could not make {}: {e}", folder.display()) }));
            }
            let (code, made) = self.new_tab_chat(&json!({
                "kind": "tab",
                "cli": "claude",
                "cwd": folder.to_string_lossy(),
                "title": "Planner",
            }));
            if code != 200 {
                return (code, made);
            }
            let cid = made["chat"]["id"].as_str().unwrap_or("");
            return self.handle_planner_api("POST", &["settings"], &json!({ "chat": cid }));
        }
        if op == "settings" {
            let _guard = self.planner_io_lock.lock().unwrap();
            let mut conf = self.plan_conf();
            let cid = if body.get("chat").is_some() {
                text_field(body, "chat")
            } else {
                conf.get("manager")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string()
            };
            if !cid.is_empty()
                && body.get("chat").is_some()
                && !self.inner.lock().unwrap().store.chats.contains_key(&cid)
            {
                return (404, json!({ "error": "no such chat" }));
            }
            let days = if let Some(d) = body.get("done_days") {
                match d.as_i64() {
                    Some(n) if (1..=365).contains(&n) && !d.is_boolean() => n,
                    _ => return (400, json!({ "error": "Done shows 1 to 365 days" })),
                }
            } else {
                conf.get("done_days")
                    .and_then(|v| v.as_i64())
                    .filter(|&n| (1..=365).contains(&n))
                    .unwrap_or(14)
            };
            let name = body
                .get("name")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    conf.get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string()
                });
            let introduced = conf
                .get("intro")
                .or_else(|| conf.get("manager"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            conf.insert("manager".into(), json!(cid));
            conf.insert("done_days".into(), json!(days));
            conf.insert("intro".into(), json!(introduced));
            conf.insert("name".into(), json!(name));
            if Self::save_json_file(&self.bridge.planner_conf(), &Value::Object(conf.clone())).is_err() {
                return (500, json!({ "error": "could not save the settings" }));
            }
            drop(_guard);
            let out = look();
            return (200, out);
        }

        let (old, new, who_name) = {
            let _guard = self.planner_io_lock.lock().unwrap();
            let conf = self.plan_conf();
            let who_raw = conf
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .replace(':', " ");
            let who: String = who_raw
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(40)
                .collect();
            let who = if who.is_empty() {
                "Me".to_string()
            } else {
                who
            };
            let mut apply_body = body.clone();
            if let Some(m) = apply_body.as_object_mut() {
                m.insert("who".into(), json!(who));
            }
            let old = self.plan_read();
            let (today, now_str) = format_today_utc_local();
            let new = match planner_apply(&old, op, &apply_body, &today, &now_str) {
                Ok(n) => n,
                Err(PlannerError::UnknownOp(_)) => {
                    return (404, json!({ "error": "unknown action" }));
                }
                Err(PlannerError::Conflict(msg)) => return (409, json!({ "error": msg })),
                Err(PlannerError::BadInput(msg)) => return (400, json!({ "error": msg })),
            };
            let path = self.bridge.planner_file();
            let real = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if let Some(parent) = real.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let tmp = PathBuf::from(format!("{}.tmp.{}", real.display(), std::process::id()));
            if let Err(e) = fs::write(&tmp, new.as_bytes()) {
                return (500, json!({ "error": format!("could not save: {e}") }));
            }
            if self.plan_read() != old {
                let _ = fs::remove_file(&tmp);
                return (409, json!({ "error": "the planner changed; look again" }));
            }
            if let Err(e) = fs::rename(&tmp, &real) {
                let _ = fs::remove_file(&tmp);
                return (500, json!({ "error": format!("could not save: {e}") }));
            }
            (old, new, who)
        };

        let mut out = look();
        // Token-cost optimization preserved from AGENTS.md:
        // structural UI edits (add/toggle/edit/delete) modify planner.md directly
        // without waking any AI; only comments wake manager / assigned tabs
        // with the item's capped `block` snippet inlined.
        if op == "comment" {
            self.planner_tell_comment(&mut out, &who_name, body, &old, &new);
        }
        (200, out)
    }

    fn planner_tell_comment(
        self: &Arc<Self>,
        out: &mut Value,
        who: &str,
        body: &Value,
        old: &str,
        new: &str,
    ) {
        let idx = body.get("i").and_then(|v| v.as_u64()).map(|n| n as usize);
        let item_at = |txt: &str| {
            idx.and_then(|line_i| planner_parse(txt).into_iter().find(|it| it.i == line_i))
        };
        let was = item_at(old);
        let now = item_at(new);
        let Some(ref w) = was else {
            return;
        };
        let comment: String = text_field(body, "text")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if comment.is_empty() {
            return;
        }
        let card = now
            .as_ref()
            .or(Some(w))
            .map(|x| x.block.as_str())
            .unwrap_or("");
        let snippet: String = card.chars().take(PLANNER_NOTE_BUDGET).collect();
        let snippet_part = if snippet.is_empty() {
            String::new()
        } else {
            format!("\n\n{snippet}")
        };
        let news = format!(r#"{who} commented on "{}": {comment}"#, w.text);
        let path_str = self.bridge.planner_file().to_string_lossy().into_owned();

        let mut targets: Vec<(String, String)> = Vec::new();
        if let Some(m) = out.get("manager") {
            if m.get("gone").and_then(|v| v.as_bool()) == Some(false) {
                if let Some(id) = m.get("id").and_then(|v| v.as_str()) {
                    targets.push((
                        id.to_string(),
                        format!(
                            "[Planner] {news}{snippet_part}\n(Saved in {path_str}. No need to read the full planner file unless you need other items; no need to answer unless this asks for action.)"
                        ),
                    ));
                }
            }
        }
        let tab_map = {
            let st = self.inner.lock().unwrap();
            Self::tab_names_locked(&st)
        };
        for name in &w.assigned {
            if let Some(cid) = tab_map.get(name) {
                if !targets.iter().any(|(c, _)| c == cid) {
                    targets.push((
                        cid.clone(),
                        format!(
                            "[Planner] {news}{snippet_part}\n(This item is assigned to you in {path_str}. No need to read the full planner file unless you need other items.)"
                        ),
                    ));
                }
            }
        }
        let mut told = Vec::new();
        for (cid, msg) in targets {
            let (code, _) = self.send_chat(&cid, &json!({ "text": msg }));
            if code == 200 {
                let st = self.inner.lock().unwrap();
                let title = st
                    .store
                    .chats
                    .get(&cid)
                    .and_then(|c| c.meta.get("title").and_then(|v| v.as_str()))
                    .unwrap_or(&cid)
                    .to_string();
                told.push(json!(title));
            }
        }
        out["told"] = Value::Array(told);
    }

    fn plan_read(&self) -> String {
        fs::read_to_string(self.bridge.planner_file()).unwrap_or_default()
    }

    fn plan_conf(&self) -> Map<String, Value> {
        fs::read_to_string(self.bridge.planner_conf())
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default()
    }

    fn plan_manager(&self, conf: &Map<String, Value>) -> Option<Value> {
        let cid = conf.get("manager").and_then(|v| v.as_str()).unwrap_or("");
        if cid.is_empty() {
            return None;
        }
        let st = self.inner.lock().unwrap();
        let Some(chat) = st.store.chats.get(cid) else {
            return Some(json!({ "id": cid, "title": "", "gone": true }));
        };
        let rt = st.rt.get(cid);
        let sum = chat.summary(
            rt.map(|r| r.state.as_str()).unwrap_or("idle"),
            rt.map(|r| r.pending.len()).unwrap_or(0),
        );
        Some(json!({
            "id": cid,
            "title": sum["title"],
            "state": sum["state"],
            "asks": sum["asks"],
            "emoji": sum["emoji"],
            "hue": sum["hue"],
            "gone": false,
        }))
    }

    fn save_json_file(path: &Path, val: &Value) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = PathBuf::from(format!("{}.tmp.{}", path.display(), std::process::id()));
        fs::write(&tmp, serde_json::to_vec_pretty(val)?)?;
        fs::rename(&tmp, path)
    }

    fn save_meta(dir: &Path, meta: &Map<String, Value>) -> std::io::Result<()> {
        Self::save_json_file(&dir.join("meta.json"), &Value::Object(meta.clone()))
    }

    fn listing_payload(&self) -> Value {
        let st = self.inner.lock().unwrap();
        let mut rows: Vec<Value> = st
            .store
            .chats
            .values()
            .map(|c| {
                let rt = st.rt.get(&c.id);
                c.summary(
                    rt.map(|r| r.state.as_str()).unwrap_or("idle"),
                    rt.map(|r| r.pending.len()).unwrap_or(0),
                )
            })
            .collect();
        let at_names: HashMap<String, String> = Self::tab_names_locked(&st)
            .into_iter()
            .map(|(name, cid)| (cid, name))
            .collect();
        for r in &mut rows {
            if let Some(id) = r.get("id").and_then(|v| v.as_str()) {
                if let Some(at) = at_names.get(id) {
                    r["at"] = json!(at);
                }
            }
        }
        rows.sort_by(|a, b| {
            let da = a["default"].as_bool().unwrap_or(false);
            let db = b["default"].as_bool().unwrap_or(false);
            db.cmp(&da).then_with(|| {
                let ua = a["updated"].as_f64().unwrap_or(0.0);
                let ub = b["updated"].as_f64().unwrap_or(0.0);
                ub.partial_cmp(&ua).unwrap_or(std::cmp::Ordering::Equal)
            })
        });
        let tabgroups = match self.bridge.tab_ops("groups", None, &json!({})) {
            (200, out) => out,
            _ => json!({}),
        };
        let conf = self.plan_conf();
        let planner_mgr = conf
            .get("manager")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let mut clis = vec!["claude"];
        for c in ["codex", "grok", "agy"] {
            if find_executable(c).is_some() {
                clis.push(c);
            }
        }
        json!({
            "chats": rows,
            "groups": Self::group_listing_locked(&st),
            "tabgroups": tabgroups,
            "accounts": [],
            "account": "",
            "modes": MODES,
            "models": MODELS,
            "efforts": EFFORTS,
            "clis": clis,
            "usage": [],
            "nearby": false,
            "planner": planner_mgr,
        })
    }

    fn tab_names_locked(st: &ChatState) -> HashMap<String, String> {
        let mut out = HashMap::new();
        for chat in st.store.chats.values() {
            if chat.mirrored() {
                if let Some(title) = chat.meta.get("title").and_then(|v| v.as_str()) {
                    let s = slug(title);
                    if !s.is_empty() {
                        out.entry(s).or_insert_with(|| chat.id.clone());
                    }
                }
            }
        }
        out
    }

    fn chat_view_locked(chat: &ChatRecord, rt: Option<&ChatRuntime>) -> Value {
        let state = rt.map(|r| r.state.as_str()).unwrap_or("idle");
        let live = rt.map(|r| r.live.as_str()).unwrap_or("");
        let suggest = rt.map(|r| r.suggest.clone()).unwrap_or_default();
        let bg = rt.map(|r| r.tab_bg.clone()).unwrap_or_default();
        let pending: Vec<Value> = rt
            .map(|r| r.pending.values().map(|p| p.ev.clone()).collect())
            .unwrap_or_default();
        let queued: Vec<Value> = rt
            .map(|r| {
                r.queued
                    .iter()
                    .map(|(k, t)| json!({ "key": k, "text": t }))
                    .collect()
            })
            .unwrap_or_default();
        json!({
            "state": state,
            "live": live,
            "seq": chat.log.seq,
            "suggest": suggest,
            "bg": bg,
            "pending": pending,
            "queued": queued,
            "meta": chat.summary(state, pending.len()),
        })
    }

    fn group_summary_locked(st: &ChatState, g: &GroupRecord) -> Value {
        let last = g.log.summary_last(&["user", "say"]);
        let updated = last
            .as_ref()
            .and_then(|e| e.get("ts").cloned())
            .or_else(|| g.meta.get("created").cloned())
            .or_else(|| g.meta.get("updated").cloned())
            .unwrap_or_else(|| json!(0));
        let last_snip: String = last
            .as_ref()
            .and_then(|e| e.get("text"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .chars()
            .take(120)
            .collect();
        let mut members = Vec::new();
        let mut asks = 0usize;
        let mut state = "idle";
        for mid in g.member_ids() {
            if let Some(chat) = st.store.chats.get(&mid) {
                let rt = st.rt.get(&mid);
                let cst = rt.map(|r| r.state.as_str()).unwrap_or("idle");
                if cst == "working" {
                    state = "working";
                }
                asks += rt.map(|r| r.pending.len()).unwrap_or(0);
                members.push(json!({
                    "id": chat.id,
                    "name": g.alias_of(&chat.id),
                    "title": chat.meta.get("title").cloned().unwrap_or_else(|| json!("")),
                    "state": cst,
                    "emoji": chat.meta.get("emoji").cloned().unwrap_or_else(|| json!("")),
                    "hue": chat.meta.get("hue").cloned().unwrap_or(Value::Null),
                }));
            }
        }
        json!({
            "id": g.id,
            "title": g.meta.get("title").cloned().unwrap_or_else(|| json!("Group")),
            "members": members,
            "updated": updated,
            "last": last_snip,
            "asks": asks,
            "state": state,
            "paused": g.paused,
        })
    }

    fn group_listing_locked(st: &ChatState) -> Vec<Value> {
        let mut list: Vec<Value> = st
            .store
            .groups
            .values()
            .map(|g| Self::group_summary_locked(st, g))
            .collect();
        list.sort_by(|a, b| {
            let ua = a["updated"].as_f64().unwrap_or(0.0);
            let ub = b["updated"].as_f64().unwrap_or(0.0);
            ub.partial_cmp(&ua).unwrap_or(std::cmp::Ordering::Equal)
        });
        list
    }

    fn group_view_locked(st: &ChatState, g: &GroupRecord) -> Value {
        let mut pending = Vec::new();
        let mut live = Map::new();
        let mut state = "idle";
        for mid in g.member_ids() {
            if let Some(rt) = st.rt.get(&mid) {
                if rt.state == "working" {
                    state = "working";
                }
                if !rt.live.is_empty() {
                    live.insert(mid.clone(), json!(rt.live));
                }
                let alias = g.alias_of(&mid);
                for p in rt.pending.values() {
                    let mut ev = p.ev.clone();
                    if let Some(m) = ev.as_object_mut() {
                        m.insert("chat".into(), json!(mid));
                        m.insert("name".into(), json!(alias));
                    }
                    pending.push(ev);
                }
            }
        }
        json!({
            "state": state,
            "seq": g.log.seq,
            "pending": pending,
            "live": Value::Object(live),
            "paused": g.paused,
            "meta": Self::group_summary_locked(st, g),
        })
    }

    fn create_chat(&self, body: &Value) -> (u16, Value) {
        let cwd_raw = body.get("cwd").and_then(|v| v.as_str()).unwrap_or("").trim();
        let cwd_path = expand_tilde(if cwd_raw.is_empty() { "~" } else { cwd_raw });
        if !cwd_path.is_dir() {
            return (
                400,
                json!({ "error": format!("no such folder: {}", cwd_path.display()) }),
            );
        }
        let real_cwd = fs::canonicalize(&cwd_path).unwrap_or(cwd_path);
        let mode = body
            .get("mode")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("ask");
        if !MODES.contains(&mode) {
            return (
                400,
                json!({ "error": format!("mode is one of: {}", MODES.join(", ")) }),
            );
        }
        let model = body.get("model").and_then(|v| v.as_str()).unwrap_or("");
        let names: Vec<&str> = MODELS
            .iter()
            .copied()
            .map(|m| if m.is_empty() { "default" } else { m })
            .collect();
        if !MODELS.contains(&model) {
            return (
                400,
                json!({ "error": format!("model is one of: {}", names.join(", ")) }),
            );
        }
        let look = match validate_look(body) {
            Ok(l) => l,
            Err(e) => return (400, json!({ "error": e })),
        };
        let title: String = text_field(body, "title")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(80)
            .collect();
        let cid = new_hex_id("", 12);
        let mut meta = Map::new();
        meta.insert("id".into(), json!(cid));
        meta.insert(
            "title".into(),
            json!(if title.is_empty() { "New chat" } else { &title }),
        );
        meta.insert("titled".into(), json!(!title.is_empty()));
        meta.insert("cwd".into(), json!(real_cwd.to_string_lossy()));
        meta.insert("mode".into(), json!(mode));
        meta.insert("model".into(), json!(model));
        meta.insert("session".into(), json!(new_uuid_v4_like()));
        meta.insert("started".into(), json!(false));
        meta.insert("created".into(), json!(now_epoch()));
        for (k, v) in look {
            meta.insert(k, v);
        }
        if let Some(tab) = body.get("tab").and_then(|v| v.as_object()) {
            let Some(tid) = tab.get("id").and_then(|v| v.as_str()) else {
                return (400, json!({ "error": "the tab is an id and a title" }));
            };
            let (code, info) = self.bridge.tab_ops("hook", Some(tid), &json!({}));
            if code != 200 {
                return (code, info);
            }
            let cli = info.get("cli").and_then(|v| v.as_str()).unwrap_or("claude");
            if !MIRROR_CLIS.contains(&cli) {
                return (
                    400,
                    json!({ "error": "only a Claude, Codex, Grok or Antigravity tab can be mirrored" }),
                );
            }
            let ttitle = info
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("Tab");
            meta.insert(
                "tab".into(),
                json!({ "id": tid, "title": ttitle, "cli": cli }),
            );
            if title.is_empty() {
                meta.insert("title".into(), json!(ttitle.chars().take(80).collect::<String>()));
                meta.insert("titled".into(), json!(true));
            }
        }

        let dir = self.bridge.share_dir().join("chats").join(&cid);
        if let Err(e) = fs::create_dir_all(&dir).and_then(|_| Self::save_meta(&dir, &meta)) {
            return (500, json!({ "error": format!("could not save chat: {e}") }));
        }
        let log = EventLog::load_from_dir(&dir);
        let record = ChatRecord {
            id: cid.clone(),
            meta,
            log,
        };
        let mut st = self.inner.lock().unwrap();
        let summary = record.summary("idle", 0);
        st.store.chats.insert(cid.clone(), record);
        st.rt.insert(cid, ChatRuntime::new());
        self.cond.notify_all();
        (200, json!({ "chat": summary }))
    }

    fn new_tab_chat(&self, body: &Value) -> (u16, Value) {
        let cli = body
            .get("cli")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("claude");
        if !MIRROR_CLIS.contains(&cli) {
            return (
                400,
                json!({ "error": format!("the AI is one of: {}", MIRROR_CLIS.join(", ")) }),
            );
        }
        let cwd_raw = body.get("cwd").and_then(|v| v.as_str()).unwrap_or("").trim();
        let cwd = expand_tilde(if cwd_raw.is_empty() { "~" } else { cwd_raw });
        let title: String = text_field(body, "title")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(80)
            .collect();
        let mut want = json!({
            "kind": "ai",
            "cli": cli,
            "cwd": cwd.to_string_lossy(),
            "group": body.get("group").and_then(|v| v.as_str()).unwrap_or(""),
        });
        if !title.is_empty() {
            want["name"] = json!(title);
        }
        let (code, out) = self.bridge.tab_ops("new", None, &want);
        if code != 200 {
            return (code, out);
        }
        let tid = out.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let mut create_body = json!({
            "title": if title.is_empty() { "Tab" } else { &title },
            "tab": { "id": tid, "title": title },
        });
        if let Some(emoji) = body.get("emoji") {
            create_body["emoji"] = emoji.clone();
        }
        if let Some(hue) = body.get("hue") {
            create_body["hue"] = hue.clone();
        }
        self.create_chat(&create_body)
    }

    pub fn send_chat(self: &Arc<Self>, cid: &str, body: &Value) -> (u16, Value) {
        let text = text_field(body, "text").trim().to_string();
        if text.is_empty() {
            return (400, json!({ "error": "write something first" }));
        }
        if text.chars().count() > MAX_SEND {
            return (400, json!({ "error": "that message is too long" }));
        }

        let (mirrored, tab_id, reply_obj, pending_handoff, has_procs, is_blocked) = {
            let mut st = self.inner.lock().unwrap();
            let Some(chat) = st.store.chats.get_mut(cid) else {
                return (404, json!({ "error": "no such chat" }));
            };
            let reply = body
                .get("reply")
                .and_then(|v| v.as_u64())
                .and_then(|seq| chat.log.quote(seq));
            let mirrored = chat.mirrored();
            let tab_id = chat
                .meta
                .get("tab")
                .and_then(|t| t.get("id"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let ho = st
                .rt
                .get(cid)
                .and_then(|r| r.pending_handoff.clone());
            let has_proc = st
                .rt
                .get(cid)
                .is_some_and(|r| r.proc_stdin.is_some());
            let is_blocked = st
                .rt
                .get(cid)
                .is_some_and(|r| r.state == "blocked");
            (mirrored, tab_id, reply, ho, has_proc, is_blocked)
        };

        let wire_text = quoted(reply_obj.as_ref(), &text);

        if mirrored {
            let live_blocked = is_blocked || {
                let (hc, hinfo) = self.bridge.tab_ops("hook", Some(&tab_id), &json!({}));
                hc == 200
                    && matches!(
                        hinfo.get("status").and_then(|v| v.as_str()),
                        Some("blocked" | "asking")
                    )
            };
            if live_blocked {
                return (
                    409,
                    json!({ "error": "Tab is waiting on a question or permission prompt; answer it in the terminal or screen first." }),
                );
            }
            // Check wake state; preserve handoff until send passes (prevents losing handoff on wake failure)
            let (payload, used_ho) = if let Some(ref ho) = pending_handoff {
                let total_chars =
                    ho.chars().count() + HANDOFF_SEP.chars().count() + wire_text.chars().count();
                if total_chars <= MAX_SEND && !wire_text.starts_with("[from @") {
                    (format!("{ho}{HANDOFF_SEP}{wire_text}"), true)
                } else {
                    (wire_text.clone(), false)
                }
            } else {
                (wire_text.clone(), false)
            };
            let (code, out) = self.bridge.tab_ops("send", Some(&tab_id), &json!({ "text": payload }));
            if code != 200 {
                return (code, out);
            }
            if used_ho {
                let mut st = self.inner.lock().unwrap();
                if let Some(r) = st.rt.get_mut(cid) {
                    r.pending_handoff = None;
                }
            }
            self.cond.notify_all();
            return (200, json!({ "ok": true }));
        }

        // Direct headless Claude process chat
        let (should_spawn, is_working) = {
            let mut st = self.inner.lock().unwrap();
            let Some(chat) = st.store.chats.get_mut(cid) else {
                return (404, json!({ "error": "no such chat" }));
            };
            let mut ev = Map::new();
            ev.insert("t".into(), json!("user"));
            ev.insert("text".into(), json!(unpaste(&text)));
            if let Some(r) = reply_obj {
                ev.insert("reply".into(), r);
            }
            chat.log.emit(ev);
            let rt = st.rt.entry(cid.to_string()).or_insert_with(ChatRuntime::new);
            let working = rt.state == "working";
            if !working {
                rt.state = "working".to_string();
                rt.live.clear();
                rt.live_ver += 1;
            }
            (!has_procs, working)
        };
        self.cond.notify_all();

        if is_working {
            let mut st = self.inner.lock().unwrap();
            let key = new_hex_id("q", 8);
            if let Some(r) = st.rt.get_mut(cid) {
                r.queued.push_back((key, wire_text));
            }
            self.cond.notify_all();
            return (200, json!({ "ok": true, "queued": true }));
        }

        if should_spawn {
            if let Err(e) = self.spawn_claude_arc(cid) {
                let mut st = self.inner.lock().unwrap();
                if let Some(c) = st.store.chats.get_mut(cid) {
                    let mut ev = Map::new();
                    ev.insert("t".into(), json!("error"));
                    ev.insert("text".into(), json!(e));
                    c.log.emit(ev);
                }
                if let Some(r) = st.rt.get_mut(cid) {
                    r.state = "idle".to_string();
                }
                self.cond.notify_all();
                return (500, json!({ "error": format!("could not start Claude: {e}") }));
            }
        }

        if let Err(e) = self.write_stdin_message(cid, &wire_text) {
            return (500, json!({ "error": format!("could not write to Claude: {e}") }));
        }
        (200, json!({ "ok": true }))
    }

    fn write_stdin_message(&self, cid: &str, text: &str) -> Result<(), String> {
        let mut st = self.inner.lock().unwrap();
        let Some(rt) = st.rt.get_mut(cid) else {
            return Err("no runtime".to_string());
        };
        let Some(ref mut stdin) = rt.proc_stdin else {
            return Err("process not running".to_string());
        };
        let line = serde_json::to_string(&json!({
            "type": "user",
            "message": { "role": "user", "content": text }
        }))
        .map_err(|e| e.to_string())?;
        writeln!(stdin, "{line}").map_err(|e| e.to_string())?;
        stdin.flush().map_err(|e| e.to_string())
    }

    fn stop_chat(&self, cid: &str) -> (u16, Value) {
        let st = self.inner.lock().unwrap();
        let Some(chat) = st.store.chats.get(cid) else {
            return (404, json!({ "error": "no such chat" }));
        };
        if chat.mirrored() {
            let tid = chat
                .meta
                .get("tab")
                .and_then(|t| t.get("id"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            drop(st);
            let (code, _) = self.bridge.tab_act(&tid, "key", &json!({ "key": "esc" }));
            return (200, json!({ "ok": code == 200 }));
        }
        let pid = st.rt.get(cid).and_then(|r| r.proc_pid);
        if let Some(p) = pid {
            unsafe {
                libc::kill(p as libc::pid_t, libc::SIGINT);
            }
            return (200, json!({ "ok": true }));
        }
        (200, json!({ "ok": false }))
    }

    fn switch_ai(&self, cid: &str, cli: &str) -> (u16, Value) {
        if !MIRROR_CLIS.contains(&cli) {
            return (
                400,
                json!({ "error": format!("the AI is one of: {}", MIRROR_CLIS.join(", ")) }),
            );
        }
        let (tab_id, old_cli, evs, state_str) = {
            let st = self.inner.lock().unwrap();
            let Some(chat) = st.store.chats.get(cid) else {
                return (404, json!({ "error": "no such chat" }));
            };
            if !chat.mirrored() {
                return (400, json!({ "error": "only mirrored AI tabs can switch AI" }));
            }
            let tid = chat.meta["tab"]["id"].as_str().unwrap_or("").to_string();
            let old = chat.meta["tab"]["cli"]
                .as_str()
                .unwrap_or("claude")
                .to_string();
            let evs = chat.log.all_disk_or_mem_events();
            let st_s = st
                .rt
                .get(cid)
                .map(|r| r.state.clone())
                .unwrap_or_else(|| "idle".to_string());
            (tid, old, evs, st_s)
        };
        let (code, out) = self.bridge.tab_ops(
            "switch",
            Some(&tab_id),
            &json!({ "cli": cli, "old_cli": old_cli }),
        );
        if code != 200 {
            return (code, out);
        }

        let unanswered = has_unanswered_user(&evs);
        let ho = handoff_text(&evs, &old_cli, cli, 0, true, unanswered);
        if let Some(ref ho_text) = ho {
            if unanswered {
                let _ = self
                    .bridge
                    .tab_ops("send", Some(&tab_id), &json!({ "text": ho_text }));
            }
        }
        let mut st = self.inner.lock().unwrap();
        let summary = if let Some(chat) = st.store.chats.get_mut(cid) {
            if let Some(tab) = chat.meta.get_mut("tab").and_then(|v| v.as_object_mut()) {
                tab.insert("cli".into(), json!(cli));
            }
            let _ = Self::save_meta(&chat.log.dir, &chat.meta);
            let mut ev = Map::new();
            ev.insert("t".into(), json!("notice"));
            ev.insert(
                "text".into(),
                json!(format!("Switched to {}", ai_label(cli))),
            );
            chat.log.emit(ev);
            Some(chat.summary(&state_str, 0))
        } else {
            None
        };
        if !unanswered {
            if let Some(r) = st.rt.get_mut(cid) {
                r.pending_handoff = ho;
            }
        }
        self.cond.notify_all();
        (200, json!({ "chat": summary }))
    }

    fn wake_chat(&self, cid: &str) -> (u16, Value) {
        let tid = {
            let st = self.inner.lock().unwrap();
            let Some(chat) = st.store.chats.get(cid) else {
                return (404, json!({ "error": "no such chat" }));
            };
            if !chat.mirrored() {
                return (400, json!({ "error": "only mirrored tabs can wake" }));
            }
            chat.meta["tab"]["id"].as_str().unwrap_or("").to_string()
        };
        let (code, hook) = self.bridge.tab_ops("hook", Some(&tid), &json!({}));
        if code != 200 || hook.get("error").is_some() {
            return (404, json!({ "error": "that tab is gone" }));
        }
        self.bridge.tab_ops("wake", Some(&tid), &json!({}))
    }

    fn unqueue_chat(&self, cid: &str, key: &str) -> (u16, Value) {
        let mut st = self.inner.lock().unwrap();
        let Some(rt) = st.rt.get_mut(cid) else {
            return (404, json!({ "error": "no such chat" }));
        };
        let before = rt.queued.len();
        rt.queued.retain(|(k, _)| k != key);
        self.cond.notify_all();
        (200, json!({ "ok": rt.queued.len() < before }))
    }

    fn answer_chat(&self, cid: &str, body: &Value) -> (u16, Value) {
        let rid = text_field(body, "rid");
        let allow = body.get("allow").and_then(|v| v.as_bool()) == Some(true);
        let msg = text_field(body, "message");
        let mut st = self.inner.lock().unwrap();
        let Some(rt) = st.rt.get_mut(cid) else {
            return (404, json!({ "error": "that question is gone" }));
        };
        let Some(ask) = rt.pending.remove(&rid) else {
            return (404, json!({ "error": "that question is gone" }));
        };
        let resp = if allow {
            json!({
                "type": "control_response",
                "response": {
                    "subtype": "success",
                    "request_id": rid,
                    "response": {
                        "behavior": "allow",
                        "updatedInput": body.get("answers").cloned().unwrap_or(ask.input),
                    }
                }
            })
        } else {
            let reason = if msg.is_empty() {
                format!("Denied {}", ask.tool_name)
            } else {
                msg
            };
            json!({
                "type": "control_response",
                "response": {
                    "subtype": "success",
                    "request_id": rid,
                    "response": {
                        "behavior": "deny",
                        "message": reason,
                    }
                }
            })
        };
        if let Some(ref mut stdin) = rt.proc_stdin {
            if let Ok(line) = serde_json::to_string(&resp) {
                let _ = writeln!(stdin, "{line}");
                let _ = stdin.flush();
            }
        }
        self.cond.notify_all();
        (200, json!({ "ok": true }))
    }

    fn reload_chat(&self, cid: &str) -> (u16, Value) {
        let mut st = self.inner.lock().unwrap();
        let Some(chat) = st.store.chats.get(cid) else {
            return (404, json!({ "error": "no such chat" }));
        };
        if chat.mirrored() {
            return (400, json!({ "error": "a mirror has no Claude of its own" }));
        }
        if st.rt.get(cid).is_some_and(|r| r.state != "idle") {
            return (409, json!({ "error": "wait until Claude is done, or press Stop" }));
        }
        Self::stop_process_locked(st.rt.get_mut(cid));
        (200, json!({ "ok": true }))
    }

    fn stop_process_locked(rt: Option<&mut ChatRuntime>) {
        if let Some(r) = rt {
            r.expected_exit = true;
            r.proc_stdin.take();
            if let Some(pid) = r.proc_pid.take() {
                unsafe {
                    libc::kill(pid as libc::pid_t, libc::SIGTERM);
                }
            }
            r.state = "idle".to_string();
        }
    }

    fn edit_chat(&self, cid: &str, body: &Value) -> (u16, Value) {
        let look = match validate_look(body) {
            Ok(l) => l,
            Err(e) => return (400, json!({ "error": e })),
        };
        let mut new_meta = Map::new();
        for (k, v) in look {
            new_meta.insert(k, v);
        }
        let mut rename_tab: Option<(String, String)> = None;

        {
            let st = self.inner.lock().unwrap();
            let Some(chat) = st.store.chats.get(cid) else {
                return (404, json!({ "error": "no such chat" }));
            };
            if body.get("title").is_some() {
                let title: String = text_field(body, "title")
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(80)
                    .collect();
                if title.is_empty() {
                    return (400, json!({ "error": "a title of 1 to 80 characters" }));
                }
                new_meta.insert("title".into(), json!(title));
                new_meta.insert("titled".into(), json!(true));
                if chat.mirrored()
                    && chat.meta.get("title").and_then(|v| v.as_str()) != Some(&title)
                {
                    let tid = chat.meta["tab"]["id"].as_str().unwrap_or("").to_string();
                    rename_tab = Some((tid, title));
                }
            }
            if !chat.mirrored() {
                if let Some(m) = body.get("mode").and_then(|v| v.as_str()) {
                    if !MODES.contains(&m) {
                        return (
                            400,
                            json!({ "error": format!("mode is one of: {}", MODES.join(", ")) }),
                        );
                    }
                    new_meta.insert("mode".into(), json!(m));
                }
                if let Some(m) = body.get("model").and_then(|v| v.as_str()) {
                    if !MODELS.contains(&m) {
                        return (400, json!({ "error": "no such model" }));
                    }
                    new_meta.insert("model".into(), json!(m));
                }
                if let Some(e) = body.get("effort").and_then(|v| v.as_str()) {
                    if !EFFORTS.contains(&e) {
                        return (400, json!({ "error": "no such effort" }));
                    }
                    new_meta.insert("effort".into(), json!(e));
                }
            }
        }

        if let Some((ref tid, ref title)) = rename_tab {
            let (code, out) = self
                .bridge
                .tab_ops("rename", Some(tid), &json!({ "name": title }));
            if code != 200 {
                return (code, out);
            }
        }

        let mut st = self.inner.lock().unwrap();
        let cst = st
            .rt
            .get(cid)
            .map(|r| r.state.clone())
            .unwrap_or_else(|| "idle".to_string());
        let asks = st.rt.get(cid).map(|r| r.pending.len()).unwrap_or(0);
        let (summary, should_restart) = {
            let Some(chat) = st.store.chats.get_mut(cid) else {
                return (404, json!({ "error": "no such chat" }));
            };
            let restart = !chat.mirrored()
                && ["mode", "model", "effort", "account"].iter().any(|k| {
                    new_meta.contains_key(*k) && new_meta.get(*k) != chat.meta.get(*k)
                });
            if restart && cst != "idle" {
                return (
                    409,
                    json!({ "error": "wait until Claude is done, or press Stop" }),
                );
            }
            for (k, v) in new_meta {
                chat.meta.insert(k, v);
            }
            if let Some((_, title)) = rename_tab {
                if let Some(tab) = chat.meta.get_mut("tab").and_then(|v| v.as_object_mut()) {
                    tab.insert("title".into(), json!(title));
                }
            }
            let _ = Self::save_meta(&chat.log.dir, &chat.meta);
            (chat.summary(&cst, asks), restart)
        };
        if should_restart {
            Self::stop_process_locked(st.rt.get_mut(cid));
        }
        self.cond.notify_all();
        (200, json!({ "chat": summary }))
    }

    fn delete_chat(&self, cid: &str) -> (u16, Value) {
        let mut close_tab: Option<String> = None;
        {
            let st = self.inner.lock().unwrap();
            let Some(chat) = st.store.chats.get(cid) else {
                return (404, json!({ "error": "no such chat" }));
            };
            if chat.meta.get("default").and_then(|v| v.as_bool()) == Some(true) {
                return (400, json!({ "error": "the main chat cannot be deleted" }));
            }
            let planner_id = self
                .plan_conf()
                .get("manager")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if cid == planner_id {
                return (400, json!({ "error": "the Planner's chat cannot be deleted" }));
            }
            if chat.mirrored() {
                if let Some(tid) = chat
                    .meta
                    .get("tab")
                    .and_then(|t| t.get("id"))
                    .and_then(|v| v.as_str())
                {
                    close_tab = Some(tid.to_string());
                }
            }
        }
        if let Some(tid) = close_tab {
            let (code, out) = self.bridge.tab_ops("close", Some(&tid), &json!({}));
            if code != 200 && code != 404 {
                return (code, out);
            }
        }
        let mut st = self.inner.lock().unwrap();
        Self::stop_process_locked(st.rt.get_mut(cid));
        st.rt.remove(cid);
        if let Some(chat) = st.store.chats.remove(cid) {
            let _ = fs::remove_dir_all(&chat.log.dir);
        }
        for g in st.store.groups.values_mut() {
            if let Some(arr) = g.meta.get_mut("members").and_then(|v| v.as_array_mut()) {
                arr.retain(|v| v.as_str() != Some(cid));
            }
            let _ = Self::save_meta(&g.log.dir, &g.meta);
        }
        self.cond.notify_all();
        (200, json!({ "ok": true }))
    }

    fn create_group(&self, body: &Value) -> (u16, Value) {
        let Some(arr) = body.get("members").and_then(|v| v.as_array()) else {
            return (400, json!({ "error": "pick at least two chats" }));
        };
        let mut unique_ids = Vec::new();
        let mut seen = HashSet::new();
        for item in arr {
            if let Some(s) = item.as_str() {
                if seen.insert(s.to_string()) {
                    unique_ids.push(s.to_string());
                }
            }
        }
        if unique_ids.len() < 2 {
            return (400, json!({ "error": "pick at least two chats" }));
        }
        let mut st = self.inner.lock().unwrap();
        let mut alias = Map::new();
        let mut used = HashSet::new();
        for id in &unique_ids {
            let Some(chat) = st.store.chats.get(id) else {
                return (400, json!({ "error": "no such chat" }));
            };
            let title = chat
                .meta
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("tab");
            let base = slug(title);
            let base = if base.is_empty() { "tab".to_string() } else { base };
            let mut cand = base.clone();
            let mut n = 2usize;
            while !used.insert(cand.clone()) {
                cand = format!("{base}-{n}");
                n += 1;
            }
            alias.insert(id.clone(), json!(cand));
        }
        let title_raw: String = text_field(body, "title")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(80)
            .collect();
        let title = if title_raw.is_empty() {
            "Group".to_string()
        } else {
            title_raw
        };
        let gid = new_hex_id("g", 11);
        let mut meta = Map::new();
        meta.insert("id".into(), json!(gid));
        meta.insert("kind".into(), json!("group"));
        meta.insert("title".into(), json!(title));
        meta.insert(
            "members".into(),
            Value::Array(unique_ids.iter().map(|s| json!(s)).collect()),
        );
        meta.insert("alias".into(), Value::Object(alias));
        meta.insert("briefed".into(), json!([]));
        meta.insert("created".into(), json!(now_epoch()));

        let dir = self.bridge.share_dir().join("chats").join("_groups").join(&gid);
        if let Err(e) = fs::create_dir_all(&dir).and_then(|_| Self::save_meta(&dir, &meta)) {
            return (500, json!({ "error": format!("could not save group: {e}") }));
        }
        let log = EventLog::load_from_dir(&dir);
        let group = GroupRecord {
            id: gid.clone(),
            meta,
            log,
            hops: 0,
            paused: false,
        };
        let summary = Self::group_summary_locked(&st, &group);
        st.store.groups.insert(gid, group);
        self.cond.notify_all();
        (200, json!({ "group": summary }))
    }

    fn send_group(self: &Arc<Self>, gid: &str, body: &Value) -> (u16, Value) {
        let text = text_field(body, "text").trim().to_string();
        if text.is_empty() || text.chars().count() > MAX_SEND {
            return (400, json!({ "error": "write something (not too long) first" }));
        }
        let deliveries = {
            let mut st = self.inner.lock().unwrap();
            let Some(g) = st.store.groups.get_mut(gid) else {
                return (404, json!({ "error": "no such group" }));
            };
            g.hops = 0;
            g.paused = false;
            let reply = body
                .get("reply")
                .and_then(|v| v.as_u64())
                .and_then(|seq| g.log.quote(seq));
            let mut ev = Map::new();
            ev.insert("t".into(), json!("user"));
            ev.insert("text".into(), json!(text));
            if let Some(r) = reply {
                ev.insert("reply".into(), r);
            }
            g.log.emit(ev);

            let g_title = g.meta.get("title").and_then(|v| v.as_str()).unwrap_or("Group").to_string();
            let briefed: HashSet<String> = g
                .meta
                .get("briefed")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            let mentioned: HashSet<String> = mentions(&text).into_iter().collect();
            let ids = g.member_ids();
            let roster_aliases: Vec<String> = ids.iter().map(|id| format!("@{}", g.alias_of(id))).collect();
            let all = mentioned.is_empty();
            let mut targets = Vec::new();
            let mut newly_briefed = false;
            for mid in ids {
                let alias = g.alias_of(&mid);
                if all || mentioned.contains(&alias.to_ascii_lowercase()) {
                    let intro = if !briefed.contains(&mid) {
                        newly_briefed = true;
                        format!(
                            "[Group \"{g_title}\" | members: {} | you are @{alias}]\n[user]: {text}",
                            roster_aliases.join(", ")
                        )
                    } else {
                        format!("[user]: {text}")
                    };
                    if let Some(arr) = g.meta.get_mut("briefed").and_then(|v| v.as_array_mut()) {
                        if !briefed.contains(&mid) {
                            arr.push(json!(mid));
                        }
                    }
                    targets.push((mid, intro));
                }
            }
            if newly_briefed {
                let _ = Self::save_meta(&g.log.dir, &g.meta);
            }
            self.cond.notify_all();
            targets
        };

        for (cid, msg_text) in deliveries {
            let _ = self.send_chat(&cid, &json!({ "text": msg_text }));
        }
        (200, json!({ "ok": true }))
    }

    fn stop_group(&self, gid: &str) -> (u16, Value) {
        let ids = {
            let st = self.inner.lock().unwrap();
            let Some(g) = st.store.groups.get(gid) else {
                return (404, json!({ "error": "no such group" }));
            };
            g.member_ids()
        };
        let mut stopped = false;
        for cid in ids {
            let (code, res) = self.stop_chat(&cid);
            if code == 200 && res.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                stopped = true;
            }
        }
        (200, json!({ "ok": stopped }))
    }

    fn change_group_members(&self, gid: &str, body: &Value) -> (u16, Value) {
        let mut st = self.inner.lock().unwrap();
        let add: Vec<String> = body
            .get("add")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let remove: Vec<String> = body
            .get("remove")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        for cid in &add {
            if !st.store.chats.contains_key(cid) {
                return (400, json!({ "error": "no such chat" }));
            }
        }
        let titles: HashMap<String, String> = st
            .store
            .chats
            .iter()
            .map(|(id, c)| {
                (
                    id.clone(),
                    c.meta
                        .get("title")
                        .and_then(|v| v.as_str())
                        .unwrap_or("tab")
                        .to_string(),
                )
            })
            .collect();

        {
            let Some(g) = st.store.groups.get_mut(gid) else {
                return (404, json!({ "error": "no such group" }));
            };
            let mut members = g.member_ids();
            for r in &remove {
                members.retain(|x| x != r);
            }
            for a in add {
                if !members.contains(&a) {
                    members.push(a);
                }
            }
            if members.len() < 2 {
                return (400, json!({ "error": "a group needs at least two chats" }));
            }
            let mut used = HashSet::new();
            let mut alias = Map::new();
            for m in &members {
                let base = slug(titles.get(m).map(String::as_str).unwrap_or("tab"));
                let base = if base.is_empty() { "tab".to_string() } else { base };
                let mut cand = base.clone();
                let mut n = 2usize;
                while !used.insert(cand.clone()) {
                    cand = format!("{base}-{n}");
                    n += 1;
                }
                alias.insert(m.clone(), json!(cand));
            }
            g.meta.insert(
                "members".into(),
                Value::Array(members.iter().map(|s| json!(s)).collect()),
            );
            g.meta.insert("alias".into(), Value::Object(alias));
            let _ = Self::save_meta(&g.log.dir, &g.meta);
        }
        let view = Self::group_view_locked(&st, &st.store.groups[gid]);
        self.cond.notify_all();
        (200, view)
    }

    /// Record a cross-tab relay hop with 10-minute decay window matching `tabit_chat.py`.
    pub fn check_and_bump_tab_hop(&self, key: &str) -> bool {
        let mut st = self.inner.lock().unwrap();
        let now = Instant::now();
        let entry = st.tab_hops.entry(key.to_string()).or_insert((0, now));
        if now.duration_since(entry.1) >= TAB_HOP_DECAY {
            entry.0 = 0;
        }
        entry.1 = now;
        if entry.0 >= TAB_MAX_HOPS {
            return false;
        }
        entry.0 += 1;
        true
    }

    /// Reset cross-tab relay hops when a genuine user message arrives.
    pub fn reset_tab_hops_for(&self, key: &str) {
        let mut st = self.inner.lock().unwrap();
        st.tab_hops.remove(key);
    }

    /// Route group mentions from an assistant response (preserving `MAX_HOPS = 4`).
    pub fn route_group_message(&self, gid: &str, sender_id: &str, text: &str) -> Vec<RouteOutcome> {
        let mut st = self.inner.lock().unwrap();
        let Some(g) = st.store.groups.get_mut(gid) else {
            return Vec::new();
        };
        let out = g.route_mentions(sender_id, text);
        if !out.is_empty() {
            self.cond.notify_all();
        }
        out
    }

    /// Spawn headless Claude process for a non-mirrored chat and stream its JSONL stdout.
    pub fn spawn_claude_arc(self: &Arc<Self>, cid: &str) -> Result<(), String> {
        let (argv, cwd, session_id) = {
            let st = self.inner.lock().unwrap();
            let Some(chat) = st.store.chats.get(cid) else {
                return Err("no such chat".to_string());
            };
            let cwd = chat
                .meta
                .get("cwd")
                .and_then(|v| v.as_str())
                .unwrap_or("~")
                .to_string();
            let mode_key = chat
                .meta
                .get("mode")
                .and_then(|v| v.as_str())
                .unwrap_or("ask");
            let perm_mode = match mode_key {
                "auto" | "edits" => "acceptEdits",
                "plan" => "plan",
                "bypass" => "bypassPermissions",
                _ => "default",
            };
            let mut argv = vec![
                "-p".to_string(),
                "--input-format".to_string(),
                "stream-json".to_string(),
                "--output-format".to_string(),
                "stream-json".to_string(),
                "--verbose".to_string(),
                "--include-partial-messages".to_string(),
                "--permission-prompt-tool".to_string(),
                "stdio".to_string(),
                "--permission-mode".to_string(),
                perm_mode.to_string(),
            ];
            if mode_key == "bypass" {
                argv.push("--allow-dangerously-skip-permissions".to_string());
            }
            if let Some(m) = chat.meta.get("model").and_then(|v| v.as_str()) {
                if !m.is_empty() {
                    argv.push("--model".to_string());
                    argv.push(m.to_string());
                }
            }
            if let Some(e) = chat.meta.get("effort").and_then(|v| v.as_str()) {
                if !e.is_empty() {
                    argv.push("--effort".to_string());
                    argv.push(e.to_string());
                }
            }
            let sid = chat
                .meta
                .get("session")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if chat.meta.get("started").and_then(|v| v.as_bool()) == Some(true) {
                argv.push("--resume".to_string());
            } else {
                argv.push("--session-id".to_string());
            }
            argv.push(sid.clone());
            (argv, cwd, sid)
        };

        let claude_bin = find_executable("claude")
            .ok_or_else(|| "claude binary not found in PATH".to_string())?;
        let mut child: Child = Command::new(claude_bin)
            .args(&argv)
            .current_dir(expand_tilde(&cwd))
            .env("TABIT_SOCK", &self.sock_path)
            .env("TABIT_OWNER", &self.owner)
            .env("TABIT_CHAT_ID", cid)
            .env("TABIT_SESSION", session_id)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| e.to_string())?;

        let pid = child.id();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        {
            let mut st = self.inner.lock().unwrap();
            let rt = st.rt.entry(cid.to_string()).or_insert_with(ChatRuntime::new);
            rt.proc_stdin = stdin;
            rt.proc_pid = Some(pid);
            rt.expected_exit = false;
        }

        if let Some(err) = stderr {
            thread::spawn(move || {
                let reader = BufReader::new(err);
                for _ in reader.lines().map_while(Result::ok) {}
            });
        }

        if let Some(out) = stdout {
            let svc = Arc::clone(self);
            let chat_id = cid.to_string();
            thread::spawn(move || {
                let reader = BufReader::new(out);
                for line in reader.lines().map_while(Result::ok) {
                    let Ok(msg) = serde_json::from_str::<Value>(&line) else {
                        continue;
                    };
                    if let Some((rid, name, input, suggestions, _)) = ask_of(&msg) {
                        let ev = json!({
                            "t": "ask",
                            "rid": rid,
                            "name": name,
                            "input": input,
                            "suggestions": suggestions,
                        });
                        let mut st = svc.inner.lock().unwrap();
                        if let Some(r) = st.rt.get_mut(&chat_id) {
                            r.pending.insert(
                                rid,
                                PendingAsk {
                                    ev,
                                    tool_name: name,
                                    input,
                                },
                            );
                        }
                        svc.cond.notify_all();
                        continue;
                    }

                    let events = translate(&msg);
                    if events.is_empty() {
                        continue;
                    }
                    let mut st = svc.inner.lock().unwrap();
                    for ev in events {
                        match ev.get("t").and_then(|v| v.as_str()) {
                            Some("delta") => {
                                if let Some(d) = ev.get("text").and_then(|v| v.as_str()) {
                                    if let Some(r) = st.rt.get_mut(&chat_id) {
                                        r.live.push_str(d);
                                        r.live_ver += 1;
                                    }
                                }
                            }
                            Some("done") => {
                                let mut next_queued = None;
                                if let Some(r) = st.rt.get_mut(&chat_id) {
                                    r.live.clear();
                                    r.live_ver += 1;
                                    if let Some((_, qtxt)) = r.queued.pop_front() {
                                        if let Some(ref mut stdin) = r.proc_stdin {
                                            let msg_val = json!({
                                                "type": "user",
                                                "message": { "role": "user", "content": qtxt },
                                            });
                                            if let Ok(line) = serde_json::to_string(&msg_val) {
                                                if writeln!(stdin, "{line}").is_ok() && stdin.flush().is_ok() {
                                                    r.state = "working".to_string();
                                                    next_queued = Some(qtxt);
                                                }
                                            }
                                        }
                                    }
                                    if next_queued.is_none() {
                                        r.state = "idle".to_string();
                                    }
                                }
                                if let Some(c) = st.store.chats.get_mut(&chat_id) {
                                    if c.meta.get("started").and_then(|v| v.as_bool()) != Some(true)
                                    {
                                        c.meta.insert("started".into(), json!(true));
                                        let _ = Self::save_meta(&c.log.dir, &c.meta);
                                    }
                                    if let Some(m) = ev.as_object() {
                                        c.log.emit(m.clone());
                                    }
                                }
                            }
                            _ => {
                                if let Some(c) = st.store.chats.get_mut(&chat_id) {
                                    if let Some(m) = ev.as_object() {
                                        c.log.emit(m.clone());
                                    }
                                }
                            }
                        }
                    }
                    svc.cond.notify_all();
                }
                let _ = child.wait();
                let mut st = svc.inner.lock().unwrap();
                if let Some(r) = st.rt.get_mut(&chat_id) {
                    r.proc_stdin = None;
                    r.proc_pid = None;
                    r.state = "idle".to_string();
                }
                svc.cond.notify_all();
            });
        }
        Ok(())
    }

    pub fn upload_stats(&self) -> Value {
        let dir = self.bridge.upload_dir();
        let mut files = 0u64;
        let mut bytes = 0u64;
        if let Ok(days) = fs::read_dir(&dir) {
            for d in days.flatten() {
                if let Ok(entries) = fs::read_dir(d.path()) {
                    for f in entries.flatten() {
                        if let Ok(md) = f.metadata() {
                            if md.is_file() {
                                files += 1;
                                bytes += md.len();
                            }
                        }
                    }
                }
            }
        }
        json!({ "files": files, "bytes": bytes })
    }
}

fn builtins_for_cli(mirrored: bool, cli: &str) -> Value {
    if !mirrored {
        return json!({ "cli": "claude", "builtins": [], "skills": [] });
    }
    let rows: &[(&str, &str, &str)] = match cli {
        "claude" => &[
            ("compact", "Free up context by summarizing the conversation so far", "chat"),
            ("clear", "Start a new conversation", "chat"),
            ("context", "Show what fills the context window", "chat"),
            ("init", "Write a CLAUDE.md with notes about this project", "chat"),
            ("btw", "Ask a side question without stopping the work", "tab"),
            ("usage", "Show plan usage and cost", "tab"),
            ("status", "Show version, model, account and connections", "tab"),
            ("diff", "View uncommitted changes", "tab"),
            ("tasks", "View what runs in the background", "tab"),
            ("mcp", "Manage MCP servers", "tab"),
            ("skills", "List the skills", "tab"),
            ("plan", "Turn on plan mode", "tab"),
            ("rename", "Rename the conversation", "tab"),
            ("help", "Show help and the commands", "tab"),
        ],
        "codex" => &[
            ("review", "Review my current changes and find issues", "chat"),
            ("init", "Write an AGENTS.md with notes for Codex", "chat"),
            ("new", "Start a new conversation", "chat"),
            ("compact", "Summarize the conversation to free up context", "tab"),
            ("status", "Show the session's settings and token use", "tab"),
            ("diff", "Show the git diff, untracked files too", "tab"),
            ("usage", "Show account usage", "tab"),
            ("plan", "Switch to plan mode", "tab"),
            ("ps", "List background terminals", "tab"),
            ("stop", "Stop all background terminals", "tab"),
            ("skills", "Pick a skill", "tab"),
        ],
        _ => &[],
    };
    let builtins: Vec<Value> = rows
        .iter()
        .map(|(n, d, w)| json!({ "name": n, "description": d, "shows": w }))
        .collect();
    json!({
        "cli": cli,
        "builtins": builtins,
        "skills": [],
    })
}
