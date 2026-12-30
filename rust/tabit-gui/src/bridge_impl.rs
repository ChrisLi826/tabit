//! `TabitBridge` implementation dispatching requests safely onto the GTK
//! main thread via zero-RWX `tabit_vte::events::idle_add` + `sync_channel(1)`.

use crate::ai_monitor::{agent_hook_bg_stop, bg_env, bg_items, bg_lines_cached, hooks_dir, tmux_pane_pid};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::sync_channel;
use std::sync::Mutex;
use std::time::Duration;
use tabit_core::config::{config_dir, load_settings};
use tabit_server::desk::{DeskFrame, DeskInput, DeskLive};
use tabit_server::TabitBridge;
use tabit_vte::events::idle_add;
use tabit_vte::gtk::render_svg_to_png;

pub enum GuiCommand {
    Snapshot,
    Screen {
        id: String,
        color: bool,
        back: usize,
        /// the (cols, rows) the phone asked for (`wanted_room`)
        want: Option<(i64, i64)>,
    },
    Act {
        id: String,
        op: String,
        body: Value,
    },
    Manage {
        op: String,
        target: Option<String>,
        body: Value,
    },
    TabOps {
        op: String,
        target: Option<String>,
        body: Value,
    },
    Admin {
        op: String,
        body: Value,
    },
}

pub type DispatchFn = Box<dyn Fn(GuiCommand) -> Result<(u16, Value), String> + Send + Sync>;
type PngKey = (Vec<u8>, i32);
type PngCache = Mutex<HashMap<PngKey, Option<Vec<u8>>>>;

pub struct GtkTabitBridge {
    pub share: PathBuf,
    pub assets: PathBuf,
    pub uploads: PathBuf,
    pub config: PathBuf,
    pub planner_md: PathBuf,
    pub planner_json: PathBuf,
    dispatch: DispatchFn,
    png_cache: PngCache,
}

impl GtkTabitBridge {
    pub fn new(share: PathBuf, assets: PathBuf, config: PathBuf, dispatch: DispatchFn) -> Self {
        let uploads = share.join("uploads");
        let planner_md = share.join("planner.md");
        let planner_json = share.join("planner.json");
        let png_cache = Mutex::new(HashMap::new());
        if tabit_vte::is_gtk_ready() {
            const PWA_ICONS: &[(&str, i32)] = &[
                ("tabit-remote.svg", 32),
                ("tabit-remote-app.svg", 180),
                ("tabit-remote.svg", 192),
                ("tabit-remote.svg", 512),
                ("tabit-remote-app.svg", 512),
            ];
            let mut cache = png_cache.lock().unwrap_or_else(|e| e.into_inner());
            for (file, sz) in PWA_ICONS {
                if let Ok(svg) = std::fs::read(assets.join(file)) {
                    let png = render_svg_to_png(&svg, *sz);
                    cache.insert((svg, *sz), png);
                }
            }
        }
        Self {
            share,
            assets,
            uploads,
            config,
            planner_md,
            planner_json,
            dispatch,
            png_cache,
        }
    }

