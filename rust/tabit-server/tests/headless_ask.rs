//! A headless chat's permission question: a card for the page, and the answer
//! back to Claude. A fake `claude` on PATH plays Claude's side of stream-json.
//! In its own test binary, because it changes PATH for the whole process.

use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tabit_server::bridge::mock::MockBridge;
use tabit_server::{ChatService, TabitBridge};

fn temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("tabit-ask-{label}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Reads the user's line, asks to run a command, writes the answer it gets to `out`.
fn fake_claude(bin: &Path, out: &Path) {
    let ask = json!({
        "type": "control_request",
        "request_id": "req-1",
        "request": {
            "subtype": "can_use_tool",
            "tool_name": "Bash",
            "input": { "command": "ls /tmp", "description": "list" },
            "permission_suggestions": [{ "type": "addRules" }],
            "tool_use_id": "toolu_1"
        }
    });
    let script = format!(
        "#!/bin/sh\nread first\necho '{}'\nread answer\nprintf '%s\\n' \"$answer\" > '{}'\nsleep 1\n",
        ask, out.display()
    );
    let path = bin.join("claude");
    fs::write(&path, script).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn wait_for<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < end, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn headless_ask_shows_a_card_and_the_answer_reaches_claude() {
    let base = temp_dir("headless");
    let bin = base.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let out = base.join("answer.json");
    fake_claude(&bin, &out);
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());
    std::env::set_var("PATH", path);

    let bridge: Arc<dyn TabitBridge> = MockBridge::new(base.clone());
    let chat = ChatService::new(Arc::clone(&bridge), base.join("s.sock"), "me@example.com".into());
    let (code, made) = chat.handle_chats_api(
        "POST",
        &[],
        &json!({ "cwd": base.display().to_string(), "mode": "ask" }),
    );
    assert_eq!(code, 200, "{made}");
    let cid = made["chat"]["id"].as_str().unwrap().to_string();
    let (code, sent) = chat.handle_chats_api("POST", &[&cid, "send"], &json!({ "text": "hi" }));
    assert_eq!(code, 200, "{sent}");

    // the card has what the page draws: tool, summary, detail, can_remember
    let card = wait_for("the ask card", || {
        let (_, view) = chat.handle_chats_api("GET", &[&cid], &json!({}));
        view["pending"].as_array().and_then(|p| p.first().cloned())
    });
    assert_eq!(card["t"], "ask");
    assert_eq!(card["rid"], "req-1");
    assert_eq!(card["tool"], "Bash");
    assert_eq!(card["id"], "toolu_1");
    assert!(card["summary"].as_str().unwrap().contains("ls /tmp"), "{card}");
    assert!(card["detail"].as_str().unwrap().contains("ls /tmp"), "{card}");
    assert_eq!(card["can_remember"], true);

    let (code, _) = chat.handle_chats_api(
        "POST",
        &[&cid, "answer"],
        &json!({ "rid": "req-1", "allow": true, "always": true, "answers": { "Which?": ["a", "b"] } }),
    );
    assert_eq!(code, 200);
    let got: Value = wait_for("the answer in claude", || {
        fs::read_to_string(&out).ok().and_then(|s| serde_json::from_str(s.trim()).ok())
    });
    let decision = &got["response"]["response"];
    assert_eq!(got["response"]["request_id"], "req-1");
    assert_eq!(decision["behavior"], "allow");
    // the answers join the tool's own input, they do not replace it
    assert_eq!(decision["updatedInput"]["command"], "ls /tmp");
    assert_eq!(decision["updatedInput"]["answers"]["Which?"], "a, b");
    assert_eq!(decision["updatedPermissions"], json!([{ "type": "addRules" }]));

    let (_, view) = chat.handle_chats_api("GET", &[&cid], &json!({}));
    assert_eq!(view["pending"], json!([]));
    let _ = fs::remove_dir_all(&base);
}
