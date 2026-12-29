//! Decoupled bridge interface between `tabit-server` (HTTP / Chat / SSE)
//! and the desktop GUI or headless test harness.

use crate::desk::{DeskFrame, DeskInput, DeskLive};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub trait TabitBridge: Send + Sync {
    /// Snapshot for `GET /api/status` and `/api/events` SSE loop.
    fn snapshot(&self) -> Result<Value, (u16, Value)>;

    /// Terminal screen capture (`GET /api/tabs/<id>/screen`).
    fn tab_screen(
        &self,
        id: &str,
        color: bool,
        back: usize,
        cols: Option<u16>,
        rows: Option<u16>,
    ) -> (u16, Value);

    /// Input/state action (`send`, `key`, `type`, `ack`).
    fn tab_act(&self, id: &str, op: &str, body: &Value) -> (u16, Value);

    /// Tab/group management (`new`, `close`, `group`, `move`, `rename`, `account`, `groupop`).
    fn tab_manage(&self, op: &str, target: Option<&str>, body: &Value) -> (u16, Value);

    /// Settings/admin operations (`state`, `set`, `update-check`, `update`, `restart`, `uploads-clean`, `login-*`).
    fn admin(&self, op: &str, body: &Value) -> (u16, Value);

    /// Serial ports and connect defaults for `GET /api/new-options`.
    fn new_options(&self) -> Value;

    /// Chat-to-tab operations (`groups`, `new`, `rename`, `close`, `send`, `wake`, `hook`, `sessions`, `clack`,
    /// `screen_ansi`: a tmux AI tab's screen with colours, read only, "" when typing from the phone is off).
    fn tab_ops(&self, op: &str, target: Option<&str>, body: &Value) -> (u16, Value);

    /// Whether phone/remote typing, chat commands, uploads, and tab management are enabled.
    fn send_enabled(&self) -> bool;

    /// Whether `/api/file` read-only document/image access is enabled.
    fn files_enabled(&self) -> bool;

    /// Whether Tabit Chat shows the chats of the user's other computers.
    fn computers_enabled(&self) -> bool {
        true
    }

    fn share_dir(&self) -> PathBuf;
    fn asset_dir(&self) -> PathBuf {
        self.share_dir()
    }
    fn upload_dir(&self) -> PathBuf;
    fn config_dir(&self) -> PathBuf;
    fn planner_file(&self) -> PathBuf;
    fn planner_conf(&self) -> PathBuf;

    /// Optional SVG -> PNG rasterizer provided by GUI (`GdkPixbuf`).
    fn render_svg_png(&self, _svg_bytes: &[u8], _size: i32) -> Option<Vec<u8>> {
        None
    }

    /// Desktop view (`/api/desk/*`): None when it can be used now, else the
    /// reason the page shows (switch off, Wayland, no input library).
    fn desk_why(&self) -> Option<String> {
        Some(crate::desk::NOT_HERE.to_string())
    }

    /// `GET /api/desk/state`: the screen size in device pixels and the input
    /// method's name; 0 and "" when unknown.
    fn desk_info(&self) -> (i32, i32, String) {
        (0, 0, String::new())
    }

    /// The whole screen as JPEG, scaled to `width` (at least 320; no wider
    /// than the screen is the bridge's to clamp). Err: (status, reason).
    fn desk_frame(&self, _width: i32) -> Result<DeskFrame, (u16, String)> {
        Err((403, crate::desk::NOT_HERE.to_string()))
    }

    /// What changed on the screen since the picture named `have`, waiting up
    /// to `wait` for a change; the whole screen when `have` is not known (any
    /// more). None: nothing changed.
    fn desk_live(&self, _have: &str, _wait: Duration) -> Result<Option<DeskLive>, (u16, String)> {
        Err((403, crate::desk::NOT_HERE.to_string()))
    }

    /// Send a tap, scroll, text or key to the screen. Ok: the typed chars
    /// the keyboard layout has no key for; of a tap on a Mac, which way it
    /// went ("dock", "mouse", "no-dock"). Err: (status, reason), never the
    /// typed text.
    fn desk_input(&self, _input: &DeskInput) -> Result<String, (u16, String)> {
        Err((403, crate::desk::NOT_HERE.to_string()))
    }
}

