//! Groups with mirrored tabs as members (Python's Group traffic): a group's
//! message is typed into the tab with the brief; what the tab answers comes
//! back from its transcript as "say", and its `@name:` lines go to those
//! members once, never twice through tab talk; after MAX_HOPS it pauses.

use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tabit_server::bridge::mock::{MockBridge, MockTab};
use tabit_server::{ChatService, MirrorPoller, TabitBridge};

const BRIEF_HEAD: &str = "You are in a group chat called \"Team\" with these members: ";

struct T {
    base: PathBuf,
    bridge: Arc<MockBridge>,
    b: Arc<dyn TabitBridge>,
    chat: Arc<ChatService>,
    claude: String, // tab-1's chat, "claude" in the group
    bob: String,    // tab-2's chat, "bob"
    gid: String,
    missed: HashMap<String, usize>,
    rosters: HashMap<String, String>,
    init: HashSet<String>,
}

impl T {
    /// Two tabs in group "Team"; their transcripts start with one old line.
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let base = std::env::temp_dir().join(format!("tabit-gm-{label}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&base).unwrap();
        let bridge = MockBridge::new(base.clone());
        {
            let mut tabs = bridge.tabs.lock().unwrap();
            let mut two: MockTab = tabs["tab-1"].clone();
            two.id = "tab-2".into();
            two.title = "Bob".into();
            two.group = String::new();
            tabs.insert("tab-2".into(), two);
            for id in ["tab-1", "tab-2"] {
                let tx = base.join(format!("{id}.jsonl"));
                fs::write(&tx, "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"hi\"}}\n").unwrap();
                let t = tabs.get_mut(id).unwrap();
                t.transcript = tx.to_string_lossy().into_owned();
                t.lines.clear();
            }
        }
        let b: Arc<dyn TabitBridge> = bridge.clone();
        let chat = ChatService::new(Arc::clone(&b), base.join("s.sock"), "me@example.com".into());
        let mut t = T {
            base,
            bridge,
            b,
            chat,
            claude: String::new(),
            bob: String::new(),
            gid: String::new(),
            missed: HashMap::new(),
            rosters: HashMap::new(),
            init: HashSet::new(),
        };
        t.poll();
        let of = |tid: &str| t.chat.mirrored_targets().into_iter().find(|(_, id, _)| id == tid).unwrap().0;
        t.claude = of("tab-1");
        t.bob = of("tab-2");
        let (code, out) = t.chat.handle_groups_api("POST", &[], &json!({ "title": "Team", "members": [t.claude, t.bob] }));
        assert_eq!(code, 200, "{out}");
        t.gid = out["group"]["id"].as_str().unwrap().to_string();
        t.bridge.sent.lock().unwrap().clear();
        t
    }

    fn poll(&mut self) {
        MirrorPoller::tick_once(&self.b, &self.chat, None, &mut self.missed, &mut self.rosters, &mut self.init);
    }

    fn write(&self, tid: &str, lines: &[Value]) {
        let path = self.base.join(format!("{tid}.jsonl"));
        let mut f = OpenOptions::new().append(true).open(path).unwrap();
        for l in lines {
            writeln!(f, "{l}").unwrap();
        }
    }

    fn group_send(&self, text: &str) {
        let (code, out) = self.chat.handle_groups_api("POST", &[&self.gid, "send"], &json!({ "text": text }));
        assert_eq!(code, 200, "{out}");
    }

    fn sent_to(&self, tid: &str) -> Vec<String> {
        self.bridge.sent.lock().unwrap().iter().filter(|(t, op, _)| t == tid && op == "send").map(|(_, _, x)| x.clone()).collect()
    }

    fn group_events(&self, kind: &str) -> Vec<Value> {
        let (_, h) = self.chat.chat_history(true, &self.gid, 100_000);
        h["events"].as_array().unwrap().iter().filter(|e| e["t"] == kind).cloned().collect()
    }

    fn says(&self) -> Vec<(String, String)> {
        self.group_events("say")
            .iter()
            .map(|e| (e["name"].as_str().unwrap().to_string(), e["text"].as_str().unwrap().to_string()))
            .collect()
    }

    fn chat_events(&self, cid: &str, kind: &str) -> Vec<Value> {
        let (_, h) = self.chat.chat_history(false, cid, 100_000);
        h["events"].as_array().unwrap().iter().filter(|e| e["t"] == kind).cloned().collect()
    }
}

impl Drop for T {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn user(text: &str) -> Value {
    json!({ "type": "user", "message": { "role": "user", "content": text } })
}

fn answer(text: &str) -> Value {
    json!({ "type": "assistant", "message": { "content": [{ "type": "text", "text": text }] } })
}

fn aside(text: &str) -> Value {
    json!({ "type": "attachment", "attachment": { "type": "queued_command", "commandMode": "prompt",
        "origin": { "kind": "human" }, "prompt": text } })
}

#[test]
fn a_group_message_is_typed_into_the_tab_with_the_brief_once() {
    let t = T::new("brief");
    t.group_send("@claude hello");
    let sent = t.sent_to("tab-1");
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].starts_with(BRIEF_HEAD), "{}", sent[0]);
    assert!(sent[0].contains("You are \"claude\""), "{}", sent[0]);
    assert!(sent[0].ends_with("\n\n[user]: hello"), "{}", sent[0]);
    assert!(t.sent_to("tab-2").is_empty());
    let u = &t.group_events("user")[0];
    assert_eq!((u["text"].as_str(), &u["to"]), (Some("@claude hello"), &json!(["claude"])));
    t.group_send("@claude again");
    assert_eq!(t.sent_to("tab-1")[1], "[user]: again");
    // no name: everyone hears it
    t.group_send("all of you");
    assert_eq!(t.sent_to("tab-1")[2], "[user]: all of you");
    assert!(t.sent_to("tab-2")[0].ends_with("[user]: all of you"));
    assert_eq!(t.group_events("user")[2]["to"], json!(["claude", "bob"]));
}

