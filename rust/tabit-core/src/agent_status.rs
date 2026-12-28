//! AI agent status pipeline: evidence -> raw -> display FSM.
//!
//! Direct Rust port of `agent_status.py`.

use crate::agent_detect::DetectFlags;
use regex::{Regex, RegexBuilder};
use std::fs;
use std::path::Path;
use std::sync::OnceLock;
use toml::Value;

pub const BUSY_BOTTOM_LINES: usize = 14;
pub const TAIL_LINES: usize = 40;
pub const WORKING_MIN_HOLD_S: f64 = 0.8;
pub const WORKING_EPISODE_HOLD_S: f64 = 1.5;
pub const READY_STABLE_S: f64 = 1.0;

const DEFAULT_WORKING: &[&str] = &[
    r"esc to interrupt",
    r"\bactioning\b",
    r"\brecombobulating\b",
    r"\bthinking…|\bthinking\.\.\.",
    r"\bbaking…|\bbaking\.\.\.",
    r"\brun(?:ning)?\.\.\.",
    r"running tool",
    r"\bgenerating…|\bgenerating\.\.\.",
    r"\bcompacting…|\bcompacting\.\.\.",
    r"(?:^|\n)\s*[⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏]\s",
    r"[◐◓◑◒]",
    r"[a-z]{4,}ing\.\.\.\s*\(\d+s\b",
    r"\(\d+s\s*[·•]",
    r"ctrl\+b to run in background",
];

const DEFAULT_BLOCKED: &[&str] = &[
    r"do you want to proceed",
    r"do you want to\b",
    r"allow this (action|command|edit|tool)",
    r"permission request",
    r"waiting for (your )?(input|approval|confirmation)\b",
    r"needs? your (input|approval)\b",
    r"press enter to continue",
    r"\[y/n\]|\(y/n\)|\[Y/n\]|\(Y/n\)",
    r"❯\s*1\.\s*Yes",
    r"\b1\.\s*Yes\b.*\b2\.\s*No\b",
    r"run this command\?",
    r"Accept edits\??",
    r"\bAlways allow\b",
    r"Do you want to make this edit",
    r"enter to select",
    r"tab/arrow keys to navigate",
    r"arrow keys to navigate",
    r"accessing workspace:",
    r"is this a project you created or one you trust",
    r"i trust this folder",
    r"enter to confirm\b",
    r"esc to cancel\b",
    r"no, exit",
];

const DEFAULT_TURN_DONE: &[&str] = &[
    r"\bcrunched for\b",
    r"\bsautéed for\b",
    r"\bsauteed for\b",
    r"\bbrewed for\b",
    r"\bbaked for\b",
    r"\brecap:",
];

fn normalize_pattern_for_rust(pat: &str) -> String {
    // Only tabit_chrome.toml uses `(?=\s)` after a spinner glyph; since match
    // offsets are never sliced, matching the following whitespace char directly
    // has identical boolean semantics for single/multi-line bottom screens.
    pat.replace(r"(?=\s)", r"\s").replace(r"\b", r"(?-u:\b)")
}

fn compile_joined(patterns: &[&str], multiline: bool) -> Result<Regex, regex::Error> {
    let body = patterns
        .iter()
        .filter(|p| !p.is_empty())
        .map(|p| format!("(?:{})", normalize_pattern_for_rust(p)))
        .collect::<Vec<_>>()
        .join("|");
    RegexBuilder::new(&body)
        .case_insensitive(true)
        .dot_matches_new_line(true)
        .multi_line(multiline)
        .build()
}

#[derive(Debug, Clone)]
pub struct PatternPack {
    pub working: Regex,
    pub blocked: Regex,
    pub turn_done: Regex,
    pub trust_confirm: Regex,
    pub trust_choice: Regex,
    pub blocked_strong: Regex,
    pub busy_quick: Regex,
    pub source: String,
}

impl PatternPack {
    pub fn builtin() -> Self {
        Self {
            working: compile_joined(DEFAULT_WORKING, false).unwrap(),
            blocked: compile_joined(DEFAULT_BLOCKED, false).unwrap(),
            turn_done: compile_joined(DEFAULT_TURN_DONE, false).unwrap(),
            trust_confirm: compile_joined(
                &[r"enter to confirm|esc to cancel|i trust this folder|accessing workspace:"],
                false,
            )
            .unwrap(),
            trust_choice: compile_joined(
                &[r"(❯|›|>)\s*1\.\s*|^\s*1\.\s*Yes|^\s*2\.\s*No"],
                true,
            )
            .unwrap(),
            blocked_strong: compile_joined(
                &[r"❯\s*1\.\s*Yes|\b1\.\s*Yes\b.*\b2\.\s*No\b|\[y/n\]|do you want to proceed|Accept edits"],
                false,
            )
            .unwrap(),
            busy_quick: compile_joined(
                &[r"\bactioning\b|\brecombobulating\b|esc to interrupt|[a-z]{4,}ing\.\.\.\s*\(\d+s\b"],
                false,
            )
            .unwrap(),
            source: "builtin".to_string(),
        }
    }

