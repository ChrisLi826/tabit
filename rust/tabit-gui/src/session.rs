//! Session persistence (`sessions.json`), tty_shim wrapping, tmux helpers,
//! and asset/binary path lookup preserving 100% Python compatibility.

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tabit_core::config::{config_dir, load_sessions, save_sessions, share_dir, write_json_atomic};

#[derive(Debug, Clone)]
pub struct SavedTab {
    pub label: String,
    pub sub: String,
    pub icon: String,
    pub argv: Vec<String>,
    pub cwd: String,
    pub color: Option<String>,
    pub asleep: bool,
    pub preview: bool,
    pub ai_sessions: Option<Value>,
    pub tg: bool,
    pub hunt: bool,
    pub track_cwd: bool,
    pub extra: Map<String, Value>,
}

impl SavedTab {
    pub fn is_note(&self) -> bool {
        self.icon == "text-x-generic-symbolic" || self.argv.is_empty()
    }

    pub fn is_ai(&self) -> bool {
        self.icon == "tabit-ai-tmux" || self.tmux_session().is_some_and(|s| s.starts_with("ai-"))
    }

    pub fn is_connect(&self) -> bool {
        self.icon == "tabit-connect-tmux"
    }

    pub fn tmux_session(&self) -> Option<&str> {
        if self.argv.first().map(String::as_str) == Some("tmux") {
            if let Some(pos) = self.argv.iter().position(|a| a == "-s" || a == "-t") {
                return self.argv.get(pos + 1).map(String::as_str);
            }
        }
        None
    }

    pub fn to_json_value(&self) -> Value {
        let mut m = self.extra.clone();
        m.insert("label".into(), json!(self.label));
        m.insert("sub".into(), json!(self.sub));
        m.insert("icon".into(), json!(self.icon));
        if self.argv.is_empty() {
            m.insert("argv".into(), json!([]));
        } else {
            m.insert("argv".into(), json!(self.argv));
        }
        m.insert("cwd".into(), json!(self.cwd));
        match &self.color {
            Some(c) if !c.is_empty() => m.insert("color".into(), json!(c)),
            _ => m.insert("color".into(), Value::Null),
        };
        if self.asleep {
            m.insert("asleep".into(), json!(true));
        } else {
            m.remove("asleep");
        }
        if self.preview {
            m.insert("preview".into(), json!(true));
        } else {
            m.remove("preview");
        }
        if let Some(ref ai) = self.ai_sessions {
            m.insert("ai_sessions".into(), ai.clone());
        }
        if self.tg {
            m.insert("tg".into(), json!(true));
        }
        if self.hunt {
            m.insert("hunt".into(), json!(true));
        }
        if self.track_cwd {
            m.insert("track_cwd".into(), json!(true));
        }
        Value::Object(m)
    }

    pub fn from_json_value(v: &Value) -> Option<Self> {
        let obj = v.as_object()?;
        let label = obj
            .get("label")
            .and_then(|x| x.as_str())
            .unwrap_or("Tab")
            .to_string();
        let sub = obj
            .get("sub")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let icon = obj
            .get("icon")
            .and_then(|x| x.as_str())
            .unwrap_or("utilities-terminal-symbolic")
            .to_string();
        let argv: Vec<String> = obj
            .get("argv")
            .and_then(|x| x.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|i| i.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let cwd = obj
            .get("cwd")
            .and_then(|x| x.as_str())
            .unwrap_or("~")
            .to_string();
        let color = obj
            .get("color")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let asleep = obj.get("asleep").and_then(|x| x.as_bool()).unwrap_or(false);
        let preview = obj.get("preview").and_then(|x| x.as_bool()).unwrap_or(false);
        let ai_sessions = obj.get("ai_sessions").cloned();
        let tg = obj.get("tg").and_then(|x| x.as_bool()).unwrap_or(false);
        let hunt = obj.get("hunt").and_then(|x| x.as_bool()).unwrap_or(false);
        let track_cwd = obj
            .get("track_cwd")
            .and_then(|x| x.as_bool())
            .unwrap_or(false);

        let known = [
            "label",
            "sub",
            "icon",
            "argv",
            "cwd",
            "color",
            "asleep",
            "preview",
            "ai_sessions",
            "tg",
            "hunt",
            "track_cwd",
        ];
        let mut extra = Map::new();
        for (k, val) in obj {
            if !known.contains(&k.as_str()) {
                extra.insert(k.clone(), val.clone());
            }
        }
        Some(Self {
            label,
            sub,
            icon,
            argv,
            cwd,
            color,
            asleep,
            preview,
            ai_sessions,
            tg,
            hunt,
            track_cwd,
            extra,
        })
    }
}

pub fn load_saved_tabs(sessions_path: &Path) -> Vec<SavedTab> {
    let raw = load_sessions(sessions_path).unwrap_or_default();
    raw.iter().filter_map(SavedTab::from_json_value).collect()
}

pub fn write_saved_tabs(sessions_path: &Path, tabs: &[SavedTab]) {
    let arr: Vec<Value> = tabs.iter().map(SavedTab::to_json_value).collect();
    let _ = save_sessions(sessions_path, &arr);
}

pub fn resolve_data_dir() -> PathBuf {
    let share = share_dir();
    if share.join("chat.html").is_file() {
        return share;
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if dir.join("chat.html").is_file() {
                return dir.to_path_buf();
            }
            if let Some(repo) = dir
                .parent()
                .and_then(Path::parent)
                .and_then(Path::parent)
            {
                if repo.join("chat.html").is_file() {
                    return repo.to_path_buf();
                }
            }
        }
    }
    share
}