    pub fn dispatch_on_idle<F, R>(f: F) -> Result<R, String>
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        let (tx, rx) = sync_channel(1);
        let cancelled = Arc::new(AtomicBool::new(false));
        let c_flag = Arc::clone(&cancelled);
        idle_add(move || {
            if c_flag.load(Ordering::Acquire) {
                return;
            }
            let _ = tx.send(f());
        });
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(v) => Ok(v),
            Err(_) => {
                cancelled.store(true, Ordering::Release);
                Err("tabit busy".to_string())
            }
        }
    }

    /// `bg_list` / `bg_stop` (Python `_chat_tab_ops`): only the tab's facts
    /// are read on the GTK thread; the /proc scan and the stop (which can
    /// wait seconds for Claude's panel) run here, on the caller's thread.
    ///
    /// bg_list -> 200 `{"tasks": [{id, type, description, command, label,
    /// server, ports, stoppable}]}`; bg_stop takes `{"task_id": "..."}`.
    fn bg_op(&self, op: &str, target: Option<&str>, body: &Value) -> (u16, Value) {
        let (code, info) = self.call(GuiCommand::TabOps {
            op: "bg_info".to_string(),
            target: target.map(str::to_string),
            body: json!({}),
        });
        if code != 200 {
            return (code, info);
        }
        let key = info.get("key").and_then(|v| v.as_str()).unwrap_or("");
        let env = bg_env();
        if op == "bg_list" {
            let mut items = bg_items(&hooks_dir(), key, &env);
            if items.is_empty() {
                if let Some(arr) = info.get("screen_bg").and_then(|v| v.as_array()) {
                    items = arr
                        .iter()
                        .enumerate()
                        .filter_map(|(i, v)| v.as_str().map(|s| (i, s)))
                        .map(|(i, line)| {
                            json!({
                                "id": format!("agy-{}", i + 1),
                                "type": "task",
                                "description": line,
                                "command": "",
                                "label": line,
                                "server": false,
                                "ports": [],
                                "stoppable": false,
                            })
                        })
                        .collect();
                }
            }
            return (200, json!({ "tasks": items }));
        }
        let task_id = body.get("task_id").and_then(|v| v.as_str()).unwrap_or("");
        let tmux = info.get("tmux").and_then(|v| v.as_str());
        // a tmux tab's AI is its pane's process: asked here, not on the GTK thread
        let root = info
            .get("root")
            .and_then(|v| v.as_i64())
            .map(|r| r as i32)
            .or_else(|| tmux.and_then(tmux_pane_pid))
            .unwrap_or(std::process::id() as i32);
        agent_hook_bg_stop(
            &env,
            &hooks_dir(),
            key,
            task_id,
            tmux,
            info.get("can_ui").and_then(|v| v.as_bool()).unwrap_or(false),
            root,
        )
    }

    /// Resolve transcript path and background lines off the GTK main thread.
    fn enrich_hook_info(obj: &mut serde_json::Map<String, Value>) {
        let hook_key = obj
            .remove("_hook_key")
            .and_then(|v| v.as_str().map(str::to_string));
        let bg_key = obj
            .remove("_bg_key")
            .and_then(|v| v.as_str().map(str::to_string));
        let argv: Vec<String> = obj
            .remove("_argv")
            .and_then(|v| v.as_array().cloned())
            .map(|arr| {
                arr.into_iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let cli = obj
            .get("cli")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let status = obj
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let dir = hooks_dir();
        if let Some(ref key) = hook_key {
            let transcript = crate::session::resolve_tab_transcript(&dir, key, &cli, &argv);
            obj.insert("transcript".into(), json!(transcript));
        }
        let has_bg = obj
            .get("bg")
            .and_then(|v| v.as_array())
            .is_some_and(|a| !a.is_empty());
        let key_for_bg = bg_key
            .as_deref()
            .or_else(|| (status == "background" && !has_bg).then_some(hook_key.as_deref()).flatten());
        if let Some(key) = key_for_bg.filter(|k| !k.is_empty()) {
            obj.insert("bg".into(), json!(bg_lines_cached(&dir, key, &bg_env())));
        }
    }

    /// The chat list's usage meters, logins and model lists: Python's
    /// ChatManager callables (tabit.py `_claude_accounts`, `_codex_accounts`,
    /// `_ai_auth_status`, `_claude_usage`; tabit_chat `grok_usage`,
    /// `agy_usage`, `agy_models`, `codex_models`). They read files or ask
    /// programs and Anthropic, so they are answered here, on the caller's
    /// thread (the chat service's own), never on the GTK one. None: not
    /// one of them.
    ///
    /// accounts -> `{"claude": [{name, cli}], "codex": [...]}`; auth
    /// `{"cli"}` -> the login as `claude auth status` gives it;
    /// claude_usage `{"account"}`, grok_usage, agy_usage -> `{"windows":
    /// [...] | null}`; agy_models, codex_models -> `{"rows": [...] | null}`.
    fn usage_op(op: &str, body: &Value) -> Option<(u16, Value)> {
        use crate::session::{ai_account_of_in, ai_accounts_in, ai_accounts_root};
        use tabit_server::usage::{codex_models_in, fetch};
        let logins = |prog: &str| -> Vec<Value> {
            ai_accounts_root(prog)
                .map(|root| ai_accounts_in(&root, prog))
                .unwrap_or_default()
                .into_iter()
                .map(|(name, cli)| json!({ "name": name, "cli": cli }))
                .collect()
        };
        let text = |k: &str| body.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        Some(match op {
            "accounts" => (200, json!({ "claude": logins("claude"), "codex": logins("codex") })),
            "auth" => {
                // the login's own program, found here: never a path from the body
                let (prog, acct) = (text("cli"), text("account"));
                if !matches!(prog.as_str(), "claude" | "codex") {
                    return Some((400, json!({ "error": "claude or codex" })));
                }
                let root = ai_accounts_root(&prog).unwrap_or_default();
                let cli = if acct.is_empty() {
                    None
                } else {
                    match ai_accounts_in(&root, &prog).into_iter().find(|(n, _)| *n == acct) {
                        Some((_, cli)) => Some(cli),
                        None => return Some((404, json!({ "error": "no such account" }))),
                    }
                };
                if prog == "codex" {
                    let home = match cli.as_deref().and_then(|c| ai_account_of_in(&root, c)) {
                        Some(name) => root.join(name).join("home"),
                        None => fetch::codex_default_dir(),
                    };
                    (200, fetch::codex_auth(&home))
                } else {
                    let cli = cli.or_else(|| fetch::on_path("claude")).unwrap_or_else(|| "claude".into());
                    (200, fetch::claude_auth(&cli))
                }
            }
            "claude_usage" => {
                let acct = text("account");
                if acct.contains('/') || acct.starts_with('.') {
                    return Some((400, json!({ "error": "no such account" })));
                }
                let dir = if acct.is_empty() {
                    fetch::claude_default_dir()
                } else {
                    ai_accounts_root("claude").unwrap_or_default().join(&acct).join("config")
                };
                (200, json!({ "windows": fetch::claude_usage(&dir) }))
            }
            "grok_usage" => (200, json!({ "windows": fetch::grok_usage("grok") })),
            "agy_usage" => (200, json!({ "windows": fetch::agy_usage("agy") })),
            "agy_models" => (200, json!({ "rows": fetch::agy_models("agy") })),
            "codex_models" => (200, json!({ "rows": codex_models_in(&fetch::codex_default_dir()) })),
            _ => return None,
        })
    }

    /// `sessions` (the New chat form's Conversation list, Python
    /// `_chat_tab_ops("sessions")`): a folder's past conversations that no
    /// tab holds. Only the AI tabs' hook keys are asked of the GUI
    /// (`list_ai`); the session files and hook files are read here, never on
    /// the GTK thread. Held ids: the keys' hook files and the saved AI tabs'
    /// commands. `{"cli", "cwd"}` -> `{"sessions": [{id, title, ts}]}`.
    fn sessions_op(&self, body: &Value) -> (u16, Value) {
        use tabit_server::sessions::{folder_sessions, held_session_ids, SessionRoots};
        let text = |k: &str| body.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        let (code, list) = self.call(GuiCommand::TabOps { op: "list_ai".into(), target: None, body: json!({}) });
        let (saved, unreadable) = crate::session::load_saved_tabs(&self.config.join("sessions.json"));
        if code != 200 || unreadable {
            // busy, or the tab list is not known: not "none held"
            return (503, json!({ "error": "tabit busy" }));
        }
        let keys: Vec<String> = list
            .get("tabs")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .filter_map(|t| t.get("key").and_then(|v| v.as_str()).map(str::to_string))
            .collect();
        let argvs: Vec<Vec<String>> = saved.iter().filter(|t| t.is_ai()).map(|t| t.argv.clone()).collect();
        let mut used = held_session_ids(&argvs, &hooks_dir(), &keys);
        if crate::ai_launch::is_claude(&text("cli")) {
            // and those running now anywhere, a background one too (Python
            // `_ai_session_ids_in_use`); only Claude's are listed there
            used.extend(crate::ai_dialog::active_session_ids(&claude_agents_now()));
        }
        let cwd = PathBuf::from(text("cwd"));
        (200, json!({ "sessions": folder_sessions(&SessionRoots::from_env(), &text("cli"), &cwd, &used) }))
    }

    /// Ask an AI program whether it takes `--session-id` here, on the
    /// caller's thread, before a new tab or a switch reaches the GTK thread:
    /// its `--help` can take seconds the first time, longer than the GTK
    /// call may wait, and the answer is cached for the GTK side.
    fn warm_new_id(op: &str, body: &Value) {
        use crate::ai_launch::{ai_takes_new_id, load_ai_clis, prog_of};
        let cli = body.get("cli").and_then(|v| v.as_str()).unwrap_or("");
        let run = match op {
            "new" if body.get("kind").and_then(|v| v.as_str()) == Some("ai") => {
                let acct = body.get("account").and_then(|v| v.as_str()).unwrap_or("");
                if acct.is_empty() {
                    Some(cli.to_string())
                } else {
                    crate::session::ai_accounts_root(cli)
                        .and_then(|r| crate::session::ai_accounts_in(&r, cli).into_iter().find(|(n, _)| n == acct))
                        .map(|(_, c)| c)
                }
            }
            "switch" => load_ai_clis().into_iter().find(|e| prog_of(&e.cli) == cli).map(|e| e.cli),
            _ => None,
        };
        if let Some(run) = run.filter(|r| !r.is_empty()) {
            ai_takes_new_id(&run);
        }
    }

    fn call(&self, cmd: GuiCommand) -> (u16, Value) {
        match (self.dispatch)(cmd) {
            Ok(res) => res,
            Err(msg) => (503, json!({ "error": msg })),
        }
    }
}

/// Where the server thread hands `claude agents` to the GUI in a request
/// body: {"ids": every running session, "open": those in a terminal}.
pub(crate) const CLAUDE_RUNNING_KEY: &str = "_claude_running";

/// `claude agents --json` of the default Claude and each Claude login.
/// Up to 5 s per login: never on the GTK thread.
fn claude_agents_now() -> Vec<Value> {
    let mut clis = vec!["claude".to_string()];
    let accounts = crate::session::ai_accounts_root("claude").map(|r| crate::session::ai_accounts_in(&r, "claude")).unwrap_or_default();
    clis.extend(accounts.into_iter().map(|(_, c)| c));
    crate::ai_sessions::claude_active_sessions(&clis)
}

/// `body` for the GUI, with what `claude agents` says runs now (asked
/// with `ask`, on the caller's thread) when the GUI checks it: a switch to
/// Claude (Python `_ai_switch_cli`), or a new Claude tab that goes on with
/// a conversation (Python `_remote_new`). Only Claude's sessions are
/// listed there, so other AIs need no ask. A key the page sent is dropped.
fn with_claude_running(op: &str, body: &Value, ask: impl FnOnce() -> Vec<Value>) -> Value {
    let mut out = body.clone();
    let Some(obj) = out.as_object_mut() else {
        return out;
    };
    obj.remove(CLAUDE_RUNNING_KEY);
    let text = |k: &str| body.get(k).and_then(|v| v.as_str()).unwrap_or("");
    let wanted = match op {
        "switch" => crate::ai_launch::is_claude(text("cli")),
        "new" => text("kind") == "ai" && !text("resume").is_empty() && crate::ai_launch::is_claude(text("cli")),
        _ => false,
    };
    if wanted {
        let found = ask();
        let open: Vec<&str> = found
            .iter()
            .filter(|d| d.get("kind").and_then(|v| v.as_str()) != Some("background"))
            .filter_map(|d| d.get("sessionId").and_then(|v| v.as_str()))
            .filter(|s| !s.is_empty())
            .collect();
        obj.insert(CLAUDE_RUNNING_KEY.into(), json!({ "ids": crate::ai_dialog::active_session_ids(&found), "open": open }));
    }
    out
}

/// The session ids `with_claude_running` put in `body` under `part`
/// ("ids" or "open"); none when it put nothing there.
pub(crate) fn claude_running(body: &Value, part: &str) -> std::collections::HashSet<String> {
    body.get(CLAUDE_RUNNING_KEY)
        .and_then(|v| v.get(part))
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect()
}

impl GtkTabitBridge {
    /// Remove an extra login from the page. Not one that a tab or the notes
    /// use: they would stop working.
    fn account_remove(&self, body: &Value) -> (u16, Value) {
        use crate::accounts::{account_remove, login_slot, remove_blocked, AccountDirs};
        if !self.send_enabled() {
            return (403, json!({ "error": "typing from the phone is off (Settings > Remote)" }));
        }
        let prog = if body.get("cli").and_then(|v| v.as_str()) == Some("codex") { "codex" } else { "claude" };
        let name = body.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let d = AccountDirs::real();
        let Some((_, run)) = d.accounts(prog).into_iter().find(|(n, _)| n == name) else {
            return (400, json!({ "error": format!("no {prog} account “{name}”") }));
        };
        let logging_in = login_slot().lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|j| {
            j.account == name && j.cli == prog && (j.state == "starting" || j.state == "waiting")
        });
        if logging_in {
            return (409, json!({ "error": format!("“{name}” is logging in now") }));
        }
        let (code, who) = self.call(GuiCommand::Admin { op: "account-users".into(), body: json!({ "run": run, "id": format!("{prog}:{name}") }) });
        if code != 200 {
            return (code, who);
        }
        let tabs: Vec<String> = serde_json::from_value(who["tabs"].clone()).unwrap_or_default();
        if let Some(why) = remove_blocked(name, &tabs, who["notes"] == json!(true)) {
            return (409, json!({ "error": why }));
        }
        account_remove(&d, prog, name);
        (200, json!({ "ok": true }))
    }
}

