//! Mirrored AI-tab JSONL transcript poller and deduplicated `.roster` writer.
//!
//! Tails transcript files incrementally (whole `\n`-terminated lines only),
//! translates events for Claude / Codex / Grok / Antigravity using
//! `tabit-chat`, and updates `EventLog` + SSE without generating extra prompts.

use crate::bridge::TabitBridge;
use crate::chat_service::ChatService;
use regex::Regex;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};
use crate::usage::{codex_limits, raw_event_time, raw_time};
use tabit_chat::translate::{queue_step, raw_model, transcript_events};

const MIRROR_EVERY: Duration = Duration::from_secs(2);
const SYNC_EVERY: Duration = Duration::from_secs(10);
const GONE_AFTER: usize = 6;
const MIRROR_TAIL: u64 = 1 << 20; // the first look reads this many bytes from the end (Python)
const MIRROR_STEP: usize = 4 * 1024 * 1024;
const MIRROR_FIRST: usize = 300; // ... and keeps at most this many events of them

// Python's ROSTER: it is what each Claude tab is told once. Changed here: where
// the line goes. What a newer model writes between tool calls is kept as a
// summary in other words (`narration`), about one time in three, and an
// @name: line in it is gone.
const ROSTER_TEMPLATE: &str = "You are the AI tab @{me} in tabit, on this computer. Other AI tabs you can \
talk to: {others}. To send one a message, start a line in the last message of a turn with \
@name and a colon (\"@name: ...\"): tabit types that whole message into that \
tab, marked [from @{me}]. Never between tool calls: such a line can get lost. \
To wait for an answer, end your turn: the answer starts a new one. To only mention a tab, write its name without @. \
A message that starts with [from @name] came from that tab (another AI, not \
the user); answer it the same way, with a line that starts with @name and a \
colon. Only do this when you need another tab to act; do not reply with \
@name: just to acknowledge or say thanks. A reply with no such line stays \
in this tab.";

/// The tabs on the user's other computers, after ROSTER.
const ROSTER_FAR: &str = " On the user's other computers there are: {far}. Write such a name whole, \
with the computer in front.";
/// The most of them that are named.
const FAR_MAX: usize = 40;

pub struct MirrorPoller {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    bridge: Arc<dyn TabitBridge>,
    chat: Arc<ChatService>,
    roster_dir: Option<PathBuf>,
}

impl MirrorPoller {
    pub fn start(
        bridge: Arc<dyn TabitBridge>,
        chat: Arc<ChatService>,
        roster_dir: Option<PathBuf>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        chat.set_hook_dir(roster_dir.clone());
        let mut worker = Self {
            stop: Arc::clone(&stop),
            handle: None,
            bridge: Arc::clone(&bridge),
            chat: Arc::clone(&chat),
            roster_dir: roster_dir.clone(),
        };

        let s_flag = Arc::clone(&stop);
        let b2 = Arc::clone(&bridge);
        let c2 = Arc::clone(&chat);
        let handle = thread::spawn(move || {
            let mut last_sync = Instant::now() - SYNC_EVERY;
            let mut missed: HashMap<String, usize> = HashMap::new();
            let mut written_rosters: HashMap<String, String> = HashMap::new();
            let mut initialized_chats: HashSet<String> = HashSet::new();
            let mut canon_cache: HashMap<String, (String, Option<SystemTime>)> = HashMap::new();

            while !s_flag.load(Ordering::Relaxed) {
                if last_sync.elapsed() >= SYNC_EVERY {
                    last_sync = Instant::now();
                    Self::sync_once(&b2, &c2, roster_dir.as_deref(), &mut missed, &mut written_rosters);
                }
                Self::poll_all_once(&b2, &c2, &mut initialized_chats, &mut canon_cache);

                let deadline = Instant::now() + MIRROR_EVERY;
                while Instant::now() < deadline {
                    if s_flag.load(Ordering::Relaxed) {
                        return;
                    }
                    if c2.take_poll_now() {
                        break; // a wake or a stopped task: look now
                    }
                    thread::sleep(Duration::from_millis(250));
                }
            }
        });
        worker.handle = Some(handle);
        worker
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.handle.take();
    }