pub mod mock {
    use super::*;
    use crate::desk::DeskPart;

    #[derive(Debug, Clone)]
    pub struct MockTab {
        pub id: String,
        pub title: String,
        pub sub: String,
        pub kind: String,
        pub ai_status: String,
        pub group: String,
        pub transcript: String,
        pub lines: Vec<String>,
    }

    pub struct MockBridge {
        pub send_on: bool,
        pub files_on: bool,
        /// Off: a test never asks the real Tailscale of the computer it runs on.
        pub computers_on: std::sync::atomic::AtomicBool,
        pub share: PathBuf,
        pub uploads: PathBuf,
        pub config: PathBuf,
        pub planner_md: PathBuf,
        pub planner_json: PathBuf,
        pub tabs: Mutex<HashMap<String, MockTab>>,
        pub sent: Mutex<Vec<(String, String, String)>>,
        /// Every tab op asked but hook, list_ai and groups: (op, tab id, body).
        pub ops: Mutex<Vec<(String, String, Value)>>,
        /// What bg_list gives, in the GUI's shape (Python's _bg_task_items).
        pub bg_tasks: Mutex<Vec<Value>>,
        /// What bg_stop answers.
        pub bg_stop_reply: Mutex<(u16, Value)>,
        /// What the `accounts` op answers: the extra logins found on disk,
        /// `{"claude": [{"name", "cli"}], "codex": [...]}`.
        pub accounts: Mutex<Value>,
        /// Canned answers of the usage ops (`auth`, `claude_usage`,
        /// `grok_usage`, `agy_usage`, `agy_models`, `codex_models`), by op;
        /// an op with none answers 404, as a bridge that cannot tell.
        pub usage_answers: Mutex<HashMap<String, (u16, Value)>>,
        /// Every usage op asked, `accounts` included: (op, body).
        pub usage_asks: Mutex<Vec<(String, Value)>>,
        /// Tab id -> (cli, account) list_ai reports; claude and "" when unset.
        pub tab_logins: Mutex<HashMap<String, (String, String)>>,
        /// Tab id -> its screen with colours, as `screen_ansi` gives it.
        pub screen_ansi: Mutex<HashMap<String, String>>,
        /// How many times `screen_ansi` was asked.
        pub screen_ansi_asks: Mutex<usize>,
        /// Why the desktop view cannot be used; None: it can. Off at first,
        /// as the setting.
        pub desk_why: Mutex<Option<String>>,
        /// The picture every frame gives (a 1920x1080 screen).
        pub desk_jpeg: Mutex<Vec<u8>>,
        /// Every frame width asked.
        pub desk_frames: Mutex<Vec<i32>>,
        /// Every `desk_live` asked: what the page has, and the wait in ms.
        pub desk_lives: Mutex<Vec<(String, u64)>>,
        /// Every input sent.
        pub desk_inputs: Mutex<Vec<DeskInput>>,
    }

    /// The tab ops the chat list asks for its usage meters, logins and model lists.
    const USAGE_OPS: &[&str] = &["accounts", "auth", "claude_usage", "grok_usage", "agy_usage", "agy_models", "codex_models"];

