//! Bounded in-memory event log (`MEM_EVENTS = 200`) with reverse-chunked disk backfill.

use crate::translate::unpaste;
use serde_json::{json, Map, Value};
use std::collections::{HashSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const LOAD_EVENTS: usize = 5000;
pub const MEM_EVENTS: usize = 200;

fn now_secs_rounded() -> f64 {
    let d = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    (d.as_secs_f64() * 100.0).round() / 100.0
}

/// Read up to `max_lines` trailing non-empty lines by stepping backwards in 64 KB chunks.
pub fn read_jsonl_tail(path: &Path, max_lines: usize) -> (Vec<String>, bool) {
    if max_lines == 0 {
        return (Vec::new(), false);
    }
    let Ok(mut f) = File::open(path) else {
        return (Vec::new(), false);
    };
    let Ok(end) = f.seek(SeekFrom::End(0)) else {
        return (Vec::new(), false);
    };
    if end == 0 {
        return (Vec::new(), false);
    }
    let chunk: u64 = 65536;
    let mut pos = end;
    let mut buf: Vec<u8> = Vec::new();
    let mut newlines: usize = 0;
    while pos > 0 && newlines <= max_lines + 1 {
        let read_sz = chunk.min(pos);
        pos -= read_sz;
        if f.seek(SeekFrom::Start(pos)).is_err() {
            return (Vec::new(), false);
        }
        let mut tmp = vec![0u8; read_sz as usize];
        if f.read_exact(&mut tmp).is_err() {
            return (Vec::new(), false);
        }
        newlines += tmp.iter().filter(|&&b| b == b'\n').count();
        tmp.extend_from_slice(&buf);
        buf = tmp;
    }

    let mut raw_lines: Vec<String> = buf
        .split(|&b| b == b'\n')
        .map(|s| s.strip_suffix(b"\r").unwrap_or(s))
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect();
    let has_more = pos > 0 || raw_lines.len() > max_lines;
    if raw_lines.len() > max_lines {
        let skip = raw_lines.len() - max_lines;
        raw_lines.drain(0..skip);
    }
    (raw_lines, has_more)
}

/// Parse one line from `events.jsonl` (unwrapping legacy bracketed paste tags).
pub fn parse_event_line(line: &str) -> Option<Value> {
    let mut val: Value = serde_json::from_str(line).ok()?;
    let obj = val.as_object_mut()?;
    obj.get("seq")?.as_u64()?;
    if obj.get("t").and_then(|v| v.as_str()) == Some("user") {
        if let Some(txt) = obj.get("text").and_then(|v| v.as_str()).map(str::to_string) {
            obj.insert("text".to_string(), Value::String(unpaste(&txt)));
        }
    }
    Some(val)
}

fn is_user_question(ev: &Value) -> bool {
    ev.get("t").and_then(|v| v.as_str()) == Some("user")
        && ev
            .get("text")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .is_some_and(|s| !s.is_empty() && !s.starts_with("[from @"))
}

fn is_non_empty_user(ev: &Value) -> bool {
    ev.get("t").and_then(|v| v.as_str()) == Some("user")
        && ev
            .get("text")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .is_some_and(|s| !s.is_empty())
}

#[derive(Debug, Clone)]
pub struct EventLog {
    pub dir: PathBuf,
    pub events: Vec<Value>,
    pub seq: u64,
    pub has_older: bool,
    pub last_msg: Option<Value>,
    pub last_user: Option<Value>,
}

impl EventLog {
    pub fn events_path(&self) -> PathBuf {
        self.dir.join("events.jsonl")
    }

    pub fn load_from_dir(dir: &Path) -> Self {
        let mut log = Self {
            dir: dir.to_path_buf(),
            events: Vec::new(),
            seq: 0,
            has_older: false,
            last_msg: None,
            last_user: None,
        };
        let path = log.events_path();
        let (lines, has_more) = read_jsonl_tail(&path, MEM_EVENTS);
        if lines.is_empty() && !has_more {
            return log;
        }
        log.has_older = has_more;
        for ln in &lines {
            if let Some(ev) = parse_event_line(ln) {
                if let Some(s) = ev.get("seq").and_then(|v| v.as_u64()) {
                    log.seq = log.seq.max(s);
                }
                if matches!(
                    ev.get("t").and_then(|v| v.as_str()),
                    Some("user" | "text" | "say")
                ) {
                    log.last_msg = Some(ev.clone());
                }
                if is_user_question(&ev) || (log.last_user.is_none() && is_non_empty_user(&ev)) {
                    log.last_user = Some(ev.clone());
                }
                log.events.push(ev);
            }
        }
        let need_msg = log.last_msg.is_none();
        let need_user = !log.last_user.as_ref().is_some_and(is_user_question);
        if log.has_older && (need_msg || need_user) {
            let (wider, _) = read_jsonl_tail(&path, LOAD_EVENTS);
            for ln in wider.iter().rev() {
                if let Some(ev) = parse_event_line(ln) {
                    if log.last_msg.is_none()
                        && matches!(
                            ev.get("t").and_then(|v| v.as_str()),
                            Some("user" | "text" | "say")
                        )
                    {
                        log.last_msg = Some(ev.clone());
                    }
                    if !log.last_user.as_ref().is_some_and(is_user_question)
                        && (is_user_question(&ev)
                            || (log.last_user.is_none() && is_non_empty_user(&ev)))
                    {
                        log.last_user = Some(ev);
                    }
                    if log.last_msg.is_some()
                        && log.last_user.as_ref().is_some_and(is_user_question)
                    {
                        break;
                    }
                }
            }
        }
        log
    }

    pub fn emit(&mut self, mut ev: Map<String, Value>) -> Value {
        self.seq += 1;
        ev.insert("seq".to_string(), json!(self.seq));
        let has_ts = ev
            .get("ts")
            .and_then(|v| v.as_f64())
            .is_some_and(|n| n > 0.0);
        if !has_ts {
            ev.insert("ts".to_string(), json!(now_secs_rounded()));
        }
        let val = Value::Object(ev);
        if matches!(
            val.get("t").and_then(|v| v.as_str()),
            Some("user" | "text" | "say")
        ) {
            self.last_msg = Some(val.clone());
        }
        if is_user_question(&val) || (self.last_user.is_none() && is_non_empty_user(&val)) {
            self.last_user = Some(val.clone());
        }
        self.events.push(val.clone());
        if self.events.len() > MEM_EVENTS {
            let drop_n = self.events.len() - MEM_EVENTS;
            self.events.drain(0..drop_n);
            self.has_older = true;
        }
        let _ = fs::create_dir_all(&self.dir);
        if let Ok(mut f) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.events_path())
        {
            if let Ok(line) = serde_json::to_string(&val) {
                let _ = writeln!(f, "{line}");
            }
        }
        val
    }

    fn disk_events_before(&self, seq: u64, limit: usize) -> Vec<Value> {
        let Ok(f) = File::open(self.events_path()) else {
            return Vec::new();
        };
        let mut out = VecDeque::with_capacity(limit.min(512));
        for ln in BufReader::new(f).lines().map_while(Result::ok) {
            let Some(ev) = parse_event_line(&ln) else {
                continue;
            };
            let s = ev.get("seq").and_then(|v| v.as_u64()).unwrap_or(0);
            if s >= seq {
                break;
            }
            if out.len() == limit {
                out.pop_front();
            }
            out.push_back(ev);
        }
        out.into_iter().collect()
    }

    fn disk_events_since(&self, seq: u64, limit: Option<usize>) -> Vec<Value> {
        let Ok(f) = File::open(self.events_path()) else {
            return Vec::new();
        };
        let mut out = VecDeque::new();
        for ln in BufReader::new(f).lines().map_while(Result::ok) {
            let Some(ev) = parse_event_line(&ln) else {
                continue;
            };
            let s = ev.get("seq").and_then(|v| v.as_u64()).unwrap_or(0);
            if s > seq {
                if let Some(cap) = limit {
                    if out.len() >= cap {
                        out.pop_front();
                    }
                }
                out.push_back(ev);
            }
        }
        out.into_iter().collect()
    }

    fn disk_find_seq(&self, seq: u64) -> Option<Value> {
        let f = File::open(self.events_path()).ok()?;
        for ln in BufReader::new(f).lines().map_while(Result::ok) {
            let Some(ev) = parse_event_line(&ln) else {
                continue;
            };
            let s = ev.get("seq").and_then(|v| v.as_u64()).unwrap_or(0);
            if s == seq {
                return Some(ev);
            }
            if s > seq {
                break;
            }
        }
        None
    }

    pub fn since(&self, seq: u64, limit: Option<usize>) -> Vec<Value> {
        let evs: Vec<Value> = self
            .events
            .iter()
            .filter(|e| e.get("seq").and_then(|v| v.as_u64()).unwrap_or(0) > seq)
            .cloned()
            .collect();
        let oldest_seq = self
            .events
            .first()
            .and_then(|e| e.get("seq").and_then(|v| v.as_u64()));
        if self.has_older && oldest_seq.is_none_or(|o| seq + 1 < o)
            && limit.is_none_or(|cap| evs.len() < cap)
        {
            let mut disk_evs = self.disk_events_since(seq, limit);
            if !disk_evs.is_empty() {
                let seen: HashSet<u64> = disk_evs
                    .iter()
                    .filter_map(|e| e.get("seq").and_then(|v| v.as_u64()))
                    .collect();
                for e in evs {
                    let s = e.get("seq").and_then(|v| v.as_u64()).unwrap_or(0);
                    if !seen.contains(&s) {
                        disk_evs.push(e);
                    }
                }
                disk_evs.sort_by_key(|e| e.get("seq").and_then(|v| v.as_u64()).unwrap_or(0));
                if let Some(cap) = limit {
                    if disk_evs.len() > cap {
                        let skip = disk_evs.len() - cap;
                        disk_evs.drain(0..skip);
                    }
                }
                return disk_evs;
            }
        }
        if let Some(cap) = limit {
            if evs.len() > cap {
                return evs[evs.len() - cap..].to_vec();
            }
        }
        evs
    }

    pub fn before(&self, seq: u64, limit: usize) -> Vec<Value> {
        if limit == 0 {
            return Vec::new();
        }
        let evs: Vec<Value> = self
            .events
            .iter()
            .filter(|e| e.get("seq").and_then(|v| v.as_u64()).unwrap_or(u64::MAX) < seq)
            .cloned()
            .collect();
        let oldest_seq = self
            .events
            .first()
            .and_then(|e| e.get("seq").and_then(|v| v.as_u64()));
        if self.has_older && (evs.len() < limit || oldest_seq.is_none_or(|o| seq <= o)) {
            let mut disk_evs = self.disk_events_before(seq, limit);
            if !disk_evs.is_empty() {
                let seen: HashSet<u64> = disk_evs
                    .iter()
                    .filter_map(|e| e.get("seq").and_then(|v| v.as_u64()))
                    .collect();
                for e in evs {
                    let s = e.get("seq").and_then(|v| v.as_u64()).unwrap_or(0);
                    if !seen.contains(&s) {
                        disk_evs.push(e);
                    }
                }
                disk_evs.sort_by_key(|e| e.get("seq").and_then(|v| v.as_u64()).unwrap_or(0));
                if disk_evs.len() > limit {
                    let skip = disk_evs.len() - limit;
                    disk_evs.drain(0..skip);
                }
                return disk_evs;
            }
        }
        if evs.len() > limit {
            return evs[evs.len() - limit..].to_vec();
        }
        evs
    }

    pub fn quote(&self, seq: u64) -> Option<Value> {
        let mut found = self
            .events
            .iter()
            .rev()
            .find(|e| e.get("seq").and_then(|v| v.as_u64()) == Some(seq))
            .cloned();
        if found.is_none() && self.has_older {
            found = self.disk_find_seq(seq);
        }
        let ev = found?;
        let t = ev.get("t").and_then(|v| v.as_str())?;
        if !matches!(t, "user" | "text" | "say") {
            return None;
        }
        let text = ev.get("text").and_then(|v| v.as_str()).filter(|s| !s.is_empty())?;
        let who = if t == "user" {
            "You"
        } else {
            ev.get("name").and_then(|v| v.as_str()).unwrap_or("Claude")
        };
        let snip: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let snip_140: String = snip.chars().take(140).collect();
        Some(json!({ "seq": seq, "who": who, "snip": snip_140 }))
    }

    pub fn summary_last(&self, allowed: &[&str]) -> Option<Value> {
        if let Some(ev) = self.events.iter().rev().find(|e| {
            e.get("t")
                .and_then(|v| v.as_str())
                .is_some_and(|t| allowed.contains(&t))
        }) {
            return Some(ev.clone());
        }
        self.last_msg.as_ref().and_then(|ev| {
            let t = ev.get("t").and_then(|v| v.as_str())?;
            allowed.contains(&t).then(|| ev.clone())
        })
    }

    pub fn summary_last_user(&self) -> Option<Value> {
        if let Some(ev) = self.events.iter().rev().find(|e| is_user_question(e)) {
            return Some(ev.clone());
        }
        if self.last_user.as_ref().is_some_and(is_user_question) {
            return self.last_user.clone();
        }
        if let Some(ev) = self.events.iter().rev().find(|e| is_non_empty_user(e)) {
            return Some(ev.clone());
        }
        self.last_user.clone()
    }

    pub fn all_disk_or_mem_events(&self) -> Vec<Value> {
        if self.has_older && self.events_path().is_file() {
            if let Ok(f) = File::open(self.events_path()) {
                return BufReader::new(f)
                    .lines()
                    .map_while(Result::ok)
                    .filter_map(|ln| parse_event_line(&ln))
                    .collect();
            }
        }
        self.events.clone()
    }

    pub fn tail_for_handoff(&self, since: u64) -> Vec<Value> {
        let oldest = self
            .events
            .first()
            .and_then(|e| e.get("seq").and_then(|v| v.as_u64()));
        if self.has_older && oldest.is_none_or(|o| since < o) {
            let (lines, _) = read_jsonl_tail(&self.events_path(), LOAD_EVENTS);
            let loaded: Vec<Value> = lines.iter().filter_map(|ln| parse_event_line(ln)).collect();
            if !loaded.is_empty() {
                return loaded;
            }
        }
        self.events.clone()
    }
}
