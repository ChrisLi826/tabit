//! How an AI tab's command is built, in the exact form Python tabit saves
//! (tabit.py `_ai_argv`, `_ai_tmux_argv`, `_ai_launch_pair` and friends).
//!
//! Each AI tab has two commands: the one that runs now (launch) and the one
//! saved for the next time tabit opens it (stored). A new Claude tab runs
//! `exec claude --session-id X` but saves `claude --resume X || exec claude`,
//! so a restart goes on with its own conversation. Both use Python's text, so
//! a tab saved here still resumes after a rollback to Python tabit.

use crate::session::{
    expand_tilde, sh_quote, shlex_split, tmux_exact, AI_TMUX_OPTS, TMUX_AI_SERVER_UNIT, TMUX_AI_SOCKET, TMUX_OLD_SOCKET,
};
use tabit_core::lang::trf;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Python ICON_AI / ICON_AI_TMUX.
pub const ICON_AI: &str = "tabit-ai";
pub const ICON_AI_TMUX: &str = "tabit-ai-tmux";

/// Python DEFAULT_AI_TRY: tries for a CLI typed by hand.
pub const DEFAULT_AI_TRY: [&str; 3] = ["--continue", "resume --last", "--resume latest"];

/// One line of `ai_clis.json` (Python `_normalize_ai_entry`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiCliEntry {
    pub cli: String,
    /// arguments after the CLI, tried in order, then a plain start
    pub tries: Vec<String>,
    /// hand-added template that resumes one session (`{id}` is the id)
    pub resume_id: Option<String>,
}

/// Python DEFAULT_AI_CLIS.
pub fn default_ai_clis() -> Vec<AiCliEntry> {
    let e = |cli: &str, tries: &[&str]| AiCliEntry {
        cli: cli.into(),
        tries: tries.iter().map(|t| t.to_string()).collect(),
        resume_id: None,
    };
    vec![
        e("claude", &["--continue"]),
        e("codex", &["resume --last"]),
        e("grok", &["--continue"]),
        e("agy", &["-c", "--continue"]),
    ]
}

/// Python `_normalize_ai_entry`.
pub fn normalize_ai_entry(item: &Value) -> Option<AiCliEntry> {
    if let Some(s) = item.as_str() {
        let name = s.trim();
        if name.is_empty() {
            return None;
        }
        return Some(AiCliEntry {
            cli: name.into(),
            tries: DEFAULT_AI_TRY.iter().map(|t| t.to_string()).collect(),
            resume_id: None,
        });
    }
    let obj = item.as_object()?;
    let text = |v: Option<&Value>| match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    };
    let mut name = text(obj.get("cli")).trim().to_string();
    if name.is_empty() {
        name = text(obj.get("name")).trim().to_string();
    }
    if name.is_empty() {
        return None;
    }
    let truthy = |v: Option<&Value>| match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        _ => true,
    };
    let raw = if truthy(obj.get("try")) { obj.get("try") } else { obj.get("resume") };
    let tries: Vec<String> = match raw {
        Some(Value::String(s)) => s.split("||").map(|t| t.trim().to_string()).collect(),
        Some(Value::Array(a)) => a.iter().map(|t| text(Some(t)).trim().to_string()).collect(),
        _ => Vec::new(),
    };
    let tries = tries.into_iter().filter(|t| !t.is_empty()).collect();
    let rid = text(obj.get("resume_id")).trim().to_string();
    Some(AiCliEntry { cli: name, tries, resume_id: (!rid.is_empty()).then_some(rid) })
}

/// `~/.config/tabit/ai_clis.json` (Python AI_CLIS_FILE).
pub fn ai_clis_file() -> PathBuf {
    tabit_core::config::config_dir().join("ai_clis.json")
}

/// Python `_load_ai_clis`: the user's list, or the defaults.
pub fn load_ai_clis_from(path: &Path) -> Vec<AiCliEntry> {
    let data = std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
    if let Some(Value::Array(items)) = data {
        let mut out: Vec<AiCliEntry> = Vec::new();
        for it in &items {
            if let Some(e) = normalize_ai_entry(it) {
                if !out.iter().any(|o| o.cli == e.cli) {
                    out.push(e);
                }
            }
        }
        if !out.is_empty() {
            return out;
        }
    }
    default_ai_clis()
}

pub fn load_ai_clis() -> Vec<AiCliEntry> {
    load_ai_clis_from(&ai_clis_file())
}

/// Python `_save_ai_clis` (indent 2, a hand-added resume_id kept).
pub fn save_ai_clis_to(path: &Path, entries: &[AiCliEntry]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let data: Vec<Value> = entries
        .iter()
        .filter(|e| !e.cli.is_empty())
        .map(|e| {
            let mut m = serde_json::Map::new();
            m.insert("cli".into(), json!(e.cli));
            m.insert("try".into(), json!(e.tries));
            if let Some(r) = e.resume_id.as_ref().filter(|r| !r.is_empty()) {
                m.insert("resume_id".into(), json!(r));
            }
            Value::Object(m)
        })
        .collect();
    let text = serde_json::to_string_pretty(&Value::Array(data)).unwrap_or_else(|_| "[]".into());
    std::fs::write(path, text)
}

/// Python `_format_try_display` / `_parse_try_display`.
pub fn format_tries(tries: &[String]) -> String {
    tries.join(" || ")
}

pub fn parse_tries(text: &str) -> Vec<String> {
    text.split("||").map(str::trim).filter(|p| !p.is_empty()).map(str::to_string).collect()
}

/// The basename of a CLI path (Python `os.path.basename(cli.rstrip("/"))`).
pub fn prog_of(cli: &str) -> &str {
    let t = cli.trim_end_matches('/');
    t.rsplit('/').next().unwrap_or(t)
}

pub fn is_claude(cli: &str) -> bool {
    prog_of(cli) == "claude"
}

/// Python `_ai_resume_id_arg`: how this CLI resumes one named session.
pub fn resume_id_template(cli: &str, entries: &[AiCliEntry]) -> String {
    if let Some(r) = entries.iter().find(|e| e.cli == cli).and_then(|e| e.resume_id.clone()) {
        return r;
    }
    let by = |name: &str| match name {
        "codex" => Some("resume {id}"),
        "agy" => Some("--conversation {id}"),
        _ => None,
    };
    by(cli).or_else(|| by(prog_of(cli))).unwrap_or("--resume {id}").to_string()
}

/// Python `_ai_tries_with_id`: "resume <id>" in front of the normal tries.
pub fn tries_with_id(cli: &str, tries: &[String], session_id: &str, entries: &[AiCliEntry]) -> Vec<String> {
    let sid = session_id.trim();
    if sid.is_empty() {
        return tries.to_vec();
    }
    let template = resume_id_template(cli, entries);
    let first = if template.contains("{id}") {
        template.replace("{id}", sid)
    } else {
        format!("{template} {sid}").trim().to_string()
    };
    let mut out = vec![first.clone()];
    out.extend(tries.iter().filter(|t| **t != first).cloned());
    out
}

/// Files tabit adds to every claude (hooks) and codex (notify) it starts.
#[derive(Debug, Clone)]
pub struct AiTokens {
    pub hooks_file: String,
    pub notify_file: String,
}

impl AiTokens {
    /// Python CLAUDE_HOOKS_FILE / CODEX_NOTIFY_FILE.
    pub fn real() -> Self {
        let share = tabit_core::config::share_dir();
        Self {
            hooks_file: share.join("claude-hooks.json").to_string_lossy().into_owned(),
            notify_file: share.join("codex-notify.sh").to_string_lossy().into_owned(),
        }
    }

    fn notify_arg(&self) -> String {
        format!("notify=[\"{}\"]", self.notify_file)
    }
}

/// What one AI tab asks of its program besides the tries.
#[derive(Debug, Clone, Default)]
pub struct AiOpts {
    pub bypass: bool,
    pub model: String,
    pub effort: String,
}

/// Python `_ai_effort_tokens`.
fn effort_tokens(cli: &str, effort: &str) -> Vec<String> {
    if effort.is_empty() {
        return Vec::new();
    }
    match prog_of(cli) {
        "claude" | "agy" => vec!["--effort".into(), effort.into()],
        "codex" => vec!["-c".into(), format!("model_reasoning_effort={effort}")],
        _ => Vec::new(),
    }
}

