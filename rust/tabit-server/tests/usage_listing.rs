//! The chat list's usage meters, logins and model lists (Python
//! ChatManager.usage, account_choices, codex_models, agy_models): what
//! `/api/chats` gives the page, from the status line's `<key>.usage`, a
//! Codex rollout, usage.json and the bridge's (canned) asks.

use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tabit_server::bridge::mock::MockBridge;
use tabit_server::{ChatService, MirrorPoller, TabitBridge};

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs_f64()
}

struct T {
    base: PathBuf,
    hooks: PathBuf,
    bridge: Arc<MockBridge>,
    b: Arc<dyn TabitBridge>,
}

impl T {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let base = std::env::temp_dir().join(format!("tabit-usage-{label}-{}-{nanos}", std::process::id()));
        let hooks = base.join("hooks");
        fs::create_dir_all(&hooks).unwrap();
        let bridge = MockBridge::new(base.clone());
        let b: Arc<dyn TabitBridge> = bridge.clone();
        T { base, hooks, bridge, b }
    }

    fn chats_dir(&self) -> PathBuf {
        self.bridge.share_dir().join("chats")
    }

    /// A chat service that has seen the tabs once, with the hook folder set.
    fn service(&self) -> Arc<ChatService> {
        let chat = ChatService::new(Arc::clone(&self.b), self.base.join("s.sock"), "me@example.com".into());
        self.tick(&chat);
        chat
    }

    fn tick(&self, chat: &Arc<ChatService>) {
        let (mut missed, mut rosters, mut init) = (HashMap::new(), HashMap::new(), HashSet::new());
        MirrorPoller::tick_once(&self.b, chat, Some(&self.hooks), &mut missed, &mut rosters, &mut init);
    }

    fn asks(&self, op: &str) -> Vec<Value> {
        self.bridge.usage_asks.lock().unwrap().iter().filter(|(o, _)| o == op).map(|(_, b)| b.clone()).collect()
    }

    fn answer(&self, op: &str, body: Value) {
        self.bridge.usage_answers.lock().unwrap().insert(op.into(), (200, body));
    }
}