    pub fn load(path: &Path) -> Self {
        let builtin = Self::builtin();
        let Ok(raw) = fs::read_to_string(path) else {
            return builtin;
        };
        let Ok(Value::Table(tbl)) = raw.parse::<Value>() else {
            return builtin;
        };
        let get_list = |key: &str, def: &[&str]| -> Vec<String> {
            if let Some(Value::Array(arr)) = tbl.get(key) {
                let strs: Vec<String> = arr
                    .iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect();
                if !strs.is_empty() {
                    return strs;
                }
            }
            def.iter().map(|s| s.to_string()).collect()
        };
        let compile_owned = |items: Vec<String>, multiline: bool| -> Option<Regex> {
            let refs: Vec<&str> = items.iter().map(|s| s.as_str()).collect();
            compile_joined(&refs, multiline).ok()
        };

        let Some(working) = compile_owned(get_list("working", DEFAULT_WORKING), false) else {
            return builtin;
        };
        let Some(blocked) = compile_owned(get_list("blocked", DEFAULT_BLOCKED), false) else {
            return builtin;
        };
        let Some(turn_done) = compile_owned(get_list("turn_done", DEFAULT_TURN_DONE), false) else {
            return builtin;
        };
        let Some(trust_confirm) = compile_owned(
            get_list(
                "trust_confirm",
                &[r"enter to confirm|esc to cancel|i trust this folder|accessing workspace:"],
            ),
            false,
        ) else {
            return builtin;
        };
        let Some(trust_choice) = compile_owned(
            get_list("trust_choice", &[r"(❯|›|>)\s*1\.\s*|^\s*1\.\s*Yes|^\s*2\.\s*No"]),
            true,
        ) else {
            return builtin;
        };
        let Some(blocked_strong) = compile_owned(
            get_list(
                "blocked_strong",
                &[r"❯\s*1\.\s*Yes|\b1\.\s*Yes\b.*\b2\.\s*No\b|\[y/n\]|do you want to proceed|Accept edits"],
            ),
            false,
        ) else {
            return builtin;
        };
        let Some(busy_quick) = compile_owned(
            get_list(
                "busy_quick",
                &[r"\bactioning\b|\brecombobulating\b|esc to interrupt|[a-z]{4,}ing\.\.\.\s*\(\d+s\b"],
            ),
            false,
        ) else {
            return builtin;
        };

        Self {
            working,
            blocked,
            turn_done,
            trust_confirm,
            trust_choice,
            blocked_strong,
            busy_quick,
            source: path.display().to_string(),
        }
    }
}

fn trimmed_lines(text: &str) -> Vec<&str> {
    let mut lines: Vec<&str> = text.lines().collect();
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    lines
}

pub fn bottom_text(text: &str, n: usize) -> String {
    if text.is_empty() {
        return String::new();
    }
    let lines = trimmed_lines(text);
    if lines.is_empty() || n == 0 {
        return String::new();
    }
    lines[lines.len().saturating_sub(n)..].join("\n")
}

pub fn last_nonempty_line(text: &str) -> &str {
    text.lines()
        .rev()
        .find(|ln| !ln.trim().is_empty())
        .unwrap_or("")
}

pub fn title_busy(osc_title: &str) -> bool {
    osc_title
        .chars()
        .any(|c| ('\u{2800}'..='\u{28FF}').contains(&c))
}

fn prompt_at_end(last: &str) -> bool {
    let s = last.trim_start();
    if let Some(rest) = s.strip_prefix('❯').or_else(|| s.strip_prefix('›')) {
        let rest_no_space = rest.trim_start();
        return rest_no_space.is_empty() || !rest.is_empty();
    }
    if let Some(rest) = s.strip_prefix('>') {
        return rest.trim().is_empty();
    }
    if let Some(rest) = s.strip_prefix("Human:") {
        return rest.trim().is_empty();
    }
    false
}

fn plain_modal_dialog(bottom: &str) -> bool {
    let lines = trimmed_lines(bottom);
    if lines.is_empty() {
        return false;
    }
    let end = lines.len();
    let mut i_opt = end;
    while i_opt > 0 {
        let ln = lines[i_opt - 1];
        if ln.trim().is_empty() {
            break;
        }
        let rule = {
            let t = ln.trim();
            t.chars().count() >= 10 && t.chars().all(|c| c == '─')
        };
        if rule {
            break;
        }
        let is_pick = ln
            .trim_start()
            .strip_prefix('❯')
            .is_some_and(|r| !r.is_empty() && r.chars().next().unwrap().is_whitespace() && !r.trim().is_empty());
        let is_opt = ln.starts_with(char::is_whitespace) && !ln.trim().is_empty();
        if !(is_pick || is_opt) {
            return false;
        }
        i_opt -= 1;
    }
    let opts = &lines[i_opt..end];
    let pick_count = opts
        .iter()
        .filter(|ln| {
            ln.trim_start()
                .strip_prefix('❯')
                .is_some_and(|r| !r.is_empty() && r.chars().next().unwrap().is_whitespace() && !r.trim().is_empty())
        })
        .count();
    if opts.len() < 2 || pick_count != 1 {
        return false;
    }
    let rule_idx = (0..i_opt).rev().find(|&j| {
        let t = lines[j].trim();
        t.chars().count() >= 10 && t.chars().all(|c| c == '─')
    });
    let Some(rule) = rule_idx else {
        return false;
    };
    (rule + 1..=i_opt.min(end.saturating_sub(1)))
        .any(|k| lines[k].trim().ends_with('?'))
}

/// Is line `i` the top of Claude's message box: a rule, with ❯ on the next
/// line? The rule may carry the conversation's name (──── name ─), and a
/// long one leaves a single ─ at each end. That could be any title, so then
/// the box's lower rule has to be there too.
pub fn is_box_top<S: AsRef<str>>(lines: &[S], i: usize) -> bool {
    let rule = |l: &str| l.trim_start().chars().take_while(|&c| c == '─').count() >= 10;
    if !lines.get(i + 1).is_some_and(|l| l.as_ref().trim_start().starts_with('❯')) {
        return false;
    }
    let top = lines[i].as_ref().trim();
    rule(top)
        || top.starts_with("─ ") && top.ends_with(" ─") && lines[i + 2..].iter().any(|l| rule(l.as_ref()))
}