/// Python `_ai_strip_bypass_tokens`: drop what tabit adds itself.
pub fn strip_tabit_tokens(tokens: &[String], t: &AiTokens) -> Vec<String> {
    let notify = t.notify_arg();
    let mut out = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i].as_str();
        let next = tokens.get(i + 1).map(String::as_str);
        if tok == "--dangerously-skip-permissions" {
            i += 1;
            continue;
        }
        let pair = match (tok, next) {
            ("--settings", Some(n)) => n == t.hooks_file,
            ("-c", Some(n)) => n == notify || n.starts_with("model_reasoning_effort="),
            ("--model", Some(_)) | ("--effort", Some(_)) => true,
            ("--permission-mode", Some(n)) => n == "bypassPermissions",
            _ => false,
        };
        if pair {
            i += 2;
            continue;
        }
        if tok.strip_prefix("--permission-mode=") == Some("bypassPermissions") {
            i += 1;
            continue;
        }
        out.push(tok.to_string());
        i += 1;
    }
    out
}

/// Python `_ai_argv`: `cd PATH || exit 1; CLI T1 TAIL || ... || exec CLI TAIL`.
pub fn ai_argv(cli: &str, path: &str, tries: &[String], o: &AiOpts, t: &AiTokens) -> Vec<String> {
    let c = sh_quote(cli);
    let d = sh_quote(path);
    let prog = prog_of(cli);
    let mut tail_toks: Vec<String> = Vec::new();
    if o.bypass && prog == "claude" {
        tail_toks.push("--dangerously-skip-permissions".into());
    }
    if prog == "claude" {
        tail_toks.extend(["--settings".to_string(), t.hooks_file.clone()]);
    } else if prog == "codex" {
        tail_toks.extend(["-c".to_string(), t.notify_arg()]);
    }
    if !o.model.is_empty() && matches!(prog, "claude" | "codex" | "agy") {
        tail_toks.extend(["--model".to_string(), o.model.clone()]);
    }
    tail_toks.extend(effort_tokens(cli, &o.effort));
    if prog == "grok" {
        tail_toks.push("--minimal".into());
    }
    let tail: Vec<String> = tail_toks.iter().map(|w| sh_quote(w)).collect();
    let tail = if tail.is_empty() { String::new() } else { format!(" {}", tail.join(" ")) };
    let mut cmds = Vec::new();
    for raw in tries {
        let tr = raw.trim();
        if tr.is_empty() {
            continue;
        }
        let toks = shlex_split(tr).unwrap_or_else(|| tr.split_whitespace().map(str::to_string).collect());
        let toks = strip_tabit_tokens(&toks, t);
        let extra: Vec<String> = toks.iter().map(|w| sh_quote(w)).collect();
        cmds.push(if extra.is_empty() { format!("{c}{tail}") } else { format!("{c} {}{tail}", extra.join(" ")) });
    }
    cmds.push(format!("exec {c}{tail}"));
    vec!["/bin/sh".into(), "-c".into(), format!("cd {d} || exit 1; {}", cmds.join(" || "))]
}

/// Python `_ai_scopes_on`: systemd-run is there and so is a user systemd.
pub fn ai_scopes_on() -> bool {
    let run = std::env::var("XDG_RUNTIME_DIR")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| format!("/run/user/{}", unsafe { libc::getuid() }));
    crate::session::which("systemd-run").is_some() && Path::new(&run).join("systemd").join("private").exists()
}

/// Python `_ai_scope_unit`: the scope of an AI tab's tmux session.
pub fn ai_scope_unit(session: &str) -> String {
    let safe: String = session
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '.' | '-') { c } else { '_' })
        .collect();
    format!("tabit-{safe}.scope")
}

fn user_tmux_conf() -> Option<String> {
    let p = expand_tilde("~/.tmux.conf");
    Path::new(&p).is_file().then_some(p)
}

fn is_sh_c3(argv: &[String]) -> bool {
    argv.len() == 3 && argv[0] == "/bin/sh"
}

/// Python `_ai_tmux_argv`: run `argv` in tmux session `session`, attaching
/// when it is there. With `scopes`, each agent gets a systemd scope of its
/// own so the OOM killer takes one agent, not all of tabit.
pub fn ai_tmux_wrap_with(argv: &[String], session: &str, scopes: bool, conf: Option<&str>) -> Vec<String> {
    if !is_sh_c3(argv) {
        return argv.to_vec();
    }
    let inner = sh_quote(&argv[2]);
    let name = sh_quote(session);
    let tgt = sh_quote(&tmux_exact(session));
    let (new_sock, old_sock) = (TMUX_AI_SOCKET.join(" "), TMUX_OLD_SOCKET.join(" "));
    // $S: the tabit socket, unless only the default one (an older tabit's
    // server) has this session. Both named with -L: a $TMUX in the
    // environment would win over a bare tmux and hide the old one.
    let pick = format!(
        "tmux {new_sock} has-session -t {tgt} 2>/dev/null || ! tmux {old_sock} has-session -t {tgt} 2>/dev/null \
&& S='{new_sock}' || S='{old_sock}' ; "
    );
    let opts: Vec<String> = AI_TMUX_OPTS
        .iter()
        .map(|(k, v)| format!("tmux $S set-option -t {tgt} {} {} >/dev/null 2>&1;", sh_quote(k), sh_quote(v)))
        .collect();
    let opts = opts.join(" ");
    let src = conf.map(|c| format!("tmux $S source-file {} >/dev/null 2>&1; ", sh_quote(c))).unwrap_or_default();
    if !scopes {
        return vec![
            "/bin/sh".into(),
            "-c".into(),
            format!(
                "{pick}{src}tmux $S has-session -t {tgt} 2>/dev/null || tmux $S new-session -d -s {name} {inner} ; {opts} exec tmux $S attach-session -t {tgt}"
            ),
        ];
    }
    let unit = sh_quote(&ai_scope_unit(session));
    let srv = TMUX_AI_SERVER_UNIT;
    let run = "systemd-run --user --scope -q --collect --slice=app.slice -p Delegate=yes";
    vec![
        "/bin/sh".into(),
        "-c".into(),
        format!(
            "{pick}{src}tmux $S has-session -t {tgt} 2>/dev/null || {{ set -- /bin/sh -c {inner} ; \
systemctl --user reset-failed {unit} {srv} >/dev/null 2>&1 ; \
systemctl --user is-active --quiet {unit} || set -- {run} --unit={unit} -- \"$@\" ; \
tmux $S list-sessions >/dev/null 2>&1 || {run} --unit={srv} -- tmux $S new-session -d -s {name} \"$@\" ; \
tmux $S has-session -t {tgt} 2>/dev/null || tmux $S new-session -d -s {name} \"$@\" ; }} ; {opts} exec tmux $S attach-session -t {tgt}"
        ),
    ]
}

/// The wrapper as this machine runs it (scope when it can, `~/.tmux.conf`).
pub fn ai_tmux_wrap(argv: &[String], session: &str) -> Vec<String> {
    ai_tmux_wrap_with(argv, session, ai_scopes_on(), user_tmux_conf().as_deref())
}

/// Python `_ai_tmux_unwrap`: (inner argv, tmux session) of a wrapped AI tab.
pub fn ai_tmux_unwrap(argv: &[String]) -> (Vec<String>, Option<String>) {
    // " new-session ", not "tmux new-session": the wrapper now says
    // "tmux $S new-session", and an older saved one still unwraps
    if !is_sh_c3(argv) || !argv[2].contains(" new-session ") || !crate::session::runs_local_tmux(&argv[2]) {
        return (argv.to_vec(), None);
    }
    let got = (|| {
        let toks = shlex_split(&argv[2])?;
        let i = toks.iter().position(|t| t == "new-session")?;
        let j = i + toks[i..].iter().position(|t| t == "-s")?;
        let mut cmd = toks.get(j + 2)?.clone();
        if cmd == "$@" {
            let k = toks.iter().position(|t| t == "set")?;
            cmd = toks.get(k + 4)?.clone();
        }
        Some((cmd.trim_end_matches(';').to_string(), toks.get(j + 1)?.clone()))
    })();
    match got {
        Some((cmd, sess)) => (vec!["/bin/sh".into(), "-c".into(), cmd], Some(sess)),
        None => (argv.to_vec(), None),
    }
}

/// Python `_ai_argv_plain`: the command with its tries stripped, so the
/// tab starts fresh (`cd PATH || exit 1; exec CLI ...`).
pub fn ai_argv_plain_with(argv: &[String], scopes: bool, conf: Option<&str>) -> Vec<String> {
    let (inner, session) = ai_tmux_unwrap(argv);
    if let Some(sess) = session {
        let plain = ai_argv_plain_with(&inner, scopes, conf);
        return ai_tmux_wrap_with(&plain, &sess, scopes, conf);
    }
    let marker = " || exit 1; ";
    if !is_sh_c3(argv) {
        return argv.to_vec();
    }
    let cmd = &argv[2];
    let Some(i) = cmd.find(marker) else {
        return argv.to_vec();
    };
    let cd_part = &cmd[..i];
    let rest = &cmd[i + marker.len()..];
    let exec_part = rest.rsplit(" || ").next().unwrap_or(rest);
    if !exec_part.starts_with("exec ") {
        return argv.to_vec();
    }
    vec!["/bin/sh".into(), "-c".into(), format!("{cd_part}{marker}{exec_part}")]
}

