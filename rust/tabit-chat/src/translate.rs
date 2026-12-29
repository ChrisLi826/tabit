//! Transcript translation (Claude, Codex, Grok, Antigravity), handoffs, and @mentions.

use base64::engine::general_purpose::STANDARD as B64_STD;
use base64::Engine;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::sync::OnceLock;

pub const KEEP_TEXT: usize = 4000;
pub const HANDOFF_HEAD: &str = "[tabit handoff]";
pub const HANDOFF_SEP: &str = "\n\n[tabit message]\n";
pub const HANDOFF_CHARS: usize = 8000;
pub const HANDOFF_EACH: usize = 1200;
pub const HANDOFF_LAST: usize = 3000;
pub const MAX_HOPS: usize = 4;
pub const TAB_MAX_HOPS: usize = 4;
/// Claude Code hint line shown when queued messages wait and its box is empty.
pub const QUEUE_HINT: &str = "Press up to edit queued messages";

pub const FILE_TOOLS: &[&str] = &["Write", "Edit", "MultiEdit", "NotebookEdit"];

pub const NOT_TYPED_PREFIXES: &[&str] = &[
    "<command-",
    "<local-command",
    "<system-reminder",
    "<task-notification",
];

pub fn ai_label(cli: &str) -> &str {
    match cli {
        "claude" => "Claude",
        "codex" => "Codex",
        "grok" => "Grok",
        "agy" => "Antigravity",
        other => other,
    }
}

pub fn cut(text: &str, n: usize) -> String {
    let char_len = text.chars().count();
    if char_len <= n {
        return text.to_string();
    }
    let prefix: String = text.chars().take(n).collect();
    format!("{prefix}\n… (cut)")
}

pub fn middle_cut(text: &str, n: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= n {
        return text.to_string();
    }
    let head: String = chars[..(n * 2 / 3)].iter().collect();
    let tail_start = chars.len().saturating_sub(n / 4);
    let tail: String = chars[tail_start..].iter().collect();
    format!("{}\n… (cut) …\n{}", head.trim_end(), tail.trim_start())
}

pub fn tool_summary(inp: &Value) -> String {
    let Some(obj) = inp.as_object() else {
        return String::new();
    };
    for key in [
        "command",
        "file_path",
        "path",
        "pattern",
        "url",
        "query",
        "description",
        "prompt",
    ] {
        if let Some(s) = obj.get(key).and_then(|v| v.as_str()) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return trimmed
                    .lines()
                    .next()
                    .unwrap_or("")
                    .chars()
                    .take(200)
                    .collect();
            }
        }
    }
    String::new()
}

fn flat_content(content: Option<&Value>) -> String {
    let Some(val) = content else {
        return String::new();
    };
    if let Some(s) = val.as_str() {
        return s.to_string();
    }
    if let Some(arr) = val.as_array() {
        let mut parts = Vec::new();
        for b in arr {
            if let Some(obj) = b.as_object() {
                if obj.get("type").and_then(|v| v.as_str()) == Some("text") {
                    parts.push(obj.get("text").and_then(|v| v.as_str()).unwrap_or(""));
                }
            }
        }
        return parts.join("\n");
    }
    String::new()
}

fn narration(block: &Map<String, Value>) -> String {
    let text = block
        .get("thinking")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if text.is_empty() {
        return String::new();
    }
    let Some(sig) = block.get("signature").and_then(|v| v.as_str()) else {
        return String::new();
    };
    let head_b64: String = sig.chars().take(64).collect();
    let pad = (4 - (head_b64.len() % 4)) % 4;
    let padded = format!("{head_b64}{}", "=".repeat(pad));
    let Ok(bytes) = B64_STD.decode(padded.as_bytes()) else {
        return String::new();
    };
    if bytes.windows(b"narration".len()).any(|w| w == b"narration") {
        text.to_string()
    } else {
        String::new()
    }
}

pub fn unpaste(text: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    // Backreferences are unsupported by Rust's linear-time `regex`, so parse tags explicitly.
    let _ = &RE;
    let mut cur = text.to_string();
    loop {
        let Some(start) = cur.find("<pasted_content id=\"") else {
            break;
        };
        let rest = &cur[start + "<pasted_content id=\"".len()..];
        let Some(id_end) = rest.find("\">\n") else {
            break;
        };
        let id = &rest[..id_end];
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_hexdigit()) {
            break;
        }
        let body_start = start + "<pasted_content id=\"".len() + id_end + "\">\n".len();
        let close_tag = format!("\n</pasted_content id=\"{id}\">");
        let Some(rel_close) = cur[body_start..].find(&close_tag) else {
            break;
        };
        let inner = cur[body_start..body_start + rel_close].to_string();
        let after = &cur[body_start + rel_close + close_tag.len()..];
        cur = format!("{}{}{}", &cur[..start], inner, after);
    }
    cur.trim().to_string()
}

fn reply_line_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"^\[In reply to ([^:\n]{1,80}): "(.*?)"\]\n"#).unwrap())
}

pub fn typed_event(typed: &str) -> Value {
    let cleaned = unpaste(typed);
    let mut ev = Map::new();
    ev.insert("t".to_string(), json!("user"));
    ev.insert("text".to_string(), json!(cut(&cleaned, 20000)));
    if cleaned.starts_with(HANDOFF_HEAD) {
        if let Some((ho, body)) = cleaned.split_once(HANDOFF_SEP) {
            if let Some(caps) = reply_line_re().captures(body) {
                let end = caps.get(0).unwrap().end();
                ev.insert(
                    "text".to_string(),
                    json!(cut(&format!("{ho}{HANDOFF_SEP}{}", &body[end..]), 20000)),
                );
                ev.insert("reply".to_string(), json!({ "who": &caps[1], "snip": &caps[2] }));
            }
            return Value::Object(ev);
        }
    }
    if let Some(caps) = reply_line_re().captures(&cleaned) {
        let end = caps.get(0).unwrap().end();
        ev.insert("text".to_string(), json!(cut(&cleaned[end..], 20000)));
        ev.insert("reply".to_string(), json!({ "who": &caps[1], "snip": &caps[2] }));
    }
    Value::Object(ev)
}

fn strip_ansi(text: &str) -> String {
    static ANSI_RE: OnceLock<Regex> = OnceLock::new();
    let re = ANSI_RE.get_or_init(|| Regex::new(r"\x1b\[[0-9;?]*[A-Za-z]").unwrap());
    re.replace_all(text, "").into_owned()
}