    /// Run one synchronous sync + poll cycle (deterministic entry point for tests).
    pub fn tick_once(
        bridge: &Arc<dyn TabitBridge>,
        chat: &Arc<ChatService>,
        roster_dir: Option<&Path>,
        missed: &mut HashMap<String, usize>,
        written_rosters: &mut HashMap<String, String>,
        initialized_chats: &mut HashSet<String>,
    ) {
        chat.set_hook_dir(roster_dir.map(Path::to_path_buf));
        Self::sync_once(bridge, chat, roster_dir, missed, written_rosters);
        let mut canon_cache = HashMap::new();
        Self::poll_all_once(bridge, chat, initialized_chats, &mut canon_cache);
    }

    fn sync_once(
        bridge: &Arc<dyn TabitBridge>,
        chat: &Arc<ChatService>,
        roster_dir: Option<&Path>,
        missed: &mut HashMap<String, usize>,
        written_rosters: &mut HashMap<String, String>,
    ) {
        let (code, payload) = bridge.tab_ops("list_ai", None, &json!({}));
        if code != 200 {
            return;
        }
        let Some(tabs) = payload.get("tabs").and_then(|v| v.as_array()) else {
            return;
        };
        let rows = chat.sync_mirrored_tabs(tabs, missed, GONE_AFTER);
        if let Some(rdir) = roster_dir {
            let far = chat.computers();
            if let Some(f) = &far {
                f.nudge();
            }
            Self::write_rosters(rdir, &rows, &far.map(|f| f.tabs()).unwrap_or_default(), written_rosters);
        }
    }

    fn write_rosters(
        rdir: &Path,
        rows: &[(String, String, String, String, String)],
        far: &[String],
        written: &mut HashMap<String, String>,
    ) {
        let _ = fs::create_dir_all(rdir);
        let key_re = Regex::new(r"^[\w.-]{1,80}$").unwrap();
        let mut want: HashMap<String, String> = HashMap::new();

        for (tid, key, me, _group, cli) in rows {
            if cli != "claude" || key.is_empty() || me.is_empty() || !key_re.is_match(key) {
                continue;
            }
            let others: Vec<String> = rows
                .iter()
                .filter(|(oid, _, oname, _, _)| oid != tid && !oname.is_empty())
                .map(|(_, _, oname, ogrp, _)| {
                    if ogrp.is_empty() {
                        format!("@{oname}")
                    } else {
                        format!("@{oname} (group {ogrp})")
                    }
                })
                .collect();
            if !others.is_empty() || !far.is_empty() {
                let none = "none here".to_string();
                let mut text = ROSTER_TEMPLATE
                    .replace("{me}", me)
                    .replace("{others}", &if others.is_empty() { none } else { others.join(", ") });
                if !far.is_empty() {
                    let names: Vec<String> = far.iter().take(FAR_MAX).map(|n| format!("@{n}")).collect();
                    text += &ROSTER_FAR.replace("{far}", &names.join(", "));
                }
                want.insert(key.clone(), text);
            }
        }

        // Remove stale .roster & .roster.sent files from disk or cache
        let mut on_disk = HashSet::new();
        if let Ok(rd) = fs::read_dir(rdir) {
            for ent in rd.flatten() {
                if let Some(name) = ent.file_name().to_str() {
                    if let Some(stem) = name.strip_suffix(".roster") {
                        on_disk.insert(stem.to_string());
                    }
                }
            }
        }
        let stale: Vec<String> = written
            .keys()
            .cloned()
            .chain(on_disk)
            .filter(|k| !want.contains_key(k))
            .collect();
        for key in stale {
            for suf in [".roster", ".roster.sent"] {
                let _ = fs::remove_file(rdir.join(format!("{key}{suf}")));
            }
            written.remove(&key);
        }

        for (key, text) in want {
            if written.get(&key).map(String::as_str) == Some(&text) {
                continue;
            }
            let dest = rdir.join(format!("{key}.roster"));
            let tmp = rdir.join(format!("{key}.roster.tmp"));
            let payload = json!({
                "hookSpecificOutput": {
                    "hookEventName": "UserPromptSubmit",
                    "additionalContext": text,
                }
            });
            if let Ok(bytes) = serde_json::to_vec(&payload) {
                if fs::write(&tmp, bytes).is_ok() && fs::rename(&tmp, &dest).is_ok() {
                    written.insert(key, text);
                } else {
                    let _ = fs::remove_file(&tmp);
                }
            }
        }
    }

