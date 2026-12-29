//! ChatStore / GroupRecord persistence matching `~/.local/share/tabit/chats/`.

use crate::log::EventLog;
use crate::translate::{ai_label, mention_body, mentions, FILE_TOOLS, HANDOFF_SEP, MAX_HOPS};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Collapse whitespace, strip any prepended handoff block, and bound to `max_chars`.
pub fn clean_snip(raw: &str, max_chars: usize) -> String {
    let body = match raw.rfind(HANDOFF_SEP) {
        Some(idx) => {
            let after = raw[idx + HANDOFF_SEP.len()..].trim();
            if after.is_empty() {
                raw
            } else {
                after
            }
        }
        None => raw,
    };
    body.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max_chars)
        .collect()
}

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
        let last_user_snip = self
            .log
            .summary_last_user()
            .as_ref()
            .and_then(|e| e.get("text"))
            .and_then(|v| v.as_str())
            .map(|s| clean_snip(s, 120))
            .unwrap_or_default();
        // the AI's latest reply: a tile shows it in turn with the question
        let last_ai_snip = self
            .log
            .summary_last(&["text"])
            .as_ref()
            .and_then(|e| e.get("text"))
            .and_then(|v| v.as_str())
            .map(|s| clean_snip(s, 120))
            .unwrap_or_default();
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
            "last_user": last_user_snip,
            "last_ai": last_ai_snip,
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
    /// Say "from -> to" in the group, then deliver `body` to the member.
    Deliver { target_id: String, to: String, body: String },
    PausedNotice,
}

/// What a member that has not heard the group yet is told first (Python's
/// BRIEF: `from_group` knows a group's line by its start. Where a line to a
/// member goes is said here, see ROSTER_TEMPLATE).
pub const BRIEF: &str = "You are in a group chat called \"{title}\" with these members: {names}. \
You are \"{me}\". Messages arrive as \"[name]: text\"; \"user\" is the person. \
Your replies to these messages show in the group. To talk to another \
member, start a line in the last message of a turn, never between tool calls, \
with @name and a colon (\"@name: ...\"). \
To only mention a member, write its name without @. Only talk to them \
when you need them: do not answer just to say thanks.";

/// The notice a group gives when its members passed MAX_HOPS messages.
pub fn paused_notice() -> String {
    format!("Paused: the chats passed {MAX_HOPS} messages among themselves. Say something to go on.")
}

/// BRIEF filled in.
pub fn brief(title: &str, names: &[String], me: &str) -> String {
    BRIEF.replace("{title}", title).replace("{names}", &names.join(", ")).replace("{me}", me)
}

/// A line a group typed into a tab (Python's `_from_group`): its briefing,
/// or "[name]: text" with "user" or a member's name. "[WIP]: ..." typed at
/// the desk is not one.
pub fn from_group(text: &str, names: &HashSet<String>) -> bool {
    let head = BRIEF.split('{').next().unwrap_or(BRIEF);
    if text.starts_with(head) {
        return true;
    }
    let Some(rest) = text.strip_prefix('[') else {
        return false;
    };
    let end = rest
        .char_indices()
        .find(|&(_, c)| !(c.is_alphanumeric() || c == '_' || c == '-'))
        .map_or(rest.len(), |(i, _)| i);
    end > 0 && rest[end..].starts_with("]: ") && names.contains(&rest[..end])
}

/// Whether what a mirrored tab says now answers a group (Python's
/// Group._ours for a tab): the line that started its turn, or a group's
/// line it read during the turn, came from a group. `events` is the chat's
/// log, oldest first; `names` is "user" and the names of every group the
/// tab is in. A line the chat sent on to tabs ("to") does not count, and a
/// line typed at the desk mid-turn ("queued") leaves the turn as it was.
pub fn answers_group(events: &[Value], names: &HashSet<String>) -> bool {
    for e in events.iter().rev() {
        if e.get("t").and_then(Value::as_str) != Some("user") || e.get("to").is_some_and(|v| !v.is_null()) {
            continue;
        }
        let mine = from_group(e.get("text").and_then(Value::as_str).unwrap_or(""), names);
        if e.get("queued").and_then(Value::as_bool) == Some(true) && !mine {
            continue;
        }
        return mine;
    }
    false
}