fn command_events(text: &str) -> Vec<Value> {
    let text = text.trim();
    static STDOUT_RE: OnceLock<Regex> = OnceLock::new();
    let out_re = STDOUT_RE.get_or_init(|| {
        Regex::new(r"(?s)^<local-command-stdout>(.*?)</local-command-stdout>").unwrap()
    });
    if let Some(c) = out_re.captures(text) {
        let said = strip_ansi(&c[1]).trim().to_string();
        return if said.is_empty() {
            Vec::new()
        } else {
            vec![json!({ "t": "cmdout", "text": cut(&said, KEEP_TEXT) })]
        };
    }
    if !(text.starts_with("<command-message>") || text.starts_with("<command-name>")) {
        return Vec::new();
    }
    static NAME_RE: OnceLock<Regex> = OnceLock::new();
    static ARGS_RE: OnceLock<Regex> = OnceLock::new();
    let nre = NAME_RE.get_or_init(|| Regex::new(r"<command-name>(/[^<]+)</command-name>").unwrap());
    let Some(ncap) = nre.captures(text) else {
        return Vec::new();
    };
    let are = ARGS_RE.get_or_init(|| Regex::new(r"(?s)<command-args>(.*?)</command-args>").unwrap());
    let args = are
        .captures(text)
        .map(|c| c[1].trim().to_string())
        .unwrap_or_default();
    let line = if args.is_empty() {
        ncap[1].to_string()
    } else {
        format!("{} {args}", &ncap[1])
    };
    vec![json!({ "t": "user", "text": cut(&line, 20000) })]
}

pub fn queue_text(content: Option<&Value>) -> String {
    let Some(val) = content else {
        return String::new();
    };
    if let Some(s) = val.as_str() {
        return s.to_string();
    }
    if let Some(arr) = val.as_array() {
        return arr
            .iter()
            .filter_map(|b| b.as_object()?.get("text").and_then(|v| v.as_str()))
            .collect::<Vec<_>>()
            .join("\n");
    }
    String::new()
}

