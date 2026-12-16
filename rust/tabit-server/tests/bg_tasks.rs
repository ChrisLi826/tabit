//! A tab's background tasks: the chat lists them and stops one through the
//! GUI (tab_ops "bg_list" / "bg_stop"), as Python's Chat.bg_tasks and
//! Chat.stop_bg_task do.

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
    let dir = std::env::temp_dir().join(format!("tabit-bg-{label}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn setup(label: &str) -> (PathBuf, Arc<MockBridge>, Arc<ChatService>, String) {
    let base = temp_dir(label);
    let bridge = MockBridge::new(base.clone());
    let b: Arc<dyn TabitBridge> = bridge.clone();
    let chat = ChatService::new(Arc::clone(&b), base.join("s.sock"), "me@example.com".into());
    MirrorPoller::tick_once(&b, &chat, None, &mut HashMap::new(), &mut HashMap::new(), &mut HashSet::new());
    let cid = chat.mirrored_targets().into_iter().find(|(_, t, _)| t == "tab-1").unwrap().0;
    (base, bridge, chat, cid)
}

fn notices(chat: &Arc<ChatService>, cid: &str) -> Vec<String> {
    let (_, h) = chat.chat_history(false, cid, 1000);
    h["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["t"] == "notice")
        .map(|e| e["text"].as_str().unwrap_or("").to_string())
        .collect()
}

#[test]
fn bg_lists_what_the_gui_says_runs_in_the_tab() {
    let (base, bridge, chat, cid) = setup("list");
    let task = json!({
        "id": "b1x2", "type": "shell", "description": "dev server", "command": "npm run dev",
        "label": "shell: dev server (b1x2)", "server": true, "ports": [5173], "stoppable": true
    });
    bridge.bg_tasks.lock().unwrap().push(task.clone());
    let (code, out) = chat.handle_chats_api("GET", &[&cid, "bg"], &json!({}));
    assert_eq!(code, 200, "{out}");
    assert_eq!(out, json!({ "tasks": [task] }));
    let ops = bridge.ops.lock().unwrap().clone();
    assert_eq!(ops, vec![("bg_list".to_string(), "tab-1".to_string(), json!({}))]);
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn bg_of_a_chat_without_a_tab_is_empty_and_asks_nobody() {
    let (base, bridge, chat, _cid) = setup("own");
    let (_, made) = chat.handle_chats_api("POST", &[], &json!({ "cwd": base.display().to_string() }));
    let own = made["chat"]["id"].as_str().unwrap().to_string();
    assert_eq!(chat.handle_chats_api("GET", &[&own, "bg"], &json!({})), (200, json!({ "tasks": [] })));
    let (code, out) = chat.handle_chats_api("POST", &[&own, "bg-stop"], &json!({ "task_id": "b1" }));
    assert_eq!((code, out["error"].as_str().unwrap()), (400, "only an AI tab has background tasks"));
    assert_eq!(chat.handle_chats_api("GET", &["nope", "bg"], &json!({})).0, 404);
    assert!(bridge.ops.lock().unwrap().is_empty());
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn bg_stop_stops_it_notes_it_and_types_nothing_into_the_tab() {
    let (base, bridge, chat, cid) = setup("stop");
    *bridge.bg_stop_reply.lock().unwrap() = (200, json!({ "ok": true, "stopped": [4242], "task": "dev server" }));
    let (code, out) = chat.handle_chats_api("POST", &[&cid, "bg-stop"], &json!({ "task_id": "b1x2" }));
    assert_eq!(code, 200, "{out}");
    assert_eq!(out, json!({ "ok": true, "stopped": [4242], "task": "dev server" }));
    let ops = bridge.ops.lock().unwrap().clone();
    assert_eq!(ops, vec![("bg_stop".to_string(), "tab-1".to_string(), json!({ "task_id": "b1x2" }))]);
    assert_eq!(notices(&chat, &cid), vec!["User stopped background task: dev server"]);
    // the AI is not woken: nothing typed, no key pressed
    assert!(bridge.sent.lock().unwrap().is_empty());

    // no task name in the answer: the id is named
    *bridge.bg_stop_reply.lock().unwrap() = (200, json!({ "ok": true, "stopped": [], "already_ended": true }));
    chat.handle_chats_api("POST", &[&cid, "bg-stop"], &json!({ "task_id": "b9" }));
    assert_eq!(notices(&chat, &cid).last().unwrap(), "User stopped background task: b9");
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn bg_stop_through_the_tabs_screen_or_refused_adds_no_notice() {
    let (base, bridge, chat, cid) = setup("ui");
    *bridge.bg_stop_reply.lock().unwrap() = (200, json!({ "ok": true, "method": "ui", "task": "dev server" }));
    assert_eq!(chat.handle_chats_api("POST", &[&cid, "bg-stop"], &json!({ "task_id": "b1x2" })).0, 200);
    *bridge.bg_stop_reply.lock().unwrap() = (404, json!({ "error": "background task not found" }));
    let (code, out): (u16, Value) = chat.handle_chats_api("POST", &[&cid, "bg-stop"], &json!({ "task_id": "zz" }));
    assert_eq!((code, out["error"].as_str().unwrap()), (404, "background task not found"));
    assert!(notices(&chat, &cid).is_empty());
    // no task id: refused before the GUI is asked
    let n = bridge.ops.lock().unwrap().len();
    let (code, out) = chat.handle_chats_api("POST", &[&cid, "bg-stop"], &json!({}));
    assert_eq!((code, out["error"].as_str().unwrap()), (400, "task_id is required"));
    assert_eq!(bridge.ops.lock().unwrap().len(), n);
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn work_beside_the_turn_and_an_unseen_reply_reach_the_page() {
    let (base, _bridge, chat, cid) = setup("unseen");
    let row = |chat: &Arc<ChatService>| {
        let (_, l) = chat.handle_chats_api("GET", &[], &json!({}));
        l["chats"].as_array().unwrap().iter().find(|c| c["id"] == cid.as_str()).unwrap().clone()
    };
    // working: the list read off the tab's screen is its count and its lines
    let work = vec![json!("general-purpose: Probing Xvfb and screenshot too… · 6m 42s")];
    chat.update_mirror_runtime(&cid, "working", work.clone(), false, false);
    let r = row(&chat);
    assert_eq!((r["state"].as_str(), r["bg_count"].as_u64(), r["unseen"].as_bool()), (Some("working"), Some(1), Some(false)));
    let (_, v) = chat.handle_chats_api("GET", &[&cid], &json!({}));
    assert_eq!((v["state"].as_str(), &v["bg"]), (Some("working"), &json!(work)));
    // replied, not seen, work still runs
    chat.update_mirror_runtime(&cid, "background", vec![json!("shell: npm run dev (b7)")], true, false);
    let r = row(&chat);
    assert_eq!((r["state"].as_str(), r["bg_count"].as_u64(), r["unseen"].as_bool()), (Some("background"), Some(1), Some(true)));
    let (_, v) = chat.handle_chats_api("GET", &[&cid], &json!({}));
    assert_eq!(v["unseen"], true);
    // seen: only the flag changes
    chat.update_mirror_runtime(&cid, "background", vec![json!("shell: npm run dev (b7)")], false, false);
    assert_eq!(row(&chat)["unseen"], false);
    // the flag means nothing outside background
    chat.update_mirror_runtime(&cid, "ready", vec![], true, false);
    assert_eq!(row(&chat)["unseen"], false);
    let _ = fs::remove_dir_all(&base);
}
