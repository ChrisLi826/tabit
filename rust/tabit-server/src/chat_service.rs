//! Thread-safe Chat, Group & Planner service backed by `tabit-chat`
//! and bridged to `TabitBridge` for mirrored terminal tabs.

use crate::bridge::TabitBridge;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use crate::usage::{InUse, UsageBook};
use tabit_core::config::write_json_atomic;
use tabit_chat::log::{EventLog, MEM_EVENTS};
use tabit_chat::manager::{
    answers_group, brief, clean_snip, from_group, leading_name, paused_notice, ChatRecord,
    ChatStore, GroupRecord, RouteOutcome,
};
use tabit_chat::ask_about::{about, about_prompt, command_prompt, grown, ReadAt};
use tabit_chat::planner::{planner_apply, planner_note, planner_parse, PlannerError};
use tabit_chat::screen_menu::{
    block_left, card_question, grok_draft, open_question, screen_dialog_open, screen_keys,
    screen_prompt, screen_suggestion, transcript_keys, unanswered_ask, Menu, BLOCK_NEAR, SCREEN_ROWS,
};
use tabit_chat::translate::{
    ai_label, ask_of, cut, handoff_text, has_unanswered_user, mention_body_on, mentions_on, middle_cut,
    queue_key, queue_step, queue_text, quoted, slug, starts_not_typed, tool_summary,
    transcript_model, transcript_skills, translate, typed_event, unpaste, HANDOFF_HEAD, HANDOFF_SEP, KEEP_TEXT,
    QUEUE_HINT,
};

const MODES: &[&str] = &["ask", "edits", "plan", "bypass"];
const MODELS: &[&str] = &["", "opus", "sonnet", "haiku", "fable"];
const MAX_ACCOUNT_COLORS: usize = 256;
const MAX_SENT_QUEUE: usize = 20;

fn norm_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn norm_typed(raw: &str) -> String {
    let ev = typed_event(raw);
    norm_ws(ev.get("text").and_then(|v| v.as_str()).unwrap_or(raw))
}
const EFFORTS: &[&str] = &["", "low", "medium", "high", "xhigh", "max"];
const MIRROR_CLIS: &[&str] = &["claude", "codex", "grok", "agy"];
const MAX_SEND: usize = 20_000;

const TAB_MAX_HOPS: usize = 6; // tab-to-tab messages without the user, as Python
const TAB_TEXT: usize = 4000; // the most one tab passes on to another at once
const ANSWER_STEP: Duration = Duration::from_millis(700); // between the keys of one answer: the tab redraws
pub(crate) const WAKE_WAIT: Duration = Duration::from_secs(120); // a new AI has this long to come up for its handoff
const HANDOFF_SETTLE: Duration = Duration::from_secs(8); // the least time a new AI gets to start
const ASK_WAIT: Duration = Duration::from_secs(540); // the user's time to answer a question from a tool of ours

/// Why a card's keys did not go in.
enum TabAnswer {
    Gone,          // the menu is no longer on the screen
    Other(String), // a wrong pick, or the tab did not take a key
}
const STOP_AGAIN: Duration = Duration::from_secs(5); // between two Esc presses from Stop
const GROK_STOP_AGAIN: Duration = Duration::from_secs(30); // Ctrl+C pressed twice heads for quitting Grok
const GROK_STOP_LOOK: Duration = Duration::from_secs(3); // ... and after it, look whether the turn stopped
const MAX_RUNNING: usize = 6; // headless claude processes alive at once
const IDLE_STOP: Duration = Duration::from_secs(20 * 60); // an idle headless chat gives its process back after this
const REAP_EVERY: Duration = Duration::from_secs(60);
const MIRROR_TAIL: u64 = 1 << 20; // a transcript's tail read for its model, as the first look reads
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

fn normalize_hex6(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.len() == 7 && s.starts_with('#') && s[1..].bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(s.to_ascii_lowercase())
    } else {
        None
    }
}

fn valid_account_key(raw: &str) -> Option<String> {
    let s = raw.trim();
    if !s.is_empty() && s.len() <= 128 && !s.chars().any(|c| c.is_control()) {
        Some(s.to_string())
    } else {
        None
    }
}

fn load_account_colors(path: &Path) -> BTreeMap<String, String> {
    let Ok(raw) = fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&raw) else {
        return BTreeMap::new();
    };
    let mut out = BTreeMap::new();
    for (k, v) in map {
        if let (Some(key), Some(hex)) = (valid_account_key(&k), v.as_str().and_then(normalize_hex6)) {
            out.insert(key, hex);
        }
    }
    out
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
    input: Value,
    suggest: Value, // Claude's permission_suggestions: "always" sends them back
    screen: Option<Menu>, // a menu on the tab's screen: answered by pressing keys
    left: Option<u32>,    // seconds left on Claude's countdown under it, last look
    look: u8,             // looks left for its command in the transcript, which may come a moment later
    read_at: ReadAt,      // where that command was read
    tx: String,           // the tab's transcript
    tab_q: bool,          // Claude's own AskUserQuestion, read from the tab's transcript
    local: bool,          // a tool of ours asked (Python's ask_local), not Claude: the answer goes to its waiter
}

impl PendingAsk {
    /// The tab asked (a menu on its screen, or Claude's question in its
    /// transcript): answered by pressing keys, not by a headless Claude.
    fn from_tab(&self) -> bool {
        self.screen.is_some() || self.tab_q
    }

    /// The tab's prompt is for another command than the card the answer is
    /// from (`key`, "" from an old page): two prompts can look the same on
    /// the screen, so the transcript is read again before a key is pressed.
    fn asks_other(&self, key: &str) -> bool {
        let held = self.ev.pointer("/about/key").and_then(|v| v.as_str()).unwrap_or("");
        if !key.is_empty() && key != held {
            return true;
        }
        let prompt = self.screen.as_ref().filter(|_| !held.is_empty()).and_then(|m| command_prompt(&m.detail));
        prompt.is_some_and(|p| about_prompt(&p, Path::new(&self.tx), &self.read_at).0["key"] != held)
    }
}

/// Looks at a new command prompt until its command is in the transcript.
const LOOKS: u8 = 3;

#[derive(Default)]
struct ChatRuntime {
    state: String,
    live: String,
    live_ver: u64,
    suggest: String,             // Claude's guess at the next line ("" = none): the page shows it faint
    pending: HashMap<String, PendingAsk>,
    queued: VecDeque<(String, String)>,
    sent_queue: Vec<(String, String)>,
    tab_bg: Vec<Value>,
    tab_unseen: bool, // background: the reply of the turn that ended is not seen yet
    asleep: bool,
    pending_handoff: Option<String>,
    proc_stdin: Option<ChildStdin>,
    proc_pid: Option<u32>,
    expected_exit: bool,
    stop_at: Option<Instant>, // when Stop last pressed a key in the tab
    tab_answered: HashSet<String>, // ids of the tab's menus answered from here
    // after Switch AI or a new Planner tab: held lines (a handoff first)
    // wait until the new AI is up, from this time on
    wait_up: Option<Instant>,
    held: Vec<(String, String)>,                // lines waiting on an asleep/waking tab or an open screen
    held_from: Option<Instant>,                 // lines held before tabit started again were read back then
    waking: Option<Instant>,                    // when a sleeping/exited tab was asked to wake
    switch_at: Option<f64>,                     // epoch secs of last switch_ai so new AI replies aren't flagged replay
    // a headless chat: who sent each message Claude answers now and next, a
    // group's id or None for the user here (Python's Chat.owners), and the
    // group that sent a line still queued
    owners: VecDeque<Option<String>>,
    queued_owner: HashMap<String, String>,
    // a tab: whether its turn now answers a group, kept up as its user lines
    // come in (the log in memory is too short to look back on a long turn)
    group_turn: Option<bool>,
    // a local ask's answer (rid -> allow), until its waiter takes it
    local_answers: HashMap<String, bool>,
    // the skills of the `/` menu and the (transcript, size) they were read at
    skills_at: Option<(String, i64)>,
    skills: Vec<Value>,
    // consecutive calm looks (idle/ready/background/exited): 2nd clears mirror.queue
    calm: u8,
    watchers: usize,            // pages that show this chat now (its event streams)
    model_looked: bool,         // the tab's model was looked for in its transcript once
    last_used: Option<Instant>, // a headless chat: its last message or answer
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
    /// The user's other computers, once the web server has found out.
    computers: Option<Arc<crate::computers::Computers>>,
    tab_keys: HashMap<String, String>, // tab id -> its hook key, where its usage file is
}

pub struct ChatService {
    bridge: Arc<dyn TabitBridge>,
    sock_path: PathBuf,
    /// The Tailscale login the socket lets in; known after Remote publishes.
    owner: Mutex<String>,
    inner: Mutex<ChatState>,
    account_colors: Mutex<BTreeMap<String, String>>,
    cond: Condvar,
    planner_io_lock: Mutex<()>,
    handoff_settle_ms: AtomicU64, // HANDOFF_SETTLE; tests make it short
    answer_step_ms: AtomicU64,    // ANSWER_STEP; tests make it short
    ask_wait_ms: AtomicU64,       // ASK_WAIT; tests make it short
    usage: Arc<UsageBook>,        // usage meters, logins and model lists of the chat list
    grok_look_ms: AtomicU64,      // GROK_STOP_LOOK; tests make it short
    max_running: AtomicUsize,     // MAX_RUNNING; tests make it small
    reaper_on: AtomicBool,        // the thread that stops idle headless chats runs
    poll_soon: AtomicBool,        // the mirror poller looks again now, not in 2 s
    plan_start_lock: Mutex<()>,   // one Planner tab made at a time (Python's _plan_start)
    hook_dir: Mutex<Option<PathBuf>>, // where the tabs' hooks write (<key>.usage); the mirror sets it
}

impl ChatService {
    /// The login a chat's tools send to the socket (`TABIT_OWNER`).
    pub fn owner(&self) -> String {
        self.owner.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Remote published under another login (or none yet: ""); chats
    /// started from now on use it.
    pub fn set_owner(&self, owner: &str) {
        *self.owner.lock().unwrap_or_else(|e| e.into_inner()) = owner.to_string();
    }

    pub fn new(bridge: Arc<dyn TabitBridge>, sock_path: PathBuf, owner: String) -> Arc<Self> {
        let chats_dir = bridge.share_dir().join("chats");
        let _ = fs::create_dir_all(&chats_dir);
        let store = ChatStore::load(&chats_dir);
        let account_colors = load_account_colors(&chats_dir.join("account-colors.json"));
        let usage = UsageBook::new(chats_dir.clone(), Arc::clone(&bridge));
        let mut rt = HashMap::new();
        for (id, chat) in &store.chats {
            let mut r = ChatRuntime::new();
            // what waited to go in when tabit ended still waits
            r.held = chat.meta.get("held").and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default();
            r.held_from = (!r.held.is_empty()).then(Instant::now);
            rt.insert(id.clone(), r);
        }
        Arc::new(Self {
            bridge,
            sock_path,
            owner: Mutex::new(owner),
            inner: Mutex::new(ChatState {
                store,
                rt,
                tab_hops: HashMap::new(),
                computers: None,
                tab_keys: HashMap::new(),
            }),
            account_colors: Mutex::new(account_colors),
            cond: Condvar::new(),
            planner_io_lock: Mutex::new(()),
            handoff_settle_ms: AtomicU64::new(HANDOFF_SETTLE.as_millis() as u64),
            answer_step_ms: AtomicU64::new(ANSWER_STEP.as_millis() as u64),
            ask_wait_ms: AtomicU64::new(ASK_WAIT.as_millis() as u64),
            usage,
            grok_look_ms: AtomicU64::new(GROK_STOP_LOOK.as_millis() as u64),
            max_running: AtomicUsize::new(MAX_RUNNING),
            reaper_on: AtomicBool::new(false),
            poll_soon: AtomicBool::new(false),
            plan_start_lock: Mutex::new(()),
            hook_dir: Mutex::new(None),
        })
    }

    /// A tab here can write to one on the user's other computers.
    pub fn set_computers(&self, c: Arc<crate::computers::Computers>) {
        self.inner.lock().unwrap().computers = Some(c);
    }

    /// The other computers, when the user wants them shown.
    pub fn computers(&self) -> Option<Arc<crate::computers::Computers>> {
        self.inner.lock().unwrap().computers.clone().filter(|_| self.bridge.computers_enabled())
    }

    /// Where the tabs' hooks write: a Claude tab's status line keeps its
    /// usage there as `<key>.usage` (Python ChatManager.roster_dir).
    pub fn set_hook_dir(&self, dir: Option<PathBuf>) {
        *self.hook_dir.lock().unwrap() = dir;
    }

    /// Keep the usage a tab's transcript showed (a Codex rollout's
    /// rate_limits) under the tab's AI and login (Python note_usage).
    pub fn note_tab_usage(&self, cid: &str, windows: Vec<Value>, ts: f64) {
        let who = {
            let st = self.inner.lock().unwrap();
            st.store.chats.get(cid).and_then(|c| c.meta.get("tab").cloned())
        };
        let Some(tab) = who else { return };
        let cli = tab.get("cli").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).unwrap_or("claude");
        let account = tab.get("account").and_then(|v| v.as_str()).unwrap_or("");
        self.usage.note(cli, account, windows, ts);
    }

    /// The model a tab's transcript named last (Python's mirror_read): the
    /// chat's model label and its tile badge show it.
    pub fn note_tab_model(&self, cid: &str, model: &str) {
        let mut st = self.inner.lock().unwrap();
        let Some(chat) = st.store.chats.get_mut(cid) else { return };
        let Some(tab) = chat.meta.get_mut("tab").and_then(|v| v.as_object_mut()) else { return };
        if tab.get("model").and_then(|v| v.as_str()) == Some(model) {
            return;
        }
        tab.insert("model".into(), json!(model));
        let _ = Self::save_meta(&chat.log.dir, &chat.meta);
        if let Some(r) = st.rt.get_mut(cid) {
            r.live_ver += 1;
        }
        self.cond.notify_all();
    }

    /// Once per chat (and again after another AI starts in the tab), a tab
    /// with no model yet has it read from its transcript's tail (Python's
    /// mirror_poll): a look that reads on from a saved place would miss it.
    pub fn look_for_model(&self, cid: &str, transcript: &str) {
        {
            let mut st = self.inner.lock().unwrap();
            let has_model = st
                .store
                .chats
                .get(cid)
                .and_then(|c| c.meta.get("tab"))
                .and_then(|t| t.get("model"))
                .and_then(|v| v.as_str())
                .is_some_and(|m| !m.is_empty());
            let Some(r) = st.rt.get_mut(cid) else { return };
            if r.model_looked || has_model {
                return;
            }
            r.model_looked = true;
        }
        if let Some(m) = transcript_model(Path::new(transcript), MIRROR_TAIL) {
            self.note_tab_model(cid, &m);
        }
    }

    /// Ask the mirror poller to look at the tabs now, not at its next
    /// round (Python calls mirror_poll at once after a wake or a stop).
    pub fn poll_now(&self) {
        self.poll_soon.store(true, Ordering::Relaxed);
    }

    /// True once after poll_now: the poller's wait ends early.
    pub fn take_poll_now(&self) -> bool {
        self.poll_soon.swap(false, Ordering::Relaxed)
    }

    /// Claude's guess at the next line, while a page shows this chat and
    /// the tab waits for a message (Python's Chat._sync_suggest). Read off
    /// the tab's screen; nothing is typed. "" when no page looks, the tab
    /// is not Claude, or it works, asks or ended.
    pub fn sync_suggest(&self, cid: &str, tid: &str, cli: &str, status: &str) {
        let watched = self.inner.lock().unwrap().rt.get(cid).is_some_and(|r| r.watchers > 0);
        let s = if watched && cli == "claude" && !matches!(status, "working" | "blocked" | "asking" | "exited") {
            let (code, out) = self.bridge.tab_ops("screen_ansi", Some(tid), &json!({}));
            let ansi = if code == 200 { out.get("ansi").and_then(|v| v.as_str()).unwrap_or("") } else { "" };
            screen_suggestion(ansi)
        } else {
            String::new()
        };
        let mut st = self.inner.lock().unwrap();
        if let Some(r) = st.rt.get_mut(cid) {
            if r.suggest != s {
                r.suggest = s;
                r.live_ver += 1;
                self.cond.notify_all();
            }
        }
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
                let mut ai_changed = false;
                if let Some(chat) = st.store.chats.get_mut(&cid) {
                    let prev = |k: &str| chat.meta.get("tab").and_then(|t| t.get(k)).and_then(|v| v.as_str()).map(str::to_string);
                    // another AI runs in the tab now (switched in tabit): the
                    // old one's model goes (Python's mirror_poll)
                    ai_changed = prev("cli").is_some_and(|c| c != cli);
                    let prev_model = if ai_changed { String::new() } else { prev("model").unwrap_or_default() };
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
                if ai_changed {
                    if let Some(r) = st.rt.get_mut(&cid) {
                        r.model_looked = false;
                        r.switch_at = Some((now_epoch() * 100.0).floor() / 100.0);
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
                    let Some(base) = st.store.chats.get(&cid).map(|c| c.log.dir.clone()) else {
                        continue;
                    };
                    let mut retired = PathBuf::from(format!("{}.retired", base.display()));
                    if retired.exists() {
                        retired = PathBuf::from(format!(
                            "{}.retired.{}",
                            base.display(),
                            now_epoch() as u64
                        ));
                    }
                    // a chat whose folder could not be put aside stays: it would
                    // come back as live on the next start anyway
                    if fs::rename(&base, &retired).is_err() {
                        continue;
                    }
                    st.store.chats.remove(&cid);
                    st.rt.remove(&cid);
                    // and it leaves the groups it was in, as in Python
                    for g in st.store.groups.values_mut() {
                        if g.member_ids().iter().any(|m| m == &cid) {
                            Self::leave_group(g, &cid, "was deleted and left the group");
                            g.meta.insert("briefed".into(), json!([]));
                            let _ = Self::save_meta(&g.log.dir, &g.meta);
                        }
                    }
                    changed = true;
                }
            }
        }

        if changed {
            self.cond.notify_all();
        }

        st.tab_keys = tabs
            .iter()
            .filter_map(|t| {
                let tid = t.get("id").and_then(|v| v.as_str())?;
                Some((tid.to_string(), t.get("key").and_then(|v| v.as_str()).unwrap_or("").to_string()))
            })
            .collect();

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
    /// `bg` is the work beside the turn (while working too); `unseen`: the
    /// tab replied, the reply is not seen yet and work still runs.
    pub fn update_mirror_runtime(&self, cid: &str, state: &str, bg: Vec<Value>, unseen: bool, asleep: bool) {
        let mut st = self.inner.lock().unwrap();
        let state_mut = &mut *st;
        // the states the page knows, as Python's mirror_poll maps them: every
        // status but idle shows (done with a new reply, agents still running,
        // the tab gone), and a tab that asks is "waiting for you"
        let mapped = match state {
            "working" => "working",
            "blocked" | "asking" => "waiting",
            "ready" => "ready",
            "background" => "background",
            "exited" => "exited",
            _ => "idle",
        };
        let mut changed = false;
        {
            let rt = state_mut.rt.entry(cid.to_string()).or_insert_with(ChatRuntime::new);
            rt.calm = if matches!(state, "idle" | "ready" | "background" | "exited") {
                rt.calm.saturating_add(1)
            } else {
                0
            };
            let unseen = unseen && mapped == "background";
            if rt.state != mapped || rt.tab_bg != bg || rt.tab_unseen != unseen || rt.asleep != asleep {
                rt.state = mapped.to_string();
                rt.tab_bg = bg;
                rt.tab_unseen = unseen;
                rt.asleep = asleep;
                changed = true;
            }
            if rt.calm >= 2 {
                if let Some(chat) = state_mut.store.chats.get_mut(cid) {
                    let has_queue = chat
                        .meta
                        .get("mirror")
                        .and_then(|m| m.get("queue"))
                        .and_then(|v| v.as_array())
                        .is_some_and(|a| !a.is_empty());
                    if has_queue {
                        if let Some(m) = chat.meta.get_mut("mirror").and_then(|v| v.as_object_mut()) {
                            m.insert("queue".into(), json!([]));
                        }
                        let _ = Self::save_meta(&chat.log.dir, &chat.meta);
                        changed = true;
                    }
                }
                if !rt.sent_queue.is_empty() {
                    rt.sent_queue.clear();
                    changed = true;
                }
            }
            if changed {
                rt.live_ver += 1;
            }
        }
        if changed {
            self.cond.notify_all();
        }
    }

    /// The menu a tab shows now, read off its screen: only while the tab asks,
    /// or says it is ready (some menus come without a question status).
    fn read_menu(&self, tid: &str, cli: &str) -> Option<Menu> {
        let (code, info) = self.bridge.tab_ops("hook", Some(tid), &json!({}));
        let status = info.get("status").and_then(|v| v.as_str()).unwrap_or("");
        if code != 200 || !matches!(status, "blocked" | "asking" | "ready" | "idle") {
            return None;
        }
        self.screen_menu(tid, cli)
    }

    fn screen_lines(&self, tid: &str) -> Vec<String> {
        let (code, scr) = self.bridge.tab_screen(tid, false, 0, None, None);
        if code != 200 {
            return Vec::new();
        }
        let mut lines: Vec<String> = scr
            .get("lines")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().map(|x| x.as_str().unwrap_or("").to_string()).collect())
            .unwrap_or_default();
        // as Python's .rstrip().splitlines()[-40:]: a tall pane's empty rows
        // at the bottom must not push the menu out of the last 40
        while lines.last().is_some_and(|l| l.trim().is_empty()) {
            lines.pop();
        }
        let from = lines.len().saturating_sub(SCREEN_ROWS);
        lines[from..].to_vec()
    }