#[test]
fn a_tabs_answer_shows_in_the_group_and_its_at_name_goes_on_once() {
    let mut t = T::new("answer");
    t.group_send("@claude look");
    let typed = t.sent_to("tab-1")[0].clone();
    t.write("tab-1", &[user(&typed), answer("@bob: can you check it")]);
    t.poll();
    assert_eq!(t.says(), vec![("claude".to_string(), "@bob: can you check it".to_string())]);
    let say = &t.group_events("say")[0];
    assert_eq!(say["chat"].as_str(), Some(t.claude.as_str()));
    let relay = &t.group_events("relay")[0];
    assert_eq!((relay["from"].as_str(), relay["to"].as_str()), (Some("claude"), Some("bob")));
    // bob hears it from the group, briefed, and only once: tab talk leaves it to the group
    let to_bob = t.sent_to("tab-2");
    assert_eq!(to_bob.len(), 1, "{to_bob:?}");
    assert!(to_bob[0].starts_with(BRIEF_HEAD) && to_bob[0].ends_with("\n\n[claude]: @bob: can you check it"), "{}", to_bob[0]);
    assert!(t.chat_events(&t.claude, "relay").is_empty());
    // bob's answer comes back to the group too
    t.write("tab-2", &[user(&to_bob[0]), answer("checked: all fine")]);
    t.poll();
    assert_eq!(t.says()[1], ("bob".to_string(), "checked: all fine".to_string()));
}

#[test]
fn what_the_tab_is_asked_at_the_desk_stays_out_of_the_group() {
    let mut t = T::new("desk");
    t.write("tab-1", &[user("just for you"), answer("@bob: a private answer")]);
    t.poll();
    assert!(t.says().is_empty());
    assert!(t.group_events("relay").is_empty());
    // as Python: it still reaches bob as one tab talking to another
    let to_bob = t.sent_to("tab-2");
    assert_eq!(to_bob, vec!["[from @claude]: @bob: a private answer".to_string()]);
}

#[test]
fn notes_tool_results_and_asides_in_a_group_turn_keep_it_the_groups() {
    let mut t = T::new("notes");
    t.group_send("@claude look");
    let typed = t.sent_to("tab-1")[0].clone();
    t.write("tab-1", &[
        user(&typed),
        user("<system-reminder>x</system-reminder>"),
        json!({ "type": "user", "message": { "content": [{ "type": "tool_result", "tool_use_id": "t1", "content": "ok" }] } }),
        aside("also tidy up"),
        answer("seen it"),
    ]);
    t.poll();
    assert_eq!(t.says(), vec![("claude".to_string(), "seen it".to_string())]);
}