impl TabitBridge for GtkTabitBridge {
    fn snapshot(&self) -> Result<Value, (u16, Value)> {
        match (self.dispatch)(GuiCommand::Snapshot) {
            Ok((200, v)) => Ok(v),
            Ok((c, v)) => Err((c, v)),
            Err(msg) => Err((503, json!({ "error": msg }))),
        }
    }

    fn tab_screen(
        &self,
        id: &str,
        color: bool,
        back: usize,
        cols: Option<u16>,
        rows: Option<u16>,
    ) -> (u16, Value) {
        let want = cols.zip(rows).map(|(c, r)| (i64::from(c), i64::from(r)));
        let (code, mut out) = self.call(GuiCommand::Screen { id: id.to_string(), color, back, want });
        // Python `do_GET` screen: a tmux tab's coloured pane, asked of tmux
        // here, on this thread, so a slow tmux never freezes tabit
        if let Some(obj) = out.as_object_mut() {
            if let Some(sess) = obj.remove("_tmux_session").and_then(|v| v.as_str().map(str::to_string)) {
                if let Some(Value::Object(pane)) = crate::session::tmux_pane_ansi(&sess, back) {
                    obj.remove("lines");
                    obj.extend(pane);
                }
            }
        }
        (code, out)
    }

    fn tab_act(&self, id: &str, op: &str, body: &Value) -> (u16, Value) {
        if matches!(op, "send" | "type" | "key") {
            let (code, info) = self.call(GuiCommand::TabOps {
                op: "tmux_session".to_string(),
                target: Some(id.to_string()),
                body: json!({}),
            });
            if code == 200 {
                if let Some(sess) = info.get("tmux").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                    crate::session::tmux_unscroll(sess);
                }
            }
        }
        self.call(GuiCommand::Act {
            id: id.to_string(),
            op: op.to_string(),
            body: body.clone(),
        })
    }

    fn tab_manage(&self, op: &str, target: Option<&str>, body: &Value) -> (u16, Value) {
        Self::warm_new_id(op, body);
        self.call(GuiCommand::Manage {
            op: op.to_string(),
            target: target.map(str::to_string),
            body: with_claude_running(op, body, claude_agents_now),
        })
    }

    fn admin(&self, op: &str, body: &Value) -> (u16, Value) {
        use crate::accounts::{accounts_state, admin_op, auth_status, login_slot, AccountDirs};
        // Python `_remote_admin`: the logins (`claude auth status` takes up
        // to 10 s each) run here, on the server's thread, never on the GTK one
        if matches!(op, "account-add" | "login-start" | "login-code") {
            if !self.send_enabled() {
                return (403, json!({ "error": "typing from the phone is off (Settings > Remote)" }));
            }
            if let Some(out) = admin_op(&AccountDirs::real(), login_slot(), op, body) {
                return out;
            }
        }
        if op == "account-remove" {
            return self.account_remove(body);
        }
        let (code, mut out) = self.call(GuiCommand::Admin {
            op: op.to_string(),
            body: body.clone(),
        });
        if op == "state" && code == 200 {
            let d = AccountDirs::real();
            let with_codex = crate::session::which("codex").is_some();
            out["kb"] = crate::kb_setup::for_chat(&tabit_core::config::load_settings(&self.config_dir().join("settings.json")), &self.share_dir());
            out["accounts"] = json!(accounts_state(&d, with_codex, &|cli| auth_status(&d, cli)));
            out["login"] = login_slot().lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|j| j.view()).unwrap_or(Value::Null);
        }
        (code, out)
    }

    fn new_options(&self) -> Value {
        // Python `_remote_new_options`: devices / baud / tools / connect
        // (+ connect_form), the names remote.html reads
        crate::serial::remote_new_options(&self.config)
    }

    fn tab_ops(&self, op: &str, target: Option<&str>, body: &Value) -> (u16, Value) {
        if op == "send" {
            if let Some(id) = target {
                let (code, info) = self.call(GuiCommand::TabOps {
                    op: "tmux_session".to_string(),
                    target: Some(id.to_string()),
                    body: json!({}),
                });
                if code == 200 {
                    if let Some(sess) = info.get("tmux").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                        crate::session::tmux_unscroll(sess);
                    }
                }
            }
        }
        if op == "bg_list" || op == "bg_stop" {
            return self.bg_op(op, target, body);
        }
        if op == "screen_ansi" {
            // Python `_chat_screen_ansi`: a tmux tab's screen with colours, for
            // the chat to find Claude's guess at the next line. Read only: no
            // pane is resized (the screen route's colour read would). VTE does
            // not say which letters are faint, so a tab not in tmux gives "".
            let mut ansi = String::new();
            if self.send_enabled() {
                if let Some(id) = target {
                    let (code, info) = self.call(GuiCommand::TabOps {
                        op: "tmux_session".to_string(),
                        target: Some(id.to_string()),
                        body: json!({}),
                    });
                    let sess = info.get("tmux").and_then(|v| v.as_str()).filter(|s| code == 200 && !s.is_empty());
                    if let Some(pane) = sess.and_then(|s| crate::session::tmux_pane_ansi(s, 0)) {
                        ansi = pane.get("ansi").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    }
                }
            }
            return (200, json!({ "ansi": ansi }));
        }
        if let Some(out) = Self::usage_op(op, body) {
            return out;
        }
        if op == "sessions" {
            return self.sessions_op(body);
        }
        Self::warm_new_id(op, body);
        let (code, mut out) = self.call(GuiCommand::TabOps {
            op: op.to_string(),
            target: target.map(str::to_string),
            body: with_claude_running(op, body, claude_agents_now),
        });
        if op == "hook" && code == 200 {
            if let Some(obj) = out.as_object_mut() {
                Self::enrich_hook_info(obj);
            }
        } else if op == "hooks_all" && code == 200 {
            if let Some(hooks) = out.get_mut("hooks").and_then(|v| v.as_object_mut()) {
                for val in hooks.values_mut() {
                    if let Some(obj) = val.as_object_mut() {
                        Self::enrich_hook_info(obj);
                    }
                }
            }
        }
        (code, out)
    }

    fn send_enabled(&self) -> bool {
        let s = load_settings(&config_dir().join("settings.json"));
        s.get("remote_send").and_then(|v| v.as_bool()).unwrap_or(false)
    }

    fn computers_enabled(&self) -> bool {
        let s = load_settings(&config_dir().join("settings.json"));
        s.get("chat_computers").and_then(|v| v.as_bool()).unwrap_or(true)
    }

    fn files_enabled(&self) -> bool {
        let s = load_settings(&config_dir().join("settings.json"));
        s.get("remote_files").and_then(|v| v.as_bool()).unwrap_or(false)
    }

    fn share_dir(&self) -> PathBuf {
        self.share.clone()
    }

    fn asset_dir(&self) -> PathBuf {
        self.assets.clone()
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

    fn render_svg_png(&self, svg_bytes: &[u8], size: i32) -> Option<Vec<u8>> {
        let key = (svg_bytes.to_vec(), size);
        if let Some(hit) = self.png_cache.lock().unwrap_or_else(|e| e.into_inner()).get(&key).cloned() {
            return hit;
        }
        if !tabit_vte::is_gtk_ready() {
            return None;
        }
        let owned = key.0.clone();
        let res = Self::dispatch_on_idle(move || render_svg_to_png(&owned, size)).ok()?;
        self.png_cache.lock().unwrap_or_else(|e| e.into_inner()).insert(key, res.clone());
        res
    }

    /// The desktop view's own switch, which only the Settings dialog sets.
    /// The X connection is made the first time it is on, on the GTK thread.
    fn desk_why(&self) -> Option<String> {
        let s = load_settings(&config_dir().join("settings.json"));
        if !s.get("remote_desk").and_then(|v| v.as_bool()).unwrap_or(false) {
            return Some(crate::desk::WHY_OFF.to_string());
        }
        #[cfg(target_os = "macos")]
        return crate::desk_mac::why();
        #[cfg(not(target_os = "macos"))]
        crate::desk::ensure(|| Self::dispatch_on_idle(crate::desk::open_display).unwrap_or_else(Err)).err()
    }

    fn desk_info(&self) -> (i32, i32, String) {
        #[cfg(target_os = "macos")]
        return crate::desk_mac::info();
        #[cfg(not(target_os = "macos"))]
        crate::desk::info()
    }

    fn desk_frame(&self, width: i32) -> Result<DeskFrame, (u16, String)> {
        match Self::dispatch_on_idle(move || crate::desk::grab_jpeg(width)) {
            Ok(Ok(f)) => Ok(f),
            Ok(Err(e)) | Err(e) => Err((503, e)),
        }
    }

    fn desk_live(&self, have: &str, wait: Duration) -> Result<Option<DeskLive>, (u16, String)> {
        crate::desk::live(have, wait, || self.desk_why())
    }

    fn desk_input(&self, input: &DeskInput) -> Result<String, (u16, String)> {
        crate::desk::send(input)
    }
}