    fn screen_menu(&self, tid: &str, cli: &str) -> Option<Menu> {
        let lines = self.screen_lines(tid);
        if lines.is_empty() {
            return None;
        }
        screen_prompt(&lines, cli)
    }

    fn screen_open(&self, tid: &str, cli: &str, status: &str) -> bool {
        cli == "claude"
            && matches!(status, "ready" | "idle" | "background")
            && screen_dialog_open(&self.screen_lines(tid))
    }

    /// Press the keys that answer the tab's menu (Python's Chat._answer_tab):
    /// read it again first and between keys, and stop if it has gone, so a
    /// number never lands in the next prompt.
    fn answer_tab(
        &self,
        tid: &str,
        cli: &str,
        held: &Menu,
        allow: bool,
        answers: Option<&Map<String, Value>>,
    ) -> Result<(), TabAnswer> {
        let now = self.read_menu(tid, cli).filter(|m| m.id == held.id).ok_or(TabAnswer::Gone)?;
        let keys = screen_keys(&now, &held.question, allow, answers).map_err(TabAnswer::Other)?;
        for (i, key) in keys.iter().enumerate() {
            if i > 0 {
                thread::sleep(self.answer_step());
                if self.read_menu(tid, cli).is_none_or(|m| m.id != held.id) {
                    return Err(TabAnswer::Gone);
                }
            }
            let (code, out) = self.bridge.tab_act(tid, "key", &json!({ "key": key }));
            if code != 200 {
                let e = out.get("error").and_then(|v| v.as_str()).unwrap_or("the tab did not take the key");
                return Err(TabAnswer::Other(e.to_string()));
            }
        }
        Ok(())
    }

    /// Press the keys that answer Claude's own question form (Python's
    /// transcript branch of Chat._answer_tab). The desk may have answered it
    /// since the last look: it is read again first, and all answers are
    /// checked before the first key, so no number lands in the next prompt.
    fn answer_tab_form(
        &self,
        tid: &str,
        held_id: &str,
        questions: &Value,
        allow: bool,
        answers: Option<&Map<String, Value>>,
    ) -> Result<(), TabAnswer> {
        let (code, info) = self.bridge.tab_ops("hook", Some(tid), &json!({}));
        let status = info.get("status").and_then(|v| v.as_str()).unwrap_or("");
        let path = info.get("transcript").and_then(|v| v.as_str()).unwrap_or("");
        let open = (code == 200 && matches!(status, "blocked" | "asking") && !path.is_empty())
            .then(|| open_question(Path::new(path)))
            .flatten();
        if open.is_none_or(|q| q.id != held_id) {
            return Err(TabAnswer::Gone);
        }
        let keys = transcript_keys(questions, allow, answers).map_err(TabAnswer::Other)?;
        for (i, key) in keys.iter().enumerate() {
            if i > 0 {
                thread::sleep(self.answer_step());
            }
            let (code, out) = self.bridge.tab_act(tid, "key", &json!({ "key": key }));
            if code != 200 {
                let e = out.get("error").and_then(|v| v.as_str()).unwrap_or("the tab did not take the key");
                return Err(TabAnswer::Other(e.to_string()));
            }
        }
        Ok(())
    }

    /// The time between the keys of one answer (tests make it short).
    pub fn set_answer_step(&self, d: Duration) {
        self.answer_step_ms.store(d.as_millis() as u64, Ordering::Relaxed);
    }

    fn answer_step(&self) -> Duration {
        Duration::from_millis(self.answer_step_ms.load(Ordering::Relaxed))
    }

    /// How long a new AI gets to start before its held lines go in (tests).
    pub fn set_handoff_settle(&self, d: Duration) {
        self.handoff_settle_ms.store(d.as_millis() as u64, Ordering::Relaxed);
    }

    /// After Switch AI (or a new Planner tab) the held lines, the handoff
    /// first, wait until the new AI is up; then send_held types them. The
    /// handoff is a held line, so it shows as one and can be taken back
    /// (Python's switch_ai holds it and sets _waking). After WAKE_WAIT the
    /// chat says the AI did not come up; the lines stay.
    pub fn send_handoff_when_up(&self, cid: &str, tid: &str, cli: &str, status: &str) {
        let Some(at) = self.inner.lock().unwrap().rt.get(cid).and_then(|r| r.wait_up) else {
            return;
        };
        let give_up = at.elapsed() > WAKE_WAIT;
        // The GUI says "idle" as soon as the new AI's terminal starts, before
        // the AI is up: give it a moment, and never type while a menu shows
        // (a trust or update question): the Enter would pick in it.
        let up = !give_up
            && at.elapsed() >= Duration::from_millis(self.handoff_settle_ms.load(Ordering::Relaxed))
            && matches!(status, "ready" | "idle")
            && self.screen_menu(tid, cli).is_none();
        if !up && !give_up {
            return;
        }
        let mut st = self.inner.lock().unwrap();
        let Some(r) = st.rt.get_mut(cid) else {
            return;
        };
        r.wait_up = None;
        r.live_ver += 1;
        if up {
            r.switch_at = Some((now_epoch() * 100.0).floor() / 100.0);
        } else if !r.held.is_empty() {
            let mut ev = Map::new();
            ev.insert("t".into(), json!("error"));
            ev.insert("text".into(), json!("The AI did not start again. Your lines wait; send one more to try again."));
            if let Some(chat) = st.store.chats.get_mut(cid) {
                chat.log.emit(ev);
            }
        }
        self.cond.notify_all();
    }

    /// Epoch timestamp of the latest AI switch on this mirrored chat, if any.
    pub fn mirror_switch_at(&self, cid: &str) -> Option<f64> {
        self.inner.lock().unwrap().rt.get(cid).and_then(|r| r.switch_at)
    }

    /// Keep the lines that wait in the chat's file too, so that they outlive
    /// a restart. `going` are those about to be typed, still in front.
    fn keep_held(st: &mut ChatState, cid: &str, going: &[(String, String)]) {
        let waiting = st.rt.get(cid).map(|r| r.held.as_slice()).unwrap_or_default();
        let held = [going, waiting].concat();
        let Some(chat) = st.store.chats.get_mut(cid) else {
            return;
        };
        let now = (!held.is_empty()).then(|| json!(held));
        if chat.meta.get("held") == now.as_ref() {
            return;
        }
        match now {
            Some(v) => chat.meta.insert("held".into(), v),
            None => chat.meta.remove("held"),
        };
        let _ = Self::save_meta(&chat.log.dir, &chat.meta);
    }

    /// Flush lines held because the tab's screen modal was open, the tab was
    /// waking, or a startup/update menu was on screen (Python `Chat._send_held`).
    pub fn send_held(&self, cid: &str, tid: &str, cli: &str, status: &str) {
        let (has_held, waking_at, waiting_handoff) = {
            let mut st = self.inner.lock().unwrap();
            let Some(rt) = st.rt.get_mut(cid) else {
                return;
            };
            if let Some(w) = rt.waking {
                if matches!(status, "ready" | "idle" | "working" | "background") {
                    rt.waking = None;
                } else if rt.held.is_empty() {
                    // a wake with no line waiting (Python's Chat.wake): it
                    // stays waking until up, and has nothing to say if not
                    if w.elapsed() > WAKE_WAIT {
                        rt.waking = None;
                    }
                    return;
                } else if status == "exited" || w.elapsed() > WAKE_WAIT {
                    rt.waking = None;
                    rt.live_ver += 1;
                    let mut ev = Map::new();
                    ev.insert("t".into(), json!("error"));
                    ev.insert(
                        "text".into(),
                        json!("The AI did not start again. Your lines wait; send one more to try again."),
                    );
                    if let Some(chat) = st.store.chats.get_mut(cid) {
                        chat.log.emit(ev);
                    }
                    self.cond.notify_all();
                    return;
                } else {
                    return;
                }
            }
            (
                !rt.held.is_empty(),
                rt.waking.is_some(),
                rt.wait_up.is_some(),
            )
        };
        if !has_held || waking_at || waiting_handoff {
            return;
        }
        if !matches!(status, "ready" | "idle" | "working" | "background") {
            return;
        }
        // tabit started just now, and maybe the AI with it: "idle" comes
        // before it is up
        let settle = Duration::from_millis(self.handoff_settle_ms.load(Ordering::Relaxed));
        if self.inner.lock().unwrap().rt.get(cid).and_then(|r| r.held_from).is_some_and(|at| at.elapsed() < settle) {
            return;
        }
        if self.screen_open(tid, cli, status) {
            return;
        }
        if self.screen_menu(tid, cli).is_some() {
            return;
        }
        let held = {
            let mut st = self.inner.lock().unwrap();
            let Some(rt) = st.rt.get_mut(cid) else {
                return;
            };
            rt.held_from = None;
            std::mem::take(&mut rt.held)
        };
        for (idx, (key, text)) in held.iter().enumerate() {
            let (code, _) = self.bridge.tab_ops("send", Some(tid), &json!({ "text": text }));
            if code != 200 {
                let _ = key;
                let mut st = self.inner.lock().unwrap();
                if let Some(rt) = st.rt.get_mut(cid) {
                    let mut rest: Vec<(String, String)> = held[idx..].to_vec();
                    rest.extend(std::mem::take(&mut rt.held));
                    rt.held = rest;
                    rt.live_ver += 1;
                }
                Self::keep_held(&mut st, cid, &[]);
                self.cond.notify_all();
                return;
            }
            Self::keep_held(&mut self.inner.lock().unwrap(), cid, &held[idx + 1..]);
        }
        if let Some(rt) = self.inner.lock().unwrap().rt.get_mut(cid) {
            rt.live_ver += 1;
        }
        self.cond.notify_all();
    }

    /// While the tab waits on a question, the chat holds it as a card with
    /// the options; the card goes when the tab no longer waits (Python's
    /// Chat._sync_question). The question is Claude's own AskUserQuestion,
    /// read from the transcript (preferred), or a menu on the tab's screen
    /// (a trust or permission question). An open AskUserQuestion that no card
    /// can show, or that was answered from here, makes no screen card either.
    pub fn sync_question(&self, cid: &str, tid: &str, cli: &str, status: &str, transcript: &str) {
        let waiting = matches!(status, "blocked" | "asking");
        let lines_waiting = {
            let st = self.inner.lock().unwrap();
            st.rt.get(cid).is_some_and(|r| {
                r.wait_up.is_some() || !r.held.is_empty() || r.waking.is_some()
            })
        };
        let raw_q = (waiting && cli == "claude" && !transcript.is_empty())
            .then(|| unanswered_ask(Path::new(transcript)))
            .flatten();
        let check_screen = waiting || (lines_waiting && matches!(status, "ready" | "idle"));
        let menu = if check_screen && raw_q.is_none() { self.screen_menu(tid, cli) } else { None };
        // a command prompt: what it is for, read when its card is new, and
        // again once the transcript went on: the next prompt may look the same
        let about = menu.as_ref().filter(|_| cli == "claude").and_then(|m| {
            let p = command_prompt(&m.detail)?;
            let known = self.inner.lock().unwrap().rt.get(cid).and_then(|r| r.pending.get(&m.id).map(|p| (p.look, p.read_at.clone())));
            let (look, was) = known.unwrap_or((LOOKS, None));
            (look > 0 || grown(&was)).then(|| about_prompt(&p, Path::new(transcript), &was))
        });
        let mut st = self.inner.lock().unwrap();
        let Some(rt) = st.rt.get_mut(cid) else {
            return;
        };
        if !waiting && menu.is_none() {
            // a menu has no id of its own: the same one may come again
            rt.tab_answered.retain(|i| !i.starts_with("scr-"));
        }
        let form = raw_q.filter(|q| card_question(q) && !rt.tab_answered.contains(&q.id));
        let menu = menu.filter(|m| !rt.tab_answered.contains(&m.id));
        // the card's rid: "tab-" + the tool id for Claude's form, the menu's id for a menu
        let card_rid = match (&form, &menu) {
            (Some(q), _) => Some(format!("tab-{}", q.id)),
            (None, Some(m)) => Some(m.id.clone()),
            _ => None,
        };
        let asked: Vec<(String, Option<u32>)> = rt
            .pending
            .iter()
            .filter(|(_, p)| p.from_tab())
            .map(|(r, p)| (r.clone(), p.left))
            .collect();
        let mut events = Vec::new();
        for (rid, left) in asked {
            if card_rid.as_deref() == Some(rid.as_str()) {
                continue;
            }
            rt.pending.remove(&rid);
            // Claude Code blocks what nobody answers in time: not an answer
            let why = if left.is_some_and(|l| l <= BLOCK_NEAR) { "time ran out" } else { "answered in the tab" };
            let mut ev = Map::new();
            ev.insert("t".into(), json!("answered"));
            ev.insert("rid".into(), json!(rid));
            ev.insert("allow".into(), json!(false));
            ev.insert("why".into(), json!(why));
            events.push(ev);
        }
        if let Some(q) = form {
            let rid = format!("tab-{}", q.id);
            if !rt.pending.contains_key(&rid) {
                let first = q.questions[0].get("question").and_then(|v| v.as_str()).unwrap_or("");
                let mut ev = Map::new();
                ev.insert("t".into(), json!("ask"));
                ev.insert("rid".into(), json!(rid));
                ev.insert("tool".into(), json!("AskUserQuestion"));
                ev.insert("id".into(), json!(q.id));
                ev.insert("summary".into(), json!(first.chars().take(200).collect::<String>()));
                ev.insert("questions".into(), q.questions.clone());
                ev.insert("detail".into(), json!(""));
                ev.insert("can_remember".into(), json!(false));
                rt.pending.insert(
                    rid,
                    PendingAsk {
                        ev: Value::Object(ev.clone()),
                        input: json!({ "questions": q.questions }),
                        tab_q: true,
                        ..PendingAsk::default()
                    },
                );
                events.push(ev);
            }
        } else if let Some(c) = menu {
            if let Some(p) = rt.pending.get_mut(&c.id) {
                p.left = block_left(&c.detail);
                p.look = p.look.saturating_sub(1);
                p.tx = transcript.to_string();
                if let Some((a, at)) = about {
                    if at.is_some() {
                        p.look = 0;
                    } else if p.read_at.is_some() {
                        p.look = LOOKS;
                    }
                    p.read_at = at;
                    if p.ev["about"] != a {
                        p.ev["about"] = a;
                        p.ev["left"] = json!(p.left);
                        events.extend(p.ev.as_object().cloned());      // the card, drawn again
                    }
                }
            } else {
                let q: String = c.question.chars().take(200).collect();
                let options: Vec<Value> = c.options.iter().map(|o| json!({ "label": o, "description": "" })).collect();
                let questions = json!([{ "question": c.question, "header": "", "multiSelect": false, "options": options }]);
                let mut ev = Map::new();
                ev.insert("t".into(), json!("ask"));
                ev.insert("rid".into(), json!(c.id));
                ev.insert("tool".into(), json!("AskUserQuestion"));
                ev.insert("id".into(), json!(c.id));
                ev.insert("summary".into(), json!(q));
                ev.insert("questions".into(), questions.clone());
                ev.insert("detail".into(), json!(c.detail));
                ev.insert("can_remember".into(), json!(false));
                let look = if about.as_ref().is_some_and(|(_, at)| at.is_none()) { LOOKS } else { 0 };
                let mut read_at = None;
                if let Some((a, at)) = about {
                    read_at = at;
                    ev.insert("about".into(), a);
                    ev.insert("left".into(), json!(block_left(&c.detail)));
                }
                rt.pending.insert(
                    c.id.clone(),
                    PendingAsk {
                        ev: Value::Object(ev.clone()),
                        input: json!({ "questions": questions }),
                        suggest: Value::Null,
                        left: block_left(&c.detail),
                        look,
                        read_at,
                        tx: transcript.to_string(),
                        screen: Some(c),
                        tab_q: false,
                        local: false,
                    },
                );
                events.push(ev);
            }
        }
        if events.is_empty() {
            return;
        }
        rt.live_ver += 1;
        if let Some(chat) = st.store.chats.get_mut(cid) {
            for ev in events {
                chat.log.emit(ev);
            }
        }
        self.cond.notify_all();
    }

