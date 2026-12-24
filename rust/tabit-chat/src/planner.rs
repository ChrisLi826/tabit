//! Markdown planner parser and atomic item mutator matching `tabit_chat.py`.

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::ops::Range;
use std::sync::OnceLock;

pub const PLANNER_HEAD: &str = "\
<!-- tabit planner: the user's own to-dos and dates.
     One item per line: \"- [ ] text\"; \"- [x] text\" when it is done; \"- [-] text\" when it is on hold.
     End an item with a date \" 2026-11-27\", or a date and time \" 2026-11-27 10:00\".
     A done item ends with the day it was done: \" ✓2026-11-26\".
     Lines under an item, indented by two spaces and with no blank line between, belong to it: a comment is
     \"  > 2026-11-26 14:30 Name: text\" (its next lines: \"  > text\"), \"  Assigned: @tab, @other-tab\" names the AI tabs
     working on it, \"  Priority: urgent\" (or important, medium, low; none is medium) says
     how much it matters (one of each), any other indented line is its description.
     \"  - [ ] text\" (or [x], [-]) under an item is a sub-item; its own lines are indented by four.
     Keep this format: the Planner page in Tabit Chat reads it. Other lines are kept as they are. -->\n";

pub const PLANNER_TEXT: usize = 500;
pub const PLANNER_NOTE: usize = 2000;
pub const PLANNER_PRIORITIES: &[&str] = &["urgent", "important", "medium", "low"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannerNote {
    pub at: String,
    pub who: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannerItem {
    pub i: usize,
    pub n: usize,
    pub block: String,
    pub line: String,
    pub state: String,
    pub done: bool,
    pub text: String,
    pub date: String,
    pub time: String,
    pub donedate: String,
    pub priority: String,
    pub desc: String,
    pub notes: Vec<PlannerNote>,
    pub assigned: Vec<String>,
    /// Sub-items (checklist lines) under the item, in file order.
    #[serde(default)]
    pub subs: Vec<PlannerSub>,
}

/// A sub-item: a body line "  - [ ] text" (exactly two spaces, the same
/// marks as an item). Lines indented four or more spaces right under it are
/// its description, and "    > YYYY-MM-DD HH:MM who: text" its comments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannerSub {
    /// Absolute line index in the file.
    pub i: usize,
    pub state: String,
    pub done: bool,
    pub text: String,
    pub desc: String,
    pub notes: Vec<PlannerNote>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlannerError {
    BadInput(String),
    Conflict(String),
    UnknownOp(String),
}

fn item_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^- \[([ xX-])\] (.*?)(?:\s+(\d{4}-\d{2}-\d{2})(?:\s+(\d{1,2}:\d{2}))?)?(?:\s+✓(\d{4}-\d{2}-\d{2}))?\s*$",
        )
        .unwrap()
    })
}

fn sub_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^  - \[([ xX-])\] (.*?)\s*$").unwrap())
}

fn note_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(\d{4}-\d{2}-\d{2}(?: \d{1,2}:\d{2})?) ([^:]{1,40}):(?: (.*))?$").unwrap())
}

fn who_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^Assigned:\s*(.*)$").unwrap())
}

fn pri_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^Priority:\s*(urgent|important|medium|low)$").unwrap())
}

fn valid_date(d: &str) -> bool {
    if d.is_empty() {
        return true;
    }
    let parts: Vec<&str> = d.split('-').collect();
    if parts.len() != 3 || parts[0].len() != 4 || parts[1].len() != 2 || parts[2].len() != 2 {
        return false;
    }
    let (Ok(y), Ok(m), Ok(day)) = (
        parts[0].parse::<u32>(),
        parts[1].parse::<u32>(),
        parts[2].parse::<u32>(),
    ) else {
        return false;
    };
    if y == 0 || !(1..=12).contains(&m) || day == 0 {
        return false;
    }
    let leap = (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0);
    let max_d = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        _ => return false,
    };
    day <= max_d
}

fn valid_time(t: &str) -> bool {
    if t.is_empty() {
        return true;
    }
    let Some((hs, ms)) = t.split_once(':') else {
        return false;
    };
    if !(1..=2).contains(&hs.len()) || ms.len() != 2 {
        return false;
    }
    let (Ok(h), Ok(m)) = (hs.parse::<u32>(), ms.parse::<u32>()) else {
        return false;
    };
    h < 24 && m < 60
}

fn plan_when_ok(date: &str, at: &str) -> bool {
    valid_date(date) && valid_time(at)
}

fn plan_under(line: &str) -> bool {
    line.starts_with([' ', '\t']) && !line.trim().is_empty()
}

fn plan_state(mark: &str) -> &'static str {
    match mark {
        " " => "open",
        "-" => "paused",
        _ => "done",
    }
}