/// How long a pane keeps the size a phone gave it after the phone stops
/// asking for its screen (Python `_remote_arm_restore`).
const PHONE_ROOM_KEEP_MS: u32 = 45_000;

extern "C" {
    fn gtk_widget_get_allocation(w: *mut libc::c_void, a: *mut tabit_vte::gtk::GtkAllocation);
}

/// The phone's side of the tabs, on the GTK thread: the screen route, the
/// pane sizes it asks for and "seen" (Python `_remote_screen`,
/// `_remote_grow_agent`, `_remote_ack`).
impl crate::app::TabitApp {
    fn tab_term(&self, idx: usize) -> Option<&tabit_vte::VteTerminal> {
        match &self.tabs[idx].content {
            Some(crate::app::TabContent::Terminal(tp)) => Some(&tp.term),
            _ => None,
        }
    }

    /// Shown on the desk now (the pane is the window's size).
    fn tab_on_desktop(&self, idx: usize) -> bool {
        self.active_tab.as_deref() == Some(self.tabs[idx].id.as_str())
    }

    /// Python `_remote_screen`: the last screenful of a terminal tab for a
    /// phone, with its colours when `color`, and `back` lines of its
    /// scrollback above. A tmux tab's colours come from tmux, which the
    /// server's thread asks (`_tmux_session` in the reply), never this one.
    pub(crate) fn remote_screen(&mut self, id: &str, color: bool, back: usize, want: Option<(i64, i64)>) -> (u16, Value) {
        use crate::session::{remote_cursor, term_history_ends, term_history_text, term_pager_rows, term_tail_ansi, term_tail_text};
        let Some(idx) = self.tabs.iter().position(|t| t.id == id && !t.saved.is_note()) else {
            return (404, json!({ "error": "no such terminal tab" }));
        };
        let tmux = if color { self.tabs[idx].saved.tmux_session() } else { None };
        // a fullscreen agent left at VTE's 80x24 has room for a few lines
        // on a phone: give the pane the size the phone says fits
        if tmux.is_some() && self.tabs[idx].saved.is_ai() && self.tab_term(idx).is_some() {
            self.remote_grow_agent(idx, want);
        }
        let term = self.tab_term(idx);
        // a pager redraws its own screen to scroll back: only that screen
        let pager = if tmux.is_none() { term.map_or(0, term_pager_rows) as usize } else { 0 };
        let back = if pager > 0 { 0 } else { back };
        let tail = pager.max(60);
        let mut coloured = if color && tmux.is_none() { term.and_then(|t| term_tail_ansi(t, tail)) } else { None };
        let mut nohist = true;
        match (coloured.as_mut(), term) {
            (Some((lines, ansi)), Some(t)) if back > 0 => {
                // older lines without colours: reading colours is slow
                let (above, top) = term_history_text(t, 60, back);
                nohist = top;
                lines.splice(0..0, above.iter().cloned());
                ansi.splice(0..0, above);
            }
            (_, Some(t)) => nohist = term_history_ends(t, 60),
            _ => {}
        }
        let (mut lines, mut ansi) = match coloured {
            Some((l, a)) => (l, Some(a)),
            None => (term.map(|t| term_tail_text(t, tail)).unwrap_or_default(), None),
        };
        if pager > 0 {
            lines.drain(..lines.len().saturating_sub(pager));
            if let Some(a) = ansi.as_mut() {
                a.drain(..a.len().saturating_sub(pager));
            }
            nohist = true;
        }
        let cursor = term.and_then(|t| remote_cursor(t, &mut lines));
        let t = &self.tabs[idx];
        let status = if t.saved.is_ai() && !t.last_status.is_empty() { t.last_status.as_str() } else { "unknown" };
        let mut out = json!({
            "id": t.id,
            "title": t.saved.label,
            "sub": crate::chrome::shown_sub(&t.saved),
            "ai_status": status,
        });
        if let Some((col, rows)) = cursor {
            out["cursor"] = json!([col, 0]);
            out["rows"] = json!(rows);
        }
        match (ansi, term) {
            (Some(mut a), Some(term)) => {
                // line for line with the text, the cursor's blank line too
                a.resize(a.len().max(lines.len()), String::new());
                out["ansi"] = json!(a.iter().map(|l| format!("{l}\n")).collect::<String>());
                out["nohist"] = json!(nohist);
                out["cols"] = json!((term.column_count() as i64).max(1));
            }
            _ => out["lines"] = json!(lines),
        }
        if let Some(sess) = tmux {
            out["_tmux_session"] = json!(sess);
        }
        (200, out)
    }

