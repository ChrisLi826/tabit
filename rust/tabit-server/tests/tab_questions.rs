//! Claude's own AskUserQuestion in a mirrored tab, read from its transcript:
//! one card for the whole form (several questions, multi-select too), and a
//! tap presses the keys that answer it. Ported from Python's
//! MirrorTest "a question the tab asks" tests.

use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tabit_server::bridge::mock::MockBridge;
use tabit_server::{ChatService, MirrorPoller, TabitBridge};

const PERMISSION_SCREEN: &[&str] = &[" Do you want to create a.txt?", " ❯ 1. Yes", "   2. Yes, allow all edits", "   3. No (esc)", ""];

fn questions() -> Value {
    json!([
        { "question": "Pick a color", "header": "Color", "multiSelect": false,
          "options": [{ "label": "Red" }, { "label": "Blue" }, { "label": "Green" }] },
        { "question": "Pick a size", "header": "Size", "multiSelect": false,
          "options": [{ "label": "Small" }, { "label": "Large" }] }
    ])
}

struct T {
    base: PathBuf,
    tx: PathBuf,
    bridge: Arc<MockBridge>,
    b: Arc<dyn TabitBridge>,
    chat: Arc<ChatService>,
    cid: String,
    missed: HashMap<String, usize>,
    rosters: HashMap<String, String>,
    init: HashSet<String>,
}