/// True while a Claude Code question dialog is at the bottom (Python
/// `dialog_open`): an option under the cursor and the footer under the
/// options. Narrower than the blocked pack, which also takes the "accept
/// edits on" mode line and "Do you want to …" in a reply.
pub fn dialog_open(text: &str) -> bool {
    static CURSOR: OnceLock<Regex> = OnceLock::new();
    static PLAIN_CURSOR: OnceLock<Regex> = OnceLock::new();
    static FOOT: OnceLock<Regex> = OnceLock::new();
    static CONFIRM: OnceLock<Regex> = OnceLock::new();
    let cursor = CURSOR.get_or_init(|| Regex::new(r"(?m)^\s*[❯›>]\s*\d+\.\s").unwrap());
    let plain = PLAIN_CURSOR.get_or_init(|| Regex::new(r"(?m)^\s*[❯›>]\s+\S").unwrap());
    // with sub-agents running the hint line starts with other keys: "tab to
    // amend · ctrl+x ctrl+k twice to stop background agents · esc to cancel"
    let foot = FOOT.get_or_init(|| Regex::new(r"(?mi)^\s*(?:Esc to cancel|Enter to confirm)\b|·\s+esc to cancel\s*$").unwrap());
    let confirm = CONFIRM.get_or_init(|| Regex::new(r"(?mi)^\s*Enter to confirm\b").unwrap());
    let bottom = bottom_text(text, BUSY_BOTTOM_LINES);
    if cursor.is_match(&bottom) && foot.is_match(&bottom) {
        return true;
    }
    if plain.is_match(&bottom) && confirm.is_match(&bottom) {
        return true;
    }
    plain_modal_dialog(&bottom)
}

/// Parse Antigravity (`agy`) idle background-task lines and footer count from terminal screen text.
pub fn agy_bg_tasks_from_screen(screen: &str) -> Vec<String> {
    static FOOTER_RE: OnceLock<Regex> = OnceLock::new();
    static ROW_RE: OnceLock<Regex> = OnceLock::new();
    let footer_re = FOOTER_RE.get_or_init(|| {
        Regex::new(r"(?:\b|\s|[·•])(\d+)\s+task\(s\)\s*[·•]\s*/tasks\b").unwrap()
    });
    let row_re = ROW_RE.get_or_init(|| {
        Regex::new(r"^\s*[●•]\s+\[(\d{2}:\d{2}:\d{2})\]\s+(.+?)\s+running\s*$").unwrap()
    });

    let non_empty: Vec<&str> = screen
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if non_empty.is_empty() {
        return Vec::new();
    }

    let tail_footer = &non_empty[non_empty.len().saturating_sub(4)..];
    let footer_count = tail_footer.iter().rev().find_map(|ln| {
        footer_re
            .captures(ln)
            .and_then(|c| c.get(1))
            .and_then(|m| m.as_str().parse::<usize>().ok())
    });
    if footer_count == Some(0) {
        return Vec::new();
    }

    let tail_rows = &non_empty[non_empty.len().saturating_sub(16)..];
    let mut rows: Vec<String> = tail_rows
        .iter()
        .filter_map(|ln| {
            let cap = row_re.captures(ln)?;
            let ts = cap.get(1)?.as_str();
            let cmd = cap.get(2)?.as_str().trim();
            if cmd.is_empty() {
                None
            } else {
                Some(format!("[{ts}] {cmd}"))
            }
        })
        .collect();

    if let Some(n) = footer_count {
        let want = n.min(20);
        rows.truncate(want);
        while rows.len() < want {
            rows.push(format!("Background task #{}", rows.len() + 1));
        }
        return rows;
    }

    let has_agy_cue = tail_footer.iter().any(|ln| {
        ln.contains("? for shortcuts")
            || ln.contains("· /tasks")
            || ln.contains("· Orchestrator")
            || ln.contains("· Gemini")
    });
    if has_agy_cue {
        rows
    } else {
        Vec::new()
    }
}

