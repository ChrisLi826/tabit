//! Session persistence (`sessions.json`), tty_shim wrapping, tmux helpers,
//! and asset/binary path lookup preserving 100% Python compatibility.

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tabit_core::config::{load_sessions, save_sessions, share_dir, write_json_atomic};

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
    pub tg: Option<Value>,
    pub hunt: bool,
    pub track_cwd: bool,
    pub extra: Map<String, Value>,
}

pub fn default_shell() -> String {
    std::env::var("SHELL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/bin/bash".to_string())
}

pub fn generate_tab_id() -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut raw = [0u8; 6];
    let ok = std::fs::File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut raw))
        .is_ok();
    if !ok {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let pid = std::process::id() as u128;
        let mut x = nanos ^ (pid.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        for b in &mut raw {
            *b = (x & 0xff) as u8;
            x = x.rotate_right(8).wrapping_add(31);
        }
    }
    raw.iter()
        .map(|b| ALPHABET[(*b as usize) % ALPHABET.len()] as char)
        .collect()
}

/// Whether a `/bin/sh -c` command runs local tmux: after an optional
/// leading `exec`, it starts with `tmux` (Python: `\s*(?:exec\s+)?tmux\s`).
/// Any other command (ssh to a remote tmux, echo ...) holds no local session.
pub fn runs_local_tmux(cmd: &str) -> bool {
    let s = cmd.trim_start();
    let s = s
        .strip_prefix("exec")
        .filter(|r| r.starts_with(char::is_whitespace))
        .map(str::trim_start)
        .unwrap_or(s);
    s.strip_prefix("tmux")
        .is_some_and(|r| r.starts_with(char::is_whitespace))
}

fn is_sh_c(argv: &[String]) -> bool {
    argv.len() >= 3 && matches!(argv[0].as_str(), "/bin/sh" | "sh") && argv[1] == "-c"
}

fn extract_tmux_session_from_shell(cmd: &str) -> Option<String> {
    if !runs_local_tmux(cmd) {
        return None;
    }
    let toks: Vec<&str> = cmd.split_whitespace().collect();
    for (idx, tok) in toks.iter().enumerate() {
        if *tok == "has-session" || *tok == "attach-session" || *tok == "attach" || *tok == "new-session" {
            for j in (idx + 1)..toks.len().min(idx + 6) {
                if toks[j] == "-t" || toks[j] == "-s" {
                    if let Some(val) = toks.get(j + 1) {
                        let clean = val
                            .trim_matches(|c: char| matches!(c, '\'' | '"' | ';' | ':' | '='));
                        if !clean.is_empty() && clean != "$@"{
                            return Some(clean.to_string());
                        }
                    }
                }
            }
        }
    }
    None
}

impl SavedTab {
    pub fn tg_id(&self) -> Option<&str> {
        self.tg
            .as_ref()
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
    }

    pub fn is_note(&self) -> bool {
        self.argv.first().map(String::as_str) == Some("__tabit_note__")
            || self.icon == "text-x-generic-symbolic"
    }

    pub fn note_path(&self) -> Option<String> {
        if self.argv.first().map(String::as_str) == Some("__tabit_note__") {
            if let Some(p) = self.argv.get(1).filter(|s| !s.trim().is_empty()) {
                return Some(expand_tilde(p));
            }
        }
        if let Some(p) = self
            .extra
            .get("file_path")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
        {
            return Some(expand_tilde(p));
        }
        if self.label.starts_with('/') {
            return Some(self.label.clone());
        }
        None
    }

    pub fn is_ai(&self) -> bool {
        // Python `_is_ai_icon`: ICON_AI (a plain AI tab) or ICON_AI_TMUX
        matches!(self.icon.as_str(), "tabit-ai" | "tabit-ai-tmux")
            || self.tmux_session().is_some_and(|s| s.starts_with("ai-"))
    }

    /// An AI tab saved as exited (Python `"exited": true`): restored without
    /// running it, and Resume (wake) starts it.
    pub fn saved_exited(&self) -> bool {
        self.is_ai()
            && !self.asleep
            && self.extra.get("exited").and_then(|v| v.as_bool()) == Some(true)
    }

    /// Store whether this tab is an exited AI tab, for the next restore.
    pub fn set_exited_flag(&mut self, exited: bool) {
        if exited && self.is_ai() && !self.asleep {
            self.extra.insert("exited".into(), json!(true));
        } else {
            self.extra.remove("exited");
        }
    }

    pub fn is_connect(&self) -> bool {
        self.icon == "tabit-connect-tmux"
    }

