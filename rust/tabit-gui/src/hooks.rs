//! Hook files the AI tabs need, written at startup.
//!
//! Port of these `tabit.py` functions: `_claude_hooks_settings`,
//! `_ensure_claude_hooks`, `_claude_statusline_script`,
//! `_ensure_claude_statusline`, `_codex_notify_script`,
//! `_ensure_codex_notify`, `_grok_hook_command`, `_grok_hooks_settings`,
//! `_ensure_grok_hooks` and `_write_json`.
//!
//! The files are byte-identical to what Python writes (same paths, same
//! key order, same JSON layout, same shell commands), so the Python and
//! the Rust tabit can share them and a rollback just works. tabit only
//! writes its own files: it never edits a user's Claude, Codex or Grok
//! settings. Codex gets its notify script through `-c notify=[...]` on
//! the command line, not through `~/.codex/config.toml`.

use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// Every path the hook files use. Built from a home dir and the hook dir,
/// so tests can point it at temp dirs.
#[derive(Debug, Clone)]
pub struct HookPaths {
    /// `$XDG_RUNTIME_DIR/tabit-agent`: the hooks write each tab's state here
    pub hook_dir: PathBuf,
    /// `~/.local/share/tabit/claude-hooks.json` (claude `--settings`)
    pub claude_hooks: PathBuf,
    /// `~/.local/share/tabit/claude-statusline.py`
    pub statusline: PathBuf,
    /// `~/.local/share/tabit/codex-notify.sh` (codex `-c notify=[...]`)
    pub codex_notify: PathBuf,
    /// `~/.local/share/tabit/grok_status_hook.py` (installed by install.sh)
    pub grok_script: PathBuf,
    /// `~/.grok/hooks/tabit-status.json`: tabit's own file in Grok's hook dir
    pub grok_hooks: PathBuf,
}

impl HookPaths {
    pub fn new(home: &Path, hook_dir: &Path) -> Self {
        let share = home.join(".local").join("share").join("tabit");
        HookPaths {
            hook_dir: hook_dir.to_path_buf(),
            claude_hooks: share.join("claude-hooks.json"),
            statusline: share.join("claude-statusline.py"),
            codex_notify: share.join("codex-notify.sh"),
            grok_script: share.join("grok_status_hook.py"),
            grok_hooks: home.join(".grok").join("hooks").join("tabit-status.json"),
        }
    }
}

/// Write every hook file for this user, each only when it changed.
/// Same order as Python's `Tabit.__init__`.
pub fn ensure_all() {
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty());
    let Some(home) = home else {
        eprintln!("[tabit] HOME is not set; AI hook files not written");
        return;
    };
    ensure_all_in(&HookPaths::new(Path::new(&home), &crate::ai_monitor::hooks_dir()));
}

pub fn ensure_all_in(p: &HookPaths) {
    ensure_claude_hooks(p);
    ensure_claude_statusline(p);
    ensure_grok_hooks(p);
    ensure_codex_notify(p);
}

// ---------------------------------------------------------------------------
// Python compatible text helpers

/// Python `shlex.quote`.
pub fn shlex_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".to_string();
    }
    let safe = s
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c));
    if safe {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\"'\"'"))
    }
}

/// Python `repr()` of a str (what `%r` gives).
pub fn py_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || (0x7f..=0xa0).contains(&(c as u32)) || c == '\u{ad}' => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// A JSON value that keeps its keys in the order given, like a Python dict.
enum J {
    S(String),
    N(i64),
    A(Vec<J>),
    O(Vec<(&'static str, J)>),
}

fn s(v: impl Into<String>) -> J {
    J::S(v.into())
}

/// A JSON string as Python's `json.dump` writes it (`ensure_ascii=True`).
fn json_str(v: &str, out: &mut String) {
    out.push('"');
    for c in v.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            ' '..='~' => out.push(c),
            c => {
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
        }
    }
    out.push('"');
}

/// Python `json.dump(obj, f, indent=2)`: no newline at the end.
fn json_dump(v: &J, level: usize, out: &mut String) {
    let pad = |n: usize, out: &mut String| {
        out.push('\n');
        out.push_str(&"  ".repeat(n));
    };
    match v {
        J::S(t) => json_str(t, out),
        J::N(n) => out.push_str(&n.to_string()),
        J::A(items) if items.is_empty() => out.push_str("[]"),
        J::O(items) if items.is_empty() => out.push_str("{}"),
        J::A(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                pad(level + 1, out);
                json_dump(item, level + 1, out);
            }
            pad(level, out);
            out.push(']');
        }
        J::O(items) => {
            out.push('{');
            for (i, (k, item)) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                pad(level + 1, out);
                json_str(k, out);
                out.push_str(": ");
                json_dump(item, level + 1, out);
            }
            pad(level, out);
            out.push('}');
        }
    }
}