    /// Python `_remote_grow_agent`: an agent's pane takes the phone's size
    /// while the phone reads it, unless it is on the desk; every other tab
    /// gets back the size it had.
    fn remote_grow_agent(&mut self, idx: usize, want: Option<(i64, i64)>) {
        self.remote_restore_phone_rooms(idx);
        let on_desktop = self.tab_on_desktop(idx);
        let crate::app::TabEntry { content, phone_room, .. } = &mut self.tabs[idx];
        let Some(crate::app::TabContent::Terminal(tp)) = content else { return };
        let term = &tp.term;
        let (cols, rows) = (term.column_count() as i64, term.row_count() as i64);
        if on_desktop {
            // the widget may be larger than the pty (the size never got
            // applied): catch up, but never put a phone size on the window
            phone_room.forget();
            let mut a = tabit_vte::gtk::GtkAllocation::default();
            unsafe { gtk_widget_get_allocation(term.as_ptr(), &mut a) };
            if a.width > 40 && a.height > 40 {
                if let Some(want) = term.grid_in(a.width, a.height) {
                    if want.rows as i64 > rows + 2 || want.cols as i64 > cols + 2 {
                        term.set_size(want.cols, want.rows);
                    }
                }
            }
            return;
        }
        if let Some(room) = crate::session::agent_room(cols, rows, false, want, phone_room.room.is_some()) {
            if phone_room.saved.is_none() {
                phone_room.saved = Some(crate::session::room_to_save(cols, rows));
            }
            term.set_size(room.0 as libc::c_long, room.1 as libc::c_long);
            phone_room.room = Some(room);
        }
        // still on this tab: no size back while it polls
        if want.is_some() && phone_room.room.is_some() {
            self.remote_arm_restore(idx);
        }
    }

