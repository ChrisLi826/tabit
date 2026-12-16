//! What the page sends must reach the GUI as Python passes it on: the New
//! chat form's fields, a tab chat's model and login from Settings, and the
//! Planner's note to a new manager.

use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tabit_server::bridge::mock::MockBridge;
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
        let base = std::env::temp_dir().join(format!("tabit-par-{label}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&base).unwrap();
        let bridge = MockBridge::new(base.clone());
        let b: Arc<dyn TabitBridge> = bridge.clone();
        let chat = ChatService::new(Arc::clone(&b), base.join("s.sock"), "me@example.com".into());
        let mut t = T { base, bridge, b, chat, missed: HashMap::new(), rosters: HashMap::new(), init: HashSet::new() };
        t.poll();
        t
    }

    fn poll(&mut self) {
        MirrorPoller::tick_once(&self.b, &self.chat, None, &mut self.missed, &mut self.rosters, &mut self.init);
    }

    fn ops(&self, op: &str) -> Vec<(String, Value)> {
        self.bridge.ops.lock().unwrap().iter().filter(|(o, _, _)| o == op).map(|(_, t, b)| (t.clone(), b.clone())).collect()
    }

    fn cid_of(&self, tid: &str) -> String {
        self.chat.mirrored_targets().into_iter().find(|(_, t, _)| t == tid).unwrap().0
    }

    fn set_cli(&self, cid: &str, cli: &str) {
        self.set_tab(cid, json!({ "cli": cli }));
    }

    /// Change the tab fields a chat keeps on disk (as after the tab's AI or
    /// model changed); a new ChatService reads them.
    fn set_tab(&self, cid: &str, fields: Value) {
        let dir = self.bridge.share_dir().join("chats").join(cid);
        let mut meta: Value = serde_json::from_str(&fs::read_to_string(dir.join("meta.json")).unwrap()).unwrap();
        for (k, v) in fields.as_object().unwrap() {
            meta["tab"][k] = v.clone();
        }
        fs::write(dir.join("meta.json"), meta.to_string()).unwrap();
    }
}