pub fn task_stopped_notice(text: &str) -> Vec<Value> {
    if !text.contains("<task-notification>") {
        return Vec::new();
    }
    static STATUS_RE: OnceLock<Regex> = OnceLock::new();
    static SUM_RE: OnceLock<Regex> = OnceLock::new();
    static QUOTED_RE: OnceLock<Regex> = OnceLock::new();
    static ID_RE: OnceLock<Regex> = OnceLock::new();

    let sre = STATUS_RE.get_or_init(|| Regex::new(r"<status>\s*([^<\s]+)\s*</status>").unwrap());
    let Some(scap) = sre.captures(text) else {
        return Vec::new();
    };
    if !scap[1].eq_ignore_ascii_case("killed") {
        return Vec::new();
    }
    let sumre = SUM_RE.get_or_init(|| Regex::new(r"(?s)<summary>(.*?)</summary>").unwrap());
    let summary = sumre
        .captures(text)
        .map(|c| c[1].split_whitespace().collect::<Vec<_>>().join(" "))
        .unwrap_or_default();
    let qre = QUOTED_RE
        .get_or_init(|| Regex::new(r#"(?i)^Task\s+"(.*?)"\s+was\s+stopped\s+by\s+the\s+user\.?$"#).unwrap());
    let label = if let Some(q) = qre.captures(&summary) {
        let t = q[1].trim();
        if !t.is_empty() {
            t.to_string()
        } else {
            summary
        }
    } else if !summary.is_empty() {
        summary
    } else {
        let ire = ID_RE.get_or_init(|| Regex::new(r"<task-id>\s*([^<\s]+)\s*</task-id>").unwrap());
        ire.captures(text)
            .map(|c| c[1].to_string())
            .unwrap_or_default()
    };
    let msg = if label.is_empty() {
        "User stopped background task".to_string()
    } else {
        format!("User stopped background task: {label}")
    };
    vec![json!({ "t": "notice", "text": msg })]
}

pub fn starts_not_typed(s: &str) -> bool {
    NOT_TYPED_PREFIXES.iter().any(|p| s.starts_with(p))
}

/// Stable short key for a queued message (FNV-1a 64-bit, 12 hex chars).
pub fn queue_key(text: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")[..12].to_string()
}

/// Follow Claude Code's queue of lines typed while it works, one transcript
/// line at a time (Python's `queue_step`). Returns true when the line was a
/// `queue-operation`.
pub fn queue_step(queue: &mut Vec<String>, raw: &Value) -> bool {
    let Some(obj) = raw.as_object() else {
        return false;
    };
    if obj.get("type").and_then(|v| v.as_str()) != Some("queue-operation") {
        return false;
    }
    let op = obj.get("operation").and_then(|v| v.as_str()).unwrap_or("");
    let text = queue_text(obj.get("content"));
    match op {
        "enqueue" => queue.push(text),
        "dequeue" => {
            if !queue.is_empty() {
                queue.remove(0);
            }
        }
        "remove" | "popAll" => {
            if let Some(pos) = queue.iter().position(|x| x == &text) {
                queue.remove(pos);
            }
        }
        _ => {}
    }
    true
}

/// Translate one Claude stream-json event into chat history events.
pub fn translate(raw: &Value) -> Vec<Value> {
    let Some(obj) = raw.as_object() else {
        return Vec::new();
    };
    if obj
        .get("parent_tool_use_id")
        .is_some_and(|v| !v.is_null() && v.as_str() != Some(""))
    {
        return Vec::new();
    }
    let kind = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
    if kind == "stream_event" {
        let ev = obj.get("event").and_then(|v| v.as_object());
        let delta = ev.and_then(|e| e.get("delta")).and_then(|v| v.as_object());
        if ev.and_then(|e| e.get("type")).and_then(|v| v.as_str()) == Some("content_block_delta")
            && delta.and_then(|d| d.get("type")).and_then(|v| v.as_str()) == Some("text_delta")
        {
            let text = delta
                .and_then(|d| d.get("text"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            return vec![json!({ "t": "delta", "text": text })];
        }
        return Vec::new();
    }
    if kind == "assistant" {
        let mut out = Vec::new();
        if let Some(blocks) = obj
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(|c| c.as_array())
        {
            for block_val in blocks {
                let Some(block) = block_val.as_object() else {
                    continue;
                };
                match block.get("type").and_then(|v| v.as_str()) {
                    Some("text") => {
                        let txt = block.get("text").and_then(|v| v.as_str()).unwrap_or("");
                        if !txt.trim().is_empty() {
                            out.push(json!({ "t": "text", "text": txt }));
                        }
                    }
                    Some("thinking") => {
                        let note = narration(block);
                        if !note.is_empty() {
                            out.push(json!({ "t": "text", "text": note, "note": true }));
                        }
                    }
                    Some("tool_use") => {
                        let inp = block.get("input").unwrap_or(&Value::Null);
                        let detail_json = serde_json::to_string_pretty(inp).unwrap_or_default();
                        out.push(json!({
                            "t": "tool",
                            "id": block.get("id").cloned().unwrap_or(Value::Null),
                            "name": block.get("name").and_then(|v| v.as_str()).unwrap_or("tool"),
                            "summary": tool_summary(inp),
                            "detail": cut(&detail_json, KEEP_TEXT),
                        }));
                    }
                    _ => {}
                }
            }
        }
        return out;
    }
    if kind == "user" {
        let mut out = Vec::new();
        if let Some(blocks) = obj
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(|c| c.as_array())
        {
            for block_val in blocks {
                let Some(block) = block_val.as_object() else {
                    continue;
                };
                if block.get("type").and_then(|v| v.as_str()) == Some("tool_result") {
                    out.push(json!({
                        "t": "result",
                        "id": block.get("tool_use_id").cloned().unwrap_or(Value::Null),
                        "text": cut(&flat_content(block.get("content")), KEEP_TEXT),
                        "error": block.get("is_error").and_then(|v| v.as_bool()).unwrap_or(false),
                    }));
                }
            }
        }
        return out;
    }
    if kind == "result" {
        return vec![json!({
            "t": "done",
            "error": obj.get("is_error").and_then(|v| v.as_bool()).unwrap_or(false),
            "cost": obj.get("total_cost_usd").cloned().unwrap_or(Value::Null),
            "ms": obj.get("duration_ms").cloned().unwrap_or(Value::Null),
        })];
    }
    Vec::new()
}

/// Extract permission request `(request_id, tool_name, input, suggestions, tool_use_id)`.
pub fn ask_of(raw: &Value) -> Option<(String, String, Value, Value, Option<String>)> {
    let obj = raw.as_object()?;
    if obj.get("type").and_then(|v| v.as_str()) != Some("control_request") {
        return None;
    }
    let req = obj.get("request")?.as_object()?;
    if req.get("subtype").and_then(|v| v.as_str()) != Some("can_use_tool") {
        return None;
    }
    let rid = obj.get("request_id").and_then(|v| v.as_str())?;
    if rid.is_empty() {
        return None;
    }
    let tool = req
        .get("tool_name")
        .and_then(|v| v.as_str())
        .unwrap_or("tool")
        .to_string();
    let inp = req
        .get("input")
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}));
    let suggestions = req
        .get("permission_suggestions")
        .cloned()
        .unwrap_or_else(|| json!([]));
    let use_id = req
        .get("tool_use_id")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    Some((rid.to_string(), tool, inp, suggestions, use_id))
}

/// Translate one line from a Claude transcript file (`_transcript_events`).
pub fn claude_transcript_events(raw: &Value) -> Vec<Value> {
    let Some(obj) = raw.as_object() else {
        return Vec::new();
    };
    if obj.get("isSidechain").and_then(|v| v.as_bool()).unwrap_or(false)
        || obj.get("isMeta").and_then(|v| v.as_bool()).unwrap_or(false)
        || obj.get("isCompactSummary").and_then(|v| v.as_bool()).unwrap_or(false)
    {
        return Vec::new();
    }
    let kind = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
    if kind == "queue-operation" {
        if obj.get("operation").and_then(|v| v.as_str()) == Some("enqueue") {
            return task_stopped_notice(&queue_text(obj.get("content")));
        }
        return Vec::new();
    }
    if kind == "attachment" {
        if let Some(a) = obj.get("attachment").and_then(|v| v.as_object()) {
            let typed = a.get("prompt").and_then(|v| v.as_str()).unwrap_or("");
            if a.get("type").and_then(|v| v.as_str()) == Some("queued_command")
                && a.get("commandMode").and_then(|v| v.as_str()) == Some("prompt")
                && a.get("origin")
                    .and_then(|o| o.get("kind"))
                    .and_then(|v| v.as_str())
                    == Some("human")
                && !typed.trim().is_empty()
                && !starts_not_typed(typed.trim_start())
            {
                let mut ev = typed_event(typed.trim());
                if let Some(m) = ev.as_object_mut() {
                    m.insert("queued".to_string(), json!(true));
                }
                return vec![ev];
            }
        }
        return Vec::new();
    }
    if kind == "system" && obj.get("subtype").and_then(|v| v.as_str()) == Some("local_command") {
        let text = obj.get("content").and_then(|v| v.as_str()).unwrap_or("");
        return command_events(text);
    }
    if kind != "user" {
        return translate(raw);
    }
    let content = obj.get("message").and_then(|m| m.get("content"));
    let typed = match content {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|b| {
                let bo = b.as_object()?;
                (bo.get("type").and_then(|v| v.as_str()) == Some("text"))
                    .then(|| bo.get("text").and_then(|v| v.as_str()).unwrap_or(""))
            })
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_string(),
        _ => return Vec::new(),
    };
    let mut out = translate(raw);
    if typed.starts_with("<command-message>") || typed.starts_with("<command-name>") {
        let mut cmds = command_events(&typed);
        cmds.extend(out);
        return cmds;
    }
    if !typed.is_empty() && !starts_not_typed(&typed) {
        out.insert(0, typed_event(&typed));
    }
    out
}