    /// Get persisted mirror `(path, offset, seen, queue)` cursor for incremental JSONL tailing.
    pub fn mirror_cursor(&self, cid: &str) -> Option<(String, u64, HashMap<String, u64>, Vec<String>)> {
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
        let queue = mirror
            .and_then(|m| m.get("queue"))
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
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
        Some((path, offset, seen, queue))
    }

    /// Persist mirror cursor + emit newly translated transcript events atomically.
    /// `read_from` is the cursor (path, offset) the batch was read from: a
    /// batch whose cursor moved on meanwhile (another poller, e.g. after
    /// Remote off and on) is dropped, so no line shows twice.
    #[allow(clippy::too_many_arguments)]
    pub fn commit_mirror_batch(
        self: &Arc<Self>,
        cid: &str,
        read_from: (&str, u64),
        real_path: &str,
        new_offset: u64,
        seen: HashMap<String, u64>,
        notice: Option<&str>,
        events: Vec<Value>,
        new_queue: Vec<String>,
    ) {
        let mut st = self.inner.lock().unwrap();
        let mut clear_handoff = false;
        // what the tab says, in order: (kind, text, answers a group?). A
        // group shows it when it answers that group; an @name: line goes on.
        let mut said: Vec<(String, String, bool)> = Vec::new();
        // the names a group's line starts with: "user" and every member of
        // every group this tab is in (Python's Group._ours)
        let mut group_names: HashSet<String> = HashSet::from(["user".to_string()]);
        for g in st.store.groups.values() {
            if g.member_ids().iter().any(|m| m == cid) {
                if let Some(a) = g.meta.get("alias").and_then(|v| v.as_object()) {
                    group_names.extend(a.values().filter_map(|v| v.as_str().map(str::to_string)));
                }
            }
        }
        {
            let state = &mut *st;
            let Some(chat) = state.store.chats.get_mut(cid) else {
                return;
            };
            let mirror = chat.meta.get("mirror");
            let now_path = mirror.and_then(|m| m.get("path")).and_then(|v| v.as_str()).unwrap_or("");
            let now_off = mirror.and_then(|m| m.get("offset")).and_then(|v| v.as_u64()).unwrap_or(0);
            if (now_path, now_off) != read_from {
                return;
            }
            let prev_queue: Vec<String> = mirror
                .and_then(|m| m.get("queue"))
                .and_then(|v| v.as_array())
                .map(|arr| arr.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            let queue_changed = prev_queue != new_queue;
            chat.meta.insert(
                "mirror".into(),
                json!({ "path": real_path, "offset": new_offset, "queue": new_queue }),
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
            // whose turn it is: the group's or the tab's own (Python's
            // Group._ours), looked back on once, then kept up line by line
            let mut group_turn = state
                .rt
                .get(cid)
                .and_then(|r| r.group_turn)
                .unwrap_or_else(|| answers_group(&chat.log.events, &group_names));
            let mut user_norms: Vec<String> = Vec::new();
            for ev in events {
                if let Some(mut m) = ev.as_object().cloned() {
                    let is_user = m.get("t").and_then(|v| v.as_str()) == Some("user");
                    let is_replay = m.get("replay").and_then(|v| v.as_bool()) == Some(true);
                    if is_user && !is_replay {
                        let txt = m.get("text").and_then(|v| v.as_str()).unwrap_or("");
                        if !txt.trim_start().starts_with("[from @") {
                            clear_handoff = true;
                        }
                        let norm = norm_ws(txt);
                        if !norm.is_empty() {
                            user_norms.push(norm);
                        }
                    }
                    if !is_replay {
                        m.remove("replay");
                    }
                    // a first look's past, a progress note or a line that did
                    // not go is no news (Python's Group._on_member)
                    let kind = m.get("t").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    let quiet = is_replay
                        || m.get("note").and_then(|v| v.as_bool()) == Some(true)
                        || m.get("unsent").and_then(|v| v.as_bool()) == Some(true);
                    let text = m.get("text").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    if kind == "user" && m.get("to").is_none_or(Value::is_null) {
                        // a line typed at the desk mid-turn ("queued") leaves the
                        // turn as it was; a group's line read mid-turn makes the
                        // rest of the turn the group's
                        let mine = from_group(&text, &group_names);
                        if mine || m.get("queued").and_then(|v| v.as_bool()) != Some(true) {
                            group_turn = mine;
                        }
                    }
                    chat.log.emit(m);
                    if !quiet && matches!(kind.as_str(), "text" | "error") {
                        said.push((kind, text, group_turn));
                    }
                }
            }
            let mirror_q_norms: HashSet<String> = new_queue.iter().map(|s| norm_typed(s)).collect();
            let mirror_q_keys: HashSet<String> = new_queue.iter().map(|s| queue_key(s)).collect();
            let rt = state.rt.entry(cid.to_string()).or_insert_with(ChatRuntime::new);
            rt.group_turn = Some(group_turn);
            let mut sent_changed = false;
            if !rt.sent_queue.is_empty() && (!mirror_q_norms.is_empty() || !user_norms.is_empty()) {
                let before = rt.sent_queue.len();
                rt.sent_queue.retain(|(k, t)| {
                    !mirror_q_keys.contains(k) && !mirror_q_norms.contains(&norm_typed(t))
                });
                for un in &user_norms {
                    if let Some(pos) = rt.sent_queue.iter().position(|(_, t)| norm_typed(t) == *un) {
                        rt.sent_queue.remove(pos);
                    }
                }
                sent_changed = rt.sent_queue.len() != before;
            }
            if queue_changed || sent_changed {
                rt.live_ver += 1;
            }
        }
        if clear_handoff {
            st.tab_hops.remove(cid);
            if let Some(rt) = st.rt.get_mut(cid) {
                rt.pending_handoff = None;
            }
        }
        let my_groups: Vec<String> = st
            .store
            .groups
            .values()
            .filter(|g| g.member_ids().iter().any(|m| m == cid))
            .map(|g| g.id.clone())
            .collect();
        self.cond.notify_all();
        drop(st);
        for (kind, text, ours) in said {
            if ours {
                for gid in &my_groups {
                    self.group_hears(gid, cid, &kind, &text);
                }
            }
            if kind == "text" {
                self.tab_talk(cid, &text, ours);
            }
        }
    }

    /// A member said something that answers the group: it shows there as
    /// "say" (or "error") with the member's name, and its `@name:` lines go
    /// to those members (Python's Group._on_member and _pass_on). The group
    /// events go in under the lock; the messages after it, since sending
    /// takes the lock again.
    fn group_hears(self: &Arc<Self>, gid: &str, cid: &str, kind: &str, text: &str) {
        let deliveries = {
            let mut st = self.inner.lock().unwrap();
            let Some(g) = st.store.groups.get_mut(gid) else {
                return;
            };
            if !g.member_ids().iter().any(|m| m == cid) {
                return;
            }
            let name = g.alias_of(cid);
            let shown = if kind == "text" { "say" } else { "error" };
            g.log.emit(Self::event(shown, json!({ "chat": cid, "name": name, "text": text })));
            let mut out = Vec::new();
            if kind == "text" {
                for o in g.route_mentions(cid, text) {
                    match o {
                        RouteOutcome::PausedNotice => {
                            g.log.emit(Self::event("notice", json!({ "text": paused_notice() })));
                        }
                        RouteOutcome::Deliver { target_id, to, body } => {
                            g.log.emit(Self::event("relay", json!({ "from": name, "to": to })));
                            out.push((target_id, body));
                        }
                    }
                }
                let _ = Self::save_meta(&g.log.dir, &g.meta);
            }
            self.cond.notify_all();
            (name, out)
        };
        let (sender, out) = deliveries;
        for (target, body) in out {
            self.group_deliver(gid, &target, &sender, &body);
        }
    }

    /// An event of kind `t` with the fields of `fields`.
    fn event(t: &str, fields: Value) -> Map<String, Value> {
        let mut ev = fields.as_object().cloned().unwrap_or_default();
        ev.insert("t".into(), json!(t));
        ev
    }

    /// Hand a member a group's message as "[sender]: text"; one that has not
    /// heard the group yet gets the BRIEF first (Python's Group._deliver). A
    /// tab gets it typed in, and its answer comes back from its transcript;
    /// a chat of its own answers the group (its owner) when it gets to it.
    /// A member counts as briefed once its brief went in.
    fn group_deliver(self: &Arc<Self>, gid: &str, cid: &str, sender: &str, text: &str) {
        let (msg, briefed, mirrored, alias) = {
            let st = self.inner.lock().unwrap();
            let Some(g) = st.store.groups.get(gid) else {
                return;
            };
            let alias = g.alias_of(cid);
            let mirrored = st.store.chats.get(cid).is_some_and(|c| c.mirrored());
            let briefed = g
                .meta
                .get("briefed")
                .and_then(|v| v.as_array())
                .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(cid)));
            let line = format!("[{sender}]: {text}");
            let msg = if briefed {
                line
            } else {
                let title = g.meta.get("title").and_then(|v| v.as_str()).unwrap_or("Group");
                let names: Vec<String> = g
                    .member_ids()
                    .iter()
                    .filter(|m| st.store.chats.contains_key(*m))
                    .map(|m| g.alias_of(m))
                    .collect();
                format!("{}\n\n{line}", brief(title, &names, &alias))
            };
            (msg, briefed, mirrored, alias)
        };
        let msg = if mirrored { cut(&msg, TAB_TEXT - 16) } else { msg };
        let (code, out) = self.send_chat_from(cid, &json!({ "text": msg }), Some(gid));
        let mut st = self.inner.lock().unwrap();
        let Some(g) = st.store.groups.get_mut(gid) else {
            return;
        };
        if code == 200 {
            if !briefed {
                if let Some(arr) = g.meta.entry("briefed").or_insert_with(|| json!([])).as_array_mut() {
                    arr.push(json!(cid));
                }
                let _ = Self::save_meta(&g.log.dir, &g.meta);
            }
        } else {
            let why = out.get("error").and_then(|v| v.as_str()).map(str::to_string).unwrap_or_else(|| code.to_string());
            g.log.emit(Self::event(
                "error",
                json!({ "chat": cid, "name": alias, "text": format!("could not reach it: {why}") }),
            ));
        }
        self.cond.notify_all();
    }

    /// A tab's reply with a line that starts with @name: is typed into that
    /// tab, marked [from @me] (Python's ChatManager._tab_talk). A name the
    /// tab's group gave is that member, even when a tab elsewhere has the
    /// same name; while the tab answers its group (`answers_group`), the
    /// group passes such a name on, so it is not sent twice. After
    /// TAB_MAX_HOPS such messages without the user, it pauses.
    fn tab_talk(self: &Arc<Self>, cid: &str, text: &str, answers_group: bool) {
        let far = self.computers();
        let pcs = far.as_ref().map(|f| f.ids()).unwrap_or_default();
        let called = mentions_on(text, &pcs);
        if called.is_empty() {
            return;
        }
        // (group aliases -> member id) of each group this tab is in, and which chats are tabs
        let (names, mine, tabs) = {
            let st = self.inner.lock().unwrap();
            let mine: Vec<HashMap<String, String>> = st
                .store
                .groups
                .values()
                .filter(|g| g.member_ids().iter().any(|m| m == cid))
                .map(|g| {
                    g.member_ids()
                        .into_iter()
                        .filter(|m| st.store.chats.contains_key(m))
                        .map(|m| (g.alias_of(&m), m))
                        .collect()
                })
                .collect();
            let tabs: HashSet<String> = st.store.chats.values().filter(|c| c.mirrored()).map(|c| c.id.clone()).collect();
            (Self::tab_names_locked(&st), mine, tabs)
        };
        let Some(me) = names.iter().find(|(_, c)| c.as_str() == cid).map(|(n, _)| n.clone()) else {
            return;
        };
        for name in &called {
            let ours: Vec<&HashMap<String, String>> = mine.iter().filter(|a| a.contains_key(name)).collect();
            if !ours.is_empty() && answers_group {
                continue; // answering the group: the group passes it on
            }
            // "pc/name": a tab on another computer
            let there = name.split_once('/').zip(far.clone());
            let member = ours.iter().find_map(|a| a.get(name).cloned());
            let target = if there.is_some() { Some(name.clone()) } else { member.or_else(|| names.get(name).cloned()) };
            let Some(target) = target else {
                continue;
            };
            if target == cid {
                continue;
            }
            if there.is_none() && !tabs.contains(&target) {
                self.emit_chat(cid, Self::event("error", json!({ "text": format!(
                    "could not reach @{name}: it is not a tab, so only its group reaches it") })));
                continue;
            }
            let hops = {
                let mut st = self.inner.lock().unwrap();
                let (prev, at) = st.tab_hops.get(cid).copied().unwrap_or((0, Instant::now()));
                let prev = if at.elapsed() > TAB_HOP_DECAY { 0 } else { prev };
                if prev < TAB_MAX_HOPS && there.is_none() {
                    st.tab_hops.insert(target.clone(), (prev + 1, Instant::now()));
                }
                prev + 1
            };
            if hops > TAB_MAX_HOPS {
                self.emit_chat(cid, Self::event("notice", json!({ "text": format!(
                    "Paused: tabs passed {TAB_MAX_HOPS} messages among themselves. Say something to go on.") })));
                break;
            }
            let body = if called.len() > 1 { mention_body_on(text, name, &pcs) } else { text.to_string() };
            if let Some(((pc, tab), far)) = there {
                // over the network: not while other tabs' words wait for this
                let (me2, cid, me) = (Arc::clone(self), cid.to_string(), me.clone());
                let (pc, tab, body) = (pc.to_string(), tab.to_string(), cut(&body, TAB_TEXT - 100));
                thread::spawn(move || {
                    let ev = match far.tell(&pc, &tab, &me, &body, hops) {
                        Ok(()) => Self::event("relay", json!({ "from": me, "to": format!("{pc}/{tab}") })),
                        Err(why) => Self::event("error", json!({ "text": format!("could not reach @{pc}/{tab}: {why}") })),
                    };
                    me2.emit_chat(&cid, ev);
                });
                continue;
            }
            let msg = cut(&format!("[from @{me}]: {body}"), TAB_TEXT - 16);
            let (code, out) = self.send_chat(&target, &json!({ "text": msg }));
            if code == 200 {
                self.emit_chat(cid, Self::event("relay", json!({ "from": me, "to": name })));
            } else {
                let why = out.get("error").and_then(|v| v.as_str()).map(str::to_string).unwrap_or_else(|| code.to_string());
                self.emit_chat(cid, Self::event("error", json!({ "text": format!("could not reach @{name}: {why}") })));
            }
        }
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

        if parts == ["account-colors"] {
            return match method {
                "GET" => (
                    200,
                    json!({ "account_colors": self.account_colors.lock().unwrap().clone() }),
                ),
                "POST" => self.set_account_color(body),
                _ => (405, json!({ "error": "GET or POST" })),
            };
        }

        if parts.first() == Some(&"nearby") {
            // Nearby (send to a tabit on this LAN) is not ported yet: say it is
            // off, so the page stops asking and shows nothing
            return if method == "GET" {
                (200, json!({ "on": false, "offers": [], "peers": [] }))
            } else {
                (400, json!({ "error": "Nearby is not in this version of tabit yet" }))
            };
        }

        let cid = parts[0];
        let op = parts.get(1).copied().unwrap_or("");

        if method == "GET" && op == "bg" {
            return self.bg_tasks(cid);
        }
        if method == "GET" && op == "commands" {
            return self.chat_commands(cid);
        }
        if method == "GET" {
            let st = self.inner.lock().unwrap();
            let Some(chat) = st.store.chats.get(cid) else {
                return (404, json!({ "error": "no such chat" }));
            };
            return match op {
                "" => (200, Self::chat_view_locked(chat, st.rt.get(cid))),
                "library" => (200, chat.library()),
                _ => (404, json!({ "error": "not found" })),
            };
        }

        if method != "POST" {
            return (405, json!({ "error": "POST" }));
        }

        if parts.len() == 4 && op == "tabs" && parts[3] == "send" {
            return self.tab_send(cid, parts[2], body);
        }

        match op {
            "send" => match self.send_to_tabs(cid, body) {
                Some(out) => out,
                None => self.send_chat(cid, body),
            },
            "stop" => self.stop_chat(cid),
            "switch" => self.switch_ai(cid, &text_field(body, "cli")),
            "wake" => self.wake_chat(cid),
            "bg-stop" => self.stop_bg_task(cid, text_field(body, "task_id").trim()),
            "unqueue" => self.unqueue_chat(cid, &text_field(body, "key")),
            "answer" => self.answer_chat(cid, body),
            "reload" => self.reload_chat(cid),
            "edit" => self.edit_chat(cid, body),
            "delete" => self.delete_chat(cid),
            _ => (404, json!({ "error": "not found" })),
        }
    }

    /// What typing / in the chat lists (Python's Chat.commands): the AI's
    /// built-in commands and the skills its tab was given, read from the
    /// tab's transcript. A skill runs as /name (Claude) or $name (Codex).
    fn chat_commands(&self, cid: &str) -> (u16, Value) {
        let (mirrored, cli, mut path, tid) = {
            let st = self.inner.lock().unwrap();
            let Some(chat) = st.store.chats.get(cid) else {
                return (404, json!({ "error": "no such chat" }));
            };
            let tab = chat.meta.get("tab");
            let text = |v: Option<&Value>| v.and_then(|v| v.as_str()).unwrap_or("").to_string();
            let cli = text(tab.and_then(|t| t.get("cli")));
            (
                chat.mirrored(),
                if cli.is_empty() { "claude".to_string() } else { cli },
                text(chat.meta.get("mirror").and_then(|m| m.get("path"))),
                text(tab.and_then(|t| t.get("id"))),
            )
        };
        let mut out = builtins_for_cli(mirrored, &cli);
        if !mirrored || !matches!(cli.as_str(), "claude" | "codex") {
            return (200, out); // Grok: its own commands are not read yet
        }
        if path.is_empty() && !tid.is_empty() {
            // a new tab: its file may not be there yet
            let (_, info) = self.bridge.tab_ops("hook", Some(&tid), &json!({}));
            path = info.get("transcript").and_then(|v| v.as_str()).unwrap_or("").to_string();
        }
        let stamp = (!path.is_empty())
            .then(|| (path.clone(), fs::metadata(&path).map(|m| m.len() as i64).unwrap_or(-1)));
        let cached = {
            let st = self.inner.lock().unwrap();
            st.rt.get(cid).filter(|r| stamp.is_some() && r.skills_at == stamp).map(|r| r.skills.clone())
        };
        let skills = match cached {
            Some(s) => s,
            None => {
                let mut found = if stamp.is_some() { transcript_skills(Path::new(&path), &cli) } else { Vec::new() };
                if stamp.is_some() && found.is_empty() && cli == "claude" {
                    // Claude lists its skills with the first prompt: until
                    // then, the last conversation in the same project folder has them
                    for other in newest_siblings(Path::new(&path), 8) {
                        found = transcript_skills(&other, &cli);
                        if !found.is_empty() {
                            break;
                        }
                    }
                }
                if let Some(r) = self.inner.lock().unwrap().rt.get_mut(cid) {
                    r.skills_at = stamp;
                    r.skills = found.clone();
                }
                found
            }
        };
        out["skills"] = json!(skills);
        (200, out)
    }