fn plan_who(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for piece in raw.split(',') {
        let cleaned = piece.trim().trim_start_matches('@').to_ascii_lowercase();
        if !cleaned.is_empty() && seen.insert(cleaned.clone()) {
            out.push(cleaned);
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UnderKind {
    Note,
    Who,
    Pri,
    Desc,
}

fn plan_kind(line: &str) -> UnderKind {
    let t = line.trim();
    if t.starts_with('>') {
        UnderKind::Note
    } else if who_re().is_match(t) {
        UnderKind::Who
    } else if pri_re().is_match(t) {
        UnderKind::Pri
    } else {
        UnderKind::Desc
    }
}

/// What a line under an item is, with sub-items: a sub-item line, a line
/// that belongs to the sub-item above it (indented 4+ spaces, right under
/// it), or one of the plain kinds. Parse and edit both use this, so they
/// agree on which lines are sub-items.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    Plain(UnderKind),
    Sub,
    SubBody,
}

fn body_parts<S: AsRef<str>>(lines: &[S]) -> Vec<Part> {
    let mut out = Vec::with_capacity(lines.len());
    let mut in_sub = false;
    for line in lines {
        let line = line.as_ref();
        if sub_re().is_match(line) {
            in_sub = true;
            out.push(Part::Sub);
        } else if in_sub && line.starts_with("    ") {
            out.push(Part::SubBody);
        } else {
            in_sub = false;
            out.push(Part::Plain(plan_kind(line)));
        }
    }
    out
}

/// Read one `>` line into `notes`. A line with no day and name (an AI may leave
/// out the time) is the next line of the comment above it; so is one set in by two or more spaces after
/// the `>`, whatever it says (`note_lines` writes it so when it looks dated).
fn take_note(notes: &mut Vec<PlannerNote>, line: &str) {
    let raw = line.trim().strip_prefix('>').unwrap_or("");
    let next = raw.strip_prefix(' ').unwrap_or(raw);
    let head = note_re().captures(raw.trim());
    if let Some(last) = notes.last_mut().filter(|_| head.is_none() || next.starts_with(' ')) {
        if !last.text.is_empty() {
            last.text.push('\n');
        }
        last.text.push_str(next);
        return;
    }
    notes.push(match head {
        Some(c) => PlannerNote {
            at: c[1].to_string(),
            who: c[2].trim().to_string(),
            text: c.get(3).map_or("", |m| m.as_str()).to_string(),
        },
        None => PlannerNote {
            at: String::new(),
            who: String::new(),
            text: raw.trim().to_string(),
        },
    });
}

/// A comment as lines of the file, `pad` spaces in: the first starts with
/// when and who (`head`), the others follow it.
fn note_lines(pad: usize, head: &str, note: &str) -> Vec<String> {
    let pad = " ".repeat(pad);
    let mut lines = note.split('\n');
    let mut out = vec![format!("{pad}> {head}{}", lines.next().unwrap_or(""))];
    out.extend(lines.map(|l| {
        let set_in = if note_re().is_match(l.trim()) && !l.starts_with(' ') { " " } else { "" };
        format!("{pad}> {set_in}{l}").trim_end().to_string()
    }));
    out
}

/// The `k`th comment of the item in lines `i..j`, or of its sub-item in lines
/// `sub`, and the lines it is in: counted as the parser counts them.
fn note_at(lines: &[String], i: usize, j: usize, sub: Option<Range<usize>>, k: usize) -> Option<(PlannerNote, Vec<usize>)> {
    let mut notes = Vec::new();
    let mut at: Vec<Vec<usize>> = Vec::new();
    for (x, part) in (i + 1..j).zip(body_parts(&lines[i + 1..j])) {
        let mine = match &sub {
            Some(s) => s.contains(&x) && lines[x].trim_start().starts_with('>'),
            None => part == Part::Plain(UnderKind::Note),
        };
        if !mine {
            continue;
        }
        take_note(&mut notes, &lines[x]);
        if notes.len() > at.len() {
            at.push(Vec::new());
        }
        at.last_mut()?.push(x);
    }
    (k < notes.len()).then(|| (notes.swap_remove(k), at.swap_remove(k)))
}

/// The sub-items in an item's body lines; `first` is the absolute index of
/// the first body line.
fn plan_subs(lines: &[&str], parts: &[Part], first: usize) -> Vec<PlannerSub> {
    let mut subs: Vec<PlannerSub> = Vec::new();
    let mut desc: Vec<String> = Vec::new();
    let flush = |subs: &mut Vec<PlannerSub>, desc: &mut Vec<String>| {
        if let Some(last) = subs.last_mut() {
            last.desc = desc.join("\n");
        }
        desc.clear();
    };
    for (k, (&line, &part)) in lines.iter().zip(parts).enumerate() {
        match part {
            Part::Sub => {
                flush(&mut subs, &mut desc);
                let c = sub_re().captures(line).unwrap();
                let state = plan_state(&c[1]).to_string();
                subs.push(PlannerSub {
                    i: first + k,
                    done: state == "done",
                    state,
                    text: c[2].to_string(),
                    desc: String::new(),
                    notes: Vec::new(),
                });
            }
            Part::SubBody => {
                let t = line.trim();
                if t.starts_with('>') {
                    if let Some(last) = subs.last_mut() {
                        take_note(&mut last.notes, t);
                    }
                } else {
                    let d = line.strip_prefix("    ").unwrap_or(t);
                    desc.push(d.trim_end().to_string());
                }
            }
            Part::Plain(_) => {}
        }
    }
    flush(&mut subs, &mut desc);
    subs
}

fn plan_body(lines: &[&str], parts: &[Part]) -> (String, Vec<PlannerNote>, Vec<String>, String) {
    let mut desc = Vec::new();
    let mut notes = Vec::new();
    let mut who = Vec::new();
    let mut pri = String::new();
    for (&line, &part) in lines.iter().zip(parts) {
        // sub-item lines and their lines are not the card's own
        let Part::Plain(kind) = part else {
            continue;
        };
        let t = line.strip_prefix("  ").unwrap_or_else(|| line.trim_start());
        match kind {
            UnderKind::Who => {
                if who.is_empty() {
                    if let Some(c) = who_re().captures(t.trim()) {
                        who = plan_who(&c[1]);
                    }
                }
            }
            UnderKind::Pri => {
                if pri.is_empty() {
                    if let Some(c) = pri_re().captures(t.trim()) {
                        pri = c[1].to_ascii_lowercase();
                    }
                }
            }
            UnderKind::Note => take_note(&mut notes, t),
            UnderKind::Desc => {
                desc.push(t.trim_end().to_string());
            }
        }
    }
    (
        desc.join("\n"),
        notes,
        who,
        if pri.is_empty() {
            "medium".to_string()
        } else {
            pri
        },
    )
}

pub fn planner_parse(text: &str) -> Vec<PlannerItem> {
    let lines: Vec<&str> = text.lines().collect();
    let mut items = Vec::new();
    let mut i = 0usize;
    while i < lines.len() {
        let line = lines[i];
        let Some(caps) = item_re().captures(line) else {
            i += 1;
            continue;
        };
        let mut j = i + 1;
        while j < lines.len() && plan_under(lines[j]) {
            j += 1;
        }
        let state = plan_state(&caps[1]).to_string();
        let mut item_text = caps[2].to_string();
        let mut date = caps.get(3).map(|m| m.as_str()).unwrap_or("").to_string();
        let mut at = caps.get(4).map(|m| m.as_str()).unwrap_or("").to_string();
        if !plan_when_ok(&date, &at) {
            item_text = [item_text.as_str(), date.as_str(), at.as_str()]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            date.clear();
            at.clear();
        }
        let raw_donedate = caps.get(5).map(|m| m.as_str()).unwrap_or("");
        let donedate = if state == "done" && plan_when_ok(raw_donedate, "") {
            raw_donedate.to_string()
        } else {
            String::new()
        };
        let body = &lines[i + 1..j];
        let parts = body_parts(body);
        let (desc, notes, assigned, priority) = plan_body(body, &parts);
        let subs = plan_subs(body, &parts, i + 1);
        items.push(PlannerItem {
            i,
            n: j - i,
            block: lines[i..j].join("\n"),
            line: line.to_string(),
            done: state == "done",
            state,
            text: item_text,
            date,
            time: at,
            donedate,
            priority,
            desc,
            notes,
            assigned,
            subs,
        });
        i = j;
    }
    items
}

pub fn planner_line(state: &str, text: &str, date: &str, at: &str, donedate: &str) -> String {
    let mark = match state {
        "open" => " ",
        "paused" => "-",
        _ => "x",
    };
    let done = if donedate.is_empty() {
        String::new()
    } else {
        format!("✓{donedate}")
    };
    let tail = [text, date, at, done.as_str()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    format!("- [{mark}] {tail}")
}

fn body_text(body: &Value) -> String {
    body.get("text")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn plan_fields(body: &Value) -> Result<(String, String, String), PlannerError> {
    static TAIL_DATE_RE: OnceLock<Regex> = OnceLock::new();
    let text = body_text(body);
    let date = body.get("date").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let at = body.get("time").and_then(|v| v.as_str()).unwrap_or("").to_string();
    if text.is_empty() {
        return Err(PlannerError::BadInput("write something first".into()));
    }
    if text.chars().count() > PLANNER_TEXT {
        return Err(PlannerError::BadInput("that is too long".into()));
    }
    if !plan_when_ok(&date, &at) {
        return Err(PlannerError::BadInput(
            "a date is YYYY-MM-DD and a time is HH:MM".into(),
        ));
    }
    if !at.is_empty() && date.is_empty() {
        return Err(PlannerError::BadInput("a time needs a date".into()));
    }
    let dre = TAIL_DATE_RE
        .get_or_init(|| Regex::new(r"\s(\d{4}-\d{2}-\d{2})(?:\s+\d{1,2}:\d{2})?$").unwrap());
    if date.is_empty() {
        if let Some(c) = dre.captures(&text) {
            if plan_when_ok(&c[1], "") {
                return Err(PlannerError::BadInput(
                    "the text ends with a date: put it in the date box".into(),
                ));
            }
        }
    }
    Ok((text, date, at))
}

fn plan_pri_line(body: &Value) -> Result<Option<Vec<String>>, PlannerError> {
    let Some(val) = body.get("priority").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let pri = val.as_str().unwrap_or("").trim().to_ascii_lowercase();
    if !PLANNER_PRIORITIES.contains(&pri.as_str()) {
        return Err(PlannerError::BadInput(format!(
            "Priority is one of: {}",
            PLANNER_PRIORITIES.join(", ")
        )));
    }
    if pri == "medium" {
        Ok(Some(Vec::new()))
    } else {
        Ok(Some(vec![format!("  Priority: {pri}")]))
    }
}

fn plan_desc_lines(body: &Value) -> Result<Vec<String>, PlannerError> {
    let raw = body.get("desc").and_then(|v| v.as_str()).unwrap_or("");
    let desc: Vec<String> = raw
        .lines()
        .filter(|x| !x.trim().is_empty())
        .map(|x| format!("  {}", x.trim_end()))
        .collect();
    let total_chars: usize = desc.iter().map(|x| x.chars().count()).sum();
    if total_chars > PLANNER_NOTE * 4 {
        return Err(PlannerError::BadInput("that description is too long".into()));
    }
    if desc.iter().any(|x| plan_kind(x) != UnderKind::Desc) {
        return Err(PlannerError::BadInput(
            "a description line cannot start with \">\", \"Assigned:\" or \"Priority:\"; write those in their own boxes".into(),
        ));
    }
    if desc.iter().any(|x| sub_re().is_match(x)) {
        return Err(PlannerError::BadInput(
            "a description line cannot start with \"- [ ]\"; add it as a sub-item".into(),
        ));
    }
    Ok(desc)
}

/// A sub-item's words: one line, not empty, not too long.
fn sub_text(body: &Value) -> Result<String, PlannerError> {
    let text = body_text(body);
    if text.is_empty() {
        return Err(PlannerError::BadInput("write something first".into()));
    }
    if text.chars().count() > PLANNER_TEXT {
        return Err(PlannerError::BadInput("that is too long".into()));
    }
    Ok(text)
}

/// A sub-item's description lines, indented four spaces under it.
fn sub_desc_lines(body: &Value) -> Result<Vec<String>, PlannerError> {
    let raw = body.get("desc").and_then(|v| v.as_str()).unwrap_or("");
    let desc: Vec<String> = raw
        .lines()
        .filter(|x| !x.trim().is_empty())
        .map(|x| format!("    {}", x.trim_end()))
        .collect();
    let total_chars: usize = desc.iter().map(|x| x.chars().count()).sum();
    if total_chars > PLANNER_NOTE * 4 {
        return Err(PlannerError::BadInput("that description is too long".into()));
    }
    if desc.iter().any(|x| x.trim_start().starts_with('>')) {
        return Err(PlannerError::BadInput(
            "a description line cannot start with \">\"; write a comment instead".into(),
        ));
    }
    Ok(desc)
}

fn sub_line(state: &str, text: &str) -> String {
    let mark = match state {
        "open" => " ",
        "paused" => "-",
        _ => "x",
    };
    format!("  - [{mark}] {text}")
}

/// A comment's words: its lines and what they are set in by are kept, other
/// runs of spaces are one space.
pub fn planner_note(text: &str) -> String {
    text.trim()
        .lines()
        .map(|l| {
            let words = l.trim_start_matches([' ', '\t', '\u{3000}']);
            let set_in = if words.trim().is_empty() { "" } else { &l[..l.len() - words.len()] };
            format!("{set_in}{}", words.split_whitespace().collect::<Vec<_>>().join(" "))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn note_text(body: &Value, most: usize) -> Result<String, PlannerError> {
    let note = planner_note(body.get("text").and_then(|v| v.as_str()).unwrap_or(""));
    if note.is_empty() {
        return Err(PlannerError::BadInput("write something first".into()));
    }
    if note.chars().count() > most {
        return Err(PlannerError::BadInput("that comment is too long".into()));
    }
    Ok(note)
}

/// A new comment's start (when and who) and its words, checked (items and
/// sub-items alike).
fn note_parts(body: &Value, now: &str) -> Result<(String, String), PlannerError> {
    let note = note_text(body, PLANNER_NOTE)?;
    let raw_who = body
        .get("who")
        .and_then(|v| v.as_str())
        .unwrap_or("Me")
        .replace(':', " ");
    let who_norm: String = raw_who
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(40)
        .collect();
    let who = if who_norm.is_empty() {
        "Me".to_string()
    } else {
        who_norm
    };
    Ok((format!("{now} {who}: "), note))
}

fn plan_who_line(body: &Value) -> Result<Vec<String>, PlannerError> {
    static TAB_RE: OnceLock<Regex> = OnceLock::new();
    let tre = TAB_RE.get_or_init(|| Regex::new(r"^[^\s,@]{1,80}$").unwrap());
    let joined = body
        .get("assigned")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str())
                .collect::<Vec<_>>()
                .join(",")
        })
        .unwrap_or_default();
    let names = plan_who(&joined);
    if names.len() > 20 || !names.iter().all(|x| tre.is_match(x)) {
        return Err(PlannerError::BadInput("Assigned is a list of tab names".into()));
    }
    if names.is_empty() {
        Ok(Vec::new())
    } else {
        let formatted: Vec<String> = names.iter().map(|n| format!("@{n}")).collect();
        Ok(vec![format!("  Assigned: {}", formatted.join(", "))])
    }
}

fn plan_hhmm(at: &str) -> String {
    if at.len() == 4 {
        format!("0{at}")
    } else {
        at.to_string()
    }
}

pub fn planner_apply(
    text: &str,
    op: &str,
    body: &Value,
    today: &str,
    now: &str,
) -> Result<String, PlannerError> {
    let mut lines: Vec<String> = if text.is_empty() {
        Vec::new()
    } else {
        text.lines().map(str::to_string).collect()
    };

    if op == "add" {
        if lines.is_empty() {
            lines = PLANNER_HEAD.lines().map(str::to_string).collect();
        }
        let state = if body.get("paused").and_then(|v| v.as_bool()) == Some(true) {
            "paused"
        } else {
            "open"
        };
        let (it, date, at) = plan_fields(body)?;
        let mut new_lines = vec![planner_line(state, &it, &date, &at, "")];
        if let Some(p) = plan_pri_line(body)? {
            new_lines.extend(p);
        }
        new_lines.extend(plan_who_line(body)?);
        new_lines.extend(plan_desc_lines(body)?);

        let mut end = lines.len();
        while end > 0 && lines[end - 1].trim().is_empty() {
            end -= 1;
        }
        lines.splice(end..end, new_lines);
        return Ok(format!("{}\n", lines.join("\n")));
    }

    let i = body
        .get("i")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
        .filter(|&idx| idx < lines.len())
        .ok_or_else(|| PlannerError::Conflict("the planner changed; look again".into()))?;
    let was = body
        .get("block")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let caps = item_re()
        .captures(&lines[i])
        .ok_or_else(|| PlannerError::Conflict("the planner changed; look again".into()))?;
    let mut j = i + 1;
    while j < lines.len() && plan_under(&lines[j]) {
        j += 1;
    }
    if lines[i..j].join("\n") != was {
        return Err(PlannerError::Conflict(
            "the planner changed; look again".into(),
        ));
    }

    let mut state = plan_state(&caps[1]).to_string();
    let cur_text = caps[2].to_string();
    let cur_date = caps.get(3).map(|m| m.as_str()).unwrap_or("").to_string();
    let cur_at = caps.get(4).map(|m| m.as_str()).unwrap_or("").to_string();
    let donedate = caps.get(5).map(|m| m.as_str()).unwrap_or("").to_string();

    match op {
        "toggle" => {
            lines[i] = if state == "done" {
                planner_line("open", &cur_text, &cur_date, &cur_at, "")
            } else {
                planner_line("done", &cur_text, &cur_date, &cur_at, today)
            };
        }
        "edit" => {
            if state != "done" {
                state = if body.get("paused").and_then(|v| v.as_bool()) == Some(true) {
                    "paused".to_string()
                } else {
                    "open".to_string()
                };
            }
            let under: Vec<String> = lines[i + 1..j].to_vec();
            let parts = body_parts(&under);
            let part = |k: UnderKind| -> Vec<String> {
                under
                    .iter()
                    .zip(&parts)
                    .filter(|(_, p)| **p == Part::Plain(k))
                    .map(|(x, _)| x.clone())
                    .collect()
            };
            // sub-items with their lines, kept as they are
            let sub_blocks: Vec<String> = under
                .iter()
                .zip(&parts)
                .filter(|(_, p)| matches!(p, Part::Sub | Part::SubBody))
                .map(|(x, _)| x.clone())
                .collect();
            let mut who = part(UnderKind::Who).into_iter().take(1).collect::<Vec<_>>();
            let mut desc = part(UnderKind::Desc);
            let mut pri = part(UnderKind::Pri).into_iter().take(1).collect::<Vec<_>>();
            let has_desc = body.get("desc").is_some_and(|v| v.is_string());
            let has_assigned = body.get("assigned").is_some_and(|v| v.is_array());
            let asked_pri = plan_pri_line(body)?;
            if has_desc {
                desc = plan_desc_lines(body)?;
            }
            if has_assigned {
                who = plan_who_line(body)?;
            }
            if let Some(ref p) = asked_pri {
                pri = p.clone();
            }
            let new_under = if has_desc || has_assigned || asked_pri.is_some() {
                let mut combined = Vec::new();
                combined.extend(pri);
                combined.extend(who);
                combined.extend(desc);
                // after the description: an indented description line can
                // then never join the sub-item above it
                combined.extend(sub_blocks);
                combined.extend(part(UnderKind::Note));
                combined
            } else {
                under
            };
            let (new_text, new_date, new_at) = plan_fields(body)?;
            let same = (
                state.as_str(),
                new_text.as_str(),
                new_date.as_str(),
                plan_hhmm(&new_at),
            ) == (
                plan_state(&caps[1]),
                cur_text.split_whitespace().collect::<Vec<_>>().join(" ").as_str(),
                cur_date.as_str(),
                plan_hhmm(&cur_at),
            );
            let head_line = if same {
                lines[i].clone()
            } else {
                planner_line(&state, &new_text, &new_date, &new_at, &donedate)
            };
            let mut replacement = vec![head_line];
            replacement.extend(new_under);
            lines.splice(i..j, replacement);
        }
        "delete" => {
            lines.drain(i..j);
        }
        "comment" => {
            let (head, note) = note_parts(body, now)?;
            lines.splice(j..j, note_lines(2, &head, &note));
        }
        // The `note`th comment of the card, or of its sub-item at line `sub`:
        // new words (its day and name stay), or gone.
        "noteedit" | "notedelete" => {
            let gone = || PlannerError::Conflict("the planner changed; look again".into());
            let num = |k: &str| body.get(k).and_then(|v| v.as_u64()).map(|n| n as usize);
            let sub = match body.get("sub").filter(|v| !v.is_null()) {
                None => None,
                Some(_) => {
                    let s = num("sub").filter(|&s| s > i && s < j && sub_re().is_match(&lines[s])).ok_or_else(gone)?;
                    Some(s + 1..(s + 1..j).find(|&x| !lines[x].starts_with("    ")).unwrap_or(j))
                }
            };
            let pad = if sub.is_some() { 4 } else { 2 };
            // what the card says, but for the comment itself
            let rest = |ls: &[String], drop: bool| {
                let mut it = planner_parse(&ls.join("\n")).into_iter().next()?;
                let on = body.get("sub").and_then(Value::as_u64).and_then(|s| it.subs.iter().position(|x| x.i as u64 + i as u64 == s));
                let k = num("note")?;
                let notes = on.map_or(&mut it.notes, |s| &mut it.subs[s].notes);
                if drop && k < notes.len() {
                    notes.remove(k);
                } else if let Some(n) = notes.get_mut(k).filter(|_| op == "noteedit") {
                    n.text.clear();
                }
                it.subs.iter_mut().for_each(|s| s.i = 0);
                Some((it.desc, it.notes, it.assigned, it.priority, it.subs))
            };
            let was = rest(&lines[i..j], op == "notedelete");
            let (note, at) = num("note").and_then(|k| note_at(&lines, i, j, sub, k)).ok_or_else(gone)?;
            let new = if op == "noteedit" {
                // as long as a description may be: an AI's comment can be long
                let text = note_text(body, PLANNER_NOTE * 4)?;
                let head = if note.at.is_empty() { String::new() } else { format!("{} {}: ", note.at, note.who) };
                note_lines(pad, &head, &text)
            } else {
                Vec::new()
            };
            for &x in at.iter().rev() {
                lines.remove(x);
            }
            let end = j - at.len() + new.len();
            lines.splice(at[0]..at[0], new);
            // a line under it could now belong to something else: then not from here
            if rest(&lines[i..end], false) != was {
                return Err(PlannerError::BadInput("other lines hang on this comment; change it in the planner file".into()));
            }
        }
        // Sub-item ops: the card check above already passed; each changes
        // only the sub-item's own line(s), or inserts one new line.
        "subadd" => {
            let text = sub_text(body)?;
            let state = if body.get("paused").and_then(|v| v.as_bool()) == Some(true) {
                "paused"
            } else {
                "open"
            };
            // after the card's last sub-item, or at the end of its lines
            let parts = body_parts(&lines[i + 1..j]);
            let at = parts
                .iter()
                .rposition(|p| matches!(p, Part::Sub | Part::SubBody))
                .map_or(j, |k| i + 1 + k + 1);
            lines.insert(at, sub_line(state, &text));
        }
        "subtoggle" | "subedit" | "subdelete" | "subcomment" => {
            let s = body
                .get("sub")
                .and_then(|v| v.as_u64())
                .map(|n| n as usize)
                .filter(|&s| s > i && s < j)
                .ok_or_else(|| PlannerError::Conflict("the planner changed; look again".into()))?;
            let sc = sub_re()
                .captures(&lines[s])
                .ok_or_else(|| PlannerError::Conflict("the planner changed; look again".into()))?;
            let sub_state = plan_state(&sc[1]).to_string();
            let sub_cur = sc[2].to_string();
            let mut e = s + 1;
            while e < j && lines[e].starts_with("    ") {
                e += 1;
            }
            match op {
                // open or on hold -> done -> open, like an item's tick
                "subtoggle" => {
                    let mark = if sub_state == "done" { " " } else { "x" };
                    lines[s].replace_range(5..6, mark);
                }
                "subedit" => {
                    let text = sub_text(body)?;
                    let mut state = sub_state.clone();
                    if state != "done" {
                        state = if body.get("paused").and_then(|v| v.as_bool()) == Some(true) {
                            "paused".to_string()
                        } else {
                            "open".to_string()
                        };
                    }
                    let same = state == sub_state
                        && text == sub_cur.split_whitespace().collect::<Vec<_>>().join(" ");
                    if !same {
                        lines[s] = sub_line(&state, &text);
                    }
                    if body.get("desc").is_some_and(|v| v.is_string()) {
                        let mut block = sub_desc_lines(body)?;
                        block.extend(
                            lines[s + 1..e]
                                .iter()
                                .filter(|x| x.trim_start().starts_with('>'))
                                .cloned(),
                        );
                        if block[..] != lines[s + 1..e] {
                            lines.splice(s + 1..e, block);
                        }
                    }
                }
                "subdelete" => {
                    lines.drain(s..e);
                }
                _ => {
                    let (head, note) = note_parts(body, now)?;
                    lines.splice(e..e, note_lines(4, &head, &note));
                }
            }
        }
        other => return Err(PlannerError::UnknownOp(other.to_string())),
    }

    Ok(format!("{}\n", lines.join("\n")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: &str = "2026-12-15 10:00";
    const TODAY: &str = "2026-12-15";

    // A card shaped like a real one: numbered lines with deeper lines under
    // them, "  - " lines without a checkbox, and comments. No sub-items.
    const PLAIN: &str = "\
- [ ] release prepare
  Priority: important
  Assigned: @rel, @nvs
  Items:
  1. support fmp4
  4. mount status
     2026-12-15 Yolin: must do
     (a) log (b) warn_
  - 第 1、2 項：兩機種都在 master
  - [ x] not a sub-item
   - [ ] three spaces: not a sub-item
  > 2026-12-08 14:37 Chris: new
- [x] other ✓2026-12-01
";

    const SUBS: &str = "\
- [ ] release prepare 2026-12-20
  - [x] support fmp4
  Priority: urgent
  intro line
  - [ ] support H.265
    needs the encoder
    > 2026-12-10 09:00 Chris: started
      second desc line
  Assigned: @rel
  - [-] tampering
  > 2026-12-08 14:37 Chris: card note
  more desc
  - [X] force https
    > not dated
- [ ] next
";

    fn apply(text: &str, op: &str, body: Value) -> Result<String, PlannerError> {
        planner_apply(text, op, &body, TODAY, NOW)
    }

    fn card(text: &str) -> PlannerItem {
        planner_parse(text).into_iter().next().unwrap()
    }

    /// The lines that differ between two texts, as (old, new) slices.
    fn changed(old: &str, new: &str) -> (Vec<String>, Vec<String>) {
        let a: Vec<&str> = old.lines().collect();
        let b: Vec<&str> = new.lines().collect();
        let mut s = 0;
        while s < a.len() && s < b.len() && a[s] == b[s] {
            s += 1;
        }
        let mut e = 0;
        while e < a.len() - s && e < b.len() - s && a[a.len() - 1 - e] == b[b.len() - 1 - e] {
            e += 1;
        }
        (
            a[s..a.len() - e].iter().map(|x| x.to_string()).collect(),
            b[s..b.len() - e].iter().map(|x| x.to_string()).collect(),
        )
    }

    #[test]
    fn a_card_without_sub_items_parses_as_before() {
        let it = card(PLAIN);
        assert!(it.subs.is_empty());
        assert_eq!(it.n, 12);
        assert_eq!(it.priority, "important");
        assert_eq!(it.assigned, vec!["rel", "nvs"]);
        assert_eq!(it.notes.len(), 1);
        assert_eq!(
            it.desc,
            "Items:\n1. support fmp4\n4. mount status\n   2026-12-15 Yolin: must do\n   (a) log (b) warn_\n\
             - 第 1、2 項：兩機種都在 master\n- [ x] not a sub-item\n - [ ] three spaces: not a sub-item"
        );
    }

    #[test]
    fn sub_items_parse_in_any_order_with_the_cards_own_lines() {
        let it = card(SUBS);
        assert_eq!((it.date.as_str(), it.priority.as_str()), ("2026-12-20", "urgent"));
        assert_eq!(it.assigned, vec!["rel"]);
        assert_eq!(it.desc, "intro line\nmore desc");
        assert_eq!(it.notes.len(), 1);
        assert_eq!(it.notes[0].text, "card note");
        let got: Vec<(usize, &str, bool, &str)> =
            it.subs.iter().map(|s| (s.i, s.state.as_str(), s.done, s.text.as_str())).collect();
        assert_eq!(
            got,
            vec![
                (1, "done", true, "support fmp4"),
                (4, "open", false, "support H.265"),
                (9, "paused", false, "tampering"),
                (12, "done", true, "force https"),
            ]
        );
        let h265 = &it.subs[1];
        assert_eq!(h265.desc, "needs the encoder\n  second desc line");
        assert_eq!(
            h265.notes,
            vec![PlannerNote { at: "2026-12-10 09:00".into(), who: "Chris".into(), text: "started".into() }]
        );
        assert_eq!(it.subs[3].notes[0].text, "not dated");
        assert_eq!(it.subs[3].notes[0].at, "");
        assert!(it.subs[0].desc.is_empty() && it.subs[0].notes.is_empty());
        // the card's block still has every line
        assert_eq!(it.n, 14);
    }

    fn sub_ref(text: &str, k: usize) -> Value {
        let it = card(text);
        json!({ "i": it.i, "block": it.block, "sub": it.subs[k].i })
    }

    fn with(mut v: Value, extra: Value) -> Value {
        for (k, x) in extra.as_object().unwrap() {
            v[k] = x.clone();
        }
        v
    }

    #[test]
    fn subtoggle_changes_only_the_mark() {
        let new = apply(SUBS, "subtoggle", sub_ref(SUBS, 1)).unwrap();
        assert_eq!(changed(SUBS, &new), (vec!["  - [ ] support H.265".into()], vec!["  - [x] support H.265".into()]));
        let back = apply(&new, "subtoggle", sub_ref(&new, 1)).unwrap();
        assert_eq!(back, SUBS);
        // on hold -> done; done (X) -> open
        let new = apply(SUBS, "subtoggle", sub_ref(SUBS, 2)).unwrap();
        assert_eq!(changed(SUBS, &new).1, vec!["  - [x] tampering".to_string()]);
        let new = apply(SUBS, "subtoggle", sub_ref(SUBS, 3)).unwrap();
        assert_eq!(changed(SUBS, &new).1, vec!["  - [ ] force https".to_string()]);
    }

    #[test]
    fn subadd_goes_after_the_last_sub_item_or_at_the_end() {
        let it = card(SUBS);
        let new = apply(SUBS, "subadd", json!({ "i": it.i, "block": it.block, "text": "  new   one " })).unwrap();
        let (old, add) = changed(SUBS, &new);
        assert!(old.is_empty());
        assert_eq!(add, vec!["  - [ ] new one".to_string()]);
        let lines: Vec<&str> = new.lines().collect();
        assert_eq!(lines[14], "  - [ ] new one");
        assert_eq!(lines[15], "- [ ] next");
        assert_eq!(card(&new).subs.len(), 5);

        let it = card(PLAIN);
        let new = apply(PLAIN, "subadd", json!({ "i": it.i, "block": it.block, "text": "first", "paused": true })).unwrap();
        let lines: Vec<&str> = new.lines().collect();
        assert_eq!(lines[12], "  - [-] first");
        assert_eq!(lines[13], "- [x] other ✓2026-12-01");
        let it = card(&new);
        assert_eq!(it.subs.len(), 1);
        assert_eq!(it.desc, card(PLAIN).desc);
        assert_eq!(it.notes, card(PLAIN).notes);
        assert!(matches!(
            apply(PLAIN, "subadd", json!({ "i": 0, "block": card(PLAIN).block, "text": " " })),
            Err(PlannerError::BadInput(_))
        ));
    }

    #[test]
    fn subedit_changes_the_line_and_its_description_only() {
        let r = sub_ref(SUBS, 1);
        let new = apply(SUBS, "subedit", with(r.clone(), json!({ "text": "support H.265 main", "paused": true }))).unwrap();
        assert_eq!(changed(SUBS, &new), (vec!["  - [ ] support H.265".into()], vec!["  - [-] support H.265 main".into()]));
        // same words and state: nothing changes
        assert_eq!(apply(SUBS, "subedit", with(r.clone(), json!({ "text": "support H.265" }))).unwrap(), SUBS);
        // a new description replaces the old one; the comment stays under it
        let new = apply(SUBS, "subedit", with(r.clone(), json!({ "text": "support H.265", "desc": "one\n\n  two" }))).unwrap();
        let lines: Vec<&str> = new.lines().collect();
        assert_eq!(&lines[4..8], &["  - [ ] support H.265", "    one", "      two", "    > 2026-12-10 09:00 Chris: started"]);
        assert_eq!(lines[8], "  Assigned: @rel");
        assert_eq!(card(&new).subs[1].desc, "one\n  two");
        // a done sub-item stays done
        let new = apply(SUBS, "subedit", with(sub_ref(SUBS, 0), json!({ "text": "fmp4", "paused": true }))).unwrap();
        assert_eq!(changed(SUBS, &new).1, vec!["  - [x] fmp4".to_string()]);
        assert!(matches!(
            apply(SUBS, "subedit", with(r, json!({ "text": "x", "desc": "> no" }))),
            Err(PlannerError::BadInput(_))
        ));
    }

    #[test]
    fn subdelete_removes_the_sub_item_and_its_lines() {
        let new = apply(SUBS, "subdelete", sub_ref(SUBS, 1)).unwrap();
        let (old, now) = changed(SUBS, &new);
        assert_eq!(
            old,
            vec![
                "  - [ ] support H.265",
                "    needs the encoder",
                "    > 2026-12-10 09:00 Chris: started",
                "      second desc line"
            ]
        );
        assert!(now.is_empty());
        let it = card(&new);
        assert_eq!(it.subs.len(), 3);
        assert_eq!(it.desc, "intro line\nmore desc");
    }

    #[test]
    fn subcomment_goes_at_the_end_of_the_sub_items_lines() {
        let new = apply(SUBS, "subcomment", with(sub_ref(SUBS, 1), json!({ "text": "done  soon", "who": "Chris: L" }))).unwrap();
        let (old, add) = changed(SUBS, &new);
        assert!(old.is_empty());
        assert_eq!(add, vec![format!("    > {NOW} Chris L: done soon")]);
        let lines: Vec<&str> = new.lines().collect();
        assert_eq!(lines[8], format!("    > {NOW} Chris L: done soon"));
        let it = card(&new);
        assert_eq!(it.subs[1].notes.len(), 2);
        assert_eq!(it.notes.len(), 1);
        // a sub-item with no lines under it
        let new = apply(SUBS, "subcomment", with(sub_ref(SUBS, 0), json!({ "text": "ok" }))).unwrap();
        assert_eq!(new.lines().nth(2).unwrap(), format!("    > {NOW} Me: ok"));
        assert_eq!(card(&new).subs[0].notes[0].text, "ok");
    }

    #[test]
    fn a_comment_keeps_its_lines() {
        let typed = " one  two \r\n\n  - set in\n2026-12-08 14:37 Bob: not a new comment\nlast\n\n";
        let kept = "one two\n\n  - set in\n 2026-12-08 14:37 Bob: not a new comment\nlast";
        let new = apply(SUBS, "comment", json!({ "i": 0, "block": card(SUBS).block, "text": typed, "who": "Chris" })).unwrap();
        let (old, add) = changed(SUBS, &new);
        assert!(old.is_empty());
        assert_eq!(add, [&format!("  > {NOW} Chris: one two"), "  >", "  >   - set in", "  >  2026-12-08 14:37 Bob: not a new comment", "  > last"]);
        let it = card(&new);
        assert_eq!((it.notes.len(), it.subs.len(), it.desc.as_str()), (2, card(SUBS).subs.len(), "intro line\nmore desc"));
        assert_eq!((it.notes[1].who.as_str(), it.notes[1].text.as_str()), ("Chris", kept));
        // the next comment is its own, and a change of the card leaves both whole
        let two = apply(&new, "comment", json!({ "i": 0, "block": it.block, "text": "ok", "who": "Ann" })).unwrap();
        let it = card(&two);
        assert_eq!((it.notes.len(), it.notes[1].text.as_str(), it.notes[2].text.as_str()), (3, kept, "ok"));
        let ed = apply(&two, "edit", json!({ "i": 0, "block": it.block, "text": it.text, "date": it.date, "time": it.time, "desc": "new" })).unwrap();
        assert_eq!((card(&ed).notes, card(&ed).desc), (it.notes, "new".to_string()));

        // the same under a sub-item
        let new = apply(SUBS, "subcomment", with(sub_ref(SUBS, 1), json!({ "text": typed, "who": "Chris" }))).unwrap();
        let sub = card(&new).subs[1].clone();
        assert_eq!((sub.notes.len(), sub.notes[1].text.as_str()), (2, kept));
        assert_eq!((card(&new).notes, card(&new).subs.len()), (card(SUBS).notes, card(SUBS).subs.len()));
        let ed = apply(&new, "subedit", with(sub_ref(&new, 1), json!({ "text": sub.text, "desc": "new" }))).unwrap();
        assert_eq!((card(&ed).subs[1].notes.clone(), card(&ed).subs[1].desc.as_str()), (sub.notes, "new"));

        // only empty lines is nothing; the limit counts the whole comment
        for bad in [" \n \n".to_string(), format!("{}\n{}", "a".repeat(1000), "b".repeat(1000))] {
            assert!(matches!(apply(SUBS, "comment", json!({ "i": 0, "block": card(SUBS).block, "text": bad })), Err(PlannerError::BadInput(_))));
        }
    }

    #[test]
    fn a_comment_can_be_changed_or_deleted() {
        let say = |t: &str, text: &str| apply(t, "comment", json!({ "i": 0, "block": card(t).block, "text": text, "who": "Ann" })).unwrap();
        let on = |t: &str, k: usize, more: Value| with(json!({ "i": 0, "block": card(t).block, "note": k }), more);
        let texts = |t: &str| card(t).notes.iter().map(|n| n.text.clone()).collect::<Vec<_>>();
        let three = say(&say(SUBS, "one\ntwo\nthree"), "last");
        assert_eq!(texts(&three), ["card note", "one\ntwo\nthree", "last"]);

        // new words, more or fewer lines: only its own lines change, its day and name stay
        let new = apply(&three, "noteedit", on(&three, 1, json!({ "text": "1\n\n2" }))).unwrap();
        assert_eq!(texts(&new), ["card note", "1\n\n2", "last"]);
        assert_eq!((&card(&new).notes[1].at, &card(&new).notes[1].who), (&card(&three).notes[1].at, &"Ann".to_string()));
        let (old, add) = changed(&three, &new);
        assert_eq!((old.len(), add), (3, vec![format!("  > {NOW} Ann: 1"), "  >".to_string(), "  > 2".to_string()]));
        assert_eq!(apply(&three, "noteedit", on(&three, 1, json!({ "text": "one\ntwo\nthree" }))).unwrap(), three);
        // gone, with all its lines and nothing else
        assert_eq!(apply(&three, "notedelete", on(&three, 1, json!({}))).unwrap(), say(SUBS, "last"));

        // a sub-item's: the card's own comments and the other sub-items stay
        let s = card(SUBS).subs[1].i;
        let new = apply(SUBS, "noteedit", on(SUBS, 0, json!({ "sub": s, "text": "a\nb" }))).unwrap();
        let (was, now) = (card(SUBS), card(&new));
        assert_eq!((now.subs[1].notes.len(), now.subs[1].notes[0].text.as_str(), &now.notes), (1, "a\nb", &was.notes));
        assert_eq!((&now.subs[1].notes[0].who, &now.subs[1].desc), (&was.subs[1].notes[0].who, &was.subs[1].desc));
        let new = apply(SUBS, "notedelete", on(SUBS, 0, json!({ "sub": s }))).unwrap();
        assert!(card(&new).subs[1].notes.is_empty() && changed(SUBS, &new).0.len() == 1 && changed(SUBS, &new).1.is_empty());
        // one with no day and name keeps having none
        let s = card(SUBS).subs[3].i;
        let new = apply(SUBS, "noteedit", on(SUBS, 0, json!({ "sub": s, "text": "x\ny" }))).unwrap();
        assert_eq!((card(&new).subs[3].notes[0].at.as_str(), card(&new).subs[3].notes[0].text.as_str()), ("", "x\ny"));

        // an AI may leave out the time, or start its words on the next line: still its own comment
        let ai = "- [ ] T\n  > 2026-12-15 14:38 Chris: ask\n  > 2026-12-15 build-tab: done\n  > (1) a\n  > 2026-12-16 10:00 Bob:\n  > on the next line\n";
        assert_eq!(card(ai).notes.iter().map(|n| (n.at.as_str(), n.who.as_str(), n.text.as_str())).collect::<Vec<_>>(),
            [("2026-12-15 14:38", "Chris", "ask"), ("2026-12-15", "build-tab", "done\n(1) a"), ("2026-12-16 10:00", "Bob", "on the next line")]);
        assert_eq!(apply(ai, "notedelete", on(ai, 0, json!({}))).unwrap(), ai.replace("  > 2026-12-15 14:38 Chris: ask\n", ""));
        assert_eq!(apply(ai, "noteedit", on(ai, 1, json!({ "text": "done\n(1) a" }))).unwrap(), ai);
        // typed words never become another's comment, however they are set in
        for lead in ["", " ", "\t", "\u{3000}"] {
            for day in ["2026-12-08 14:37", "2026-12-08"] {
                let new = apply(ai, "noteedit", on(ai, 0, json!({ "text": format!("log:\n{lead}{day} Bob: x") }))).unwrap();
                assert_eq!((card(&new).notes.len(), card(&new).notes[0].text.contains("Bob: x")), (3, true), "{lead:?} {day}");
            }
        }
        let undated = "- [ ] T\n  > words\n";
        assert!(matches!(apply(undated, "noteedit", on(undated, 0, json!({ "text": "2026-12-08 14:37 Zed: hello" }))), Err(PlannerError::BadInput(_))));
        // a line that would join the sub-item above, were the comment gone
        let hang = "- [ ] T\n  - [ ] sub\n  > 2026-12-08 14:37 Chris: first\n    > 2026-12-08 15:00 Ann: reply\n";
        assert!(matches!(apply(hang, "notedelete", on(hang, 0, json!({}))), Err(PlannerError::BadInput(_))));
        assert_eq!(card(&apply(hang, "noteedit", on(hang, 0, json!({ "text": "a\nb" }))).unwrap()).notes.len(), 2);

        // not there, not a sub-item, empty, or the card changed meanwhile
        for (op, body) in [("notedelete", on(SUBS, 1, json!({}))), ("notedelete", on(SUBS, 0, json!({ "sub": 0 }))), ("noteedit", on(SUBS, 9, json!({ "text": "x" }))),
                           ("notedelete", json!({ "i": 0, "block": card(SUBS).block })), ("notedelete", on(&three, 0, json!({})))] {
            assert!(matches!(apply(SUBS, op, body), Err(PlannerError::Conflict(_))), "{op}");
        }
        assert!(matches!(apply(SUBS, "noteedit", on(SUBS, 0, json!({ "text": " \n" }))), Err(PlannerError::BadInput(_))));
    }

    #[test]
    fn sub_ops_refuse_a_changed_card_or_a_wrong_line() {
        let r = sub_ref(SUBS, 1);
        // the manager commented meanwhile: the card is not what the page saw
        let moved = apply(SUBS, "comment", json!({ "i": 0, "block": card(SUBS).block, "text": "hi" })).unwrap();
        for op in ["subtoggle", "subedit", "subdelete", "subcomment", "subadd"] {
            let body = with(r.clone(), json!({ "text": "x" }));
            assert!(matches!(apply(&moved, op, body), Err(PlannerError::Conflict(_))), "{op}");
        }
        // a line that is not a sub-item, or outside the card
        for s in [0, 2, 5, 15, 99] {
            let body = with(r.clone(), json!({ "sub": s }));
            assert!(matches!(apply(SUBS, "subtoggle", body), Err(PlannerError::Conflict(_))), "{s}");
        }
    }

    #[test]
    fn a_card_save_keeps_every_sub_item_line() {
        let it = card(SUBS);
        let new = apply(
            SUBS,
            "edit",
            json!({ "i": 0, "block": it.block, "text": it.text, "date": it.date, "priority": "low",
                    "assigned": ["rel"], "desc": "new desc" }),
        )
        .unwrap();
        let after = card(&new);
        assert_eq!(after.desc, "new desc");
        assert_eq!(after.priority, "low");
        let strip = |v: &[PlannerSub]| v.iter().map(|s| (s.state.clone(), s.text.clone(), s.desc.clone(), s.notes.clone())).collect::<Vec<_>>();
        assert_eq!(strip(&after.subs), strip(&it.subs));
        assert_eq!(after.notes, it.notes);
        // each sub-item block is byte-identical, in the same order
        let block = |t: &str| t.lines().filter(|l| sub_re().is_match(l) || l.starts_with("    ")).map(str::to_string).collect::<Vec<_>>();
        assert_eq!(block(&new), block(SUBS));
        // a description line cannot turn into a sub-item
        assert!(matches!(
            apply(SUBS, "edit", json!({ "i": 0, "block": it.block, "text": it.text, "date": it.date, "desc": "- [ ] sneaky" })),
            Err(PlannerError::BadInput(_))
        ));
    }

    /// Optional check against a real planner file and the JSON the code
    /// before sub-items gave for it (fields other than `subs`):
    /// TABIT_PLANNER_COPY=planner.md TABIT_PLANNER_BASE=base.json
    #[test]
    fn a_real_planner_file_parses_as_before_when_given() {
        let (Ok(copy), Ok(base)) = (std::env::var("TABIT_PLANNER_COPY"), std::env::var("TABIT_PLANNER_BASE")) else {
            return;
        };
        let text = std::fs::read_to_string(copy).unwrap();
        let want: Value = serde_json::from_str(&std::fs::read_to_string(base).unwrap()).unwrap();
        let mut got = serde_json::to_value(planner_parse(&text)).unwrap();
        for it in got.as_array_mut().unwrap() {
            assert_eq!(it["subs"], json!([]), "{}", it["text"]);
            it.as_object_mut().unwrap().remove("subs");
        }
        assert_eq!(got, want);
    }
}