/// Translate one line from a Codex rollout JSONL file (`codex_events`).
pub fn codex_events(raw: &Value) -> Vec<Value> {
    let Some(obj) = raw.as_object() else {
        return Vec::new();
    };
    if obj.get("type").and_then(|v| v.as_str()) != Some("event_msg") {
        return Vec::new();
    }
    let Some(p) = obj.get("payload").and_then(|v| v.as_object()) else {
        return Vec::new();
    };
    let pt = p.get("type").and_then(|v| v.as_str()).unwrap_or("");
    if pt == "turn_aborted" {
        return vec![json!({ "t": "notice", "text": "Interrupted." })];
    }
    if pt != "item_completed" {
        return Vec::new();
    }
    let Some(item) = p.get("item").and_then(|v| v.as_object()) else {
        return Vec::new();
    };
    let kind = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
    let iid = item.get("id").and_then(|v| v.as_str()).unwrap_or("");
    match kind {
        "UserMessage" | "AgentMessage" => {
            let text = item
                .get("content")
                .and_then(|c| c.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|c| {
                            let co = c.as_object()?;
                            matches!(
                                co.get("type").and_then(|v| v.as_str()),
                                Some("text" | "Text")
                            )
                            .then(|| co.get("text").and_then(|v| v.as_str()).unwrap_or(""))
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                        .trim()
                        .to_string()
                })
                .unwrap_or_default();
            if text.is_empty() {
                return Vec::new();
            }
            if kind == "UserMessage" {
                vec![typed_event(&text)]
            } else {
                vec![json!({ "t": "text", "text": text })]
            }
        }
        "CommandExecution" => {
            let cmd = match item.get("command") {
                Some(Value::Array(arr)) => {
                    let strs: Vec<&str> = arr.iter().filter_map(|v| v.as_str()).collect();
                    if strs.len() == 3 && matches!(strs[1], "-lc" | "-c") {
                        strs[2].to_string()
                    } else {
                        strs.join(" ")
                    }
                }
                Some(Value::String(s)) => s.clone(),
                _ => String::new(),
            };
            let failed = item
                .get("exit_code")
                .and_then(|v| v.as_i64())
                .is_some_and(|code| code != 0)
                || item.get("status").and_then(|v| v.as_str()) == Some("failed");
            let out_txt = item
                .get("aggregated_output")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            vec![
                json!({
                    "t": "tool",
                    "id": iid,
                    "name": "Bash",
                    "summary": tool_summary(&json!({ "command": cmd })),
                    "detail": cut(&cmd, KEEP_TEXT),
                }),
                json!({
                    "t": "result",
                    "id": iid,
                    "text": cut(out_txt, KEEP_TEXT),
                    "error": failed,
                }),
            ]
        }
        "FileChange" => {
            let mut summary_keys = Vec::new();
            let mut diffs = Vec::new();
            if let Some(changes) = item.get("changes").and_then(|v| v.as_object()) {
                for (path, c) in changes {
                    summary_keys.push(path.as_str());
                    let ud = c
                        .as_object()
                        .and_then(|m| m.get("unified_diff"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    diffs.push(format!("{path}\n{ud}"));
                }
            }
            let summary: String = summary_keys.join(", ").chars().take(200).collect();
            vec![json!({
                "t": "tool",
                "id": iid,
                "name": "Edit",
                "summary": summary,
                "detail": cut(&diffs.join("\n"), KEEP_TEXT),
            })]
        }
        "Extension" if item.get("kind").and_then(|v| v.as_str()) == Some("web.search") => {
            let q: String = item
                .get("query")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .chars()
                .take(200)
                .collect();
            vec![json!({ "t": "tool", "id": iid, "name": "WebSearch", "summary": q, "detail": "" })]
        }
        _ => Vec::new(),
    }
}

fn grok_tool_name(kind: &str, title: &str) -> String {
    match kind {
        "read" => "Read",
        "execute" => "Bash",
        "edit" => "Edit",
        "write" => "Write",
        "search" => "Grep",
        "list" => "LS",
        "web_fetch" => "WebFetch",
        "task" => "Agent",
        "plan" => "TodoWrite",
        _ => title,
    }
    .to_string()
}

fn grok_result(u: &Map<String, Value>) -> String {
    let mut out = Vec::new();
    if let Some(arr) = u.get("content").and_then(|v| v.as_array()) {
        for b in arr {
            let Some(bo) = b.as_object() else {
                continue;
            };
            let btype = bo.get("type").and_then(|v| v.as_str()).unwrap_or("");
            if btype == "content" {
                if let Some(inner) = bo.get("content").and_then(|v| v.as_object()) {
                    if inner.get("type").and_then(|v| v.as_str()) == Some("text") {
                        out.push(
                            inner
                                .get("text")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string(),
                        );
                    }
                }
            } else if btype == "diff" {
                let path = bo.get("path").and_then(|v| v.as_str()).unwrap_or("");
                let old = bo.get("oldText").and_then(|v| v.as_str()).unwrap_or("");
                let new = bo.get("newText").and_then(|v| v.as_str()).unwrap_or("");
                let mut d = format!("--- {path}\n+++ {path}\n");
                for ln in old.lines() {
                    d.push_str(&format!("-{ln}\n"));
                }
                for ln in new.lines() {
                    d.push_str(&format!("+{ln}\n"));
                }
                out.push(d);
            }
        }
    }
    if out.is_empty() {
        if let Some(raw) = u.get("rawOutput").and_then(|v| v.as_object()) {
            let got = raw
                .get("Content")
                .or_else(|| raw.get("Result"))
                .and_then(|v| v.as_object());
            let action = raw.get("action").and_then(|v| v.as_object());
            let cands = [
                got.and_then(|g| g.get("content")).and_then(|v| v.as_str()).map(str::to_string),
                got.and_then(|g| g.get("output")).and_then(|v| v.as_str()).map(str::to_string),
                got.and_then(|g| g.get("message")).and_then(|v| v.as_str()).map(str::to_string),
                raw.get("NotFound").and_then(|v| v.as_str()).map(str::to_string),
                raw.get("output_for_prompt").and_then(|v| v.as_str()).map(str::to_string),
                action.and_then(|a| {
                    let q = a.get("query").and_then(|v| v.as_str())?;
                    let mut lines = vec![q.to_string()];
                    if let Some(srcs) = a.get("sources").and_then(|v| v.as_array()) {
                        for x in srcs {
                            if let Some(u) = x.as_object().and_then(|m| m.get("url")).and_then(|v| v.as_str()) {
                                lines.push(u.to_string());
                            }
                        }
                    }
                    Some(lines.join("\n"))
                }),
                raw.get("exit_code")
                    .and_then(|v| v.as_i64())
                    .filter(|&c| c != 0)
                    .map(|c| format!("exit code {c}")),
            ];
            for s in cands.into_iter().flatten() {
                if !s.trim().is_empty() {
                    out.push(s);
                    break;
                }
            }
        }
    }
    out.join("\n").trim().to_string()
}

/// Translate one line from a Grok `updates.jsonl` session file (`grok_events`).
pub fn grok_events(raw: &Value) -> Vec<Value> {
    let Some(obj) = raw.as_object() else {
        return Vec::new();
    };
    if !matches!(
        obj.get("method").and_then(|v| v.as_str()),
        Some("session/update" | "_x.ai/session/update")
    ) {
        return Vec::new();
    }
    let Some(u) = obj
        .get("params")
        .and_then(|p| p.get("update"))
        .and_then(|u| u.as_object())
    else {
        return Vec::new();
    };
    let kind = u.get("sessionUpdate").and_then(|v| v.as_str()).unwrap_or("");
    let text = u
        .get("content")
        .and_then(|v| v.as_object())
        .filter(|c| c.get("type").and_then(|v| v.as_str()) == Some("text"))
        .and_then(|c| c.get("text"))
        .and_then(|v| v.as_str());

    match kind {
        "user_message_chunk" => {
            let Some(t) = text else {
                return Vec::new();
            };
            let hidden = u
                .get("_meta")
                .and_then(|m| m.get("hideFromScrollback"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if t.trim().is_empty() || hidden || starts_not_typed(t.trim_start()) {
                return Vec::new();
            }
            vec![typed_event(t.trim())]
        }
        "agent_message_chunk" => {
            if let Some(t) = text.filter(|s| !s.trim().is_empty()) {
                vec![json!({ "t": "text", "text": t })]
            } else {
                Vec::new()
            }
        }
        "tool_call" => {
            let inp = u
                .get("rawInput")
                .filter(|v| v.is_object())
                .cloned()
                .unwrap_or_else(|| json!({}));
            let tkind = u
                .get("_meta")
                .and_then(|m| m.get("x.ai/tool"))
                .and_then(|t| t.get("kind"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let title = u.get("title").and_then(|v| v.as_str()).unwrap_or("tool");
            let mut summary = tool_summary(&inp);
            if summary.is_empty() {
                summary = inp
                    .get("target_file")
                    .or_else(|| inp.get("target_directory"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
            }
            let detail_json = serde_json::to_string_pretty(&inp).unwrap_or_default();
            vec![json!({
                "t": "tool",
                "id": u.get("toolCallId").cloned().unwrap_or(Value::Null),
                "name": grok_tool_name(tkind, title),
                "summary": summary,
                "detail": cut(&detail_json, KEEP_TEXT),
            })]
        }
        "tool_call_update" => {
            let st = u.get("status").and_then(|v| v.as_str()).unwrap_or("");
            if !matches!(st, "completed" | "failed") {
                return Vec::new();
            }
            vec![json!({
                "t": "result",
                "id": u.get("toolCallId").cloned().unwrap_or(Value::Null),
                "text": cut(&grok_result(u), KEEP_TEXT),
                "error": st == "failed",
            })]
        }
        "turn_completed" => match u.get("stop_reason").and_then(|v| v.as_str()) {
            Some("error") => {
                let res = u
                    .get("agent_result")
                    .and_then(|v| v.as_str())
                    .unwrap_or("an error");
                vec![json!({ "t": "error", "text": format!("Grok stopped: {res}") })]
            }
            Some("cancelled" | "interrupted") => {
                vec![json!({ "t": "notice", "text": "Interrupted." })]
            }
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

fn agy_tool_name(raw: &str) -> &str {
    match raw {
        "run_command" => "Bash",
        "read_file" | "view_file" => "Read",
        "edit_file" | "replace_file_content" | "multi_replace_file_content" => "Edit",
        "write_file" | "write_to_file" => "Write",
        "grep_search" => "Grep",
        "find_by_name" | "list_dir" => "LS",
        "search_web" => "WebSearch",
        "read_url_content" => "WebFetch",
        _ => raw,
    }
}

fn agy_args(val: Option<&Value>) -> Map<String, Value> {
    let mut out = Map::new();
    let Some(obj) = val.and_then(|v| v.as_object()) else {
        return out;
    };
    for (k, v) in obj {
        if let Some(s) = v.as_str() {
            if let Ok(parsed) = serde_json::from_str::<Value>(s) {
                out.insert(k.clone(), parsed);
                continue;
            }
        }
        out.insert(k.clone(), v.clone());
    }
    out
}

/// Translate one line from an Antigravity transcript (`agy_events`).
pub fn agy_events(raw: &Value) -> Vec<Value> {
    static ASKED_RE: OnceLock<Regex> = OnceLock::new();
    static STAMP_RE: OnceLock<Regex> = OnceLock::new();

    let Some(obj) = raw.as_object() else {
        return Vec::new();
    };
    let kind = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
    let step = obj.get("step_index").and_then(|v| v.as_u64());
    let text = obj.get("content").and_then(|v| v.as_str()).unwrap_or("");

    if kind == "USER_INPUT" {
        let are = ASKED_RE
            .get_or_init(|| Regex::new(r"(?s)<USER_REQUEST>\n?(.*?)\n?</USER_REQUEST>").unwrap());
        let mut typed = are
            .captures(text)
            .map(|c| c[1].trim().to_string())
            .unwrap_or_else(|| text.trim().to_string());
        if starts_not_typed(&typed) {
            return Vec::new();
        }
        if let Some(media) = obj.get("media").and_then(|v| v.as_array()) {
            let extra: Vec<&str> = media
                .iter()
                .filter_map(|m| m.as_object()?.get("uri").and_then(|v| v.as_str()))
                .map(str::trim)
                .filter(|u| !u.is_empty() && !typed.contains(u))
                .collect();
            if !extra.is_empty() {
                if typed.is_empty() {
                    typed = extra.join("\n");
                } else {
                    typed = format!("{typed}\n{}", extra.join("\n"));
                }
            }
        }
        return if typed.is_empty() {
            Vec::new()
        } else {
            vec![typed_event(&typed)]
        };
    }

    if kind == "PLANNER_RESPONSE" {
        let mut out = if !text.trim().is_empty() {
            vec![json!({ "t": "text", "text": text })]
        } else {
            Vec::new()
        };
        if let Some(calls) = obj.get("tool_calls").and_then(|v| v.as_array()) {
            let Some(step_idx) = step else {
                return out;
            };
            for (i, call_val) in calls.iter().enumerate() {
                let Some(call) = call_val.as_object() else {
                    continue;
                };
                let mut args = agy_args(call.get("args"));
                let raw_name = call.get("name").and_then(|v| v.as_str()).unwrap_or("tool");
                let name = agy_tool_name(raw_name);
                let what = [
                    "CommandLine",
                    "AbsolutePath",
                    "Path",
                    "TargetFile",
                    "DirectoryPath",
                    "SearchPath",
                    "Url",
                    "query",
                    "Query",
                    "Pattern",
                    "Prompt",
                    "toolSummary",
                ]
                .iter()
                .find_map(|k| {
                    args.get(*k)
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                })
                .unwrap_or_default();
                if FILE_TOOLS.contains(&name) {
                    args.insert("file_path".to_string(), json!(what));
                }
                let summary: String = what
                    .trim()
                    .lines()
                    .next()
                    .unwrap_or("")
                    .chars()
                    .take(200)
                    .collect();
                let detail = if name == "Bash" && !what.is_empty() {
                    let cmd = args
                        .get("CommandLine")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    cut(cmd, KEEP_TEXT)
                } else {
                    let s = serde_json::to_string_pretty(&Value::Object(args)).unwrap_or_default();
                    cut(&s, KEEP_TEXT)
                };
                out.push(json!({
                    "t": "tool",
                    "id": (step_idx + 1 + i as u64).to_string(),
                    "name": name,
                    "summary": summary,
                    "detail": detail,
                }));
            }
        }
        return out;
    }

    if kind == "GENERIC" {
        let Some(step_idx) = step else {
            return Vec::new();
        };
        let failed = matches!(
            obj.get("status").and_then(|v| v.as_str()),
            Some("ERROR" | "INVALID")
        );
        let sre = STAMP_RE
            .get_or_init(|| Regex::new(r"^(?:(?:Created|Completed) At: [^\n]*\n)+").unwrap());
        let mut said = sre.replace(text, "").trim().to_string();
        if failed {
            if let Some(err) = obj.get("error").and_then(|v| v.as_str()) {
                said = err.to_string();
            }
        }
        return vec![json!({
            "t": "result",
            "id": step_idx.to_string(),
            "text": cut(&said, KEEP_TEXT),
            "error": failed,
        })];
    }

    if kind == "ERROR_MESSAGE" {
        let why = obj
            .get("error")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| if text.is_empty() { "an error" } else { text })
            .trim();
        if why.starts_with("The stream was interrupted") {
            return vec![json!({ "t": "notice", "text": "Interrupted." })];
        }
        let first_line: String = why.lines().next().unwrap_or("").chars().take(300).collect();
        return vec![json!({ "t": "notice", "text": format!("Antigravity: {first_line}") })];
    }

    Vec::new()
}

pub fn transcript_events(raw: &Value, cli: &str) -> Vec<Value> {
    match cli {
        "codex" => codex_events(raw),
        "grok" => grok_events(raw),
        "agy" => agy_events(raw),
        _ => claude_transcript_events(raw),
    }
}

/// The model a transcript line names: a Claude reply, a Codex turn, a Grok
/// prompt or an Antigravity model step (Python's raw_model).
pub fn raw_model(raw: &Value) -> Option<String> {
    let said = match raw.get("type").and_then(Value::as_str) {
        Some("assistant") => raw.get("message").and_then(|m| m.get("model")),
        _ if raw.get("method").and_then(Value::as_str) == Some("session/update") => {
            // Grok: each prompt names it
            let u = raw.get("params").and_then(|p| p.get("update"));
            u.filter(|u| u.get("sessionUpdate").and_then(Value::as_str) == Some("user_message_chunk"))
                .and_then(|u| u.get("_meta"))
                .and_then(|m| m.get("modelId"))
        }
        Some("turn_context") => raw.get("payload").and_then(|p| p.get("model")),
        Some("PLANNER_RESPONSE") => raw.get("model"),
        _ => None,
    }?;
    said.as_str().filter(|s| !s.is_empty() && !s.starts_with('<')).map(str::to_string)
}

/// The model that answered last in a transcript, read from its last
/// `tail` bytes (Python's transcript_model), or None.
pub fn transcript_model(path: &std::path::Path, tail: u64) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let size = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(size.saturating_sub(tail))).ok()?;
    let mut data = Vec::new();
    f.read_to_end(&mut data).ok()?;
    data.split(|&b| b == b'\n')
        .rev()
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .find_map(|raw| raw_model(&raw))
}

pub fn has_unanswered_user(events: &[Value]) -> bool {
    for e in events.iter().rev() {
        let t = e.get("t").and_then(|v| v.as_str()).unwrap_or("");
        if !matches!(t, "user" | "text") {
            continue;
        }
        let raw_txt = e.get("text").and_then(|v| v.as_str()).unwrap_or("").trim();
        let text = if raw_txt.starts_with(HANDOFF_HEAD) {
            if t == "user" {
                raw_txt
                    .split_once(HANDOFF_SEP)
                    .map(|(_, b)| b.trim())
                    .unwrap_or("")
            } else {
                ""
            }
        } else {
            raw_txt
        };
        if !text.is_empty() {
            return t == "user";
        }
    }
    false
}

pub fn handoff_text(
    events: &[Value],
    frm: &str,
    to: &str,
    since: u64,
    resumed: bool,
    unanswered: bool,
) -> Option<String> {
    let switch_of = |e: &Value| -> Option<(String, String)> {
        if e.get("t").and_then(|v| v.as_str()) != Some("notice") {
            return None;
        }
        let sw = e.get("switch")?.as_array()?;
        if sw.len() != 2 {
            return None;
        }
        Some((sw[0].as_str()?.to_string(), sw[1].as_str()?.to_string()))
    };

    let mut ai_now = events
        .iter()
        .find_map(switch_of)
        .map(|(old, _)| old)
        .unwrap_or_else(|| frm.to_string());
    let mut rows: Vec<(u64, String, String, String)> = Vec::new();
    for e in events {
        if let Some((_, next)) = switch_of(e) {
            ai_now = next;
            continue;
        }
        let t = e.get("t").and_then(|v| v.as_str()).unwrap_or("");
        if !matches!(t, "user" | "text") {
            continue;
        }
        let raw_txt = e.get("text").and_then(|v| v.as_str()).unwrap_or("").trim();
        let text = if raw_txt.starts_with(HANDOFF_HEAD) {
            if t == "user" {
                raw_txt
                    .split_once(HANDOFF_SEP)
                    .map(|(_, b)| b.trim())
                    .unwrap_or("")
            } else {
                ""
            }
        } else {
            raw_txt
        };
        if !text.is_empty() {
            let who = if t == "user" {
                "Me".to_string()
            } else {
                ai_label(&ai_now).to_string()
            };
            rows.push((
                e.get("seq").and_then(|v| v.as_u64()).unwrap_or(0),
                who,
                t.to_string(),
                text.to_string(),
            ));
        }
    }

    let recent: Vec<&(u64, String, String, String)> =
        rows.iter().filter(|r| r.0 > since).collect();
    if recent.is_empty() {
        return None;
    }
    let last_mine_seq = recent.iter().rev().find(|r| r.2 == "user").map(|r| r.0);
    let mut picked: Vec<(u64, String, String)> = Vec::new();
    let mut used = 0usize;
    for r in recent.iter().rev() {
        let cap = if Some(r.0) == last_mine_seq {
            HANDOFF_LAST
        } else {
            HANDOFF_EACH
        };
        let body = middle_cut(&r.3, cap);
        let blen = body.chars().count();
        if !picked.is_empty() && used + blen > HANDOFF_CHARS {
            break;
        }
        used += blen;
        picked.push((r.0, r.1.clone(), body));
    }
    picked.reverse();

    let first_mine = rows.iter().find(|r| r.2 == "user");
    let left_out = recent.len() - picked.len();
    let old = ai_label(frm);
    let new = ai_label(to);
    let head = if resumed {
        format!(
            "{HANDOFF_HEAD} {old} → {new}. You are back in this conversation. \
             While you were away I talked with other AIs; here is what was said since \
             (tool calls left out)."
        )
    } else {
        format!(
            "{HANDOFF_HEAD} {old} → {new}. You take over this conversation from \
             {old}, in the same folder. Here is what was said (tool calls left out)."
        )
    };
    let mut parts = vec![head];
    if !resumed {
        if let Some(first) = first_mine {
            if first.0 < picked[0].0 {
                parts.push(format!(
                    "## My first message\n{}",
                    middle_cut(&first.3, HANDOFF_EACH)
                ));
            }
        }
    }
    parts.push(if left_out > 0 {
        format!("## The last messages ({left_out} older ones left out)")
    } else {
        "## The last messages".to_string()
    });
    for (_seq, who, body) in picked {
        parts.push(format!("**{who}:** {body}"));
    }
    parts.push(
        if unanswered {
            "My last message has no answer yet; please answer it now."
        } else {
            "Use this context to answer the message below."
        }
        .to_string(),
    );
    Some(parts.join("\n\n"))
}

/// `pcs`: the user's other computers. "@pc/name" is a tab on one of them;
/// with any other word before the slash it is no name ("@types/node: ...").
fn header_targets(line: &str, pcs: &[String]) -> Option<Vec<String>> {
    // Match `^ \s* (@name (sep @name)*) \s* [:：]` where @name is not followed by
    // `.`/`/`/`\`+non-space or more identifier chars.
    let s = line.trim_start();
    if !s.starts_with('@') {
        return None;
    }
    let mut rest = s;
    let mut targets = Vec::new();
    loop {
        if !rest.starts_with('@') {
            return None;
        }
        rest = &rest[1..];
        let name_end = rest
            .char_indices()
            .find(|&(_, c)| !(c.is_alphanumeric() || c == '_' || c == '-'))
            .map(|(i, _)| i)
            .unwrap_or(rest.len());
        if name_end == 0 {
            return None;
        }
        let mut name = rest[..name_end].to_lowercase(); // Unicode, as Python's .lower()
        rest = &rest[name_end..];
        if pcs.contains(&name) {
            if let Some(there) = rest.strip_prefix('/') {
                let end = there.find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '-')).unwrap_or(there.len());
                if end > 0 {
                    name = format!("{name}/{}", there[..end].to_lowercase());
                    rest = &there[end..];
                }
            }
        }
        if let Some(next) = rest.chars().next() {
            if matches!(next, '.' | '/' | '\\') {
                let after_sep = &rest[next.len_utf8()..];
                if after_sep.chars().next().is_some_and(|c| !c.is_whitespace()) {
                    return None;
                }
            }
        }
        targets.push(name);
        // Skip optional separators (whitespace, commas) before next @ or colon.
        let mut saw_space_or_comma = false;
        while let Some(c) = rest.chars().next() {
            if c.is_whitespace() || matches!(c, ',' | '，' | '、') {
                saw_space_or_comma = true;
                rest = &rest[c.len_utf8()..];
            } else {
                break;
            }
        }
        if rest.starts_with(':') || rest.starts_with('：') {
            return Some(targets);
        }
        if !(saw_space_or_comma && rest.starts_with('@')) {
            return None;
        }
    }
}

pub fn mentions(text: &str) -> Vec<String> {
    mentions_on(text, &[])
}

/// `mentions`, with the tabs on the computers `pcs` as "pc/name".
pub fn mentions_on(text: &str, pcs: &[String]) -> Vec<String> {
    let mut named = Vec::new();
    let mut seen = HashSet::new();
    let mut in_code = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            in_code = !in_code;
            continue;
        }
        if in_code {
            continue;
        }
        if let Some(targets) = header_targets(line, pcs) {
            for t in targets {
                if seen.insert(t.clone()) {
                    named.push(t);
                }
            }
        }
    }
    named
}

pub fn mention_body(text: &str, name: &str) -> String {
    mention_body_on(text, name, &[])
}

pub fn mention_body_on(text: &str, name: &str, pcs: &[String]) -> String {
    let want = name.to_ascii_lowercase();
    let mut in_code = false;
    let mut pre = Vec::new();
    let mut out = Vec::new();
    let mut seen = false;
    let mut active = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            in_code = !in_code;
        } else if !in_code {
            if let Some(targets) = header_targets(line, pcs) {
                seen = true;
                active = targets.iter().any(|t| t == &want);
            }
        }
        if !seen {
            pre.push(line);
        } else if active {
            out.push(line);
        }
    }
    if out.is_empty() {
        return text.to_string();
    }
    let intro_raw = pre.join("\n");
    let intro = middle_cut(intro_raw.trim(), 600);
    let body = out.join("\n").trim().to_string();
    if intro.is_empty() {
        body
    } else {
        format!("{intro}\n{body}")
    }
}

pub fn slug(text: &str) -> String {
    let lower = text.to_lowercase(); // Unicode, as Python's .lower()
    let mapped: String = lower
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .collect();
    let parts: Vec<&str> = mapped.split('-').filter(|p| !p.is_empty()).collect();
    let joined: String = parts.join("-").chars().take(40).collect();
    if joined.is_empty() {
        "chat".to_string()
    } else {
        joined
    }
}

pub fn quoted(reply: Option<&Value>, text: &str) -> String {
    let Some(r) = reply.and_then(|v| v.as_object()) else {
        return text.to_string();
    };
    let who = r.get("who").and_then(|v| v.as_str()).unwrap_or("Claude");
    let snip: String = r
        .get("snip")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(140)
        .collect();
    format!("[In reply to {who}: \"{snip}\"]\n{text}")
}

/// The skills the tab's AI was told it has, as `[{"name", "description"}]`
/// (Python's transcript_skills). Claude: its `skill_listing` attachments
/// (the last full one, then the ones added after). Codex: the "Available
/// skills" list in its instructions. Read-only; a missing file gives [].
pub fn transcript_skills(path: &std::path::Path, cli: &str) -> Vec<Value> {
    static SKILL_LINE: OnceLock<Regex> = OnceLock::new();
    static CODEX_HEAD: OnceLock<Regex> = OnceLock::new();
    static FILE_NOTE: OnceLock<Regex> = OnceLock::new();
    let line_re = SKILL_LINE.get_or_init(|| Regex::new(r"(?m)^- ([^\s:][^:\n]*?): (.*)$").unwrap());
    let head = CODEX_HEAD.get_or_init(|| Regex::new(r"(?m)^### Available skills[ \t]*$").unwrap());
    let note = FILE_NOTE.get_or_init(|| Regex::new(r"\s*\(file: [^)]*\)\s*$").unwrap());
    let Ok(data) = std::fs::read(path) else {
        return Vec::new();
    };
    let want: &[u8] = if cli == "claude" { b"skill_listing" } else { b"### Available skills" };
    // name -> description, in the order Python's dict keeps them
    let mut skills: Vec<(String, String)> = Vec::new();
    let put = |skills: &mut Vec<(String, String)>, name: String, desc: String| {
        match skills.iter_mut().find(|(n, _)| *n == name) {
            Some(slot) => slot.1 = desc,
            None => skills.push((name, desc)),
        }
    };
    for line in data.split(|&b| b == b'\n') {
        if !line.windows(want.len()).any(|w| w == want) {
            continue;
        }
        let Ok(raw) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        if cli == "claude" {
            let a = raw.get("attachment").cloned().unwrap_or(Value::Null);
            if a.get("type").and_then(|v| v.as_str()) != Some("skill_listing") {
                continue;
            }
            if a.get("isInitial").and_then(|v| v.as_bool()) == Some(true) {
                skills.clear();
            }
            let content = a.get("content").and_then(|v| v.as_str()).unwrap_or("");
            let mut said: Vec<(String, String)> = Vec::new();
            for c in line_re.captures_iter(content) {
                put(&mut said, c[1].to_string(), c[2].to_string());
            }
            let names: Vec<String> = match a.get("names").and_then(|v| v.as_array()).filter(|n| !n.is_empty()) {
                Some(list) => list.iter().filter_map(|v| v.as_str().map(str::to_string)).collect(),
                None => said.iter().map(|(n, _)| n.clone()).collect(),
            };
            for name in names {
                let desc = said.iter().find(|(n, _)| *n == name).map(|(_, d)| d.clone()).unwrap_or_default();
                put(&mut skills, name, desc);
            }
        } else {
            let blocks = raw.get("payload").and_then(|p| p.get("content")).and_then(|v| v.as_array());
            for block in blocks.into_iter().flatten() {
                let body = block.get("text").and_then(|v| v.as_str()).unwrap_or("");
                let Some(last) = head.find_iter(body).last() else {
                    continue;
                };
                let tail = &body[last.end()..];
                let part = tail.split_once("\n### ").map(|(a, _)| a).unwrap_or(tail);
                skills.clear();
                for c in line_re.captures_iter(part) {
                    put(&mut skills, c[1].to_string(), note.replace(&c[2], "").into_owned());
                }
            }
        }
    }
    skills
        .into_iter()
        .map(|(name, desc)| json!({ "name": name, "description": desc.chars().take(300).collect::<String>() }))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_model_is_read_from_each_ais_transcript_lines() {
        let claude = json!({ "type": "assistant", "message": { "model": "claude-opus-5-5", "content": [] } });
        let synthetic = json!({ "type": "assistant", "message": { "model": "<synthetic>" } });
        let codex = json!({ "type": "turn_context", "payload": { "model": "gpt-5.6-luna" } });
        let grok = json!({ "method": "session/update", "params": { "update": {
            "sessionUpdate": "user_message_chunk", "_meta": { "modelId": "grok-4.8" } } } });
        let grok_other = json!({ "method": "session/update", "params": { "update": {
            "sessionUpdate": "agent_message_chunk", "_meta": { "modelId": "grok-x" } } } });
        let agy = json!({ "type": "PLANNER_RESPONSE", "model": "gemini-4-neon" });
        assert_eq!(raw_model(&claude).as_deref(), Some("claude-opus-5-5"));
        assert_eq!(raw_model(&synthetic), None);
        assert_eq!(raw_model(&codex).as_deref(), Some("gpt-5.6-luna"));
        assert_eq!(raw_model(&grok).as_deref(), Some("grok-4.8"));
        assert_eq!(raw_model(&grok_other), None);
        assert_eq!(raw_model(&agy).as_deref(), Some("gemini-4-neon"));
        assert_eq!(raw_model(&json!({ "type": "user" })), None);

        // the last one in the file wins, and a line cut in half is skipped
        let dir = std::env::temp_dir().join(format!("tabit-model-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.jsonl");
        std::fs::write(&path, format!("{claude}\n{}\n{synthetic}\n{{\"type\":\"user\"}}\n", json!({
            "type": "assistant", "message": { "model": "claude-sonnet-5" } }))).unwrap();
        assert_eq!(transcript_model(&path, 1 << 20).as_deref(), Some("claude-sonnet-5"));
        assert_eq!(transcript_model(&dir.join("none.jsonl"), 1 << 20), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn queue_step_tracks_enqueue_dequeue_remove_and_pop_all() {
        let mut q = Vec::new();
        assert!(!queue_step(&mut q, &json!({ "type": "assistant" })));
        assert!(queue_step(&mut q, &json!({ "type": "queue-operation", "operation": "enqueue", "content": "first" })));
        assert!(queue_step(&mut q, &json!({ "type": "queue-operation", "operation": "enqueue", "content": [{"text": "second"}] })));
        assert_eq!(q, vec!["first", "second"]);
        assert!(queue_step(&mut q, &json!({ "type": "queue-operation", "operation": "dequeue" })));
        assert_eq!(q, vec!["second"]);
        assert!(queue_step(&mut q, &json!({ "type": "queue-operation", "operation": "popAll", "content": "second" })));
        assert!(q.is_empty());
        assert_eq!(queue_key("first").len(), 12);
    }
}