    /// POST /api/chats/<id>/tabs/<tab>/send {"text"} (Python's tab_send):
    /// type into an AI tab, but only after the user says yes on this chat's
    /// page. `tabit-tabs send` waits on this; a no or no answer in ASK_WAIT
    /// gives 403 {"error": "The user said no."}, a yes the send op's answer.
    fn tab_send(&self, cid: &str, tab_id: &str, body: &Value) -> (u16, Value) {
        if !self.exists(false, cid) {
            return (404, json!({ "error": "no such chat" }));
        }
        // typing would be refused after the yes anyway: do not ask for nothing
        if !self.bridge.send_enabled() {
            return (403, json!({ "error": "typing from the phone is off (Settings > Remote)" }));
        }
        let text = match body.get("text").and_then(|v| v.as_str()) {
            Some(t) if !t.trim().is_empty() && t.chars().count() <= 8000 => t.to_string(),
            _ => return (400, json!({ "error": "text must be 1..8000 characters" })),
        };
        let (title, status) = match self.ai_tab_info(tab_id) {
            Ok(info) => info,
            Err(e) => return (409, json!({ "error": e })),
        };
        let shown = if title.is_empty() { tab_id.to_string() } else { title };
        if !self.ask_local(
            cid,
            "Send to tab",
            &format!("Type into the tab \u{201c}{shown}\u{201d}"),
            &format!("Tab: {shown} ({status})\n\n{text}"),
        ) {
            return (403, json!({ "error": "The user said no." }));
        }
        // as Python's tab hook with text: the tab is looked at again, it may
        // have started work or asked something while the card was up
        let (code, info) = self.bridge.tab_ops("hook", Some(tab_id), &json!({}));
        if code != 200 {
            let e = info.get("error").and_then(|v| v.as_str()).unwrap_or("that is not an AI tab");
            return (409, json!({ "error": e }));
        }
        if info.get("waking").and_then(|v| v.as_bool()) == Some(true) {
            return (409, json!({ "error": "that tab is waking up: wait a moment" }));
        }
        match info.get("status").and_then(|v| v.as_str()).unwrap_or("") {
            "blocked" | "asking" => return (409, json!({ "error": "that tab is asking something: answer it in the tab" })),
            "working" => return (409, json!({ "error": "that tab is busy: wait for it" })),
            _ => {}
        }
        self.bridge.tab_ops("send", Some(tab_id), &json!({ "text": text }))
    }

    /// (title, status) of an AI tab, or why it is not one (Python's tab hook
    /// info: a shell tab is "not an AI tab", so nothing types into it).
    fn ai_tab_info(&self, tab_id: &str) -> Result<(String, String), String> {
        let (code, list) = self.bridge.tab_ops("list_ai", None, &json!({}));
        if code != 200 {
            return Err(list.get("error").and_then(|v| v.as_str()).unwrap_or("tabit busy").to_string());
        }
        let is_ai = list
            .get("tabs")
            .and_then(|v| v.as_array())
            .is_some_and(|a| a.iter().any(|t| t.get("id").and_then(|v| v.as_str()) == Some(tab_id)));
        if !is_ai {
            return Err("that is not an AI tab".to_string());
        }
        let (code, info) = self.bridge.tab_ops("hook", Some(tab_id), &json!({}));
        if code != 200 || info.get("error").is_some() {
            return Err(info.get("error").and_then(|v| v.as_str()).unwrap_or("that is not an AI tab").to_string());
        }
        let text = |k: &str| info.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        let status = text("status");
        Ok((text("title"), if status.is_empty() { "unknown".to_string() } else { status }))
    }

    /// Ask the user for a tool of ours and wait (Python's Chat.ask_local):
    /// a card on the chat's page; true only on a yes. No answer in ASK_WAIT,
    /// the chat gone, or its Claude stopped: no.
    fn ask_local(&self, cid: &str, tool: &str, summary: &str, detail: &str) -> bool {
        let rid = new_hex_id("local-", 12);
        let mut ev = Map::new();
        ev.insert("t".into(), json!("ask"));
        ev.insert("rid".into(), json!(rid));
        ev.insert("tool".into(), json!(tool));
        ev.insert("id".into(), json!(""));
        ev.insert("summary".into(), json!(summary));
        ev.insert("detail".into(), json!(cut(detail, KEEP_TEXT)));
        ev.insert("can_remember".into(), json!(false));
        let mut st = self.inner.lock().unwrap();
        let Some(rt) = st.rt.get_mut(cid) else {
            return false;
        };
        rt.pending.insert(
            rid.clone(),
            PendingAsk { ev: Value::Object(ev.clone()), local: true, ..PendingAsk::default() },
        );
        rt.live_ver += 1;
        if let Some(chat) = st.store.chats.get_mut(cid) {
            chat.log.emit(ev);
        }
        self.cond.notify_all();
        let end = Instant::now() + Duration::from_millis(self.ask_wait_ms.load(Ordering::Relaxed));
        loop {
            let Some(rt) = st.rt.get_mut(cid) else {
                return false; // the chat was deleted
            };
            if let Some(allow) = rt.local_answers.remove(&rid) {
                return allow;
            }
            if !rt.pending.contains_key(&rid) {
                return false; // taken away: its Claude stopped
            }
            let now = Instant::now();
            if now >= end {
                rt.pending.remove(&rid);
                rt.live_ver += 1;
                let mut gone = Map::new();
                gone.insert("t".into(), json!("answered"));
                gone.insert("rid".into(), json!(rid));
                gone.insert("allow".into(), json!(false));
                gone.insert("why".into(), json!("no answer"));
                if let Some(chat) = st.store.chats.get_mut(cid) {
                    chat.log.emit(gone);
                }
                self.cond.notify_all();
                return false;
            }
            st = self.cond.wait_timeout(st, (end - now).min(Duration::from_secs(1))).unwrap().0;
        }
    }

    /// How long a question from a tool of ours waits for the user (tests).
    /// How long after Ctrl+C a Grok tab is looked at again (tests).
    pub fn set_grok_look(&self, d: Duration) {
        self.grok_look_ms.store(d.as_millis() as u64, Ordering::Relaxed);
    }

    pub fn set_ask_wait(&self, d: Duration) {
        self.ask_wait_ms.store(d.as_millis() as u64, Ordering::Relaxed);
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
        // a page shows this chat while its stream is open: the mirror reads
        // Claude's guess at the next line only then (Python's watchers)
        struct Watch<'a>(&'a Mutex<ChatState>, &'a str);
        impl Drop for Watch<'_> {
            fn drop(&mut self) {
                if let Some(r) = self.0.lock().unwrap_or_else(|e| e.into_inner()).rt.get_mut(self.1) {
                    r.watchers = r.watchers.saturating_sub(1);
                }
            }
        }
        let _watch = (!is_group).then(|| {
            if let Some(r) = self.inner.lock().unwrap().rt.get_mut(id) {
                r.watchers += 1;
            }
            Watch(&self.inner, id)
        });