    fn poll_all_once(
        bridge: &Arc<dyn TabitBridge>,
        chat: &Arc<ChatService>,
        initialized_chats: &mut HashSet<String>,
        canon_cache: &mut HashMap<String, (String, Option<SystemTime>)>,
    ) {
        let targets = chat.mirrored_targets();
        if targets.is_empty() {
            canon_cache.clear();
            return;
        }
        let target_ids: Vec<&str> = targets.iter().map(|(_, tid, _)| tid.as_str()).collect();
        let batch_hooks = {
            let (code, payload) = bridge.tab_ops("hooks_all", None, &json!({ "ids": target_ids }));
            if code == 200 {
                payload.get("hooks").and_then(|v| v.as_object()).cloned()
            } else {
                None
            }
        };
        let mut seen_raw: HashSet<String> = HashSet::with_capacity(targets.len());
        for (cid, tid, cli) in targets {
            let info = if let Some(ref map) = batch_hooks {
                let Some(val) = map.get(&tid) else {
                    continue;
                };
                if val.get("error").is_some() {
                    continue;
                }
                val.clone()
            } else {
                let (code, val) = bridge.tab_ops("hook", Some(&tid), &json!({}));
                if code != 200 || val.get("error").is_some() {
                    continue;
                }
                val
            };
            let status = info
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("idle");
            let bg = info
                .get("bg")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            let asleep = info
                .get("asleep")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let unseen = info.get("unseen").and_then(|v| v.as_bool()).unwrap_or(false);
            chat.update_mirror_runtime(&cid, status, bg, unseen, asleep);

            let tx_path = info
                .get("transcript")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if !tx_path.is_empty() {
                seen_raw.insert(tx_path.to_string());
                chat.look_for_model(&cid, tx_path);
                Self::poll_file(chat, &cid, &cli, tx_path, initialized_chats, canon_cache);
            }
            // after the transcript, as Python's mirror_poll: the question's
            // card comes after the lines that ask it
            chat.sync_question(&cid, &tid, &cli, status, tx_path);
            chat.sync_suggest(&cid, &tid, &cli, status);
            chat.send_handoff_when_up(&cid, &tid, &cli, status);
            chat.send_held(&cid, &tid, &cli, status);
        }
        canon_cache.retain(|k, _| seen_raw.contains(k));
    }