impl T {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let base = std::env::temp_dir().join(format!("tabit-tabq-{label}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&base).unwrap();
        let tx = base.join("tx.jsonl");
        fs::write(&tx, "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"help me pick\"}}\n").unwrap();
        let bridge = MockBridge::new(base.clone());
        bridge.tabs.lock().unwrap().get_mut("tab-1").unwrap().transcript = tx.to_string_lossy().into_owned();
        let b: Arc<dyn TabitBridge> = bridge.clone();
        let chat = ChatService::new(Arc::clone(&b), base.join("s.sock"), "me@example.com".into());
        chat.set_answer_step(Duration::from_millis(0));
        let mut t = T { base, tx, bridge, b, chat, cid: String::new(), missed: HashMap::new(), rosters: HashMap::new(), init: HashSet::new() };
        t.poll();
        t.cid = t.chat.mirrored_targets().into_iter().find(|(_, id, _)| id == "tab-1").unwrap().0;
        t
    }

    fn poll(&mut self) {
        MirrorPoller::tick_once(&self.b, &self.chat, None, &mut self.missed, &mut self.rosters, &mut self.init);
    }

    fn write(&self, lines: &[Value]) {
        let mut f = OpenOptions::new().append(true).open(&self.tx).unwrap();
        for l in lines {
            writeln!(f, "{l}").unwrap();
        }
    }

    fn ask_in_tab(&self, qs: &Value, qid: &str) {
        self.write(&[json!({ "type": "assistant", "message": { "content": [
            { "type": "tool_use", "id": qid, "name": "AskUserQuestion", "input": { "questions": qs } }] } })]);
    }

    fn answer_in_tab(&self, qid: &str) {
        self.write(&[json!({ "type": "user", "message": { "content": [
            { "type": "tool_result", "tool_use_id": qid, "content": "x" }] } })]);
    }

    fn set(&self, status: &str, lines: &[&str]) {
        let mut tabs = self.bridge.tabs.lock().unwrap();
        let t = tabs.get_mut("tab-1").unwrap();
        t.ai_status = status.to_string();
        t.lines = lines.iter().map(|s| s.to_string()).collect();
    }

    /// The tab asks `qs` and blocks; one look.
    fn asking(label: &str, qs: &Value, qid: &str) -> Self {
        let mut t = T::new(label);
        t.ask_in_tab(qs, qid);
        t.set("blocked", &[]);
        t.poll();
        t.bridge.sent.lock().unwrap().clear();
        t
    }

    fn pending(&self) -> Vec<Value> {
        let (_, v) = self.chat.handle_chats_api("GET", &[&self.cid], &json!({}));
        v["pending"].as_array().cloned().unwrap_or_default()
    }

    fn events(&self, t: &str) -> Vec<Value> {
        let (_, h) = self.chat.chat_history(false, &self.cid, 100_000);
        h["events"].as_array().unwrap().iter().filter(|e| e["t"] == t).cloned().collect()
    }

    fn keys(&self) -> Vec<String> {
        self.bridge.sent.lock().unwrap().iter().filter(|(_, op, _)| op == "key").map(|(_, _, k)| k.clone()).collect()
    }

    fn answer(&self, body: Value) -> (u16, Value) {
        self.chat.handle_chats_api("POST", &[&self.cid, "answer"], &body)
    }
}

impl Drop for T {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

#[test]
fn a_question_in_the_tab_becomes_one_card_with_all_its_questions() {
    let mut t = T::asking("card", &questions(), "tu9");
    let cards = t.pending();
    assert_eq!(cards.len(), 1, "{cards:?}");
    let ev = &cards[0];
    assert_eq!((ev["rid"].as_str(), ev["tool"].as_str(), ev["id"].as_str()), (Some("tab-tu9"), Some("AskUserQuestion"), Some("tu9")));
    assert_eq!(ev["questions"], questions());
    assert_eq!(ev["summary"], "Pick a color");
    let (_, list) = t.chat.handle_chats_api("GET", &[], &json!({}));
    let row = list["chats"].as_array().unwrap().iter().find(|c| c["id"] == t.cid.as_str()).unwrap().clone();
    assert_eq!(row["state"], "waiting");
    t.poll(); // again: still one card
    assert_eq!(t.pending().len(), 1);
    assert_eq!(t.events("ask").len(), 1);
}

#[test]
fn tapping_the_answers_presses_the_keys_that_answer_the_tab() {
    let mut t = T::asking("tap", &questions(), "tu9");
    let answers = json!({ "Pick a color": "Blue", "Pick a size": "Small" });
    let (code, out) = t.answer(json!({ "rid": "tab-tu9", "allow": true, "answers": answers }));
    assert_eq!(code, 200, "{out}");
    assert_eq!(t.keys(), ["2", "1", "1"]); // Blue, Small, submit
    assert!(t.pending().is_empty());
    let last = t.events("answered").pop().unwrap();
    assert_eq!((last["allow"].as_bool(), &last["answers"]), (Some(true), &answers));
    t.poll(); // the transcript is not caught up: no second card
    assert!(t.pending().is_empty());
    assert_eq!(t.events("ask").len(), 1);
}

#[test]
fn one_question_needs_no_submit_and_skip_presses_escape() {
    let one = json!([questions()[0].clone()]);
    let t = T::asking("one", &one, "tu9");
    assert_eq!(t.answer(json!({ "rid": "tab-tu9", "allow": true, "answers": { "Pick a color": "Green" } })).0, 200);
    assert_eq!(t.keys(), ["3"]);
    let t2 = T::asking("skip", &one, "tu9");
    assert_eq!(t2.answer(json!({ "rid": "tab-tu9", "allow": false })).0, 200);
    assert_eq!(t2.keys(), ["esc"]);
}

#[test]
fn a_question_with_previews_takes_enter_after_its_number() {
    let color = json!({ "question": "Pick a color", "multiSelect": false, "options": [
        { "label": "Red", "preview": "[red]" }, { "label": "Blue", "preview": "[blue]" }, { "label": "Green", "preview": "[green]" }] });
    let t = T::asking("pv", &json!([color.clone(), questions()[1].clone()]), "tu9");
    let (code, out) = t.answer(json!({ "rid": "tab-tu9", "allow": true,
        "answers": { "Pick a color": "Blue", "Pick a size": "Large" } }));
    assert_eq!(code, 200, "{out}");
    assert_eq!(t.keys(), ["2", "enter", "2", "1"]);
}

#[test]
fn a_wrong_answer_is_refused_and_the_card_stays() {
    let t = T::asking("wrong", &questions(), "tu9");
    let (code, out) = t.answer(json!({ "rid": "tab-tu9", "allow": true, "answers": { "Pick a color": "Purple" } }));
    assert_eq!(code, 409, "{out}");
    assert!(t.keys().is_empty());
    assert_eq!(t.pending().len(), 1);
}

#[test]
fn the_card_goes_when_the_tab_is_answered_there() {
    let mut t = T::asking("there", &questions(), "tu9");
    t.answer_in_tab("tu9");
    t.set("working", &[]);
    t.poll();
    assert!(t.pending().is_empty());
    let last = t.events("answered").pop().unwrap();
    assert_eq!((last["rid"].as_str(), last["why"].as_str()), (Some("tab-tu9"), Some("answered in the tab")));
}

#[test]
fn a_question_answered_at_the_desk_is_not_answered_again() {
    // the card is up, the tab was answered at the desk, the phone has not
    // looked again yet: a tap must not press keys into the next prompt
    let t = T::asking("desk", &questions(), "tu9");
    t.answer_in_tab("tu9");
    t.set("working", &[]);
    let (code, out) = t.answer(json!({ "rid": "tab-tu9", "allow": false }));
    assert_eq!(code, 409);
    assert!(out["error"].as_str().unwrap().contains("no longer"), "{out}");
    assert!(t.keys().is_empty());
    assert!(t.pending().is_empty());
}

#[test]
fn no_card_for_an_answered_or_oversized_question() {
    let mut t = T::new("none");
    t.ask_in_tab(&questions(), "tu9");
    t.answer_in_tab("tu9");
    t.set("blocked", &[]);
    t.poll();
    assert!(t.pending().is_empty());
    // five options: no card, and the screen's menu is not used for it either
    let five: Vec<Value> = (0..5).map(|i| json!({ "label": i.to_string() })).collect();
    let too_many = json!([{ "question": "Pick a color", "multiSelect": false, "options": five }]);
    let mut t2 = T::new("big");
    t2.ask_in_tab(&too_many, "tu10");
    t2.set("blocked", &[" Pick a color", " ❯ 1. 0", "   2. 1", " Esc to cancel"]);
    t2.poll();
    assert!(t2.pending().is_empty());
}

#[test]
fn a_multi_select_question_card_toggles_and_submits() {
    let mut multi = questions()[0].clone();
    multi["multiSelect"] = json!(true);
    let qs = json!([multi]);
    let t = T::asking("multi", &qs, "tu9");
    assert_eq!(t.pending().len(), 1);
    let (code, out) = t.answer(json!({ "rid": "tab-tu9", "allow": true, "answers": { "Pick a color": ["Red", "Green", "Red"] } }));
    assert_eq!(code, 200, "{out}");
    // the second Red is dropped; Right goes to the Submit tab and "1" submits
    assert_eq!(t.keys(), ["1", "3", "right", "1"]);
    assert_eq!(t.events("answered").pop().unwrap()["answers"], json!({ "Pick a color": ["Red", "Green", "Red"] }));

    let t2 = T::asking("multi2", &qs, "tu10");
    for bad in [json!([]), json!(["Purple"])] {
        assert_eq!(t2.answer(json!({ "rid": "tab-tu10", "allow": true, "answers": { "Pick a color": bad } })).0, 409);
    }
    assert_eq!(t2.pending().len(), 1);
    assert!(t2.keys().is_empty());
    assert_eq!(t2.answer(json!({ "rid": "tab-tu10", "allow": false })).0, 200);
    assert_eq!(t2.keys(), ["esc"]);
}

#[test]
fn mixed_multi_and_single_select_questions_press_right_then_submit() {
    let mut qs = questions();
    qs[0]["multiSelect"] = json!(true);
    let t = T::asking("mixed", &qs, "tu9");
    let (code, out) = t.answer(json!({ "rid": "tab-tu9", "allow": true,
        "answers": { "Pick a color": ["Red", "Blue"], "Pick a size": "Small" } }));
    assert_eq!(code, 200, "{out}");
    assert_eq!(t.keys(), ["1", "2", "right", "1", "1"]);
}

#[test]
fn an_answered_tab_question_does_not_fall_back_to_a_screen_card() {
    let mut t = T::new("fallback");
    t.ask_in_tab(&json!([questions()[0].clone()]), "tu9");
    t.set("blocked", &[" Pick a color", " ❯ 1. Red", "   2. Blue", " Esc to cancel"]);
    t.poll();
    assert_eq!(t.answer(json!({ "rid": "tab-tu9", "allow": false })).0, 200);
    assert!(t.pending().is_empty());
    // the transcript has not caught up yet: no scr-... card instead
    t.poll();
    assert!(t.pending().is_empty());
}

#[test]
fn an_orphaned_ask_before_a_later_turn_does_not_block_the_screen_menu() {
    let mut t = T::new("orphan");
    t.ask_in_tab(&json!([questions()[0].clone()]), "tu9"); // never got a tool_result
    t.write(&[json!({ "type": "user", "message": { "content": "continue" } })]);
    t.set("blocked", PERMISSION_SCREEN);
    t.poll();
    let cards = t.pending();
    assert_eq!(cards.len(), 1);
    assert!(cards[0]["rid"].as_str().unwrap().starts_with("scr-"));
}

#[test]
fn a_command_card_says_what_it_is_for() {
    let mut t = T::new("about");
    let screen: &[&str] = &[" │ cd /tmp/x; rm -f", " │  old/*", "╌╌╌╌╌╌╌╌", " │ Dangerous rm operation on 'old/*'", " Do you want to proceed?", " ❯ 1. Yes", "   2. No", ""];
    t.set("blocked", screen);
    t.poll();
    // the transcript is behind: the card is there, with what the screen says
    let cards = t.pending();
    assert_eq!((cards.len(), &cards[0]["about"]["cmd"], &cards[0]["about"]["why"]), (1, &json!(""), &json!("Dangerous rm operation on 'old/*'")));
    t.write(&[json!({ "type": "assistant", "message": { "content": [{ "type": "tool_use", "id": "b1", "name": "Bash",
        "input": { "command": "cd /tmp/x; rm -f old/*", "description": "Clean the old files" } }] } })]);
    t.poll();
    let now = t.pending();
    assert_eq!((now.len(), &now[0]["rid"]), (1, &cards[0]["rid"]));
    let about = &now[0]["about"];
    assert_eq!((&about["for"], &about["cmd"], &about["lines"]), (&json!("Clean the old files"), &json!("cd /tmp/x; rm -f old/*"), &json!(1)));
    assert_eq!((&about["look"], &about["helper"]), (&json!(["cd /tmp/x", "rm -f old/*"]), &json!(false)));
    // sent once more, not at every look
    t.poll();
    assert_eq!(t.events("ask").len(), 2);
    assert_eq!(t.answer(json!({ "rid": now[0]["rid"], "allow": true, "answers": { "Do you want to proceed?": "Yes" } })).0, 200);

    // another menu keeps its own card
    let mut t = T::new("about2");
    t.set("blocked", PERMISSION_SCREEN);
    t.poll();
    assert!(t.pending()[0].get("about").is_none());
}

/// Two commands that look the same on the screen (their tops are cut).
fn two_alike(label: &str) -> (T, Value) {
    let mut t = T::new(label);
    let run = |id: &str, cmd: &str, what: &str| json!({ "type": "assistant", "message": { "content": [{ "type": "tool_use", "id": id,
        "name": "Bash", "input": { "command": cmd, "description": what } }] } });
    t.write(&[run("a", "rm -rf /tmp/scratch\necho done", "Empty the scratch folder")]);
    t.set("blocked", &[" │ echo done", "╌╌╌╌╌╌╌╌", " │ Dangerous rm operation", " Do you want to proceed?", " ❯ 1. Yes", "   2. No", ""]);
    t.poll();
    let card = t.pending()[0].clone();
    assert_eq!(card["about"]["for"], json!("Empty the scratch folder"));
    // answered at the desk; the next one asks, and nobody has looked since
    t.write(&[json!({ "type": "user", "message": { "content": [{ "type": "tool_result", "tool_use_id": "a", "content": "ok" }] } }),
        run("b", "rm -rf /home/x/data\necho done", "Drop the data")]);
    (t, card)
}

#[test]
fn a_yes_is_only_for_the_command_on_the_card() {
    let yes = |card: &Value| json!({ "rid": card["rid"], "allow": true, "key": card["about"]["key"], "answers": { "Do you want to proceed?": "Yes" } });
    let (mut t, card) = two_alike("alike");
    // a page that sends no key is stopped too
    let mut old = yes(&card);
    old.as_object_mut().unwrap().remove("key");
    for body in [yes(&card), old] {
        let (code, out) = t.answer(body);
        assert_eq!((code, t.keys().len()), (409, 0), "{out}");
        assert!(out["error"].as_str().unwrap().contains("another command"), "{out}");
    }
    // the same card now says what it is about, and takes the answer
    t.poll();
    let now = t.pending();
    assert_eq!((now.len(), &now[0]["rid"], &now[0]["about"]["for"]), (1, &card["rid"], &json!("Drop the data")));
    assert_eq!(t.answer(yes(&card)).0, 409);
    assert_eq!(t.answer(yes(&now[0])).0, 200);
    assert_eq!(t.keys(), ["1"]);

    // the tab's transcript is known a moment after the card is made
    let mut t = T::new("late");
    let path = t.tx.to_string_lossy().into_owned();
    t.write(&[json!({ "type": "assistant", "message": { "content": [{ "type": "tool_use", "id": "a", "name": "Bash",
        "input": { "command": "rm -rf x\necho done", "description": "Tidy" } }] } })]);
    let set = |t: &T, p: &str| t.bridge.tabs.lock().unwrap().get_mut("tab-1").unwrap().transcript = p.to_string();
    set(&t, "");
    t.set("blocked", &[" │ echo done", "╌╌╌╌╌╌╌╌", " │ Dangerous rm operation", " Do you want to proceed?", " ❯ 1. Yes", "   2. No", ""]);
    t.poll();
    set(&t, &path);
    t.poll();
    let card = t.pending().pop().unwrap();
    assert_eq!(card["about"]["for"], json!("Tidy"));
    assert_eq!(t.answer(yes(&card)).0, 200);

    // a look alone is enough to change the card
    let (mut t, card) = two_alike("alike2");
    t.poll();
    assert_eq!(t.pending()[0]["about"]["for"], json!("Drop the data"));
    assert_eq!((t.answer(yes(&card)).0, t.keys().len()), (409, 0));
}

#[test]
fn typing_waits_while_the_card_is_open() {
    let t = T::asking("typing", &questions(), "tu9");
    let (code, out) = t.chat.handle_chats_api("POST", &[&t.cid, "send"], &json!({ "text": "hello" }));
    assert_eq!(code, 409);
    assert!(out["error"].as_str().unwrap().contains("card"), "{out}");
    assert!(t.bridge.sent.lock().unwrap().is_empty());
}

#[test]
fn the_ask_card_comes_after_the_lines_that_ask_it() {
    let t = T::asking("order", &questions(), "tu9");
    let (_, h) = t.chat.chat_history(false, &t.cid, 100_000);
    let kinds: Vec<&str> = h["events"].as_array().unwrap().iter().filter_map(|e| e["t"].as_str()).collect();
    let ask = kinds.iter().position(|k| *k == "ask").unwrap();
    let tool = kinds.iter().position(|k| *k == "tool").unwrap();
    assert!(tool < ask, "{kinds:?}");
}