    /// Python `_remote_restore_one`: the size this tab had before the
    /// phone sized it.
    fn remote_restore_one(&mut self, idx: usize) {
        let Some((cols, rows)) = self.tabs[idx].phone_room.saved else { return };
        if !self.tab_on_desktop(idx) {
            if let Some(term) = self.tab_term(idx) {
                term.set_size(cols as libc::c_long, rows as libc::c_long);
            }
        }
        self.tabs[idx].phone_room.forget();
    }

    fn remote_restore_phone_rooms(&mut self, keep: usize) {
        for i in 0..self.tabs.len() {
            if i != keep && self.tabs[i].phone_room.saved.is_some() {
                self.remote_restore_one(i);
            }
        }
    }

    /// If the phone stops asking, the tab gets its old size back.
    fn remote_arm_restore(&mut self, idx: usize) {
        let room = &mut self.tabs[idx].phone_room;
        room.gen = room.gen.wrapping_add(1);
        let (gen, id) = (room.gen, self.tabs[idx].id.clone());
        tabit_vte::events::timeout_add(PHONE_ROOM_KEEP_MS, move || {
            let Some(app) = crate::chrome::app_rc() else { return false };
            let Ok(mut m) = app.try_borrow_mut() else { return true };
            if let Some(i) = m.tabs.iter().position(|t| t.id == id && t.phone_room.gen == gen) {
                m.remote_restore_one(i);
            }
            false
        });
    }