#[test]
fn a_group_line_read_mid_turn_makes_the_rest_the_groups() {
    let mut t = T::new("midturn");
    t.write("tab-1", &[user("mine only"), answer("private part"), aside("[user]: and the group?"), answer("for all")]);
    t.poll();
    assert_eq!(t.says(), vec![("claude".to_string(), "for all".to_string())]);
}

#[test]
fn old_lines_of_a_tab_are_not_passed_on() {
    let mut t = T::new("old");
    // a transcript seen for the first time is the tab's past, not news
    let fresh = t.base.join("fresh.jsonl");
    fs::write(&fresh, format!("{}\n{}\n", user("[user]: look"), answer("@bob: an old line"))).unwrap();
    t.bridge.tabs.lock().unwrap().get_mut("tab-1").unwrap().transcript = fresh.to_string_lossy().into_owned();
    t.poll();
    assert!(t.says().is_empty());
    assert!(t.sent_to("tab-2").is_empty());
}

#[test]
fn two_tabs_cannot_talk_forever() {
    let mut t = T::new("bounce");
    t.group_send("@claude start");
    for i in 0..8 {
        let (tid, other) = if i % 2 == 0 { ("tab-1", "bob") } else { ("tab-2", "claude") };
        let me = if other == "bob" { "claude" } else { "bob" };
        let from = if i == 0 { "user" } else { other };
        t.write(tid, &[user(&format!("[{from}]: ping")), answer(&format!("@{other}: ping from {me}"))]);
        t.poll();
    }
    let notices: Vec<String> = t.group_events("notice").iter().map(|e| e["text"].as_str().unwrap().to_string()).collect();
    assert_eq!(notices, vec!["Paused: the chats passed 4 messages among themselves. Say something to go on.".to_string()]);
    assert_eq!(t.group_events("relay").len(), 4);
    let (_, view) = t.chat.handle_groups_api("GET", &[&t.gid], &json!({}));
    assert_eq!(view["paused"], true);
    // the user restarts it
    t.group_send("go on");
    let (_, view) = t.chat.handle_groups_api("GET", &[&t.gid], &json!({}));
    assert_eq!(view["paused"], false);
}

#[test]
fn a_member_that_cannot_be_reached_says_so_in_the_group() {
    let t = T::new("unreachable");
    t.bridge.tabs.lock().unwrap().get_mut("tab-2").unwrap().ai_status = "blocked".into();
    t.group_send("@bob hello");
    let err = &t.group_events("error")[0];
    assert_eq!(err["name"], "bob");
    assert_eq!(err["chat"].as_str(), Some(t.bob.as_str()));
    assert!(err["text"].as_str().unwrap().starts_with("could not reach it: "), "{err}");
    // not briefed: the brief goes with the next message that reaches it
    t.bridge.tabs.lock().unwrap().get_mut("tab-2").unwrap().ai_status = "idle".into();
    t.group_send("@bob again");
    assert!(t.sent_to("tab-2")[0].starts_with(BRIEF_HEAD));
}

#[test]
fn a_tab_cannot_reach_a_group_member_that_is_no_tab() {
    let mut t = T::new("notab");
    let (_, made) = t.chat.handle_chats_api("POST", &[], &json!({ "cwd": t.base.display().to_string(), "title": "Dee" }));
    let dee = made["chat"]["id"].as_str().unwrap().to_string();
    let (code, out) = t.chat.handle_groups_api("POST", &[&t.gid, "members"], &json!({ "add": [dee] }));
    assert_eq!(code, 200, "{out}");
    t.write("tab-1", &[user("at the desk"), answer("@dee: hi")]);
    t.poll();
    let errs: Vec<String> = t.chat_events(&t.claude, "error").iter().map(|e| e["text"].as_str().unwrap().to_string()).collect();
    assert_eq!(errs, vec!["could not reach @dee: it is not a tab, so only its group reaches it".to_string()]);
}