/// The work Claude Code runs beside its turn, read off the bottom of its
/// screen while it works, one line each: "general-purpose: <what> · 6m 42s".
/// Its agent list sits under a "● main" line (the selected one has ●):
///   ● main
///   ◯ general-purpose  Probing Xvfb and screenshot too… 6m 42s · ↓ 144.5k tokens
/// A list line that does not split into kind and what is kept as it
/// stands. The footer pill ("· 2 shells · enter to view", in the last lines
/// other than the list) counts the background shells; those the list does
/// not name are added as "shell: background shell #N" (tabit's words).
/// Nothing is read above the bottom lines, so a reply that quotes such a
/// list does not count.
pub fn claude_bg_tasks_from_screen(screen: &str) -> Vec<String> {
    static HEAD_RE: OnceLock<Regex> = OnceLock::new();
    static BULLET_RE: OnceLock<Regex> = OnceLock::new();
    static ROW_RE: OnceLock<Regex> = OnceLock::new();
    static PILL_RE: OnceLock<Regex> = OnceLock::new();
    let head_re = HEAD_RE.get_or_init(|| Regex::new(r"^[●◯]\s+main$").unwrap());
    let bullet_re = BULLET_RE.get_or_init(|| Regex::new(r"^[●◯]\s+(\S.*)$").unwrap());
    let row_re = ROW_RE.get_or_init(|| {
        Regex::new(
            r"^[●◯]\s+(\S+)\s{2,}(.+?)(?:\s+(\d+h(?:\s\d+m)?(?:\s\d+s)?|\d+m(?:\s\d+s)?|\d+s))?(?:\s+·\s+[↓↑].*)?$",
        )
        .unwrap()
    });
    let pill_re = PILL_RE.get_or_init(|| Regex::new(r"(?:^|·)\s*(\d+)\s+shells?\s*(?:·|$)").unwrap());
    let lines: Vec<&str> = screen.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let tail = &lines[lines.len().saturating_sub(24)..];
    let mut out: Vec<String> = Vec::new();
    let mut shells = 0usize;
    // the list: "main" and the bullet lines right under it
    let mut list = tail.len()..tail.len();
    if let Some(h) = tail.iter().rposition(|l| head_re.is_match(l)) {
        let mut end = h + 1;
        for ln in &tail[h + 1..] {
            let Some(b) = bullet_re.captures(ln) else { break };
            end += 1;
            let Some(cap) = row_re.captures(ln) else {
                out.push(b[1].trim().to_string());
                continue;
            };
            let kind = &cap[1];
            if kind == "main" {
                continue;
            }
            if kind.eq_ignore_ascii_case("shell") || kind.eq_ignore_ascii_case("bash") {
                shells += 1;
            }
            let what = cap[2].trim();
            out.push(match cap.get(3) {
                Some(t) => format!("{kind}: {what} · {}", t.as_str()),
                None => format!("{kind}: {what}"),
            });
        }
        list = h..end;
    }
    let rest: Vec<&str> = tail
        .iter()
        .enumerate()
        .filter(|(i, _)| !list.contains(i))
        .map(|(_, l)| *l)
        .collect();
    let foot = &rest[rest.len().saturating_sub(4)..];
    let pill = foot.iter().rev().find_map(|l| pill_re.captures(l).and_then(|c| c[1].parse::<usize>().ok()));
    // capped first: a typed prompt line can look like "· 99999999 shells"
    for i in shells..pill.unwrap_or(0).min(20) {
        out.push(format!("shell: background shell #{}", i + 1));
    }
    out.truncate(20);
    out
}

/// Whether the reply of a turn that ended with work still running is
/// still unseen. Set on the way into "background" from a turn (working)
/// or from an unseen ready, only while the tab is not watched; never again
/// while it stays there, so a seen reply does not come back. A watched tab
/// has seen it. A sub-agent's question (blocked) keeps it, and coming back
/// from one does not set it. Any other state ends it (a new turn; the work
/// done, where ready takes over).
pub fn bg_unseen_step(prev_ui: Option<&str>, next_ui: &str, selected: bool, unseen: bool) -> bool {
    if selected {
        return false;
    }
    match next_ui {
        "background" if prev_ui != Some("background") => {
            unseen || matches!(prev_ui, Some("working" | "ready"))
        }
        "background" | "blocked" => unseen,
        _ => false,
    }
}

pub fn bottom_live_busy(text: &str, patterns: &PatternPack) -> bool {
    if text.trim().is_empty() {
        return false;
    }
    let lines = trimmed_lines(text);
    if lines.is_empty() {
        return false;
    }
    let bottom = lines[lines.len().saturating_sub(BUSY_BOTTOM_LINES)..].join("\n");
    let last = last_nonempty_line(text);
    if patterns.turn_done.is_match(&bottom) && !patterns.busy_quick.is_match(&bottom) {
        return false;
    }
    if prompt_at_end(last) && !patterns.busy_quick.is_match(&bottom) {
        return false;
    }
    patterns.working.is_match(&bottom)
}

pub fn hard_idle_prompt(text: &str, patterns: &PatternPack) -> bool {
    if text.trim().is_empty() {
        return false;
    }
    let lines = trimmed_lines(text);
    if lines.is_empty() {
        return false;
    }
    let bottom = lines[lines.len().saturating_sub(BUSY_BOTTOM_LINES)..].join("\n");
    let last = last_nonempty_line(text);
    if !prompt_at_end(last) {
        return false;
    }
    !patterns.working.is_match(&bottom)
}

pub fn bottom_blocked(text: &str, patterns: &PatternPack) -> bool {
    if text.is_empty() {
        return false;
    }
    let bottom = bottom_text(text, BUSY_BOTTOM_LINES);
    if patterns.blocked.is_match(&bottom) {
        return true;
    }
    if patterns.trust_confirm.is_match(&bottom) && patterns.trust_choice.is_match(&bottom) {
        return true;
    }
    plain_modal_dialog(&bottom)
}

#[derive(Debug, Clone)]
pub struct Evidence {
    pub hard_blocked: bool,
    pub hard_working: bool,
    pub hard_idle: bool,
    pub manifest_state: Option<String>,
    pub matched_rule: Option<String>,
    pub flags: DetectFlags,
}

pub fn gather_evidence(
    text: &str,
    osc_title: &str,
    manifest_state: Option<String>,
    matched_rule: Option<String>,
    flags: DetectFlags,
    patterns: &PatternPack,
    chrome_blocked: bool,
) -> Evidence {
    let live_busy = bottom_live_busy(text, patterns);
    let t_busy = title_busy(osc_title);

    let hard_working = manifest_state.as_deref() == Some("working")
        || flags.visible_working
        || live_busy
        || t_busy;
    let hard_blocked = manifest_state.as_deref() == Some("blocked")
        || flags.visible_blocker
        || (chrome_blocked && bottom_blocked(text, patterns));
    let mut hard_idle = hard_idle_prompt(text, patterns) && !hard_blocked;
    if patterns.turn_done.is_match(text) && !live_busy {
        let bottom = bottom_text(text, BUSY_BOTTOM_LINES);
        if patterns.turn_done.is_match(&bottom) && !live_busy {
            hard_idle = true;
        }
    }

    Evidence {
        hard_blocked,
        hard_working,
        hard_idle,
        manifest_state,
        matched_rule,
        flags,
    }
}