impl Drop for T {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn listing(chat: &Arc<ChatService>) -> Value {
    let (code, out) = chat.handle_chats_api("GET", &[], &json!({}));
    assert_eq!(code, 200, "{out}");
    out
}

/// The listing once `want` holds (an ask runs on its own thread).
fn listing_when(chat: &Arc<ChatService>, want: impl Fn(&Value) -> bool) -> Value {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        let out = listing(chat);
        if want(&out) || Instant::now() > end {
            return out;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_claude_tabs_status_line_and_its_login_fill_the_list() {
    let t = T::new("claude");
    t.bridge.tab_logins.lock().unwrap().insert("tab-1".into(), ("claude".into(), "work".into()));
    *t.bridge.accounts.lock().unwrap() =
        json!({ "claude": [{ "name": "work", "cli": "/acc/work/bin/claude" }], "codex": [] });
    t.answer("auth", json!({ "loggedIn": true, "email": "me@example.com", "subscriptionType": "max" }));
    fs::create_dir_all(t.chats_dir()).unwrap();
    fs::write(t.chats_dir().join("account.json"), r#"{"account": "work"}"#).unwrap();
    let ts = now().floor() + 0.5; // (serde_json reads back a long fraction a little off)
    let write = |pct: f64| {
        fs::write(
            t.hooks.join("tab-1.usage"),
            json!({ "rate_limits": { "five_hour": { "used_percentage": pct, "resets_at": 2_000_000_000u64 },
                                     "seven_day": { "used_percentage": 3 } }, "ts": ts })
            .to_string(),
        )
        .unwrap();
    };
    write(20.0);
    let chat = t.service();
    listing(&chat); // the first look only learns what the tab says
    write(21.5); // the tab's next turn: its limits changed
    let out = listing_when(&chat, |o| o["accounts"][0]["label"] != "Default" && o["usage"][0]["ts"] == ts);
    assert_eq!(
        out["usage"],
        json!([{ "cli": "claude", "account": "work", "ts": ts,
                 "windows": [{ "name": "5h", "pct": 22, "resets": 2_000_000_000u64 }, { "name": "7d", "pct": 3, "resets": 0 }] }])
    );
    assert_eq!(out["account"], "work");
    assert_eq!(
        out["accounts"],
        json!([{ "name": "", "label": "Default — me@example.com · max" },
               { "name": "work", "label": "work — me@example.com · max" }])
    );
    // the chat says the login its row is for
    assert_eq!(out["chats"][0]["account"], "work");
    // kept for the next start
    let kept: Value = serde_json::from_str(&fs::read_to_string(t.chats_dir().join("usage.json")).unwrap()).unwrap();
    assert_eq!(kept["claude/work"]["windows"][0]["pct"], 22);
    // a login the GUI no longer finds is not the default
    *t.bridge.accounts.lock().unwrap() = json!({ "claude": [], "codex": [] });
    assert_eq!(listing(&chat)["account"], "");
}

#[test]
fn a_claude_login_with_no_status_line_is_asked_once_in_a_while() {
    let t = T::new("ask");
    t.answer("claude_usage", json!({ "windows": [{ "name": "5h", "pct": 9, "resets": 1_900_000_000u64 }] }));
    let chat = t.service();
    let out = listing_when(&chat, |o| o["usage"][0]["windows"].as_array().is_some_and(|w| !w.is_empty()));
    assert_eq!(out["usage"][0]["cli"], "claude");
    assert_eq!(out["usage"][0]["account"], "");
    assert_eq!(out["usage"][0]["windows"], json!([{ "name": "5h", "pct": 9, "resets": 1_900_000_000u64 }]));
    assert!(out["usage"][0]["ts"].as_f64().unwrap() > now() - 60.0);
    // USAGE_ASK: not again for three minutes, however often the page looks
    for _ in 0..3 {
        listing(&chat);
    }
    assert_eq!(t.asks("claude_usage"), vec![json!({ "account": "" })]);
    // no logins, no auth: the default login alone, by its name
    assert_eq!(out["accounts"], json!([{ "name": "", "label": "Default" }]));
}

#[test]
fn a_codex_rollout_gives_its_logins_usage() {
    let t = T::new("codex");
    t.bridge.tab_logins.lock().unwrap().insert("tab-1".into(), ("codex".into(), "".into()));
    let tx = t.base.join("rollout.jsonl");
    let line = json!({ "type": "event_msg", "timestamp": "2026-12-13T10:00:00.5Z", "payload": { "type": "token_count",
        "rate_limits": { "primary": { "used_percent": 12.0, "window_minutes": 300, "resets_at": 1_796_130_000u64 },
                         "secondary": { "used_percent": 40.0, "window_minutes": 10080, "resets_at": 1_796_500_000u64 } } } });
    fs::write(&tx, format!("{line}\n")).unwrap();
    t.bridge.tabs.lock().unwrap().get_mut("tab-1").unwrap().transcript = tx.display().to_string();
    let chat = t.service();
    let out = listing(&chat);
    assert_eq!(
        out["usage"],
        json!([{ "cli": "codex", "account": "", "ts": 1_797_156_000.0,
                 "windows": [{ "name": "5h", "pct": 12, "resets": 1_796_130_000u64 },
                             { "name": "7d", "pct": 40, "resets": 1_796_500_000u64 }] }])
    );
    // a Codex login is not asked of Anthropic
    assert!(t.asks("claude_usage").is_empty());
}

#[test]
fn an_antigravity_row_shows_one_quota_group() {
    let t = T::new("agy");
    t.bridge.tab_logins.lock().unwrap().insert("tab-1".into(), ("agy".into(), "".into()));
    fs::create_dir_all(t.chats_dir()).unwrap();
    let ts = now();
    fs::write(
        t.chats_dir().join("usage.json"),
        json!({ "agy/": { "ts": ts, "windows": [
            { "name": "7d", "pool": "Gemini", "pct": 30, "resets": null },
            { "name": "5h", "pool": "Gemini", "pct": 10, "resets": null },
            { "name": "5h", "pool": "Claude/GPT", "pct": 70, "resets": null }] } })
        .to_string(),
    )
    .unwrap();
    let chat = t.service();
    let out = listing(&chat);
    let row = &out["usage"][0];
    assert_eq!(row["cli"], "agy");
    assert_eq!(row["label"], "Gemini");
    assert_eq!(row["windows"].as_array().unwrap().iter().map(|w| w["name"].as_str().unwrap()).collect::<Vec<_>>(), ["5h", "7d"]);
    assert_eq!(row["more"], json!([{ "name": "Claude/GPT 5h", "pool": "Claude/GPT", "pct": 70, "resets": null }]));
    // kept 10 minutes: agy is not asked again yet
    assert!(t.asks("agy_usage").is_empty());
}

#[test]
fn codex_and_antigravity_model_lists_come_from_the_bridge() {
    let t = T::new("models");
    let codex = json!([{ "name": "", "label": "default", "efforts": ["", "high"] },
                       { "name": "gpt-5", "label": "GPT-5", "efforts": ["", "low", "high"] }]);
    let agy = json!([{ "name": "", "label": "default", "efforts": [""] },
                     { "name": "gemini-4-neon", "label": "Gemini 4 Neon", "efforts": ["", "low", "high"] }]);
    t.answer("codex_models", json!({ "rows": codex }));
    t.answer("agy_models", json!({ "rows": agy }));
    t.answer("auth", json!({ "loggedIn": false }));
    let chat = t.service();
    let clis = listing(&chat)["clis"].clone();
    let has = |c: &str| clis.as_array().unwrap().iter().any(|x| x == c);
    // asked on its own thread: none until it answered, then kept an hour
    let out = listing_when(&chat, |o| !has("agy") || o["agy_models"] == agy);
    if has("codex") {
        assert_eq!(out["codex_models"], codex);
        let accts = listing_when(&chat, |o| o["codex_accounts"][0]["label"] != "Default")["codex_accounts"].clone();
        assert_eq!(accts, json!([{ "name": "", "label": "Default — not logged in" }]));
        assert!(t.asks("auth").iter().any(|b| *b == json!({ "cli": "codex", "account": "" })));
    } else {
        assert!(out.get("codex_models").is_none() && out.get("codex_accounts").is_none());
    }
    if has("agy") {
        assert_eq!(out["agy_models"], agy);
        assert_eq!(t.asks("agy_models").len(), 1);
    } else {
        assert!(out.get("agy_models").is_none());
    }
}

#[test]
fn an_idle_tab_redrawing_old_limits_does_not_win_but_a_reset_does() {
    // many tabs on one login: an idle one rewrites the limits of its last
    // turn under a new time; only a tab whose limits changed is believed
    let t = T::new("idle");
    t.bridge.tabs.lock().unwrap().insert(
        "tab-2".to_string(),
        tabit_server::bridge::mock::MockTab {
            id: "tab-2".into(),
            title: "idle".into(),
            sub: "~".into(),
            kind: "ai".into(),
            ai_status: "idle".into(),
            group: String::new(),
            transcript: String::new(),
            lines: Vec::new(),
        },
    );
    let write = |tab: &str, pct: u64, ts: f64| {
        fs::write(
            t.hooks.join(format!("{tab}.usage")),
            json!({ "rate_limits": { "seven_day": { "used_percentage": pct, "resets_at": 2_000_000_000u64 } }, "ts": ts })
                .to_string(),
        )
        .unwrap();
    };
    let shown = |chat: &Arc<ChatService>| listing(chat)["usage"][0]["windows"][0]["pct"].clone();
    let base = now().floor();
    write("tab-1", 90, base);
    write("tab-2", 43, base);
    let chat = t.service();
    listing(&chat); // first look: learn both
    write("tab-1", 91, base + 1.0); // the busy tab's next turn
    assert_eq!(shown(&chat), 91);
    write("tab-2", 43, base + 2.0); // the idle tab redraws: same old numbers, newer time
    assert_eq!(shown(&chat), 91);
    write("tab-2", 5, base + 3.0); // a reset: the idle tab's next turn says 5
    assert_eq!(shown(&chat), 5);
}
