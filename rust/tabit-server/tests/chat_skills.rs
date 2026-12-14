//! The chat's `/` menu lists the skills the tab's AI was told it has, read
//! from the tab's transcript (Python's Chat.commands + transcript_skills).

use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tabit_chat::translate::transcript_skills;
use tabit_server::bridge::mock::MockBridge;
use tabit_server::{ChatService, MirrorPoller, TabitBridge};

fn temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("tabit-skills-{label}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn listing(initial: bool, names: Option<&[&str]>, content: &str) -> String {
    let mut a = json!({ "type": "skill_listing", "content": content, "isInitial": initial });
    if let Some(n) = names {
        a["names"] = json!(n);
    }
    json!({ "type": "attachment", "attachment": a }).to_string()
}

fn names(skills: &[Value]) -> Vec<String> {
    skills.iter().map(|s| s["name"].as_str().unwrap().to_string()).collect()
}

#[test]
fn claude_skills_come_from_the_last_full_listing_and_the_ones_after() {
    let base = temp_dir("claude");
    let tx = base.join("a.jsonl");
    let lines = [
        listing(true, None, "- old: gone after the next full list"),
        r#"{"type":"user","message":{"content":"hi"}}"#.to_string(),
        listing(true, None, "- tdd: Test first.\n- review: Look at the diff: twice.\nnot a skill line"),
        listing(false, Some(&["extra"]), "- extra: Added later."),
        listing(false, Some(&["nodesc"]), ""),
    ];
    fs::write(&tx, lines.join("\n")).unwrap();
    let got = transcript_skills(&tx, "claude");
    assert_eq!(names(&got), ["tdd", "review", "extra", "nodesc"]);
    assert_eq!(got[1]["description"], "Look at the diff: twice.");
    assert_eq!(got[3]["description"], "");
    // descriptions are cut at 300 characters, not bytes
    fs::write(&tx, listing(true, None, &format!("- long: {}", "é".repeat(400)))).unwrap();
    assert_eq!(transcript_skills(&tx, "claude")[0]["description"].as_str().unwrap().chars().count(), 300);
    assert!(transcript_skills(&base.join("missing.jsonl"), "claude").is_empty());
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn codex_skills_come_from_its_instructions() {
    let base = temp_dir("codex");
    let tx = base.join("rollout.jsonl");
    let body = "intro\n### Available skills\n- plan: Make a plan. (file: /x/SKILL.md)\n- fix: Fix it.\n### Other\n- not: a skill";
    let line = json!({ "type": "response_item", "payload": { "content": [{ "type": "input_text", "text": body }] } });
    fs::write(&tx, line.to_string()).unwrap();
    let got = transcript_skills(&tx, "codex");
    assert_eq!(got, vec![json!({ "name": "plan", "description": "Make a plan." }), json!({ "name": "fix", "description": "Fix it." })]);
    let _ = fs::remove_dir_all(&base);
}

fn poll(b: &Arc<dyn TabitBridge>, chat: &Arc<ChatService>) {
    let (mut missed, mut rosters, mut init) = (HashMap::new(), HashMap::new(), HashSet::new());
    MirrorPoller::tick_once(b, chat, None, &mut missed, &mut rosters, &mut init);
}

fn commands(chat: &Arc<ChatService>, cid: &str) -> Value {
    let (code, out) = chat.handle_chats_api("GET", &[cid, "commands"], &json!({}));
    assert_eq!(code, 200, "{out}");
    out
}

fn set_transcript(bridge: &MockBridge, path: &Path) {
    bridge.tabs.lock().unwrap().get_mut("tab-1").unwrap().transcript = path.display().to_string();
}

#[test]
fn the_commands_route_lists_the_tabs_skills() {
    let base = temp_dir("route");
    let proj = base.join("project");
    fs::create_dir_all(&proj).unwrap();
    // an older conversation in the same folder had skills; the tab's new one has none yet
    let older = proj.join("older.jsonl");
    fs::write(&older, listing(true, None, "- tdd: Test first.")).unwrap();
    let tx = proj.join("now.jsonl");
    fs::write(&tx, r#"{"type":"user","message":{"content":"hi"}}"#).unwrap();

    let bridge = MockBridge::new(base.clone());
    set_transcript(&bridge, &tx);
    let b: Arc<dyn TabitBridge> = bridge.clone();
    let chat = ChatService::new(Arc::clone(&b), base.join("s.sock"), "me@example.com".into());
    poll(&b, &chat);
    let cid = chat.mirrored_targets().into_iter().find(|(_, t, _)| t == "tab-1").unwrap().0;

    let out = commands(&chat, &cid);
    assert_eq!(out["cli"], "claude");
    assert!(out["builtins"].as_array().is_some_and(|b| b.iter().any(|x| x["name"] == "compact")));
    assert_eq!(names(out["skills"].as_array().unwrap()), ["tdd"]);

    // the tab's own listing wins once it is there (the file grew: read again)
    fs::write(&tx, listing(true, None, "- review: Look at the diff.")).unwrap();
    assert_eq!(names(commands(&chat, &cid)["skills"].as_array().unwrap()), ["review"]);

    // a headless chat has no tab: no commands, no skills
    let (_, made) = chat.handle_chats_api("POST", &[], &json!({ "cwd": base.display().to_string() }));
    let hid = made["chat"]["id"].as_str().unwrap();
    assert_eq!(commands(&chat, hid), json!({ "cli": "claude", "builtins": [], "skills": [] }));
    assert_eq!(chat.handle_chats_api("GET", &["nope", "commands"], &json!({})).0, 404);
    let _ = fs::remove_dir_all(&base);
}