    /// Python `_remote_ack`: the phone opened or answered this tab, so its
    /// "ready" has been seen. Once, like a click on the tab: it is marked
    /// seen outright, as the desk's selection does (`display_step`), and a
    /// new ready needs a new busy turn.
    pub(crate) fn remote_ack(&mut self, idx: usize) {
        let t = &mut self.tabs[idx];
        if t.ai_tracker.unseen {
            // the reply beside background work is seen; the work still runs,
            // so the status stays and only its ✔ and its card go
            t.ai_tracker.unseen = false;
            if t.last_status == "background" {
                crate::groups_ui::set_agent_status(t.status_lbl, "background");
                let id = t.id.clone();
                self.toasts_tab_shown(&id);
            }
            return;
        }
        if t.last_status != "ready" {
            return;
        }
        t.ai_tracker.display.ui = Some("idle".to_string());
        t.ai_tracker.display.had_busy_turn = false;
        t.ai_tracker.last_status = "idle".to_string();
        t.last_status = "idle".to_string();
        t.needs_ack = false;
        crate::groups_ui::set_agent_status(t.status_lbl, "idle");
        let id = t.id.clone();
        self.toasts_status_changes(vec![(id, "ready".into(), "idle".into())]);
        self.refresh_group_ai_summaries();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn bridge(answer: (u16, Value), seen: Arc<Mutex<Vec<String>>>) -> GtkTabitBridge {
        GtkTabitBridge::new(
            PathBuf::from("/nonexistent/share"),
            PathBuf::from("/nonexistent/assets"),
            PathBuf::from("/nonexistent/config"),
            Box::new(move |cmd| {
                if let GuiCommand::TabOps { op, .. } = cmd {
                    seen.lock().unwrap().push(op);
                }
                Ok(answer.clone())
            }),
        )
    }

    #[test]
    fn bg_ops_ask_the_gui_only_for_tab_facts() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let not_ai = bridge((404, json!({ "error": "that is not an AI tab" })), Arc::clone(&seen));
        assert_eq!(not_ai.tab_ops("bg_list", Some("t1"), &json!({})).0, 404);
        assert_eq!(seen.lock().unwrap().as_slice(), ["bg_info"]);

        // a key with no `<key>.bg` record (read-only lookup of a missing file)
        let key = format!("tabit-test-nokey-{}", crate::session::generate_tab_id());
        let info = json!({ "key": key, "tmux": null, "can_ui": false, "root": 1 });
        let ai = bridge((200, info), Arc::clone(&seen));
        assert_eq!(ai.tab_ops("bg_list", Some("t1"), &json!({})), (200, json!({ "tasks": [] })));
        assert_eq!(
            ai.tab_ops("bg_stop", Some("t1"), &json!({ "task_id": "b1" })),
            (404, json!({ "error": "no background task record for this tab" }))
        );
        // other ops still go to the GUI as they are
        ai.tab_ops("hook", Some("t1"), &json!({}));
        assert_eq!(seen.lock().unwrap().last().map(String::as_str), Some("hook"));
    }

