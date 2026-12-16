//! What the +AI dialog and the AI switches read of the AIs' own files:
//! a folder's free Claude sessions with their last lines (tabit.py
//! `_claude_free_sessions`, `_claude_session_last`), the ids tabs and their
//! hooks hold, and the agents left running in tmux. The New chat form's
//! list itself is tabit_server::sessions.

use crate::ai_launch::run_timeout;
use crate::session::{expand_tilde, is_uuid, uuids_in};
use serde_json::Value;
use std::collections::HashSet;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

fn mtime(p: &Path) -> Option<f64> {
    let m = fs::metadata(p).ok()?.modified().ok()?;
    Some(m.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs_f64())
}

/// A folder as typed and as it really is: a session names either.
fn folders(cwd: &str) -> Vec<String> {
    let mut out = vec![cwd.to_string()];
    if let Ok(real) = fs::canonicalize(cwd) {
        let r = real.to_string_lossy().into_owned();
        if r != cwd {
            out.push(r);
        }
    }
    out
}

/// Python's projects folder name of a path (every non-alphanumeric is "-").
pub fn claude_project_slug(p: &str) -> String {
    p.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

/// Python `_claude_prompt_text`: the text of a prompt the user typed, or
/// None for a tool result, a command, a hook message or an interrupt line.
pub fn claude_prompt_text(message: Option<&Value>) -> Option<String> {
    let content = message?.get("content")?;
    let text = match content {
        Value::Array(blocks) => {
            if blocks.iter().any(|b| b.get("type").and_then(|t| t.as_str()) == Some("tool_result")) {
                return None;
            }
            blocks
                .iter()
                .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("text"))
                .map(|b| b.get("text").and_then(|t| t.as_str()).unwrap_or(""))
                .collect::<Vec<_>>()
                .join(" ")
        }
        Value::String(s) => s.clone(),
        _ => return None,
    };
    let t = text.trim();
    (!t.is_empty() && !text.starts_with('<') && !text.starts_with("[Request interrupted")).then(|| t.to_string())
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// Python `_claude_session_last`: (last prompt, last reply text), read
/// from the end back a step at a time, no further than 4 MB.
pub fn claude_session_last(path: &Path) -> (Option<String>, Option<String>) {
    const LIMIT: u64 = 4 << 20;
    const STEP: u64 = 256 << 10;
    let (mut prompt, mut reply) = (None, None);
    let Ok(mut f) = fs::File::open(path) else {
        return (None, None);
    };
    let Ok(end) = f.seek(SeekFrom::End(0)) else {
        return (None, None);
    };
    let (mut pos, mut carry) = (end, Vec::new());
    while pos > 0 && end - pos < LIMIT && (prompt.is_none() || reply.is_none()) {
        let start = pos.saturating_sub(STEP);
        let mut buf = vec![0u8; (pos - start) as usize];
        if f.seek(SeekFrom::Start(start)).is_err() || f.read_exact(&mut buf).is_err() {
            break;
        }
        buf.extend_from_slice(&carry);
        let mut lines: Vec<&[u8]> = buf.split(|b| *b == b'\n').collect();
        pos = start;
        // the first line may be cut: finish it with the next step
        carry = if start > 0 { lines.remove(0).to_vec() } else { Vec::new() };
        for line in lines.iter().rev() {
            if contains(line, b"\"isMeta\":true") || contains(line, b"\"isSidechain\":true") || contains(line, b"\"isCompactSummary\":true") {
                continue;
            }
            if prompt.is_none() && contains(line, b"\"type\":\"user\"") {
                if let Ok(d) = serde_json::from_slice::<Value>(line) {
                    prompt = claude_prompt_text(d.get("message"));
                }
            } else if reply.is_none() && contains(line, b"\"type\":\"assistant\"") {
                let Ok(d) = serde_json::from_slice::<Value>(line) else {
                    continue;
                };
                let texts: Vec<String> = d
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(|c| c.as_array())
                    .map(|bs| {
                        bs.iter()
                            .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("text"))
                            .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
                            .filter(|t| !t.trim().is_empty())
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                if let Some(t) = texts.last() {
                    reply = Some(t.trim().to_string());
                }
            }
            if prompt.is_some() && reply.is_some() {
                break;
            }
        }
    }
    (prompt, reply)
}

/// One Claude conversation of a folder that no tab holds.
#[derive(Debug, Clone, PartialEq)]
pub struct FreeSession {
    pub id: String,
    pub title: String,
    pub mtime: f64,
    pub last_prompt: Option<String>,
    pub last_reply: Option<String>,
}

/// Python `_claude_free_sessions`: newest first, at most `limit`.
pub fn claude_free_sessions(projects: &Path, folder: &str, used: &HashSet<String>, limit: usize) -> Vec<FreeSession> {
    let path = expand_tilde(folder);
    let mut dirs: Vec<PathBuf> = Vec::new();
    for p in folders(&path) {
        let d = projects.join(claude_project_slug(&p));
        if !dirs.contains(&d) {
            dirs.push(d);
        }
    }
    let mut files: Vec<(f64, String, PathBuf)> = Vec::new();
    for d in &dirs {
        let Ok(rd) = fs::read_dir(d) else { continue };
        for ent in rd.flatten() {
            let name = ent.file_name().to_string_lossy().into_owned();
            let Some(sid) = name.strip_suffix(".jsonl") else { continue };
            if is_uuid(sid) {
                if let Some(m) = mtime(&ent.path()) {
                    files.push((m, sid.to_string(), ent.path()));
                }
            }
        }
    }
    files.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
    let mut out = Vec::new();
    for (m, sid, full) in files {
        if used.contains(&sid) {
            continue;
        }
        if let Some(title) = tabit_server::sessions::claude_session_title(&full) {
            let (q, a) = claude_session_last(&full);
            let t: String = title.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(60).collect();
            out.push(FreeSession { id: sid, title: t, mtime: m, last_prompt: q, last_reply: a });
        }
        if out.len() >= limit {
            break;
        }
    }
    out
}

/// Python `urllib.parse.quote(s, safe)`.
pub fn url_quote(s: &str, safe: &str) -> String {
    s.bytes()
        .map(|b| {
            let c = b as char;
            if c.is_ascii_alphanumeric() || "_.-~".contains(c) || safe.contains(c) {
                c.to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// Python `_ai_tmux_sessions`: live `ai-*` tmux sessions as (name, cli,
/// path, attached). They outlive tabit, so after a restart they are the
/// only trace of an agent that still runs.
pub fn tmux_ai_sessions() -> Vec<(String, String, String, bool)> {
    use crate::session::{tmux_lines, TMUX_AI_SOCKET, TMUX_OLD_SOCKET};
    let fmt = ["list-sessions", "-F", "#{session_name}\t#{pane_current_path}\t#{session_attached}"];
    // the tabit socket first, then an older tabit's sessions on the default one
    let mut lines = Vec::new();
    for sock in [TMUX_AI_SOCKET, TMUX_OLD_SOCKET] {
        lines.extend(tmux_lines(&[&sock[..], &fmt[..]].concat()));
    }
    parse_tmux_ai_sessions(&lines.join("\n"))
}

/// The ai-* rows of `list-sessions` output; a name seen twice (both
/// servers have it) keeps its first row.
pub fn parse_tmux_ai_sessions(out: &str) -> Vec<(String, String, String, bool)> {
    let mut seen = HashSet::new();
    out.lines()
        .filter_map(|line| {
            let parts: Vec<&str> = line.split('\t').collect();
            if parts.len() < 3 || !parts[0].starts_with("ai-") || !seen.insert(parts[0]) {
                return None;
            }
            let cli = parts[0][3..].split('-').next().filter(|c| !c.is_empty()).unwrap_or("ai");
            Some((parts[0].to_string(), cli.to_string(), parts[1].to_string(), !matches!(parts[2], "" | "0")))
        })
        .collect()
}

/// The session ids the hook files of `keys` name (Python
/// `_ai_tab_session_ids`, the hooks part): a transcript's file or folder
/// name, and the open one of a Codex tab's notify.
pub fn hook_session_ids(hooks: &Path, keys: &[String]) -> HashSet<String> {
    let mut ids = HashSet::new();
    for key in keys {
        if key.is_empty() || key.contains('/') {
            continue;
        }
        let Ok(raw) = fs::read_to_string(hooks.join(key)) else { continue };
        let tx = raw.split('\n').nth(1).unwrap_or("");
        let p = Path::new(tx);
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mut got = uuids_in(&name);
        if got.is_empty() {
            let dir = p.parent().and_then(|d| d.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            got = uuids_in(&dir);
        }
        ids.extend(got);
        if let Ok(named) = fs::read_to_string(hooks.join(format!("{key}.codex"))) {
            ids.extend(uuids_in(&named).pop());
        }
    }
    ids
}

/// The session a running AI tab is in now, as its hooks tell it: the
/// transcript's id (claude, grok), else a Codex tab's last notify. Cheap:
/// three small files.
pub fn tab_session_hint(hooks: &Path, key: &str, cli: &str) -> Option<String> {
    if key.is_empty() || key.contains('/') {
        return None;
    }
    let tx = fs::read_to_string(hooks.join(format!("{key}.tx")))
        .ok()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .or_else(|| fs::read_to_string(hooks.join(key)).ok().and_then(|r| r.split('\n').nth(1).map(|l| l.trim().to_string())))
        .unwrap_or_default();
    if !tx.is_empty() {
        let p = Path::new(&tx);
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if let Some(s) = uuids_in(&name).pop() {
            return Some(s);
        }
        if cli == "grok" {
            if let Some(s) = p.parent().and_then(|d| d.file_name()).and_then(|n| uuids_in(&n.to_string_lossy()).pop()) {
                return Some(s);
            }
        }
    }
    if cli == "codex" {
        return fs::read_to_string(hooks.join(format!("{key}.codex"))).ok().and_then(|t| uuids_in(&t).pop());
    }
    None
}

/// Every claude session running now, in a terminal or in the background
/// (`claude agents --json`, Python `_claude_active_sessions`), under each
/// of `clis` (the default claude and each account's). Slow: never on the
/// GTK thread.
pub fn claude_active_sessions(clis: &[String]) -> Vec<Value> {
    let mut found = Vec::new();
    for cli in clis {
        let Some((_, out)) = run_timeout(Command::new(cli).args(["agents", "--json"]), Duration::from_secs(5)) else {
            continue;
        };
        if let Ok(Value::Array(a)) = serde_json::from_str::<Value>(if out.trim().is_empty() { "[]" } else { out.trim() }) {
            found.extend(a.into_iter().filter(Value::is_object));
        }
    }
    found
}

/// Python `_ago`.
pub fn ago(t: f64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
    let secs = (now - t).max(0.0);
    for (unit, size) in [("d", 86400.0), ("h", 3600.0), ("min", 60.0)] {
        if secs >= size {
            return format!("{} {unit} ago", (secs / size) as u64);
        }
    }
    "just now".into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tabit-aisess-{tag}-{}", crate::ai_launch::uuid4()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    const A: &str = "aaaaaaaa-1111-2222-3333-444455556666";
    const B: &str = "bbbbbbbb-1111-2222-3333-444455556666";

    #[test]
    fn claude_sessions_of_a_folder_with_titles_and_last_lines() {
        let root = tmp("claude");
        let folder = root.join("my repo");
        fs::create_dir_all(&folder).unwrap();
        let projects = root.join("projects");
        let d = projects.join(claude_project_slug(&folder.to_string_lossy()));
        fs::create_dir_all(&d).unwrap();
        fs::write(
            d.join(format!("{A}.jsonl")),
            concat!(
                r#"{"type":"user","message":{"content":"<command-name>x</command-name>"}}"#, "\n",
                r#"{"type":"user","message":{"content":[{"type":"text","text":"fix   the bug"}]}}"#, "\n",
                r#"{"type":"assistant","message":{"content":[{"type":"text","text":"done it"}]}}"#, "\n",
                r#"{"type":"ai-title","aiTitle":"Bug fix"}"#, "\n",
            ),
        )
        .unwrap();
        fs::write(d.join(format!("{B}.jsonl")), r#"{"type":"user","entrypoint":"sdk-cli","message":{"content":"hi"}}"#).unwrap();
        fs::write(d.join("not-an-id.jsonl"), "{}").unwrap();
        let none = HashSet::new();
        let got = claude_free_sessions(&projects, &folder.to_string_lossy(), &none, 30);
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].id.as_str(), got[0].title.as_str()), (A, "Bug fix"));
        assert_eq!(got[0].last_prompt.as_deref(), Some("fix   the bug"));
        assert_eq!(got[0].last_reply.as_deref(), Some("done it"));
        let used: HashSet<String> = [A.to_string()].into();
        assert!(claude_free_sessions(&projects, &folder.to_string_lossy(), &used, 30).is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn tmux_hooks_and_dates() {
        let rows = parse_tmux_ai_sessions("ai-claude-w-abc\t/w\t1\nwork\t/x\t0\nai-codex-1-2\t/y\t0\n");
        assert_eq!(rows, [("ai-claude-w-abc".into(), "claude".into(), "/w".into(), true), ("ai-codex-1-2".into(), "codex".into(), "/y".into(), false)]);
        // tabit socket lines, then the default one's: a name on both keeps the first
        let rows = parse_tmux_ai_sessions("ai-new\t/p/tabit\t0\nai-both\t/p/tabit\t0\nstray\t/p/tabit\t0\nai-old\t/p/default\t0\nai-both\t/p/default\t1\nwork\t/p/default\t0");
        let got: Vec<(&str, &str)> = rows.iter().map(|r| (r.0.as_str(), r.2.as_str())).collect();
        assert_eq!(got, [("ai-new", "/p/tabit"), ("ai-both", "/p/tabit"), ("ai-old", "/p/default")]);
        let hooks = tmp("hooks");
        fs::write(hooks.join("k1"), format!("idle\n/p/{A}.jsonl\n")).unwrap();
        fs::write(hooks.join("k2"), format!("idle\n/g/{B}/updates.jsonl\n")).unwrap();
        fs::write(hooks.join("k3.codex"), format!("{A}\n{B}\n")).unwrap();
        fs::write(hooks.join("k3"), "idle\n\n").unwrap();
        let ids = hook_session_ids(&hooks, &["k1".into(), "k2".into(), "k3".into(), "../x".into()]);
        assert_eq!(ids, [A.to_string(), B.to_string()].into());
        assert_eq!(tab_session_hint(&hooks, "k1", "claude").as_deref(), Some(A));
        assert_eq!(tab_session_hint(&hooks, "k2", "grok").as_deref(), Some(B));
        assert_eq!(tab_session_hint(&hooks, "k3", "codex").as_deref(), Some(B));
        assert_eq!(tab_session_hint(&hooks, "k3", "claude"), None);
        assert_eq!(url_quote("/w x", ""), "%2Fw%20x");
        assert!(ago(0.0).ends_with(" d ago"));
        let _ = fs::remove_dir_all(&hooks);
    }
}