    pub fn tmux_session(&self) -> Option<String> {
        if self.argv.first().map(String::as_str) == Some("tmux") {
            if let Some(pos) = self.argv.iter().position(|a| a == "-s" || a == "-t") {
                return self.argv.get(pos + 1).map(|s| s.trim_start_matches('=').trim_end_matches(':').to_string());
            }
        }
        if is_sh_c(&self.argv) {
            return extract_tmux_session_from_shell(&self.argv[2]);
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
        if let Some(ref tg) = self.tg {
            if !tg.is_null() && tg != &Value::Bool(false) {
                m.insert("tg".into(), tg.clone());
            }
        } else {
            m.remove("tg");
        }
        if self.hunt {
            m.insert("hunt".into(), json!(true));
        }
        if self.track_cwd {
            m.insert("track_cwd".into(), json!(true));
            m.insert("sub".into(), json!("")); // the live folder; found again on reload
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
        let tg = obj
            .get("tg")
            .filter(|v| !v.is_null() && *v != &Value::Bool(false))
            .cloned();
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

pub fn load_saved_tabs(sessions_path: &Path) -> (Vec<SavedTab>, bool) {
    match load_sessions(sessions_path) {
        Ok(raw) => (raw.iter().filter_map(SavedTab::from_json_value).collect(), false),
        Err(e) => {
            eprintln!(
                "[tabit] cannot read {}; tabs will not be saved this run ({e})",
                sessions_path.display()
            );
            (Vec::new(), true)
        }
    }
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
        return vec![default_shell()];
    }
    let uses_tmux = argv.first().map(String::as_str) == Some("tmux")
        || (is_sh_c(argv) && runs_local_tmux(&argv[2]));
    if uses_tmux {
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
    let target = tmux_exact(session);
    let mut args = vec!["capture-pane", "-p", "-t", target.as_str()];
    if ansi {
        args.push("-e");
    }
    let start_flag;
    if back_lines > 0 {
        start_flag = format!("-{back_lines}");
        args.extend(["-S", &start_flag]);
    }
    let out = Command::new("tmux").args(tmux_sock(session)).args(&args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let txt = String::from_utf8_lossy(&out.stdout);
    Some(txt.lines().map(str::to_string).collect())
}

/// A `-t` target that names exactly this session. A bare `-t NAME` falls
/// back to a prefix match ("work" hits "work2"); `=NAME:` matches the whole
/// name only, and the ":" makes it a valid pane target too.
pub fn tmux_exact(name: &str) -> String {
    format!("={name}:")
}

/// AI tabs run on a tmux server of their own, so `tmux kill-server` on the
/// user's server does not take every agent with it. An ai-* session an older
/// tabit started stays on the default socket and is still found there.
pub const TMUX_AI_SOCKET: [&str; 2] = ["-L", "tabit"];
pub const TMUX_OLD_SOCKET: [&str; 2] = ["-L", "default"];
/// The scope of the server on TMUX_AI_SOCKET (tabit-tmux.scope holds the old one).
pub const TMUX_AI_SERVER_UNIT: &str = "tabit-tmux-tabit.scope";

/// Socket args for the tmux session `name` (Python `_tmux_sock`), with
/// `has(sock)` telling whether the server on `sock` has it.
///
/// ai-*: the tabit socket, or the default one while an older tabit's
/// session still runs there; a new one goes on the tabit socket. Any
/// other name is the user's own: no args and no probe, as before.
pub fn tmux_sock_with(name: &str, mut has: impl FnMut(&[&str]) -> bool) -> Vec<String> {
    if !name.starts_with("ai-") {
        return Vec::new();
    }
    let sock = [TMUX_AI_SOCKET, TMUX_OLD_SOCKET]
        .into_iter()
        .find(|s| has(s))
        .unwrap_or(TMUX_AI_SOCKET);
    sock.iter().map(|s| s.to_string()).collect()
}

/// `tmux_sock_with`, asking the real servers.
pub fn tmux_sock(name: &str) -> Vec<String> {
    let target = tmux_exact(name);
    tmux_sock_with(name, |sock| {
        crate::ai_launch::run_timeout(
            Command::new("tmux").args(sock).args(["has-session", "-t", &target]),
            std::time::Duration::from_secs(2),
        )
        .is_some_and(|(ok, _)| ok)
    })
}

/// Output lines of `tmux ARGS` (stderr too, as `run_timeout` gives it;
/// tmux writes none when it works); none with no server or on any error.
pub fn tmux_lines(args: &[&str]) -> Vec<String> {
    match crate::ai_launch::run_timeout(Command::new("tmux").args(args), std::time::Duration::from_secs(2)) {
        Some((true, out)) => out.lines().map(str::to_string).collect(),
        _ => Vec::new(),
    }
}

/// Bring a scrolled-up tmux tab back to the bottom before typing into it
/// from afar (Python `_tmux_unscroll`): in copy mode tmux takes keys as its
/// own commands, so the text never reaches the program.
pub fn tmux_unscroll(session: &str) {
    let target = tmux_exact(session);
    let sock = tmux_sock(session);
    let in_mode = Command::new("tmux")
        .args(&sock)
        .args(["display-message", "-p", "-t", &target, "#{pane_in_mode}"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "1")
        .unwrap_or(false);
    if in_mode {
        let _ = Command::new("tmux").args(&sock).args(["send-keys", "-X", "-t", &target, "cancel"]).output();
    }
}

/// Whether closing a tab should end its tmux session (Python
/// `_kill_row_tmux_session`): only tabit's own `ai-`/`conn-` sessions, and
/// only when no other open tab still holds it. Any other session is the
/// user's own: closing the tab only detaches.
pub fn should_kill_tmux_on_close<'a>(
    name: &str,
    others: impl IntoIterator<Item = &'a SavedTab>,
) -> bool {
    if !(name.starts_with("ai-") || name.starts_with("conn-")) {
        return false;
    }
    !others
        .into_iter()
        .any(|t| t.tmux_session().as_deref() == Some(name))
}

fn tmux_kill_args(session: &str) -> Vec<String> {
    vec!["kill-session".into(), "-t".into(), tmux_exact(session)]
}

pub fn tmux_kill_session(session: &str) {
    let _ = Command::new("tmux")
        .args(tmux_sock(session))
        .args(tmux_kill_args(session))
        .output();
}

/// Quote one word for `/bin/sh`, like Python `shlex.quote`.
pub fn sh_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".to_string();
    }
    if s
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "@%+=:,./-_".contains(c))
    {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

/// Per-session tmux options of an AI tab (Python `AI_TMUX_OPTS`): they keep
/// the AI status icons working and free Ctrl+B for Claude Code.
pub(crate) const AI_TMUX_OPTS: [(&str, &str); 4] = [
    ("set-titles", "on"),
    ("set-titles-string", "#{pane_title}"),
    ("status", "off"),
    ("prefix", "C-a"),
];

/// Wrap an AI command so it runs in a named tmux session, in the same form
/// as the non-scope branch of Python `_ai_tmux_argv`. Python only reads its
/// own wrapper back (`_ai_tmux_unwrap`, `_ai_cli_path_of`), so a tab saved
/// in this form still resumes after a rollback. The inner command is
/// Python's `cd PATH || exit 1; exec CLI ARGS`.
///
/// The wrapper an older tabit-rust saved (tabs are now built by
/// `ai_launch`); kept so tests show its tabs are still read.
#[cfg(test)]
pub fn ai_tmux_argv(inner: &[String], cwd: &str, session: &str) -> Vec<String> {
    let words: Vec<String> = inner.iter().map(|w| sh_quote(w)).collect();
    let cmd = format!(
        "cd {} || exit 1; exec {}",
        sh_quote(&expand_tilde(cwd)),
        words.join(" ")
    );
    let name = sh_quote(session);
    let tgt = sh_quote(&tmux_exact(session));
    let opts: Vec<String> = AI_TMUX_OPTS
        .iter()
        .map(|(k, v)| {
            format!(
                "tmux set-option -t {tgt} {} {} >/dev/null 2>&1;",
                sh_quote(k),
                sh_quote(v)
            )
        })
        .collect();
    let conf = expand_tilde("~/.tmux.conf");
    let src = if Path::new(&conf).is_file() {
        format!("tmux source-file {} >/dev/null 2>&1; ", sh_quote(&conf))
    } else {
        String::new()
    };
    // keep ";" a separate word: Python's unwrap reads the word after the
    // session name as the command
    vec![
        "/bin/sh".into(),
        "-c".into(),
        format!(
            "{src}tmux has-session -t {tgt} 2>/dev/null || tmux new-session -d -s {name} {} ; {} exec tmux attach-session -t {tgt}",
            sh_quote(&cmd),
            opts.join(" ")
        ),
    ]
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
    let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(&raw) else {
        return Vec::new();
    };
    arr.into_iter()
        .filter_map(|v| serde_json::from_value::<QuickCmd>(v).ok())
        .collect()
}

pub fn save_commands(path: &Path, cmds: &[QuickCmd]) {
    if let Ok(val) = serde_json::to_value(cmds) {
        let _ = write_json_atomic(path, &val, Some(0o600));
    }
}

/// Whether `s` is a lower-case UUID (`8-4-4-4-12` hex digits).
pub fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.char_indices().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == '-'
            } else {
                c.is_ascii_hexdigit() && !c.is_ascii_uppercase()
            }
        })
}