impl Drop for T {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

#[test]
fn the_new_chat_forms_fields_reach_the_gui() {
    let t = T::new("newtab");
    let cwd = t.base.display().to_string();
    *t.bridge.accounts.lock().unwrap() = json!({ "claude": [{ "name": "work", "cli": "" }], "codex": [] });
    let rid = "0b5e2f4a-1c2d-4e5f-8a9b-0c1d2e3f4a5b";
    let (code, out) = t.chat.handle_chats_api("POST", &[], &json!({
        "kind": "tab", "cli": "claude", "cwd": cwd, "group": "red", "group_name": "  Backend ",
        "title": "API work", "account": "work", "model": "opus", "effort": "high", "resume": rid,
    }));
    assert_eq!(code, 200, "{out}");
    let (_, want) = t.ops("new").pop().unwrap();
    assert_eq!(want["group_name"], "Backend");
    assert_eq!(want["resume"], rid);
    assert_eq!((want["account"].as_str(), want["model"].as_str(), want["effort"].as_str()), (Some("work"), Some("opus"), Some("high")));
    assert_eq!((want["name"].as_str(), want["group"].as_str(), want["cli"].as_str()), (Some("API work"), Some("red"), Some("claude")));

    let bad = |body: Value| t.chat.handle_chats_api("POST", &[], &body);
    let base = |extra: Value| {
        let mut b = json!({ "kind": "tab", "cli": "claude", "cwd": cwd });
        for (k, v) in extra.as_object().unwrap() {
            b[k] = v.clone();
        }
        b
    };
    assert_eq!(bad(base(json!({ "resume": "../../etc" }))).1["error"], "resume is a conversation id");
    assert_eq!(bad(base(json!({ "model": "gpt-9" }))).1["error"], "no such model");
    assert_eq!(bad(base(json!({ "group_name": "x".repeat(41) }))).1["error"], "group name up to 40 characters");
    assert_eq!(bad(base(json!({ "group": 3 }))).1["error"], "unknown group colour");
    assert_eq!(bad(base(json!({ "cli": "grok", "model": "grok-4" }))).1["error"], "a Grok tab's model is set in the tab");
}

#[test]
fn a_new_tabs_login_and_model_are_checked_as_python_does() {
    let t = T::new("newcheck");
    let cwd = t.base.display().to_string();
    *t.bridge.accounts.lock().unwrap() = json!({ "claude": [{ "name": "work", "cli": "" }], "codex": [{ "name": "team", "cli": "" }] });
    {
        let mut answers = t.bridge.usage_answers.lock().unwrap();
        answers.insert("codex_models".into(), (200, json!({ "rows": [
            { "name": "", "label": "default", "efforts": [""] },
            { "name": "gpt-5.6", "label": "GPT-5.6", "efforts": ["", "low", "high"] },
        ] })));
        answers.insert("agy_models".into(), (200, json!({ "rows": [
            { "name": "", "label": "default", "efforts": [""] },
            { "name": "gemini-4-neon", "label": "Neon", "efforts": ["", "high"] },
        ] })));
    }
    let new = |extra: Value| {
        let mut b = json!({ "kind": "tab", "cwd": cwd });
        for (k, v) in extra.as_object().unwrap() {
            b[k] = v.clone();
        }
        t.chat.handle_chats_api("POST", &[], &b)
    };
    let err = |extra: Value| new(extra).1["error"].as_str().unwrap_or("").to_string();
    // a login that is not set up, and Grok's and agy's, which are set in the tab
    assert_eq!(err(json!({ "cli": "claude", "account": "nobody" })), "no such Claude account");
    assert_eq!(err(json!({ "cli": "codex", "account": "work" })), "no such Codex account");
    assert_eq!(err(json!({ "cli": "grok", "account": "work" })), "no such Grok account");
    assert_eq!(err(json!({ "cli": "agy", "account": "work" })), "no such Antigravity account");
    // Codex and agy: the model must be one of theirs, the effort one it takes
    assert_eq!(err(json!({ "cli": "codex", "model": "gpt-9" })), "no such model");
    assert_eq!(err(json!({ "cli": "codex", "model": "gpt-5.6", "effort": "max" })), "that model has no such effort");
    assert_eq!(err(json!({ "cli": "agy", "model": "gemini-9" })), "no such model");
    assert_eq!(err(json!({ "cli": "agy", "model": "gemini-4-neon", "effort": "low" })), "that model has no such effort");
    assert_eq!(err(json!({ "cli": "claude", "effort": "huge" })), "no such effort");
    assert!(t.ops("new").is_empty(), "nothing refused reached the GUI");
    assert_eq!(new(json!({ "cli": "codex", "account": "team", "model": "gpt-5.6", "effort": "high" })).0, 200);
    let (_, want) = t.ops("new").pop().unwrap();
    assert_eq!((want["account"].as_str(), want["model"].as_str(), want["effort"].as_str()), (Some("team"), Some("gpt-5.6"), Some("high")));
    assert_eq!(new(json!({ "cli": "agy", "model": "gemini-4-neon", "effort": "high" })).0, 200);
    // a Claude tab with no login picked gets the default one (account.json)
    fs::write(t.bridge.share_dir().join("chats").join("account.json"), r#"{"account": "work"}"#).unwrap();
    assert_eq!(new(json!({ "cli": "claude" })).0, 200);
    assert_eq!(t.ops("new").pop().unwrap().1["account"], "work");
    // "" picked in the form is the plain login, not the default
    assert_eq!(new(json!({ "cli": "claude", "account": "" })).0, 200);
    assert_eq!(t.ops("new").pop().unwrap().1["account"], "");
}

#[test]
fn a_tab_chats_model_and_login_change_through_the_gui() {
    let t = T::new("edit");
    let cid = t.cid_of("tab-1");
    let (code, out) = t.chat.handle_chats_api("POST", &[&cid, "edit"], &json!({ "model": "opus", "effort": "max" }));
    assert_eq!(code, 200, "{out}");
    assert_eq!(t.ops("model"), vec![("tab-1".to_string(), json!({ "model": "opus", "effort": "max" }))]);
    assert_eq!(out["chat"]["tab"]["model"], "opus");
    // nothing changed: the tab is left alone
    t.chat.handle_chats_api("POST", &[&cid, "edit"], &json!({ "model": "opus", "effort": "max" }));
    assert_eq!(t.ops("model").len(), 1);
    // only the login: the account op; a login not on disk is refused first
    *t.bridge.accounts.lock().unwrap() = json!({ "claude": [{ "name": "home", "cli": "/a/home/bin/claude" }], "codex": [] });
    let (code, out) = t.chat.handle_chats_api("POST", &[&cid, "edit"], &json!({ "account": "gone" }));
    assert_eq!((code, out["error"].as_str()), (400, Some("no such Claude account")));
    // a login folder with no bin/claude (never finished): said plainly, and
    // the tab is not restarted
    fs::create_dir_all(t.bridge.share_dir().join("claude-accounts").join("half")).unwrap();
    let (code, out) = t.chat.handle_chats_api("POST", &[&cid, "edit"], &json!({ "account": "half" }));
    let why = out["error"].as_str().unwrap_or("");
    assert_eq!(code, 400, "{out}");
    assert!(why.contains("“half” is not set up") && why.contains("half/bin/claude is missing"), "{why}");
    assert!(t.ops("account").is_empty());
    assert_eq!(t.chat.handle_chats_api("POST", &[&cid, "edit"], &json!({ "account": "home" })).0, 200);
    assert_eq!(t.ops("account"), vec![("tab-1".to_string(), json!({ "account": "home" }))]);
    // and back to the default login: "" is a choice (Python _edit_tab)
    assert_eq!(t.chat.handle_chats_api("POST", &[&cid, "edit"], &json!({ "account": "" })).0, 200);
    assert_eq!(t.ops("account").last().unwrap().1, json!({ "account": "" }));
    // a wrong model is refused before the GUI is asked
    assert_eq!(t.chat.handle_chats_api("POST", &[&cid, "edit"], &json!({ "model": "gpt-9" })).1["error"], "no such model");
    assert_eq!(t.ops("model").len(), 1);
}

#[test]
fn an_existing_codex_or_agy_tabs_model_is_checked_against_its_list() {
    let t = T::new("editlist");
    let cid = t.cid_of("tab-1");
    {
        let mut answers = t.bridge.usage_answers.lock().unwrap();
        answers.insert("codex_models".into(), (200, json!({ "rows": [
            { "name": "", "label": "default", "efforts": [""] },
            { "name": "gpt-5.6", "label": "GPT-5.6", "efforts": ["", "low", "high"] },
        ] })));
        answers.insert("agy_models".into(), (200, json!({ "rows": [
            { "name": "", "label": "default", "efforts": [""] },
            { "name": "gemini-4-neon", "label": "Neon", "efforts": ["", "high"] },
        ] })));
    }
    // Python _edit_tab: a Codex model it does not list, or an effort its model has not
    t.set_tab(&cid, json!({ "cli": "codex", "model": "gpt-5.6", "effort": "", "account": "" }));
    let c = ChatService::new(Arc::clone(&t.b), t.base.join("s2.sock"), "me@example.com".into());
    let err = |c: &Arc<ChatService>, b: Value| c.handle_chats_api("POST", &[&cid, "edit"], &b).1["error"].as_str().unwrap_or("").to_string();
    assert_eq!(err(&c, json!({ "model": "gpt-9" })), "no such model");
    assert_eq!(err(&c, json!({ "effort": "max" })), "that model has no such effort");
    assert!(t.ops("model").is_empty(), "nothing refused reached the GUI");
    assert_eq!(c.handle_chats_api("POST", &[&cid, "edit"], &json!({ "effort": "high" })).0, 200);
    assert_eq!(t.ops("model"), vec![("tab-1".to_string(), json!({ "effort": "high" }))]);
    // Python _edit_agy_tab: the model and effort pair must be one agy lists
    t.set_tab(&cid, json!({ "cli": "agy", "model": "gemini-4-neon-high", "effort": "", "account": "" }));
    let c = ChatService::new(Arc::clone(&t.b), t.base.join("s3.sock"), "me@example.com".into());
    assert_eq!(err(&c, json!({ "model": "gemini-9" })), "no such model");
    assert_eq!(err(&c, json!({ "effort": "low" })), "that model has no such effort");
    assert_eq!(t.ops("model").len(), 1);
}

#[test]
fn a_grok_tabs_model_is_set_in_the_tab() {
    let t = T::new("grok");
    let cid = t.cid_of("tab-1");
    t.set_cli(&cid, "grok");
    let t2 = ChatService::new(Arc::clone(&t.b), t.base.join("s2.sock"), "me@example.com".into());
    let (code, out) = t2.handle_chats_api("POST", &[&cid, "edit"], &json!({ "model": "grok-4" }));
    assert_eq!((code, out["error"].as_str()), (400, Some("a Grok tab's login and model are set in the tab")));
    assert!(t.ops("model").is_empty());
}

#[test]
fn a_new_planner_chat_is_told_its_job_once_its_claude_is_up() {
    let mut t = T::new("planner");
    t.chat.set_handoff_settle(Duration::from_millis(0));
    let (code, out) = t.chat.handle_planner_api("POST", &["start"], &json!({}));
    assert_eq!(code, 200, "{out}");
    assert_eq!(out["sent"], true);
    let tid = t.ops("new").pop().unwrap();
    assert_eq!(tid.1["name"], "Planner");
    // nothing typed yet: the new tab's Claude is not up
    assert!(t.bridge.sent.lock().unwrap().is_empty());
    t.poll();
    t.poll();
    let sent = t.bridge.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].2.starts_with("You now keep my planner"), "{sent:?}");
    // started again: the manager was told already, no second note
    let (code, _) = t.chat.handle_planner_api("POST", &["start"], &json!({}));
    assert_eq!(code, 200);
    t.poll();
    assert_eq!(t.bridge.sent.lock().unwrap().len(), 1);
}