#[test]
fn members_join_and_leave_and_the_rest_keep_their_names() {
    let t = T::new("members");
    let (_, made) = t.chat.handle_chats_api("POST", &[], &json!({ "cwd": t.base.display().to_string(), "title": "Dee" }));
    let dee = made["chat"]["id"].as_str().unwrap().to_string();
    t.group_send("@claude hi"); // claude is briefed now
    let (code, out) = t.chat.handle_groups_api("POST", &[&t.gid, "members"], &json!({ "add": [dee], "remove": [t.bob] }));
    assert_eq!(code, 200, "{out}");
    let names: Vec<&str> = out["group"]["members"].as_array().unwrap().iter().map(|m| m["alias"].as_str().unwrap()).collect();
    assert_eq!(names, ["claude", "dee"]);
    let notes: Vec<String> = t.group_events("notice").iter().map(|e| e["text"].as_str().unwrap().to_string()).collect();
    assert_eq!(notes, vec!["bob was taken out of the group.".to_string(), "dee joined the group.".to_string()]);
    // everyone is briefed again, with the new room
    t.group_send("@claude hi again");
    let last = t.sent_to("tab-1").pop().unwrap();
    assert!(last.contains("these members: claude, dee."), "{last}");
    // too few left
    let (code, out) = t.chat.handle_groups_api("POST", &[&t.gid, "members"], &json!({ "remove": [dee] }));
    assert_eq!((code, out["error"].as_str()), (400, Some("a group needs at least two chats: delete the group instead")));
    // a deleted chat leaves its groups, which say so
    assert_eq!(t.chat.handle_chats_api("POST", &[&dee, "delete"], &json!({})).0, 200);
    assert!(t.group_events("notice").iter().any(|e| e["text"] == "dee was deleted and left the group."));
}

#[test]
fn the_group_page_hears_a_members_card_without_a_group_event() {
    let mut t = T::new("stream");
    let frames: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let (chat, gid, f2, s2) = (Arc::clone(&t.chat), t.gid.clone(), Arc::clone(&frames), Arc::clone(&stop));
    let h = std::thread::spawn(move || {
        let kicked = AtomicBool::new(false);
        chat.stream_events(true, &gid, 0, None, &s2, &kicked, |b| {
            f2.lock().unwrap().push(String::from_utf8_lossy(b).into_owned());
            true
        });
    });
    let chats = |f: &Arc<Mutex<Vec<String>>>| f.lock().unwrap().iter().filter(|x| x.contains("event: chat")).cloned().collect::<Vec<_>>();
    let end = Instant::now() + Duration::from_secs(5);
    while chats(&frames).is_empty() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    // a permission menu in tab-1: a card in the member's chat, no group event
    {
        let mut tabs = t.bridge.tabs.lock().unwrap();
        let tab = tabs.get_mut("tab-1").unwrap();
        tab.ai_status = "blocked".into();
        tab.lines = [" Do you want to create a.txt?", " ❯ 1. Yes", "   2. No (esc)", ""].iter().map(|s| s.to_string()).collect();
    }
    t.poll();
    let end = Instant::now() + Duration::from_secs(5);
    let mut got = false;
    while Instant::now() < end && !got {
        got = chats(&frames).iter().any(|f| f.contains("\"name\":\"claude\"") && f.contains("Do you want to create a.txt?"));
        std::thread::sleep(Duration::from_millis(50));
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    t.chat.notify();
    h.join().unwrap();
    assert!(got, "the group page never got the member's card");
}

#[test]
fn a_long_group_turn_keeps_its_answer_for_the_group() {
    let mut t = T::new("long");
    t.group_send("@claude dig in");
    let typed = t.sent_to("tab-1")[0].clone();
    t.write("tab-1", &[user(&typed)]);
    t.poll();
    // more tool calls than the chat keeps in memory, over several looks
    for round in 0..3 {
        let mut lines = Vec::new();
        for i in 0..100 {
            let id = format!("t{round}-{i}");
            lines.push(json!({ "type": "assistant", "message": { "content": [
                { "type": "tool_use", "id": id, "name": "Bash", "input": { "command": "ls" } }] } }));
            lines.push(json!({ "type": "user", "message": { "content": [
                { "type": "tool_result", "tool_use_id": id, "content": "ok" }] } }));
        }
        t.write("tab-1", &lines);
        t.poll();
    }
    t.write("tab-1", &[answer("@bob: found it")]);
    t.poll();
    assert_eq!(t.says(), vec![("claude".to_string(), "@bob: found it".to_string())]);
    assert_eq!(t.sent_to("tab-2").len(), 1);
    assert!(t.sent_to("tab-2")[0].contains("[claude]: @bob: found it"));
}
