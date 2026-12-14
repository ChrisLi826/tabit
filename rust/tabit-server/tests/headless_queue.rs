//! A line sent while a headless Claude works waits, shows only when it goes,
//! and goes after the turn ends. A fake `claude` on PATH plays Claude's side.
//! In its own test binary, because it changes PATH for the whole process.

use serde_json::json;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tabit_server::bridge::mock::MockBridge;
use tabit_server::{ChatService, TabitBridge};

fn temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("tabit-q-{label}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !f() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_line_sent_while_working_goes_after_the_turn_and_shows_once() {
    let base = temp_dir("queue");
    let bin = base.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let got = base.join("second.txt");
    let go = base.join("go");
    // reads line 1, waits for "go", ends the turn, then keeps line 2
    let script = format!(
        "#!/bin/sh\nread first\nwhile [ ! -e '{go}' ]; do sleep 0.05; done\n\
         echo '{{\"type\":\"result\",\"is_error\":false}}'\nread second\nprintf '%s\\n' \"$second\" > '{got}'\nsleep 1\n",
        go = go.display(),
        got = got.display()
    );
    fs::write(bin.join("claude"), script).unwrap();
    fs::set_permissions(bin.join("claude"), fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var("PATH", format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default()));

    let bridge: Arc<dyn TabitBridge> = MockBridge::new(base.clone());
    let chat = ChatService::new(Arc::clone(&bridge), base.join("s.sock"), "me@example.com".into());
    let (_, made) = chat.handle_chats_api("POST", &[], &json!({ "cwd": base.display().to_string() }));
    let cid = made["chat"]["id"].as_str().unwrap().to_string();
    let users = |chat: &Arc<ChatService>| -> Vec<String> {
        let (_, h) = chat.chat_history(false, &cid, 1000);
        h["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["t"] == "user")
            .map(|e| e["text"].as_str().unwrap_or("").to_string())
            .collect()
    };

    assert_eq!(chat.handle_chats_api("POST", &[&cid, "send"], &json!({ "text": "one" })).0, 200);
    let (_, q) = chat.handle_chats_api("POST", &[&cid, "send"], &json!({ "text": "two" }));
    assert_eq!(q["queued"], true, "{q}");
    // waiting: not shown yet
    assert_eq!(users(&chat), vec!["one"]);

    fs::write(&go, "").unwrap();
    wait_until("the second line in claude", || fs::read_to_string(&got).is_ok_and(|s| s.contains("two")));
    wait_until("the second line shown", || users(&chat) == vec!["one", "two"]);
    let _ = fs::remove_dir_all(&base);
}