        while !stop.load(Ordering::Relaxed) && !kicked.load(Ordering::Relaxed) {
            let payload = {
                let mut st = self.inner.lock().unwrap();
                if !first {
                    let cur = if is_group {
                        st.store.groups.get(id).map(|g| (g.log.seq, Self::group_ver_locked(&st, g)))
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
                    let gv = Self::group_ver_locked(&st, g);
                    let changed = g.log.seq > sent || Some(gv) != seen_ver;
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
                        seen_ver = Some(gv);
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
            // one at a time: two quick comments must not make two Planner tabs
            let _start = self.plan_start_lock.lock().unwrap_or_else(|e| e.into_inner());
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
            let cid = made["chat"]["id"].as_str().unwrap_or("").to_string();
            // the note first: it waits for the new tab's Claude, and settings
            // then finds the manager told
            let mut note = json!({});
            self.planner_intro(&cid, &mut note, true);
            let (code, mut out) = self.handle_planner_api("POST", &["settings"], &json!({ "chat": cid }));
            if code == 200 {
                out["sent"] = note["sent"].clone();
                if let Some(e) = note.get("error") {
                    out["error"] = e.clone();
                }
            }
            return (code, out);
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
            let mut out = look();
            // a new manager gets the note, until it went (Python's planner_api)
            if !cid.is_empty() && introduced != cid {
                self.planner_intro(&cid, &mut out, false);
            }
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
        // structural UI edits (add/toggle/edit/delete, the sub-item ops
        // subadd/subtoggle/subedit/subdelete, and noteedit/notedelete on a
        // comment already there) modify planner.md directly without waking
        // any AI; only new comments wake manager / assigned tabs.
        // An item comment inlines the item's capped `block`; a sub-item
        // comment (subcomment) inlines only the card's title line, that
        // sub-item's line and its comments, not the whole card.
        if op == "comment" || op == "subcomment" {
            let sub = if op == "subcomment" { body.get("sub").and_then(|v| v.as_u64()).map(|n| n as usize) } else { None };
            self.planner_tell_comment(&mut out, &who_name, body, sub, &old, &new);
        }
        (200, out)
    }

    /// Tell a new Planner manager its job (Python's planner_intro). A tab
    /// made just now gets it once its Claude is up (as a held handoff);
    /// another chat gets it at once. `out` says whether it went.
    fn planner_intro(self: &Arc<Self>, cid: &str, out: &mut Value, fresh: bool) {
        let path = self.bridge.planner_file();
        let text = format!(
            "You now keep my planner: my own to-dos and dates, in the file {} . \
Read it now; its first lines say the format, and the Planner page in \
Tabit Chat shows it. When I tell you about a to-do or a date, add or \
change its line there. When I ask what is coming up, read the file \
and tell me. Your job is to keep it and report from it: do not do \
the to-dos yourself, and do not send them to other tabs. Reply OK \
when you have read it.",
            path.display()
        );
        let held = fresh && {
            let mut st = self.inner.lock().unwrap();
            let mirrored = st.store.chats.get(cid).is_some_and(|c| c.mirrored());
            match st.rt.get_mut(cid) {
                Some(r) if mirrored => {
                    // a held line, as Python's (the new chat is _waking)
                    r.held.push((format!("held-{}", new_hex_id("", 8)), text.clone()));
                    r.wait_up = Some(Instant::now());
                    r.live_ver += 1;
                    Self::keep_held(&mut st, cid, &[]);
                    true
                }
                _ => false,
            }
        };
        let (code, res) = if held { (200, json!({ "ok": true, "held": true })) } else { self.send_chat(cid, &json!({ "text": text })) };
        out["sent"] = json!(code == 200);
        if code == 200 {
            let _guard = self.planner_io_lock.lock().unwrap();
            let mut conf = self.plan_conf();
            conf.insert("intro".into(), json!(cid));
            let _ = Self::save_json_file(&self.bridge.planner_conf(), &Value::Object(conf));
        } else {
            out["error"] = res.get("error").cloned().unwrap_or_else(|| json!(code.to_string()));
        }
    }

    fn planner_tell_comment(
        self: &Arc<Self>,
        out: &mut Value,
        who: &str,
        body: &Value,
        sub: Option<usize>,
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
        let comment = planner_note(&text_field(body, "text"));
        if comment.is_empty() {
            return;
        }
        let card_now = now.as_ref().unwrap_or(w);
        let (card, news) = match sub {
            // a sub-item comment: the card's title line, the sub-item's line
            // and its comments only (its line index is the same before and after)
            Some(s) => {
                let Some(sub) = card_now.subs.iter().find(|x| x.i == s) else {
                    return;
                };
                let lines: Vec<&str> = new.lines().collect();
                let mut part = vec![card_now.line.as_str(), lines[s]];
                part.extend(
                    lines[s + 1..]
                        .iter()
                        .take_while(|l| l.starts_with("    "))
                        .filter(|l| l.trim_start().starts_with('>')),
                );
                (
                    part.join("\n"),
                    format!(r#"{who} commented on sub-item "{}" of "{}": {comment}"#, sub.text, w.text),
                )
            }
            None => (
                card_now.block.clone(),
                format!(r#"{who} commented on "{}": {comment}"#, w.text),
            ),
        };
        let snippet: String = card.chars().take(PLANNER_NOTE_BUDGET).collect();
        let snippet_part = if snippet.is_empty() {
            String::new()
        } else {
            format!("\n\n{snippet}")
        };
        let path_str = self.bridge.planner_file().to_string_lossy().into_owned();

        let mut bad: Vec<String> = Vec::new();
        // the manager's tab was closed: the Planner gets its chat back
        // (Python's _plan_tell). Only on a comment the user wrote.
        if out.get("manager").and_then(|m| m.get("gone")).and_then(|v| v.as_bool()) == Some(true) {
            let (code, made) = self.handle_planner_api("POST", &["start"], &json!({}));
            match made.get("manager").filter(|m| code == 200 && !m.is_null()) {
                Some(m) => out["manager"] = m.clone(),
                None => {
                    let why = made.get("error").and_then(|v| v.as_str()).map(str::to_string).unwrap_or_else(|| code.to_string());
                    bad.push(format!("the Planner chat could not start again: {why}"));
                }
            }
        }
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
            let (code, res) = self.send_chat(&cid, &json!({ "text": msg }));
            let title = {
                let st = self.inner.lock().unwrap();
                st.store
                    .chats
                    .get(&cid)
                    .and_then(|c| c.meta.get("title").and_then(|v| v.as_str()))
                    .filter(|t| !t.is_empty())
                    .unwrap_or(&cid)
                    .to_string()
            };
            if code == 200 {
                told.push(json!(title));
            } else {
                // a note that did not go is said, not dropped
                let why = res.get("error").and_then(|v| v.as_str()).map(str::to_string).unwrap_or_else(|| code.to_string());
                bad.push(format!("{title}: {why}"));
            }
        }
        out["told"] = Value::Array(told);
        if !bad.is_empty() {
            out["error"] = json!(bad.join("; "));
        }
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
        let sum = chat.summary(Self::shown_state(rt), rt.map(|r| r.pending.len()).unwrap_or(0));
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

    fn account_colors_path(&self) -> PathBuf {
        self.bridge
            .share_dir()
            .join("chats")
            .join("account-colors.json")
    }

    fn set_account_color(&self, body: &Value) -> (u16, Value) {
        let Some(key) = body
            .get("account")
            .and_then(|v| v.as_str())
            .and_then(valid_account_key)
        else {
            return (400, json!({ "error": "invalid account key" }));
        };
        let color = match body.get("color") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if s.trim().is_empty() => None,
            Some(Value::String(s)) => match normalize_hex6(s) {
                Some(hex) => Some(hex),
                None => {
                    return (
                        400,
                        json!({ "error": "color must be a 6-digit hex value like #0078d7" }),
                    );
                }
            },
            Some(_) => return (400, json!({ "error": "color must be a string or null" })),
        };
        let mut colors = self.account_colors.lock().unwrap();
        let mut next = colors.clone();
        match color {
            Some(hex) => {
                if !next.contains_key(&key) && next.len() >= MAX_ACCOUNT_COLORS {
                    return (
                        400,
                        json!({ "error": format!("at most {MAX_ACCOUNT_COLORS} account colors can be saved") }),
                    );
                }
                next.insert(key, hex);
            }
            None => {
                next.remove(&key);
            }
        }
        let val = Value::Object(
            next.iter()
                .map(|(k, v)| (k.clone(), json!(v)))
                .collect(),
        );
        if let Err(e) = write_json_atomic(&self.account_colors_path(), &val, None) {
            return (
                500,
                json!({ "error": format!("could not save account colors: {e}") }),
            );
        }
        *colors = next.clone();
        (200, json!({ "ok": true, "account_colors": next }))
    }

    fn save_meta(dir: &Path, meta: &Map<String, Value>) -> std::io::Result<()> {
        Self::save_json_file(&dir.join("meta.json"), &Value::Object(meta.clone()))
    }

    fn listing_payload(&self) -> Value {
        // the GUI call first: holding the one chat lock across it would stall
        // every stream and the mirror for as long as the GUI takes
        let tabgroups = match self.bridge.tab_ops("groups", None, &json!({})) {
            (200, out) => out,
            _ => json!({}),
        };
        let (claude_logins, codex_logins) = self.usage.logins();
        let account = self.usage.default_account(&claude_logins);
        let st = self.inner.lock().unwrap();
        // each chat's login, for the usage rows (Python usage()'s walk)
        let uses: Vec<InUse> = st
            .store
            .chats
            .values()
            .map(|c| {
                let tab = c.meta.get("tab").filter(|_| c.mirrored());
                let field = |k: &str| tab.and_then(|t| t.get(k)).and_then(|v| v.as_str()).unwrap_or("").to_string();
                match tab {
                    Some(t) => {
                        let cli = Some(field("cli")).filter(|s| !s.is_empty()).unwrap_or_else(|| "claude".into());
                        let tid = t.get("id").and_then(|v| v.as_str()).unwrap_or("");
                        let key = if cli == "claude" { st.tab_keys.get(tid).cloned().unwrap_or_default() } else { String::new() };
                        InUse { cli, account: field("account"), key, model: field("model") }
                    }
                    // a headless chat: the login its summary names, so the
                    // page's count by login matches (its claude runs the
                    // default login here; Python's falls back to `account`)
                    None => InUse {
                        cli: "claude".into(),
                        account: c.meta.get("account").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                        ..InUse::default()
                    },
                }
            })
            .collect();
        let mut rows: Vec<Value> = st
            .store
            .chats
            .values()
            .map(|c| {
                let rt = st.rt.get(&c.id);
                let mut sum = c.summary(
                    Self::shown_state(rt),
                    rt.map(|r| r.pending.len()).unwrap_or(0),
                );
                if let Some(obj) = sum.as_object_mut() {
                    obj.insert("asleep".into(), json!(rt.is_some_and(|r| r.asleep)));
                    obj.insert("bg_count".into(), json!(rt.map(|r| r.tab_bg.len()).unwrap_or(0)));
                    obj.insert("unseen".into(), json!(rt.is_some_and(|r| r.tab_unseen)));
                    obj.insert("ask_text".into(), json!(Self::ask_preview(rt)));
                }
                sum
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
        let groups = Self::group_listing_locked(&st);
        // file reads, bridge asks and the ask threads: not under the chat lock
        drop(st);
        let account_colors = self.account_colors.lock().unwrap().clone();
        let hook_dir = self.hook_dir.lock().unwrap().clone();
        let mut out = json!({
            "chats": rows,
            "groups": groups,
            "tabgroups": tabgroups,
            "accounts": self.usage.account_choices("claude", &claude_logins),
            "account": account,
            "account_colors": account_colors,
            "modes": MODES,
            "models": MODELS,
            "efforts": EFFORTS,
            "clis": clis,
            "usage": self.usage.usage(&uses, hook_dir.as_deref()),
            "nearby": false,
            "planner": planner_mgr,
        });
        if clis.contains(&"codex") {
            out["codex_accounts"] = json!(self.usage.account_choices("codex", &codex_logins));
            out["codex_models"] = json!(self.usage.codex_models());
        }
        if clis.contains(&"agy") {
            out["agy_models"] = json!(self.usage.agy_models());
        }
        out
    }

    /// {name: chat id} for every chat that mirrors a tab: @name is how tabs
    /// call each other. As Python's tab_names: oldest first, the group in
    /// front when titles repeat, then -2, -3.
    fn tab_names_locked(st: &ChatState) -> HashMap<String, String> {
        let mut mirrors: Vec<&ChatRecord> = st.store.chats.values().filter(|c| c.mirrored()).collect();
        let created = |c: &ChatRecord| c.meta.get("created").and_then(|v| v.as_f64()).unwrap_or(0.0);
        mirrors.sort_by(|a, b| {
            created(a)
                .partial_cmp(&created(b))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.id.cmp(&b.id))
        });
        let title = |c: &ChatRecord| c.meta.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let bases: Vec<String> = mirrors.iter().map(|c| slug(&title(c))).collect();
        let mut out: HashMap<String, String> = HashMap::new();
        for (c, base) in mirrors.iter().zip(&bases) {
            let group = c
                .meta
                .get("tab")
                .and_then(|t| t.get("group"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let base = if bases.iter().filter(|b| *b == base).count() > 1 && !group.is_empty() {
                slug(&format!("{group} {}", title(c)))
            } else {
                base.clone()
            };
            let (mut name, mut n) = (base.clone(), 2);
            while out.contains_key(&name) {
                name = format!("{base}-{n}");
                n += 1;
            }
            out.insert(name, c.id.clone());
        }
        out
    }

    fn ask_preview(rt: Option<&ChatRuntime>) -> String {
        let Some(ev) = rt
            .and_then(|r| r.pending.iter().min_by_key(|(k, _)| *k))
            .map(|(_, p)| &p.ev)
        else {
            return String::new();
        };
        if let Some(what) = ev.pointer("/about/for").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
            return clean_snip(&format!("Let it run? {what}"), 100);
        }
        let raw = ev
            .get("questions")
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.first())
            .and_then(|q| q.get("question"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.to_string())
            .or_else(|| {
                ev.get("summary")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| s.to_string())
            })
            .or_else(|| {
                ev.get("tool")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .map(|t| format!("Use {t}"))
            })
            .unwrap_or_default();
        clean_snip(&raw, 100)
    }

    /// The state a page shows: a chat with a question open waits for you.
    fn shown_state(rt: Option<&ChatRuntime>) -> &str {
        match rt {
            Some(r) if !r.pending.is_empty() => "waiting",
            Some(r) => r.state.as_str(),
            None => "idle",
        }
    }

    fn chat_view_locked(chat: &ChatRecord, rt: Option<&ChatRuntime>) -> Value {
        let state = Self::shown_state(rt);
        let live = rt.map(|r| r.live.as_str()).unwrap_or("");
        let suggest = rt.map(|r| r.suggest.clone()).unwrap_or_default();
        let bg = rt.map(|r| r.tab_bg.clone()).unwrap_or_default();
        let unseen = rt.is_some_and(|r| r.tab_unseen);
        let pending: Vec<Value> = rt
            .map(|r| r.pending.values().map(|p| p.ev.clone()).collect())
            .unwrap_or_default();
        let cli = chat
            .meta
            .get("tab")
            .and_then(|t| t.get("cli"))
            .and_then(|v| v.as_str())
            .unwrap_or("claude");
        let mut queued: Vec<Value> = Vec::new();
        let mut seen_keys: HashSet<String> = HashSet::new();
        let mut seen_norms: HashSet<String> = HashSet::new();
        if chat.mirrored() && cli == "claude" {
            if let Some(arr) = chat
                .meta
                .get("mirror")
                .and_then(|m| m.get("queue"))
                .and_then(|v| v.as_array())
            {
                for item in arr {
                    let Some(text) = item.as_str() else {
                        continue;
                    };
                    let trimmed = text.trim_start();
                    if text.trim().is_empty()
                        || starts_not_typed(trimmed)
                        || trimmed.starts_with("[from @")
                    {
                        continue;
                    }
                    let mut ev = typed_event(text);
                    let k = queue_key(text);
                    let norm = norm_ws(ev.get("text").and_then(|v| v.as_str()).unwrap_or(text));
                    seen_keys.insert(k.clone());
                    seen_norms.insert(norm);
                    if let Some(m) = ev.as_object_mut() {
                        m.insert("key".into(), json!(k));
                    }
                    queued.push(ev);
                }
            }
        }
        if let Some(r) = rt {
            for (k, t) in &r.sent_queue {
                if seen_keys.contains(k) {
                    continue;
                }
                let raw_norm = norm_typed(t);
                if seen_norms.contains(&raw_norm) {
                    continue;
                }
                let display = if t.starts_with(HANDOFF_HEAD) {
                    t.split_once(HANDOFF_SEP).map(|(_, b)| b).unwrap_or(t.as_str())
                } else {
                    t.as_str()
                };
                let mut ev = typed_event(display);
                if let Some(m) = ev.as_object_mut() {
                    m.insert("key".into(), json!(format!("sent-{k}")));
                    m.insert("sent".into(), json!(true));
                }
                queued.push(ev);
            }
            for (k, t) in &r.queued {
                let mut ev = typed_event(t);
                if let Some(m) = ev.as_object_mut() {
                    m.insert("key".into(), json!(k));
                }
                queued.push(ev);
            }
            for (k, t) in &r.held {
                let mut ev = typed_event(t);
                if let Some(m) = ev.as_object_mut() {
                    m.insert("key".into(), json!(k));
                    m.insert("held".into(), json!(true));
                }
                queued.push(ev);
            }
        }
        json!({
            "state": state,
            "live": live,
            "seq": chat.log.seq,
            "suggest": suggest,
            "bg": bg,
            "unseen": unseen,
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
        let last_user_snip = g
            .log
            .summary_last_user()
            .as_ref()
            .and_then(|e| e.get("text"))
            .and_then(|v| v.as_str())
            .map(|s| clean_snip(s, 120))
            .unwrap_or_default();
        let mut members = Vec::new();
        let mut asks = 0usize;
        let mut state = "idle";
        for mid in g.member_ids() {
            if let Some(chat) = st.store.chats.get(&mid) {
                let rt = st.rt.get(&mid);
                let cst = Self::shown_state(rt);
                // as Python's Group.state: waiting beats working beats idle
                if cst == "waiting" {
                    state = "waiting";
                } else if cst == "working" && state != "waiting" {
                    state = "working";
                }
                asks += rt.map(|r| r.pending.len()).unwrap_or(0);
                // the fields Python's Group.summary gives: the page reads "alias"
                let alias = g.alias_of(&chat.id);
                let cli = chat
                    .meta
                    .get("tab")
                    .and_then(|t| t.get("cli"))
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("claude")
                    .to_string();
                members.push(json!({
                    "id": chat.id,
                    "alias": alias,
                    "name": alias,
                    "title": chat.meta.get("title").cloned().unwrap_or_else(|| json!("")),
                    "state": cst,
                    "default": chat.meta.get("default").and_then(|v| v.as_bool()).unwrap_or(false),
                    "emoji": chat.meta.get("emoji").cloned().unwrap_or_else(|| json!("")),
                    "hue": chat.meta.get("hue").cloned().unwrap_or(Value::Null),
                    "cli": cli,
                }));
            }
        }
        json!({
            "id": g.id,
            "title": g.meta.get("title").cloned().unwrap_or_else(|| json!("Group")),
            "members": members,
            "updated": updated,
            "last": last_snip,
            "last_user": last_user_snip,
            "last_ai": g
                .log
                .summary_last(&["say"])
                .as_ref()
                .and_then(|e| e.get("text"))
                .and_then(|v| v.as_str())
                .map(|s| clean_snip(s, 120))
                .unwrap_or_default(),
            "asks": asks,
            "state": state,
            "paused": g.paused,
        })
    }

    /// Changes when anything a group page shows of its members changes:
    /// their state, live text, cards (Python's Group.live_ver sums them).
    fn group_ver_locked(st: &ChatState, g: &GroupRecord) -> u64 {
        g.member_ids()
            .iter()
            .map(|m| {
                let lv = st.rt.get(m).map_or(0, |r| r.live_ver);
                let seq = st.store.chats.get(m).map_or(0, |c| c.log.seq);
                lv.wrapping_add(seq)
            })
            .fold(0u64, u64::wrapping_add)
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
                // waiting beats working beats idle, as in the listing
                match Self::shown_state(Some(rt)) {
                    "waiting" => state = "waiting",
                    "working" if state != "waiting" => state = "working",
                    _ => {}
                }
                // only what answers this group (Python: c.live and self._ours(c))
                if !rt.live.is_empty() && rt.owners.front().is_some_and(|o| o.as_deref() == Some(g.id.as_str())) {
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
            {
                let st = self.inner.lock().unwrap();
                if let Some((eid, existing)) = st.store.chats.iter().find(|(_, c)| {
                    c.meta
                        .get("tab")
                        .and_then(|t| t.get("id"))
                        .and_then(|v| v.as_str())
                        == Some(tid)
                }) {
                    let asks = st.rt.get(eid).map(|r| r.pending.len()).unwrap_or(0);
                    let cst = Self::shown_state(st.rt.get(eid));
                    return (200, json!({ "chat": existing.summary(cst, asks) }));
                }
            }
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
        if let Some(tid) = record
            .meta
            .get("tab")
            .and_then(|t| t.get("id"))
            .and_then(|v| v.as_str())
        {
            if let Some((eid, existing)) = st.store.chats.iter().find(|(_, c)| {
                c.meta
                    .get("tab")
                    .and_then(|t| t.get("id"))
                    .and_then(|v| v.as_str())
                    == Some(tid)
            }) {
                let _ = fs::remove_dir_all(&dir);
                let asks = st.rt.get(eid).map(|r| r.pending.len()).unwrap_or(0);
                let cst = Self::shown_state(st.rt.get(eid));
                return (200, json!({ "chat": existing.summary(cst, asks) }));
            }
        }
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
        let group = match body.get("group") {
            None | Some(Value::Null) => "",
            Some(Value::String(g)) => g.as_str(),
            Some(_) => return (400, json!({ "error": "unknown group colour" })),
        };
        let mut want = json!({
            "kind": "ai",
            "cli": cli,
            "cwd": cwd.to_string_lossy(),
            "group": group,
        });
        // as Python's new_tab_chat: a new group's name, a past conversation
        // to go on with, and the login, model and effort picked in the form
        match body.get("group_name") {
            None | Some(Value::Null) => {}
            Some(Value::String(n)) if n.trim().chars().count() <= 40 => {
                if !n.trim().is_empty() {
                    want["group_name"] = json!(n.trim());
                }
            }
            Some(_) => return (400, json!({ "error": "group name up to 40 characters" })),
        }
        match body.get("resume") {
            None | Some(Value::Null) => {}
            Some(Value::String(r)) if r.len() == 36 && r.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') => {
                want["resume"] = json!(r);
            }
            Some(_) => return (400, json!({ "error": "resume is a conversation id" })),
        }
        // the login picked in the form, else the default one for Claude.
        // Grok's and Antigravity's login is set in the tab (Python's new_tab_chat).
        let logins: Vec<String> = match cli {
            "claude" | "codex" => {
                let (claude, codex) = self.usage.logins();
                if cli == "claude" && body.get("account").is_none() {
                    want["account"] = json!(self.usage.default_account(&claude));
                }
                (if cli == "codex" { codex } else { claude }).into_iter().map(|(n, _)| n).collect()
            }
            _ => Vec::new(),
        };
        match body.get("account") {
            None => {}
            Some(Value::String(a)) if a.is_empty() || logins.contains(a) => want["account"] = json!(a),
            Some(_) => return (400, json!({ "error": format!("no such {} account", ai_label(cli)) })),
        }
        let pick = |k: &str| body.get(k).filter(|v| !v.is_null() && *v != "");
        let (model, effort) = (pick("model"), pick("effort"));
        if model.is_some_and(|v| !v.is_string()) || effort.is_some_and(|v| !v.is_string()) {
            return (400, json!({ "error": "model and effort are names" }));
        }
        let (model, effort) = (model.and_then(|v| v.as_str()), effort.and_then(|v| v.as_str()));
        if model.is_some() || effort.is_some() {
            // Python's _new_model: Claude takes any effort; Codex and agy say
            // per model which efforts they take; Grok's is set in its tab
            let (m, e) = (model.unwrap_or(""), effort.unwrap_or(""));
            let err = match cli {
                "claude" if !MODELS.contains(&m) => Some("no such model"),
                "claude" if !EFFORTS.contains(&e) => Some("no such effort"),
                "claude" => None,
                "codex" | "agy" => {
                    let rows = if cli == "codex" { self.usage.codex_models() } else { self.usage.agy_models_wait() };
                    model_row_error(&rows, m, e)
                }
                _ => Some("a Grok tab's model is set in the tab"),
            };
            if let Some(err) = err {
                return (400, json!({ "error": err }));
            }
            if let Some(m) = model {
                want["model"] = json!(m);
            }
            if let Some(e) = effort {
                want["effort"] = json!(e);
            }
        }
        if !title.is_empty() {
            want["name"] = json!(title);
        }
        let (code, out) = self.bridge.tab_ops("new", None, &want);
        if code != 200 {
            return (code, out);
        }
        let tid = out.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let mut create_body = json!({
            "title": title,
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

    /// The user's message that starts with @name (one or more, with commas or
    /// not) goes to those tabs only, as in a group (Python's send_to_tabs).
    /// None when it names no tab: then this chat takes it.
    fn send_to_tabs(self: &Arc<Self>, cid: &str, body: &Value) -> Option<(u16, Value)> {
        let text = text_field(body, "text").trim().to_string();
        if text.is_empty() || text.chars().count() > MAX_SEND {
            return None;
        }
        let (names, mirrored, reply) = {
            let st = self.inner.lock().unwrap();
            let chat = st.store.chats.get(cid)?;
            let reply = body.get("reply").and_then(|v| v.as_u64()).and_then(|seq| chat.log.quote(seq));
            (Self::tab_names_locked(&st), chat.mirrored(), reply)
        };
        let (called, rest) = leading_tab_names(&text, &names);
        if called.is_empty() {
            return None;
        }
        let body_text = if rest.is_empty() { text.clone() } else { rest.clone() };
        let msg = quoted(reply.as_ref(), &body_text);
        let me_too = called.iter().any(|(_, t)| t == cid); // "@me @ben": me too
        let (mut sent, mut failed) = (Vec::new(), Vec::new());
        for (name, target) in &called {
            if target == cid {
                continue;
            }
            let (code, out) = self.send_chat(target, &json!({ "text": msg }));
            if code == 200 {
                sent.push(name.clone());
            } else {
                let why = out.get("error").and_then(|v| v.as_str()).map(str::to_string).unwrap_or_else(|| code.to_string());
                failed.push(format!("@{name}: {why}"));
            }
        }
        if !sent.is_empty() && !(me_too && mirrored) {
            // a mirrored chat's own tab shows the line from its transcript
            let mut ev = Map::new();
            ev.insert("t".into(), json!("user"));
            ev.insert("text".into(), json!(text));
            ev.insert("to".into(), json!(sent));
            if let Some(r) = reply {
                ev.insert("reply".into(), r);
            }
            self.emit_chat(cid, ev);
        }
        if me_too {
            let mine = if mirrored {
                json!({ "text": msg })
            } else {
                json!({ "text": body_text, "reply": body.get("reply").cloned().unwrap_or(Value::Null) })
            };
            let (code, out) = self.send_chat(cid, &mine);
            if code != 200 {
                return Some((code, out));
            }
        }
        if !failed.is_empty() && sent.is_empty() && !me_too {
            return Some((409, json!({ "error": format!("could not reach {}", failed.join("; ")) })));
        }
        if !failed.is_empty() {
            let mut ev = Map::new();
            ev.insert("t".into(), json!("error"));
            ev.insert("text".into(), json!(format!("could not reach {}", failed.join("; "))));
            self.emit_chat(cid, ev);
        }
        Some((200, json!({ "ok": true })))
    }

    pub fn send_chat(self: &Arc<Self>, cid: &str, body: &Value) -> (u16, Value) {
        self.send_chat_from(cid, body, None)
    }

    /// `owner`: the group that sends it, whose answer the reply is (Python's
    /// Chat.send owner); None for the user in this chat. A group's message
    /// may be longer than one typed: it carries the brief.
    fn send_chat_from(self: &Arc<Self>, cid: &str, body: &Value, owner: Option<&str>) -> (u16, Value) {
        let text = text_field(body, "text").trim().to_string();
        if text.is_empty() {
            return (400, json!({ "error": "write something first" }));
        }
        if owner.is_none() && text.chars().count() > MAX_SEND {
            return (400, json!({ "error": "that message is too long" }));
        }

        let (mirrored, tab_id, reply_obj, pending_handoff, is_blocked) = {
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
            // Some(true): a card is up; Some(false): the tab asks, but no card
            let is_blocked = st.rt.get(cid).and_then(|r| {
                if r.pending.values().any(PendingAsk::from_tab) {
                    Some(true)
                } else if r.state == "waiting" {
                    Some(false)
                } else {
                    None
                }
            });
            (mirrored, tab_id, reply, ho, is_blocked)
        };

        let wire_text = quoted(reply_obj.as_ref(), &text);

        if mirrored {
            // the user typed into the tab: its tab-to-tab hops start over
            // (Python's mirror_send). Not for a group's line: a group has
            // its own hop limit.
            let from_tab = text.trim_start().starts_with("[from @");
            if owner.is_none() && !from_tab {
                self.inner.lock().unwrap().tab_hops.remove(cid);
            }
            // from a tab on another computer: its count goes on here
            if let Some(n) = body.get("hops").and_then(Value::as_u64).filter(|_| from_tab) {
                self.inner.lock().unwrap().tab_hops.insert(cid.to_string(), (n as usize, Instant::now()));
            }
            let (hc, hinfo) = self.bridge.tab_ops("hook", Some(&tab_id), &json!({}));
            let hstatus = hinfo.get("status").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let hcli = hinfo.get("cli").and_then(|v| v.as_str()).unwrap_or("claude").to_string();
            // a typed line would land in the tab's menu, and its Enter pick there
            let blocked = is_blocked.or_else(|| {
                (hc == 200 && matches!(hstatus.as_str(), "blocked" | "asking")).then_some(false)
            });
            match blocked {
                Some(true) => {
                    return (409, json!({ "error": "That tab asks a question: tap an answer on the card above." }))
                }
                Some(false) => {
                    return (409, json!({ "error": "That tab asks something the chat cannot show: answer it in the tab." }))
                }
                None => {}
            }
            let asleep = hinfo.get("asleep").and_then(|v| v.as_bool()) == Some(true);
            let is_planner = self.plan_conf().get("manager").and_then(|v| v.as_str()) == Some(cid);
            if hc == 200 && (asleep || (hstatus == "exited" && is_planner)) {
                let (wc, wout) = self.bridge.tab_ops("wake", Some(&tab_id), &json!({}));
                if wc != 200 {
                    return (wc, wout);
                }
                if let Some(r) = self.inner.lock().unwrap().rt.get_mut(cid) {
                    r.waking = Some(Instant::now());
                }
            } else if hc == 200 && hinfo.get("waking").and_then(|v| v.as_bool()) == Some(true) {
                if let Some(r) = self.inner.lock().unwrap().rt.get_mut(cid) {
                    if r.waking.is_none() {
                        r.waking = Some(Instant::now());
                    }
                }
            }
            // Check wake state; preserve handoff until send/hold succeeds
            // as Python's mirror_send: the handoff's middle is cut to make room
            let (payload, used_ho) = match pending_handoff {
                Some(ref ho) if !wire_text.starts_with("[from @") => {
                    let room = MAX_SEND
                        .saturating_sub(HANDOFF_SEP.chars().count())
                        .saturating_sub(wire_text.chars().count());
                    if room > 200 {
                        let part = if ho.chars().count() > room { middle_cut(ho, room) } else { ho.clone() };
                        (format!("{part}{HANDOFF_SEP}{wire_text}"), true)
                    } else {
                        (wire_text.clone(), false)
                    }
                }
                _ => (wire_text.clone(), false),
            };
            let must_hold_rt = {
                let st = self.inner.lock().unwrap();
                st.rt.get(cid).is_some_and(|r| {
                    !r.held.is_empty() || r.waking.is_some() || r.wait_up.is_some()
                })
            };
            let screen_blocks = hc == 200
                && (self.screen_open(&tab_id, &hcli, &hstatus)
                    || (matches!(hstatus.as_str(), "ready" | "idle")
                        && self.screen_menu(&tab_id, &hcli).is_some()));
            if must_hold_rt || screen_blocks {
                let key = format!("held-{}", new_hex_id("", 8));
                let mut st = self.inner.lock().unwrap();
                if let Some(r) = st.rt.get_mut(cid) {
                    r.held.push((key, payload));
                    if used_ho {
                        r.pending_handoff = None;
                    }
                    r.live_ver += 1;
                }
                Self::keep_held(&mut st, cid, &[]);
                self.cond.notify_all();
                return (200, json!({ "ok": true, "held": true }));
            }
            let track_sent = hstatus == "working"
                && !payload.trim().is_empty()
                && !payload.trim_start().starts_with("[from @")
                && !starts_not_typed(payload.trim_start());
            let mut pushed_key: Option<String> = None;
            if track_sent {
                let k = queue_key(&payload);
                let mut st = self.inner.lock().unwrap();
                let r = st.rt.entry(cid.to_string()).or_insert_with(ChatRuntime::new);
                if r.sent_queue.len() >= MAX_SENT_QUEUE {
                    let drop_n = r.sent_queue.len() + 1 - MAX_SENT_QUEUE;
                    r.sent_queue.drain(..drop_n);
                }
                r.sent_queue.push((k.clone(), payload.clone()));
                r.live_ver += 1;
                pushed_key = Some(k);
            }
            let (code, out) = self.bridge.tab_ops("send", Some(&tab_id), &json!({ "text": payload }));
            if code != 200 {
                if let Some(k) = pushed_key {
                    let mut st = self.inner.lock().unwrap();
                    if let Some(r) = st.rt.get_mut(cid) {
                        if let Some(pos) = r.sent_queue.iter().rposition(|(sk, _)| sk == &k) {
                            r.sent_queue.remove(pos);
                            r.live_ver += 1;
                        }
                    }
                }
                return (code, out);
            }
            if used_ho {
                let mut st = self.inner.lock().unwrap();
                let r = st.rt.entry(cid.to_string()).or_insert_with(ChatRuntime::new);
                r.pending_handoff = None;
            }
            self.cond.notify_all();
            return (200, json!({ "ok": true }));
        }

        // Direct headless Claude process chat
        // One lock for "is it working?" and the queue, so a turn that ends in
        // between cannot strand the line. A queued line is shown when it goes
        // (or never, if taken back), not now.
        let should_spawn = {
            let mut st = self.inner.lock().unwrap();
            if !st.store.chats.contains_key(cid) {
                return (404, json!({ "error": "no such chat" }));
            }
            let rt = st.rt.entry(cid.to_string()).or_insert_with(ChatRuntime::new);
            if rt.state == "working" {
                let key = new_hex_id("q", 8);
                if let Some(g) = owner {
                    rt.queued_owner.insert(key.clone(), g.to_string());
                }
                rt.queued.push_back((key, wire_text));
                rt.live_ver += 1;
                drop(st);
                self.cond.notify_all();
                return (200, json!({ "ok": true, "queued": true }));
            }
            rt.state = "working".to_string();
            rt.live.clear();
            rt.live_ver += 1;
            rt.last_used = Some(Instant::now());
            // counted before Claude has it, so its answer can never come first
            rt.owners.push_back(owner.map(str::to_string));
            let mut ev = Map::new();
            ev.insert("t".into(), json!("user"));
            ev.insert("text".into(), json!(unpaste(&text)));
            if let Some(r) = reply_obj {
                ev.insert("reply".into(), r);
            }
            let need_spawn = rt.proc_stdin.is_none();
            if let Some(chat) = st.store.chats.get_mut(cid) {
                chat.log.emit(ev);
            }
            need_spawn
        };
        self.cond.notify_all();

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
                    r.owners.pop_back();
                }
                self.cond.notify_all();
                return (500, json!({ "error": format!("could not start Claude: {e}") }));
            }
        }

        if let Err(e) = self.write_stdin_message(cid, &wire_text) {
            let mut st = self.inner.lock().unwrap();
            if let Some(c) = st.store.chats.get_mut(cid) {
                let mut ev = Map::new();
                ev.insert("t".into(), json!("error"));
                ev.insert("text".into(), json!(format!("could not write to Claude: {e}")));
                c.log.emit(ev);
            }
            if let Some(r) = st.rt.get_mut(cid) {
                r.state = "idle".to_string();
                r.live_ver += 1;
                r.owners.pop_back(); // it never reached Claude: no answer will come for it
            }
            self.cond.notify_all();
            return (500, json!({ "error": format!("could not write to Claude: {e}") }));
        }
        (200, json!({ "ok": true }))
    }

    /// The tab id of a chat that mirrors a tab: Ok(None) for a chat of its own.
    fn tab_id_of(&self, cid: &str) -> Result<Option<String>, (u16, Value)> {
        let st = self.inner.lock().unwrap();
        let Some(chat) = st.store.chats.get(cid) else {
            return Err((404, json!({ "error": "no such chat" })));
        };
        Ok(chat
            .meta
            .get("tab")
            .and_then(|t| t.get("id"))
            .and_then(|v| v.as_str())
            .filter(|_| chat.mirrored())
            .map(str::to_string))
    }

    /// What still runs in the background in the chat's AI tab, as the GUI
    /// lists it (Python's Chat.bg_tasks). The GUI is asked outside the lock.
    fn bg_tasks(&self, cid: &str) -> (u16, Value) {
        match self.tab_id_of(cid) {
            Err(e) => e,
            Ok(None) => (200, json!({ "tasks": [] })),
            Ok(Some(tid)) => self.bridge.tab_ops("bg_list", Some(&tid), &json!({})),
        }
    }

    /// Stop one background shell task of the chat's AI tab (Python's
    /// Chat.stop_bg_task). The chat notes it, but nothing is typed into the
    /// tab: the AI is not woken for it. A stop through the tab's own screen
    /// (method "ui") shows in the transcript already.
    fn stop_bg_task(&self, cid: &str, task_id: &str) -> (u16, Value) {
        let tid = match self.tab_id_of(cid) {
            Err(e) => return e,
            Ok(None) => return (400, json!({ "error": "only an AI tab has background tasks" })),
            Ok(Some(t)) => t,
        };
        if task_id.is_empty() {
            return (400, json!({ "error": "task_id is required" }));
        }
        let (code, out) = self.bridge.tab_ops("bg_stop", Some(&tid), &json!({ "task_id": task_id }));
        if code == 200 && out.is_object() && out.get("method").and_then(|v| v.as_str()) != Some("ui") {
            let label = match out.get("task") {
                Some(Value::String(s)) => s.trim().to_string(),
                Some(Value::Null) | None => task_id.to_string(),
                Some(v) => v.to_string().trim().to_string(),
            };
            let label = if label.is_empty() { task_id.to_string() } else { label };
            let mut ev = Map::new();
            ev.insert("t".into(), json!("notice"));
            ev.insert("text".into(), json!(format!("User stopped background task: {label}")));
            self.emit_chat(cid, ev);
        }
        if code == 200 {
            self.poll_now(); // the tab's state and work list, now (Python's mirror_poll)
        }
        (code, out)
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

    fn stop_chat(self: &Arc<Self>, cid: &str) -> (u16, Value) {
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
            // As Python's Chat.interrupt: Esc stops only a tab that works or
            // asks (in an idle Claude a second Esc opens its Rewind screen),
            // once per STOP_AGAIN. Esc never stops Grok; Ctrl+C does, and only
            // while it works.
            let (_, info) = self.bridge.tab_ops("hook", Some(&tid), &json!({}));
            let status = info.get("status").and_then(|v| v.as_str()).unwrap_or("");
            let grok = info.get("cli").and_then(|v| v.as_str()) == Some("grok");
            let can_stop = if grok { status == "working" } else { matches!(status, "working" | "blocked") };
            if !can_stop || (grok && grok_draft(&self.screen_lines(&tid))) {
                return (200, json!({ "ok": false }));
            }
            let wait = if grok { GROK_STOP_AGAIN } else { STOP_AGAIN };
            {
                let mut st = self.inner.lock().unwrap();
                let Some(rt) = st.rt.get_mut(cid) else {
                    return (200, json!({ "ok": false }));
                };
                if rt.stop_at.is_some_and(|t| t.elapsed() < wait) {
                    return (200, json!({ "ok": false }));
                }
                rt.stop_at = Some(Instant::now());
            }
            let key = if grok { "ctrl-c" } else { "esc" };
            let (code, _) = self.bridge.tab_act(&tid, "key", &json!({ "key": key }));
            if code != 200 {
                if let Some(rt) = self.inner.lock().unwrap().rt.get_mut(cid) {
                    rt.stop_at = None; // it did not go: the next tap tries again
                }
            } else if grok {
                // Ctrl+C does not always stop Grok at once (Python's
                // _stop_grok): a look after GROK_STOP_LOOK, and a note if it
                // still works. Only a note in the chat: nothing is typed.
                let me = Arc::clone(self);
                let (cid, look) = (cid.to_string(), Duration::from_millis(self.grok_look_ms.load(Ordering::Relaxed)));
                thread::spawn(move || {
                    thread::sleep(look);
                    let (_, info) = me.bridge.tab_ops("hook", Some(&tid), &json!({}));
                    if info.get("status").and_then(|v| v.as_str()) == Some("working") {
                        let mut ev = Map::new();
                        ev.insert("t".into(), json!("notice"));
                        ev.insert("text".into(), json!("Grok has not stopped yet. If it asks about its sub-agents, answer in the tab."));
                        me.emit_chat(&cid, ev);
                    }
                });
            }
            return (200, json!({ "ok": code == 200 }));
        }
        // a headless Claude is told to stop its turn; a signal would end it
        let mut st = st;
        let Some(stdin) = st.rt.get_mut(cid).and_then(|r| r.proc_stdin.as_mut()) else {
            return (200, json!({ "ok": false }));
        };
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let req = json!({
            "type": "control_request",
            "request_id": format!("{nanos:x}"),
            "request": { "subtype": "interrupt" }
        });
        let ok = serde_json::to_string(&req)
            .ok()
            .is_some_and(|line| writeln!(stdin, "{line}").is_ok() && stdin.flush().is_ok());
        (200, json!({ "ok": ok }))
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
            if old == cli {
                return (400, json!({ "error": format!("it is {} already", ai_label(cli)) }));
            }
            // a held line would go to the new AI with no handoff before it
            if st.rt.get(cid).is_some_and(|r| !r.held.is_empty()) {
                return (409, json!({ "error": "lines still wait to go in: take them back first" }));
            }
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

        // as Python's Chat.switch_ai: "left" keeps what each AI has seen, so a
        // switch back hands over only what was said while it was away
        let resumed = out.get("resumed").and_then(|v| v.as_bool()) == Some(true);
        let mut st = self.inner.lock().unwrap();
        let mut left = st
            .store
            .chats
            .get(cid)
            .and_then(|c| c.meta.get("left"))
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default();
        let seq = st.store.chats.get(cid).map(|c| c.log.seq).unwrap_or(0);
        left.insert(old_cli.clone(), json!(seq));
        let since = if resumed { left.get(cli).and_then(|v| v.as_u64()).unwrap_or(0) } else { 0 };
        let unanswered = has_unanswered_user(&evs);
        let ho = handoff_text(&evs, &old_cli, cli, since, resumed, unanswered);
        let summary = if let Some(chat) = st.store.chats.get_mut(cid) {
            if let Some(tab) = chat.meta.get_mut("tab").and_then(|v| v.as_object_mut()) {
                tab.insert("cli".into(), json!(cli));
                for k in ["model", "effort", "account"] {
                    tab.remove(k);
                }
            }
            chat.meta.insert("left".into(), Value::Object(left));
            let _ = Self::save_meta(&chat.log.dir, &chat.meta);
            let mut ev = Map::new();
            ev.insert("t".into(), json!("notice"));
            ev.insert("text".into(), json!(format!("{} → {}", ai_label(&old_cli), ai_label(cli))));
            ev.insert("switch".into(), json!([old_cli, cli]));
            chat.log.emit(ev);
            Some(chat.summary(&state_str, 0))
        } else {
            None
        };
        if let Some(r) = st.rt.get_mut(cid) {
            r.switch_at = Some((now_epoch() * 100.0).floor() / 100.0);
            r.model_looked = false; // the new AI says its model in its transcript
            // lines sent now wait until the new AI is up (Python's _waking).
            // A last message with no answer yet: the handoff waits too, as a
            // held line that can be taken back, and goes in by itself; else
            // it waits for the next message and goes in with it
            r.wait_up = Some(Instant::now());
            r.live_ver += 1;
            if unanswered {
                r.pending_handoff = None;
                if let Some(t) = ho {
                    r.held.push((format!("held-{}", new_hex_id("", 8)), t));
                }
            } else {
                r.pending_handoff = ho;
            }
        }
        Self::keep_held(&mut st, cid, &[]);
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
        // a tab that is up already has nothing to wake (Python's Chat.wake)
        let status = hook.get("status").and_then(|v| v.as_str()).unwrap_or("");
        let asleep = hook.get("asleep").and_then(|v| v.as_bool()) == Some(true);
        if !matches!(status, "exited" | "unknown") && !asleep {
            return (200, json!({ "ok": true }));
        }
        let (code, out) = self.bridge.tab_ops("wake", Some(&tid), &json!({}));
        if code != 200 {
            return (code, out);
        }
        // its lines wait until it is up, and the poller looks at once
        if let Some(r) = self.inner.lock().unwrap().rt.get_mut(cid) {
            r.waking = Some(Instant::now());
        }
        self.poll_now();
        (200, json!({ "ok": true }))
    }

    fn live_queue(
        path: &str,
        saved_path: &str,
        saved_off: u64,
        saved_queue: &[String],
    ) -> Option<(Vec<String>, Vec<(String, String)>)> {
        let real_live = fs::canonicalize(path).ok()?;
        let real_saved = fs::canonicalize(saved_path).ok()?;
        if real_live != real_saved {
            return None;
        }
        let mut f = fs::File::open(real_live).ok()?;
        f.seek(SeekFrom::Start(saved_off)).ok()?;
        let mut data = Vec::new();
        f.read_to_end(&mut data).ok()?;
        let mut queue = saved_queue.to_vec();
        let mut steps = Vec::new();
        for line in data.split(|&b| b == b'\n') {
            if line.is_empty() {
                continue;
            }
            let Ok(raw) = serde_json::from_slice::<Value>(line) else {
                continue;
            };
            if queue_step(&mut queue, &raw) {
                let op = raw
                    .get("operation")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let text = queue_text(raw.get("content"));
                steps.push((op, text));
            }
        }
        Some((queue, steps))
    }

    /// Take back a line that waits for Claude: the page puts its text back
    /// in the box (Python's Chat.unqueue gives {"ok", "text"}).
    fn unqueue_chat(&self, cid: &str, key: &str) -> (u16, Value) {
        let (mirrored, cli, tid, saved_path, saved_off, saved_queue) = {
            let mut st = self.inner.lock().unwrap();
            let state_mut = &mut *st;
            if let Some(rt) = state_mut.rt.get_mut(cid) {
                if let Some(i) = rt.queued.iter().position(|(k, _)| k == key) {
                    let (_, text) = rt.queued.remove(i).unwrap_or_default();
                    rt.queued_owner.remove(key);
                    rt.live_ver += 1;
                    self.cond.notify_all();
                    let shown = typed_event(&text).get("text").cloned().unwrap_or_else(|| json!(text));
                    return (200, json!({ "ok": true, "text": shown }));
                }
                if let Some(i) = rt.held.iter().position(|(k, _)| k == key) {
                    let text = rt.held.remove(i).1;
                    rt.live_ver += 1;
                    Self::keep_held(state_mut, cid, &[]);
                    self.cond.notify_all();
                    let shown = typed_event(&text).get("text").cloned().unwrap_or_else(|| json!(text));
                    return (200, json!({ "ok": true, "text": shown }));
                }
            }
            let Some(chat) = state_mut.store.chats.get(cid) else {
                return (404, json!({ "error": "no such chat" }));
            };
            let mirrored = chat.mirrored();
            let tab = chat.meta.get("tab").and_then(|v| v.as_object());
            let cli = tab
                .and_then(|t| t.get("cli"))
                .and_then(|v| v.as_str())
                .unwrap_or("claude")
                .to_string();
            let tid = tab
                .and_then(|t| t.get("id"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let mirror = chat.meta.get("mirror").and_then(|v| v.as_object());
            let saved_path = mirror
                .and_then(|m| m.get("path"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let saved_off = mirror
                .and_then(|m| m.get("offset"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let saved_queue: Vec<String> = mirror
                .and_then(|m| m.get("queue"))
                .and_then(|v| v.as_array())
                .map(|arr| arr.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            (mirrored, cli, tid, saved_path, saved_off, saved_queue)
        };
        if !mirrored {
            return (409, json!({ "error": "Claude has already read it" }));
        }
        if cli != "claude" {
            return (400, json!({ "error": "only a Claude tab's chat holds lines" }));
        }
        let (code, info) = self.bridge.tab_ops("hook", Some(&tid), &json!({}));
        let path = if code == 200 {
            info.get("transcript").and_then(|v| v.as_str()).unwrap_or("")
        } else {
            ""
        };
        let screen = self.screen_lines(&tid);
        let Some((before, steps)) = (!path.is_empty())
            .then(|| Self::live_queue(path, &saved_path, saved_off, &saved_queue))
            .flatten()
        else {
            return (409, json!({ "error": "Claude has already read it" }));
        };
        if !before.iter().any(|t| queue_key(t) == key) {
            return (409, json!({ "error": "Claude has already read it" }));
        }
        if !screen.iter().any(|l| l.contains(QUEUE_HINT)) {
            return (409, json!({ "error": "the tab's message box has text in it: take it back in the tab" }));
        }
        let (kcode, kout) = self.bridge.tab_act(&tid, "key", &json!({ "key": "up" }));
        if kcode != 200 {
            return (kcode, kout);
        }
        let mut popped: Vec<String> = Vec::new();
        for _ in 0..20 {
            thread::sleep(Duration::from_millis(100));
            if let Some((now, after)) = Self::live_queue(path, &saved_path, saved_off, &saved_queue) {
                popped = after
                    .iter()
                    .skip(steps.len())
                    .filter(|(op, _)| op == "popAll")
                    .map(|(_, t)| t.clone())
                    .collect();
                if now.is_empty() {
                    break;
                }
            }
        }
        let lines = before.iter().map(|t| unpaste(t).split('\n').count()).sum::<usize>() + 2;
        for _ in 0..lines {
            let _ = self.bridge.tab_act(&tid, "key", &json!({ "key": "ctrl-u" }));
            let _ = self.bridge.tab_act(&tid, "key", &json!({ "key": "backspace" }));
        }
        let _ = self.bridge.tab_act(&tid, "key", &json!({ "key": "ctrl-u" }));
        let gone = popped.iter().position(|t| queue_key(t) == key);
        for (i, t) in popped.iter().enumerate() {
            if Some(i) != gone {
                let _ = self.bridge.tab_ops("send", Some(&tid), &json!({ "text": unpaste(t) }));
            }
        }
        let Some(idx) = gone else {
            return (409, json!({ "error": "Claude has just read it" }));
        };
        let shown = typed_event(&popped[idx]).get("text").cloned().unwrap_or_else(|| json!(popped[idx]));
        (200, json!({ "ok": true, "text": shown }))
    }

    fn answer_chat(&self, cid: &str, body: &Value) -> (u16, Value) {
        let rid = text_field(body, "rid");
        let allow = body.get("allow").and_then(|v| v.as_bool()) == Some(true);
        let msg = text_field(body, "message");
        let mut st = self.inner.lock().unwrap();
        let tab = st.store.chats.get(cid).and_then(|c| c.meta.get("tab")).cloned().unwrap_or(Value::Null);
        let Some(rt) = st.rt.get_mut(cid) else {
            return (404, json!({ "error": "that question is gone" }));
        };
        let Some(mut ask) = rt.pending.remove(&rid) else {
            return (404, json!({ "error": "that question is gone" }));
        };
        if ask.local {
            // a tool of ours asked, not Claude: its waiter gets the answer
            rt.local_answers.insert(rid.clone(), allow);
            rt.live_ver += 1;
            let mut ev = Map::new();
            ev.insert("t".into(), json!("answered"));
            ev.insert("rid".into(), json!(rid));
            ev.insert("allow".into(), json!(allow));
            if let Some(chat) = st.store.chats.get_mut(cid) {
                chat.log.emit(ev);
            }
            self.cond.notify_all();
            return (200, json!({ "ok": true }));
        }
        if ask.from_tab() {
            // the tab asked: press its keys, outside the lock
            let held_id = ask.ev.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
            rt.tab_answered.insert(held_id.clone());
            drop(st);
            let tid = tab.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let cli = tab.get("cli").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).unwrap_or("claude").to_string();
            let answers = body.get("answers").and_then(|v| v.as_object());
            let res = match &ask.screen {
                Some(_) if ask.asks_other(&text_field(body, "key")) => {
                    ask.look = LOOKS;
                    Err(TabAnswer::Other("the tab asks about another command now: look at the card again".into()))
                }
                Some(menu) => self.answer_tab(&tid, &cli, menu, allow, answers),
                None => {
                    let qs = ask.input.get("questions").cloned().unwrap_or(Value::Null);
                    self.answer_tab_form(&tid, &held_id, &qs, allow, answers)
                }
            };
            let mut st = self.inner.lock().unwrap();
            let mut ev = Map::new();
            ev.insert("t".into(), json!("answered"));
            ev.insert("rid".into(), json!(rid));
            let out = match res {
                Ok(()) => {
                    ev.insert("allow".into(), json!(allow));
                    if allow {
                        if let Some(a) = answers {
                            ev.insert("answers".into(), Value::Object(a.clone()));
                        }
                    }
                    (200, json!({ "ok": true }))
                }
                Err(TabAnswer::Gone) => {
                    if let Some(rt) = st.rt.get_mut(cid) {
                        rt.tab_answered.remove(&held_id);
                    }
                    ev.insert("allow".into(), json!(false));
                    ev.insert("why".into(), json!("answered in the tab"));
                    (409, json!({ "error": "that question is no longer open in the tab" }))
                }
                Err(TabAnswer::Other(e)) => {
                    // still open: the user may try again (409, as Python's api)
                    if let Some(rt) = st.rt.get_mut(cid) {
                        rt.tab_answered.remove(&held_id);
                        rt.pending.insert(rid, ask);
                        rt.live_ver += 1;
                    }
                    self.cond.notify_all();
                    return (409, json!({ "error": e }));
                }
            };
            if let Some(chat) = st.store.chats.get_mut(cid) {
                chat.log.emit(ev);
            }
            self.cond.notify_all();
            return out;
        }
        // the picks of an AskUserQuestion go into its input, as Claude wants them
        let answers: Option<Map<String, Value>> = body.get("answers").and_then(|v| v.as_object()).map(|m| {
            m.iter()
                .map(|(k, v)| {
                    let joined = match v.as_array() {
                        Some(list) => json!(list
                            .iter()
                            .map(|x| x.as_str().map(str::to_string).unwrap_or_else(|| x.to_string()))
                            .collect::<Vec<_>>()
                            .join(", ")),
                        None => v.clone(),
                    };
                    (k.clone(), joined)
                })
                .collect()
        });
        let decision = if allow {
            let mut inp = ask.input.as_object().cloned().unwrap_or_default();
            if let Some(ref a) = answers {
                inp.insert("answers".into(), Value::Object(a.clone()));
            }
            let mut r = json!({ "behavior": "allow", "updatedInput": inp });
            let always = body.get("always").and_then(|v| v.as_bool()) == Some(true);
            if always && ask.suggest.as_array().is_some_and(|a| !a.is_empty()) {
                r["updatedPermissions"] = ask.suggest.clone();
            }
            r
        } else {
            let reason = if msg.is_empty() { "The user said no.".to_string() } else { msg };
            json!({ "behavior": "deny", "message": reason })
        };
        let resp = json!({
            "type": "control_response",
            "response": { "subtype": "success", "request_id": rid, "response": decision }
        });
        if let Some(ref mut stdin) = rt.proc_stdin {
            if let Ok(line) = serde_json::to_string(&resp) {
                let _ = writeln!(stdin, "{line}");
                let _ = stdin.flush();
            }
        }
        // the "answered" event keeps what was picked, so the card still shows it
        let mut ev = Map::new();
        ev.insert("t".into(), json!("answered"));
        ev.insert("rid".into(), json!(rid));
        ev.insert("allow".into(), json!(allow));
        if allow {
            if let Some(a) = body.get("answers").filter(|v| v.is_object()) {
                ev.insert("answers".into(), a.clone());
            }
        }
        if let Some(chat) = st.store.chats.get_mut(cid) {
            chat.log.emit(ev);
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
        if let Err(bad) = self.edit_tab(cid, body) {
            return bad;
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

    /// The login, model and thinking effort of a chat that is a tab
    /// (Python's _edit_tab): the GUI restarts the tab's AI on the same
    /// conversation, once for all. Grok's are set in its tab. Codex's and
    /// Antigravity's model lists live in the GUI, which checks them.
    fn edit_tab(&self, cid: &str, body: &Value) -> Result<(), (u16, Value)> {
        let tab = {
            let st = self.inner.lock().unwrap();
            match st.store.chats.get(cid) {
                Some(c) if c.mirrored() => c.meta.get("tab").cloned().unwrap_or(Value::Null),
                _ => return Ok(()),
            }
        };
        let cli = tab.get("cli").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).unwrap_or("claude").to_string();
        let now = |k: &str| tab.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        // what changes: (key, new value)
        let mut ask = Map::new();
        for k in ["account", "model", "effort"] {
            let Some(v) = body.get(k) else { continue };
            let Some(v) = v.as_str() else {
                return Err((400, json!({ "error": "model and effort are names" })));
            };
            // Claude's tab keeps the full model id and the form names its
            // family; agy's id ends in its effort (gemini-x-high), and the
            // form names the two apart (Python's model_alias, agy_split)
            let cur = match (k, cli.as_str()) {
                ("model", "claude") => {
                    MODELS.iter().find(|a| !a.is_empty() && now("model").contains(**a)).copied().unwrap_or("").to_string()
                }
                ("model", "agy") => agy_split(&now("model")).0,
                ("effort", "agy") if now("effort").is_empty() => agy_split(&now("model")).1,
                _ => now(k),
            };
            if v != cur {
                ask.insert(k.into(), json!(v));
            }
        }
        if ask.is_empty() {
            return Ok(());
        }
        // "" is the default login (Python _edit_tab)
        if let Some(a) = ask.get("account").and_then(|v| v.as_str()).filter(|a| !a.is_empty()) {
            if matches!(cli.as_str(), "claude" | "codex") {
                let (claude, codex) = self.usage.logins();
                let have = if cli == "codex" { codex } else { claude };
                if !have.iter().any(|(n, _)| n == a) {
                    // a folder with no program in it: a login never finished
                    let bin = self.bridge.share_dir().join(format!("{cli}-accounts")).join(a).join("bin").join(&cli);
                    if !a.contains('/') && !a.starts_with('.') && bin.parent().and_then(|b| b.parent()).is_some_and(|d| d.is_dir()) {
                        return Err((400, json!({ "error": format!(
                            "{} account “{a}” is not set up: {} is missing or cannot run. Add the account again in Settings > AI.",
                            ai_label(&cli), bin.display()
                        ) })));
                    }
                    return Err((400, json!({ "error": format!("no such {} account", ai_label(&cli)) })));
                }
            }
        }
        match cli.as_str() {
            "claude" => {
                if ask.get("model").and_then(|v| v.as_str()).is_some_and(|m| !MODELS.contains(&m)) {
                    return Err((400, json!({ "error": "no such model" })));
                }
                if ask.get("effort").and_then(|v| v.as_str()).is_some_and(|e| !EFFORTS.contains(&e)) {
                    return Err((400, json!({ "error": "that model has no such effort" })));
                }
            }
            "codex" => {
                let (m, e) = (ask.get("model").and_then(|v| v.as_str()), ask.get("effort").and_then(|v| v.as_str()));
                if m.is_some() || e.is_some() {
                    if let Some(err) = codex_edit_error(&self.usage.codex_models(), &now("model"), m, e) {
                        return Err((400, json!({ "error": err })));
                    }
                }
            }
            "agy" => {
                if ask.contains_key("account") {
                    return Err((400, json!({ "error": "an Antigravity tab's login is set in the tab" })));
                }
                // agy takes model and effort together
                let (m, e) = agy_split(&now("model"));
                let e = if now("effort").is_empty() { e } else { now("effort") };
                ask.entry("model").or_insert_with(|| json!(m));
                ask.entry("effort").or_insert_with(|| json!(e));
                // the pair must be one agy lists, as for a new tab
                let pick = |k: &str| ask.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
                if let Some(err) = model_row_error(&self.usage.agy_models_wait(), &pick("model"), &pick("effort")) {
                    return Err((400, json!({ "error": err })));
                }
            }
            other => {
                return Err((400, json!({ "error": format!("a {} tab's login and model are set in the tab", ai_label(other)) })));
            }
        }
        let tid = now("id");
        let (code, out) = if ask.contains_key("model") || ask.contains_key("effort") {
            self.bridge.tab_ops("model", Some(&tid), &Value::Object(ask.clone()))
        } else {
            self.bridge.tab_ops("account", Some(&tid), &Value::Object(ask.clone()))
        };
        if code != 200 {
            return Err((code, out));
        }
        let mut st = self.inner.lock().unwrap();
        if let Some(c) = st.store.chats.get_mut(cid) {
            if let Some(t) = c.meta.get_mut("tab").and_then(|v| v.as_object_mut()) {
                for (k, v) in ask {
                    t.insert(k, v); // the next answer says the full model name
                }
            }
            let _ = Self::save_meta(&c.log.dir, &c.meta);
        }
        Ok(())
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
        // it leaves every group it was in, which says so (Python's Group.member_deleted)
        for g in st.store.groups.values_mut() {
            if g.member_ids().iter().any(|m| m == cid) {
                Self::leave_group(g, cid, "was deleted and left the group");
                g.meta.insert("briefed".into(), json!([]));
                let _ = Self::save_meta(&g.log.dir, &g.meta);
            }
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

    /// Everyone in the group hears it, unless it starts with @name (one or
    /// more, with commas or not): then only those (Python's Group.send).
    /// A member that has not heard the group yet is briefed first.
    fn send_group(self: &Arc<Self>, gid: &str, body: &Value) -> (u16, Value) {
        let text = text_field(body, "text").trim().to_string();
        if text.is_empty() || text.chars().count() > MAX_SEND {
            return (400, json!({ "error": "write something (not too long) first" }));
        }
        let (targets, msg) = {
            let mut guard = self.inner.lock().unwrap();
            let st = &mut *guard;
            let Some(g) = st.store.groups.get_mut(gid) else {
                return (404, json!({ "error": "no such group" }));
            };
            g.hops = 0;
            g.paused = false;
            let members: Vec<(String, String)> = g
                .member_ids()
                .into_iter()
                .filter(|m| st.store.chats.contains_key(m))
                .map(|m| (g.alias_of(&m), m))
                .collect();
            let mut targets: Vec<(String, String)> = Vec::new();
            let mut rest = text.as_str();
            while let Some((name, used)) = leading_name(rest) {
                let Some(hit) = members.iter().find(|(a, _)| a.to_lowercase() == name.to_lowercase()) else {
                    break;
                };
                if !targets.iter().any(|(_, m)| m == &hit.1) {
                    targets.push(hit.clone());
                }
                rest = &rest[used..];
            }
            if targets.is_empty() {
                targets = members;
                rest = &text;
            }
            if targets.is_empty() {
                return (500, json!({ "error": "this group has no chats" }));
            }
            let reply = body.get("reply").and_then(|v| v.as_u64()).and_then(|seq| g.log.quote(seq));
            let mut ev = Self::event("user", json!({
                "text": text,
                "to": targets.iter().map(|(a, _)| a.clone()).collect::<Vec<_>>(),
            }));
            if let Some(r) = &reply {
                ev.insert("reply".into(), r.clone());
            }
            g.log.emit(ev);
            self.cond.notify_all();
            let msg = quoted(reply.as_ref(), if rest.is_empty() { &text } else { rest });
            (targets, msg)
        };
        for (_, cid) in targets {
            self.group_deliver(gid, &cid, "user", &msg);
        }
        (200, json!({ "ok": true }))
    }

    fn stop_group(self: &Arc<Self>, gid: &str) -> (u16, Value) {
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

    /// Chats join or leave (Python's Group.change_members). The others keep
    /// their names; everyone is briefed again at the next message, so they
    /// all hear who is in the room now.
    fn change_group_members(&self, gid: &str, body: &Value) -> (u16, Value) {
        let ids = |key: &str| -> Vec<String> {
            let mut out: Vec<String> = Vec::new();
            for v in body.get(key).and_then(|v| v.as_array()).into_iter().flatten() {
                if let Some(s) = v.as_str() {
                    if !out.iter().any(|x| x == s) {
                        out.push(s.to_string());
                    }
                }
            }
            out
        };
        let mut guard = self.inner.lock().unwrap();
        let st = &mut *guard;
        let Some(g) = st.store.groups.get_mut(gid) else {
            return (404, json!({ "error": "no such group" }));
        };
        let members = g.member_ids();
        let add: Vec<String> = ids("add").into_iter().filter(|i| !members.contains(i)).collect();
        let remove: Vec<String> = ids("remove").into_iter().filter(|i| members.contains(i)).collect();
        if add.iter().any(|i| !st.store.chats.contains_key(i)) {
            return (400, json!({ "error": "no such chat" }));
        }
        if members.len() + add.len() < 2 + remove.len() {
            return (400, json!({ "error": "a group needs at least two chats: delete the group instead" }));
        }
        for cid in &remove {
            Self::leave_group(g, cid, "was taken out of the group");
        }
        for cid in &add {
            let title = st.store.chats[cid].meta.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let used: HashSet<String> = g
                .meta
                .get("alias")
                .and_then(|v| v.as_object())
                .map(|a| a.values().filter_map(|v| v.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            let base = slug(&title);
            let (mut name, mut n) = (base.clone(), 2);
            while used.contains(&name) {
                name = format!("{base}-{n}");
                n += 1;
            }
            if let Some(a) = g.meta.entry("alias").or_insert_with(|| json!({})).as_object_mut() {
                a.insert(cid.clone(), json!(name));
            }
            if let Some(m) = g.meta.entry("members").or_insert_with(|| json!([])).as_array_mut() {
                m.push(json!(cid));
            }
            g.log.emit(Self::event("notice", json!({ "text": format!("{name} joined the group.") })));
        }
        g.meta.insert("briefed".into(), json!([]));
        let _ = Self::save_meta(&g.log.dir, &g.meta);
        let summary = Self::group_summary_locked(st, &st.store.groups[gid]);
        self.cond.notify_all();
        (200, json!({ "group": summary }))
    }

    /// A chat leaves a group, which says so: "<name> <why>." (Python's
    /// Group._leave). The caller saves the group.
    fn leave_group(g: &mut GroupRecord, cid: &str, why: &str) {
        let name = g
            .meta
            .get_mut("alias")
            .and_then(|v| v.as_object_mut())
            .and_then(|a| a.remove(cid))
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_else(|| cid.to_string());
        if let Some(arr) = g.meta.get_mut("members").and_then(|v| v.as_array_mut()) {
            arr.retain(|v| v.as_str() != Some(cid));
        }
        g.log.emit(Self::event("notice", json!({ "text": format!("{name} {why}.") })));
    }

    /// Spawn headless Claude process for a non-mirrored chat and stream its JSONL stdout.
    /// A new headless claude may start: with max_running of them alive
    /// already, the one idle longest stops; with none idle, it may not
    /// (Python's make_room). A token and memory safeguard.
    fn make_room(&self, cid: &str) -> Result<(), String> {
        let mut st = self.inner.lock().unwrap();
        let live: Vec<(&String, &ChatRuntime)> =
            st.rt.iter().filter(|(id, r)| id.as_str() != cid && r.proc_pid.is_some()).collect();
        if live.len() < self.max_running.load(Ordering::Relaxed) {
            return Ok(());
        }
        let Some(idle) = live.iter().filter(|(_, r)| r.state == "idle").min_by_key(|(_, r)| r.last_used).map(|(id, _)| (*id).clone())
        else {
            return Err("too many chats are busy; stop one first".to_string());
        };
        Self::stop_process_locked(st.rt.get_mut(&idle));
        Ok(())
    }

    /// How many headless claudes may run at once (tests).
    pub fn set_max_running(&self, n: usize) {
        self.max_running.store(n, Ordering::Relaxed);
    }

    /// Stop each headless claude idle for longer than `idle`; the next
    /// message starts it again (Python's _reap). How many stopped.
    pub fn reap_idle(&self, idle: Duration) -> usize {
        let mut st = self.inner.lock().unwrap();
        let mut n = 0;
        for r in st.rt.values_mut() {
            if r.proc_pid.is_some() && r.state == "idle" && r.last_used.is_none_or(|t| t.elapsed() > idle) {
                Self::stop_process_locked(Some(r));
                n += 1;
            }
        }
        if n > 0 {
            self.cond.notify_all();
        }
        n
    }

    /// Once a headless claude has started: a thread that gives back the
    /// processes of chats idle for IDLE_STOP (Python's start_reaper).
    fn start_reaper(self: &Arc<Self>) {
        if self.reaper_on.swap(true, Ordering::Relaxed) {
            return;
        }
        let me: Weak<Self> = Arc::downgrade(self);
        thread::spawn(move || loop {
            thread::sleep(REAP_EVERY);
            let Some(svc) = me.upgrade() else { return };
            svc.reap_idle(IDLE_STOP);
        });
    }

    pub fn spawn_claude_arc(self: &Arc<Self>, cid: &str) -> Result<(), String> {
        self.make_room(cid)?;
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
            .env("TABIT_OWNER", self.owner())
            .env("TABIT_CHAT_ID", cid)
            .env("TABIT_SESSION", session_id)
            // `tabit-tabs send` waits for the user's yes; Bash's default 2
            // minutes would kill it first, and a late Allow would type anyway
            .env(
                "BASH_DEFAULT_TIMEOUT_MS",
                std::env::var("BASH_DEFAULT_TIMEOUT_MS")
                    .unwrap_or_else(|_| ((ASK_WAIT.as_secs() + 60) * 1000).to_string()),
            )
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
            rt.last_used = Some(Instant::now());
        }
        self.start_reaper();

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
                    if let Some((rid, tool, input, suggest, use_id)) = ask_of(&msg) {
                        // the card the page draws, as Python's Chat._read builds it
                        let mut ev = Map::new();
                        ev.insert("t".into(), json!("ask"));
                        ev.insert("rid".into(), json!(rid));
                        ev.insert("tool".into(), json!(tool));
                        ev.insert("id".into(), json!(use_id));
                        ev.insert("summary".into(), json!(tool_summary(&input)));
                        let pretty = serde_json::to_string_pretty(&input).unwrap_or_default();
                        ev.insert("detail".into(), json!(cut(&pretty, KEEP_TEXT)));
                        let can_remember = suggest.as_array().is_some_and(|a| !a.is_empty());
                        ev.insert("can_remember".into(), json!(can_remember));
                        if let Some(cmd) = input.get("command").and_then(|v| v.as_str()).filter(|_| tool == "Bash") {
                            let what = input.get("description").and_then(|v| v.as_str()).unwrap_or("");
                            let free = input.get("dangerouslyDisableSandbox").and_then(|v| v.as_bool()) == Some(true);
                            ev.insert("about".into(), about(cmd, what, if free { "It wants to run outside the sandbox." } else { "" }, false));
                        }
                        if tool == "ExitPlanMode" {
                            if let Some(plan) = input.get("plan").and_then(|v| v.as_str()) {
                                ev.insert("plan".into(), json!(cut(plan, 20_000)));
                            }
                        }
                        if tool == "AskUserQuestion" {
                            if let Some(qs) = input.get("questions").filter(|v| v.is_array()) {
                                ev.insert("questions".into(), qs.clone());
                            }
                        }
                        let mut st = svc.inner.lock().unwrap();
                        if let Some(r) = st.rt.get_mut(&chat_id) {
                            r.pending.insert(
                                rid,
                                PendingAsk { ev: Value::Object(ev.clone()), input, suggest, ..PendingAsk::default() },
                            );
                        }
                        // Claude is silent while it waits: the event is what wakes the page
                        if let Some(chat) = st.store.chats.get_mut(&chat_id) {
                            chat.log.emit(ev);
                        }
                        svc.cond.notify_all();
                        continue;
                    }
                    if msg.get("type").and_then(|v| v.as_str()) == Some("control_cancel_request") {
                        let rid = msg.get("request_id").and_then(|v| v.as_str()).unwrap_or("");
                        let mut st = svc.inner.lock().unwrap();
                        let gone = st
                            .rt
                            .get_mut(&chat_id)
                            .and_then(|r| r.pending.remove(rid))
                            .is_some();
                        if gone {
                            if let Some(chat) = st.store.chats.get_mut(&chat_id) {
                                let mut ev = Map::new();
                                ev.insert("t".into(), json!("answered"));
                                ev.insert("rid".into(), json!(rid));
                                ev.insert("allow".into(), json!(false));
                                ev.insert("why".into(), json!("cancelled"));
                                chat.log.emit(ev);
                            }
                        }
                        svc.cond.notify_all();
                        continue;
                    }

                    let events = translate(&msg);
                    if events.is_empty() {
                        continue;
                    }
                    let mut heard: Vec<(String, String, String)> = Vec::new();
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
                                    r.last_used = Some(Instant::now()); // idle from now (Python's note_idle)
                                    r.owners.pop_front(); // the next answer is the next message's
                                    if let Some((key, qtxt)) = r.queued.pop_front() {
                                        let sent = r.proc_stdin.as_mut().is_some_and(|stdin| {
                                            let msg_val = json!({
                                                "type": "user",
                                                "message": { "role": "user", "content": qtxt },
                                            });
                                            serde_json::to_string(&msg_val).is_ok_and(|line| {
                                                writeln!(stdin, "{line}").is_ok() && stdin.flush().is_ok()
                                            })
                                        });
                                        if sent {
                                            r.state = "working".to_string();
                                            let o = r.queued_owner.remove(&key);
                                            r.owners.push_back(o);
                                            next_queued = Some(qtxt);
                                        } else {
                                            r.queued.push_front((key, qtxt)); // kept: the next try sends it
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
                                    if let Some(Value::Object(m)) = next_queued.as_deref().map(typed_event) {
                                        c.log.emit(m);
                                    }
                                }
                            }
                            _ => {
                                // what Claude says while it answers a group shows there too
                                let kind = ev.get("t").and_then(|v| v.as_str()).unwrap_or("");
                                let quiet = ev.get("note").and_then(|v| v.as_bool()) == Some(true)
                                    || ev.get("unsent").and_then(|v| v.as_bool()) == Some(true);
                                if matches!(kind, "text" | "error") && !quiet {
                                    let owner = st.rt.get(&chat_id).and_then(|r| r.owners.front().cloned()).flatten();
                                    if let Some(gid) = owner {
                                        let text = ev.get("text").and_then(|v| v.as_str()).unwrap_or("");
                                        heard.push((gid, kind.to_string(), text.to_string()));
                                    }
                                }
                                if let Some(c) = st.store.chats.get_mut(&chat_id) {
                                    if let Some(m) = ev.as_object() {
                                        c.log.emit(m.clone());
                                    }
                                }
                            }
                        }
                    }
                    svc.cond.notify_all();
                    drop(st);
                    for (gid, kind, text) in heard {
                        svc.group_hears(&gid, &chat_id, &kind, &text);
                    }
                }
                let _ = child.wait();
                let mut st = svc.inner.lock().unwrap();
                let mut lost = 0;
                let mut stopped = Vec::new();
                if let Some(r) = st.rt.get_mut(&chat_id) {
                    // a newer Claude (reload, settings) runs already: its
                    // stdin, queue and questions are not this one's to clear
                    if r.proc_pid.is_none() || r.proc_pid == Some(pid) {
                        r.proc_stdin = None;
                        r.proc_pid = None;
                        r.state = "idle".to_string();
                        lost = r.queued.len();
                        r.queued.clear();
                        r.queued_owner.clear();
                        r.owners.clear(); // a new Claude answers nothing of this one's

                        // its open questions can no longer be answered (Python's _died)
                        stopped = r.pending.iter().filter(|(_, p)| !p.from_tab()).map(|(k, _)| k.clone()).collect();
                        for k in &stopped {
                            r.pending.remove(k);
                        }
                        r.live_ver += 1;
                    }
                }
                if let Some(c) = st.store.chats.get_mut(&chat_id) {
                    for rid in stopped {
                        let mut ev = Map::new();
                        ev.insert("t".into(), json!("answered"));
                        ev.insert("rid".into(), json!(rid));
                        ev.insert("allow".into(), json!(false));
                        ev.insert("why".into(), json!("stopped"));
                        c.log.emit(ev);
                    }
                    if lost > 0 {
                        let mut ev = Map::new();
                        ev.insert("t".into(), json!("error"));
                        ev.insert(
                            "text".into(),
                            json!(format!("Claude ended: {lost} waiting message(s) did not go. Send them again.")),
                        );
                        c.log.emit(ev);
                    }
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

/// An agy model id split into its model and its effort, as Python's
/// agy_split: "gemini-4-neon-high" is ("gemini-4-neon", "high").
pub(crate) fn agy_split(model: &str) -> (String, String) {
    for e in ["low", "medium", "high", "xhigh", "max"] {
        if let Some(m) = model.strip_suffix(e).and_then(|m| m.strip_suffix('-')) {
            if !m.is_empty() {
                return (m.to_string(), e.to_string());
            }
        }
    }
    (model.to_string(), String::new())
}

/// The efforts a Codex or agy model row takes.
fn row_efforts(row: &Value) -> Vec<&str> {
    row.get("efforts").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default()
}

/// Model `m` with effort `e` checked against a Codex or agy model list
/// (a new tab's model, and an agy tab's edit): why not, or None.
fn model_row_error(rows: &[Value], m: &str, e: &str) -> Option<&'static str> {
    match rows.iter().find(|r| r.get("name").and_then(|v| v.as_str()) == Some(m)) {
        None => Some("no such model"),
        Some(r) if !row_efforts(r).contains(&e) => Some("that model has no such effort"),
        Some(_) => None,
    }
}

/// Python `_edit_tab` for a Codex tab: a new `model` must be one Codex
/// lists; a new `effort` one the model it will run takes (`now` when the
/// model stays), or any listed effort when that model is not listed.
fn codex_edit_error(rows: &[Value], now: &str, model: Option<&str>, effort: Option<&str>) -> Option<&'static str> {
    let named = |m: &str| rows.iter().find(|r| r.get("name").and_then(|v| v.as_str()) == Some(m));
    if model.is_some_and(|m| named(m).is_none()) {
        return Some("no such model");
    }
    let e = effort?;
    let ok = match named(model.unwrap_or(now)) {
        Some(r) => row_efforts(r).contains(&e),
        None => e.is_empty() || rows.iter().any(|r| row_efforts(r).contains(&e)),
    };
    (!ok).then_some("that model has no such effort")
}

/// The `.jsonl` files next to `path`, newest first, `path` itself left out.
fn newest_siblings(path: &Path, limit: usize) -> Vec<PathBuf> {
    let Some(dir) = path.parent() else {
        return Vec::new();
    };
    let mut files: Vec<(SystemTime, PathBuf)> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl") && p != path)
        .filter_map(|p| Some((fs::metadata(&p).ok()?.modified().ok()?, p)))
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    files.into_iter().take(limit).map(|(_, p)| p).collect()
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


/// The tabs a message calls at its start: "@a @b, text" or "@a: text".
/// Returns ([(name, chat id)], the rest). A name must be a tab's @name; an
/// @word followed by `.`, `/` or `\` and more text is a file, not a name
/// (Python's NAME_END).
fn leading_tab_names(text: &str, names: &HashMap<String, String>) -> (Vec<(String, String)>, String) {
    let is_name = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
    let mut called: Vec<(String, String)> = Vec::new();
    let mut rest = text;
    loop {
        let s = rest.trim_start_matches(|c: char| c.is_whitespace() || c == ',');
        let Some(after) = s.strip_prefix('@') else {
            break;
        };
        let end = after.find(|c: char| !is_name(c)).unwrap_or(after.len());
        let (word, tail) = after.split_at(end);
        let mut chars = tail.chars();
        if let (Some(c), Some(next)) = (chars.next(), chars.next()) {
            if matches!(c, '.' | '/' | '\\') && !next.is_whitespace() {
                break;
            }
        }
        let Some(target) = (!word.is_empty()).then(|| names.get(&word.to_lowercase())).flatten() else {
            break;
        };
        let pair = (word.to_lowercase(), target.clone());
        if !called.contains(&pair) {
            called.push(pair);
        }
        rest = tail.trim_start_matches(|c: char| c.is_whitespace() || c == ',' || c == ':');
    }
    (called, rest.to_string())
}

#[cfg(test)]
mod leading_name_tests {
    use super::*;

    #[test]
    fn an_edited_codex_model_and_effort_are_checked_as_python_does() {
        let rows = vec![
            json!({ "name": "", "label": "default", "efforts": [""] }),
            json!({ "name": "gpt-5.6", "efforts": ["", "low", "high"] }),
            json!({ "name": "gpt-mini", "efforts": ["", "medium"] }),
        ];
        assert_eq!(codex_edit_error(&rows, "", Some("gpt-9"), None), Some("no such model"));
        assert_eq!(codex_edit_error(&rows, "", Some("gpt-5.6"), None), None);
        // the effort is checked against the model it will run
        assert_eq!(codex_edit_error(&rows, "", Some("gpt-5.6"), Some("medium")), Some("that model has no such effort"));
        assert_eq!(codex_edit_error(&rows, "gpt-mini", None, Some("medium")), None);
        assert_eq!(codex_edit_error(&rows, "gpt-5.6", None, Some("medium")), Some("that model has no such effort"));
        // a model no longer listed: any effort Codex lists, or ""
        assert_eq!(codex_edit_error(&rows, "gpt-old", None, Some("medium")), None);
        assert_eq!(codex_edit_error(&rows, "gpt-old", None, Some("")), None);
        assert_eq!(codex_edit_error(&rows, "gpt-old", None, Some("max")), Some("that model has no such effort"));
        // the same row match as a new tab
        assert_eq!(model_row_error(&rows, "gpt-5.6", "high"), None);
        assert_eq!(model_row_error(&rows, "gpt-5.6", "max"), Some("that model has no such effort"));
        assert_eq!(model_row_error(&[], "gpt-5.6", ""), Some("no such model"));
    }

    #[test]
    fn leading_names_are_read_like_python() {
        let names: HashMap<String, String> =
            [("ben".to_string(), "c1".to_string()), ("amy".to_string(), "c2".to_string())].into();
        let (c, r) = leading_tab_names("@ben, @Amy: look at this", &names);
        assert_eq!(c, vec![("ben".into(), "c1".into()), ("amy".into(), "c2".into())]);
        assert_eq!(r, "look at this");
        assert!(leading_tab_names("hi @ben", &names).0.is_empty());
        assert!(leading_tab_names("@nobody hi", &names).0.is_empty());
        // a file, not a name
        assert!(leading_tab_names("@ben/notes.md says hi", &names).0.is_empty());
        let (c, r) = leading_tab_names("@ben. hi", &names);
        assert_eq!((c.len(), r.as_str()), (1, ". hi"));
        let (c, r) = leading_tab_names("@ben @ben hi", &names);
        assert_eq!((c.len(), r.as_str()), (1, "hi"));
    }

    #[test]
    fn account_colors_persist_and_validate() {
        assert_eq!(normalize_hex6(" #AbC123 ").as_deref(), Some("#abc123"));
        assert_eq!(normalize_hex6("#12345"), None);
        assert_eq!(normalize_hex6("red"), None);
        assert_eq!(valid_account_key(" claude/Personal ").as_deref(), Some("claude/Personal"));
        assert_eq!(valid_account_key("  "), None);
        assert_eq!(valid_account_key("bad\nkey"), None);

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!(
            "tabit-acct-colors-{}-{nanos}",
            std::process::id()
        ));
        let bridge = crate::bridge::mock::MockBridge::new(base.clone());
        let b: Arc<dyn TabitBridge> = bridge;
        let svc = ChatService::new(Arc::clone(&b), base.join("s.sock"), String::new());

        let (code, body) = svc.handle_chats_api("GET", &[], &json!({}));
        assert_eq!(code, 200);
        assert_eq!(body["account_colors"], json!({}));

        let (code, _) = svc.handle_chats_api(
            "POST",
            &["account-colors"],
            &json!({ "account": "claude/Personal", "color": "not-a-color" }),
        );
        assert_eq!(code, 400);

        let (code, _) = svc.handle_chats_api(
            "POST",
            &["account-colors"],
            &json!({ "account": "", "color": "#e3008c" }),
        );
        assert_eq!(code, 400);

        let (code, res) = svc.handle_chats_api(
            "POST",
            &["account-colors"],
            &json!({ "account": "claude/Personal", "color": "#E3008C" }),
        );
        assert_eq!(code, 200);
        assert_eq!(res["account_colors"], json!({ "claude/Personal": "#e3008c" }));

        let (code, listing) = svc.handle_chats_api("GET", &[], &json!({}));
        assert_eq!(code, 200);
        assert_eq!(
            listing["account_colors"],
            json!({ "claude/Personal": "#e3008c" })
        );

        let svc2 = ChatService::new(Arc::clone(&b), base.join("s.sock"), String::new());
        let (code, got) = svc2.handle_chats_api("GET", &["account-colors"], &json!({}));
        assert_eq!(code, 200);
        assert_eq!(got["account_colors"], json!({ "claude/Personal": "#e3008c" }));

        let (code, res) = svc2.handle_chats_api(
            "POST",
            &["account-colors"],
            &json!({ "account": "claude/Personal", "color": Value::Null }),
        );
        assert_eq!(code, 200);
        assert_eq!(res["account_colors"], json!({}));

        // Cap enforcement at MAX_ACCOUNT_COLORS (256).
        for i in 0..MAX_ACCOUNT_COLORS {
            let (c, _) = svc2.handle_chats_api(
                "POST",
                &["account-colors"],
                &json!({ "account": format!("claude/k{i}"), "color": "#112233" }),
            );
            assert_eq!(c, 200);
        }
        let (c, _) = svc2.handle_chats_api(
            "POST",
            &["account-colors"],
            &json!({ "account": "claude/overflow", "color": "#112233" }),
        );
        assert_eq!(c, 400);

        let _ = fs::remove_dir_all(&base);
    }
}