pub fn ai_argv_plain(argv: &[String]) -> Vec<String> {
    ai_argv_plain_with(argv, ai_scopes_on(), user_tmux_conf().as_deref())
}

/// Python `_ai_cli_path_of`: (cli, path) of an AI command, tmux or not.
pub fn ai_cli_path_of(argv: &[String]) -> Option<(String, String)> {
    let (inner, _sess) = ai_tmux_unwrap(argv);
    // the plain form; the wrapper flags do not matter for reading it
    let plain = ai_argv_plain_with(&inner, false, None);
    if plain.len() != 3 {
        return None;
    }
    let (cd_part, cli_quoted) = plain[2].split_once(" || exit 1; exec ")?;
    let path_quoted = cd_part.get(3..).unwrap_or("");
    let first = |s: &str, strip: &str| {
        shlex_split(s)
            .and_then(|t| t.into_iter().next())
            .unwrap_or_else(|| s.trim_matches(|c| strip.contains(c)).to_string())
    };
    Some((first(cli_quoted, "'\""), first(path_quoted, "'\"")))
}

/// Python `_ai_tries_of`: the try strings of a built AI command.
pub fn ai_tries_of(cmd: &str, t: &AiTokens) -> Vec<String> {
    let marker = " || exit 1; ";
    let Some(i) = cmd.find(marker) else {
        return Vec::new();
    };
    let parts: Vec<&str> = cmd[i + marker.len()..].split(" || ").collect();
    let mut out = Vec::new();
    for part in &parts[..parts.len().saturating_sub(1)] {
        let Some(toks) = shlex_split(part) else {
            continue;
        };
        if toks.len() > 1 {
            let mut rest = strip_tabit_tokens(&toks[1..], t);
            if prog_of(&toks[0]) == "grok" {
                rest.retain(|w| w != "--minimal");
            }
            if !rest.is_empty() {
                out.push(rest.join(" "));
            }
        }
    }
    out
}

fn inner_cmd_of(argv: &[String]) -> String {
    let (inner, _) = ai_tmux_unwrap(argv);
    if inner.len() == 3 {
        inner[2].clone()
    } else {
        String::new()
    }
}

/// Python `_ai_has_bypass`.
pub fn ai_has_bypass(argv: &[String]) -> bool {
    if argv.is_empty() {
        return false;
    }
    let (inner, _) = ai_tmux_unwrap(argv);
    let blob = if inner.len() == 3 { inner[2].clone() } else { inner.join(" ") };
    blob.contains("--dangerously-skip-permissions")
}

/// Python `_ai_model_of`: the `--model` a tab's command asks for, or "".
pub fn ai_model_of(argv: &[String]) -> String {
    let cmd = inner_cmd_of(argv);
    let words: Vec<&str> = cmd.split_whitespace().collect();
    for (i, w) in words.iter().enumerate() {
        let v = if *w == "--model" {
            words.get(i + 1).copied()
        } else {
            w.strip_prefix("--model=")
        };
        if let Some(v) = v.filter(|v| !v.is_empty()) {
            return v.trim_matches(|c| c == '\'' || c == '"').to_string();
        }
    }
    String::new()
}

/// Python `_ai_effort_of`: claude/agy `--effort`, codex's effort, or "".
pub fn ai_effort_of(argv: &[String]) -> String {
    let cmd = inner_cmd_of(argv);
    let words: Vec<&str> = cmd.split_whitespace().collect();
    let letters = |s: &str| s.chars().take_while(|c| c.is_ascii_alphabetic()).collect::<String>();
    for (i, w) in words.iter().enumerate() {
        let v = if *w == "--effort" {
            words.get(i + 1).map(|n| letters(n))
        } else if let Some(r) = w.strip_prefix("--effort=") {
            Some(letters(r))
        } else {
            w.trim_start_matches('\'').strip_prefix("model_reasoning_effort=").map(letters)
        };
        if let Some(v) = v.filter(|v| !v.is_empty()) {
            return v;
        }
    }
    String::new()
}

/// Python `_ai_argv_with_session`: the same tab, now resuming `sid` and
/// nothing else (never `--continue`, which may pick another tab's session).
pub fn ai_argv_with_session_with(argv: &[String], sid: &str, entries: &[AiCliEntry], t: &AiTokens, scopes: bool, conf: Option<&str>) -> Vec<String> {
    let Some((cli, path)) = ai_cli_path_of(argv) else {
        return argv.to_vec();
    };
    let o = AiOpts { bypass: ai_has_bypass(argv), model: ai_model_of(argv), effort: ai_effort_of(argv) };
    let new = ai_argv(&cli, &path, &tries_with_id(&cli, &[], sid, entries), &o, t);
    match ai_tmux_unwrap(argv).1 {
        Some(sess) => ai_tmux_wrap_with(&new, &sess, scopes, conf),
        None => new,
    }
}

pub fn ai_argv_with_session(argv: &[String], sid: &str) -> Vec<String> {
    ai_argv_with_session_with(argv, sid, &load_ai_clis(), &AiTokens::real(), ai_scopes_on(), user_tmux_conf().as_deref())
}

/// Python os.path.normpath for an absolute or relative POSIX path.
pub fn normpath(p: &str) -> String {
    if p.is_empty() {
        return ".".into();
    }
    let abs = p.starts_with('/');
    // POSIX keeps exactly two leading slashes
    let lead = if p.starts_with("//") && !p.starts_with("///") { "//" } else if abs { "/" } else { "" };
    let mut out: Vec<&str> = Vec::new();
    for part in p.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if out.last().is_some_and(|l| *l != "..") {
                    out.pop();
                } else if !abs {
                    out.push("..");
                }
            }
            x => out.push(x),
        }
    }
    let body = out.join("/");
    let s = format!("{lead}{body}");
    if s.is_empty() {
        ".".into()
    } else {
        s
    }
}

/// SHA-1 hex digest (for Python's stable tmux names; no crate needed).
pub fn sha1_hex(data: &[u8]) -> String {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut msg = data.to_vec();
    let bits = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bits.to_be_bytes());
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 80];
        for (i, word) in chunk.chunks(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let tmp = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = tmp;
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e]) {
            *x = x.wrapping_add(y);
        }
    }
    h.iter().map(|x| format!("{x:08x}")).collect()
}

fn urandom(n: usize) -> Vec<u8> {
    let mut b = vec![0u8; n];
    let ok = std::fs::File::open("/dev/urandom").and_then(|mut f| std::io::Read::read_exact(&mut f, &mut b)).is_ok();
    if !ok {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        for (i, x) in b.iter_mut().enumerate() {
            *x = (nanos >> ((i % 16) * 8)) as u8 ^ (std::process::id() as u8);
        }
    }
    b
}

/// A random version-4 UUID (Python `uuid.uuid4()`).
pub fn uuid4() -> String {
    let mut b = urandom(16);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[0..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..32])
}

/// Python `_ai_tmux_session`: the tmux name for this CLI and folder,
/// stable so a resume reattaches; `unique` adds a random part so a new
/// agent starts and an old one is left alone. `account`: the login the CLI
/// path runs (Python `_ai_account_of`).
pub fn ai_tmux_session(cli: &str, path: &str, unique: bool, account: Option<&str>) -> String {
    let np = normpath(path);
    let base = match np.rsplit('/').next() {
        Some(b) if !b.is_empty() => b.to_string(),
        _ => "home".to_string(),
    };
    let mut label = match prog_of(cli) {
        "" => cli.to_string(),
        p => p.to_string(),
    };
    if let Some(a) = account.filter(|a| !a.is_empty()) {
        label = format!("{label}-{a}");
    }
    let slug: String = format!("{label}-{base}")
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '-' })
        .take(32)
        .collect();
    let slug = slug.trim_matches('-');
    let digest = sha1_hex(format!("{cli}\0{np}").as_bytes());
    let mut name = format!("ai-{slug}-{}", &digest[..6]);
    if unique {
        let r: String = urandom(2).iter().map(|x| format!("{x:02x}")).collect();
        name = format!("{name}-{r}");
    }
    name
}

/// Python AI_NEW_ID_ARGS: CLIs that take an id for a new session.
pub fn new_id_arg(prog: &str) -> Option<&'static str> {
    matches!(prog, "claude" | "grok").then_some("--session-id {id}")
}

/// Python AI_SESSION_FILES keys: CLIs whose id is only known once they
/// have a session file.
pub fn names_own_session(prog: &str) -> bool {
    matches!(prog, "codex" | "agy")
}