    fn poll_file(
        chat: &Arc<ChatService>,
        cid: &str,
        cli: &str,
        raw_path: &str,
        initialized_chats: &mut HashSet<String>,
        canon_cache: &mut HashMap<String, (String, Option<SystemTime>)>,
    ) {
        let link_mtime = fs::symlink_metadata(raw_path).ok().and_then(|m| m.modified().ok());
        let cached_hit = canon_cache
            .get(raw_path)
            .filter(|(_, prev_mt)| *prev_mt == link_mtime)
            .map(|(p, _)| PathBuf::from(p));
        let (real_pb, md) = if let Some(pb) = cached_hit {
            if let Ok(m) = fs::metadata(&pb) {
                (pb, m)
            } else {
                let Ok(r) = fs::canonicalize(raw_path) else {
                    canon_cache.remove(raw_path);
                    return;
                };
                let Ok(m) = fs::metadata(&r) else {
                    canon_cache.remove(raw_path);
                    return;
                };
                canon_cache.insert(raw_path.to_string(), (r.to_string_lossy().into_owned(), link_mtime));
                (r, m)
            }
        } else {
            let Ok(r) = fs::canonicalize(raw_path) else {
                canon_cache.remove(raw_path);
                return;
            };
            let Ok(m) = fs::metadata(&r) else {
                canon_cache.remove(raw_path);
                return;
            };
            canon_cache.insert(raw_path.to_string(), (r.to_string_lossy().into_owned(), link_mtime));
            (r, m)
        };
        let real_path = real_pb.to_string_lossy().into_owned();
        let size = md.len();

        let Some((prev_path, mut prev_off, mut seen, prev_queue)) = chat.mirror_cursor(cid) else {
            return;
        };
        let read_from = (prev_path.clone(), prev_off);
        let read_from = (read_from.0.as_str(), read_from.1);
        let prev_real = if prev_path.is_empty() {
            String::new()
        } else if prev_path == real_path || prev_path == raw_path {
            real_path.clone()
        } else if let Some((hit, _)) = canon_cache.get(&prev_path) {
            hit.clone()
        } else {
            fs::canonicalize(&prev_path)
                .map(|x| x.to_string_lossy().into_owned())
                .unwrap_or(prev_path.clone())
        };

        let mut switched_conv = false;
        if !prev_real.is_empty() && prev_real != real_path {
            seen.insert(prev_real.clone(), prev_off);
            if let Some(&back) = seen.get(&real_path) {
                if size >= back {
                    seen.remove(&real_path);
                    prev_off = back;
                } else {
                    switched_conv = true;
                }
            } else {
                switched_conv = true;
            }
        }

        let is_first_attach = prev_real.is_empty() || !initialized_chats.contains(cid);
        let fresh = prev_real.is_empty() || (prev_real != real_path && switched_conv) || size < prev_off;
        let switch_at = if fresh { chat.mirror_switch_at(cid) } else { None };
        let mut start = if fresh {
            size.saturating_sub(MIRROR_TAIL)
        } else {
            prev_off
        };
        if size <= start {
            initialized_chats.insert(cid.to_string());
            return;
        }

        let Ok(mut f) = File::open(&real_pb) else {
            return;
        };
        if f.seek(SeekFrom::Start(start)).is_err() {
            return;
        }
        let to_read = ((size - start) as usize).min(MIRROR_STEP);
        let mut buf = vec![0u8; to_read];
        let Ok(n) = f.read(&mut buf) else {
            return;
        };
        buf.truncate(n);
        let Some(last_nl) = buf.iter().rposition(|&b| b == b'\n') else {
            // If a single line exceeds MIRROR_STEP (4 MB), skip forward to the next '\n'
            // instead of stalling this chat forever.
            if n == MIRROR_STEP {
                let mut skip_off = start + (n as u64);
                let mut scan = [0u8; 65_536];
                loop {
                    let Ok(m) = f.read(&mut scan) else {
                        break;
                    };
                    if m == 0 {
                        break;
                    }
                    if let Some(nl) = scan[..m].iter().position(|&b| b == b'\n') {
                        let next = skip_off + (nl as u64) + 1;
                        let fallback_queue = if fresh { Vec::new() } else { prev_queue.clone() };
                        chat.commit_mirror_batch(
                            cid,
                            read_from,
                            &real_path,
                            next,
                            seen,
                            Some("A line of the transcript was too long to show (over 4 MB): skipped."),
                            Vec::new(),
                            fallback_queue,
                        );
                        break;
                    }
                    skip_off += m as u64;
                }
            }
            return;
        };
        let new_offset = start + (last_nl as u64) + 1;
        let mut chunk = &buf[..=last_nl];
        if fresh && start > 0 {
            if let Some(first_nl) = chunk.iter().position(|&b| b == b'\n') {
                chunk = &chunk[(first_nl + 1)..];
            }
        }
        start = new_offset;

        let mut events = Vec::new();
        let mut limits = None;
        let mut model = None;
        let mut queue = if fresh { Vec::new() } else { prev_queue };
        for line_bytes in chunk.split(|&b| b == b'\n') {
            if line_bytes.is_empty() {
                continue;
            }
            let Ok(mut raw_val) = serde_json::from_slice::<Value>(line_bytes) else {
                continue;
            };
            if cli == "agy" {
                agy_whole(&mut raw_val, &real_pb);
            }
            if !queue_step(&mut queue, &raw_val) {
                model = raw_model(&raw_val).or(model); // the model that answered last
            }
            let line_ts = raw_event_time(&raw_val, cli);
            let mut line_evs = transcript_events(&raw_val, cli);
            if let Some(ts) = line_ts {
                for ev in &mut line_evs {
                    if let Some(m) = ev.as_object_mut() {
                        m.insert("ts".into(), json!(ts));
                    }
                }
            }
            events.extend(line_evs);
            if cli == "codex" {
                // Codex writes its usage after each turn (Python mirror_poll)
                let got = codex_limits(&raw_val);
                if !got.is_empty() {
                    limits = Some((got, raw_time(&raw_val)));
                }
            }
        }
        if let Some((windows, ts)) = limits {
            chat.note_tab_usage(cid, windows, ts);
        }
        if let Some(m) = model {
            chat.note_tab_model(cid, &m);
        }

        let switched = switch_at.is_some_and(|t| {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0);
            now - t < (crate::chat_service::WAKE_WAIT.as_secs_f64() * 2.0)
        });
        let notice = if fresh && !is_first_attach && switched_conv && !switched {
            Some("The tab started a new conversation.")
        } else {
            None
        };
        if fresh && events.len() > MIRROR_FIRST {
            let skip = events.len() - MIRROR_FIRST;
            events.drain(0..skip);
        }
        if fresh {
            for ev in &mut events {
                let ev_ts = ev.get("ts").and_then(|v| v.as_f64()).unwrap_or(0.0);
                if switched && switch_at.is_some_and(|t| ev_ts >= t) {
                    continue;
                }
                if let Some(m) = ev.as_object_mut() {
                    m.insert("replay".into(), json!(true));
                }
            }
        }
        initialized_chats.insert(cid.to_string());
        if events.is_empty() && notice.is_none() && prev_real == real_path {
            // Persist offset advance so partial/non-message lines are not re-scanned.
            chat.commit_mirror_batch(cid, read_from, &real_path, start, seen, None, Vec::new(), queue);
            return;
        }
        chat.commit_mirror_batch(cid, read_from, &real_path, start, seen, notice, events, queue);
    }
}