/// Every UUID inside `s`, in order.
pub fn uuids_in(s: &str) -> Vec<String> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 36 <= b.len() {
        if s.is_char_boundary(i) && s.is_char_boundary(i + 36) && is_uuid(&s[i..i + 36]) {
            out.push(s[i..i + 36].to_string());
            i += 36;
        } else {
            i += 1;
        }
    }
    out
}

/// The words that make `cli` go on with conversation `sid` (Python
/// `DEFAULT_AI_RESUME_ID` / `AI_RESUME_ID_ARGS`).
pub fn ai_resume_args(cli: &str, sid: &str) -> [String; 2] {
    let flag = match cli {
        "codex" => "resume",
        "agy" => "--conversation",
        _ => "--resume",
    };
    [flag.to_string(), sid.to_string()]
}

/// Rewrite one command string (the inner `exec CLI ...` of a tmux wrapper)
/// so it resumes `sid`: a `--session-id X` (claude/grok start a new
/// conversation with it) or an older resume id becomes `sid`, else the
/// resume words go right after the CLI word. None when no CLI word is found.
fn cmd_with_resume(cmd: &str, cli: &str, sid: &str) -> Option<String> {
    let [flag, _] = ai_resume_args(cli, sid);
    let new_flag = format!("{flag} ");
    for old_flag in ["--session-id ", new_flag.as_str()] {
        let mut from = 0;
        while let Some(pos) = cmd[from..].find(old_flag) {
            let at = from + pos;
            let id_at = at + old_flag.len();
            if cmd.get(id_at..id_at + 36).is_some_and(is_uuid) {
                return Some(format!("{}{new_flag}{sid}{}", &cmd[..at], &cmd[id_at + 36..]));
            }
            from = id_at;
        }
    }
    // insert after "exec <cli word>", the word may be a path ending in cli
    let mut from = 0;
    while let Some(pos) = cmd[from..].find("exec ") {
        let start = from + pos + 5;
        let rest = &cmd[start..];
        let lead = rest.len() - rest.trim_start_matches(['\'', '"']).len();
        let word_start = start + lead;
        let word_len = cmd[word_start..]
            .find(|c: char| c.is_whitespace() || matches!(c, '\'' | '"' | ';'))
            .unwrap_or(cmd.len() - word_start);
        let word = &cmd[word_start..word_start + word_len];
        if word.rsplit('/').next() == Some(cli) {
            let end = word_start + word_len;
            return Some(format!("{} {flag} {sid}{}", &cmd[..end], &cmd[end..]));
        }
        from = start;
    }
    None
}

