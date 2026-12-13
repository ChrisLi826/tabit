//! ChatStore / GroupRecord persistence matching `~/.local/share/tabit/chats/`.

use crate::log::EventLog;
use crate::translate::{ai_label, mention_body, mentions, FILE_TOOLS, MAX_HOPS};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

fn now_epoch() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

#[derive(Debug, Clone)]
pub struct ChatRecord {
    pub id: String,
    pub meta: Map<String, Value>,
    pub log: EventLog,
}

impl ChatRecord {
    pub fn mirrored(&self) -> bool {
        self.meta
            .get("tab")
            .is_some_and(|v| v.is_object() && !v.as_object().unwrap().is_empty())
    }

    pub fn summary(&self, state: &str, asks: usize) -> Value {
        let last = self.log.summary_last(&["user", "text"]);
        let updated = last
            .as_ref()
            .and_then(|e| e.get("ts").cloned())
            .filter(|v| !v.is_null())
            .or_else(|| self.meta.get("created").cloned())
            .or_else(|| self.meta.get("updated").cloned())
            .unwrap_or_else(|| json!(0));
        let last_snip: String = last
            .as_ref()
            .and_then(|e| e.get("text"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .chars()
            .take(120)
            .collect();
        let account = if self.mirrored() {
            self.meta
                .get("tab")
                .and_then(|t| t.get("account"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        } else {
            self.meta
                .get("account")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        };
        json!({
            "id": self.id,
            "title": self.meta.get("title").cloned().unwrap_or_else(|| json!("Chat")),
            "cwd": self.meta.get("cwd").cloned().unwrap_or_else(|| json!("~")),
            "account": account,
            "mode": self.meta.get("mode").cloned().unwrap_or_else(|| json!("ask")),
            "model": self.meta.get("model").cloned().unwrap_or_else(|| json!("")),
            "effort": self.meta.get("effort").cloned().unwrap_or_else(|| json!("")),
            "state": state,
            "updated": updated,
            "last": last_snip,
            "asks": asks,
            "default": self.meta.get("default").and_then(|v| v.as_bool()).unwrap_or(false),
            "emoji": self.meta.get("emoji").cloned().unwrap_or_else(|| json!("")),
            "hue": self.meta.get("hue").cloned().unwrap_or(Value::Null),
            "tab": self.meta.get("tab").cloned().unwrap_or(Value::Null),
        })
    }

    pub fn library(&self) -> Value {
        let mut files = Vec::new();
        let mut seen = HashSet::new();
        let mut cost = 0.0f64;
        let mut turns = 0u64;
        let events = self.log.all_disk_or_mem_events();
        for ev in events.iter().rev() {
            match ev.get("t").and_then(|v| v.as_str()) {
                Some("done") => {
                    turns += 1;
                    cost += ev.get("cost").and_then(|v| v.as_f64()).unwrap_or(0.0);
                }
                Some("tool") => {
                    let name = ev.get("name").and_then(|v| v.as_str()).unwrap_or("");
                    if !FILE_TOOLS.contains(&name) {
                        continue;
                    }
                    let detail = ev.get("detail").and_then(|v| v.as_str()).unwrap_or("{}");
                    let Ok(parsed) = serde_json::from_str::<Value>(detail) else {
                        continue;
                    };
                    let Some(path) = parsed.get("file_path").and_then(|v| v.as_str()) else {
                        continue;
                    };
                    if path.is_empty() || !seen.insert(path.to_string()) {
                        continue;
                    }
                    let basename = Path::new(path)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(path);
                    files.push(json!({
                        "path": path,
                        "name": basename,
                        "ts": ev.get("ts").cloned().unwrap_or_else(|| json!(0)),
                        "action": name,
                    }));
                }
                _ => {}
            }
        }
        let cost_rounded = (cost * 10000.0).round() / 10000.0;
        json!({ "files": files, "turns": turns, "cost": cost_rounded })
    }

    pub fn save_meta(&mut self) -> std::io::Result<()> {
        self.meta.insert("updated".to_string(), json!(now_epoch()));
        fs::create_dir_all(&self.log.dir)?;
        let tmp = self.log.dir.join(format!("meta.json.{}.tmp", std::process::id()));
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)?;
        let raw = serde_json::to_vec_pretty(&Value::Object(self.meta.clone()))?;
        f.write_all(&raw)?;
        f.flush()?;
        drop(f);
        fs::rename(tmp, self.log.dir.join("meta.json"))
    }
}

#[derive(Debug, Clone)]
pub struct GroupRecord {
    pub id: String,
    pub meta: Map<String, Value>,
    pub log: EventLog,
    pub hops: usize,
    pub paused: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RouteOutcome {
    Deliver { target_id: String, body: String },
    PausedNotice,
}

impl GroupRecord {
    pub fn member_ids(&self) -> Vec<String> {
        self.meta
            .get("members")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn alias_of(&self, chat_id: &str) -> String {
        self.meta
            .get("alias")
            .and_then(|v| v.as_object())
            .and_then(|m| m.get(chat_id))
            .and_then(|v| v.as_str())
            .unwrap_or(chat_id)
            .to_string()
    }

    /// Route `@name:` mentions from `sender_id` to group members while enforcing `MAX_HOPS = 4`.
    pub fn route_mentions(&mut self, sender_id: &str, text: &str) -> Vec<RouteOutcome> {
        let named: HashSet<String> = mentions(text).into_iter().collect();
        if named.is_empty() {
            return Vec::new();
        }
        let sender_alias = self.alias_of(sender_id);
        let mut outcomes = Vec::new();
        for mid in self.member_ids() {
            if mid == sender_id {
                continue;
            }
            let alias = self.alias_of(&mid);
            if !named.contains(&alias.to_ascii_lowercase()) {
                continue;
            }
            self.hops += 1;
            if self.hops > MAX_HOPS {
                if !self.paused {
                    self.paused = true;
                    outcomes.push(RouteOutcome::PausedNotice);
                }
                break;
            }
            let slice = mention_body(text, &alias);
            let body = format!("[{}]: {}", sender_alias, slice.trim());
            outcomes.push(RouteOutcome::Deliver {
                target_id: mid,
                body,
            });
        }
        outcomes
    }
}

#[derive(Debug, Default)]
pub struct ChatStore {
    pub root: PathBuf,
    pub chats: HashMap<String, ChatRecord>,
    pub groups: HashMap<String, GroupRecord>,
}

impl ChatStore {
    pub fn load(root: &Path) -> Self {
        let mut store = Self {
            root: root.to_path_buf(),
            chats: HashMap::new(),
            groups: HashMap::new(),
        };
        let load_entry = |dir: &Path, expect_group: bool, store: &mut Self| {
            if !dir.is_dir() {
                return;
            }
            let Some(folder_name) = dir.file_name().and_then(|n| n.to_str()) else {
                return;
            };
            if folder_name.starts_with('.') || folder_name.starts_with('_') {
                return;
            }
            let meta_path = dir.join("meta.json");
            let Ok(raw) = fs::read_to_string(&meta_path) else {
                return;
            };
            let Ok(Value::Object(meta)) = serde_json::from_str::<Value>(&raw) else {
                return;
            };
            let Some(id) = meta.get("id").and_then(|v| v.as_str()).map(str::to_string) else {
                return;
            };
            // Skip *.retired* / *.deleted* folders where folder name != id
            if folder_name != id {
                return;
            }
            let log = EventLog::load_from_dir(dir);
            let is_group = meta.get("kind").and_then(|v| v.as_str()) == Some("group");
            if is_group || expect_group {
                store.groups.insert(
                    id.clone(),
                    GroupRecord {
                        id,
                        meta,
                        log,
                        hops: 0,
                        paused: false,
                    },
                );
            } else {
                store.chats.insert(id.clone(), ChatRecord { id, meta, log });
            }
        };

        if let Ok(entries) = fs::read_dir(root) {
            for entry in entries.flatten() {
                load_entry(&entry.path(), false, &mut store);
            }
        }
        if let Ok(entries) = fs::read_dir(&root.join("_groups")) {
            for entry in entries.flatten() {
                load_entry(&entry.path(), true, &mut store);
            }
        }
        let _ = ai_label("claude");
        store
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::planner::{planner_apply, planner_parse};
    use crate::translate::{
        agy_events, ask_of, claude_transcript_events, codex_events, grok_events, handoff_text,
        has_unanswered_user, translate,
    };
    use std::path::PathBuf;

    fn repo_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf()
    }

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let d = std::env::temp_dir().join(format!(
            "tabit-chat-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn real_fixtures_match_python_translators() {
        let fix = repo_root().join("tests/fixtures/chat");

        // 1. Claude stream-json fixture
        let claude_raw: Vec<Value> = fs::read_to_string(fix.join("real_write_allowed.jsonl"))
            .unwrap()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect();
        let kinds: Vec<String> = claude_raw
            .iter()
            .flat_map(translate)
            .filter_map(|e| e.get("t").and_then(|v| v.as_str()).map(str::to_string))
            .collect();
        assert!(kinds.contains(&"tool".to_string()));
        assert!(kinds.contains(&"result".to_string()));
        assert!(kinds.contains(&"text".to_string()));
        assert!(kinds.contains(&"delta".to_string()));
        assert_eq!(kinds.last().map(String::as_str), Some("done"));
        let asks: Vec<_> = claude_raw.iter().filter_map(ask_of).collect();
        assert_eq!(asks.len(), 1);
        assert_eq!(asks[0].1, "Write");

        // 2. Claude tab transcript fixture (6 events: user, text, tool, result, /clear, text)
        let tab_ev: Vec<Value> = fs::read_to_string(fix.join("tab_transcript.jsonl"))
            .unwrap()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .flat_map(|v| claude_transcript_events(&v))
            .collect();
        let tab_summary: Vec<(&str, &str)> = tab_ev
            .iter()
            .map(|e| {
                (
                    e["t"].as_str().unwrap(),
                    e.get("text")
                        .or_else(|| e.get("name"))
                        .and_then(|v| v.as_str())
                        .unwrap_or(""),
                )
            })
            .collect();
        assert_eq!(
            tab_summary,
            vec![
                ("user", "fix the bug"),
                ("text", "Looking now."),
                ("tool", "Bash"),
                ("result", "a.txt"),
                ("user", "/clear"),
                ("text", "Fixed."),
            ]
        );

        // 3. Codex rollout fixture
        let codex_ev: Vec<Value> = fs::read_to_string(fix.join("codex_rollout.jsonl"))
            .unwrap()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .flat_map(|v| codex_events(&v))
            .collect();
        assert!(codex_ev.iter().any(|e| e["t"] == "user" && e["text"] == "fix the bug"));

        // 4. Grok updates fixture
        let grok_ev: Vec<Value> = fs::read_to_string(fix.join("grok_updates.jsonl"))
            .unwrap()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .flat_map(|v| grok_events(&v))
            .collect();
        assert!(grok_ev.iter().any(|e| e["t"] == "user" && e["text"] == "fix the bug"));
        assert!(grok_ev.iter().any(|e| e["t"] == "text" && e["text"] == "Looking now."));
        assert!(!grok_ev.iter().any(|e| {
            e.get("text")
                .and_then(|v| v.as_str())
                .is_some_and(|s| s.contains("Thinking"))
        }));

        // 5. Antigravity transcript fixture
        let agy_ev: Vec<Value> = fs::read_to_string(fix.join("agy_transcript.jsonl"))
            .unwrap()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .flat_map(|v| agy_events(&v))
            .collect();
        assert!(agy_ev.iter().any(|e| e["t"] == "user" && e["text"] == "fix the bug"));
        assert!(agy_ev.iter().any(|e| e["t"] == "tool" && e["name"] == "Bash"));
        assert!(agy_ev.iter().any(|e| e["t"] == "tool" && e["name"] == "Read"));
        assert!(agy_ev.iter().any(|e| e["t"] == "tool" && e["name"] == "Edit"));
        assert!(agy_ev.iter().any(|e| e["t"] == "result" && e["error"] == true));
    }

    #[test]
    fn bounded_event_log_and_store_roundtrip() {
        let root = temp_dir("bounded");
        let cdir = root.join("c1");
        fs::create_dir_all(&cdir).unwrap();
        let meta = json!({
            "id": "c1",
            "title": "Demo",
            "cwd": "/tmp",
            "mode": "ask",
            "custom_keep": 99
        });
        fs::write(cdir.join("meta.json"), serde_json::to_string(&meta).unwrap()).unwrap();

        let mut log = EventLog::load_from_dir(&cdir);
        log.emit(serde_json::from_value(json!({ "t": "user", "text": "first msg" })).unwrap());
        log.emit(
            serde_json::from_value(json!({
                "t": "tool",
                "name": "Write",
                "detail": serde_json::to_string(&json!({ "file_path": "/tmp/foo.rs" })).unwrap()
            }))
            .unwrap(),
        );
        log.emit(serde_json::from_value(json!({ "t": "done", "cost": 0.125 })).unwrap());
        let total = crate::log::MEM_EVENTS + 120;
        for i in 4..=total {
            log.emit(
                serde_json::from_value(json!({ "t": "notice", "text": format!("n{i}") })).unwrap(),
            );
        }
        assert_eq!(log.events.len(), crate::log::MEM_EVENTS);

        let store = ChatStore::load(&root);
        let chat = store.chats.get("c1").unwrap();
        assert_eq!(chat.log.events.len(), crate::log::MEM_EVENTS);
        assert_eq!(chat.log.seq, total as u64);
        assert_eq!(chat.summary("idle", 0)["last"], "first msg");
        assert_eq!(chat.log.quote(1).unwrap()["snip"], "first msg");
        assert_eq!(chat.library()["turns"], 1);
        assert_eq!(chat.library()["files"][0]["path"], "/tmp/foo.rs");
        let oldest_mem = chat.log.events[0]["seq"].as_u64().unwrap();
        let older = chat.log.before(oldest_mem, 50);
        assert_eq!(older.len(), 50);
        assert_eq!(older.last().unwrap()["seq"], oldest_mem - 1);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn mentions_handoff_and_planner_work() {
        let text = "Shared intro line\n@bob: do part B\n@alice, @bob: sync together\nonly for both";
        assert_eq!(mentions(text), vec!["bob", "alice"]);
        let for_bob = mention_body(text, "bob");
        assert!(for_bob.contains("Shared intro line"));
        assert!(for_bob.contains("@bob: do part B"));
        let for_alice = mention_body(text, "alice");
        assert!(for_alice.contains("Shared intro line"));
        assert!(!for_alice.contains("@bob: do part B"));
        assert!(for_alice.contains("only for both"));

        let evs = vec![
            json!({ "seq": 1, "t": "user", "text": "hello" }),
            json!({ "seq": 2, "t": "text", "text": "hi back" }),
            json!({ "seq": 3, "t": "user", "text": "next step" }),
        ];
        assert!(has_unanswered_user(&evs));
        let ho = handoff_text(&evs, "claude", "codex", 0, false, true).unwrap();
        assert!(ho.contains("[tabit handoff] Claude → Codex"));
        assert!(ho.contains("please answer it now."));

        // Planner add -> parse -> comment -> conflict guard -> toggle -> delete
        let added = planner_apply(
            "",
            "add",
            &json!({ "text": "Rewrite tabit in Rust", "priority": "urgent", "assigned": ["agy"] }),
            "2026-12-13",
            "2026-12-13 09:30",
        )
        .unwrap();
        let items = planner_parse(&added);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].priority, "urgent");
        assert_eq!(items[0].assigned, vec!["agy"]);

        let commented = planner_apply(
            &added,
            "comment",
            &json!({ "i": items[0].i, "block": items[0].block, "text": "2.2B ready", "who": "Chris" }),
            "2026-12-13",
            "2026-12-13 09:31",
        )
        .unwrap();
        // Stale block must trigger Conflict error.
        let conflict = planner_apply(
            &commented,
            "toggle",
            &json!({ "i": items[0].i, "block": items[0].block }),
            "2026-12-13",
            "2026-12-13 09:32",
        );
        assert!(matches!(conflict, Err(crate::planner::PlannerError::Conflict(_))));
    }
}
