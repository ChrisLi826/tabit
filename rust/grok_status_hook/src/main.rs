//! Write one tab's Grok status where tabit reads Claude's hook files.
//!
//! Direct Rust port of `grok_status_hook.py`. Always exits 0 so a hook
//! failure never stalls Grok's turn.

use serde_json::{Map, Value};
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::path::Path;
use std::process::Command;

const LOCK_EX: i32 = 2;
const LOCK_UN: i32 = 8;

extern "C" {
    fn flock(fd: i32, operation: i32) -> i32;
}

const VALID_STATES: &[&str] = &["working", "blocked", "idle", "background"];
const SETTLE_EVENTS: &[&str] = &["Stop", "StopFailure", "StopCancelled"];
const WORK_EVENTS: &[&str] = &["PreToolUse", "PostToolUse", "PostToolUseFailure"];

pub fn event_name(payload: &Map<String, Value>) -> String {
    if let Some(name) = payload.get("hook_event_name").and_then(|v| v.as_str()) {
        if !name.is_empty() {
            return name.to_string();
        }
    }
    let Some(snake) = payload.get("hookEventName").and_then(|v| v.as_str()) else {
        return String::new();
    };
    match snake {
        "session_start" => "SessionStart",
        "user_prompt_submit" => "UserPromptSubmit",
        "pre_tool_use" => "PreToolUse",
        "post_tool_use" => "PostToolUse",
        "post_tool_use_failure" => "PostToolUseFailure",
        "stop" => "Stop",
        "stop_failure" => "StopFailure",
        "stop_cancelled" => "StopCancelled",
        "notification" => "Notification",
        other => other,
    }
    .to_string()
}

fn note(payload: &Map<String, Value>) -> &str {
    payload
        .get("notification_type")
        .or_else(|| payload.get("notificationType"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
}

fn prompt_id(payload: &Map<String, Value>) -> String {
    let val = payload
        .get("promptId")
        .or_else(|| payload.get("prompt_id"));
    let Some(v) = val else {
        return String::new();
    };
    let s = match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => return String::new(),
    };
    s.replace(['\n', '\r'], "")
}

fn is_subagent(payload: &Map<String, Value>) -> bool {
    payload
        .get("subagentType")
        .or_else(|| payload.get("subagent_type"))
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.trim().is_empty())
}

fn running_background(payload: &Map<String, Value>) -> bool {
    let Some(tasks) = payload
        .get("backgroundTasks")
        .or_else(|| payload.get("background_tasks"))
        .and_then(|v| v.as_array())
    else {
        return false;
    };
    tasks.iter().any(|t| {
        t.get("status").and_then(|s| s.as_str()) == Some("running")
    })
}

/// Return `(state, prompt_id)` to write, or `None` to leave the state file unchanged.
pub fn decide(
    event: &str,
    payload: &Map<String, Value>,
    stored_id: &str,
) -> Option<(&'static str, String)> {
    if is_subagent(payload) {
        return None;
    }
    let pid = prompt_id(payload);
    if event == "SessionStart" {
        return Some(("idle", String::new()));
    }
    if event == "UserPromptSubmit" {
        return Some(("working", pid));
    }
    if WORK_EVENTS.contains(&event) {
        let keep = if pid.is_empty() {
            stored_id.to_string()
        } else {
            pid
        };
        return Some(("working", keep));
    }
    if event == "Notification" && note(payload) == "permission_prompt" {
        let keep = if pid.is_empty() {
            stored_id.to_string()
        } else {
            pid
        };
        return Some(("blocked", keep));
    }
    let settle = SETTLE_EVENTS.contains(&event)
        || (event == "Notification" && note(payload) == "idle_prompt");
    if !settle {
        return None;
    }
    if !pid.is_empty() && !stored_id.is_empty() && pid != stored_id {
        return None;
    }
    let st = if running_background(payload) {
        "background"
    } else {
        "idle"
    };
    let keep = if pid.is_empty() {
        stored_id.to_string()
    } else {
        pid
    };
    Some((st, keep))
}

fn safe_key(key: &str) -> bool {
    !key.is_empty() && key != "." && key != ".." && !key.contains('/') && !key.contains('\0')
}

fn read_prompt_id(path: &Path) -> String {
    let Ok(raw) = fs::read_to_string(path) else {
        return String::new();
    };
    raw.split('\n').nth(4).unwrap_or("").to_string()
}

fn transcript(payload: &Map<String, Value>) -> String {
    let Some(val) = payload
        .get("transcript_path")
        .or_else(|| payload.get("transcriptPath"))
        .and_then(|v| v.as_str())
    else {
        return String::new();
    };
    val.split('\n').next().unwrap_or("").replace('\r', "")
}

