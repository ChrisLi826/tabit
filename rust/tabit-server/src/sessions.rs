//! The New chat form's "Conversation" list: a folder's past Claude, Codex,
//! Grok or Antigravity conversations that no tab holds, newest first
//! (Python's `_ai_folder_sessions`, `_claude_free_sessions`,
//! `_claude_session_title`, tabit_chat's `codex_sessions`, `grok_sessions`,
//! `agy_sessions`). Only reads files; the roots are passed in so tests use
//! their own folders. Each row is `{"id", "title", "ts"}` (ts: mtime, seconds).

use regex::Regex;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::UNIX_EPOCH;
use tabit_chat::translate::{codex_events, grok_events};

const UUID_RE: &str = r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}";

/// Where each AI keeps its conversations.
#[derive(Debug, Clone)]
pub struct SessionRoots {
    pub claude_projects: PathBuf, // $CLAUDE_CONFIG_DIR or ~/.claude, then projects
    pub codex_sessions: PathBuf,  // $CODEX_HOME or ~/.codex, then sessions
    pub grok_sessions: PathBuf,   // ~/.grok/sessions
    pub agy_dir: PathBuf,         // ~/.gemini/antigravity-cli
}

impl SessionRoots {
    pub fn from_env() -> Self {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        let env_dir = |k: &str, dflt: &str| match std::env::var(k) {
            Ok(v) if !v.is_empty() => expand(&v, &home),
            _ => home.join(dflt),
        };
        Self {
            claude_projects: env_dir("CLAUDE_CONFIG_DIR", ".claude").join("projects"),
            codex_sessions: env_dir("CODEX_HOME", ".codex").join("sessions"),
            grok_sessions: home.join(".grok/sessions"),
            agy_dir: home.join(".gemini/antigravity-cli"),
        }
    }
}

fn expand(p: &str, home: &Path) -> PathBuf {
    match p.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None if p == "~" => home.to_path_buf(),
        None => PathBuf::from(p),
    }
}

fn mtime(p: &Path) -> Option<f64> {
    let t = fs::metadata(p).ok()?.modified().ok()?;
    Some(t.duration_since(UNIX_EPOCH).ok()?.as_secs_f64())
}

/// A folder as typed and as it really is: a session names either.
fn folders(cwd: &Path) -> Vec<PathBuf> {
    let mut out = vec![cwd.to_path_buf()];
    if let Ok(real) = fs::canonicalize(cwd) {
        if real != cwd {
            out.push(real);
        }
    }
    out
}

fn squash(text: &str, n: usize) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(n).collect()
}

/// The folder's conversations that no tab holds: the form's list. `cwd` is
/// already expanded. An AI that is not one of the four gives [].
pub fn folder_sessions(roots: &SessionRoots, cli: &str, cwd: &Path, used: &HashSet<String>) -> Vec<Value> {
    let found = match cli {
        "claude" => return claude_free_sessions(&roots.claude_projects, cwd, used, 20),
        "codex" => codex_sessions(&roots.codex_sessions, cwd, 20),
        "grok" => grok_sessions(&roots.grok_sessions, cwd, 20),
        "agy" => agy_sessions(&roots.agy_dir, cwd, 20),
        _ => return Vec::new(),
    };
    found
        .into_iter()
        .filter(|s| !s.get("id").and_then(|v| v.as_str()).is_some_and(|id| used.contains(id)))
        .collect()
}

/// Claude's sessions of a folder that no tab holds, newest first, only the
/// ones with a title (a headless one has none).
pub fn claude_free_sessions(projects: &Path, cwd: &Path, used: &HashSet<String>, limit: usize) -> Vec<Value> {
    static SID: OnceLock<Regex> = OnceLock::new();
    let sid_re = SID.get_or_init(|| Regex::new(&format!("^{UUID_RE}$")).unwrap());
    let slug = Regex::new(r"[^A-Za-z0-9]").unwrap();
    let mut dirs: Vec<PathBuf> = Vec::new();
    for p in folders(cwd) {
        let d = projects.join(slug.replace_all(&p.to_string_lossy(), "-").as_ref());
        if !dirs.contains(&d) {
            dirs.push(d);
        }
    }
    let mut files: Vec<(f64, String, PathBuf)> = Vec::new();
    for d in dirs {
        for e in fs::read_dir(&d).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let Some(sid) = name.strip_suffix(".jsonl") else { continue };
            if sid_re.is_match(sid) {
                if let Some(t) = mtime(&e.path()) {
                    files.push((t, sid.to_string(), e.path()));
                }
            }
        }
    }
    files.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
    let mut out = Vec::new();
    for (t, sid, full) in files {
        if used.contains(&sid) {
            continue;
        }
        if let Some(title) = claude_session_title(&full) {
            out.push(json!({ "id": sid, "title": squash(&title, 60), "ts": t }));
        }
        if out.len() >= limit {
            break;
        }
    }
    out
}