/// The saved command of an AI tab, changed so its next start goes on with
/// conversation `sid` (what Python stores for a tab that may sleep). None
/// when that cannot be done safely: no CLI word found, or the command picks
/// a conversation its own way (`--continue`, `resume --last`).
pub fn argv_with_resume(argv: &[String], cli: &str, sid: &str) -> Option<Vec<String>> {
    if !is_uuid(sid) {
        return None;
    }
    let joined = argv.join(" ");
    if joined.contains("--continue") || joined.contains("resume --last") || joined.contains("--resume latest") {
        return None;
    }
    if is_sh_c(argv) && argv.len() == 3 {
        let cmd = cmd_with_resume(&argv[2], cli, sid)?;
        return Some(vec![argv[0].clone(), argv[1].clone(), cmd]);
    }
    if argv.first().and_then(|a| a.rsplit('/').next()) != Some(cli) {
        return None;
    }
    let [flag, _] = ai_resume_args(cli, sid);
    let mut out = argv.to_vec();
    for i in 1..out.len().saturating_sub(1) {
        if (out[i] == "--session-id" || out[i] == flag) && is_uuid(&out[i + 1]) {
            out[i] = flag;
            out[i + 1] = sid.to_string();
            return Some(out);
        }
    }
    out.insert(1, flag);
    out.insert(2, sid.to_string());
    Some(out)
}

/// Whether claude has saved conversation `sid` of folder `cwd` yet: it
/// writes the transcript only with the first message (Python
/// `_claude_session_saved`).
pub fn claude_session_saved(projects_dir: &Path, cwd: &str, sid: &str) -> bool {
    let real = fs::canonicalize(cwd).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    [cwd.to_string(), real].iter().filter(|p| !p.is_empty()).any(|p| {
        let slug: String = p.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
        projects_dir.join(slug).join(format!("{sid}.jsonl")).is_file()
    })
}

/// The conversation an AI tab can go on with after a sleep (Python
/// `_ai_current_sid` + `_ai_can_sleep`): the id in its transcript's path
/// (the hooks' transcript, Codex rollout, agy log), else the id its command
/// already resumes, which for claude must have been saved. None: nothing to
/// resume, so the tab must not sleep.
pub fn ai_resume_session(transcript: Option<&str>, argv: &[String], cli: &str, cwd: &str, claude_projects: &Path) -> Option<String> {
    if let Some(sid) = transcript.and_then(|t| uuids_in(t).pop()) {
        return Some(sid);
    }
    let sid = uuids_in(&argv.join(" ")).pop()?;
    match cli {
        "claude" => claude_session_saved(claude_projects, cwd, &sid).then_some(sid),
        "codex" | "agy" => Some(sid),
        _ => None,
    }
}

/// Remove what a tab's hooks wrote before it slept (`<key>`, `<key>.bg`):
/// it says "idle", and the new claude writes its own once up.
pub fn clear_hook_files(dir: &Path, key: &str) {
    if key.is_empty() || key.contains('/') {
        return;
    }
    let _ = fs::remove_file(dir.join(key));
    let _ = fs::remove_file(dir.join(format!("{key}.bg")));
}

/// Split a `/bin/sh` command into words like Python `shlex.split`: single
/// and double quotes, backslash escapes. None on an unclosed quote.
pub fn shlex_split(s: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\'' => {
                in_word = true;
                loop {
                    match it.next()? {
                        '\'' => break,
                        ch => cur.push(ch),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match it.next()? {
                        '"' => break,
                        '\\' => match it.next()? {
                            ch @ ('"' | '\\' | '$' | '`') => cur.push(ch),
                            '\n' => {}
                            ch => {
                                cur.push('\\');
                                cur.push(ch);
                            }
                        },
                        ch => cur.push(ch),
                    }
                }
            }
            '\\' => {
                in_word = true;
                if let Some(ch) = it.next() {
                    cur.push(ch);
                }
            }
            c if c.is_whitespace() => {
                if in_word {
                    out.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            c => {
                in_word = true;
                cur.push(c);
            }
        }
    }
    if in_word {
        out.push(cur);
    }
    Some(out)
}

/// The command a tmux-wrapped AI tab runs inside its session (Python
/// `_ai_tmux_unwrap`, both the Rust and the Python wrapper), else the
/// `sh -c` command, else the plain argv quoted back into one line.
pub fn ai_inner_cmd(argv: &[String]) -> String {
    if is_sh_c(argv) && argv.len() == 3 {
        if argv[2].contains(" new-session ") && runs_local_tmux(&argv[2]) {
            if let Some(toks) = shlex_split(&argv[2]) {
                let found = toks.iter().position(|t| t == "new-session").and_then(|i| {
                    let j = i + toks[i..].iter().position(|t| t == "-s")?;
                    let mut cmd = toks.get(j + 2)?.clone();
                    // in a scope: `set -- /bin/sh -c <cmd>` ... `"$@"`
                    if cmd.trim_end_matches(';') == "$@" {
                        let k = toks.iter().position(|t| t == "set")?;
                        cmd = toks.get(k + 4)?.clone();
                    }
                    Some(cmd.trim_end_matches(';').to_string())
                });
                if let Some(cmd) = found {
                    return cmd;
                }
            }
        }
        return argv[2].clone();
    }
    argv.iter().map(|w| sh_quote(w)).collect::<Vec<_>>().join(" ")
}

/// What an AI tab's command says about the AI it runs.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct AiCmdInfo {
    /// the program word: `claude`, or an account's `.../bin/claude`
    pub cli: String,
    pub model: String,
    pub effort: String,
    pub bypass: bool,
}