#[test]
fn another_chat_made_the_planner_is_told_at_once() {
    let t = T::new("planner2");
    let cid = t.cid_of("tab-1");
    let (code, out) = t.chat.handle_planner_api("POST", &["settings"], &json!({ "chat": cid }));
    assert_eq!(code, 200, "{out}");
    assert_eq!(out["sent"], true);
    let sent = t.bridge.sent.lock().unwrap().clone();
    assert!(sent.len() == 1 && sent[0].0 == "tab-1" && sent[0].2.starts_with("You now keep my planner"), "{sent:?}");
    // the same chat again: not told twice
    t.chat.handle_planner_api("POST", &["settings"], &json!({ "chat": cid }));
    assert_eq!(t.bridge.sent.lock().unwrap().len(), 1);
}

#[test]
fn an_untouched_save_restarts_no_tab() {
    let t = T::new("untouched");
    let cid = t.cid_of("tab-1");
    // a Claude tab with a login and a full model id; the page sends the
    // account only when it changed, and names the model's family
    t.set_tab(&cid, json!({ "cli": "claude", "model": "claude-opus-4-5", "effort": "high", "account": "work" }));
    let c2 = ChatService::new(Arc::clone(&t.b), t.base.join("s2.sock"), "me@example.com".into());
    let (code, out) = c2.handle_chats_api("POST", &[&cid, "edit"],
        &json!({ "title": "claude", "mode": "ask", "model": "opus", "effort": "high" }));
    assert_eq!(code, 200, "{out}");
    // an Antigravity tab: its model id ends in the effort, the page sends them apart
    t.bridge.usage_answers.lock().unwrap().insert("agy_models".into(), (200, json!({ "rows": [
        { "name": "", "label": "default", "efforts": [""] },
        { "name": "gemini-4-neon", "label": "Neon", "efforts": ["", "low", "high"] },
    ] })));
    t.set_tab(&cid, json!({ "cli": "agy", "model": "gemini-4-neon-high", "effort": "", "account": "" }));
    let c3 = ChatService::new(Arc::clone(&t.b), t.base.join("s3.sock"), "me@example.com".into());
    let (code, out) = c3.handle_chats_api("POST", &[&cid, "edit"], &json!({ "title": "claude", "model": "gemini-4-neon", "effort": "high" }));
    assert_eq!(code, 200, "{out}");
    assert!(t.ops("model").is_empty() && t.ops("account").is_empty(), "{:?}", t.bridge.ops.lock().unwrap());
    // a new effort for it: model and effort go together
    let (code, _) = c3.handle_chats_api("POST", &[&cid, "edit"], &json!({ "model": "gemini-4-neon", "effort": "low" }));
    assert_eq!(code, 200);
    assert_eq!(t.ops("model"), vec![("tab-1".to_string(), json!({ "model": "gemini-4-neon", "effort": "low" }))]);
}

