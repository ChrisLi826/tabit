//! A menu on a mirrored tab's screen becomes a card; a tap presses its key;
//! the card goes when the menu does, saying why.

use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tabit_server::bridge::mock::MockBridge;
use tabit_server::{ChatService, MirrorPoller, TabitBridge};

fn temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("tabit-cards-{label}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

const MENU: &[&str] = &[" Do you want to create a.txt?", " ❯ 1. Yes", "   2. Yes, allow all edits", "   3. No (esc)", ""];

fn set_tab(bridge: &MockBridge, status: &str, lines: &[&str]) {
    let mut tabs = bridge.tabs.lock().unwrap();
    let t = tabs.get_mut("tab-1").unwrap();
    t.ai_status = status.to_string();
    t.lines = lines.iter().map(|s| s.to_string()).collect();
}

struct Poll {
    missed: HashMap<String, usize>,
    rosters: HashMap<String, String>,
    init: HashSet<String>,
}

impl Poll {
    fn tick(&mut self, b: &Arc<dyn TabitBridge>, chat: &Arc<ChatService>) {
        MirrorPoller::tick_once(b, chat, None, &mut self.missed, &mut self.rosters, &mut self.init);
    }
}

fn pending(chat: &Arc<ChatService>, cid: &str) -> Vec<Value> {
    let (_, v) = chat.handle_chats_api("GET", &[cid], &json!({}));
    v["pending"].as_array().cloned().unwrap_or_default()
}

fn answered(chat: &Arc<ChatService>, cid: &str) -> Vec<Value> {
    let (_, h) = chat.chat_history(false, cid, 1000);
    h["events"].as_array().unwrap().iter().filter(|e| e["t"] == "answered").cloned().collect()
}

#[test]
fn a_screen_menu_is_a_card_answered_with_its_number() {
    let base = temp_dir("menu");
    let bridge = MockBridge::new(base.clone());
    let b: Arc<dyn TabitBridge> = bridge.clone();
    let chat = ChatService::new(Arc::clone(&b), base.join("s.sock"), "me@example.com".into());
    let mut poll = Poll { missed: HashMap::new(), rosters: HashMap::new(), init: HashSet::new() };
    poll.tick(&b, &chat);
    let cid = chat.mirrored_targets().into_iter().find(|(_, t, _)| t == "tab-1").unwrap().0;

    // the tab asks: a card with the menu's choices, and the chat waits for you
    set_tab(&bridge, "blocked", MENU);
    poll.tick(&b, &chat);
    let cards = pending(&chat, &cid);
    assert_eq!(cards.len(), 1, "{cards:?}");
    let card = &cards[0];
    assert_eq!(card["questions"][0]["question"], "Do you want to create a.txt?");
    let labels: Vec<&str> = card["questions"][0]["options"].as_array().unwrap().iter().map(|o| o["label"].as_str().unwrap()).collect();
    assert_eq!(labels, vec!["Yes", "Yes, allow all edits", "No (esc)"]);
    let (_, list) = chat.handle_chats_api("GET", &[], &json!({}));
    let row = list["chats"].as_array().unwrap().iter().find(|c| c["id"] == cid.as_str()).unwrap().clone();
    assert_eq!(row["state"], "waiting");

    // the same menu on the next look: still one card
    poll.tick(&b, &chat);
    assert_eq!(pending(&chat, &cid).len(), 1);

    // a typed message would pick in the menu: refused while it is up
    let (code, _) = chat.handle_chats_api("POST", &[&cid, "send"], &json!({ "text": "hello" }));
    assert_eq!(code, 409);

    // a tap on "Yes, allow all edits" presses 2
    bridge.sent.lock().unwrap().clear();
    let rid = card["rid"].as_str().unwrap().to_string();
    let q = "Do you want to create a.txt?";
    let (code, out) = chat.handle_chats_api(
        "POST",
        &[&cid, "answer"],
        &json!({ "rid": rid, "allow": true, "answers": { q: "Yes, allow all edits" } }),
    );
    assert_eq!(code, 200, "{out}");
    let sent = bridge.sent.lock().unwrap().clone();
    assert_eq!(sent, vec![("tab-1".to_string(), "key".to_string(), "2".to_string())]);
    assert!(pending(&chat, &cid).is_empty());
    assert!(answered(&chat, &cid).iter().any(|e| e["allow"] == true && e["rid"] == rid.as_str()));
    // answered from here: the menu still on screen until the tab redraws makes no new card
    poll.tick(&b, &chat);
    assert!(pending(&chat, &cid).is_empty());

    // Skip on a menu with a No picks the No (3)
    set_tab(&bridge, "working", &[]);
    poll.tick(&b, &chat);
    set_tab(&bridge, "blocked", MENU);
    poll.tick(&b, &chat);
    let rid2 = pending(&chat, &cid)[0]["rid"].as_str().unwrap().to_string();
    bridge.sent.lock().unwrap().clear();
    assert_eq!(chat.handle_chats_api("POST", &[&cid, "answer"], &json!({ "rid": rid2, "allow": false })).0, 200);
    assert_eq!(bridge.sent.lock().unwrap()[0].2, "3");

    // a menu answered in the tab itself: the card goes and says so
    set_tab(&bridge, "working", &[]);
    poll.tick(&b, &chat);
    set_tab(&bridge, "blocked", MENU);
    poll.tick(&b, &chat);
    let rid3 = pending(&chat, &cid)[0]["rid"].as_str().unwrap().to_string();
    set_tab(&bridge, "working", &[]);
    poll.tick(&b, &chat);
    assert!(pending(&chat, &cid).is_empty());
    assert!(answered(&chat, &cid).iter().any(|e| e["rid"] == rid3.as_str() && e["why"] == "answered in the tab"));

    // a card whose menu has gone by the time of the tap presses nothing
    set_tab(&bridge, "blocked", MENU);
    poll.tick(&b, &chat);
    let rid4 = pending(&chat, &cid)[0]["rid"].as_str().unwrap().to_string();
    set_tab(&bridge, "idle", &[]);
    bridge.sent.lock().unwrap().clear();
    let (code, _) = chat.handle_chats_api("POST", &[&cid, "answer"], &json!({ "rid": rid4, "allow": true, "answers": { q: "Yes" } }));
    assert_eq!(code, 409);
    assert!(bridge.sent.lock().unwrap().is_empty());
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn switch_ai_hands_over_an_unanswered_message_once_the_new_ai_is_up() {
    let base = temp_dir("switch");
    let bridge = MockBridge::new(base.clone());
    let tx = base.join("tx.jsonl");
    fs::write(&tx, "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"why is the build red?\"}}\n").unwrap();
    bridge.tabs.lock().unwrap().get_mut("tab-1").unwrap().transcript = tx.to_string_lossy().into_owned();
    let b: Arc<dyn TabitBridge> = bridge.clone();
    let chat = ChatService::new(Arc::clone(&b), base.join("s.sock"), "me@example.com".into());
    let mut poll = Poll { missed: HashMap::new(), rosters: HashMap::new(), init: HashSet::new() };
    poll.tick(&b, &chat);
    let cid = chat.mirrored_targets().into_iter().find(|(_, t, _)| t == "tab-1").unwrap().0;

    chat.set_handoff_settle(std::time::Duration::from_millis(300));
    let (code, out) = chat.handle_chats_api("POST", &[&cid, "switch"], &json!({ "cli": "grok" }));
    assert_eq!(code, 200, "{out}");
    let (_, h) = chat.chat_history(false, &cid, 1000);
    assert!(h["events"].as_array().unwrap().iter().any(|e| e["switch"] == json!(["claude", "grok"])));

    // the new AI is starting: nothing is typed yet
    bridge.sent.lock().unwrap().clear();
    set_tab(&bridge, "working", &[]);
    poll.tick(&b, &chat);
    assert!(bridge.sent.lock().unwrap().is_empty());
    // "idle" at once is the terminal starting, not the AI: still nothing
    set_tab(&bridge, "idle", &[]);
    poll.tick(&b, &chat);
    assert!(bridge.sent.lock().unwrap().is_empty());
    // a menu on the screen (a trust question): still nothing
    std::thread::sleep(std::time::Duration::from_millis(350));
    set_tab(&bridge, "idle", MENU);
    poll.tick(&b, &chat);
    assert!(bridge.sent.lock().unwrap().is_empty());
    // up, with an empty screen: the handoff goes in, once
    set_tab(&bridge, "idle", &[]);
    poll.tick(&b, &chat);
    poll.tick(&b, &chat);
    let sent = bridge.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].2.contains("why is the build red?"), "{sent:?}");
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn a_menu_at_the_top_of_a_tall_pane_is_still_a_card() {
    let base = temp_dir("tall");
    let bridge = MockBridge::new(base.clone());
    let b: Arc<dyn TabitBridge> = bridge.clone();
    let chat = ChatService::new(Arc::clone(&b), base.join("s.sock"), "me@example.com".into());
    let mut poll = Poll { missed: HashMap::new(), rosters: HashMap::new(), init: HashSet::new() };
    poll.tick(&b, &chat);
    let cid = chat.mirrored_targets().into_iter().find(|(_, t, _)| t == "tab-1").unwrap().0;
    // tmux capture-pane gives every row of a 60-row pane, the empty ones too
    let mut tall: Vec<&str> = MENU.to_vec();
    tall.extend(std::iter::repeat("").take(55));
    set_tab(&bridge, "blocked", &tall);
    poll.tick(&b, &chat);
    assert_eq!(pending(&chat, &cid).len(), 1);
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn a_message_that_starts_with_a_tab_name_goes_to_that_tab_only() {
    let base = temp_dir("totabs");
    let bridge = MockBridge::new(base.clone());
    bridge.tabs.lock().unwrap().insert(
        "tab-2".to_string(),
        tabit_server::bridge::mock::MockTab {
            id: "tab-2".into(),
            title: "helper".into(),
            sub: "~".into(),
            kind: "ai".into(),
            ai_status: "idle".into(),
            group: String::new(),
            transcript: String::new(),
            lines: Vec::new(),
        },
    );
    let b: Arc<dyn TabitBridge> = bridge.clone();
    let chat = ChatService::new(Arc::clone(&b), base.join("s.sock"), "me@example.com".into());
    let mut poll = Poll { missed: HashMap::new(), rosters: HashMap::new(), init: HashSet::new() };
    poll.tick(&b, &chat);
    let cid = chat.mirrored_targets().into_iter().find(|(_, t, _)| t == "tab-1").unwrap().0;
    bridge.sent.lock().unwrap().clear();
    let (code, out) = chat.handle_chats_api("POST", &[&cid, "send"], &json!({ "text": "@helper: run the tests" }));
    assert_eq!(code, 200, "{out}");
    let sent: Vec<(String, String)> =
        bridge.sent.lock().unwrap().iter().filter(|s| s.1 == "send").map(|s| (s.0.clone(), s.2.clone())).collect();
    assert_eq!(sent, vec![("tab-2".to_string(), "run the tests".to_string())]);
    let (_, h) = chat.chat_history(false, &cid, 1000);
    assert!(h["events"].as_array().unwrap().iter().any(|e| e["t"] == "user" && e["to"] == json!(["helper"])));
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn screen_dialog_open_holds_and_flushes_when_closed() {
    let base = temp_dir("scropen");
    let bridge = MockBridge::new(base.clone());
    let b: Arc<dyn TabitBridge> = bridge.clone();
    let chat = ChatService::new(Arc::clone(&b), base.join("s.sock"), "me@example.com".into());
    let mut poll = Poll { missed: HashMap::new(), rosters: HashMap::new(), init: HashSet::new() };
    poll.tick(&b, &chat);
    let cid = chat.mirrored_targets().into_iter().find(|(_, t, _)| t == "tab-1").unwrap().0;

    let usage_modal = &[
        " ──────────────────────────────────────────",
        "   Settings:   Status   Config   Usage",
        "   Current session",
        "   ██▌                 12% used",
        "   Esc to cancel",
    ];
    set_tab(&bridge, "idle", usage_modal);
    bridge.sent.lock().unwrap().clear();
    let (code, out) = chat.handle_chats_api("POST", &[&cid, "send"], &json!({ "text": "hello after modal" }));
    assert_eq!(code, 200, "{out}");
    assert_eq!(out["held"], true, "{out}");
    assert!(bridge.sent.lock().unwrap().is_empty(), "must not type into open modal");
    let (_, view) = chat.handle_chats_api("GET", &[&cid], &json!({}));
    assert_eq!(view["queued"].as_array().unwrap().len(), 1);
    assert_eq!(view["queued"][0]["held"], true);

    // Next poll while modal is still open keeps it held
    poll.tick(&b, &chat);
    assert!(bridge.sent.lock().unwrap().is_empty());

    // Closing the modal lets send_held flush it
    set_tab(&bridge, "idle", &["──────────────", "❯ "]);
    poll.tick(&b, &chat);
    let sent: Vec<String> = bridge.sent.lock().unwrap().iter().map(|s| s.2.clone()).collect();
    assert_eq!(sent, vec!["hello after modal".to_string()]);
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn grok_draft_prevents_stop_from_sending_ctrl_c() {
    let base = temp_dir("grok-draft");
    let bridge = MockBridge::new(base.clone());
    bridge.tab_logins.lock().unwrap().insert("tab-1".into(), ("grok".into(), String::new()));
    let b: Arc<dyn TabitBridge> = bridge.clone();
    let chat = ChatService::new(Arc::clone(&b), base.join("s.sock"), "me@example.com".into());
    let mut poll = Poll { missed: HashMap::new(), rosters: HashMap::new(), init: HashSet::new() };
    poll.tick(&b, &chat);
    let cid = chat.mirrored_targets().into_iter().find(|(_, t, _)| t == "tab-1").unwrap().0;

    set_tab(&bridge, "working", &["❯ half typed draft"]);
    bridge.sent.lock().unwrap().clear();
    let (code, out) = chat.handle_chats_api("POST", &[&cid, "stop"], &json!({}));
    assert_eq!((code, out["ok"].as_bool()), (200, Some(false)));
    assert!(bridge.sent.lock().unwrap().is_empty(), "must not send ctrl-c over draft");

    set_tab(&bridge, "working", &["❯ "]);
    let (code, out) = chat.handle_chats_api("POST", &[&cid, "stop"], &json!({}));
    assert_eq!((code, out["ok"].as_bool()), (200, Some(true)));
    assert_eq!(bridge.sent.lock().unwrap()[0].2, "ctrl-c");
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn create_chat_deduplicates_tab_id_and_group_deduplicates_mentions() {
    let base = temp_dir("dedup");
    let bridge = MockBridge::new(base.clone());
    bridge.tabs.lock().unwrap().insert(
        "tab-2".to_string(),
        tabit_server::bridge::mock::MockTab {
            id: "tab-2".into(),
            title: "bob".into(),
            sub: "~".into(),
            kind: "ai".into(),
            ai_status: "idle".into(),
            group: String::new(),
            transcript: String::new(),
            lines: Vec::new(),
        },
    );
    let b: Arc<dyn TabitBridge> = bridge.clone();
    let chat = ChatService::new(Arc::clone(&b), base.join("s.sock"), "me@example.com".into());
    let mut poll = Poll { missed: HashMap::new(), rosters: HashMap::new(), init: HashSet::new() };
    poll.tick(&b, &chat);
    let c1 = chat.mirrored_targets().into_iter().find(|(_, t, _)| t == "tab-1").unwrap().0;
    let c2 = chat.mirrored_targets().into_iter().find(|(_, t, _)| t == "tab-2").unwrap().0;

    let (code, out) = chat.handle_chats_api("POST", &[], &json!({ "tab": { "id": "tab-1", "title": "claude" } }));
    assert_eq!(code, 200);
    assert_eq!(out["chat"]["id"], c1, "duplicate create_chat must return existing chat");

    let (_, grp) = chat.handle_groups_api("POST", &[], &json!({ "members": [c1, c2] }));
    let gid = grp["group"]["id"].as_str().unwrap().to_string();
    bridge.sent.lock().unwrap().clear();
    let (code, _) = chat.handle_groups_api("POST", &[&gid, "send"], &json!({ "text": "@bob @bob check once" }));
    assert_eq!(code, 200);
    let sent_to_bob: Vec<_> = bridge.sent.lock().unwrap().iter().filter(|s| s.0 == "tab-2").cloned().collect();
    assert_eq!(sent_to_bob.len(), 1, "repeated @bob must send only one brief/message: {sent_to_bob:?}");
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn switch_ai_post_switch_replies_are_not_marked_replay() {
    let base = temp_dir("switch-replay");
    let tx1 = base.join("t1.jsonl");
    let tx2 = base.join("t2.jsonl");
    let past_ts = "2020-01-01T00:00:00Z";
    fs::write(&tx1, format!("{{\"type\":\"user\",\"timestamp\":\"{past_ts}\",\"message\":{{\"role\":\"user\",\"content\":\"hi\"}}}}\n{{\"type\":\"assistant\",\"timestamp\":\"{past_ts}\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"hello\"}}]}}}}\n")).unwrap();
    let bridge = MockBridge::new(base.clone());
    bridge.tabs.lock().unwrap().get_mut("tab-1").unwrap().transcript = tx1.to_string_lossy().into_owned();
    let b: Arc<dyn TabitBridge> = bridge.clone();
    let chat = ChatService::new(Arc::clone(&b), base.join("s.sock"), "me@example.com".into());
    let mut poll = Poll { missed: HashMap::new(), rosters: HashMap::new(), init: HashSet::new() };
    poll.tick(&b, &chat);
    let cid = chat.mirrored_targets().into_iter().find(|(_, t, _)| t == "tab-1").unwrap().0;

    let (code, _) = chat.handle_chats_api("POST", &[&cid, "switch"], &json!({ "cli": "codex" }));
    assert_eq!(code, 200);
    let now_epoch = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs_f64() + 1.0;
    fs::write(
        &tx2,
        format!(
            "{{\"type\":\"event_msg\",\"timestamp\":{},\"payload\":{{\"type\":\"item_completed\",\"item\":{{\"type\":\"AgentMessage\",\"id\":\"m1\",\"content\":[{{\"type\":\"text\",\"text\":\"fresh reply\"}}]}}}}}}\n",
            now_epoch
        ),
    )
    .unwrap();
    bridge.tab_logins.lock().unwrap().insert("tab-1".into(), ("codex".into(), String::new()));
    bridge.tabs.lock().unwrap().get_mut("tab-1").unwrap().transcript = tx2.to_string_lossy().into_owned();
    poll.tick(&b, &chat);

    let (_, h) = chat.chat_history(false, &cid, 1000);
    let evs = h["events"].as_array().unwrap();
    assert!(
        !evs.iter().any(|e| e["t"] == "notice" && e["text"] == "The tab started a new conversation."),
        "must not emit new conversation notice after switch_ai: {evs:?}"
    );
    let reply = evs.iter().find(|e| e["t"] == "text" && e["text"] == "fresh reply").unwrap();
    assert_ne!(reply.get("replay"), Some(&json!(true)), "post-switch reply must not be replay: {reply}");
    let _ = fs::remove_dir_all(&base);
}