/// Read the program, `--model`, thinking effort (claude/agy `--effort`,
/// codex `-c model_reasoning_effort=`) and bypass off an AI tab's command
/// (Python `_ai_cli_path_of`, `_ai_model_of`, `_ai_effort_of`,
/// `_ai_has_bypass`). None when no program word is found.
pub fn parse_ai_cmd(argv: &[String]) -> Option<AiCmdInfo> {
    let inner = ai_inner_cmd(argv);
    let tail = match inner.rfind("exec ") {
        Some(i) => &inner[i + 5..],
        None => inner.as_str(),
    };
    let toks = shlex_split(tail)?;
    let cli = toks.first()?.clone();
    let mut info = AiCmdInfo { cli, ..Default::default() };
    let mut i = 1;
    while i < toks.len() {
        let t = toks[i].as_str();
        let next = toks.get(i + 1).cloned().unwrap_or_default();
        if t == "--model" {
            info.model = next;
            i += 1;
        } else if let Some(v) = t.strip_prefix("--model=") {
            info.model = v.to_string();
        } else if t == "--effort" {
            info.effort = next;
            i += 1;
        } else if let Some(v) = t.strip_prefix("--effort=") {
            info.effort = v.to_string();
        } else if t == "-c" && next.starts_with("model_reasoning_effort=") {
            info.effort = next["model_reasoning_effort=".len()..].to_string();
            i += 1;
        } else if t == "--dangerously-skip-permissions" {
            info.bypass = true;
        }
        i += 1;
    }
    Some(info)
}

/// Python `shutil.which`: the program's path when it runs, else None.
/// A name with a "/" is checked as a path.
pub fn which(name: &str) -> Option<String> {
    use std::os::unix::fs::PermissionsExt;
    let exec = |p: &Path| fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    if name.is_empty() {
        return None;
    }
    if name.contains('/') {
        return exec(Path::new(name)).then(|| name.to_string());
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(name)).find(|p| exec(p)).map(|p| p.to_string_lossy().into_owned())
}

/// The basename of a CLI path: `claude` for `~/x/bin/claude`.
pub fn cli_prog(cli: &str) -> &str {
    cli.trim_end_matches('/').rsplit('/').next().unwrap_or(cli)
}

/// Where tabit keeps the extra logins of claude or codex (Python
/// CLAUDE_ACCOUNTS_DIR / CODEX_ACCOUNTS_DIR); None for other AIs.
pub fn ai_accounts_root(prog: &str) -> Option<PathBuf> {
    match prog {
        "claude" => Some(share_dir().join("claude-accounts")),
        "codex" => Some(share_dir().join("codex-accounts")),
        _ => None,
    }
}

/// (name, cli) of each account under `root` whose `<name>/bin/<prog>` runs,
/// by name (Python `_ai_accounts`).
pub fn ai_accounts_in(root: &Path, prog: &str) -> Vec<(String, String)> {
    use std::os::unix::fs::PermissionsExt;
    let Ok(rd) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut names: Vec<String> = rd.flatten().filter_map(|e| e.file_name().to_str().map(str::to_string)).collect();
    names.sort();
    names
        .into_iter()
        .filter_map(|n| {
            let cli = root.join(&n).join("bin").join(prog);
            let ok = fs::metadata(&cli).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
            ok.then(|| (n, cli.to_string_lossy().into_owned()))
        })
        .collect()
}