/// Antigravity writes a conversation twice: in the file we follow, a long
/// message has its middle cut out and the line names the field; the line of the
/// same number in `transcript_full.jsonl` beside it, written a moment later, has
/// all of it. Put that text in. Tool output stays cut: the page cuts it anyway.
fn agy_whole(line: &mut Value, path: &Path) {
    let cut = line.get("truncated_fields").and_then(Value::as_array).is_some_and(|f| f.iter().any(|x| x == "content"));
    let said = matches!(line.get("type").and_then(Value::as_str), Some("PLANNER_RESPONSE" | "USER_INPUT"));
    let (true, true, Some(step)) = (cut, said, line.get("step_index").and_then(Value::as_i64)) else { return };
    let full = path.with_file_name("transcript_full.jsonl");
    for wait in [0, 20, 50, 100] {
        thread::sleep(Duration::from_millis(wait));
        let Ok(size) = fs::metadata(&full).map(|m| m.len()) else { return };
        // from the end back: what is new stands there
        for tail in [1 << 20, 8 << 20, u64::MAX] {
            if let Some(text) = agy_step(&full, size.saturating_sub(tail), step) {
                line["content"] = json!(text);
                return;
            }
            if tail >= size {
                break;
            }
        }
    }
}

/// The text of step `step`, looked for from `from` on.
fn agy_step(full: &Path, from: u64, step: i64) -> Option<String> {
    let mut f = File::open(full).ok()?;
    f.seek(SeekFrom::Start(from)).ok()?;
    let head = format!("{{\"step_index\":{step},");
    let mut lines = std::io::BufReader::new(f);
    let mut buf = Vec::new();
    while lines.read_until(b'\n', &mut buf).ok()? > 0 {
        if buf.starts_with(head.as_bytes()) {
            return serde_json::from_slice::<Value>(&buf).ok()?.get("content")?.as_str().map(str::to_string);
        }
        buf.clear();
    }
    None
}

