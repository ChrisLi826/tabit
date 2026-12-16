//! Headless Claude chats are a token and memory cost: at most max_running
//! of their processes live at once (the one idle longest gives way, none
//! idle: refused), and one idle too long gives its process back (Python's
//! MAX_RUNNING, make_room, IDLE_STOP and _reap). A fake `claude` on PATH
//! answers each line but one that says "hold". In its own test binary,
//! because it changes PATH for the whole process.

use serde_json::json;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tabit_server::bridge::mock::MockBridge;
use tabit_server::{ChatService, TabitBridge};

fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !f() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(50));
    }
}

fn alive(pid: i32) -> bool {
    // a stopped child stays a zombie until its reader reaps it: read its state
    fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|s| s.rsplit_once(") ").map(|(_, rest)| !rest.starts_with('Z')))
        .unwrap_or(false)
}

#[test]
fn headless_claudes_are_capped_and_idle_ones_give_their_process_back() {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let base = std::env::temp_dir().join(format!("tabit-lim-{}-{nanos}", std::process::id()));
    let bin = base.join("bin");
    let pids = base.join("pids");
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(&pids).unwrap();
    let script = format!(
        "#!/bin/sh\necho $$ > '{pids}/'\"$TABIT_CHAT_ID\"\nwhile read line; do\n  case \"$line\" in\n    *hold*) ;;\n    *) echo '{{\"type\":\"result\",\"is_error\":false}}' ;;\n  esac\ndone\n",
        pids = pids.display()
    );
    fs::write(bin.join("claude"), script).unwrap();
    fs::set_permissions(bin.join("claude"), fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var("PATH", format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default()));

    let bridge: Arc<dyn TabitBridge> = MockBridge::new(base.clone());
    let chat = ChatService::new(Arc::clone(&bridge), base.join("s.sock"), "me@example.com".into());
    chat.set_max_running(2);
    let new_chat = || {
        let (_, made) = chat.handle_chats_api("POST", &[], &json!({ "cwd": base.display().to_string() }));
        made["chat"]["id"].as_str().unwrap().to_string()
    };
    let state = |cid: &str| chat.handle_chats_api("GET", &[cid], &json!({})).1["state"].as_str().unwrap_or("").to_string();
    let pid_of = |cid: &str| -> i32 {
        let p: PathBuf = pids.join(cid);
        wait_until("the fake claude's pid", || fs::read_to_string(&p).is_ok_and(|s| !s.trim().is_empty()));
        fs::read_to_string(&p).unwrap().trim().parse().unwrap()
    };
    let (c1, c2, c3, c4) = (new_chat(), new_chat(), new_chat(), new_chat());

    for c in [&c1, &c2] {
        assert_eq!(chat.handle_chats_api("POST", &[c, "send"], &json!({ "text": "hi" })).0, 200);
        wait_until("the turn's end", || state(c) == "idle");
        thread::sleep(Duration::from_millis(20)); // c1 idle longer than c2
    }
    let (p1, p2) = (pid_of(&c1), pid_of(&c2));
    // a third: the one idle longest (c1) gives way
    assert_eq!(chat.handle_chats_api("POST", &[&c3, "send"], &json!({ "text": "hold on" })).0, 200);
    wait_until("c1's claude stopped", || !alive(p1));
    assert!(alive(p2));
    // idle too long: c2 gives its claude back; c3 works and keeps its own
    assert_eq!(chat.reap_idle(Duration::ZERO), 1);
    wait_until("c2's claude stopped", || !alive(p2));
    assert!(alive(pid_of(&c3)));
    // full of busy ones: a new claude is refused, not started
    chat.set_max_running(1);
    let (code, out) = chat.handle_chats_api("POST", &[&c4, "send"], &json!({ "text": "hi" }));
    assert_eq!(code, 500, "{out}");
    assert!(out["error"].as_str().unwrap_or("").contains("too many chats are busy; stop one first"), "{out}");
    assert!(!pids.join(&c4).exists());
    assert_eq!(state(&c4), "idle");
    // c1 comes back with the next message, once there is room
    chat.set_max_running(2);
    assert_eq!(chat.handle_chats_api("POST", &[&c1, "send"], &json!({ "text": "back" })).0, 200);
    wait_until("c1 answered", || state(&c1) == "idle");
    let _ = fs::remove_dir_all(&base);
}