/// A session's title: its /rename name, else the title Claude gave it, else
/// its first prompt; None for one with neither, or one run headless (the
/// SDK). Reads only the head and the tail: a transcript can be many MB.
pub fn claude_session_title(path: &Path) -> Option<String> {
    const PART: u64 = 128 << 10;
    let mut f = fs::File::open(path).ok()?;
    let size = f.metadata().ok()?.len();
    let mut head = Vec::new();
    (&mut f).take(PART).read_to_end(&mut head).ok()?;
    f.seek(SeekFrom::Start(size.saturating_sub(PART))).ok()?;
    let mut tail = Vec::new();
    f.read_to_end(&mut tail).ok()?;
    if contains(&head, b"\"entrypoint\":\"sdk-") {
        return None;
    }
    let lines = |blob: &[u8], needle: &[u8]| -> Vec<Value> {
        blob.split(|&b| b == b'\n')
            .filter(|l| contains(l, needle))
            .filter_map(|l| serde_json::from_slice::<Value>(l).ok())
            .collect()
    };
    for (kind, key) in [("custom-title", "customTitle"), ("ai-title", "aiTitle")] {
        let needle = format!("\"type\":\"{kind}\"");
        for blob in [&tail, &head] {
            let found = lines(blob, needle.as_bytes())
                .into_iter()
                .filter_map(|d| d.get(key).and_then(|v| v.as_str()).map(str::to_string))
                .rfind(|t| !t.trim().is_empty());
            if let Some(t) = found {
                return Some(t.trim().to_string());
            }
        }
    }
    head.split(|&b| b == b'\n')
        .filter(|l| contains(l, b"\"type\":\"user\"") && !contains(l, b"\"isMeta\":true"))
        .filter_map(|l| serde_json::from_slice::<Value>(l).ok())
        .find_map(|d| claude_prompt_text(d.get("message")))
}