impl Drop for MirrorPoller {
    fn drop(&mut self) {
        self.stop();
        let _ = (&self.bridge, &self.chat, &self.roster_dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::Mutex;

    struct BatchBridge {
        share: PathBuf,
        ops: Mutex<Vec<String>>,
    }

    impl TabitBridge for BatchBridge {
        fn snapshot(&self) -> Result<Value, (u16, Value)> {
            Ok(json!({ "tabs": [] }))
        }
        fn tab_screen(
            &self,
            _: &str,
            _: bool,
            _: usize,
            _: Option<u16>,
            _: Option<u16>,
        ) -> (u16, Value) {
            (404, json!({}))
        }
        fn tab_act(&self, _: &str, _: &str, _: &Value) -> (u16, Value) {
            (200, json!({ "ok": true }))
        }
        fn tab_manage(&self, _: &str, _: Option<&str>, _: &Value) -> (u16, Value) {
            (200, json!({ "ok": true }))
        }
        fn tab_ops(&self, op: &str, _target: Option<&str>, _body: &Value) -> (u16, Value) {
            self.ops.lock().unwrap().push(op.to_string());
            match op {
                "list_ai" => (
                    200,
                    json!({
                        "tabs": [
                            { "id": "t1", "title": "A", "key": "k1", "cli": "claude", "account": "" },
                            { "id": "t2", "title": "B", "key": "k2", "cli": "claude", "account": "" }
                        ]
                    }),
                ),
                "hooks_all" => (
                    200,
                    json!({
                        "hooks": {
                            "t1": { "id": "t1", "cli": "claude", "status": "idle", "asleep": false, "bg": [], "transcript": "" },
                            "t2": { "id": "t2", "cli": "claude", "status": "working", "asleep": false, "bg": [], "transcript": "" }
                        }
                    }),
                ),
                _ => (404, json!({})),
            }
        }
        fn admin(&self, _: &str, _: &Value) -> (u16, Value) {
            (200, json!({}))
        }
        fn new_options(&self) -> Value {
            json!({})
        }
        fn send_enabled(&self) -> bool {
            true
        }
        fn files_enabled(&self) -> bool {
            false
        }
        fn share_dir(&self) -> PathBuf {
            self.share.clone()
        }
        fn upload_dir(&self) -> PathBuf {
            self.share.join("uploads")
        }
        fn config_dir(&self) -> PathBuf {
            self.share.join("config")
        }
        fn planner_file(&self) -> PathBuf {
            self.share.join("planner.md")
        }
        fn planner_conf(&self) -> PathBuf {
            self.share.join("planner.json")
        }
    }

    #[test]
    fn a_long_antigravity_answer_is_shown_whole() {
        let dir = std::env::temp_dir().join(format!("tabit-agy-whole-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let (short, full) = (dir.join("transcript.jsonl"), dir.join("transcript_full.jsonl"));
        let long = format!("begin {} end", "\u{6f0f} ".repeat(9000));
        let of = |step: i64, kind: &str| json!({ "step_index": step, "type": kind, "content": "begin\n<truncated 9 bytes>\nend", "truncated_fields": ["content"] });
        let whole = |step: i64| format!("{{\"step_index\":{step},\"type\":\"PLANNER_RESPONSE\",\"content\":{}}}\n", json!(long));

        // no full record (an older Antigravity): as it is
        let mut line = of(7, "PLANNER_RESPONSE");
        agy_whole(&mut line, &short);
        assert_eq!(line, of(7, "PLANNER_RESPONSE"));

        // further back than the first look reaches, and 70 is not 7
        let later = format!("{{\"step_index\":70,\"content\":\"{}\"}}\n", "x".repeat(3 << 20));
        fs::write(&full, format!("{}{later}", whole(7))).unwrap();
        agy_whole(&mut line, &short);
        assert_eq!(line["content"], json!(long));

        // what a tool printed is cut on the page anyway; a line that is not cut is left alone
        let mut tool = of(7, "GENERIC");
        agy_whole(&mut tool, &short);
        assert_eq!(tool, of(7, "GENERIC"));
        let mut plain = json!({ "step_index": 7, "type": "PLANNER_RESPONSE", "content": "short" });
        agy_whole(&mut plain, &short);
        assert_eq!(plain["content"], "short");

        // the full record gets its line a moment after ours
        let (path, text) = (full.clone(), whole(8));
        let writer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(30));
            fs::OpenOptions::new().append(true).open(path).unwrap().write_all(text.as_bytes()).unwrap();
        });
        let mut line = of(8, "PLANNER_RESPONSE");
        agy_whole(&mut line, &short);
        writer.join().unwrap();
        assert_eq!(line["content"], json!(long));
        // and the chat gets all of it
        assert!(transcript_events(&line, "agy").iter().any(|e| e["text"].as_str().is_some_and(|t| t.ends_with("end") && t.chars().count() > 18_000)));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn poll_all_once_prefers_single_hooks_all_batch_call() {
        let root = std::env::temp_dir().join(format!("tabit-mirror-batch-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("chats")).unwrap();
        let b_impl = Arc::new(BatchBridge {
            share: root.clone(),
            ops: Mutex::new(Vec::new()),
        });
        let b: Arc<dyn TabitBridge> = b_impl.clone();
        let chat = ChatService::new(Arc::clone(&b), root.join("remote.sock"), String::new());
        MirrorPoller::tick_once(
            &b,
            &chat,
            None,
            &mut HashMap::new(),
            &mut HashMap::new(),
            &mut HashSet::new(),
        );
        let ops = b_impl.ops.lock().unwrap().clone();
        let _ = fs::remove_dir_all(&root);
        assert_eq!(ops, vec!["list_ai", "hooks_all"]);
    }
}