/// Everything `_ai_launch_pair` is asked.
#[derive(Debug, Clone, Default)]
pub struct LaunchReq {
    pub cli: String,
    pub cwd: String,
    pub tries: Vec<String>,
    pub opts: AiOpts,
    pub tmux: bool,
    /// what runs now: the tries (or `resume_id`), else a fresh start
    pub continue_now: bool,
    /// what the tab keeps for the next time tabit opens it
    pub resume_later: bool,
    /// for a new session, the id to start it with (claude, grok)
    pub new_sid: Option<String>,
    /// one exact session to continue now
    pub resume_id: Option<String>,
    /// the login `cli` runs, for the tmux name
    pub account: Option<String>,
}

/// Where the launch pair takes its machine facts from.
pub struct LaunchEnv<'a> {
    pub entries: &'a [AiCliEntry],
    pub tokens: &'a AiTokens,
    pub scopes: bool,
    pub conf: Option<&'a str>,
}

/// (launch argv, stored argv, icon) of a new AI tab (Python
/// `_ai_launch_pair`). Both share one tmux name, so a restore still
/// reattaches to an agent that runs.
pub fn ai_launch_pair(r: &LaunchReq, env: &LaunchEnv) -> (Vec<String>, Vec<String>, &'static str) {
    let (cli, cwd, o, t) = (r.cli.as_str(), r.cwd.as_str(), &r.opts, env.tokens);
    let resume_id = if r.continue_now { r.resume_id.as_deref().unwrap_or("").trim().to_string() } else { String::new() };
    let none: Vec<String> = Vec::new();
    let mut launch = ai_argv(cli, cwd, if r.continue_now { &r.tries } else { &none }, o, t);
    let mut stored = ai_argv(cli, cwd, if r.resume_later { &r.tries } else { &none }, o, t);
    let base = prog_of(cli);
    if names_own_session(base) && !r.continue_now {
        // its id is not known until the first message: a restart starts
        // fresh until the follow fills the id in
        stored = ai_argv(cli, cwd, &none, o, t);
    }
    let qcli = sh_quote(cli);
    if let (Some(sid), Some(arg), false) = (r.new_sid.as_deref(), new_id_arg(base), r.continue_now) {
        let flag: Vec<String> = shlex_split(&arg.replace("{id}", sid)).unwrap_or_default().iter().map(|w| sh_quote(w)).collect();
        let (head, tail) = rpartition(&launch[2], "; exec ");
        launch = vec![
            "/bin/sh".into(),
            "-c".into(),
            format!("{head}; exec {}", tail.replacen(&qcli, &format!("{qcli} {}", flag.join(" ")), 1)),
        ];
        if r.resume_later {
            // no --continue behind it: a session that never got a message
            // is not saved, and the folder's newest may be another tab's
            stored = ai_argv(cli, cwd, &tries_with_id(cli, &[], sid, env.entries), o, t);
        }
    }
    if !resume_id.is_empty() {
        let first = tries_with_id(cli, &[], &resume_id, env.entries).remove(0);
        let mut ways = vec![first];
        if is_claude(cli) {
            // a session running in the background refuses --resume
            ways.push(format!("attach {}", resume_id.chars().take(8).collect::<String>()));
        }
        let plain = ai_argv(cli, cwd, &none, o, t);
        let (head, tail) = rpartition(&plain[2], "; exec ");
        let tries: Vec<String> = ways
            .iter()
            .map(|w| {
                let words: Vec<String> = shlex_split(w).unwrap_or_default().iter().map(|x| sh_quote(x)).collect();
                tail.replacen(&qcli, &format!("{qcli} {}", words.join(" ")), 1)
            })
            .collect();
        let note = sh_quote(&format!("\n{}\n", trf(format!("[tabit] {} could not open session {resume_id} in {cwd}: see above", prog_of(cli)))));
        launch = vec![
            "/bin/sh".into(),
            "-c".into(),
            format!("{head}; {} || {{ printf %b {note}; exec \"${{SHELL:-sh}}\"; }}", tries.join(" || ")),
        ];
        stored = ai_argv(cli, cwd, if r.resume_later { &ways } else { &none }, o, t);
    }
    if !r.tmux {
        return (launch, stored, ICON_AI);
    }
    let mut name = ai_tmux_session(cli, cwd, !r.continue_now, r.account.as_deref());
    if !resume_id.is_empty() {
        let short: String = resume_id.chars().filter(|c| c.is_ascii_alphanumeric()).take(8).collect();
        name = format!("{name}-{}", if short.is_empty() { "id".into() } else { short });
    }
    (
        ai_tmux_wrap_with(&launch, &name, env.scopes, env.conf),
        ai_tmux_wrap_with(&stored, &name, env.scopes, env.conf),
        ICON_AI_TMUX,
    )
}

/// The launch pair on this machine (ai_clis.json, scopes, ~/.tmux.conf).
pub fn ai_launch_pair_here(r: &LaunchReq) -> (Vec<String>, Vec<String>, &'static str) {
    let entries = load_ai_clis();
    let tokens = AiTokens::real();
    let conf = user_tmux_conf();
    ai_launch_pair(r, &LaunchEnv { entries: &entries, tokens: &tokens, scopes: ai_scopes_on(), conf: conf.as_deref() })
}

/// Python str.rpartition: (head, tail); no separator: ("", s).
fn rpartition<'a>(s: &'a str, sep: &str) -> (&'a str, &'a str) {
    match s.rfind(sep) {
        Some(i) => (&s[..i], &s[i + sep.len()..]),
        None => ("", s),
    }
}

/// Run a program with a time limit; (exit ok, stdout + stderr). None when
/// it could not start or ran out of time.
pub fn run_timeout(cmd: &mut Command, limit: Duration) -> Option<(bool, String)> {
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().ok()?;
    let (mut so, mut se) = (child.stdout.take()?, child.stderr.take()?);
    let ro = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = std::io::Read::read_to_string(&mut so, &mut s);
        s
    });
    let re = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = std::io::Read::read_to_string(&mut se, &mut s);
        s
    });
    let end = Instant::now() + limit;
    let mut nap = 1;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if Instant::now() < end => {
                std::thread::sleep(Duration::from_millis(nap));
                nap = (nap * 2).min(20);
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let out = ro.join().unwrap_or_default() + &re.join().unwrap_or_default();
    Some((status.success(), out))
}

static NEW_ID_CACHE: Mutex<Option<HashMap<String, bool>>> = Mutex::new(None);

/// Python `_ai_takes_new_id`: whether this CLI takes `--session-id` for a
/// new session, asked of the program's own `--help` (cached per program).
pub fn ai_takes_new_id(cli: &str) -> bool {
    if new_id_arg(prog_of(cli)).is_none() {
        return false;
    }
    let Some(exe) = crate::session::which(&expand_tilde(cli)) else {
        return false;
    };
    if let Some(v) = NEW_ID_CACHE.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).get(&exe) {
        return *v;
    }
    // a slow first start or a failed --help says nothing: not cached
    let Some((true, out)) = run_timeout(Command::new(&exe).arg("--help"), Duration::from_secs(5)) else {
        return false;
    };
    let yes = out.contains("--session-id");
    NEW_ID_CACHE.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(exe, yes);
    yes
}

/// Ask every AI program in a thread as the +AI dialog opens: `--help` can
/// take seconds the first time, and Open would hold the window for it.
pub fn warm_new_ids() {
    std::thread::spawn(|| {
        for e in load_ai_clis() {
            ai_takes_new_id(&e.cli);
        }
    });
}

/// Python `_ai_follow_session` decision: the command a tab should keep
/// now that its AI is in session `sid`, or None to leave it. Only a tab
/// that resumes an id already, or was asked to (`hunt`), follows.
pub fn follow_session_argv(argv: &[String], sid: &str, hunt: bool, rebuild: impl Fn(&[String], &str) -> Vec<String>) -> Option<Vec<String>> {
    if sid.is_empty() || argv.is_empty() {
        return None;
    }
    let held = crate::session::uuids_in(&argv.join(" "));
    if held.iter().any(|h| h == sid) || (!hunt && held.is_empty()) {
        return None;
    }
    let new = rebuild(argv, sid);
    (new != argv).then_some(new)
}

/// An AI command an older tabit-rust saved bare (`[cli, args...]`, run in
/// the tab's folder) in Python's form, which Python tabit reads back:
/// `cd PATH || exit 1; exec CLI ARGS`. Anything else stays as it is.
pub fn bare_to_python_form(argv: &[String], cwd: &str) -> Vec<String> {
    let known = argv.first().is_some_and(|c| matches!(prog_of(c), "claude" | "codex" | "grok" | "agy"));
    if !known {
        return argv.to_vec();
    }
    let words: Vec<String> = argv.iter().map(|w| sh_quote(w)).collect();
    vec!["/bin/sh".into(), "-c".into(), format!("cd {} || exit 1; exec {}", sh_quote(cwd), words.join(" "))]
}