fn write_state(dest: &Path, state: &str, payload: &Map<String, Value>, pid: &str) {
    if !VALID_STATES.contains(&state) {
        return;
    }
    let tx = transcript(payload);
    let size = if tx.is_empty() {
        String::new()
    } else {
        fs::metadata(&tx)
            .map(|m| m.len().to_string())
            .unwrap_or_default()
    };
    let body = format!("{state}\n{tx}\n{size}\n\n{pid}\n");
    let tmp = dest.with_file_name(format!(
        "{}.tmp",
        dest.file_name().and_then(|n| n.to_str()).unwrap_or("hook")
    ));
    if let Ok(mut f) = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&tmp)
    {
        if f.write_all(body.as_bytes()).is_ok()
            && f.flush().is_ok()
            && f.sync_all().is_ok()
        {
            drop(f);
            let _ = fs::rename(&tmp, dest);
        }
    }
}

pub fn apply(hook_dir: &Path, key: &str, payload: &Map<String, Value>) {
    if !safe_key(key) {
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let _ = fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(hook_dir);
    }
    #[cfg(not(unix))]
    let _ = fs::create_dir_all(hook_dir);

    let dest = hook_dir.join(key);
    let lock_path = hook_dir.join(format!("{key}.lock"));
    let Ok(lock_file) = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
    else {
        return;
    };

    unsafe {
        flock(lock_file.as_raw_fd(), LOCK_EX);
    }
    let stored = read_prompt_id(&dest);
    let ev = event_name(payload);
    if let Some((state, pid)) = decide(&ev, payload, &stored) {
        write_state(&dest, state, payload, &pid);
    }
    unsafe {
        flock(lock_file.as_raw_fd(), LOCK_UN);
    }
}

fn tab_key() -> String {
    if env::var_os("CLAUDECODE").is_some_and(|v| !v.is_empty()) {
        return String::new();
    }
    let key = env::var("TABIT_AGENT").unwrap_or_default();
    let pane = env::var("TMUX_PANE").unwrap_or_default();
    if pane.is_empty() {
        return key;
    }
    match Command::new("tmux")
        .args(["display-message", "-p", "-t", &pane, "#S"])
        .output()
    {
        Ok(out) if out.status.success() => {
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        }
        _ => String::new(),
    }
}

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() != 2 {
        return;
    }
    let mut raw = String::new();
    if std::io::stdin().read_to_string(&mut raw).is_err() {
        return;
    }
    let payload: Map<String, Value> = if raw.trim().is_empty() {
        Map::new()
    } else {
        match serde_json::from_str::<Value>(&raw) {
            Ok(Value::Object(m)) => m,
            _ => return,
        }
    };
    let key = tab_key();
    if key.is_empty() {
        return;
    }
    apply(Path::new(&args[1]), &key, &payload);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn map_of(v: Value) -> Map<String, Value> {
        match v {
            Value::Object(m) => m,
            _ => unreachable!(),
        }
    }

    #[test]
    fn event_transitions_and_stale_prompt_guard() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = env::temp_dir().join(format!("grok-hook-test-{}-{nanos}", std::process::id()));
        let tx = dir.join("s.jsonl");
        fs::create_dir_all(&dir).unwrap();
        fs::write(&tx, "0123456789").unwrap();
        let tx_s = tx.to_str().unwrap();

        apply(
            &dir,
            "k1",
            &map_of(json!({
                "hook_event_name": "UserPromptSubmit",
                "transcript_path": tx_s,
                "promptId": "p2"
            })),
        );
        let st: Vec<String> = fs::read_to_string(dir.join("k1"))
            .unwrap()
            .split('\n')
            .map(|s| s.to_string())
            .collect();
        assert_eq!(st[0], "working");
        assert_eq!(st[2], "10");
        assert_eq!(st[4], "p2");

        // Stale Stop from p1 must not overwrite p2 working state.
        apply(
            &dir,
            "k1",
            &map_of(json!({
                "hookEventName": "stop",
                "prompt_id": "p1",
                "transcriptPath": tx_s
            })),
        );
        assert!(fs::read_to_string(dir.join("k1"))
            .unwrap()
            .starts_with("working\n"));

        // Subagent Stop must not overwrite parent.
        apply(
            &dir,
            "k1",
            &map_of(json!({
                "hook_event_name": "Stop",
                "promptId": "p2",
                "subagentType": "research"
            })),
        );
        assert!(fs::read_to_string(dir.join("k1"))
            .unwrap()
            .starts_with("working\n"));

        // Running background task switches state to background.
        apply(
            &dir,
            "k1",
            &map_of(json!({
                "hook_event_name": "Stop",
                "promptId": "p2",
                "backgroundTasks": [{"status": "running"}]
            })),
        );
        assert!(fs::read_to_string(dir.join("k1"))
            .unwrap()
            .starts_with("background\n"));

        // Notification permission_prompt sets blocked, idle Stop settles.
        apply(
            &dir,
            "k1",
            &map_of(json!({
                "hookEventName": "notification",
                "notificationType": "permission_prompt",
                "promptId": "p2"
            })),
        );
        assert!(fs::read_to_string(dir.join("k1"))
            .unwrap()
            .starts_with("blocked\n"));

        apply(
            &dir,
            "k1",
            &map_of(json!({
                "hook_event_name": "Stop",
                "promptId": "p2"
            })),
        );
        assert!(fs::read_to_string(dir.join("k1"))
            .unwrap()
            .starts_with("idle\n"));

        let _ = fs::remove_dir_all(&dir);
    }
}