#[derive(Debug, Clone, Default)]
pub struct Episode {
    pub prev_raw: Option<String>,
    pub working_since: f64,
    pub last_pty: f64,
}

pub fn working_episode_active(ep: &Episode, now: f64) -> bool {
    if ep.prev_raw.as_deref() != Some("working") {
        return false;
    }
    if ep.working_since != 0.0 && (now - ep.working_since) < WORKING_MIN_HOLD_S {
        return true;
    }
    let pty_age = if ep.last_pty != 0.0 {
        now - ep.last_pty
    } else {
        1e9
    };
    pty_age < WORKING_EPISODE_HOLD_S
}

fn heuristic_idle_lines(text: &str) -> bool {
    let lines = trimmed_lines(text);
    if lines.is_empty() {
        return true;
    }
    let tail = lines[lines.len().saturating_sub(8)..].join("\n");
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| RegexBuilder::new(
        r"(?:^|\n)\s*[❯›]\s*$|(?:^|\n)\s*[❯›]\s+|(?:^|\n)Human:\s*$|(?:^|\n)>\s*$|(?:^|\n)\s*$",
    )
    .multi_line(true)
    .build()
    .unwrap());
    re.is_match(&tail)
}

pub fn heuristic_fallback(
    text: &str,
    argv: &[&str],
    patterns: &PatternPack,
    chrome_blocked: bool,
) -> String {
    if text.trim().is_empty() {
        return "unknown".to_string();
    }
    let lines = trimmed_lines(text);
    if lines.is_empty() {
        return "unknown".to_string();
    }
    let bottom = lines[lines.len().saturating_sub(16)..].join("\n");
    let last = last_nonempty_line(text);

    let is_blocked = chrome_blocked && patterns.blocked.is_match(&bottom);
    let is_working = patterns.working.is_match(&bottom);
    let turn_done = patterns.turn_done.is_match(&bottom);

    let s = last.trim_start();
    let prompt_idle = prompt_at_end(last)
        || s.starts_with('$') && s[1..].trim().is_empty()
        || s.starts_with('%') && s[1..].trim().is_empty()
        || s.starts_with('#') && s[1..].trim().is_empty();

    if is_blocked && patterns.blocked_strong.is_match(&bottom) {
        return "blocked".to_string();
    }
    if is_blocked && !is_working && !prompt_idle {
        return "blocked".to_string();
    }

    static A: OnceLock<Regex> = OnceLock::new();
    static B: OnceLock<Regex> = OnceLock::new();
    let action_or_esc = A.get_or_init(|| RegexBuilder::new(r"(?-u:\b)actioning(?-u:\b)|esc to interrupt")
        .case_insensitive(true)
        .dot_matches_new_line(true)
        .build()
        .unwrap());
    let action_esc_spinner = B.get_or_init(|| RegexBuilder::new(r"(?-u:\b)actioning(?-u:\b)|esc to interrupt|[⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏]")
        .case_insensitive(true)
        .dot_matches_new_line(true)
        .build()
        .unwrap());

    if turn_done && !action_or_esc.is_match(&bottom) {
        return "idle".to_string();
    }
    if prompt_idle && !action_esc_spinner.is_match(&bottom) {
        return "idle".to_string();
    }
    if is_working && !prompt_idle {
        return "working".to_string();
    }
    if is_working && prompt_idle {
        return "idle".to_string();
    }
    if heuristic_idle_lines(text) || prompt_idle {
        return "idle".to_string();
    }
    if !argv.is_empty() {
        let blob = argv.join(" ").to_ascii_lowercase();
        for name in [
            "claude", "codex", "grok", "cursor", "opencode", "gemini", "agy", "pi", "copilot",
        ] {
            if (name == "pi" && blob.contains("pi ")) || (name != "pi" && blob.contains(name)) {
                return "idle".to_string();
            }
        }
    }
    "unknown".to_string()
}

pub fn detect_raw(
    ev: &Evidence,
    ep: &Episode,
    now: f64,
    patterns: &PatternPack,
    argv: &[&str],
    text: &str,
    chrome_blocked: bool,
) -> String {
    if ev.hard_blocked {
        return "blocked".to_string();
    }
    if ev.hard_working {
        return "working".to_string();
    }
    if ev.hard_idle {
        return "idle".to_string();
    }
    if working_episode_active(ep, now) {
        return "working".to_string();
    }
    match ev.manifest_state.as_deref() {
        Some("working") => "working".to_string(),
        Some("blocked") => "blocked".to_string(),
        Some("idle") | Some("unknown") => "idle".to_string(),
        _ => heuristic_fallback(text, argv, patterns, chrome_blocked),
    }
}