#[test]
fn sub_item_edits_are_silent_and_a_sub_item_comment_is_short() {
    let t = T::new("plansub");
    let cid = t.cid_of("tab-1");
    assert_eq!(t.chat.handle_planner_api("POST", &["settings"], &json!({ "chat": cid })).0, 200);
    assert_eq!(t.bridge.sent.lock().unwrap().len(), 1); // the manager's intro
    let long_desc = "a long card description line that must not reach the AI. ".repeat(8);
    fs::write(
        t.b.planner_file(),
        format!(
            "- [ ] release prepare\n  Priority: important\n  {long_desc}\n  - [x] support fmp4\n  - [ ] support H.265\n    > 2026-12-10 09:00 Chris: started\n  - [-] tampering\n  > 2026-12-08 14:37 Chris: card note\n"
        ),
    )
    .unwrap();
    let card = |t: &T| {
        let (_, out) = t.chat.handle_planner_api("GET", &[], &json!({}));
        out["items"][0].clone()
    };
    let r = |t: &T, k: usize| {
        let c = card(t);
        json!({ "i": c["i"], "block": c["block"], "sub": c["subs"][k]["i"] })
    };
    let with = |mut v: Value, extra: Value| {
        for (k, x) in extra.as_object().unwrap() {
            v[k] = x.clone();
        }
        v
    };
    // each op with the card as it is now, like the page after a refresh
    for (op, k, extra) in [
        ("subtoggle", 1, json!({})),
        ("subadd", 0, json!({ "text": "new one" })),
        ("subedit", 2, json!({ "text": "tampering v2" })),
        ("subdelete", 3, json!({})),
    ] {
        let (code, out) = t.chat.handle_planner_api("POST", &[op], &with(r(&t, k), extra));
        assert_eq!(code, 200, "{op}: {out}");
        assert_eq!(t.bridge.sent.lock().unwrap().len(), 1, "{op} must not wake an AI");
    }
    let subs: Vec<String> = card(&t)["subs"].as_array().unwrap().iter().map(|s| s["text"].as_str().unwrap().to_string()).collect();
    assert_eq!(subs, vec!["support fmp4", "support H.265", "tampering v2"]);
    // a stale sub-item op is refused
    let stale = json!({ "i": 0, "block": "- [ ] release prepare", "sub": 3 });
    assert_eq!(t.chat.handle_planner_api("POST", &["subtoggle"], &stale).0, 409);

    let (code, out) = t.chat.handle_planner_api("POST", &["subcomment"], &with(r(&t, 1), json!({ "text": "H.265 is merged" })));
    assert_eq!(code, 200, "{out}");
    let sent = t.bridge.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 2, "{sent:?}");
    let msg = &sent[1].2;
    assert_eq!(sent[1].0, "tab-1");
    assert!(msg.contains(r#"commented on sub-item "support H.265" of "release prepare": H.265 is merged"#), "{msg}");
    assert!(msg.contains("\n- [ ] release prepare\n  - [x] support H.265\n    > 2026-12-10 09:00 Chris: started\n    > "), "{msg}");
    assert!(!msg.contains("long card description") && !msg.contains("card note") && !msg.contains("fmp4"), "{msg}");
    assert!(msg.chars().count() < 450, "{} chars: {msg}", msg.chars().count());

    // an item comment still carries the whole card
    let c = card(&t);
    t.chat.handle_planner_api("POST", &["comment"], &json!({ "i": c["i"], "block": c["block"], "text": "all good" }));
    let sent = t.bridge.sent.lock().unwrap().clone();
    assert!(sent.len() == 3 && sent[2].2.contains("long card description"), "{sent:?}");
}