/// The account a CLI path runs (`<root>/<name>/bin/<prog>`), or None for
/// the program itself (Python `_ai_account_of`).
pub fn ai_account_of_in(root: &Path, cli: &str) -> Option<String> {
    let cli = PathBuf::from(expand_tilde(cli));
    let home = cli.parent()?.parent()?;
    (home.parent()? == root).then(|| home.file_name()?.to_str().map(str::to_string))?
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

    // Extract UUIDs from argv (including inside `/bin/sh -c` wrappers) or `<key>.codex`
    let mut sids: Vec<String> = Vec::new();
    for item in argv {
        for tok in item.split(|c: char| !c.is_ascii_alphanumeric() && c != '-') {
            if tok.len() == 36 && tok.chars().filter(|&c| c == '-').count() == 4 {
                sids.push(tok.to_string());
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_tabs_save_no_sub() {
        // Python `_save_sessions`: the sub is the live folder, found on reload
        let mut t = SavedTab::from_json_value(&json!({
            "label": "shell", "sub": "~/old", "icon": "utilities-terminal-symbolic",
            "argv": ["/bin/bash"], "cwd": "/tmp", "track_cwd": true
        }))
        .unwrap();
        assert_eq!(t.to_json_value()["sub"], json!(""));
        assert_eq!(t.to_json_value()["track_cwd"], json!(true));
        t.track_cwd = false;
        assert_eq!(t.to_json_value()["sub"], json!("~/old"));
    }

    #[test]
    fn tg_string_and_tmux_wrapper_and_note_roundtrip() {
        let ai_json = json!({
            "label": "claude-test",
            "sub": "~/repo",
            "icon": "tabit-ai-tmux",
            "argv": [
                "/bin/sh",
                "-c",
                "tmux source-file ~/.tmux.conf; tmux has-session -t =ai-claude-ECC500-135b8e: 2>/dev/null || { set -- /bin/sh -c 'cd ~/repo; exec claude'; exec tmux new-session -s ai-claude-ECC500-135b8e \"$@\"; }; exec tmux attach-session -t =ai-claude-ECC500-135b8e"
            ],
            "cwd": "~/repo",
            "color": "teal",
            "tg": "mq74my"
        });
        let saved = SavedTab::from_json_value(&ai_json).unwrap();
        assert_eq!(saved.tg_id(), Some("mq74my"));
        assert_eq!(saved.tmux_session().as_deref(), Some("ai-claude-ECC500-135b8e"));
        assert!(saved.is_ai());
        assert!(!saved.is_note());
        assert_eq!(saved.to_json_value()["tg"], json!("mq74my"));

        let note_json = json!({
            "label": "plan.md",
            "sub": "/tmp",
            "icon": "text-x-generic-symbolic",
            "argv": ["__tabit_note__", "~/docs/plan.md"],
            "cwd": "~",
            "tg": "n12345"
        });
        let note = SavedTab::from_json_value(&note_json).unwrap();
        assert!(note.is_note());
        assert!(note.note_path().unwrap().ends_with("/docs/plan.md"));

        let shell_empty_json = json!({
            "label": "bash",
            "sub": "~",
            "icon": "utilities-terminal-symbolic",
            "argv": [],
            "cwd": "~"
        });
        let sh = SavedTab::from_json_value(&shell_empty_json).unwrap();
        assert!(!sh.is_note());
    }

    fn tab(argv: &[&str]) -> SavedTab {
        SavedTab::from_json_value(&json!({ "argv": argv })).unwrap()
    }

    #[test]
    fn only_a_command_that_runs_local_tmux_is_a_tmux_tab() {
        assert!(runs_local_tmux("tmux attach -t main"));
        assert!(runs_local_tmux("  exec tmux attach-session -t =main:"));
        assert!(!runs_local_tmux("ssh h tmux attach -t main"));
        assert!(!runs_local_tmux("echo tmux new-session -s x"));
        assert!(!runs_local_tmux("tmuxx attach -t main"));
        assert!(!runs_local_tmux("exectmux attach -t main"));

        let remote = tab(&["/bin/sh", "-c", "ssh h tmux attach -t main"]);
        assert_eq!(remote.tmux_session(), None);
        assert_eq!(spawn_argv_for(&remote.argv), remote.argv);
        let local = tab(&["sh", "-c", "exec tmux attach-session -t =work:"]);
        assert_eq!(local.tmux_session().as_deref(), Some("work"));
    }

    #[test]
    fn close_kills_only_unshared_ai_and_conn_sessions_by_exact_name() {
        let other = tab(&["tmux", "attach", "-t", "=ai-claude-1-x:"]);
        let none: [&SavedTab; 0] = [];
        assert!(should_kill_tmux_on_close("ai-claude-1-y", none));
        assert!(should_kill_tmux_on_close("conn-SN1", [&other]));
        assert!(!should_kill_tmux_on_close("main", none));
        assert!(!should_kill_tmux_on_close("work-ai-1", none));
        assert!(!should_kill_tmux_on_close("ai-claude-1-x", [&other]));
        assert_eq!(tmux_kill_args("ai-x"), ["kill-session", "-t", "=ai-x:"]);
        assert_eq!(tmux_exact("work"), "=work:");
    }

    /// `tmux_sock_with` with servers that hold `tabit` / `default`: the
    /// socket it picks and the probes it made.
    fn sock_on(name: &str, tabit: &[&str], default: &[&str]) -> (Vec<String>, Vec<String>) {
        let mut asked = Vec::new();
        let got = tmux_sock_with(name, |sock| {
            asked.push(sock.join(" "));
            match sock[1] {
                "tabit" => tabit.contains(&name),
                "default" => default.contains(&name),
                _ => false,
            }
        });
        (got, asked)
    }

    #[test]
    fn tmux_sock_finds_the_server_of_an_ai_session() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // the tabit socket first, even when both have it
        assert_eq!(sock_on("ai-a", &["ai-a"], &["ai-a"]), (v(&["-L", "tabit"]), v(&["-L tabit"])));
        // an older tabit's session on the default socket
        assert_eq!(sock_on("ai-a", &[], &["ai-a"]), (v(&["-L", "default"]), v(&["-L tabit", "-L default"])));
        // nowhere: a new one goes on the tabit socket
        assert_eq!(sock_on("ai-a", &[], &[]).0, v(&["-L", "tabit"]));
        // the user's own sessions get no args and no probe
        for name in ["conn-sn1", "work", "", "x-ai-1"] {
            assert_eq!(sock_on(name, &[name], &[name]), (vec![], vec![]));
        }
    }

    /// tty_shim wraps a tab whose command starts with tmux
    /// (`spawn_argv_for`): the old and the new AI wrappers both do.
    #[test]
    fn shim_takes_old_and_new_wrappers() {
        let sh = |c: &str| vec!["/bin/sh".to_string(), "-c".to_string(), c.to_string()];
        let old = "tmux has-session -t =ai-x: 2>/dev/null || tmux new-session -d -s ai-x 'exec claude' ; exec tmux attach-session -t =ai-x:";
        assert!(runs_local_tmux(old));
        for scopes in [false, true] {
            let new = crate::ai_launch::ai_tmux_wrap_with(&sh("exec claude"), "ai-x", scopes, None);
            assert!(new[2].ends_with(" exec tmux $S attach-session -t =ai-x:"));
            assert!(runs_local_tmux(&new[2]));
        }
    }

    /// Prints what the real servers say, for the live check script (not
    /// run by default; read-only, and only on a private test TMUX_TMPDIR).
    #[test]
    #[ignore]
    fn print_sockets() {
        let tmp = std::env::var("TMUX_TMPDIR").unwrap_or_default();
        if std::env::var_os("TMUX").is_some() || !tmp.starts_with("/tmp/tbt.") {
            return;
        }
        for name in std::env::var("TABIT_SOCK_NAMES").unwrap_or_default().split_whitespace() {
            println!("SOCK:{name} -> {}", tmux_sock(name).join(" "));
        }
        let names: Vec<String> = crate::ai_sessions::tmux_ai_sessions().into_iter().map(|r| r.0).collect();
        println!("SOCK:ai list: {}", names.join(" "));
    }

    #[test]
    fn sh_quote_matches_python_shlex_quote() {
        assert_eq!(sh_quote(""), "''");
        assert_eq!(sh_quote("=ai-x_1:"), "=ai-x_1:");
        assert_eq!(sh_quote("/home/a b"), "'/home/a b'");
        assert_eq!(sh_quote("it's"), "'it'\"'\"'s'");
        assert_eq!(sh_quote("#{pane_title}"), "'#{pane_title}'");
    }

    #[test]
    fn ai_tmux_argv_is_pythons_wrapper_and_reads_back() {
        let inner: Vec<String> = vec!["claude".into(), "--settings".into(), "/x/h.json".into()];
        let argv = ai_tmux_argv(&inner, "/home/u/my repo", "ai-claude-1-ab12cd");
        assert_eq!(argv[0], "/bin/sh");
        assert_eq!(argv[1], "-c");
        let cmd = &argv[2];
        assert!(cmd.contains("tmux has-session -t =ai-claude-1-ab12cd: 2>/dev/null || tmux new-session -d -s ai-claude-1-ab12cd 'cd '\"'\"'/home/u/my repo'\"'\"' || exit 1; exec claude --settings /x/h.json' ; tmux set-option"));
        assert!(cmd.ends_with("exec tmux attach-session -t =ai-claude-1-ab12cd:"));
        let saved = tab(&argv.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!(saved.tmux_session().as_deref(), Some("ai-claude-1-ab12cd"));
        assert!(saved.is_ai());
    }

    #[test]
    fn exited_ai_tab_flag_round_trips() {
        let mut ai = SavedTab::from_json_value(&json!({
            "icon": "tabit-ai-tmux", "argv": ["tmux", "attach", "-t", "=ai-claude-1-x:"], "exited": true
        }))
        .unwrap();
        assert!(ai.saved_exited());
        ai.set_exited_flag(false);
        assert!(!ai.saved_exited());
        assert!(ai.to_json_value().get("exited").is_none());
        ai.set_exited_flag(true);
        assert_eq!(ai.to_json_value()["exited"], json!(true));

        let mut shell = tab(&["/bin/bash"]);
        shell.set_exited_flag(true);
        assert!(!shell.saved_exited());
        assert!(shell.to_json_value().get("exited").is_none());
    }

    const SID: &str = "0f0e0d0c-1111-2222-3333-444455556666";
    const OLD: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";

    #[test]
    fn uuids_are_found_strictly() {
        assert!(is_uuid(SID));
        assert!(!is_uuid(&SID.to_uppercase()));
        assert_eq!(uuids_in(&format!("/p/{OLD}/x/{SID}.jsonl")), [OLD, SID]);
        assert!(uuids_in("no ids here").is_empty());
    }

    #[test]
    fn rust_wrapper_gets_resume_after_the_cli_word() {
        let inner: Vec<String> = vec!["claude".into(), "--settings".into(), "/x/h.json".into()];
        let argv = ai_tmux_argv(&inner, "/home/u/repo", "ai-claude-1-ab12cd");
        let out = argv_with_resume(&argv, "claude", SID).unwrap();
        assert!(out[2].contains(&format!("exec claude --resume {SID} --settings /x/h.json'")));
        // still the same session name, still read back as a tmux AI tab
        let t = tab(&out.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!(t.tmux_session().as_deref(), Some("ai-claude-1-ab12cd"));
        // a second sleep with a newer id replaces the old one
        let again = argv_with_resume(&out, "claude", OLD).unwrap();
        assert!(again[2].contains(&format!("exec claude --resume {OLD} --settings")));
        assert!(!again[2].contains(SID));
        let codex = ai_tmux_argv(&["codex".to_string()], "/w", "ai-codex-1-x");
        assert!(argv_with_resume(&codex, "codex", SID).unwrap()[2].contains(&format!("exec codex resume {SID}'")));
    }

    #[test]
    fn python_forms_and_plain_argv_resume_too() {
        let py = vec![
            "/bin/sh".to_string(),
            "-c".to_string(),
            format!("tmux has-session -t =ai-c: 2>/dev/null || {{ set -- /bin/sh -c 'cd ~/r; exec /home/u/.claude-accounts/w/claude --session-id {OLD}'; exec tmux new-session -s ai-c \"$@\"; }}"),
        ];
        let out = argv_with_resume(&py, "claude", SID).unwrap();
        assert!(out[2].contains(&format!("exec /home/u/.claude-accounts/w/claude --resume {SID}'")));
        let plain: Vec<String> = vec!["claude".into(), "--model".into(), "opus".into()];
        assert_eq!(argv_with_resume(&plain, "claude", SID).unwrap(), ["claude", "--resume", SID, "--model", "opus"]);
        let agy: Vec<String> = vec!["/usr/bin/agy".into()];
        assert_eq!(argv_with_resume(&agy, "agy", SID).unwrap(), ["/usr/bin/agy", "--conversation", SID]);
        let cont: Vec<String> = vec!["claude".into(), "--continue".into()];
        assert_eq!(argv_with_resume(&cont, "claude", SID), None);
        let other: Vec<String> = vec!["bash".into()];
        assert_eq!(argv_with_resume(&other, "claude", SID), None);
        assert_eq!(argv_with_resume(&plain, "claude", "not-an-id"), None);
    }

    #[test]
    fn resume_session_needs_a_saved_conversation() {
        let d = std::env::temp_dir().join(format!("tabit-proj-{}-{}", std::process::id(), generate_tab_id()));
        let argv: Vec<String> = vec!["claude".into(), "--resume".into(), SID.into()];
        assert_eq!(ai_resume_session(None, &argv, "claude", "/w/r", &d), None);
        fs::create_dir_all(d.join("-w-r")).unwrap();
        fs::write(d.join("-w-r").join(format!("{SID}.jsonl")), "").unwrap();
        assert_eq!(ai_resume_session(None, &argv, "claude", "/w/r", &d).as_deref(), Some(SID));
        let tx = format!("/h/.claude/projects/-w-r/{OLD}.jsonl");
        assert_eq!(ai_resume_session(Some(&tx), &argv, "claude", "/w/r", &d).as_deref(), Some(OLD));
        let fresh: Vec<String> = vec!["claude".into()];
        assert_eq!(ai_resume_session(None, &fresh, "claude", "/w/r", &d), None);
        assert_eq!(ai_resume_session(None, &argv, "grok", "/w/r", &d), None);
        // waking clears the old hook files only
        fs::write(d.join("ai-k"), "idle").unwrap();
        fs::write(d.join("ai-k.bg"), "{}").unwrap();
        fs::write(d.join("ai-k.usage"), "{}").unwrap();
        clear_hook_files(&d, "ai-k");
        assert!(!d.join("ai-k").exists() && !d.join("ai-k.bg").exists());
        assert!(d.join("ai-k.usage").exists());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn shlex_split_matches_python() {
        assert_eq!(shlex_split("a 'b c' \"d \\\"e\" f\\ g").unwrap(), ["a", "b c", "d \"e", "f g"]);
        assert_eq!(shlex_split("x'y'z ''").unwrap(), ["xyz", ""]);
        assert_eq!(shlex_split("'open"), None);
    }

    #[test]
    fn ai_command_is_read_through_either_wrapper() {
        let inner: Vec<String> = vec![
            "/h/.local/share/tabit/claude-accounts/work/bin/claude".into(),
            "--dangerously-skip-permissions".into(),
            "--model".into(),
            "opus".into(),
            "--effort".into(),
            "high".into(),
        ];
        let argv = ai_tmux_argv(&inner, "/w r", "ai-claude-1-x");
        assert!(ai_inner_cmd(&argv).starts_with("cd '/w r' || exit 1; exec "));
        let info = parse_ai_cmd(&argv).unwrap();
        assert_eq!(info.cli, "/h/.local/share/tabit/claude-accounts/work/bin/claude");
        assert_eq!((info.model.as_str(), info.effort.as_str(), info.bypass), ("opus", "high", true));
        let py = vec![
            "/bin/sh".to_string(),
            "-c".to_string(),
            "tmux has-session -t =ai-c: 2>/dev/null || { set -- /bin/sh -c 'cd ~/r; exec codex -c model_reasoning_effort=low --model=gpt-5'; exec tmux new-session -s ai-c \"$@\"; }".to_string(),
        ];
        let info = parse_ai_cmd(&py).unwrap();
        assert_eq!((info.cli.as_str(), info.model.as_str(), info.effort.as_str()), ("codex", "gpt-5", "low"));
        let plain: Vec<String> = vec!["agy".into(), "--model".into(), "m1".into()];
        assert_eq!(parse_ai_cmd(&plain).unwrap().model, "m1");
        assert_eq!(cli_prog("/a/bin/claude"), "claude");
    }

    #[test]
    fn accounts_are_found_and_named() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("tabit-acct-{}-{}", std::process::id(), generate_tab_id()));
        for (n, mode) in [("work", 0o755), ("broken", 0o644)] {
            let b = root.join(n).join("bin");
            fs::create_dir_all(&b).unwrap();
            fs::write(b.join("claude"), "#!/bin/sh\n").unwrap();
            fs::set_permissions(b.join("claude"), fs::Permissions::from_mode(mode)).unwrap();
        }
        let accts = ai_accounts_in(&root, "claude");
        assert_eq!(accts.len(), 1);
        assert_eq!(accts[0].0, "work");
        assert_eq!(ai_account_of_in(&root, &accts[0].1).as_deref(), Some("work"));
        assert_eq!(ai_account_of_in(&root, "claude"), None);
        assert_eq!(ai_account_of_in(&root, "/usr/bin/claude"), None);
        assert!(ai_accounts_in(&root.join("none"), "claude").is_empty());
        let _ = fs::remove_dir_all(&root);
    }
}