    #[test]
    fn claude_agents_go_to_the_gui_only_where_it_checks_them() {
        let found = || {
            vec![
                json!({ "sessionId": "s-term", "kind": "interactive" }),
                json!({ "sessionId": "s-bg", "kind": "background" }),
                json!({ "pid": 1 }),
            ]
        };
        let never = || -> Vec<Value> { panic!("asked claude agents for nothing") };
        // a switch to Claude: every running id, and those in a terminal
        let b = with_claude_running("switch", &json!({ "cli": "claude" }), found);
        let ids = claude_running(&b, "ids");
        assert!(ids.contains("s-term") && ids.contains("s-bg") && ids.len() == 2, "{ids:?}");
        assert_eq!(claude_running(&b, "open"), ["s-term".to_string()].into());
        assert_eq!(b["cli"], "claude");
        // a new Claude tab going on with a conversation
        let new = json!({ "kind": "ai", "cli": "/usr/bin/claude", "resume": "x" });
        assert_eq!(claude_running(&with_claude_running("new", &new, found), "open").len(), 1);
        // other AIs, a new tab with no conversation, other ops: not asked
        with_claude_running("switch", &json!({ "cli": "codex" }), never);
        with_claude_running("new", &json!({ "kind": "ai", "cli": "claude" }), never);
        with_claude_running("new", &json!({ "kind": "ai", "cli": "codex", "resume": "x" }), never);
        with_claude_running("rename", &json!({ "cli": "claude" }), never);
        // what the page sends under the key is never taken
        let forged = json!({ "cli": "codex", CLAUDE_RUNNING_KEY: { "ids": ["s1"] } });
        assert!(claude_running(&with_claude_running("switch", &forged, never), "ids").is_empty());
    }

    #[test]
    fn usage_ops_are_answered_off_the_gtk_thread() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let b = bridge((200, json!({})), Arc::clone(&seen));
        // (only asks that read nothing of this computer's real logins: a
        // login name that would leave the accounts folder is refused)
        assert_eq!(b.tab_ops("claude_usage", None, &json!({ "account": "../x" })).0, 400);
        assert_eq!(b.tab_ops("claude_usage", None, &json!({ "account": ".hidden" })).0, 400);
        // auth runs only a login's own program, never a path it is handed
        assert_eq!(b.tab_ops("auth", None, &json!({ "cli": "/bin/sh", "account": "" })).0, 400);
        assert!(seen.lock().unwrap().is_empty(), "{:?}", seen.lock().unwrap());
        b.tab_ops("list_ai", None, &json!({}));
        assert_eq!(seen.lock().unwrap().as_slice(), ["list_ai"]);
    }

    #[test]
    fn hooks_all_enriches_transcript_and_strips_internal_fields() {
        let dir = hooks_dir();
        let _ = std::fs::create_dir_all(&dir);
        let key = format!("tabit-bridge-hookall-{}", crate::session::generate_tab_id());
        let tx = std::env::temp_dir().join(format!("{key}.jsonl"));
        std::fs::write(&tx, "{}\n").unwrap();
        std::fs::write(dir.join(format!("{key}.tx")), format!("{}\n", tx.display())).unwrap();

        let seen = Arc::new(Mutex::new(Vec::new()));
        let reply = json!({
            "hooks": {
                "t1": {
                    "id": "t1",
                    "title": "Tab 1",
                    "cli": "claude",
                    "status": "idle",
                    "asleep": false,
                    "exited": false,
                    "bg": [],
                    "_hook_key": key,
                    "_argv": ["claude"]
                }
            }
        });
        let b = bridge((200, reply), Arc::clone(&seen));
        let (code, out) = b.tab_ops("hooks_all", None, &json!({}));
        let _ = std::fs::remove_file(dir.join(format!("{key}.tx")));
        let _ = std::fs::remove_file(&tx);

        assert_eq!(code, 200);
        assert_eq!(seen.lock().unwrap().as_slice(), ["hooks_all"]);
        let entry = &out["hooks"]["t1"];
        assert!(entry.get("_hook_key").is_none());
        assert!(entry.get("_argv").is_none());
        assert_eq!(entry["transcript"], json!(tx.to_string_lossy()));
    }
}