pub fn resolve_tty_shim() -> Option<String> {
    let home = std::env::var_os("HOME").unwrap_or_default();
    let candidates = [
        PathBuf::from(&home).join(".local/bin/tty_shim"),
        PathBuf::from(&home).join(".local/bin/tty_shim.py"),
    ];
    for c in candidates {
        if c.is_file() {
            return Some(c.to_string_lossy().into_owned());
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join("tty_shim");
            if sibling.is_file() {
                return Some(sibling.to_string_lossy().into_owned());
            }
        }
    }
    None
}

/// Build spawn argv, automatically wrapping `tmux` clients in native `tty_shim`
/// so DA queries are stripped and SIGWINCH reaches tmux reliably.
pub fn spawn_argv_for(argv: &[String]) -> Vec<String> {
    if argv.is_empty() {
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".to_string());
        return vec![shell];
    }
    if argv.first().map(String::as_str) == Some("tmux") {
        if let Some(shim) = resolve_tty_shim() {
            let mut wrapped = vec![shim];
            wrapped.extend(argv.iter().cloned());
            return wrapped;
        }
    }
    argv.to_vec()
}

/// Capture tmux pane content with ANSI escapes (`tmux capture-pane -p -e`)
/// or plain text for remote `/api/tabs/<id>/screen`.
pub fn tmux_capture_pane(session: &str, ansi: bool, back_lines: usize) -> Option<Vec<String>> {
    let mut args = vec!["capture-pane", "-p", "-t", session];
    if ansi {
        args.push("-e");
    }
    let start_flag;
    if back_lines > 0 {
        start_flag = format!("-{back_lines}");
        args.extend(["-S", &start_flag]);
    }
    let out = Command::new("tmux").args(&args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let txt = String::from_utf8_lossy(&out.stdout);
    Some(txt.lines().map(str::to_string).collect())
}

pub fn tmux_kill_session(session: &str) {
    let _ = Command::new("tmux")
        .args(["kill-session", "-t", session])
        .status();
}

pub fn expand_tilde(raw: &str) -> String {
    if raw == "~" {
        std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string())
    } else if let Some(rest) = raw.strip_prefix("~/") {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
        format!("{home}/{rest}")
    } else if raw.trim().is_empty() {
        std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string())
    } else {
        raw.to_string()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuickCmd {
    pub cmd: String,
    #[serde(default = "default_true")]
    pub enter: bool,
}

fn default_true() -> bool {
    true
}

pub fn load_commands(path: &Path) -> Vec<QuickCmd> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

pub fn save_commands(path: &Path, cmds: &[QuickCmd]) {
    if let Ok(val) = serde_json::to_value(cmds) {
        let _ = write_json_atomic(path, &val, Some(0o600));
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TelegramSecrets {
    #[serde(default)]
    pub bot_token: String,
    #[serde(default)]
    pub chat_id: String,
}

pub fn load_telegram_secrets() -> TelegramSecrets {
    let p = config_dir().join("telegram.json");
    let Ok(raw) = fs::read_to_string(p) else {
        return TelegramSecrets::default();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

pub fn save_telegram_secrets(token: &str, chat_id: &str) {
    let p = config_dir().join("telegram.json");
    let sec = TelegramSecrets {
        bot_token: token.trim().to_string(),
        chat_id: chat_id.trim().to_string(),
    };
    if let Ok(val) = serde_json::to_value(sec) {
        let _ = write_json_atomic(&p, &val, Some(0o600));
    }
}

/// Detect connected USB/ACM serial ports (`/dev/ttyUSB*`, `/dev/ttyACM*`).
pub fn detect_serial_ports() -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(rd) = fs::read_dir("/dev") {
        for ent in rd.flatten() {
            if let Some(name) = ent.file_name().to_str() {
                if name.starts_with("ttyUSB") || name.starts_with("ttyACM") {
                    out.push(format!("/dev/{name}"));
                }
            }
        }
    }
    out.sort();
    out
}

pub fn ssh_tool_dir() -> PathBuf {
    PathBuf::from(expand_tilde("~/senao-tools/ssh_tool"))
}

pub fn has_ssh_tool() -> bool {
    let d = ssh_tool_dir();
    d.is_dir() && (d.join("connect.sh").is_file() || d.join("connect.py").is_file())
}

pub fn ssh_tool_envs() -> Vec<String> {
    let py = ssh_tool_dir().join("connect.py");
    if !py.is_file() {
        return Vec::new();
    }
    let Ok(out) = Command::new("python3")
        .arg(py)
        .arg("--list-envs")
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Resolve transcript JSONL path for a mirrored AI tab (hook `.tx` / line 2, Codex rollout, or Agy log).
pub fn resolve_tab_transcript(hooks_dir: &Path, key: &str, cli: &str, argv: &[String]) -> Option<String> {
    if !key.is_empty() {
        let tx = hooks_dir.join(format!("{key}.tx"));
        if let Ok(raw) = fs::read_to_string(&tx) {
            let p = raw.trim();
            if !p.is_empty() && Path::new(p).is_file() {
                return Some(p.to_string());
            }
        }
        let hook_f = hooks_dir.join(key);
        if let Ok(raw) = fs::read_to_string(&hook_f) {
            if let Some(line2) = raw.lines().nth(1) {
                let p = line2.trim();
                if p.starts_with('/') && Path::new(p).is_file() {
                    return Some(p.to_string());
                }
            }
        }
    }

    // Extract UUIDs from argv or `<key>.codex`
    let mut sids: Vec<String> = Vec::new();
    for tok in argv {
        if tok.len() == 36 && tok.chars().filter(|&c| c == '-').count() == 4 {
            sids.push(tok.clone());
        }
    }
    if cli == "codex" && !key.is_empty() {
        if let Ok(raw) = fs::read_to_string(hooks_dir.join(format!("{key}.codex"))) {
            for s in raw.split_whitespace() {
                sids.push(s.to_string());
            }
        }
        let sessions_root = PathBuf::from(expand_tilde("~/.codex/sessions"));
        for sid in sids.iter().rev() {
            if let Some(found) = find_file_containing(&sessions_root, sid, 4) {
                return Some(found.to_string_lossy().into_owned());
            }
        }
    }
    if cli == "agy" {
        let brain = PathBuf::from(expand_tilde("~/.gemini/antigravity-cli/brain"));
        for sid in sids.iter().rev() {
            let p = brain.join(sid).join(".system_generated/logs/transcript.jsonl");
            if p.is_file() {
                return Some(p.to_string_lossy().into_owned());
            }
        }
    }
    None
}

fn find_file_containing(dir: &Path, needle: &str, depth: usize) -> Option<PathBuf> {
    if depth == 0 || !dir.is_dir() {
        return None;
    }
    let rd = fs::read_dir(dir).ok()?;
    let mut newest: Option<PathBuf> = None;
    for ent in rd.flatten() {
        let p = ent.path();
        if p.is_dir() {
            if let Some(hit) = find_file_containing(&p, needle, depth - 1) {
                if newest.as_ref().is_none_or(|n| hit > *n) {
                    newest = Some(hit);
                }
            }
        } else if p
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.contains(needle) && n.ends_with(".jsonl"))
            && newest.as_ref().is_none_or(|n| p > *n)
        {
            newest = Some(p);
        }
    }
    newest
}