    impl MockBridge {
        pub fn new(base: PathBuf) -> Arc<Self> {
            let share = base.join("share");
            let uploads = share.join("uploads");
            let config = base.join("config");
            let planner_md = share.join("planner.md");
            let planner_json = share.join("planner.json");
            let _ = std::fs::create_dir_all(&share);
            let _ = std::fs::create_dir_all(&uploads);
            let _ = std::fs::create_dir_all(&config);

            let mut tabs = HashMap::new();
            tabs.insert(
                "tab-1".to_string(),
                MockTab {
                    id: "tab-1".to_string(),
                    title: "claude".to_string(),
                    sub: "~/work".to_string(),
                    kind: "ai".to_string(),
                    ai_status: "idle".to_string(),
                    group: "blue".to_string(),
                    transcript: String::new(),
                    lines: vec![
                        "┌────────┬────────┐".to_string(),
                        "│項目名稱│記憶體量│".to_string(),
                        "└────────┴────────┘".to_string(),
                        "──────────────".to_string(),
                        "❯ ".to_string(),
                    ],
                },
            );
            Arc::new(Self {
                send_on: true,
                files_on: true,
                computers_on: false.into(),
                share,
                uploads,
                config,
                planner_md,
                planner_json,
                tabs: Mutex::new(tabs),
                sent: Mutex::new(Vec::new()),
                ops: Mutex::new(Vec::new()),
                bg_tasks: Mutex::new(Vec::new()),
                bg_stop_reply: Mutex::new((200, json!({ "ok": true, "stopped": [] }))),
                accounts: Mutex::new(json!({ "claude": [], "codex": [] })),
                usage_answers: Mutex::new(HashMap::new()),
                usage_asks: Mutex::new(Vec::new()),
                tab_logins: Mutex::new(HashMap::new()),
                screen_ansi: Mutex::new(HashMap::new()),
                screen_ansi_asks: Mutex::new(0),
                desk_why: Mutex::new(Some("the desktop view is off (Settings > Remote)".to_string())),
                desk_jpeg: Mutex::new(vec![0xff, 0xd8, 0xff, 0xe0, 1, 2, 3, 0xff, 0xd9]),
                desk_frames: Mutex::new(Vec::new()),
                desk_lives: Mutex::new(Vec::new()),
                desk_inputs: Mutex::new(Vec::new()),
            })
        }
    }

    impl TabitBridge for MockBridge {
        fn snapshot(&self) -> Result<Value, (u16, Value)> {
            let tabs = self.tabs.lock().unwrap();
            let list: Vec<Value> = tabs
                .values()
                .map(|t| {
                    json!({
                        "id": t.id,
                        "title": t.title,
                        "sub": t.sub,
                        "type": t.kind,
                        "group": t.group,
                        "exited": false,
                        "ai_status": t.ai_status,
                        "can_send": true,
                    })
                })
                .collect();
            Ok(json!({
                "time": 1_700_000_000u64,
                "version": tabit_core::version::APP_VERSION,
                "send": self.send_on,
                "files": self.files_on,
                "connect": false,
                "colors": ["red", "blue", "green"],
                "color_hex": {},
                "clis": ["claude"],
                "accounts": [],
                "groups": [],
                "tabs": list,
            }))
        }

        fn tab_screen(
            &self,
            id: &str,
            _color: bool,
            _back: usize,
            _cols: Option<u16>,
            _rows: Option<u16>,
        ) -> (u16, Value) {
            let tabs = self.tabs.lock().unwrap();
            let Some(t) = tabs.get(id) else {
                return (404, json!({ "error": "no such tab" }));
            };
            (
                200,
                json!({
                    "id": t.id,
                    "title": t.title,
                    "sub": t.sub,
                    "type": t.kind,
                    "ai_status": t.ai_status,
                    "can_send": true,
                    "lines": t.lines,
                }),
            )
        }

