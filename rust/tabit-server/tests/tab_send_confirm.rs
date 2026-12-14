//! `tabit-tabs send` from a headless chat (POST /api/chats/<id>/tabs/<tab>/send):
//! nothing is typed into the tab until the user says yes on a card in the
//! chat (Python's tab_send + Chat.ask_local).

use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tabit_server::bridge::mock::MockBridge;
use tabit_server::{ChatService, TabitBridge};

fn temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("tabit-tabsend-{label}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn wait_for<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < end, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

struct Setup {
    base: PathBuf,
    mock: Arc<MockBridge>,
    chat: Arc<ChatService>,
    cid: String,
}

fn setup(label: &str) -> Setup {
    let base = temp_dir(label);
    let mock = MockBridge::new(base.clone());
    let bridge: Arc<dyn TabitBridge> = mock.clone();
    let chat = ChatService::new(bridge, base.join("s.sock"), "me@example.com".into());
    let (code, made) = chat.handle_chats_api("POST", &[], &json!({ "cwd": base.display().to_string() }));
    assert_eq!(code, 200, "{made}");
    let cid = made["chat"]["id"].as_str().unwrap().to_string();
    Setup { base, mock, chat, cid }
}

/// Start the send on its own thread, as the CLI's request would wait.
fn send_async(s: &Setup, tab: &str, text: &str) -> thread::JoinHandle<(u16, Value)> {
    let chat = Arc::clone(&s.chat);
    let (cid, tab, text) = (s.cid.clone(), tab.to_string(), text.to_string());
    thread::spawn(move || chat.handle_chats_api("POST", &[&cid, "tabs", &tab, "send"], &json!({ "text": text })))
}

fn card(s: &Setup) -> Value {
    wait_for("the send-to-tab card", || {
        let (_, view) = s.chat.handle_chats_api("GET", &[&s.cid], &json!({}));
        view["pending"].as_array().and_then(|p| p.first().cloned())
    })
}

fn sends(s: &Setup) -> Vec<(String, String, String)> {
    s.mock.sent.lock().unwrap().clone()
}

#[test]
fn the_card_says_what_goes_where_and_a_no_types_nothing() {
    let s = setup("no");
    let job = send_async(&s, "tab-1", "run the tests");
    let c = card(&s);
    assert_eq!(c["t"], "ask");
    assert!(c["rid"].as_str().unwrap().starts_with("local-"), "{c}");
    assert_eq!(c["rid"].as_str().unwrap().len(), "local-".len() + 12);
    assert_eq!(c["tool"], "Send to tab");
    assert_eq!(c["id"], "");
    assert_eq!(c["summary"], "Type into the tab \u{201c}claude\u{201d}");
    assert_eq!(c["detail"], "Tab: claude (idle)\n\nrun the tests");
    assert_eq!(c["can_remember"], false);
    // nothing typed while the card is up
    thread::sleep(Duration::from_millis(100));
    assert!(sends(&s).is_empty(), "{:?}", sends(&s));

    let rid = c["rid"].as_str().unwrap().to_string();
    let (code, out) = s.chat.handle_chats_api("POST", &[&s.cid, "answer"], &json!({ "rid": rid, "allow": false }));
    assert_eq!((code, out), (200, json!({ "ok": true })));
    assert_eq!(job.join().unwrap(), (403, json!({ "error": "The user said no." })));
    assert!(sends(&s).is_empty());
    let (_, view) = s.chat.handle_chats_api("GET", &[&s.cid], &json!({}));
    assert_eq!(view["pending"], json!([]));
    let (_, hist) = s.chat.chat_history(false, &s.cid, u64::MAX);
    let answered: Vec<&Value> =
        hist["events"].as_array().unwrap().iter().filter(|e| e["t"] == "answered" && e["rid"] == rid.as_str()).collect();
    assert_eq!(answered.len(), 1, "{hist}");
    assert_eq!(answered[0]["allow"], false);
    let _ = fs::remove_dir_all(&s.base);
}

#[test]
fn a_yes_types_the_text_and_answers_with_the_send() {
    let s = setup("yes");
    let job = send_async(&s, "tab-1", "hello tab");
    let rid = card(&s)["rid"].as_str().unwrap().to_string();
    let (code, _) = s.chat.handle_chats_api("POST", &[&s.cid, "answer"], &json!({ "rid": rid, "allow": true }));
    assert_eq!(code, 200);
    assert_eq!(job.join().unwrap(), (200, json!({ "ok": true })));
    assert_eq!(sends(&s), vec![("tab-1".to_string(), "send".to_string(), "hello tab".to_string())]);
    // the question is done: a second answer finds nothing
    let (code, _) = s.chat.handle_chats_api("POST", &[&s.cid, "answer"], &json!({ "rid": rid, "allow": true }));
    assert_eq!(code, 404);
    let _ = fs::remove_dir_all(&s.base);
}

#[test]
fn no_answer_in_time_is_a_no() {
    let s = setup("timeout");
    s.chat.set_ask_wait(Duration::from_millis(300));
    let (code, out) =
        s.chat.handle_chats_api("POST", &[&s.cid, "tabs", "tab-1", "send"], &json!({ "text": "hello" }));
    assert_eq!((code, out), (403, json!({ "error": "The user said no." })));
    assert!(sends(&s).is_empty());
    let (_, view) = s.chat.handle_chats_api("GET", &[&s.cid], &json!({}));
    assert_eq!(view["pending"], json!([]));
    let (_, hist) = s.chat.chat_history(false, &s.cid, u64::MAX);
    let last = hist["events"].as_array().unwrap().iter().rev().find(|e| e["t"] == "answered").cloned().unwrap();
    assert_eq!(last["allow"], false);
    assert_eq!(last["why"], "no answer");
    let _ = fs::remove_dir_all(&s.base);
}

#[test]
fn a_tab_that_got_busy_meanwhile_is_not_typed_into() {
    let s = setup("busy");
    let job = send_async(&s, "tab-1", "hello");
    let rid = card(&s)["rid"].as_str().unwrap().to_string();
    s.mock.tabs.lock().unwrap().get_mut("tab-1").unwrap().ai_status = "working".into();
    s.chat.handle_chats_api("POST", &[&s.cid, "answer"], &json!({ "rid": rid, "allow": true }));
    assert_eq!(job.join().unwrap(), (409, json!({ "error": "that tab is busy: wait for it" })));
    assert!(sends(&s).is_empty());
    let _ = fs::remove_dir_all(&s.base);
}

#[test]
fn a_tab_that_asks_something_meanwhile_is_not_typed_into() {
    let s = setup("asking");
    let job = send_async(&s, "tab-1", "hello");
    let rid = card(&s)["rid"].as_str().unwrap().to_string();
    s.mock.tabs.lock().unwrap().get_mut("tab-1").unwrap().ai_status = "asking".into();
    s.chat.handle_chats_api("POST", &[&s.cid, "answer"], &json!({ "rid": rid, "allow": true }));
    assert_eq!(job.join().unwrap(), (409, json!({ "error": "that tab is asking something: answer it in the tab" })));
    assert!(sends(&s).is_empty());
    let _ = fs::remove_dir_all(&s.base);
}

#[test]
fn only_ai_tabs_and_sane_text_get_a_card() {
    let s = setup("refuse");
    {
        let mut tabs = s.mock.tabs.lock().unwrap();
        let mut shell = tabs["tab-1"].clone();
        shell.id = "tab-sh".into();
        shell.kind = "shell".into();
        tabs.insert("tab-sh".into(), shell);
    }
    let send = |tab: &str, body: Value| s.chat.handle_chats_api("POST", &[&s.cid, "tabs", tab, "send"], &body);
    assert_eq!(send("tab-sh", json!({ "text": "ls" })), (409, json!({ "error": "that is not an AI tab" })));
    assert_eq!(send("tab-nope", json!({ "text": "ls" })), (409, json!({ "error": "that is not an AI tab" })));
    let bad = (400, json!({ "error": "text must be 1..8000 characters" }));
    assert_eq!(send("tab-1", json!({ "text": "  " })), bad);
    assert_eq!(send("tab-1", json!({ "text": "x".repeat(8001) })), bad);
    assert_eq!(send("tab-1", json!({})), bad);
    let (code, _) = s.chat.handle_chats_api("POST", &["no-such-chat", "tabs", "tab-1", "send"], &json!({ "text": "x" }));
    assert_eq!(code, 404);
    let (_, view) = s.chat.handle_chats_api("GET", &[&s.cid], &json!({}));
    assert_eq!(view["pending"], json!([]));
    assert!(sends(&s).is_empty());
    let _ = fs::remove_dir_all(&s.base);
}
