//! Groups with chats of their own (headless Claude) as members: a reply
//! that answers the group's message shows there; one that answers the
//! member's own chat stays there (Python's Chat.owners). A fake `claude` on
//! PATH plays Claude: "say X" answers X, "later X" answers X after a moment,
//! "bounce" calls back whoever spoke. In its own test binary, because it
//! changes PATH for the whole process.

use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{Arc, Once};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tabit_server::bridge::mock::MockBridge;
use tabit_server::{ChatService, TabitBridge};

const FAKE: &str = r#"#!/usr/bin/env python3
import json, re, sys, time
for line in sys.stdin:
    try:
        msg = json.loads(line)
    except ValueError:
        continue
    if msg.get("type") != "user":
        continue
    last = (msg["message"]["content"] or "").splitlines()[-1]
    m = re.match(r"\[([\w-]+)\]: (.*)$", last)
    who, body = (m.group(1), m.group(2)) if m else ("user", last)
    if body.startswith("say "):
        text = body[4:]
    elif body.startswith("later "):
        time.sleep(0.8)
        text = body[6:]
    elif "bounce" in body:
        text = "@%s: bounce" % ("bob" if who == "user" else who)
    else:
        text = "ok"
    print(json.dumps({"type": "assistant", "message": {"content": [{"type": "text", "text": text}]}}), flush=True)
    print(json.dumps({"type": "result", "is_error": False}), flush=True)
"#;

static PATH_SET: Once = Once::new();

fn temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("tabit-gh-{label}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(15);
    while !f() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(50));
    }
}

struct T {
    base: PathBuf,
    chat: Arc<ChatService>,
    ids: Vec<String>,
    gid: String,
}

impl T {
    fn new(label: &str, names: &[&str]) -> Self {
        let base = temp_dir(label);
        PATH_SET.call_once(|| {
            let bin = std::env::temp_dir().join(format!("tabit-gh-bin-{}", std::process::id()));
            fs::create_dir_all(&bin).unwrap();
            fs::write(bin.join("claude"), FAKE).unwrap();
            fs::set_permissions(bin.join("claude"), fs::Permissions::from_mode(0o755)).unwrap();
            std::env::set_var("PATH", format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default()));
        });
        let bridge: Arc<dyn TabitBridge> = MockBridge::new(base.clone());
        let chat = ChatService::new(bridge, base.join("s.sock"), "me@example.com".into());
        let ids: Vec<String> = names
            .iter()
            .map(|n| {
                let (_, made) = chat.handle_chats_api("POST", &[], &json!({ "cwd": base.display().to_string(), "title": n }));
                made["chat"]["id"].as_str().unwrap().to_string()
            })
            .collect();
        let (code, out) = chat.handle_groups_api("POST", &[], &json!({ "title": "Team", "members": ids }));
        assert_eq!(code, 200, "{out}");
        let gid = out["group"]["id"].as_str().unwrap().to_string();
        T { base, chat, ids, gid }
    }

    fn group_send(&self, text: &str) {
        let (code, out) = self.chat.handle_groups_api("POST", &[&self.gid, "send"], &json!({ "text": text }));
        assert_eq!(code, 200, "{out}");
    }

    fn send(&self, i: usize, text: &str) {
        let (code, out) = self.chat.handle_chats_api("POST", &[&self.ids[i], "send"], &json!({ "text": text }));
        assert_eq!(code, 200, "{out}");
    }

    fn group(&self, kind: &str) -> Vec<Value> {
        let (_, h) = self.chat.chat_history(true, &self.gid, 100_000);
        h["events"].as_array().unwrap().iter().filter(|e| e["t"] == kind).cloned().collect()
    }

    fn says(&self) -> Vec<(String, String)> {
        self.group("say").iter().map(|e| (e["name"].as_str().unwrap().into(), e["text"].as_str().unwrap().into())).collect()
    }

    fn of(&self, i: usize, kind: &str) -> Vec<Value> {
        let (_, h) = self.chat.chat_history(false, &self.ids[i], 100_000);
        h["events"].as_array().unwrap().iter().filter(|e| e["t"] == kind).cloned().collect()
    }

    fn idle(&self, i: usize) -> bool {
        let (_, v) = self.chat.handle_chats_api("GET", &[&self.ids[i]], &json!({}));
        v["state"] == "idle" && v["queued"].as_array().is_some_and(|q| q.is_empty())
    }
}

impl Drop for T {
    fn drop(&mut self) {
        for id in &self.ids {
            let _ = self.chat.handle_chats_api("POST", &[id, "reload"], &json!({}));
        }
        let _ = fs::remove_dir_all(&self.base);
    }
}