        fn tab_act(&self, id: &str, op: &str, body: &Value) -> (u16, Value) {
            if !self.send_on {
                return (403, json!({ "error": "typing from the phone is off" }));
            }
            if !self.tabs.lock().unwrap().contains_key(id) {
                return (404, json!({ "error": "no such tab" }));
            }
            let payload = body
                .get("text")
                .or_else(|| body.get("key"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if op == "send" && payload.trim().is_empty() {
                return (400, json!({ "error": "write something first" }));
            }
            self.sent
                .lock()
                .unwrap()
                .push((id.to_string(), op.to_string(), payload));
            (200, json!({ "ok": true }))
        }

        fn tab_manage(&self, op: &str, target: Option<&str>, body: &Value) -> (u16, Value) {
            if !self.send_on {
                return (403, json!({ "error": "managing tabs from the phone is off" }));
            }
            match op {
                "rename" => {
                    let Some(id) = target else {
                        return (400, json!({ "error": "missing id" }));
                    };
                    let mut tabs = self.tabs.lock().unwrap();
                    let Some(tab) = tabs.get_mut(id) else {
                        return (404, json!({ "error": "no such tab" }));
                    };
                    if let Some(name) = body.get("name").and_then(|v| v.as_str()) {
                        tab.title = name.to_string();
                    }
                    (200, json!({ "ok": true }))
                }
                _ => (200, json!({ "ok": true })),
            }
        }

        fn admin(&self, op: &str, body: &Value) -> (u16, Value) {
            if !self.send_on {
                return (403, json!({ "error": "typing from the phone is off" }));
            }
            match op {
                "state" => (
                    200,
                    json!({
                        "version": tabit_core::version::APP_VERSION,
                        "update_channel": "stable",
                        "settings": {
                            "ai_use_tmux": true,
                            "ai_claude_bypass": false,
                            "ai_fresh_on_restore": false,
                        },
                        "uploads": { "files": 0, "bytes": 0, "auto": false, "keep_days": 30 },
                        "accounts": [],
                        "login": null,
                        "update": null,
                    }),
                ),
                "set" => {
                    if !body.as_object().is_some_and(|m| !m.is_empty()) {
                        return (400, json!({ "error": "empty settings patch" }));
                    }
                    (200, json!({ "ok": true }))
                }
                _ => (404, json!({ "error": "not found" })),
            }
        }

        fn new_options(&self) -> Value {
            json!({ "serial": [], "connect": false })
        }

        fn tab_ops(&self, op: &str, target: Option<&str>, body: &Value) -> (u16, Value) {
            if USAGE_OPS.contains(&op) {
                self.usage_asks.lock().unwrap().push((op.to_string(), body.clone()));
                if op == "accounts" {
                    return (200, self.accounts.lock().unwrap().clone());
                }
                return self
                    .usage_answers
                    .lock()
                    .unwrap()
                    .get(op)
                    .cloned()
                    .unwrap_or_else(|| (404, json!({ "error": "not here" })));
            }
            if op == "screen_ansi" {
                *self.screen_ansi_asks.lock().unwrap() += 1;
                let ansi = self.screen_ansi.lock().unwrap().get(target.unwrap_or("")).cloned().unwrap_or_default();
                return (200, json!({ "ansi": ansi }));
            }
            if !matches!(op, "hook" | "hooks_all" | "list_ai" | "groups") {
                self.ops.lock().unwrap().push((op.to_string(), target.unwrap_or("").to_string(), body.clone()));
            }
            match op {
                "groups" => (200, json!({})),
                "list_ai" => {
                    let tabs = self.tabs.lock().unwrap();
                    let logins = self.tab_logins.lock().unwrap();
                    let list: Vec<Value> = tabs
                        .values()
                        .filter(|t| t.kind == "ai")
                        .map(|t| {
                            let (cli, account) = logins.get(&t.id).cloned().unwrap_or(("claude".into(), String::new()));
                            json!({
                                "id": t.id,
                                "cli": cli,
                                "key": t.id,
                                "account": account,
                                "effort": "",
                                "title": t.title,
                                "group": t.group,
                                "color": t.group,
                            })
                        })
                        .collect();
                    (200, json!({ "tabs": list }))
                }
                "hooks_all" => {
                    let wanted: Option<std::collections::HashSet<String>> = body
                        .get("ids")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|v| v.as_str().map(str::to_string))
                                .collect()
                        })
                        .filter(|s: &std::collections::HashSet<String>| !s.is_empty());
                    let tabs = self.tabs.lock().unwrap();
                    let logins = self.tab_logins.lock().unwrap();
                    let mut hooks = serde_json::Map::new();
                    for t in tabs.values().filter(|t| t.kind == "ai") {
                        if wanted.as_ref().is_some_and(|w| !w.contains(&t.id)) {
                            continue;
                        }
                        let cli = logins.get(&t.id).map(|(c, _)| c.as_str()).unwrap_or("claude");
                        hooks.insert(
                            t.id.clone(),
                            json!({
                                "id": t.id,
                                "title": t.title,
                                "cli": cli,
                                "status": t.ai_status,
                                "transcript": t.transcript,
                                "bg": [],
                            }),
                        );
                    }
                    (200, json!({ "hooks": hooks }))
                }
                "hook" => {
                    let Some(id) = target else {
                        return (404, json!({ "error": "no such tab" }));
                    };
                    let tabs = self.tabs.lock().unwrap();
                    let logins = self.tab_logins.lock().unwrap();
                    if let Some(t) = tabs.get(id) {
                        let cli = logins.get(id).map(|(c, _)| c.as_str()).unwrap_or("claude");
                        (
                            200,
                            json!({
                                "id": t.id,
                                "title": t.title,
                                "cli": cli,
                                "status": t.ai_status,
                                "transcript": t.transcript,
                                "bg": [],
                            }),
                        )
                    } else {
                        (404, json!({ "error": "no such tab" }))
                    }
                }
                "rename" => self.tab_manage("rename", target, body),
                "send" => {
                    let Some(id) = target else {
                        return (404, json!({ "error": "no such tab" }));
                    };
                    self.tab_act(id, "send", body)
                }
                "wake" => (200, json!({ "ok": true })),
                "new" => {
                    // a new AI tab, as the GUI opens it
                    let mut tabs = self.tabs.lock().unwrap();
                    let id = format!("tab-{}", tabs.len() + 1);
                    let mut t = tabs["tab-1"].clone();
                    t.id = id.clone();
                    t.title = body.get("name").and_then(|v| v.as_str()).unwrap_or("claude").to_string();
                    t.group = String::new();
                    t.transcript = String::new();
                    t.lines = Vec::new();
                    t.ai_status = "idle".to_string();
                    tabs.insert(id.clone(), t);
                    (200, json!({ "id": id }))
                }
                "bg_list" | "bg_stop" => {
                    let id = target.unwrap_or("").to_string();
                    if !self.tabs.lock().unwrap().contains_key(&id) {
                        return (404, json!({ "error": "that is not an AI tab" }));
                    }
                    if op == "bg_list" {
                        (200, json!({ "tasks": *self.bg_tasks.lock().unwrap() }))
                    } else {
                        self.bg_stop_reply.lock().unwrap().clone()
                    }
                }
                _ => (200, json!({ "ok": true })),
            }
        }