/// Python `_ai_switch_cli`'s bookkeeping: each AI's conversation of this
/// tab. The old AI's id is kept when it got a message (`old_sid` saved),
/// else dropped; the new AI goes on with its own, unless that one is open
/// somewhere else (`in_use`). (new map, the id to resume).
pub fn switch_sessions(
    sessions: &serde_json::Map<String, Value>,
    old: &str,
    old_sid: Option<&str>,
    tool: &str,
    in_use: &std::collections::HashSet<String>,
) -> (serde_json::Map<String, Value>, Option<String>) {
    let mut out: serde_json::Map<String, Value> =
        sessions.iter().filter(|(_, v)| v.as_str().is_some_and(crate::session::is_uuid)).map(|(k, v)| (k.clone(), v.clone())).collect();
    match old_sid {
        Some(sid) => {
            out.insert(old.into(), json!(sid));
        }
        None => {
            out.remove(old);
        }
    }
    let resume = out.get(tool).and_then(|v| v.as_str()).filter(|s| !in_use.contains(*s)).map(str::to_string);
    (out, resume)
}

/// Python `_ai_cmd_grok_minimal` / `_ai_cmd_codex_notify`: add `extra` to
/// every `prog` that starts a command in a stored AI command, unless its
/// args say `done`. Only where a command starts (after the cd, at the
/// start, after "|| " or "exec "): a folder named grok is not the program.
fn add_to_prog(cmd: &str, prog: &str, done: impl Fn(&str) -> bool, extra: &str) -> String {
    let marker = " || exit 1; ";
    let (head, rest) = match cmd.find(marker) {
        Some(i) => cmd.split_at(i + marker.len()),
        None => ("", cmd),
    };
    let in_word = |c: char| c.is_alphanumeric() || matches!(c, '_' | '.' | '/' | '-');
    let ends_args = |c: char| c.is_whitespace() || matches!(c, ';' | '|' | '&');
    let mut out = head.to_string();
    let (mut i, mut copied) = (0, 0);
    while i < rest.len() {
        let before = &rest[..i];
        if i == 0 || before.ends_with("|| ") || before.ends_with("exec ") {
            let word_end = rest[i..].find(|c: char| !in_word(c)).map_or(rest.len(), |k| i + k);
            let word = &rest[i..word_end];
            let is_prog = word == prog || (word.len() > prog.len() + 1 && word.ends_with(&format!("/{prog}")));
            if is_prog && rest[word_end..].chars().next().is_none_or(char::is_whitespace) {
                // its args: words up to the next ; | & (and not "&&" / "||")
                let mut end = word_end;
                loop {
                    let after = &rest[end..];
                    let gap = after.len() - after.trim_start().len();
                    let tok = &after[gap..];
                    let len = tok.find(ends_args).unwrap_or(tok.len());
                    if gap == 0 || tok.starts_with("&&") || tok.starts_with("||") || len == 0 {
                        break;
                    }
                    end += gap + len;
                }
                out.push_str(&rest[copied..end]);
                if !done(&rest[word_end..end]) {
                    out.push_str(extra);
                }
                (i, copied) = (end, end);
                continue;
            }
        }
        i += rest[i..].chars().next().map_or(1, char::len_utf8);
    }
    out.push_str(&rest[copied..]);
    out
}

/// Python `_ai_cmd_grok_minimal`: `--minimal` on every grok of a command
/// stored before it was the default; `--fullscreen` is left as it is.
pub fn ai_cmd_grok_minimal(cmd: &str) -> String {
    let done = |args: &str| args.split_whitespace().any(|w| w == "--minimal" || w == "--fullscreen");
    add_to_prog(cmd, "grok", done, " --minimal")
}

/// Python `_ai_cmd_codex_notify`: tabit's notify on every codex of a
/// command stored before it was added.
pub fn ai_cmd_codex_notify(cmd: &str, t: &AiTokens) -> String {
    let extra = format!(" -c {}", sh_quote(&t.notify_arg()));
    add_to_prog(cmd, "codex", |args| args.contains("notify="), &extra)
}

/// Python `_ai_ensure_grok_minimal(argv, fix)`: the same command with
/// `fix` done to its shell line, its tmux wrapper kept; argv itself when
/// nothing changed.
fn ai_ensure_cmd_with(argv: &[String], fix: impl Fn(&str) -> String, scopes: bool, conf: Option<&str>) -> Vec<String> {
    if !is_sh_c3(argv) {
        return argv.to_vec();
    }
    let (inner, sess) = ai_tmux_unwrap(argv);
    if !is_sh_c3(&inner) {
        return argv.to_vec();
    }
    let new_cmd = fix(&inner[2]);
    if new_cmd == inner[2] {
        return argv.to_vec();
    }
    let new_inner = vec!["/bin/sh".to_string(), "-c".to_string(), new_cmd];
    match sess {
        Some(s) => ai_tmux_wrap_with(&new_inner, &s, scopes, conf),
        None => new_inner,
    }
}

/// Python `_add_session` for a saved AI tab: Grok starts in minimal mode
/// and Codex with tabit's notify, as a tab built now does.
pub fn ai_migrate_saved_with(argv: &[String], t: &AiTokens, scopes: bool, conf: Option<&str>) -> Vec<String> {
    let argv = ai_ensure_cmd_with(argv, ai_cmd_grok_minimal, scopes, conf);
    ai_ensure_cmd_with(&argv, |c| ai_cmd_codex_notify(c, t), scopes, conf)
}