fn render(v: &J) -> String {
    let mut out = String::new();
    json_dump(v, 0, &mut out);
    out
}

// ---------------------------------------------------------------------------
// File contents (pure)

/// Python `_claude_hooks_settings`: Claude Code settings whose hooks write
/// `state, transcript, size, back, who` to `<hook dir>/<tab key>`, and
/// hand each prompt the tab's roster (`<key>.roster`) only when it changed.
pub fn claude_hooks_json(hook_dir: &Path, statusline: &Path) -> String {
    let d = shlex_quote(&hook_dir.to_string_lossy());
    let cmd = |c: String| J::O(vec![("type", s("command")), ("command", J::S(c))]);

    let put = |state: &str| {
        cmd(format!(
            concat!(
                r#"p=$(cat); k=$TABIT_AGENT; "#,
                r#"if [ -n "$TMUX_PANE" ]; then "#,
                r##"k=$(tmux display-message -p -t "$TMUX_PANE" "#S" 2>/dev/null); fi; "##,
                r#"if [ -z "$k" ]; then exit 0; fi; b=; w=; {state}"#,
                r#"t=$(printf %s "$p" | sed -n 's/.*"transcript_path":"\([^"]*\)".*/\1/p'); "#,
                r#"n=$({size} "$t" 2>/dev/null); "#,
                r#"printf "%s\n%s\n%s\n%s\n%s\n" "$s" "$t" "$n" "$b" "$w" >{d}/"$k".tmp 2>/dev/null "#,
                r#"&& mv -f {d}/"$k".tmp {d}/"$k" 2>/dev/null; exit 0"#,
            ),
            state = state,
            size = if cfg!(target_os = "macos") { "stat -f %z" } else { "stat -c %s" },
            d = d
        ))
    };

    // each prompt brings the tab's roster (the other AI tabs it can @):
    // only when it changed since the last one sent
    let roster_key = concat!(
        r#"k=$TABIT_AGENT; "#,
        r#"if [ -n "$TMUX_PANE" ]; then "#,
        r##"k=$(tmux display-message -p -t "$TMUX_PANE" "#S" 2>/dev/null); fi; "##,
    );
    let roster = cmd(format!(
        concat!(
            r#"cat >/dev/null; {key}"#,
            r#"if [ -n "$k" ] && [ -f {d}/"$k".roster ]; then "#,
            r#"if ! cmp -s {d}/"$k".roster {d}/"$k".roster.sent 2>/dev/null; then "#,
            r#"cp -f {d}/"$k".roster {d}/"$k".roster.sent 2>/dev/null; "#,
            r#"cat {d}/"$k".roster; fi; fi; exit 0"#,
        ),
        key = roster_key,
        d = d
    ));
    // after a compact claude has lost the roster: send it with the next
    // prompt again, with no change to the state
    let compact_roster = cmd(format!(
        r#"cat >/dev/null; {key}[ -n "$k" ] && rm -f {d}/"$k".roster.sent 2>/dev/null; exit 0"#,
        key = roster_key,
        d = d
    ));

    let ev = |state: &str, matcher: Option<&str>| {
        let mut e = vec![("hooks", J::A(vec![put(state)]))];
        if let Some(m) = matcher {
            e.push(("matcher", s(m)));
        }
        J::O(e)
    };

    // a sub-agent only changes the main agent's state to ask and go back
    let sub = r#"*'"agent_id":"'*"#;
    let now = format!(
        r#"cur=; back=; who=; {{ IFS= read -r cur; read -r _; read -r _; IFS= read -r back; IFS= read -r who; }} 2>/dev/null <{d}/"$k"; "#
    );
    let aid = r#"a=$(printf %s "$p" | sed -n 's/.*"agent_id":"\([^"]*\)".*/\1/p'); "#;
    let keep = r#"if [ "$cur" = blocked ] && [ -n "$who" ]; then back=$s; s=blocked; b=$back; w=$who; fi; "#;
    let ask = format!(
        concat!(
            r#"{now}case "$p" in {sub}) exit 0;; esac; "#,
            r#"s=working; case "$p" in *'"tool_name":"AskUserQuestion"'*"#,
            r#"|*'"tool_name":"ExitPlanMode"'*) s=blocked;; esac; {keep}"#,
        ),
        now = now,
        sub = sub,
        keep = keep
    );
    let done = format!(
        concat!(
            r#"{now}s=working; case "$p" in {sub}) {aid}"#,
            r#"case " $who " in *" $a "*) ;; *) exit 0;; esac; "#,
            r#"[ "$cur" = blocked ] || exit 0; "#,
            r#"w=; for x in $who; do [ "$x" = "$a" ] || w="$w $x"; done; "#,
            r#"w=${{w# }}; s=blocked; b=$back; "#,
            r#"if [ -z "$w" ]; then s=$back; b=; fi; "#,
            r#"if [ -z "$s" ]; then s=blocked; fi;; "#,
            r#"*) {keep};; esac; "#,
        ),
        now = now,
        sub = sub,
        aid = aid,
        keep = keep
    );
    let asks = format!(
        concat!(
            r#"{now}s=blocked; case "$p" in {sub}) {aid}"#,
            r#"if [ "$cur" = blocked ] && [ -n "$who" ]; then b=$back; "#,
            r#"case " $who " in *" $a "*) w=$who;; *) w="$who $a";; esac; "#,
            r#"else b=${{cur:-background}}; w=$a; fi;; "#,
            r#"*) {keep};; esac; "#,
        ),
        now = now,
        sub = sub,
        aid = aid,
        keep = keep
    );
    let run = ["subagent", "shell", "monitor"]
        .iter()
        .map(|t| format!(r#"*'"type":"{t}","status":"running"'*"#))
        .collect::<Vec<_>>()
        .join("|");
    let stop = format!(
        concat!(
            r#"{now}s=idle; case "$p" in {run}) "#,
            r#"s=background;; esac; "#,
            r#"if [ "$s" = background ]; then printf %s "$p" >{d}/"$k".bg.tmp "#,
            r#"&& mv -f {d}/"$k".bg.tmp {d}/"$k".bg; else rm -f {d}/"$k".bg; fi 2>/dev/null; {keep}"#,
        ),
        now = now,
        run = run,
        d = d,
        keep = keep
    );

    let start = format!(r#"rm -f {d}/"$k".bg {d}/"$k".roster.sent 2>/dev/null; s=idle; "#);
    let prompt = format!(r#"rm -f {d}/"$k".bg 2>/dev/null; s=working; "#);
    let doc = J::O(vec![
        (
            "hooks",
            J::O(vec![
                (
                    "SessionStart",
                    J::A(vec![
                        ev(&start, Some("startup|resume|clear")),
                        J::O(vec![("matcher", s("compact")), ("hooks", J::A(vec![compact_roster]))]),
                    ]),
                ),
                (
                    "UserPromptSubmit",
                    J::A(vec![J::O(vec![("hooks", J::A(vec![put(&prompt), roster]))])]),
                ),
                ("PreToolUse", J::A(vec![ev(&ask, Some("*"))])),
                ("PostToolUse", J::A(vec![ev(&done, Some("*"))])),
                ("PostToolUseFailure", J::A(vec![ev(&done, Some("*"))])),
                ("PermissionRequest", J::A(vec![ev(&asks, Some("*"))])),
                ("Stop", J::A(vec![ev(&stop, None)])),
                ("StopFailure", J::A(vec![ev(&stop, None)])),
            ]),
        ),
        (
            "statusLine",
            J::O(vec![
                ("type", s("command")),
                ("command", J::S(shlex_quote(&statusline.to_string_lossy()))),
            ]),
        ),
    ]);
    render(&doc)
}

/// Python `_claude_statusline_script`: keeps the usage Claude hands it in
/// `<hook dir>/<tab key>.usage`, then runs the user's own status line.
pub fn claude_statusline_script(hook_dir: &Path) -> String {
    STATUSLINE_TEMPLATE.replace("@HOOK_DIR@", &py_repr(&hook_dir.to_string_lossy()))
}

const STATUSLINE_TEMPLATE: &str = r##"#!/usr/bin/env python3
# tabit: written by tabit, which reads the usage it keeps
import json, os, subprocess, sys, time
HOOK_DIR = @HOOK_DIR@
raw = sys.stdin.read()
try:
    data = json.loads(raw)
except ValueError:
    data = {}
key = os.environ.get("TABIT_AGENT", "")
if os.environ.get("TMUX_PANE"):
    try:
        key = subprocess.run(["tmux", "display-message", "-p", "-t", os.environ["TMUX_PANE"], "#S"],
                             capture_output=True, text=True, timeout=2).stdout.strip()
    except (OSError, subprocess.SubprocessError):
        pass
limits = data.get("rate_limits") if isinstance(data, dict) else None
if key and "/" not in key and isinstance(limits, dict):
    try:
        path = os.path.join(HOOK_DIR, key + ".usage")
        with open(path + ".tmp", "w") as f:
            json.dump({"rate_limits": limits, "ts": time.time()}, f)
        os.replace(path + ".tmp", path)
    except OSError:
        pass
cmd = ""
try:
    with open(os.path.join(os.environ.get("CLAUDE_CONFIG_DIR") or os.path.expanduser("~/.claude"),
                           "settings.json")) as f:
        cmd = (json.load(f).get("statusLine") or {}).get("command") or ""
except (OSError, ValueError, AttributeError):
    pass
if cmd and os.path.basename(__file__) not in cmd:
    sys.stdout.flush()
    subprocess.run(cmd, shell=True, input=raw, text=True)
"##;

/// Python `_codex_notify_script`: Codex runs it after each turn; it keeps
/// the session ids the tab's codex named, newest last, in `<key>.codex`.
pub fn codex_notify_script(hook_dir: &Path) -> String {
    format!(
        concat!(
            "#!/bin/sh\n",
            "# tabit: written by tabit, which reads what it keeps\n",
            r#"k=$TABIT_AGENT; if [ -n "$TMUX_PANE" ]; then "#,
            r##"k=$(tmux display-message -p -t "$TMUX_PANE" "#S" 2>/dev/null); fi"##,
            "\n",
            "[ -n \"$k\" ] || exit 0\n",
            r#"id=$(printf %s "$1" | sed -n 's/.*"thread-id": *"\([^"]*\)".*/\1/p')"#,
            "\n",
            "[ -n \"$id\" ] || exit 0\n",
            "f={d}/\"$k\".codex\n",
            "{{ tail -n 9 \"$f\" 2>/dev/null; echo \"$id\"; }} >\"$f.tmp\" && mv -f \"$f.tmp\" \"$f\"\n",
        ),
        d = shlex_quote(&hook_dir.to_string_lossy())
    )
}

/// Python `_grok_hooks_settings` (with `_grok_hook_command`): the hooks
/// Grok loads from `~/.grok/hooks`. They write the same state file as
/// Claude's hooks, through `grok_status_hook.py`, and never fail.
pub fn grok_hooks_json(hook_dir: &Path, script: &Path) -> String {
    let cmd = format!(
        "python3 {} {} || exit 0",
        shlex_quote(&script.to_string_lossy()),
        shlex_quote(&hook_dir.to_string_lossy())
    );
    let ev = |timeout: i64, matcher: Option<&str>| {
        let hook = J::O(vec![
            ("type", s("command")),
            ("command", s(cmd.as_str())),
            ("timeout", J::N(timeout)),
        ]);
        let mut entry = vec![("hooks", J::A(vec![hook]))];
        if let Some(m) = matcher {
            entry.push(("matcher", s(m)));
        }
        J::O(entry)
    };
    let doc = J::O(vec![(
        "hooks",
        J::O(vec![
            ("SessionStart", J::A(vec![ev(5, Some("new|load"))])),
            ("UserPromptSubmit", J::A(vec![ev(5, None)])),
            ("PreToolUse", J::A(vec![ev(5, None)])),
            ("PostToolUse", J::A(vec![ev(5, None)])),
            ("PostToolUseFailure", J::A(vec![ev(5, None)])),
            ("Stop", J::A(vec![ev(10, None)])),
            ("StopFailure", J::A(vec![ev(5, None)])),
            ("StopCancelled", J::A(vec![ev(5, None)])),
            (
                "Notification",
                J::A(vec![ev(5, Some("idle_prompt")), ev(5, Some("permission_prompt"))]),
            ),
        ]),
    )]);
    render(&doc)
}

// ---------------------------------------------------------------------------
// Writing

/// The hook dir lives in the runtime dir, which is gone after a reboot.
fn make_hook_dir(dir: &Path) {
    let _ = fs::DirBuilder::new().recursive(true).mode(0o700).create(dir);
}

/// Python `_write_json`: a new file next to it, then one rename, so a
/// crash never leaves half a file. A link (e.g. to a dotfiles copy) stays
/// a link: the file it points to is the one replaced.
fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let real = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut tmp = real.clone().into_os_string();
    tmp.push(".new");
    let tmp = PathBuf::from(tmp);
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o666)
        .open(&tmp)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    drop(f);
    fs::rename(&tmp, &real)
}

/// Like Python's `_ensure_claude_hooks` / `_ensure_grok_hooks`: rewrite
/// only when the parsed JSON differs, so a running claude or grok is not
/// told the file moved for nothing.
fn ensure_json(hook_dir: &Path, path: &Path, want: &str) {
    make_hook_dir(hook_dir);
    let want_v: serde_json::Value = serde_json::from_str(want).expect("hook JSON is valid");
    if let Ok(raw) = fs::read_to_string(path) {
        if serde_json::from_str::<serde_json::Value>(&raw).ok().as_ref() == Some(&want_v) {
            return;
        }
    }
    if let Err(e) = write_atomic(path, want) {
        eprintln!("[tabit] cannot write {}: {e}", path.display());
    }
}

/// Like Python's `_ensure_claude_statusline` / `_ensure_codex_notify`: a
/// plain write and mode 0755, only when the text changed.
fn ensure_script(path: &Path, want: &str) {
    if fs::read_to_string(path).is_ok_and(|have| have == want) {
        return;
    }
    let res = path
        .parent()
        .map_or(Ok(()), fs::create_dir_all)
        .and_then(|_| fs::write(path, want))
        .and_then(|_| fs::set_permissions(path, fs::Permissions::from_mode(0o755)));
    if let Err(e) = res {
        eprintln!("[tabit] cannot write {}: {e}", path.display());
    }
}

/// claude AI tabs load this file (`--settings`); without it they get no
/// status and no roster.
pub fn ensure_claude_hooks(p: &HookPaths) {
    ensure_json(&p.hook_dir, &p.claude_hooks, &claude_hooks_json(&p.hook_dir, &p.statusline));
}

pub fn ensure_claude_statusline(p: &HookPaths) {
    ensure_script(&p.statusline, &claude_statusline_script(&p.hook_dir));
}

/// Grok reads this file the next time it starts.
pub fn ensure_grok_hooks(p: &HookPaths) {
    ensure_json(&p.hook_dir, &p.grok_hooks, &grok_hooks_json(&p.hook_dir, &p.grok_script));
}

pub fn ensure_codex_notify(p: &HookPaths) {
    make_hook_dir(&p.hook_dir);
    ensure_script(&p.codex_notify, &codex_notify_script(&p.hook_dir));
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::os::unix::fs::MetadataExt;

    fn temp(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let d = std::env::temp_dir().join(format!("tabit-hooks-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn setup(tag: &str) -> (PathBuf, HookPaths) {
        let root = temp(tag);
        let home = root.join("home");
        let rt = root.join("run");
        fs::create_dir_all(&rt).unwrap();
        let p = HookPaths::new(&home, &rt.join("tabit-agent"));
        (root, p)
    }

    fn commands(v: &Value, event: &str) -> Vec<(Option<String>, String)> {
        let mut out = Vec::new();
        for entry in v["hooks"][event].as_array().unwrap() {
            let m = entry.get("matcher").and_then(|m| m.as_str()).map(String::from);
            for h in entry["hooks"].as_array().unwrap() {
                out.push((m.clone(), h["command"].as_str().unwrap().to_string()));
            }
        }
        out
    }

    #[test]
    fn shlex_quote_matches_python() {
        assert_eq!(shlex_quote(""), "''");
        assert_eq!(shlex_quote("/run/user/1000/tabit-agent"), "/run/user/1000/tabit-agent");
        assert_eq!(shlex_quote("/a b"), "'/a b'");
        assert_eq!(shlex_quote("it's"), "'it'\"'\"'s'");
        assert_eq!(shlex_quote("/é"), "'/é'");
    }

    #[test]
    fn py_repr_matches_python() {
        assert_eq!(py_repr("/run/x"), "'/run/x'");
        assert_eq!(py_repr("it's"), "\"it's\"");
        assert_eq!(py_repr("a'b\"c"), "'a\\'b\"c'");
        assert_eq!(py_repr("a\\b\n"), "'a\\\\b\\n'");
    }

    #[test]
    fn json_dump_matches_python_layout() {
        let v = J::O(vec![
            ("a", J::A(vec![J::N(5), s("é\"\u{1F600}")])),
            ("b", J::O(vec![])),
        ]);
        assert_eq!(
            render(&v),
            "{\n  \"a\": [\n    5,\n    \"\\u00e9\\\"\\ud83d\\ude00\"\n  ],\n  \"b\": {}\n}"
        );
    }

    #[test]
    fn claude_hooks_file_has_every_event_and_roster_dedup() {
        let (root, p) = setup("claude");
        ensure_all_in(&p);
        let v: Value = serde_json::from_str(&fs::read_to_string(&p.claude_hooks).unwrap()).unwrap();
        let d = p.hook_dir.to_string_lossy().to_string();
        for ev in [
            "SessionStart",
            "UserPromptSubmit",
            "PreToolUse",
            "PostToolUse",
            "PostToolUseFailure",
            "PermissionRequest",
            "Stop",
            "StopFailure",
        ] {
            assert!(!commands(&v, ev).is_empty(), "missing {ev}");
        }
        let start = commands(&v, "SessionStart");
        assert_eq!(start.len(), 2);
        assert_eq!(start[0].0.as_deref(), Some("startup|resume|clear"));
        assert!(start[0].1.contains(&format!("rm -f {d}/\"$k\".bg {d}/\"$k\".roster.sent")));
        // compact only forgets what was sent; it does not touch the state
        assert_eq!(start[1].0.as_deref(), Some("compact"));
        assert!(start[1].1.contains("rm -f") && start[1].1.contains(".roster.sent"));
        assert!(!start[1].1.contains("s=idle") && !start[1].1.contains("mv -f"));
        let prompt = commands(&v, "UserPromptSubmit");
        assert_eq!(prompt.len(), 2);
        assert!(prompt[0].1.contains("s=working"));
        assert!(prompt[1]
            .1
            .contains(&format!("cmp -s {d}/\"$k\".roster {d}/\"$k\".roster.sent")));
        assert!(prompt[1].1.contains(&format!("cat {d}/\"$k\".roster;")));
        assert_eq!(commands(&v, "PreToolUse")[0].0.as_deref(), Some("*"));
        assert!(commands(&v, "Stop")[0].1.contains("s=background"));
        assert_eq!(
            v["statusLine"]["command"].as_str(),
            Some(p.statusline.to_string_lossy().as_ref())
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn grok_and_codex_and_statusline_files_are_written() {
        let (root, p) = setup("others");
        ensure_all_in(&p);
        let g: Value = serde_json::from_str(&fs::read_to_string(&p.grok_hooks).unwrap()).unwrap();
        let start = commands(&g, "SessionStart");
        assert_eq!(start[0].0.as_deref(), Some("new|load"));
        assert!(start[0].1.starts_with("python3 ") && start[0].1.ends_with(" || exit 0"));
        assert_eq!(commands(&g, "Notification").len(), 2);
        assert_eq!(g["hooks"]["Stop"][0]["hooks"][0]["timeout"], 10);
        for script in [&p.statusline, &p.codex_notify] {
            let mode = fs::metadata(script).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o755, "{}", script.display());
        }
        let notify = fs::read_to_string(&p.codex_notify).unwrap();
        assert!(notify.contains(&format!("f={}/\"$k\".codex\n", p.hook_dir.display())));
        let sl = fs::read_to_string(&p.statusline).unwrap();
        assert!(sl.contains(&format!("HOOK_DIR = '{}'\n", p.hook_dir.display())));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn hook_dir_is_private() {
        let (root, p) = setup("mode");
        ensure_all_in(&p);
        let mode = fs::metadata(&p.hook_dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn files_are_rewritten_only_when_content_changes() {
        let (root, p) = setup("rewrite");
        ensure_all_in(&p);
        let files = [&p.claude_hooks, &p.statusline, &p.grok_hooks, &p.codex_notify];
        let ino = |f: &PathBuf| fs::metadata(f).unwrap().ino();
        let before: Vec<u64> = files.iter().map(|f| ino(f)).collect();
        ensure_all_in(&p);
        let after: Vec<u64> = files.iter().map(|f| ino(f)).collect();
        assert_eq!(before, after, "unchanged files must not be replaced");
        // same JSON in another layout counts as unchanged, like Python's
        // parsed compare
        let v: Value = serde_json::from_str(&fs::read_to_string(&p.claude_hooks).unwrap()).unwrap();
        fs::write(&p.claude_hooks, serde_json::to_string(&v).unwrap()).unwrap();
        let compact_ino = ino(&p.claude_hooks);
        ensure_claude_hooks(&p);
        assert_eq!(ino(&p.claude_hooks), compact_ino);
        // a changed file is replaced with tabit's content
        fs::write(&p.claude_hooks, "{\"hooks\": {}}").unwrap();
        fs::write(&p.codex_notify, "old").unwrap();
        ensure_all_in(&p);
        assert_eq!(
            fs::read_to_string(&p.claude_hooks).unwrap(),
            claude_hooks_json(&p.hook_dir, &p.statusline)
        );
        assert_eq!(fs::read_to_string(&p.codex_notify).unwrap(), codex_notify_script(&p.hook_dir));
        assert!(!p.claude_hooks.with_extension("json.new").exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_linked_hooks_file_stays_a_link() {
        let (root, p) = setup("link");
        let real = root.join("dotfiles-claude-hooks.json");
        fs::write(&real, "{}").unwrap();
        fs::create_dir_all(p.claude_hooks.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&real, &p.claude_hooks).unwrap();
        ensure_claude_hooks(&p);
        assert!(fs::symlink_metadata(&p.claude_hooks).unwrap().file_type().is_symlink());
        assert_eq!(
            fs::read_to_string(&real).unwrap(),
            claude_hooks_json(&p.hook_dir, &p.statusline)
        );
        let _ = fs::remove_dir_all(root);
    }

    /// Writes the files for a byte compare with Python's output. Run by
    /// hand: TABIT_HOOKS_DUMP_HOME=<dir> TABIT_HOOKS_DUMP_RUN=<dir>
    /// cargo test -p tabit-gui dump_for_python_compare -- --ignored
    #[test]
    #[ignore]
    fn dump_for_python_compare() {
        let home = PathBuf::from(std::env::var_os("TABIT_HOOKS_DUMP_HOME").unwrap());
        let run = PathBuf::from(std::env::var_os("TABIT_HOOKS_DUMP_RUN").unwrap());
        ensure_all_in(&HookPaths::new(&home, &run.join("tabit-agent")));
    }
}
