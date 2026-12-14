//! A headless Claude that ends while it asks: its card closes ("stopped") and
//! the chat no longer waits. Own test binary: it changes PATH.

use serde_json::json;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tabit_server::bridge::mock::MockBridge;
use tabit_server::{ChatService, TabitBridge};

#[test]
fn a_claude_that_ends_while_asking_closes_its_card() {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let base = std::env::temp_dir().join(format!("tabit-died-{}-{nanos}", std::process::id()));
    let bin = base.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let go = base.join("go");
    let ask = r#"{"type":"control_request","request_id":"r9","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"ls"}}}"#;
    let script = format!(
        "#!/bin/sh\nread first\necho '{ask}'\nwhile [ ! -e '{}' ]; do sleep 0.05; done\nexit 1\n",
        go.display()
    );
    fs::write(bin.join("claude"), script).unwrap();
    fs::set_permissions(bin.join("claude"), fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var("PATH", format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default()));

    let bridge: Arc<dyn TabitBridge> = MockBridge::new(base.clone());
    let chat = ChatService::new(Arc::clone(&bridge), base.join("s.sock"), "me@example.com".into());
    let (_, made) = chat.handle_chats_api("POST", &[], &json!({ "cwd": base.display().to_string() }));
    let cid = made["chat"]["id"].as_str().unwrap().to_string();
    chat.handle_chats_api("POST", &[&cid, "send"], &json!({ "text": "hi" }));
    let state = |chat: &Arc<ChatService>| {
        let (_, v) = chat.handle_chats_api("GET", &[&cid], &json!({}));
        (v["state"].as_str().unwrap_or("").to_string(), v["pending"].as_array().map(|a| a.len()).unwrap_or(0))
    };
    let end = Instant::now() + Duration::from_secs(10);
    while state(&chat) != ("waiting".to_string(), 1) {
        assert!(Instant::now() < end, "no card: {:?}", state(&chat));
        thread::sleep(Duration::from_millis(50));
    }
    fs::write(&go, "").unwrap();
    while state(&chat).1 != 0 {
        assert!(Instant::now() < end, "card stayed: {:?}", state(&chat));
        thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(state(&chat).0, "idle");
    let (_, h) = chat.chat_history(false, &cid, 1000);
    assert!(h["events"].as_array().unwrap().iter().any(|e| e["t"] == "answered" && e["rid"] == "r9" && e["why"] == "stopped"));
    let _ = fs::remove_dir_all(&base);
}