pub fn ai_migrate_saved(argv: &[String]) -> Vec<String> {
    ai_migrate_saved_with(argv, &AiTokens::real(), ai_scopes_on(), user_tmux_conf().as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tk() -> AiTokens {
        AiTokens { hooks_file: "/h/claude-hooks.json".into(), notify_file: "/h/codex-notify.sh".into() }
    }

    fn env<'a>(entries: &'a [AiCliEntry], t: &'a AiTokens, scopes: bool) -> LaunchEnv<'a> {
        LaunchEnv { entries, tokens: t, scopes, conf: None }
    }

    const SID: &str = "0f0e0d0c-1111-2222-3333-444455556666";

    #[test]
    fn sha1_matches_known_vectors() {
        assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(sha1_hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(
            sha1_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
    }

    #[test]
    fn normpath_is_pythons() {
        for (a, b) in [("/a/b/", "/a/b"), ("/a//b/./c/..", "/a/b"), ("/", "/"), ("//x", "//x"), ("///x", "/x"), ("a/../..", ".."), ("", ".")] {
            assert_eq!(normpath(a), b, "{a}");
        }
    }

    #[test]
    fn tmux_name_is_pythons() {
        // goldens from Python `_ai_tmux_session` (hashlib.sha1)
        assert_eq!(ai_tmux_session("claude", "/home/u/my repo/", false, None), "ai-claude-my-repo-a80907");
        assert_eq!(ai_tmux_session("/s/claude-accounts/work/bin/claude", "/", false, Some("work")), "ai-claude-work-home-c55753");
        let u = ai_tmux_session("codex", "/w", true, None);
        assert_eq!(u.len(), ai_tmux_session("codex", "/w", false, None).len() + 5);
        let long = ai_tmux_session("claude", "/x/a-very-long-folder-name-that-goes-on", false, None);
        assert_eq!(long, "ai-claude-a-very-long-folder-name-t-43dd78");
    }

    #[test]
    fn argv_is_pythons_text() {
        let t = tk();
        let o = AiOpts { bypass: true, model: "opus".into(), effort: "high".into() };
        let a = ai_argv("claude", "/home/u/my repo", &["--continue".into()], &o, &t);
        assert_eq!(
            a[2],
            "cd '/home/u/my repo' || exit 1; claude --continue --dangerously-skip-permissions --settings /h/claude-hooks.json --model opus --effort high || exec claude --dangerously-skip-permissions --settings /h/claude-hooks.json --model opus --effort high"
        );
        let c = ai_argv("codex", "/w", &["resume --last".into()], &AiOpts::default(), &t);
        assert_eq!(c[2], "cd /w || exit 1; codex resume --last -c 'notify=[\"/h/codex-notify.sh\"]' || exec codex -c 'notify=[\"/h/codex-notify.sh\"]'");
        let g = ai_argv("grok", "/w", &[], &AiOpts::default(), &t);
        assert_eq!(g[2], "cd /w || exit 1; exec grok --minimal");
        // a try that carries tabit's own tokens loses them
        let s = ai_argv("claude", "/w", &["--continue --model x --dangerously-skip-permissions".into()], &AiOpts::default(), &t);
        assert_eq!(s[2], "cd /w || exit 1; claude --continue --settings /h/claude-hooks.json || exec claude --settings /h/claude-hooks.json");
    }

    #[test]
    fn new_claude_tab_starts_its_own_id_and_saves_a_resume() {
        let t = tk();
        let e = default_ai_clis();
        let r = LaunchReq {
            cli: "claude".into(),
            cwd: "/w".into(),
            tries: vec!["--continue".into()],
            continue_now: false,
            resume_later: true,
            new_sid: Some(SID.into()),
            ..Default::default()
        };
        let (launch, stored, icon) = ai_launch_pair(&r, &env(&e, &t, false));
        assert_eq!(icon, ICON_AI);
        assert_eq!(launch[2], format!("cd /w || exit 1; exec claude --session-id {SID} --settings /h/claude-hooks.json"));
        assert_eq!(
            stored[2],
            format!("cd /w || exit 1; claude --resume {SID} --settings /h/claude-hooks.json || exec claude --settings /h/claude-hooks.json")
        );
        // "start fresh after restart": a plain start is kept
        let fresh = LaunchReq { resume_later: false, ..r.clone() };
        let (_l, stored, _) = ai_launch_pair(&fresh, &env(&e, &t, false));
        assert_eq!(stored[2], "cd /w || exit 1; exec claude --settings /h/claude-hooks.json");
        // codex names its id later: stored starts fresh until then
        let cx = LaunchReq { cli: "codex".into(), tries: vec!["resume --last".into()], new_sid: None, ..r.clone() };
        let (l, s, _) = ai_launch_pair(&cx, &env(&e, &t, false));
        assert_eq!(l, s);
        assert!(!s[2].contains("--last"));
    }

    #[test]
    fn resume_id_runs_that_session_only() {
        let t = tk();
        let e = default_ai_clis();
        let r = LaunchReq {
            cli: "claude".into(),
            cwd: "/w".into(),
            tries: vec!["--continue".into()],
            continue_now: true,
            resume_later: true,
            resume_id: Some(SID.into()),
            tmux: true,
            ..Default::default()
        };
        let (launch, stored, icon) = ai_launch_pair(&r, &env(&e, &t, false));
        assert_eq!(icon, ICON_AI_TMUX);
        let (li, ls) = ai_tmux_unwrap(&launch);
        let (si, ss) = ai_tmux_unwrap(&stored);
        assert_eq!(ls, ss);
        assert!(ls.as_deref().unwrap().ends_with("-0f0e0d0c"));
        let h = "--settings /h/claude-hooks.json";
        assert_eq!(
            li[2],
            format!("cd /w || exit 1; claude --resume {SID} {h} || claude attach 0f0e0d0c {h} || {{ printf %b '\n[tabit] claude could not open session {SID} in /w: see above\n'; exec \"${{SHELL:-sh}}\"; }}")
        );
        assert_eq!(si[2], format!("cd /w || exit 1; claude --resume {SID} {h} || claude attach 0f0e0d0c {h} || exec claude {h}"));
        assert_eq!(ai_cli_path_of(&stored), Some(("claude".into(), "/w".into())));
        // codex and agy resume their own way
        assert_eq!(tries_with_id("/usr/bin/codex", &[], SID, &e), [format!("resume {SID}")]);
        assert_eq!(tries_with_id("agy", &["-c".into()], SID, &e), [format!("--conversation {SID}"), "-c".into()]);
    }

    #[test]
    fn scope_wrapper_is_pythons_and_unwraps() {
        let t = tk();
        let inner = ai_argv("claude", "/w", &[], &AiOpts::default(), &t);
        let s = ai_tmux_wrap_with(&inner, "ai-claude-w-abc123", true, None);
        assert_eq!(
            s[2],
            "tmux -L tabit has-session -t =ai-claude-w-abc123: 2>/dev/null || ! tmux -L default has-session -t =ai-claude-w-abc123: 2>/dev/null \
&& S='-L tabit' || S='-L default' ; \
tmux $S has-session -t =ai-claude-w-abc123: 2>/dev/null || { set -- /bin/sh -c 'cd /w || exit 1; exec claude --settings /h/claude-hooks.json' ; \
systemctl --user reset-failed tabit-ai-claude-w-abc123.scope tabit-tmux-tabit.scope >/dev/null 2>&1 ; \
systemctl --user is-active --quiet tabit-ai-claude-w-abc123.scope || set -- systemd-run --user --scope -q --collect --slice=app.slice -p Delegate=yes --unit=tabit-ai-claude-w-abc123.scope -- \"$@\" ; \
tmux $S list-sessions >/dev/null 2>&1 || systemd-run --user --scope -q --collect --slice=app.slice -p Delegate=yes --unit=tabit-tmux-tabit.scope -- tmux $S new-session -d -s ai-claude-w-abc123 \"$@\" ; \
tmux $S has-session -t =ai-claude-w-abc123: 2>/dev/null || tmux $S new-session -d -s ai-claude-w-abc123 \"$@\" ; } ; \
tmux $S set-option -t =ai-claude-w-abc123: set-titles on >/dev/null 2>&1; tmux $S set-option -t =ai-claude-w-abc123: set-titles-string '#{pane_title}' >/dev/null 2>&1; \
tmux $S set-option -t =ai-claude-w-abc123: status off >/dev/null 2>&1; tmux $S set-option -t =ai-claude-w-abc123: prefix C-a >/dev/null 2>&1; exec tmux $S attach-session -t =ai-claude-w-abc123:"
        );
        assert_eq!(ai_tmux_unwrap(&s), (inner.clone(), Some("ai-claude-w-abc123".into())));
        let plain = ai_tmux_wrap_with(&inner, "ai-x", false, Some("/u/.tmux.conf"));
        assert!(plain[2].contains("S='-L default' ; tmux $S source-file /u/.tmux.conf >/dev/null 2>&1; tmux $S has-session -t =ai-x: 2>/dev/null || tmux $S new-session -d -s ai-x 'cd /w"));
        assert_eq!(ai_tmux_unwrap(&plain).0, inner);
        // the session reader of SavedTab finds it in both forms
        let tab = |argv: Vec<String>| crate::session::SavedTab::from_json_value(&json!({"argv": argv, "icon": "tabit-ai-tmux"})).unwrap();
        assert_eq!(tab(s).tmux_session().as_deref(), Some("ai-claude-w-abc123"));
        assert_eq!(tab(plain).tmux_session().as_deref(), Some("ai-x"));
        assert_eq!(ai_scope_unit("ai-a b"), "tabit-ai-a_b.scope");
    }

    /// The exact strings tests/test_tmux_socket.py pins for Python
    /// (`test_exact_plain_wrapper`, `test_exact_scoped_wrapper`).
    #[test]
    fn wrapper_strings_equal_python_pins() {
        let sh = |c: &str| vec!["/bin/sh".to_string(), "-c".to_string(), c.to_string()];
        let t = "=ai-claude-w-123456:";
        let opts: String = [("set-titles", "on"), ("set-titles-string", "'#{pane_title}'"), ("status", "off"), ("prefix", "C-a")]
            .iter()
            .map(|(k, v)| format!(" tmux $S set-option -t {t} {k} {v} >/dev/null 2>&1;"))
            .collect();
        assert_eq!(
            ai_tmux_wrap_with(&sh("cd /w || exit 1; exec claude"), "ai-claude-w-123456", false, None)[2],
            format!(
                "tmux -L tabit has-session -t {t} 2>/dev/null || ! tmux -L default has-session -t {t} 2>/dev/null \
&& S='-L tabit' || S='-L default' ; tmux $S has-session -t {t} 2>/dev/null \
|| tmux $S new-session -d -s ai-claude-w-123456 'cd /w || exit 1; exec claude' ;{opts} exec tmux $S attach-session -t {t}"
            )
        );
        let t = "=ai-a:";
        let opts = opts.replace("=ai-claude-w-123456:", t);
        let run = "systemd-run --user --scope -q --collect --slice=app.slice -p Delegate=yes";
        assert_eq!(
            ai_tmux_wrap_with(&sh("exec claude"), "ai-a", true, None)[2],
            format!(
                "tmux -L tabit has-session -t {t} 2>/dev/null || ! tmux -L default has-session -t {t} 2>/dev/null \
&& S='-L tabit' || S='-L default' ; tmux $S has-session -t {t} 2>/dev/null || {{ set -- /bin/sh -c 'exec claude' ; \
systemctl --user reset-failed tabit-ai-a.scope tabit-tmux-tabit.scope >/dev/null 2>&1 ; \
systemctl --user is-active --quiet tabit-ai-a.scope || set -- {run} --unit=tabit-ai-a.scope -- \"$@\" ; \
tmux $S list-sessions >/dev/null 2>&1 || {run} --unit=tabit-tmux-tabit.scope -- tmux $S new-session -d -s ai-a \"$@\" ; \
tmux $S has-session -t {t} 2>/dev/null || tmux $S new-session -d -s ai-a \"$@\" ; }} ;{opts} exec tmux $S attach-session -t {t}"
            )
        );
        // every tmux call names its socket: a bare one follows $TMUX
        for scopes in [false, true] {
            let cmd = &ai_tmux_wrap_with(&sh("exec claude"), "ai-x", scopes, Some("/u/.tmux.conf"))[2];
            let words: Vec<&str> = cmd.split_whitespace().collect();
            let after: Vec<&str> = words.windows(2).filter(|w| w[0] == "tmux").map(|w| w[1]).collect();
            assert!(!after.is_empty());
            assert!(after.iter().all(|a| *a == "-L" || *a == "$S"), "{cmd}");
        }
    }

    /// A wrapper an older tabit saved ("tmux new-session", no $S) still
    /// unwraps, and is rebuilt in the new form; so is the new one.
    #[test]
    fn old_and_new_wrappers_unwrap() {
        let sh = |c: &str| vec!["/bin/sh".to_string(), "-c".to_string(), c.to_string()];
        let old = sh("tmux has-session -t =ai-x: 2>/dev/null || tmux new-session -d -s ai-x 'exec claude' ; exec tmux attach-session -t =ai-x:");
        let (inner, sess) = ai_tmux_unwrap(&old);
        assert_eq!((inner.clone(), sess.as_deref()), (sh("exec claude"), Some("ai-x")));
        let rebuilt = ai_tmux_wrap_with(&inner, "ai-x", false, None);
        assert!(rebuilt[2].starts_with("tmux -L tabit has-session -t =ai-x:"));
        assert_eq!(crate::session::ai_inner_cmd(&old), "exec claude");
        // an older scoped one and an old tabit-rust one
        let old_scoped = sh("tmux has-session -t =ai-a: 2>/dev/null || { set -- /bin/sh -c 'exec claude' ; \
tmux list-sessions >/dev/null 2>&1 || systemd-run --user --scope --unit=tabit-tmux.scope -- tmux new-session -d -s ai-a \"$@\" ; \
tmux has-session -t =ai-a: 2>/dev/null || tmux new-session -d -s ai-a \"$@\" ; } ; exec tmux attach-session -t =ai-a:");
        assert_eq!(ai_tmux_unwrap(&old_scoped), (sh("exec claude"), Some("ai-a".into())));
        let rs = crate::session::ai_tmux_argv(&["claude".into()], "/w", "ai-r");
        assert_eq!(ai_tmux_unwrap(&rs), (sh("cd /w || exit 1; exec claude"), Some("ai-r".into())));
        // the new forms, with and without a scope or a conf
        for (scopes, conf) in [(false, None), (true, None), (false, Some("/u/.tmux.conf")), (true, Some("/u/.tmux.conf"))] {
            let w = ai_tmux_wrap_with(&sh("cd /w || exit 1; exec claude"), "ai-n", scopes, conf);
            assert_eq!(ai_tmux_unwrap(&w), (sh("cd /w || exit 1; exec claude"), Some("ai-n".into())));
            assert_eq!(crate::session::ai_inner_cmd(&w), "cd /w || exit 1; exec claude");
            let tab = crate::session::SavedTab::from_json_value(&json!({"argv": w, "icon": "tabit-ai-tmux"})).unwrap();
            assert_eq!(tab.tmux_session().as_deref(), Some("ai-n"));
            // tty_shim wraps it: it runs local tmux
            assert!(crate::session::runs_local_tmux(&w[2]));
        }
        // a quoted program text with "new-session" in it is not a wrapper
        assert_eq!(ai_tmux_unwrap(&sh("echo tmux new-session -s x")).1, None);
    }

    /// Prints the wrapper for the live check script (not run by default):
    /// TABIT_WRAP_SESSION=ai-x TABIT_WRAP_INNER='sleep 60' cargo test
    /// -p tabit-gui print_wrapper -- --ignored --nocapture
    #[test]
    #[ignore]
    fn print_wrapper() {
        let v = |k: &str| std::env::var(k).unwrap_or_default();
        let inner = vec!["/bin/sh".to_string(), "-c".to_string(), v("TABIT_WRAP_INNER")];
        println!("WRAPPER:{}", ai_tmux_wrap_with(&inner, &v("TABIT_WRAP_SESSION"), v("TABIT_WRAP_SCOPES") == "1", None)[2]);
    }

    #[test]
    fn plain_tries_and_session_rewrite() {
        let t = tk();
        let e = default_ai_clis();
        let o = AiOpts { bypass: true, model: "m1".into(), effort: "low".into() };
        let a = ai_argv("claude", "/w", &["--continue".into()], &o, &t);
        let wrapped = ai_tmux_wrap_with(&a, "ai-s", false, None);
        let plain = ai_argv_plain_with(&wrapped, false, None);
        assert_eq!(ai_tmux_unwrap(&plain).0[2], "cd /w || exit 1; exec claude --dangerously-skip-permissions --settings /h/claude-hooks.json --model m1 --effort low");
        assert_eq!(ai_tries_of(&a[2], &t), ["--continue"]);
        assert_eq!(ai_tries_of(&ai_argv("grok", "/w", &["--continue".into()], &AiOpts::default(), &t)[2], &t), ["--continue"]);
        assert!(ai_has_bypass(&wrapped));
        assert_eq!(ai_model_of(&wrapped), "m1");
        assert_eq!(ai_effort_of(&wrapped), "low");
        let cx = ai_argv("codex", "/w", &[], &AiOpts { effort: "high".into(), ..Default::default() }, &t);
        assert_eq!(ai_effort_of(&cx), "high");
        let moved = ai_argv_with_session_with(&wrapped, SID, &e, &t, false, None);
        let (mi, ms) = ai_tmux_unwrap(&moved);
        assert_eq!(ms.as_deref(), Some("ai-s"));
        assert_eq!(
            mi[2],
            format!("cd /w || exit 1; claude --resume {SID} --dangerously-skip-permissions --settings /h/claude-hooks.json --model m1 --effort low || exec claude --dangerously-skip-permissions --settings /h/claude-hooks.json --model m1 --effort low")
        );
        // follow: only a tab that resumes an id, or hunts, moves on
        let rb = |a: &[String], s: &str| ai_argv_with_session_with(a, s, &e, &t, false, None);
        assert!(follow_session_argv(&plain, SID, false, rb).is_none());
        assert!(follow_session_argv(&plain, SID, true, rb).is_some());
        assert!(follow_session_argv(&moved, SID, false, rb).is_none());
        let other = "11111111-2222-3333-4444-555555555555";
        assert!(follow_session_argv(&moved, other, false, rb).unwrap().join(" ").contains(other));
    }

    #[test]
    fn ai_clis_file_round_trips_like_python() {
        let dir = std::env::temp_dir().join(format!("tabit-aiclis-{}", uuid4()));
        let p = dir.join("ai_clis.json");
        assert_eq!(load_ai_clis_from(&p), default_ai_clis());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&p, r#"["mycli", {"name": "x", "try": "a || b"}, {"cli": "x"}, {"cli": "claude", "resume": ["--continue"], "resume_id": "-r {id}"}]"#).unwrap();
        let got = load_ai_clis_from(&p);
        assert_eq!(got[0].tries, DEFAULT_AI_TRY.map(String::from));
        assert_eq!(got[1].tries, ["a", "b"]);
        assert_eq!(got.len(), 3);
        assert_eq!(resume_id_template("claude", &got), "-r {id}");
        save_ai_clis_to(&p, &got).unwrap();
        assert_eq!(load_ai_clis_from(&p), got);
        assert_eq!(parse_tries(" --continue || resume --last "), ["--continue", "resume --last"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn new_id_is_asked_of_the_program() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("tabit-newid-{}", uuid4()));
        std::fs::create_dir_all(&dir).unwrap();
        let yes = dir.join("claude");
        std::fs::write(&yes, "#!/bin/sh\necho '  --session-id <uuid>'\n").unwrap();
        std::fs::set_permissions(&yes, std::fs::Permissions::from_mode(0o755)).unwrap();
        let sub = dir.join("g");
        std::fs::create_dir_all(&sub).unwrap();
        let no = sub.join("grok");
        std::fs::write(&no, "#!/bin/sh\necho 'usage: grok'\n").unwrap();
        std::fs::set_permissions(&no, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(ai_takes_new_id(&yes.to_string_lossy()));
        assert!(!ai_takes_new_id(&no.to_string_lossy()));
        assert!(!ai_takes_new_id("codex"));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(is_uuid_v4(&uuid4()));
    }

    /// Every launch pair checked against the real Python functions'
    /// output (tabit.py `_ai_launch_pair`, `_ai_argv_with_session`,
    /// `_ai_argv_plain`, `_ai_cli_path_of`; tmux name stubbed to "ai-NAME").
    #[test]
    fn launch_pairs_equal_pythons() {
        let gold: Value = serde_json::from_str(include_str!("ai_launch_golden.json")).unwrap();
        let t = tk();
        let e: Vec<AiCliEntry> = Vec::new();
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let req = |cli: &str, cwd: &str, tries: &[&str], now: bool, later: bool| LaunchReq {
            cli: cli.into(),
            cwd: cwd.into(),
            tries: s(tries),
            continue_now: now,
            resume_later: later,
            ..Default::default()
        };
        let cases: Vec<(&str, LaunchReq)> = vec![
            ("claude_new", LaunchReq { new_sid: Some(SID.into()), ..req("claude", "/w", &["--continue"], false, true) }),
            ("claude_resume_tmux", LaunchReq { resume_id: Some(SID.into()), tmux: true, ..req("claude", "/w", &["--continue"], true, true) }),
            (
                "codex_new",
                LaunchReq { tmux: true, opts: AiOpts { model: "gpt-5".into(), effort: "high".into(), ..Default::default() }, ..req("codex", "/my w", &["resume --last"], false, true) },
            ),
            ("grok_new", LaunchReq { new_sid: Some(SID.into()), opts: AiOpts { bypass: true, ..Default::default() }, ..req("grok", "/w", &["--continue"], false, true) }),
            (
                "agy_resume",
                LaunchReq { resume_id: Some(SID.into()), opts: AiOpts { model: "m".into(), effort: "low".into(), ..Default::default() }, ..req("agy", "/w", &["-c", "--continue"], true, false) },
            ),
            (
                "claude_cont",
                LaunchReq { tmux: true, opts: AiOpts { bypass: true, model: "opus".into(), ..Default::default() }, ..req("/s/a/bin/claude", "/w", &["--continue"], true, true) },
            ),
        ];
        for scopes in [false, true] {
            let g = &gold[if scopes { "scope" } else { "noscope" }];
            let mut cont = Vec::new();
            for (key, r) in &cases {
                let (l, st, icon) = ai_launch_pair(r, &env(&e, &t, scopes));
                // the tmux name is Python's own (tested above): stub it as the goldens do
                let fix = |a: Vec<String>| -> Vec<String> {
                    let Some(sess) = ai_tmux_unwrap(&a).1 else { return a };
                    let base = sess.strip_suffix("-0f0e0d0c").unwrap_or(&sess).to_string();
                    a.into_iter().map(|w| w.replace(&base, "ai-NAME")).collect()
                };
                let (l, st) = (fix(l), fix(st));
                assert_eq!(json!([l, st, icon]), g[key], "{key} scopes={scopes}");
                if *key == "claude_cont" {
                    cont = st;
                }
            }
            let ws = ai_argv_with_session_with(&cont, SID, &e, &t, scopes, None);
            assert_eq!(json!(ws), g["with_session"], "scopes={scopes}");
            assert_eq!(json!(ai_argv_plain_with(&cont, scopes, None)), g["plain"]);
            assert_eq!(json!(ai_cli_path_of(&cont).map(|(a, b)| [a, b])), g["cli_path"]);
        }
    }

    #[test]
    fn switching_back_goes_on_with_each_ais_conversation() {
        let other = "11111111-2222-3333-4444-555555555555";
        let none = std::collections::HashSet::new();
        let start = serde_json::Map::new();
        // claude spoke: kept; codex has none yet: a new one
        let (m, r) = switch_sessions(&start, "claude", Some(SID), "codex", &none);
        assert_eq!((Value::Object(m.clone()), r), (json!({"claude": SID}), None));
        // codex spoke too; back to claude goes on with its own
        let (m, r) = switch_sessions(&m, "codex", Some(other), "claude", &none);
        assert_eq!(r.as_deref(), Some(SID));
        assert_eq!(Value::Object(m.clone()), json!({"claude": SID, "codex": other}));
        // open in another tab: a new one here; a silent AI is forgotten
        let used: std::collections::HashSet<String> = [SID.to_string()].into();
        let (m2, r) = switch_sessions(&m, "codex", None, "claude", &used);
        assert_eq!((Value::Object(m2), r), (json!({"claude": SID}), None));
        // a hand-edited entry that is not an id is dropped
        let mut bad = serde_json::Map::new();
        bad.insert("grok".into(), json!("x"));
        assert!(switch_sessions(&bad, "claude", None, "grok", &none).1.is_none());
    }

    #[test]
    fn bare_commands_take_pythons_form() {
        let bare: Vec<String> = vec!["/a/bin/codex".into(), "-c".into(), "x=1".into()];
        assert_eq!(bare_to_python_form(&bare, "/w")[2], "cd /w || exit 1; exec /a/bin/codex -c x=1");
        let shell: Vec<String> = vec!["/bin/bash".into()];
        assert_eq!(bare_to_python_form(&shell, "/w"), shell);
    }

    fn is_uuid_v4(s: &str) -> bool {
        crate::session::is_uuid(s) && &s[14..15] == "4"
    }

    #[test]
    fn an_old_saved_command_gains_minimal_and_notify_once() {
        let t = tk();
        let sh = |c: &str| vec!["/bin/sh".to_string(), "-c".to_string(), c.to_string()];
        let mig = |a: &[String]| ai_migrate_saved_with(a, &t, false, None);
        // grok: the try and the exec, once
        let new = mig(&sh("cd /tmp || exit 1; grok --continue || exec grok"));
        assert_eq!(new[2], "cd /tmp || exit 1; grok --continue --minimal || exec grok --minimal");
        assert_eq!(mig(&new), new);
        // --fullscreen stays as it is
        assert_eq!(ai_cmd_grok_minimal("cd /tmp || exit 1; exec grok --fullscreen"), "cd /tmp || exit 1; exec grok --fullscreen");
        // a folder named grok is not the program
        for c in [
            "cd /home/chris/grok-x || exit 1; exec claude",
            "cd /home/u/grok || exit 1; exec claude",
            "cd '/x/my grok' || exit 1; exec claude",
            "cd /grokking || exit 1; exec claude",
        ] {
            assert_eq!(ai_cmd_grok_minimal(c), c);
        }
        assert_eq!(
            ai_cmd_grok_minimal("cd /home/u/grok || exit 1; grok --continue || exec grok"),
            "cd /home/u/grok || exit 1; grok --continue --minimal || exec grok --minimal"
        );
        assert_eq!(ai_cmd_grok_minimal("exec /opt/bin/grok"), "exec /opt/bin/grok --minimal");
        // codex: every one gets the notify, once
        let old = sh("cd /tmp/codex || exit 1; codex --continue || codex resume --last || exec codex");
        let new = mig(&old);
        assert_eq!(new[2].matches("notify=[\"/h/codex-notify.sh\"]").count(), 3);
        assert!(new[2].starts_with("cd /tmp/codex || exit 1; codex --continue -c 'notify=[\"/h/codex-notify.sh\"]' || "));
        assert_eq!(mig(&new), new);
        // a command tabit builds now is left as it is
        let built = ai_argv("codex", "/tmp", &["resume --last".to_string()], &AiOpts::default(), &t);
        assert_eq!(mig(&built), built);
        let built = ai_argv("grok", "/tmp", &["--continue".to_string()], &AiOpts::default(), &t);
        assert_eq!(mig(&built), built);
        let claude = sh("cd /home/u/codex || exit 1; exec claude");
        assert_eq!(mig(&claude), claude);
        assert_eq!(mig(&["bash".to_string()]), vec!["bash".to_string()]);
    }

    #[test]
    fn an_old_tmux_tab_keeps_its_session_when_migrated() {
        let t = tk();
        let inner = vec!["/bin/sh".to_string(), "-c".to_string(), "cd /tmp/x || exit 1; grok --resume abc || exec grok".to_string()];
        let old = ai_tmux_wrap_with(&inner, "ai-grok-x-123456", false, None);
        let fixed = ai_migrate_saved_with(&old, &t, false, None);
        let (inner, sess) = ai_tmux_unwrap(&fixed);
        assert_eq!(sess.as_deref(), Some("ai-grok-x-123456"));
        assert_eq!(inner[2].matches("--minimal").count(), 2);
        assert_eq!(ai_migrate_saved_with(&fixed, &t, false, None), fixed);
    }
}