pub fn apply_raw_to_episode(ep: &Episode, raw: &str, now: f64) -> Episode {
    let mut out = ep.clone();
    if raw == "working" && ep.prev_raw.as_deref() != Some("working") {
        out.working_since = now;
    }
    out.prev_raw = Some(raw.to_string());
    out
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Display {
    pub ui: Option<String>,
    pub had_busy_turn: bool,
    pub idle_since: f64,
}

pub fn note_tab_selected(disp: &Display) -> Display {
    let mut out = disp.clone();
    out.had_busy_turn = false;
    out
}

pub fn display_step(
    raw: &str,
    disp: &Display,
    selected: bool,
    now: f64,
    ready_stable_s: f64,
    dead: bool,
    prev_raw: Option<&str>,
) -> Display {
    if dead {
        return Display {
            ui: Some("exited".to_string()),
            had_busy_turn: false,
            idle_since: 0.0,
        };
    }

    let mut d = disp.clone();
    let prev_ui = d.ui.clone();

    if raw == "working" {
        d.had_busy_turn = true;
        d.idle_since = 0.0;
        d.ui = Some("working".to_string());
        return d;
    }
    if raw == "blocked" {
        d.had_busy_turn = true;
        d.idle_since = 0.0;
        d.ui = Some("blocked".to_string());
        return d;
    }
    if raw == "background" {
        d.had_busy_turn = true;
        d.idle_since = 0.0;
        d.ui = Some("background".to_string());
        return d;
    }

    if raw == "idle" {
        if prev_raw != Some("idle") {
            d.idle_since = now;
        }
        let idle_for = if d.idle_since != 0.0 {
            now - d.idle_since
        } else {
            0.0
        };
        let want_ready = d.had_busy_turn
            || matches!(
                prev_ui.as_deref(),
                Some("working" | "ready" | "blocked" | "background")
            );
        if selected {
            d.had_busy_turn = false;
            d.ui = Some("idle".to_string());
            return d;
        }
        if want_ready && idle_for >= ready_stable_s {
            d.ui = Some("ready".to_string());
            return d;
        }
        if prev_ui.as_deref() == Some("ready") {
            d.ui = Some("ready".to_string());
            return d;
        }
        if want_ready {
            d.ui = Some(match prev_ui.as_deref() {
                Some(p @ ("working" | "blocked" | "ready" | "background")) => p.to_string(),
                _ => "working".to_string(),
            });
            return d;
        }
        d.ui = Some("idle".to_string());
        return d;
    }

    if prev_ui.as_deref() == Some("ready") && !selected {
        d.ui = Some("ready".to_string());
        return d;
    }
    if raw == "unknown" {
        d.ui = Some(prev_ui.unwrap_or_else(|| "unknown".to_string()));
        d.idle_since = 0.0;
        return d;
    }
    d.ui = Some(raw.to_string());
    d.idle_since = 0.0;
    d
}

pub fn evaluate_screen(
    text: &str,
    osc_title: &str,
    argv: &[&str],
    ep: Option<Episode>,
    disp: Option<Display>,
    selected: bool,
    now: f64,
    patterns: &PatternPack,
    dead: bool,
) -> (String, String, Episode, Display) {
    let mut ep = ep.unwrap_or_default();
    let disp = disp.unwrap_or_default();
    if dead {
        let new_disp = display_step(
            "exited",
            &disp,
            selected,
            now,
            READY_STABLE_S,
            true,
            ep.prev_raw.as_deref(),
        );
        ep.prev_raw = Some("exited".to_string());
        let ui = new_disp.ui.clone().unwrap_or_else(|| "exited".to_string());
        return ("exited".to_string(), ui, ep, new_disp);
    }

    let ev = gather_evidence(
        text,
        osc_title,
        None,
        None,
        DetectFlags::default(),
        patterns,
        true,
    );
    let raw = detect_raw(&ev, &ep, now, patterns, argv, text, true);
    let prev_raw = ep.prev_raw.clone();
    let ep2 = apply_raw_to_episode(&ep, &raw, now);
    let disp2 = display_step(
        &raw,
        &disp,
        selected,
        now,
        READY_STABLE_S,
        false,
        prev_raw.as_deref(),
    );
    let ui = disp2.ui.clone().unwrap_or_else(|| "unknown".to_string());
    (raw, ui, ep2, disp2)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_detect::ManifestStore;
    use std::path::PathBuf;

    fn repo_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf()
    }

    #[test]
    fn golden_fixtures_match_python_agent_status() {
        let root = repo_root();
        let pack = PatternPack::load(&root.join("tabit_chrome.toml"));
        assert!(pack.working.is_match("Actioning… (5s · ↓ 1k)"));
        assert!(pack.blocked.is_match("Do you want to proceed?"));

        let fix_dir = root.join("tests/fixtures/agent_status");
        let mut tested = 0usize;
        for entry in fs::read_dir(&fix_dir).unwrap().flatten() {
            let p = entry.path();
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if !(name.ends_with(".txt") || name.ends_with(".meta")) {
                continue;
            }
            let content = fs::read_to_string(&p).unwrap();
            let mut osc = String::new();
            let mut expect_raw = None;
            let mut body = Vec::new();
            let mut in_body = false;
            for ln in content.lines() {
                if !in_body {
                    if ln.trim() == "# ---" {
                        in_body = true;
                        continue;
                    }
                    if let Some(rest) = ln.strip_prefix('#') {
                        if let Some((k, v)) = rest.split_once(':') {
                            match k.trim() {
                                "osc_title" => osc = v.trim().to_string(),
                                "expect_raw" => expect_raw = Some(v.trim().to_string()),
                                _ => {}
                            }
                        }
                    }
                    continue;
                }
                body.push(ln);
            }
            let Some(expected) = expect_raw else {
                continue;
            };
            let (raw, _ui, _ep, _disp) = evaluate_screen(
                &body.join("\n"),
                &osc,
                &["claude"],
                None,
                None,
                true,
                1000.0,
                &pack,
                false,
            );
            assert_eq!(raw, expected, "fixture mismatch: {name}");
            tested += 1;
        }
        assert!(tested >= 5, "expected >= 5 fixtures, got {tested}");
    }

    #[test]
    fn manifest_store_loads_all_toml_and_evaluates() {
        let root = repo_root();
        let store = ManifestStore::load(Some(&root.join("agent-detection")), None);
        assert!(store.resolve_agent("claude").is_some());
        assert!(store.resolve_agent("grok").is_some());
        assert!(store.manifest_ids().len() >= 10);

        let (state, _rule, _flags) = store.evaluate("❯ \n", "claude", "", "");
        assert_eq!(state.as_deref(), Some("idle"));
    }

    #[test]
    fn display_fsm_sticky_ready_and_select_clears() {
        let d0 = Display {
            ui: Some("idle".into()),
            ..Default::default()
        };
        let d1 = display_step("working", &d0, false, 100.0, READY_STABLE_S, false, Some("idle"));
        assert_eq!(d1.ui.as_deref(), Some("working"));
        assert!(d1.had_busy_turn);

        // First idle sample holds working briefly to prevent flicker.
        let d2 = display_step("idle", &d1, false, 100.2, READY_STABLE_S, false, Some("working"));
        assert_eq!(d2.ui.as_deref(), Some("working"));

        // After READY_STABLE_S, promotes to ready.
        let d3 = display_step("idle", &d2, false, 101.5, READY_STABLE_S, false, Some("idle"));
        assert_eq!(d3.ui.as_deref(), Some("ready"));

        // Selecting tab clears ready to idle.
        let d4 = note_tab_selected(&d3);
        let d5 = display_step("idle", &d4, true, 102.0, READY_STABLE_S, false, Some("idle"));
        assert_eq!(d5.ui.as_deref(), Some("idle"));
        assert!(!d5.had_busy_turn);
    }

    // Claude Code screens from Python tests/test_agent_hooks.py
    fn hook_foot(prompt: &str, mode: &str) -> String {
        let rule = "─".repeat(40);
        format!(
            "{rule}\n❯ {prompt}\n{rule}\n  ◆ Haiku 5.5 │ ░░░░░░░░░░ 0% 1M │ $0.00\n  w2\n  ⏵⏵ {mode} (shift+tab to cycle) · ← for agents\n"
        )
    }

    #[test]
    fn dialog_open_matches_python_screens() {
        let dialog = "● Bash(touch /tmp/t)\n  ⎿  Waiting…\n\n Bash command\n  touch /tmp/t\n Do you want to proceed?\n ❯ 1. Yes\n   2. Yes, and always allow access to /tmp from this project\n   3. No\n\n Esc to cancel · Tab to amend\n";
        let resume = " This conversation has been inactive for 1h 8m and is 269.2k tokens long.\n Resuming it will use about 5% of your 5-hour usage limit.\n\n ❯ 1. Resume\n   2. Start a new conversation  Claude can look this one up\n\n Enter to confirm · Esc to resume\n";
        let trust = "Accessing workspace:\n\n/home/eason\n\nQuick safety check: Is this a project you created or one you trust?\n\nSecurity guide\n\n> No, exit\n  Yes, I trust this folder\n\nEnter to confirm · Esc to cancel\n";
        let auto_mode = [
            "─".repeat(80).as_str(),
            "  Make auto mode your default permission mode?",
            "",
            "  Auto mode lets Claude handle permission prompts automatically. Claude checks",
            "  each tool call for risky actions and prompt injection before executing,",
            "  runs the ones it assesses as lower-risk, and blocks the rest.",
            "",
            "    Yes, set auto mode as my default permission mode",
            "  ❯ No, keep bypass permissions",
            "",
        ]
        .join("\n");
        let with_agents = " │ rm -rf $P/*\n\n Do you want to proceed?\n ❯ 1. Yes\n   2. No\n ↑ 1 more line\n tab to amend · ctrl+x ctrl+k twice to stop background agents · esc to cancel\n";
        for s in [dialog, resume, trust, auto_mode.as_str(), with_agents] {
            assert!(dialog_open(s), "{s}");
        }
        let quiet = format!("\n{}", hook_foot("Write an essay.", "bypass permissions on"));
        let accept = format!("\n{}", hook_foot("", "accept edits on"));
        let merge = format!(
            "● Two agents still run. Do you want to merge once they finish?\n\n{}",
            hook_foot("", "bypass permissions on")
        );
        for s in [quiet, accept, merge, String::new()] {
            assert!(!dialog_open(&s), "{s}");
        }
    }

    #[test]
    fn agy_bg_tasks_detected_from_screen_with_safety_guards() {
        let screen = "\
>
● [14:32:18] cd /home/chris/tabit-rust && cargo test ... running
● [14:32:13] claude -p --output-format stream-json running
● [12:31:13] gh release view v3.0.2-dev.1 running
? for shortcuts                    auto · Orchestrator · Gemini 4 Neon · high · 3 task(s) · /tasks
";
        let got = agy_bg_tasks_from_screen(screen);
        assert_eq!(got.len(), 3);
        assert_eq!(got[0], "[14:32:18] cd /home/chris/tabit-rust && cargo test ...");

        let partial = "\
>
● [14:32:18] long running task running
? for shortcuts    · 3 task(s) · /tasks
";
        let got_partial = agy_bg_tasks_from_screen(partial);
        assert_eq!(
            got_partial,
            vec![
                "[14:32:18] long running task".to_string(),
                "Background task #2".to_string(),
                "Background task #3".to_string(),
            ]
        );

        let zero = "\
>
● [14:32:18] stale scrolled log running
? for shortcuts    · 0 task(s) · /tasks
";
        assert!(agy_bg_tasks_from_screen(zero).is_empty());

        let idle_no_bg = "\
>
? for shortcuts    auto · Orchestrator · Gemini 4 Neon · high
";
        assert!(agy_bg_tasks_from_screen(idle_no_bg).is_empty());

        let false_positive_log = "\
$ cat build.log
● [14:32:18] cargo build running
>
";
        assert!(agy_bg_tasks_from_screen(false_positive_log).is_empty());
    }

    #[test]
    fn claude_bg_list_read_off_the_working_screen() {
        let rule = "─".repeat(40);
        // a real tab: two sub-agents under "● main", below the prompt box
        let screen = format!(
            "✻ Cogitating… (6m 50s · ↓ 12.1k tokens · esc to interrupt)\n\n{rule}\n❯ \n{rule}\n  ⏵⏵ bypass permissions on (shift+tab to cycle)\n\n  ● main\n  ◯ general-purpose  Probing Xvfb and screenshot too… 6m 42s · ↓ 144.5k tokens\n  ◯ general-purpose  Editing note.rs struct and help… 6m 27s · ↓ 128.8k tokens\n"
        );
        assert_eq!(
            claude_bg_tasks_from_screen(&screen),
            [
                "general-purpose: Probing Xvfb and screenshot too… · 6m 42s",
                "general-purpose: Editing note.rs struct and help… · 6m 27s",
            ]
        );
        // a sub-agent selected: main has the open circle and is not a task
        let picked = "  ◯ main\n  ● opus-reviewer  Reading the diff 42s · ↓ 1.2k tokens\n  ◯ Explore  Find callers 1h 3m\n";
        assert_eq!(
            claude_bg_tasks_from_screen(picked),
            ["opus-reviewer: Reading the diff · 42s", "Explore: Find callers · 1h 3m"]
        );
        // the shells pill: shells the list does not name
        let pill = format!("{rule}\n❯ \n{rule}\n  ⏵⏵ bypass · 2 shells · enter to view");
        assert_eq!(
            claude_bg_tasks_from_screen(&pill),
            ["shell: background shell #1", "shell: background shell #2"]
        );
        let both = format!("  ● main\n  ◯ general-purpose  Probing Xvfb 1m 2s · ↓ 3k tokens\n{rule}\n❯ \n{rule}\n  ⏵⏵ bypass · 1 shell · ↓ to manage");
        assert_eq!(
            claude_bg_tasks_from_screen(&both),
            ["general-purpose: Probing Xvfb · 1m 2s", "shell: background shell #1"]
        );
        // the pill above a longer list still counts; a line that does not
        // split stays as it is and the rows after it still count
        let long = format!(
            "{rule}\n❯ \n{rule}\n  ⏵⏵ bypass permissions on · 2 shells · ↓ to manage\n\n  ● main\n  ◯ general-purpose  One 1m · ↓ 1k tokens\n  ◯ general-purpose  Two 2m · ↓ 2k tokens\n  ◯ npm run dev\n  ◯ general-purpose  Four 4s · ↓ 4k tokens\n"
        );
        assert_eq!(
            claude_bg_tasks_from_screen(&long),
            [
                "general-purpose: One · 1m",
                "general-purpose: Two · 2m",
                "npm run dev",
                "general-purpose: Four · 4s",
                "shell: background shell #1",
                "shell: background shell #2",
            ]
        );
        // a reply's own ● bullets, no "main" line, or the list far above: nothing
        let reply = "● main\n\nSome reply text\n● general-purpose  done 3s\n❯ ";
        assert!(claude_bg_tasks_from_screen(reply).is_empty());
        assert!(claude_bg_tasks_from_screen("● I ran the general-purpose  agent 3s ago\n❯ ").is_empty());
        let far = format!("  ● main\n  ◯ general-purpose  Old 6m 42s\n{}", "line\n".repeat(30));
        assert!(claude_bg_tasks_from_screen(&far).is_empty());
        // "2 shells" in a reply line is not the pill
        assert!(claude_bg_tasks_from_screen("I started 2 shells for you\nmore\nlines\nhere\n❯ ").is_empty());
    }

    #[test]
    fn unseen_reply_beside_background_work() {
        // a turn ends with work running, nobody watching: unseen
        assert!(bg_unseen_step(Some("working"), "background", false, false));
        // watched at the end, or later: seen
        assert!(!bg_unseen_step(Some("working"), "background", true, false));
        assert!(!bg_unseen_step(Some("background"), "background", true, true));
        // staying in background keeps it, and never sets it again once seen
        assert!(bg_unseen_step(Some("background"), "background", false, true));
        assert!(!bg_unseen_step(Some("background"), "background", false, false));
        // an unseen ready that goes back to background keeps its ✓
        assert!(bg_unseen_step(Some("ready"), "background", false, false));
        // a restart or a seen idle tab: nothing to see
        for prev in [None, Some("idle"), Some("unknown")] {
            assert!(!bg_unseen_step(prev, "background", false, false), "{prev:?}");
        }
        // a sub-agent asks and is answered: kept, not set
        assert!(bg_unseen_step(Some("background"), "blocked", false, true));
        assert!(bg_unseen_step(Some("blocked"), "background", false, true));
        assert!(!bg_unseen_step(Some("blocked"), "background", false, false));
        // a new turn, the work done, the tab gone: ended
        for next in ["working", "ready", "idle", "exited", "asleep"] {
            assert!(!bg_unseen_step(Some("background"), next, false, true), "{next}");
        }
    }
}