#[test]
fn the_user_talks_to_everyone_and_both_answers_show() {
    let t = T::new("all", &["Alice", "Bob"]);
    t.group_send("say hi all");
    wait_until("two answers", || t.says().len() == 2);
    let mut names: Vec<String> = t.says().into_iter().map(|(n, _)| n).collect();
    names.sort();
    assert_eq!(names, ["alice", "bob"]);
    assert!(t.says().iter().all(|(_, x)| x == "hi all"));
}

#[test]
fn at_name_talks_to_one() {
    let t = T::new("one", &["Alice", "Bob"]);
    t.group_send("@bob say only you");
    wait_until("bob answers", || !t.says().is_empty());
    thread::sleep(Duration::from_millis(300));
    assert_eq!(t.says(), vec![("bob".to_string(), "only you".to_string())]);
    assert!(t.of(0, "user").is_empty());
}

#[test]
fn what_a_member_is_asked_in_its_own_chat_stays_there() {
    let t = T::new("own", &["Alice", "Bob"]);
    t.send(0, "say @bob: a private answer");
    wait_until("alice answers", || !t.of(0, "text").is_empty());
    thread::sleep(Duration::from_millis(300));
    assert!(t.says().is_empty());
    assert!(t.group("relay").is_empty());
    assert!(t.of(1, "user").is_empty());
    t.group_send("@alice say @bob: for the group");
    wait_until("bob hears it", || !t.of(1, "user").is_empty());
    assert_eq!(t.says()[0], ("alice".to_string(), "@bob: for the group".to_string()));
    let got = t.of(1, "user")[0]["text"].as_str().unwrap().to_string();
    assert!(got.contains("group chat called \"Team\"") && got.ends_with("[alice]: @bob: for the group"), "{got}");
    wait_until("bob answers the group", || t.says().len() == 2);
    assert_eq!(t.says()[1], ("bob".to_string(), "ok".to_string()));
}

#[test]
fn a_private_line_during_a_group_turn_leaves_the_group_its_answer() {
    let t = T::new("private-mid", &["Alice", "Bob"]);
    t.group_send("@alice later for the group");
    thread::sleep(Duration::from_millis(200));
    t.send(0, "say just for me"); // while alice still works: it waits its turn
    wait_until("both answers", || t.of(0, "text").len() == 2 && t.idle(0));
    thread::sleep(Duration::from_millis(200));
    assert_eq!(t.says(), vec![("alice".to_string(), "for the group".to_string())]);
}

#[test]
fn a_group_line_during_a_private_turn_does_not_take_its_answer() {
    let t = T::new("group-mid", &["Alice", "Bob"]);
    t.send(0, "later @bob: a secret");
    thread::sleep(Duration::from_millis(200));
    t.group_send("@alice say hi all"); // while alice still works
    wait_until("both answers", || t.of(0, "text").len() == 2 && t.idle(0));
    thread::sleep(Duration::from_millis(200));
    assert_eq!(t.says(), vec![("alice".to_string(), "hi all".to_string())]);
    assert!(t.of(1, "user").is_empty());
}

#[test]
fn two_chats_cannot_talk_forever() {
    let t = T::new("bounce", &["Alice", "Bob"]);
    t.group_send("@alice bounce");
    wait_until("the pause", || !t.group("notice").is_empty());
    wait_until("quiet", || t.idle(0) && t.idle(1));
    thread::sleep(Duration::from_millis(500));
    let n = t.group("say").len();
    thread::sleep(Duration::from_millis(500));
    assert_eq!(t.group("say").len(), n); // it has really stopped
    assert_eq!(t.group("notice").len(), 1);
    assert_eq!(t.group("relay").len(), 4);
    t.group_send("say go on"); // the user restarts it
    wait_until("both go on", || t.says().iter().filter(|(_, x)| x == "go on").count() == 2);
}

#[test]
fn a_waiting_line_taken_back_gives_its_text_to_the_box() {
    let t = T::new("unqueue", &["Alice", "Bob"]);
    t.send(0, "later first");
    t.send(0, "say second"); // waits: Claude works
    let (_, v) = t.chat.handle_chats_api("GET", &[&t.ids[0]], &json!({}));
    let key = v["queued"][0]["key"].as_str().unwrap().to_string();
    let (code, out) = t.chat.handle_chats_api("POST", &[&t.ids[0], "unqueue"], &json!({ "key": key }));
    assert_eq!((code, out), (200, json!({ "ok": true, "text": "say second" })));
    let (code, out) = t.chat.handle_chats_api("POST", &[&t.ids[0], "unqueue"], &json!({ "key": key }));
    assert_eq!((code, out["error"].as_str()), (409, Some("Claude has already read it")));
    wait_until("the first answer", || t.idle(0));
    thread::sleep(Duration::from_millis(300));
    assert_eq!(t.of(0, "text").len(), 1); // the taken-back line never went
}
