//! Section 7 of the port gap list: what tabit_chat.py's chat back end does
//! for a mirrored tab that the Rust port missed. Claude's guess at the next
//! line, the model from the transcript, the Planner's comments, the held
//! handoff, the tab-to-tab hop count, wake, Grok's stop note, and the first
//! look's size.

use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tabit_server::bridge::mock::{MockBridge, MockTab};
use tabit_server::{ChatService, MirrorPoller, TabitBridge};

struct T {
    base: PathBuf,
    bridge: Arc<MockBridge>,
    b: Arc<dyn TabitBridge>,
    chat: Arc<ChatService>,
    missed: HashMap<String, usize>,
    rosters: HashMap<String, String>,
    init: HashSet<String>,
}

impl T {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let base = std::env::temp_dir().join(format!("tabit-back-{label}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&base).unwrap();
        let bridge = MockBridge::new(base.clone());
        let b: Arc<dyn TabitBridge> = bridge.clone();
        let chat = ChatService::new(Arc::clone(&b), base.join("s.sock"), "me@example.com".into());
        T { base, bridge, b, chat, missed: HashMap::new(), rosters: HashMap::new(), init: HashSet::new() }
    }

    fn poll(&mut self) {
        MirrorPoller::tick_once(&self.b, &self.chat, None, &mut self.missed, &mut self.rosters, &mut self.init);
    }

    fn cid_of(&self, tid: &str) -> String {
        self.chat.mirrored_targets().into_iter().find(|(_, t, _)| t == tid).unwrap().0
    }

    fn view(&self, cid: &str) -> Value {
        self.chat.handle_chats_api("GET", &[cid], &json!({})).1
    }

    fn events(&self, cid: &str) -> Vec<Value> {
        self.chat.chat_history(false, cid, 100_000).1["events"].as_array().cloned().unwrap_or_default()
    }

    fn texts(&self, cid: &str, t: &str) -> Vec<String> {
        self.events(cid).iter().filter(|e| e["t"] == t).map(|e| e["text"].as_str().unwrap_or("").to_string()).collect()
    }

    fn set_status(&self, tid: &str, status: &str) {
        self.bridge.tabs.lock().unwrap().get_mut(tid).unwrap().ai_status = status.to_string();
    }

    fn set_transcript(&self, tid: &str, path: &Path) {
        self.bridge.tabs.lock().unwrap().get_mut(tid).unwrap().transcript = path.to_string_lossy().into_owned();
    }

    fn add_tab(&self, id: &str, title: &str) {
        let mut tabs = self.bridge.tabs.lock().unwrap();
        let mut t: MockTab = tabs["tab-1"].clone();
        t.id = id.to_string();
        t.title = title.to_string();
        t.transcript = String::new();
        tabs.insert(id.to_string(), t);
    }

    fn ops(&self, op: &str) -> Vec<(String, Value)> {
        self.bridge.ops.lock().unwrap().iter().filter(|(o, _, _)| o == op).map(|(_, t, b)| (t.clone(), b.clone())).collect()
    }
}

impl Drop for T {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn append(path: &Path, line: Value) {
    let mut f = OpenOptions::new().create(true).append(true).open(path).unwrap();
    writeln!(f, "{line}").unwrap();
}

fn said(text: &str, model: &str) -> Value {
    json!({ "type": "assistant", "message": { "role": "assistant", "model": model, "content": [{ "type": "text", "text": text }] } })
}

/// A Claude screen as tmux -e gives it, with a faint guess in its box.
fn guess_pane(guess: &str) -> String {
    let border = format!("\x1b[38;5;244m{}", "─".repeat(40));
    format!("\x1b[39m● Done.\n\n{border}\n\x1b[39m❯\u{a0}\x1b[2m{guess}\x1b[0m\n{border}\n  ◆ Opus 5.5\n")
}

#[test]
fn the_next_line_guess_shows_only_while_a_page_watches() {
    let mut t = T::new("suggest");
    t.poll();
    let cid = t.cid_of("tab-1");
    t.set_status("tab-1", "ready");
    t.bridge.screen_ansi.lock().unwrap().insert("tab-1".into(), guess_pane("commit it"));
    // no page: the screen is not even read
    t.poll();
    assert_eq!(*t.bridge.screen_ansi_asks.lock().unwrap(), 0);
    assert_eq!(t.view(&cid)["suggest"], "");

    // a page opens the chat's stream: the guess shows
    let stop = Arc::new(AtomicBool::new(false));
    let kicked = Arc::new(AtomicBool::new(false));
    let page = {
        let (chat, cid, stop, kicked) = (Arc::clone(&t.chat), cid.clone(), Arc::clone(&stop), Arc::clone(&kicked));
        thread::spawn(move || chat.stream_events(false, &cid, 0, None, &stop, &kicked, |_| true))
    };
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        t.poll();
        if t.view(&cid)["suggest"] == "commit it" {
            break;
        }
        assert!(Instant::now() < end, "the guess never showed");
        thread::sleep(Duration::from_millis(50));
    }
    // the tab works: the guess goes, and the screen is not read for it
    let asked = *t.bridge.screen_ansi_asks.lock().unwrap();
    t.set_status("tab-1", "working");
    t.poll();
    assert_eq!(t.view(&cid)["suggest"], "");
    assert_eq!(*t.bridge.screen_ansi_asks.lock().unwrap(), asked);
    // the page closes: no more looks
    stop.store(true, Ordering::Relaxed);
    page.join().unwrap();
    t.set_status("tab-1", "ready");
    t.poll();
    assert_eq!(*t.bridge.screen_ansi_asks.lock().unwrap(), asked);
    assert_eq!(t.view(&cid)["suggest"], "");
    // nothing was typed into the tab for any of it
    assert!(t.bridge.sent.lock().unwrap().is_empty());
}

#[test]
fn a_tabs_model_comes_from_its_transcript_and_goes_when_its_ai_changes() {
    let mut t = T::new("model");
    let tx = t.base.join("claude.jsonl");
    append(&tx, json!({ "type": "user", "message": { "role": "user", "content": "hi" } }));
    append(&tx, said("hello", "claude-opus-5-5"));
    t.set_transcript("tab-1", &tx);
    t.poll();
    let cid = t.cid_of("tab-1");
    let model = |t: &T| t.view(&cid)["meta"]["tab"]["model"].as_str().unwrap_or("").to_string();
    assert_eq!(model(&t), "claude-opus-5-5");
    // the model that answered last
    append(&tx, said("again", "claude-sonnet-5"));
    t.poll();
    assert_eq!(model(&t), "claude-sonnet-5");
    // the list's next look keeps it
    t.poll();
    assert_eq!(model(&t), "claude-sonnet-5");

    // tabit started Codex in the tab: the old model goes at once
    t.bridge.tab_logins.lock().unwrap().insert("tab-1".into(), ("codex".into(), String::new()));
    t.bridge.tabs.lock().unwrap().get_mut("tab-1").unwrap().transcript = String::new();
    t.poll();
    assert_eq!(t.view(&cid)["meta"]["tab"]["cli"], "codex");
    assert_eq!(model(&t), "");
    // and Codex's own comes from its transcript
    let rollout = t.base.join("rollout.jsonl");
    append(&rollout, json!({ "type": "turn_context", "payload": { "model": "gpt-5.6" } }));
    t.set_transcript("tab-1", &rollout);
    t.poll();
    assert_eq!(model(&t), "gpt-5.6");
    // the page's Save sends the model it shows: an untouched one restarts nothing
    let (code, out) = t.chat.handle_chats_api("POST", &[&cid, "edit"], &json!({ "title": "claude", "mode": "ask", "model": "gpt-5.6", "effort": "" }));
    assert_eq!(code, 200, "{out}");
    assert!(t.ops("model").is_empty() && t.ops("account").is_empty());

    // tabit started again, the chat's place in the file kept and its model
    // lost: the tail is read once for it
    let dir = t.b.share_dir().join("chats").join(&cid);
    let mut meta: Value = serde_json::from_str(&fs::read_to_string(dir.join("meta.json")).unwrap()).unwrap();
    meta["tab"]["model"] = json!("");
    fs::write(dir.join("meta.json"), meta.to_string()).unwrap();
    t.chat = ChatService::new(Arc::clone(&t.b), t.base.join("s2.sock"), "me@example.com".into());
    t.init.clear();
    t.poll();
    assert_eq!(model(&t), "gpt-5.6");
}

#[test]
fn a_comment_brings_back_a_gone_planner_chat_and_says_what_did_not_go() {
    let mut t = T::new("plan");
    t.add_tab("tab-2", "ben");
    t.poll();
    t.set_status("tab-2", "blocked");
    // the manager's tab was closed: its chat is gone
    fs::write(t.b.planner_conf(), r#"{"manager": "gone1", "intro": "gone1"}"#).unwrap();
    fs::write(t.b.planner_file(), "- [ ] ship it\n  Assigned: @ben\n").unwrap();
    let (_, look) = t.chat.handle_planner_api("GET", &[], &json!({}));
    assert_eq!(look["manager"]["gone"], true);
    let item = look["items"][0].clone();
    let (code, out) = t.chat.handle_planner_api("POST", &["comment"], &json!({ "i": item["i"], "block": item["block"], "text": "is it done?" }));
    assert_eq!(code, 200, "{out}");
    // a new Planner tab and chat, told its job and the comment once it is up
    assert_eq!(t.ops("new").len(), 1);
    assert_eq!(out["manager"]["gone"], false, "{out}");
    let mid = out["manager"]["id"].as_str().unwrap().to_string();
    assert_eq!(out["told"], json!(["Planner"]), "{out}");
    let held: Vec<String> = t.view(&mid)["queued"].as_array().unwrap().iter()
        .filter(|q| q["held"] == true).map(|q| q["text"].as_str().unwrap_or("").to_string()).collect();
    assert_eq!(held.len(), 2, "{held:?}");
    assert!(held[0].starts_with("You now keep my planner") && held[1].contains("is it done?"), "{held:?}");
    // the assigned tab asks something: its note did not go, and the page hears why
    let err = out["error"].as_str().unwrap_or("");
    assert!(err.starts_with("ben: That tab asks something"), "{out}");
    // a second comment finds the manager there: no second tab
    let (_, out2) = t.chat.handle_planner_api("POST", &["comment"], &json!({ "i": item["i"], "block": item["block"], "text": "and now?" }));
    assert_eq!(t.ops("new").len(), 1, "{out2}");
}

#[test]
fn switch_ai_waits_for_held_lines_and_its_handoff_can_be_taken_back() {
    let mut t = T::new("switch");
    let tx = t.base.join("tx.jsonl");
    append(&tx, json!({ "type": "user", "message": { "role": "user", "content": "why is the build red?" } }));
    t.set_transcript("tab-1", &tx);
    t.poll();
    let cid = t.cid_of("tab-1");
    let (code, out) = t.chat.handle_chats_api("POST", &[&cid, "switch"], &json!({ "cli": "grok" }));
    assert_eq!(code, 200, "{out}");
    // the handoff waits as a held line
    let held: Vec<Value> = t.view(&cid)["queued"].as_array().unwrap().iter().filter(|q| q["held"] == true).cloned().collect();
    assert_eq!(held.len(), 1, "{held:?}");
    assert!(held[0]["text"].as_str().unwrap().contains("why is the build red?"), "{held:?}");
    // another switch now would leave it with no handoff before it
    let (code, out) = t.chat.handle_chats_api("POST", &[&cid, "switch"], &json!({ "cli": "codex" }));
    assert_eq!((code, out["error"].as_str()), (409, Some("lines still wait to go in: take them back first")));
    assert_eq!(t.ops("switch").len(), 1);
    // taken back: it never goes, and the switch is free again
    let key = held[0]["key"].as_str().unwrap();
    let (code, out) = t.chat.handle_chats_api("POST", &[&cid, "unqueue"], &json!({ "key": key }));
    assert_eq!(code, 200, "{out}");
    t.chat.set_handoff_settle(Duration::from_millis(0));
    t.set_status("tab-1", "idle");
    t.poll();
    t.poll();
    assert!(t.bridge.sent.lock().unwrap().is_empty());
    assert_eq!(t.chat.handle_chats_api("POST", &[&cid, "switch"], &json!({ "cli": "codex" })).0, 200);
}

#[test]
fn the_user_typing_into_a_tab_starts_its_hop_count_over() {
    let mut t = T::new("hops");
    t.add_tab("tab-2", "ben");
    let (tx1, tx2) = (t.base.join("a.jsonl"), t.base.join("b.jsonl"));
    // a first line each, so the first look has read them (a first look's past is not passed on)
    append(&tx1, said("ready", "m"));
    append(&tx2, said("ready", "m"));
    t.set_transcript("tab-1", &tx1);
    t.set_transcript("tab-2", &tx2);
    t.poll();
    let cid1 = t.cid_of("tab-1");
    // the two tabs talk among themselves until the hop limit pauses them
    for i in 0..7 {
        if i % 2 == 0 {
            append(&tx1, said(&format!("@ben: ping {i}"), "m"));
        } else {
            append(&tx2, said(&format!("@claude: pong {i}"), "m"));
        }
        t.poll();
    }
    let paused = |t: &T| t.texts(&cid1, "notice").iter().filter(|n| n.starts_with("Paused: tabs passed")).count();
    assert_eq!(paused(&t), 1);
    // the user writes to the tab from the page: it may talk again
    assert_eq!(t.chat.handle_chats_api("POST", &[&cid1, "send"], &json!({ "text": "go on" })).0, 200);
    t.bridge.sent.lock().unwrap().clear();
    append(&tx1, said("@ben: once more", "m"));
    t.poll();
    assert_eq!(paused(&t), 1);
    let sent = t.bridge.sent.lock().unwrap().clone();
    assert!(sent.iter().any(|(id, _, text)| id == "tab-2" && text.contains("[from @claude]: @ben: once more")), "{sent:?}");
}

#[test]
fn wake_of_a_tab_that_is_up_does_nothing_and_a_stopped_task_looks_at_once() {
    let mut t = T::new("wake");
    t.poll();
    let cid = t.cid_of("tab-1");
    t.set_status("tab-1", "idle");
    assert_eq!(t.chat.handle_chats_api("POST", &[&cid, "wake"], &json!({})), (200, json!({ "ok": true })));
    assert!(t.ops("wake").is_empty());
    assert!(!t.chat.take_poll_now());
    t.set_status("tab-1", "exited");
    assert_eq!(t.chat.handle_chats_api("POST", &[&cid, "wake"], &json!({})).0, 200);
    assert_eq!(t.ops("wake").len(), 1);
    assert!(t.chat.take_poll_now() && !t.chat.take_poll_now());
    // the next look still sees it starting: no line waits, so nothing is said
    t.poll();
    assert!(t.texts(&cid, "error").is_empty(), "{:?}", t.texts(&cid, "error"));
    // a line sent meanwhile waits until it is up, then goes
    assert_eq!(t.chat.handle_chats_api("POST", &[&cid, "send"], &json!({ "text": "hello" })).1["held"], true);
    t.set_status("tab-1", "idle");
    t.poll();
    assert!(t.bridge.sent.lock().unwrap().iter().any(|(_, op, text)| op == "send" && text == "hello"));
    // Stop on a background task: the poller looks now, not in 2 s
    assert_eq!(t.chat.handle_chats_api("POST", &[&cid, "bg-stop"], &json!({ "task_id": "b1" })).0, 200);
    assert!(t.chat.take_poll_now());
}

#[test]
fn a_waiting_line_outlives_a_restart_and_goes_once() {
    let mut t = T::new("held");
    t.poll();
    let cid = t.cid_of("tab-1");
    let restart = |t: &mut T| {
        t.chat = ChatService::new(Arc::clone(&t.b), t.base.join("s.sock"), "me@example.com".into());
        (t.missed, t.rosters, t.init) = Default::default();
    };
    let waiting = |t: &T| -> Vec<(String, String)> {
        let s = |v: &Value| v.as_str().unwrap_or("").to_string();
        t.view(&cid)["queued"].as_array().unwrap().iter().filter(|q| q["held"] == true).map(|q| (s(&q["key"]), s(&q["text"]))).collect()
    };
    let went = |t: &T| t.bridge.sent.lock().unwrap().iter().filter(|(_, op, _)| op == "send").map(|(_, _, text)| text.clone()).collect::<Vec<_>>();
    let send = |t: &T, text: &str| assert_eq!(t.chat.handle_chats_api("POST", &[&cid, "send"], &json!({ "text": text })).1["held"], true);
    // three lines wait for a tab that starts again; one is taken back
    t.set_status("tab-1", "exited");
    assert_eq!(t.chat.handle_chats_api("POST", &[&cid, "wake"], &json!({})).0, 200);
    for text in ["first", "second", "third"] {
        send(&t, text);
    }
    let before = waiting(&t);
    assert_eq!(t.chat.handle_chats_api("POST", &[&cid, "unqueue"], &json!({ "key": before[1].0 })).0, 200);
    // tabit starts again: the other two still wait, under the same keys
    restart(&mut t);
    assert_eq!(waiting(&t), [before[0].clone(), before[2].clone()]);
    // not into an AI that has only just started, and nothing is said about it
    t.set_status("tab-1", "idle");
    t.poll();
    assert!(went(&t).is_empty() && t.texts(&cid, "error").is_empty());
    // a line sent meanwhile goes behind them
    send(&t, "fourth");
    t.chat.set_handoff_settle(Duration::ZERO);
    t.poll();
    assert_eq!(went(&t), ["first", "third", "fourth"]);
    // each went once: nothing is left for the next start
    restart(&mut t);
    t.chat.set_handoff_settle(Duration::ZERO);
    t.poll();
    assert!(waiting(&t).is_empty());
    assert_eq!(went(&t).len(), 3);
}

#[test]
fn grok_still_working_after_ctrl_c_gets_a_note() {
    let mut t = T::new("grok");
    t.bridge.tab_logins.lock().unwrap().insert("tab-1".into(), ("grok".into(), String::new()));
    t.poll();
    let cid = t.cid_of("tab-1");
    t.chat.set_grok_look(Duration::from_millis(50));
    t.set_status("tab-1", "working");
    assert_eq!(t.chat.handle_chats_api("POST", &[&cid, "stop"], &json!({})).1["ok"], true);
    assert!(t.bridge.sent.lock().unwrap().iter().any(|(_, op, k)| op == "key" && k == "ctrl-c"));
    let note = "Grok has not stopped yet. If it asks about its sub-agents, answer in the tab.";
    let end = Instant::now() + Duration::from_secs(5);
    while !t.texts(&cid, "notice").iter().any(|n| n == note) {
        assert!(Instant::now() < end, "no note");
        thread::sleep(Duration::from_millis(20));
    }
    // a second chat whose Grok stopped in time: no note
    let mut t2 = T::new("grok2");
    t2.bridge.tab_logins.lock().unwrap().insert("tab-1".into(), ("grok".into(), String::new()));
    t2.poll();
    let cid2 = t2.cid_of("tab-1");
    t2.chat.set_grok_look(Duration::from_millis(100));
    t2.set_status("tab-1", "working");
    assert_eq!(t2.chat.handle_chats_api("POST", &[&cid2, "stop"], &json!({})).1["ok"], true);
    t2.set_status("tab-1", "idle");
    thread::sleep(Duration::from_millis(300));
    assert!(!t2.texts(&cid2, "notice").iter().any(|n| n == note));
}

#[test]
fn the_first_look_shows_up_to_300_events_of_the_last_mib() {
    let mut t = T::new("first");
    let tx = t.base.join("long.jsonl");
    for i in 0..350 {
        append(&tx, said(&format!("line {i}"), "m"));
    }
    t.set_transcript("tab-1", &tx);
    t.poll();
    let cid = t.cid_of("tab-1");
    // counted on disk: the chat keeps only the newest 200 in memory
    let log = fs::read_to_string(t.b.share_dir().join("chats").join(&cid).join("events.jsonl")).unwrap();
    let shown: Vec<String> = log.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|e| e["t"] == "text").map(|e| e["text"].as_str().unwrap_or("").to_string()).collect();
    assert_eq!(shown.len(), 300);
    assert_eq!(shown.last().map(String::as_str), Some("line 349"));
}