        fn send_enabled(&self) -> bool {
            self.send_on
        }

        fn computers_enabled(&self) -> bool {
            self.computers_on.load(std::sync::atomic::Ordering::Relaxed)
        }

        fn files_enabled(&self) -> bool {
            self.files_on
        }

        fn share_dir(&self) -> PathBuf {
            self.share.clone()
        }

        fn upload_dir(&self) -> PathBuf {
            self.uploads.clone()
        }

        fn config_dir(&self) -> PathBuf {
            self.config.clone()
        }

        fn planner_file(&self) -> PathBuf {
            self.planner_md.clone()
        }

        fn planner_conf(&self) -> PathBuf {
            self.planner_json.clone()
        }

        fn desk_why(&self) -> Option<String> {
            self.desk_why.lock().unwrap().clone()
        }

        fn desk_info(&self) -> (i32, i32, String) {
            (1920, 1080, "xkb:us::eng".to_string())
        }

        fn desk_frame(&self, width: i32) -> Result<DeskFrame, (u16, String)> {
            self.desk_frames.lock().unwrap().push(crate::desk::clamp_width(width, 1920));
            Ok(DeskFrame { jpeg: self.desk_jpeg.lock().unwrap().clone(), screen_w: 1920, screen_h: 1080 })
        }

        /// The page that has "p1" has everything; any other gets two parts.
        fn desk_live(&self, have: &str, wait: Duration) -> Result<Option<DeskLive>, (u16, String)> {
            self.desk_lives.lock().unwrap().push((have.to_string(), wait.as_millis() as u64));
            let jpeg = self.desk_jpeg.lock().unwrap().clone();
            let part = |rect| DeskPart { rect, jpeg: jpeg.clone() };
            Ok((have != "p1").then(|| DeskLive { id: "p1".into(), screen_w: 1920, screen_h: 1080, parts: vec![part((0, 0, 64, 64)), part((128, 64, 640, 64))] }))
        }

        /// Typing misses what is past Latin-1, as a US layout would.
        fn desk_input(&self, input: &DeskInput) -> Result<String, (u16, String)> {
            let missed = match input {
                DeskInput::Type { text, .. } => text.chars().filter(|c| crate::desk::char_keysym(*c).is_none_or(|k| k > 0xff)).collect(),
                _ => String::new(),
            };
            self.desk_inputs.lock().unwrap().push(input.clone());
            Ok(missed)
        }
    }
}