/// The text of a prompt the user typed, or None for a tool result, a
/// command, a hook message or an interrupt line.
fn claude_prompt_text(message: Option<&Value>) -> Option<String> {
    let content = message?.get("content")?;
    let text = match content {
        Value::Array(blocks) => {
            if blocks.iter().any(|b| b.get("type").and_then(|v| v.as_str()) == Some("tool_result")) {
                return None;
            }
            blocks
                .iter()
                .filter(|b| b.get("type").and_then(|v| v.as_str()) == Some("text"))
                .map(|b| b.get("text").and_then(|v| v.as_str()).unwrap_or(""))
                .collect::<Vec<_>>()
                .join(" ")
        }
        Value::String(s) => s.clone(),
        _ => return None,
    };
    (!text.trim().is_empty() && !text.starts_with('<') && !text.starts_with("[Request interrupted"))
        .then(|| text.trim().to_string())
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// The first thing typed in a session file, read from its head, or "".
fn first_typed(path: &Path, events_of: fn(&Value) -> Vec<Value>) -> String {
    let Ok(f) = fs::File::open(path) else { return String::new() };
    let mut blob = Vec::new();
    if f.take(512 << 10).read_to_end(&mut blob).is_err() {
        return String::new();
    }
    for line in blob.split(|&b| b == b'\n') {
        let Ok(raw) = serde_json::from_slice::<Value>(line) else { continue };
        for e in events_of(&raw) {
            let text = e.get("text").and_then(|v| v.as_str()).unwrap_or("");
            if e.get("t").and_then(|v| v.as_str()) == Some("user") && !text.trim().is_empty() {
                return squash(text, 80);
            }
        }
    }
    String::new()
}

/// Codex conversations in a folder that someone typed in, newest first.
/// Each rollout's folder and id come from its first 8 KB, where
/// session_meta names them before its long instructions.
pub fn codex_sessions(root: &Path, cwd: &Path, limit: usize) -> Vec<Value> {
    static CWD: OnceLock<Regex> = OnceLock::new();
    static ID: OnceLock<Regex> = OnceLock::new();
    let cwd_re = CWD.get_or_init(|| Regex::new(r#""cwd"\s*:\s*("(?:[^"\\]|\\.)*")"#).unwrap());
    let id_re = ID.get_or_init(|| Regex::new(r#""id"\s*:\s*"([0-9a-f-]{36})""#).unwrap());
    let mut files: Vec<(f64, PathBuf)> = Vec::new();
    let subdirs = |d: &Path| -> Vec<PathBuf> {
        fs::read_dir(d).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect()
    };
    for y in subdirs(root) {
        for m in subdirs(&y) {
            for d in subdirs(&m) {
                for e in fs::read_dir(&d).into_iter().flatten().flatten() {
                    let name = e.file_name().to_string_lossy().into_owned();
                    if name.starts_with("rollout-") && name.ends_with(".jsonl") {
                        if let Some(t) = mtime(&e.path()) {
                            files.push((t, e.path()));
                        }
                    }
                }
            }
        }
    }
    files.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
    let want: Vec<String> = folders(cwd).iter().map(|p| p.to_string_lossy().into_owned()).collect();
    let mut out = Vec::new();
    for (t, path) in files {
        let Ok(f) = fs::File::open(&path) else { continue };
        let mut top = Vec::new();
        if f.take(8192).read_to_end(&mut top).is_err() {
            continue;
        }
        let top = String::from_utf8_lossy(&top);
        let (Some(w), Some(sid)) = (cwd_re.captures(&top), id_re.captures(&top)) else { continue };
        let Ok(where_) = serde_json::from_str::<String>(&w[1]) else { continue };
        if !want.contains(&where_) {
            continue;
        }
        let title = first_typed(&path, codex_events);
        if !title.is_empty() {
            out.push(json!({ "id": &sid[1], "title": title, "ts": t }));
            if out.len() >= limit {
                break;
            }
        }
    }
    out
}

/// Python's urllib.parse.quote(s, safe=""): all but letters, digits and `_.-~`.
fn quote_all(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Grok conversations in a folder that someone typed in, newest first.
pub fn grok_sessions(root: &Path, cwd: &Path, limit: usize) -> Vec<Value> {
    let mut found: Vec<(f64, String, PathBuf)> = Vec::new();
    for folder in folders(cwd) {
        let d = root.join(quote_all(&folder.to_string_lossy()));
        for e in fs::read_dir(&d).into_iter().flatten().flatten() {
            let path = e.path().join("updates.jsonl");
            if let Some(t) = mtime(&path) {
                found.push((t, e.file_name().to_string_lossy().into_owned(), path));
            }
        }
    }
    found.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
    let (mut out, mut seen) = (Vec::new(), HashSet::new());
    for (t, sid, path) in found {
        if !seen.insert(sid.clone()) {
            continue; // a folder and its real path both hold it
        }
        let title = first_typed(&path, grok_events);
        if !title.is_empty() {
            out.push(json!({ "id": sid, "title": title, "ts": t }));
            if out.len() >= limit {
                break;
            }
        }
    }
    out
}

/// Antigravity conversations in a folder, newest first, from the list it
/// keeps of them (not its sub-agents' own). Its list is SQLite: read with
/// the `sqlite3` program, read-only; none installed (or a new layout): [].
pub fn agy_sessions(root: &Path, cwd: &Path, limit: usize) -> Vec<Value> {
    let db = root.join("conversation_summaries.db");
    if !db.exists() {
        return Vec::new();
    }
    let out = Command::new("sqlite3")
        .args(["-readonly", "-json"])
        .arg(&db)
        .arg(
            "SELECT conversation_id, title, preview, workspace_uris, last_modified_time \
             FROM conversation_summaries WHERE parent_conversation_id = '' \
             ORDER BY last_modified_time DESC LIMIT 500",
        )
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    let rows: Vec<Value> = match out {
        Ok(o) if o.status.success() => serde_json::from_slice(&o.stdout).unwrap_or_default(),
        _ => return Vec::new(),
    };
    agy_rows(&rows, cwd, limit)
}

/// The rows of agy's list (as `sqlite3 -json` gives them) for one folder.
pub fn agy_rows(rows: &[Value], cwd: &Path, limit: usize) -> Vec<Value> {
    static SID: OnceLock<Regex> = OnceLock::new();
    let sid_re = SID.get_or_init(|| Regex::new(r"^[0-9a-f-]{36}$").unwrap());
    let mut want = HashSet::new();
    for f in folders(cwd) {
        let s = f.to_string_lossy().into_owned();
        // Python's quote(f): "/" stays
        let quoted: String = s.split('/').map(quote_all).collect::<Vec<_>>().join("/");
        want.insert(format!("file://{quoted}"));
        want.insert(format!("file://{s}"));
    }
    let text = |r: &Value, k: &str| match r.get(k) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(v) => v.to_string(),
    };
    let mut out = Vec::new();
    for r in rows {
        let Ok(uris) = serde_json::from_str::<Vec<String>>(&{
            let w = text(r, "workspace_uris");
            if w.is_empty() { "[]".to_string() } else { w }
        }) else {
            continue;
        };
        if !uris.iter().any(|u| want.contains(u)) {
            continue;
        }
        let title = text(r, "title");
        let name = squash(&if title.is_empty() { text(r, "preview") } else { title }, 80);
        let sid = text(r, "conversation_id");
        if name.is_empty() || !sid_re.is_match(&sid) {
            continue;
        }
        out.push(json!({ "id": sid, "title": name, "ts": utc_ts(&text(r, "last_modified_time")) }));
        if out.len() >= limit {
            break;
        }
    }
    out
}

/// "YYYY-MM-DD[T ]HH:MM:SS..." read as UTC, in seconds; 0 when it is not that.
fn utc_ts(s: &str) -> f64 {
    let b = s.as_bytes();
    if b.len() < 19 {
        return 0.0;
    }
    let num = |r: std::ops::Range<usize>| s.get(r).and_then(|x| x.parse::<i64>().ok());
    let (Some(y), Some(mo), Some(d), Some(h), Some(mi), Some(se)) =
        (num(0..4), num(5..7), num(8..10), num(11..13), num(14..16), num(17..19))
    else {
        return 0.0;
    };
    // days from 1970-01-01 (Howard Hinnant's days_from_civil)
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    (days * 86_400 + h * 3600 + mi * 60 + se) as f64
}

/// Session ids already open: those an AI tab's command names, and those its
/// hooks name (`<hooks>/<key>` line 2 is its transcript; `<key>.codex` lists
/// a Codex tab's sessions, the open one last). `keys`: the hook keys to read.
/// Python also asks `claude agents --json`; that runs programs, so not here:
/// the GUI's bridge (`sessions_op`) adds those ids.
pub fn held_session_ids(argvs: &[Vec<String>], hooks: &Path, keys: &[String]) -> HashSet<String> {
    static RX: OnceLock<Regex> = OnceLock::new();
    let rx = RX.get_or_init(|| Regex::new(UUID_RE).unwrap());
    let mut ids: HashSet<String> = HashSet::new();
    for argv in argvs {
        ids.extend(rx.find_iter(&argv.join(" ")).map(|m| m.as_str().to_string()));
    }
    for key in keys {
        if key.is_empty() || key.contains('/') || key.starts_with('.') {
            continue;
        }
        if let Ok(text) = fs::read_to_string(hooks.join(key)) {
            let tx = text.split('\n').nth(1).unwrap_or("");
            let p = Path::new(tx);
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let mut got: Vec<String> = rx.find_iter(&name).map(|m| m.as_str().to_string()).collect();
            if got.is_empty() {
                // a Grok transcript is <id>/updates.jsonl: its folder names it
                let dir = p.parent().and_then(|d| d.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                got = rx.find_iter(&dir).map(|m| m.as_str().to_string()).collect();
            }
            ids.extend(got);
        }
        if let Ok(text) = fs::read_to_string(hooks.join(format!("{key}.codex"))) {
            if let Some(last) = rx.find_iter(&text).last() {
                ids.insert(last.as_str().to_string());
            }
        }
    }
    ids
}