/// One `@name` at the start of a user's group message (Python's
/// `[\s,]*@([\w-]+)NAME_END[\s,:]*`): the name and the bytes it took, or
/// None. `@tabit.py` or `@docs/x.md` is a file, not a name.
pub fn leading_name(text: &str) -> Option<(String, usize)> {
    let skip = text.len() - text.trim_start_matches(|c: char| c.is_whitespace() || c == ',').len();
    let rest = text[skip..].strip_prefix('@')?;
    let end = rest
        .char_indices()
        .find(|&(_, c)| !(c.is_alphanumeric() || c == '_' || c == '-'))
        .map_or(rest.len(), |(i, _)| i);
    if end == 0 {
        return None;
    }
    let after = &rest[end..];
    let mut it = after.chars();
    if let (Some('.' | '/' | '\\'), Some(c)) = (it.next(), it.next()) {
        if !c.is_whitespace() {
            return None;
        }
    }
    let tail = after.len() - after.trim_start_matches(|c: char| c.is_whitespace() || c == ',' || c == ':').len();
    Some((rest[..end].to_string(), skip + 1 + end + tail))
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

    /// The members a member's reply calls with `@name:` lines, and what each
    /// gets (Python's Group._pass_on): the whole reply when it calls one,
    /// only the part for it when it calls several. After MAX_HOPS passes
    /// the group pauses until the user says something.
    pub fn route_mentions(&mut self, sender_id: &str, text: &str) -> Vec<RouteOutcome> {
        let named: HashSet<String> = mentions(text).into_iter().collect();
        if named.is_empty() {
            return Vec::new();
        }
        let targets: Vec<(String, String)> = self
            .member_ids()
            .into_iter()
            .filter(|mid| mid != sender_id)
            .map(|mid| {
                let alias = self.alias_of(&mid);
                (mid, alias)
            })
            .filter(|(_, alias)| named.contains(&alias.to_lowercase()))
            .collect();
        let several = targets.len() > 1;
        let mut outcomes = Vec::new();
        for (mid, alias) in targets {
            self.hops += 1;
            if self.hops > MAX_HOPS {
                if !self.paused {
                    self.paused = true;
                    outcomes.push(RouteOutcome::PausedNotice);
                }
                break;
            }
            let body = if several { mention_body(text, &alias) } else { text.to_string() };
            outcomes.push(RouteOutcome::Deliver { target_id: mid, to: alias, body });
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
        // "@pc/name" only for a computer that there is
        let pcs = ["mac".to_string()];
        let far = "@mac/build: a\n@Mac/Build, @bob: b\n@types/node: c\nsee @mac/build now\n@mac: d";
        assert_eq!(crate::translate::mentions_on(far, &pcs), vec!["mac/build", "bob", "mac"]);
        assert_eq!(mentions(far), vec!["mac"]);
        assert_eq!(crate::translate::mention_body_on("hi\n@mac/build: a\n@types/node: c\n@bob: b", "mac/build", &pcs), "hi\n@mac/build: a\n@types/node: c");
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

    // ---- groups: Python's Group traffic ----

    fn group_of(names: &[&str]) -> GroupRecord {
        let dir = temp_dir("group");
        let mut meta = Map::new();
        meta.insert("members".into(), json!(names.iter().map(|n| format!("c-{n}")).collect::<Vec<_>>()));
        let alias: Map<String, Value> = names.iter().map(|n| (format!("c-{n}"), json!(n))).collect();
        meta.insert("alias".into(), Value::Object(alias));
        GroupRecord { id: "g1".into(), meta, log: EventLog::load_from_dir(&dir), hops: 0, paused: false }
    }

    #[test]
    fn brief_says_who_is_there_and_where_a_line_to_one_goes() {
        let want = "You are in a group chat called \"Team\" with these members: alice, bob. You are \"bob\". \
Messages arrive as \"[name]: text\"; \"user\" is the person. Your replies to these messages show in the group. \
To talk to another member, start a line in the last message of a turn, never between tool calls, with @name and a colon (\"@name: ...\"). \
To only mention a member, write its name without @. Only talk to them when you need them: do not answer just to say thanks.";
        assert_eq!(brief("Team", &["alice".into(), "bob".into()], "bob"), want);
    }

    #[test]
    fn a_reply_naming_one_member_passes_on_whole() {
        let mut g = group_of(&["alice", "bob", "cy"]);
        let text = "I looked.\n@bob: can you check it";
        let out = g.route_mentions("c-alice", text);
        assert_eq!(out, vec![RouteOutcome::Deliver { target_id: "c-bob".into(), to: "bob".into(), body: text.into() }]);
    }

    #[test]
    fn a_reply_naming_several_gives_each_its_part() {
        let mut g = group_of(&["alice", "bob", "cy"]);
        let out = g.route_mentions("c-alice", "Plan:\n@bob: tests\n@cy: docs");
        assert_eq!(
            out,
            vec![
                RouteOutcome::Deliver { target_id: "c-bob".into(), to: "bob".into(), body: "Plan:\n@bob: tests".into() },
                RouteOutcome::Deliver { target_id: "c-cy".into(), to: "cy".into(), body: "Plan:\n@cy: docs".into() },
            ]
        );
        // the sender itself and an unknown name are not called
        assert!(g.route_mentions("c-alice", "@alice: me\n@zed: who").is_empty());
    }

    #[test]
    fn two_members_cannot_talk_forever() {
        let mut g = group_of(&["alice", "bob"]);
        let mut passes = 0;
        let mut pauses = 0;
        for i in 0..10 {
            let (from, text) = if i % 2 == 0 { ("c-alice", "@bob: ping") } else { ("c-bob", "@alice: pong") };
            for o in g.route_mentions(from, text) {
                match o {
                    RouteOutcome::Deliver { .. } => passes += 1,
                    RouteOutcome::PausedNotice => pauses += 1,
                }
            }
        }
        assert_eq!((passes, pauses, g.paused), (MAX_HOPS, 1, true));
        assert_eq!(paused_notice(), "Paused: the chats passed 4 messages among themselves. Say something to go on.");
    }

    #[test]
    fn a_group_line_is_known_by_its_start() {
        let names: HashSet<String> = ["user", "alice", "bob"].iter().map(|s| s.to_string()).collect();
        assert!(from_group(&brief("T", &["a".into()], "a"), &names));
        assert!(from_group("[user]: hello", &names));
        assert!(from_group("[bob]: @alice: look", &names));
        assert!(!from_group("[WIP]: typed at the desk", &names));
        assert!(!from_group("just for you", &names));
        assert!(!from_group("[user] no colon", &names));
    }

    #[test]
    fn whose_answer_a_tab_gives_follows_its_last_line() {
        let names: HashSet<String> = ["user", "bob"].iter().map(|s| s.to_string()).collect();
        let user = |t: &str| json!({ "t": "user", "text": t });
        let text = |t: &str| json!({ "t": "text", "text": t });
        let mut queued = user("also tidy up");
        queued["queued"] = json!(true);
        assert!(answers_group(&[user("[user]: look"), text("seen")], &names));
        assert!(!answers_group(&[user("just for you"), text("ok")], &names));
        // an aside typed at the desk mid-turn leaves the group its answer
        assert!(answers_group(&[user("[user]: look"), queued.clone()], &names));
        // a group's line read mid-turn makes the rest the group's
        let mut group_aside = user("[user]: and the group?");
        group_aside["queued"] = json!(true);
        assert!(answers_group(&[user("mine only"), text("private"), group_aside], &names));
        // a line sent on to tabs does not count
        let mut sent_on = user("@beta look");
        sent_on["to"] = json!(["beta"]);
        assert!(answers_group(&[user("[user]: look"), sent_on], &names));
        assert!(!answers_group(&[], &names));
    }

    #[test]
    fn leading_names_pick_the_members_a_user_talks_to() {
        assert_eq!(leading_name("@bob say hi"), Some(("bob".into(), 5)));
        assert_eq!(leading_name("@alice, @cy, say"), Some(("alice".into(), 8)));
        assert_eq!(leading_name(&"@alice, @cy, say"[8..]), Some(("cy".into(), 5)));
        assert_eq!(leading_name("@bob: hi"), Some(("bob".into(), 6)));
        assert_eq!(leading_name("@tabit.py is broken"), None);
        assert_eq!(leading_name("hi @bob"), None);
        assert_eq!(leading_name("@"), None);
    }

    #[test]
    fn summary_last_user_tracks_direct_questions_and_strips_handoff() {
        let dir = temp_dir("last-user");
        let mut log = EventLog::load_from_dir(&dir);
        let mut u1 = Map::new();
        u1.insert("t".into(), json!("user"));
        u1.insert("text".into(), json!(format!("[tabit handoff] old context{HANDOFF_SEP}Fix\n  codex enter")));
        log.emit(u1);
        let mut a1 = Map::new();
        a1.insert("t".into(), json!("text"));
        a1.insert("text".into(), json!("Done patching paste."));
        log.emit(a1);
        let mut relay = Map::new();
        relay.insert("t".into(), json!("user"));
        relay.insert("text".into(), json!("[from @peer]: ping"));
        log.emit(relay);

        let rec = ChatRecord { id: "c1".into(), meta: Map::new(), log };
        let sum = rec.summary("idle", 0);
        assert_eq!(sum["last_user"], "Fix codex enter");
        assert_eq!(sum["last"], "[from @peer]: ping");
        assert_eq!(sum["last_ai"], "Done patching paste.");

        // Falls back to peer relay if no direct user question exists.
        let dir2 = temp_dir("last-user-fallback");
        let mut log2 = EventLog::load_from_dir(&dir2);
        let mut relay2 = Map::new();
        relay2.insert("t".into(), json!("user"));
        relay2.insert("text".into(), json!("[from @alice]: please inspect"));
        log2.emit(relay2);
        let rec2 = ChatRecord { id: "c2".into(), meta: Map::new(), log: log2 };
        assert_eq!(rec2.summary("idle", 0)["last_user"], "[from @alice]: please inspect");
    }
}
