//! Markdown planner parser and atomic item mutator matching `tabit_chat.py`.

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::sync::OnceLock;

pub const PLANNER_HEAD: &str = "\
<!-- tabit planner: the user's own to-dos and dates.
     One item per line: \"- [ ] text\"; \"- [x] text\" when it is done; \"- [-] text\" when it is on hold.
     End an item with a date \" 2026-11-27\", or a date and time \" 2026-11-27 10:00\".
     A done item ends with the day it was done: \" ✓2026-11-26\".
     Lines under an item, indented by two spaces and with no blank line between, belong to it: a comment is
     \"  > 2026-11-26 14:30 Name: text\", \"  Assigned: @tab, @other-tab\" names the AI tabs
     working on it, \"  Priority: urgent\" (or important, medium, low; none is medium) says
     how much it matters (one of each), any other indented line is its description.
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

fn note_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(\d{4}-\d{2}-\d{2}) (\d{1,2}:\d{2}) ([^:]{1,40}): (.*)$").unwrap())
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

fn plan_body(lines: &[&str]) -> (String, Vec<PlannerNote>, Vec<String>, String) {
    let mut desc = Vec::new();
    let mut notes = Vec::new();
    let mut who = Vec::new();
    let mut pri = String::new();
    for &line in lines {
        let t = line.strip_prefix("  ").unwrap_or_else(|| line.trim_start());
        match plan_kind(line) {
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
            UnderKind::Note => {
                let raw = t.trim().strip_prefix('>').unwrap_or("").trim();
                if let Some(c) = note_re().captures(raw) {
                    notes.push(PlannerNote {
                        at: format!("{} {}", &c[1], &c[2]),
                        who: c[3].trim().to_string(),
                        text: c[4].to_string(),
                    });
                } else {
                    notes.push(PlannerNote {
                        at: String::new(),
                        who: String::new(),
                        text: raw.to_string(),
                    });
                }
            }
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
        let (desc, notes, assigned, priority) = plan_body(&lines[i + 1..j]);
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
    Ok(desc)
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
            let part = |k: UnderKind| -> Vec<String> {
                under
                    .iter()
                    .filter(|x| plan_kind(x) == k)
                    .cloned()
                    .collect()
            };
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
            let note = body_text(body);
            if note.is_empty() {
                return Err(PlannerError::BadInput("write something first".into()));
            }
            if note.chars().count() > PLANNER_NOTE {
                return Err(PlannerError::BadInput("that comment is too long".into()));
            }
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
            lines.insert(j, format!("  > {now} {who}: {note}"));
        }
        other => return Err(PlannerError::UnknownOp(other.to_string())),
    }

    Ok(format!("{}\n", lines.join("\n")))
}
