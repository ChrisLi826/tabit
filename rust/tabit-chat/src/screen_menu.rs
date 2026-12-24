//! Menus read from a tab's screen (permission, trust, question forms), and
//! the keys that answer them. A port of `screen_prompt`, `_menu_card`,
//! `_agy_menu`, `_agy_plain_menu`, `_block_left`, `screen_dialog_open`,
//! `grok_draft` and `Chat._screen_keys` from tabit_chat.py.
//!
//! Python's `str.strip()` and `len()` work on code points, so every cut and
//! every indent count here works on chars, not bytes.

use regex::Regex;
use tabit_core::agent_status::is_box_top;
use serde_json::{json, Map, Value};

/// A static regex, built once.
macro_rules! re {
    ($p:expr) => {{
        static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
        RE.get_or_init(|| Regex::new($p).unwrap())
    }};
}

/// Seconds between looks at a mirrored tab.
pub const MIRROR_EVERY: u32 = 2;
/// The lines of a waiting tab's screen tabit hands over.
pub const SCREEN_ROWS: usize = 40;
/// A menu gone with this little left on Claude's countdown: time ran out
/// (two looks apart, and a look takes a moment).
pub const BLOCK_NEAR: u32 = 2 * MIRROR_EVERY + 1;

/// A menu a tab waits on, as `screen_prompt` gives it.
#[derive(Debug, Clone, PartialEq)]
pub struct Menu {
    pub id: String,
    pub question: String,
    pub detail: String,
    pub options: Vec<String>,
    pub numbers: Vec<Option<u32>>,
    pub selected: usize,
    /// Antigravity's question form: its Esc skips the question.
    pub esc_skips: bool,
}

impl Menu {
    /// The dict Python gives: "esc_skips" is there only when it is true.
    pub fn to_json(&self) -> Value {
        let mut v = json!({
            "id": self.id,
            "question": self.question,
            "detail": self.detail,
            "options": self.options,
            "numbers": self.numbers,
            "selected": self.selected,
        });
        if self.esc_skips {
            v["esc_skips"] = Value::Bool(true);
        }
        v
    }
}

/// What Python's `str.isspace()` takes as space.
fn is_py_space(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

fn strip(s: &str) -> &str {
    s.trim_matches(is_py_space)
}

fn lstrip(s: &str) -> &str {
    s.trim_start_matches(is_py_space)
}

fn rstrip(s: &str) -> &str {
    s.trim_end_matches(is_py_space)
}

/// The first `n` chars, as Python's `s[:n]`.
fn cut(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// `len(s) - len(s.lstrip())`, in chars.
fn indent(s: &str) -> usize {
    s.chars().count() - lstrip(s).chars().count()
}

/// `textwrap.dedent` for lines that are none of them blank: the longest
/// leading run of spaces and tabs they all share goes.
fn dedent(lines: &[String]) -> String {
    let mut margin: Option<&str> = None;
    for l in lines {
        let ind = &l[..l.len() - l.trim_start_matches([' ', '\t']).len()];
        margin = Some(match margin {
            None => ind,
            Some(m) => {
                let same = m
                    .bytes()
                    .zip(ind.bytes())
                    .take_while(|(a, b)| a == b)
                    .count();
                &m[..same]
            }
        });
    }
    let m = margin.map_or(0, str::len);
    lines.iter().map(|l| &l[m..]).collect::<Vec<_>>().join("\n")
}

/// A small stable hash for the menu's id (FNV-1a, 64 bit). Python uses md5,
/// so the ids differ from Python's; they only need to stay the same for the
/// same menu.
fn stable_hash(s: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")[..10].to_string()
}

/// Seconds left on Claude Code's countdown under a question ("will
/// automatically block this request in 0:07"), or None when it has none.
pub fn block_left(detail: &str) -> Option<u32> {
    let c = re!(r"(?i)block\s+this\s+request\s+in\s+(\d+):(\d\d)").captures(detail)?;
    // checked: the detail is the tab's text, and a huge number must not panic
    c[1].parse::<u32>()
        .ok()?
        .checked_mul(60)?
        .checked_add(c[2].parse().ok()?)
}

/// The menu a tab waits on, read from its screen, or None. A menu is two
/// rows or more, the chosen one marked with ❯ (Claude) or › (Codex) and the
/// others indented two more spaces; a row too long for the screen goes on,
/// indented more. A numbered one (a permission question) or one that says
/// "Enter to confirm" (the trust question) counts, so the box where one types
/// does not. cli "agy": Antigravity's menu, see `agy_menu`.
pub fn screen_prompt(lines: &[String], cli: &str) -> Option<Menu> {
    let rows = lines;
    if cli == "agy" {
        return agy_menu(rows);
    }
    let mark = re!(r"^\s*[❯›>]\s+\S");
    let num_mark = re!(r"^\s*[❯›]\s+\d+\.\s");
    let marked: Vec<usize> = (0..rows.len())
        .rev()
        .filter(|&i| mark.is_match(&rows[i]))
        .collect();
    // Codex marks its box with › too: a numbered row is the menu (❯ or ›;
    // agy uses > 1., handled in agy_menu). An unnumbered Claude confirm
    // menu ("Enter to confirm", e.g. trust) may use ❯, › or >.
    let sel = marked
        .iter()
        .copied()
        .find(|&i| num_mark.is_match(&rows[i]))
        .or_else(|| {
            marked.iter().copied().find(|&i| {
                rows[i].contains('❯')
                    || (cli == "claude" && !re!(r"^\s*>\s+\d+\.\s").is_match(&rows[i]))
            })
        })?;
    let ind = indent(&rows[sel]);
    // a numbered menu has only numbered rows: a hint under it is not one more choice
    let num = if num_mark.is_match(&rows[sel]) {
        r"\d+\.\s+"
    } else {
        ""
    };
    let other = Regex::new(&format!(r"^ {{{}}}{}\S", ind + 2, num)).unwrap();
    let more = Regex::new(&format!(r"^ {{{},}}\S", ind + 3)).unwrap(); // the rest of a long row
    let (mut top, mut bot) = (sel, sel);
    let mut j = top as isize - 1;
    while j >= 0 {
        // up, over a long row's rest too, when a choice heads it
        let mut k = j;
        while k >= 0 && more.is_match(&rows[k as usize]) && !other.is_match(&rows[k as usize]) {
            k -= 1;
        }
        if k < 0 || !other.is_match(&rows[k as usize]) {
            break;
        }
        top = k as usize;
        j = k - 1;
    }
    while bot + 1 < rows.len() && (other.is_match(&rows[bot + 1]) || more.is_match(&rows[bot + 1]))
    {
        bot += 1;
    }
    let (lead, mark_off) = (re!(r"^\s*[❯›>]\s"), re!(r"^\s*[❯›>]?\s*"));
    let mut picks: Vec<String> = Vec::new();
    let mut chosen = 0;
    for (at, r) in rows.iter().enumerate().take(bot + 1).skip(top) {
        if !picks.is_empty() && !other.is_match(r) && !lead.is_match(r) && more.is_match(r) {
            let last = picks.last_mut().unwrap();
            last.push(' ');
            last.push_str(strip(r));
        } else {
            picks.push(rstrip(&mark_off.replace(r, "")).to_string());
        }
        if at == sel {
            chosen = picks.len() - 1; // which choice, not which row: long rows take two
        }
    }
    let num_row = re!(r"^(\d+)\.\s+(.*)");
    let mut numbers = Vec::new();
    for p in picks.iter_mut() {
        let got = num_row
            .captures(p)
            .and_then(|c| Some((c[1].parse::<u32>().ok()?, c[2].to_string())));
        numbers.push(got.as_ref().map(|g| g.0));
        *p = cut(got.as_ref().map_or(p.as_str(), |g| g.1.as_str()), 200);
    }
    let tail = rows[(bot + 1).min(rows.len())..(bot + 7).min(rows.len())].join(" ");
    let below_blank = rows[(bot + 1).min(rows.len())..]
        .iter()
        .all(|r| strip(r).is_empty());
    let window = top.saturating_sub(16)..top;
    let rule = window.clone().any(|i| rows[i].contains(&"─".repeat(10)));
    let footerless_modal = rule
        && rows[sel].contains('❯')
        && below_blank
        && window
            .into_iter()
            .any(|i| !rows[i].contains('─') && strip(&rows[i]).ends_with('?'));
    let numbered = numbers.iter().all(Option::is_some);
    if picks.len() < 2
        || !(numbered
            || tail.to_ascii_lowercase().contains("enter to confirm")
            || footerless_modal)
    {
        return None;
    }
    if picks
        .iter()
        .any(|p| re!(r"^(?:\[[ xX✓✔]\]|[☐☑])\s").is_match(p))
    {
        return None;
    }
    Some(menu_card(rows, top, picks, numbers, chosen))
}

/// A menu found on the screen at row `top`, as `screen_prompt` gives it.
fn menu_card(
    rows: &[String],
    top: usize,
    picks: Vec<String>,
    numbers: Vec<Option<u32>>,
    chosen: usize,
) -> Menu {
    // the whole prompt above it, up to the box line: a long command is what
    // the person says yes to, so all of it goes on the card
    let mut above: Vec<String> = Vec::new();
    let mut i = top as isize - 1;
    // Codex: the talk above starts with •
    while i >= 0 && !rows[i as usize].contains('─') && !rows[i as usize].starts_with('•') {
        let r = &rows[i as usize];
        if !strip(r).is_empty() {
            above.push(rstrip(r).to_string());
        }
        i -= 1;
    }
    above.reverse();
    let mut detail = cut(&dedent(&above), 6000);
    if i < 0 && rows.len() >= SCREEN_ROWS {
        // it starts above what tabit gave
        detail = format!("… (the top is cut: open the tab to see all of it)\n{detail}");
    }
    let ask = re!(
        r"(?i)^\s*(Do you want|Would you like|Do you trust|Quick safety check:|\W*Update available)"
    );
    let mut asks: Vec<&str> = above
        .iter()
        .filter(|a| ask.is_match(a))
        .map(|a| strip(a))
        .collect();
    if asks.is_empty() {
        asks = above
            .iter()
            .map(|a| strip(a))
            .filter(|a| a.ends_with('?'))
            .collect();
    }
    let question = match (asks.last(), above.last()) {
        (Some(a), _) => a,
        (None, Some(a)) => strip(a),
        (None, None) => "The tab asks you to choose",
    };
    // Claude counts down under the question ("... block this request in
    // 0:07"): the same question must keep its id while the clock runs
    let key =
        stable_hash(&(re!(r"\d+:\d\d").replace_all(&detail, "#").into_owned() + &picks.join("|")));
    Menu {
        id: format!("scr-{key}"),
        question: cut(question, 200),
        detail,
        options: picks,
        numbers,
        selected: chosen,
        esc_skips: false,
    }
}

/// Antigravity's permission menu (agy 1.5): numbered rows, the chosen one
/// marked with >, the others indented two spaces. A row too long for the
/// screen goes on at the left edge; the menu ends at its "↑/↓ Navigate"
/// line. Its box, where one types, is marked with > too, but has no number.
/// The trust question has no numbers: see `agy_plain_menu`.
fn agy_menu(rows: &[String]) -> Option<Menu> {
    let opt = re!(r"^\s*(>\s+)?(\d+)\.\s+\S");
    let Some(sel) = (0..rows.len())
        .rev()
        .find(|&i| re!(r"^\s*>\s+\d+\.\s+\S").is_match(&rows[i]))
    else {
        return agy_plain_menu(rows);
    };
    let first = re!(r"^\s*(>\s+)?1\.\s");
    let mut top = sel;
    while top > 0 && !first.is_match(&rows[top]) {
        top -= 1;
    }
    if !opt.is_match(&rows[top]) {
        return None;
    }
    let mut picks: Vec<String> = Vec::new();
    let mut numbers: Vec<Option<u32>> = Vec::new();
    let mut chosen = 0;
    let num_off = re!(r"^\s*(>\s+)?\d+\.\s+");
    let mut hint = None;
    for at in top..rows.len() {
        let r = &rows[at];
        if r.contains("↑/↓") {
            hint = Some(at);
            break;
        }
        if strip(r).is_empty() {
            // the ask_question form leaves a blank row above its hint line;
            // any other gap: a list in a reply, not a menu
            if rows[at..]
                .iter()
                .find(|x| !strip(x).is_empty())
                .is_some_and(|x| x.contains("↑/↓"))
            {
                continue;
            }
            return None;
        }
        if let Some(c) = opt.captures(r) {
            numbers.push(c[2].parse().ok());
            picks.push(rstrip(&num_off.replace(r, "")).to_string());
            if at == sel {
                chosen = picks.len() - 1;
            }
        } else if let Some(last) = picks.last_mut() {
            last.push(' ');
            last.push_str(strip(r));
        }
    }
    let at = hint?; // no hint line under it: not a menu
    let form = rows[at].to_ascii_lowercase().contains("enter select");
    if form {
        // the ask_question form (agy 1.5): "Question 1/2: ..." above it, picked
        // with the arrows and Enter; Write-in needs typing, so it stays in the tab
        if picks
            .last()
            .is_some_and(|p| p.eq_ignore_ascii_case("Write-in..."))
        {
            picks.pop();
            numbers.pop();
        }
        numbers = vec![None; picks.len()];
    }
    if picks.len() < 2 {
        return None;
    }
    let picks = picks.iter().map(|p| cut(p, 200)).collect();
    let mut card = menu_card(rows, top, picks, numbers, chosen);
    if form {
        let words = card
            .detail
            .split(is_py_space)
            .filter(|w| !w.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let asked = cut(&re!(r"(?i)^Question \d+/\d+:\s*").replace(&words, ""), 200);
        if !asked.is_empty() {
            card.question = asked;
        }
        card.esc_skips = true; // its hint says "esc Skip"
    }
    Some(card)
}

/// Antigravity's menu without numbers (the trust question): the chosen row
/// marked with >, the others indented two more spaces, then a blank line or
/// two and the "↑/↓ Navigate" line. Picked with the arrows and Enter.
fn agy_plain_menu(rows: &[String]) -> Option<Menu> {
    let hint = (0..rows.len()).rev().find(|&i| rows[i].contains("↑/↓"))? as isize;
    let mut bot = hint - 1;
    while bot >= 0 && hint - bot <= 3 && strip(&rows[bot as usize]).is_empty() {
        bot -= 1;
    }
    if bot < 0 || strip(&rows[bot as usize]).is_empty() {
        return None;
    }
    let bot = bot as usize;
    let mut top = bot;
    while top > 0 && !strip(&rows[top - 1]).is_empty() {
        top -= 1;
    }
    let block = &rows[top..=bot];
    let marked: Vec<usize> = (0..block.len())
        .filter(|&i| re!(r"^\s*>\s+\S").is_match(&block[i]))
        .collect();
    if block.len() < 2 || marked.len() != 1 {
        return None;
    }
    let other = Regex::new(&format!(r"^ {{{}}}\S", indent(&block[marked[0]]) + 2)).unwrap();
    if !block
        .iter()
        .enumerate()
        .all(|(i, r)| marked.contains(&i) || other.is_match(r))
    {
        return None;
    }
    let picks: Vec<String> = block
        .iter()
        .map(|r| cut(rstrip(&re!(r"^\s*>?\s*").replace(r, "")), 200))
        .collect();
    let numbers = vec![None; picks.len()];
    Some(menu_card(rows, top, picks, numbers, marked[0]))
}

/// True when a Claude tab shows one of its own screens (/usage, /status,
/// a settings tab): its message box (a line of ─, then ❯) is hidden then.
/// The screens end in different lines, so the box is what counts.
pub fn screen_dialog_open(lines: &[String]) -> bool {
    let end = &lines[lines.len().saturating_sub(40)..]; // all the tab gives: a long draft pushes the box up
    if !end.iter().any(|l| !strip(l).is_empty()) {
        return false;
    }
    !(0..end.len()).any(|i| is_box_top(end, i))
}

/// True when the box of a Grok tab (its screen's last lines) has text in
/// it: a Ctrl+C would then clear that, not stop the turn. The box is the
/// last line that starts with ❯, just above Grok's own status line.
pub fn grok_draft(lines: &[String]) -> bool {
    let full: Vec<&String> = lines.iter().filter(|l| !strip(l).is_empty()).collect();
    let end = &full[full.len().saturating_sub(4)..];
    end.iter()
        .rev()
        .find(|l| lstrip(l).starts_with('❯'))
        .is_some_and(|b| {
            let mut rest = lstrip(b).chars();
            rest.next();
            !strip(rest.as_str()).is_empty()
        })
}

/// What Claude guesses one types next, read from its screen with colours
/// (tmux capture-pane -e), or "" (Python's screen_suggestion). After a
/// reply Claude shows it in the box where one types, faint (SGR 2), between
/// two lines of ─. Text one typed is not faint, so a box with any of it has
/// no guess; nor has the 'Try "..."' hint of a new session. Read only.
pub fn screen_suggestion(ansi: &str) -> String {
    let sgr = re!(r"\x1b\[[0-9;]*m");
    let lines: Vec<&str> = ansi.split('\n').collect();
    let plain: Vec<String> = lines.iter().map(|l| sgr.replace_all(l, "").into_owned()).collect();
    let Some(at) = (1..plain.len())
        .rev()
        .find(|&i| plain[i].starts_with("❯\u{a0}") && (plain[i - 1].contains("──") || is_box_top(&plain, i - 1)))
    else {
        return String::new();
    };
    let (mut dim, mut inv) = (false, false);
    let mut parts: Vec<String> = Vec::new();
    let mut closed = false;
    for (n, line) in lines[at..].iter().take(8).enumerate() {
        if n > 0 && plain[at + n].contains("──") {
            closed = true;
            break;
        }
        let mut skip = if n == 0 { 2 } else { 0 }; // the ❯ and its space
        let mut got = String::new();
        let mut text_ok = |tok: &str, dim: bool, inv: bool, got: &mut String| -> bool {
            for ch in tok.chars() {
                if skip > 0 {
                    skip -= 1;
                } else if ch.is_whitespace() {
                    got.push(' ');
                } else if dim || inv {
                    got.push(ch);
                } else {
                    return false; // typed: no guess
                }
            }
            true
        };
        let mut last = 0;
        for m in sgr.find_iter(line) {
            if !text_ok(&line[last..m.start()], dim, inv, &mut got) {
                return String::new();
            }
            let tok = m.as_str();
            let ps: Vec<u32> = tok[2..tok.len() - 1].split(';').map(|p| p.parse().unwrap_or(0)).collect();
            let mut i = 0;
            while i < ps.len() {
                match ps[i] {
                    // a colour: its numbers are not attributes
                    38 | 48 | 58 => {
                        i += if ps.get(i + 1) == Some(&5) { 3 } else { 5 };
                        continue;
                    }
                    0 => (dim, inv) = (false, false),
                    2 => dim = true,
                    22 => dim = false,
                    7 => inv = true, // Claude's own cursor
                    27 => inv = false,
                    _ => {}
                }
                i += 1;
            }
            last = m.end();
        }
        if !text_ok(&line[last..], dim, inv, &mut got) {
            return String::new();
        }
        let got = got.trim();
        if !got.is_empty() {
            parts.push(got.to_string());
        }
    }
    if !closed {
        return String::new(); // no line under it: not the box
    }
    let mut text = String::new();
    for p in parts {
        // a long guess goes on in the next line
        let word = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric());
        if word(text.chars().last()) && word(p.chars().next()) {
            text.push(' ');
        }
        text.push_str(&p);
    }
    if re!(r#"(?i)^Try ".*"$"#).is_match(&text) {
        return String::new();
    }
    text.chars().take(1000).collect()
}

/// The keys for a menu on the screen: its number, or the arrows and Enter.
/// A skip picks a numbered No, or Esc when a numbered menu has no No; a menu
/// without numbers (the trust question, whose No and Esc both end Claude)
/// gets no key: the tab answers it. Antigravity's question form: its Esc skips.
/// `question` is the card's question, the key into `answers`.
pub fn screen_keys(
    menu: &Menu,
    question: &str,
    allow: bool,
    answers: Option<&Map<String, Value>>,
) -> Result<Vec<String>, String> {
    if !allow {
        let no = menu
            .options
            .iter()
            .position(|o| re!(r"(?i)^No\b").is_match(o));
        if let Some(num) = no.and_then(|i| menu.numbers.get(i).copied().flatten()) {
            if num < 10 {
                return Ok(vec![num.to_string()]);
            }
        }
        let esc = menu.esc_skips
            || (!menu.numbers.is_empty() && menu.numbers.iter().all(Option::is_some));
        return Ok(if esc {
            vec!["esc".to_string()]
        } else {
            Vec::new()
        });
    }
    let label = answers
        .and_then(|a| a.get(question))
        .and_then(Value::as_str);
    let Some(i) = label.and_then(|l| menu.options.iter().position(|o| o == l)) else {
        return Err("pick one of the options".to_string());
    };
    if let Some(num) = menu.numbers.get(i).copied().flatten() {
        if num < 10 {
            return Ok(vec![num.to_string()]);
        }
    }
    let step = i as isize - menu.selected as isize;
    let mut keys = vec![if step > 0 { "down" } else { "up" }.to_string(); step.unsigned_abs()];
    keys.push("enter".to_string());
    Ok(keys)
}

/// How much of a transcript's end is read for its open question: Python's
/// MIRROR_TAIL.
pub const ASK_TAIL: u64 = 1 << 20;

/// Claude's own AskUserQuestion, read from its transcript.
#[derive(Debug, Clone, PartialEq)]
pub struct TranscriptAsk {
    /// The tool_use id; the card's rid is "tab-" + id.
    pub id: String,
    /// The questions, as Claude wrote them (may be any JSON).
    pub questions: Value,
}

/// The AskUserQuestion at the end of a Claude transcript that has no answer
/// yet, or None (Python's `_unanswered_ask`). Only the last ASK_TAIL bytes
/// are read. A message typed since, or a tool result for it, closes it.
pub fn unanswered_ask(path: &std::path::Path) -> Option<TranscriptAsk> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let size = f.metadata().ok()?.len();
    let start = size.saturating_sub(ASK_TAIL);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut data = Vec::new();
    f.read_to_end(&mut data).ok()?;
    let mut lines: Vec<&[u8]> = data.split(|&b| b == b'\n').collect();
    if start > 0 && !lines.is_empty() {
        lines.remove(0); // the first line is cut in half
    }
    let mut found: Option<(Value, Value)> = None; // (id, questions)
    let mut found_msg_id: Option<String> = None;
    let mut answered: Vec<Value> = Vec::new();
    for line in lines {
        let Ok(raw) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        let Some(obj) = raw.as_object() else {
            continue;
        };
        if obj.get("isSidechain").is_some_and(truthy) {
            continue;
        }
        let msg = obj.get("message").filter(|m| m.is_object());
        let content = msg.and_then(|m| m.get("content"));
        let kind = obj.get("type").and_then(Value::as_str).unwrap_or("");
        if kind == "user" {
            match content {
                Some(Value::String(s)) if !s.trim().is_empty() => {
                    found = None;
                    found_msg_id = None;
                }
                Some(Value::Array(blocks)) => {
                    let mut has_result = false;
                    for b in blocks {
                        if b.get("type").and_then(Value::as_str) == Some("tool_result") {
                            answered.push(b.get("tool_use_id").cloned().unwrap_or(Value::Null));
                            has_result = true;
                        }
                    }
                    if !has_result && blocks.iter().any(|b| b.get("type").and_then(Value::as_str) == Some("text")) {
                        found = None;
                        found_msg_id = None;
                    }
                }
                _ => {}
            }
            continue;
        }
        let Some(Value::Array(blocks)) = content else {
            continue;
        };
        let msg_id = msg
            .and_then(|m| m.get("id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if kind == "assistant" && found.is_some() && msg_id.is_some() && found_msg_id.is_some() && msg_id != found_msg_id {
            found = None;
            found_msg_id = None;
        }
        for b in blocks {
            match b.get("type").and_then(Value::as_str) {
                Some("tool_use") if b.get("name").and_then(Value::as_str) == Some("AskUserQuestion") => {
                    let id = b.get("id").cloned().unwrap_or(Value::Null);
                    let qs = b.get("input").and_then(|i| i.get("questions")).cloned().unwrap_or(Value::Null);
                    found = Some((id, qs));
                    found_msg_id = msg_id.clone();
                }
                Some("tool_result") => answered.push(b.get("tool_use_id").cloned().unwrap_or(Value::Null)),
                _ => {}
            }
        }
    }
    let (id, questions) = found?;
    if answered.contains(&id) {
        return None;
    }
    let id = match id {
        Value::String(s) => s,
        Value::Null => String::new(),
        v => v.to_string(),
    };
    Some(TranscriptAsk { id, questions })
}

/// Python's truth test, for the JSON values a transcript has.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// A question a card can answer (Python's `_card_question`): 1 to 4
/// questions, each with 1 to 4 options that have a label. Single- and
/// multi-select both count; other kinds are answered in the tab.
pub fn card_question(found: &TranscriptAsk) -> bool {
    let Some(qs) = found.questions.as_array() else {
        return false;
    };
    (1..=4).contains(&qs.len())
        && qs.iter().all(|q| {
            q.get("question").is_some_and(Value::is_string)
                && q.get("options").and_then(Value::as_array).is_some_and(|os| {
                    (1..=4).contains(&os.len()) && os.iter().all(|o| o.get("label").is_some_and(Value::is_string))
                })
        })
}

/// The open question a card can answer, or None (Python's `open_question`).
pub fn open_question(path: &std::path::Path) -> Option<TranscriptAsk> {
    unanswered_ask(path).filter(card_question)
}

/// The keys that answer Claude's AskUserQuestion form in its tab (Python's
/// transcript branch of `Chat._answer_tab`): a skip is Esc; a number picks
/// an option, or toggles one in a multi-select question, where Right then
/// moves on; with previews a number only moves there and Enter picks it. A
/// form with a review tab (more than one question, or any multi-select)
/// gets a last "1" that submits. Every answer is checked before any key.
pub fn transcript_keys(
    questions: &Value,
    allow: bool,
    answers: Option<&Map<String, Value>>,
) -> Result<Vec<String>, String> {
    if !allow {
        return Ok(vec!["esc".to_string()]);
    }
    let qs = questions.as_array().map(Vec::as_slice).unwrap_or(&[]);
    let mut keys = Vec::new();
    let mut any_multi = false;
    for q in qs {
        let text = q.get("question").and_then(Value::as_str).unwrap_or("");
        let options = q.get("options").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
        let labels: Vec<&str> = options.iter().map(|o| o.get("label").and_then(Value::as_str).unwrap_or("")).collect();
        let picked = answers.and_then(|a| a.get(text));
        if q.get("multiSelect").is_some_and(truthy) {
            any_multi = true;
            let list: Vec<&Value> = match picked {
                Some(Value::String(_)) => vec![picked.unwrap()],
                Some(Value::Array(a)) => a.iter().collect(),
                _ => Vec::new(),
            };
            let names: Vec<&str> = list.iter().filter_map(|v| v.as_str()).collect();
            if list.is_empty() || names.len() != list.len() || !names.iter().all(|n| labels.contains(n)) {
                return Err(format!("pick one or more options for: {text}"));
            }
            let mut done: Vec<&str> = Vec::new();
            for n in names {
                if !done.contains(&n) {
                    done.push(n);
                    keys.push((labels.iter().position(|l| *l == n).unwrap() + 1).to_string());
                }
            }
            keys.push("right".to_string()); // on to the next question, or the Submit tab
        } else {
            let label = picked.and_then(Value::as_str);
            let Some(i) = label.and_then(|l| labels.iter().position(|x| *x == l)) else {
                return Err(format!("pick one of the options for: {text}"));
            };
            keys.push((i + 1).to_string());
            if options.iter().any(|o| o.get("preview").is_some_and(truthy)) {
                keys.push("enter".to_string()); // with previews a number only moves there
            }
        }
    }
    if qs.len() > 1 || any_multi {
        keys.push("1".to_string());
    }
    Ok(keys)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(rows: &[&str]) -> Vec<String> {
        rows.iter().map(|r| r.to_string()).collect()
    }

    fn answer(menu: &Menu, label: &str) -> Vec<String> {
        let mut a = Map::new();
        a.insert(menu.question.clone(), Value::from(label));
        screen_keys(menu, &menu.question, true, Some(&a)).unwrap()
    }

    fn skip(menu: &Menu) -> Vec<String> {
        screen_keys(menu, &menu.question, false, None).unwrap()
    }

    // ---- fixtures, as in tests/test_tabit_chat.py ----

    const AGY_PERMISSION_SCREEN: &[&str] = &[
        "> Run exactly this shell command: `date +%m`",
        "● Ran (date +%m) (ctrl+o to expand)",
        "Command",
        "────────────────────────────────────────────────────────────────────────────",
        "Requesting permission for:",
        "   date +%m",
        "Run this command?",
        "> 1. Yes, run command",
        "  2. Yes, and always allow in this conversation for commands that start with",
        "'date'",
        "  3. Yes, and always allow for commands that start with 'date' (Persist to",
        "settings.json)",
        "  4. No, cancel",
        "  ↑/↓ Navigate · tab Amend · ctrl+g edit/expand command",
        "esc to cancel                                        Gemini 3.8 Flash · high",
    ];

    // agy 1.5's ask_question tool: a form, one question at a time
    const AGY_QUESTION_SCREEN: &[&str] = &[
        "? Which release channel? (decides where tabit",
        "looks for updates)",
        "? How should a switch behave?",
        "",
        "Question",
        "────────────────────────────────────────────────────────────────────────────",
        "",
        "Question 1/2: Which release channel? (decides where tabit",
        "looks for updates)",
        "",
        "> 1. (Recommended) GitHub Pre-release (Stable sees only releases; Develop",
        "sees pre-releases too)",
        "  2. Git branch HEAD",
        "  3. Both",
        "  4. Write-in...",
        "",
        "  ↑/↓ Navigate · → Next · enter Select · esc Skip · ctrl+r Review",
        "esc to cancel    auto · Orchestrator · Gemini 4 Neon · high · 1 task(s) · /tasks",
    ];

    const AGY_TRUST_SCREEN: &[&str] = &[
        "Accessing workspace:",
        "",
        "/home/user/project",
        "",
        "Do you trust the contents of this project?",
        "",
        "Antigravity CLI requires permission to read, edit, and execute files here.",
        "",
        "> Yes, I trust this folder",
        "  No, exit",
        "",
        "  \u{2191}/\u{2193} Navigate \u{b7} enter Confirm",
        "                                        auto \u{b7} Gemini 4 Neon \u{b7} high",
    ];

    const TRUST_SCREEN: &[&str] = &[
        "",
        " Accessing workspace:",
        "",
        " /home/chris/strava",
        "",
        " Quick safety check: Is this a project you trust?",
        "",
        " ❯ No, exit",
        "   Yes, I trust this folder",
        "",
        " Enter to confirm · Esc to cancel",
    ];

    const PERMISSION_SCREEN: &[&str] = &[
        " Do you want to create a.txt?",
        " ❯ 1. Yes",
        "   2. Yes, allow all edits",
        "   3. No (esc)",
        "",
    ];

    fn codex_screen() -> Vec<String> {
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/fixtures/chat/codex_approval_screen.txt"
        ))
        .lines()
        .map(String::from)
        .collect()
    }

    fn countdown_screen(left: &str, cmd: &str) -> Vec<String> {
        vec![
            format!("╭{}", "─".repeat(40)),
            " Bash command".into(),
            "".into(),
            format!("   {cmd}"),
            "".into(),
            " Dangerous rm operation on possibly-empty variable path: $BD/$1".into(),
            format!(
                " ⚠ Claude Code will automatically block this request in {left}, to avoid holding"
            ),
            " up an unattended session".into(),
            " Do you want to proceed?".into(),
            " ❯ 1. Yes".into(),
            "   2. No".into(),
            "".into(),
            " Esc to cancel · Tab to amend".into(),
        ]
    }

    // ---- AgyMirrorTest ----

    #[test]
    fn test_its_permission_menu_is_read() {
        let menu = screen_prompt(&s(AGY_PERMISSION_SCREEN), "agy").unwrap();
        assert_eq!(menu.question, "Run this command?");
        assert_eq!(menu.numbers, vec![Some(1), Some(2), Some(3), Some(4)]);
        assert_eq!(
            menu.options,
            vec![
                "Yes, run command",
                "Yes, and always allow in this conversation for commands that start with 'date'",
                "Yes, and always allow for commands that start with 'date' (Persist to settings.json)",
                "No, cancel",
            ]
        );
        assert_eq!(menu.selected, 0);
        assert!(menu.detail.contains("date +%m"));
        assert!(
            menu.detail.starts_with("Requesting permission for:"),
            "{}",
            menu.detail
        );
        // another row picked: the arrows moved it
        let moved: Vec<String> = AGY_PERMISSION_SCREEN
            .iter()
            .map(|r| {
                if r.starts_with("> 1.") {
                    r.replace("> 1.", "  1.")
                } else if r.trim_start().starts_with("3.") {
                    format!("> {}", r.trim_start())
                } else {
                    r.to_string()
                }
            })
            .collect();
        assert_eq!(screen_prompt(&moved, "agy").unwrap().selected, 2);
        // Claude's reading does not take it, nor agy's the others
        assert_eq!(screen_prompt(&s(AGY_PERMISSION_SCREEN), "claude"), None);
    }

    #[test]
    fn test_its_box_and_its_lists_are_no_menu() {
        let bx = s(&[
            "────",
            "> 1. fix the build",
            "────",
            "? for shortcuts      Gemini 3.8 Flash · high",
        ]);
        assert_eq!(screen_prompt(&bx, "agy"), None);
        let said = s(&["  Steps:", "> 1. one", "  2. two", "", "> "]);
        assert_eq!(screen_prompt(&said, "agy"), None);
    }

    #[test]
    fn test_its_permission_menu_is_a_card_answered_with_a_number() {
        let menu = screen_prompt(&s(AGY_PERMISSION_SCREEN), "agy").unwrap();
        assert_eq!(menu.question, "Run this command?");
        assert_eq!(answer(&menu, "Yes, run command"), ["1"]);
        assert_eq!(skip(&menu), ["4"]); // its No
    }

    #[test]
    fn test_its_ask_question_form_is_a_card_answered_with_the_arrows() {
        let menu = screen_prompt(&s(AGY_QUESTION_SCREEN), "agy").unwrap();
        assert_eq!(
            menu.question,
            "Which release channel? (decides where tabit looks for updates)"
        );
        assert_eq!(
            menu.options,
            vec![
                "(Recommended) GitHub Pre-release (Stable sees only releases; Develop sees pre-releases too)",
                "Git branch HEAD",
                "Both",
            ]
        ); // Write-in needs typing: not on the card
        assert_eq!(
            (menu.numbers.clone(), menu.selected),
            (vec![None, None, None], 0)
        );
        assert!(menu.esc_skips);
        assert_eq!(answer(&menu, "Both"), ["down", "down", "enter"]);
        // Skip presses its Esc ("esc Skip"), so the form moves on and one can type again
        assert_eq!(skip(&menu), ["esc"]);
    }

    #[test]
    fn test_its_trust_question_is_a_card_answered_with_the_arrows() {
        let menu = screen_prompt(&s(AGY_TRUST_SCREEN), "agy").unwrap();
        assert_eq!(menu.question, "Do you trust the contents of this project?");
        assert_eq!(menu.options, vec!["Yes, I trust this folder", "No, exit"]);
        assert_eq!((menu.numbers.clone(), menu.selected), (vec![None, None], 0));
        let n = AGY_TRUST_SCREEN.len();
        assert_eq!(screen_prompt(&s(&AGY_TRUST_SCREEN[..n - 2]), "agy"), None); // no hint line
        let bx = s(&[
            "\u{2500}\u{2500}\u{2500}\u{2500}",
            "> hello",
            "\u{2500}\u{2500}\u{2500}\u{2500}",
            "",
            "  \u{2191}/\u{2193} Navigate",
        ]);
        assert_eq!(screen_prompt(&bx, "agy"), None); // one row only
        assert_eq!(answer(&menu, "No, exit"), ["down", "enter"]);
    }

    // ---- ScreenMenuTest ----

    #[test]
    fn test_a_countdown_keeps_the_same_question() {
        // the id once changed each second: a new card each time, and
        // Answer found "no longer open in the tab"
        let ids: std::collections::HashSet<String> = ["0:07", "0:06", "1:00"]
            .iter()
            .map(|t| {
                screen_prompt(&countdown_screen(t, "rm -rf $BD/$1"), "claude")
                    .unwrap()
                    .id
            })
            .collect();
        assert_eq!(ids.len(), 1);
        let other = screen_prompt(&countdown_screen("0:07", "rm -rf build"), "claude")
            .unwrap()
            .id;
        assert!(!ids.contains(&other)); // another command is another question
        let menu = screen_prompt(&countdown_screen("0:05", "rm -rf $BD/$1"), "claude").unwrap();
        assert_eq!(menu.question, "Do you want to proceed?");
        assert_eq!(answer(&menu, "Yes"), ["1"]);
    }

    /// Why a card closed once its menu is gone, read from the last look's
    /// countdown (the Chat part of closed_why).
    fn closed_why(left_at_last_look: &str) -> &'static str {
        let menu = screen_prompt(
            &countdown_screen(left_at_last_look, "rm -rf $BD/$1"),
            "claude",
        )
        .unwrap();
        match block_left(&menu.detail) {
            Some(left) if left <= BLOCK_NEAR => "time ran out",
            _ => "answered in the tab",
        }
    }

    #[test]
    fn test_a_card_whose_time_ran_out_says_so() {
        // Claude Code blocked it: nobody answered it in the tab
        assert_eq!(closed_why("0:03"), "time ran out");
    }

    #[test]
    fn test_a_card_gone_with_time_left_was_answered_in_the_tab() {
        assert_eq!(closed_why("0:15"), "answered in the tab");
    }

    #[test]
    fn test_block_left() {
        assert_eq!(
            block_left("will automatically block this request in 1:07, to"),
            Some(67)
        );
        assert_eq!(
            block_left("will automatically block this\nrequest in 0:05"),
            Some(5)
        );
        assert_eq!(block_left("Do you want to proceed?"), None);
        assert_eq!(block_left(""), None);
        assert_eq!(BLOCK_NEAR, 5);
    }

    #[test]
    fn test_the_last_choice_picked_under_a_long_one() {
        let rows: Vec<String> = codex_screen()
            .into_iter()
            .map(|r| {
                if r.starts_with("› 1.") {
                    format!("  {}", r.chars().skip(2).collect::<String>())
                } else if r.trim_start().starts_with("3. No") {
                    format!("› {}", r.trim_start())
                } else {
                    r
                }
            })
            .collect();
        let menu = screen_prompt(&rows, "claude").unwrap();
        assert_eq!(menu.numbers, vec![Some(1), Some(2), Some(3)]); // the long 2nd one does not cut the menu
        assert_eq!(menu.selected, 2); // the 3rd choice, not the 4th row
    }

    #[test]
    fn test_a_codex_approval_is_read() {
        let menu = screen_prompt(&codex_screen(), "claude").unwrap();
        assert_eq!(
            menu.question,
            "Would you like to run the following command?"
        );
        assert_eq!(menu.numbers, vec![Some(1), Some(2), Some(3)]);
        assert_eq!(
            menu.options,
            vec![
                "Yes, proceed (y)",
                "Yes, and don't ask again for commands that start with `echo hi > note.txt` (p)",
                "No, and tell Codex what to do differently (esc)",
            ]
        );
        assert_eq!(menu.selected, 0);
        // the prompt from its question down; the talk above it is not part of it
        assert!(menu.detail.starts_with("Would you like"), "{}", menu.detail);
        assert!(menu.detail.contains("$ echo hi > note.txt"));
        assert!(!menu.detail.contains("AGENTS.md"));
    }

    #[test]
    fn test_the_codex_box_is_no_menu() {
        assert_eq!(
            screen_prompt(&s(&["› 1. fix it", "", "  gpt-5.6 medium · ~/p"]), "claude"),
            None
        );
        assert_eq!(
            screen_prompt(
                &s(&["• Done", "", "› Ask Codex to do anything", ""]),
                "claude"
            ),
            None
        );
    }

    #[test]
    fn test_a_codex_approval_is_answered_with_its_number() {
        let menu = screen_prompt(&codex_screen(), "claude").unwrap();
        assert_eq!(answer(&menu, "Yes, proceed (y)"), ["1"]);
        assert_eq!(skip(&menu), ["3"]); // its No
    }

    #[test]
    fn test_the_trust_question_is_a_card() {
        let menu = screen_prompt(&s(TRUST_SCREEN), "claude").unwrap();
        assert_eq!(menu.options, vec!["No, exit", "Yes, I trust this folder"]);
        assert!(menu.question.contains("Quick safety check"));
    }

    #[test]
    fn test_a_menu_without_numbers_is_walked_with_arrows() {
        let menu = screen_prompt(&s(TRUST_SCREEN), "claude").unwrap();
        assert_eq!(answer(&menu, "Yes, I trust this folder"), ["down", "enter"]);
    }

    #[test]
    fn test_the_chosen_row_needs_no_arrow() {
        let menu = screen_prompt(&s(TRUST_SCREEN), "claude").unwrap();
        assert_eq!(answer(&menu, "No, exit"), ["enter"]);
    }

    #[test]
    fn test_a_numbered_menu_takes_its_number() {
        let menu = screen_prompt(&s(PERMISSION_SCREEN), "claude").unwrap();
        assert_eq!(answer(&menu, "Yes, allow all edits"), ["2"]);
    }

    #[test]
    fn test_skip_leaves_the_trust_question_to_the_tab() {
        // its No and its Esc both end Claude: a skip presses nothing
        let menu = screen_prompt(&s(TRUST_SCREEN), "claude").unwrap();
        assert!(skip(&menu).is_empty());
    }

    #[test]
    fn test_skip_on_a_permission_question_picks_no() {
        let menu = screen_prompt(&s(PERMISSION_SCREEN), "claude").unwrap();
        assert_eq!(skip(&menu), ["3"]);
    }

    #[test]
    fn test_skip_on_a_numbered_menu_without_no_presses_esc() {
        let menu = screen_prompt(
            &s(&[
                " Would you like to proceed?",
                " ❯ 1. Yes, clear context",
                "   2. Yes, manually approve edits",
                "   3. Type here to tell Claude what to change",
                " Esc to cancel",
            ]),
            "claude",
        )
        .unwrap();
        assert_eq!(skip(&menu), ["esc"]);
    }

    #[test]
    fn test_a_wrong_answer_is_refused() {
        // Python raises RuntimeError("pick one of the options")
        let menu = screen_prompt(&s(PERMISSION_SCREEN), "claude").unwrap();
        let mut a = Map::new();
        a.insert(menu.question.clone(), Value::from("Purple"));
        let refused = Err("pick one of the options".to_string());
        assert_eq!(screen_keys(&menu, &menu.question, true, Some(&a)), refused);
        assert_eq!(screen_keys(&menu, &menu.question, true, None), refused);
        a.insert(menu.question.clone(), Value::from(1));
        assert_eq!(screen_keys(&menu, &menu.question, true, Some(&a)), refused);
    }

    #[test]
    fn test_multi_select_checkbox_screen_is_no_menu() {
        let rows = s(&[
            " Pick changes",
            " ❯ 1. [ ] First",
            "   2. [ ] Second",
            "   3. [ ] Type something",
            "     Next",
            " Enter to select · Esc to cancel",
        ]);
        assert_eq!(screen_prompt(&rows, "claude"), None);
    }

    #[test]
    fn test_a_question_while_sub_agents_run() {
        let rows = s(&[
            " │ rm -rf $P/*",
            "",
            " Do you want to proceed?",
            " ❯ 1. Yes",
            "   2. No",
            " ↑ 1 more line",
            " tab to amend · ctrl+x ctrl+k twice to stop background agents · esc to cancel",
        ]);
        let menu = screen_prompt(&rows, "claude").unwrap();
        assert_eq!(menu.question, "Do you want to proceed?");
        assert_eq!(menu.options, ["Yes", "No"]);
    }

    #[test]
    fn test_the_whole_prompt_shows_however_long() {
        let cmd: Vec<String> = (0..12)
            .map(|i| format!("   line {i} of a long command"))
            .collect();
        let mut rows = s(&["────────", " Bash command", ""]);
        rows.extend(cmd.iter().cloned());
        rows.extend(s(&[
            "",
            " Do you want to proceed?",
            " ❯ 1. Yes",
            "   2. No (esc)",
            "",
        ]));
        let menu = screen_prompt(&rows, "claude").unwrap();
        assert_eq!(menu.question, "Do you want to proceed?");
        for line in &cmd {
            assert!(menu.detail.contains(line.trim()));
        }
        assert!(!menu.detail.contains("cut"));
    }

    #[test]
    fn test_a_prompt_taller_than_the_screen_says_so() {
        let mut rows: Vec<String> = (0..40).map(|i| format!("  more of it {i}")).collect();
        rows.extend(s(&[" Do you want to proceed?", " ❯ 1. Yes", "   2. No"]));
        assert!(screen_prompt(&rows, "claude")
            .unwrap()
            .detail
            .contains("open the tab"));
    }

    #[test]
    fn test_a_blocked_tab_with_no_menu_makes_no_card() {
        assert_eq!(
            screen_prompt(&s(&["────", "❯ hello", "────"]), "claude"),
            None
        );
    }

    #[test]
    fn test_a_hint_under_a_numbered_menu_is_not_a_choice() {
        let menu = screen_prompt(
            &s(&[
                " Do you want to run it?",
                " ❯ 1. Yes",
                "   2. No",
                "   Esc to cancel",
            ]),
            "claude",
        )
        .unwrap();
        assert_eq!(menu.options, vec!["Yes", "No"]);
    }

    #[test]
    fn test_the_parser() {
        // Python: screen_prompt(None) is None; a slice cannot be None, so an empty screen
        assert_eq!(screen_prompt(&[], "claude"), None);
        assert_eq!(
            screen_prompt(&s(PERMISSION_SCREEN), "claude")
                .unwrap()
                .numbers,
            vec![Some(1), Some(2), Some(3)]
        );
        // two rows, no number, no "Enter to confirm"
        assert_eq!(screen_prompt(&s(&[" ❯ a", "   b"]), "claude"), None);
    }

    #[test]
    fn test_claude_ascii_home_trust_menu_card_and_answer() {
        let home_trust = s(&[
            "",
            "Accessing workspace:",
            "",
            "/home/eason",
            "",
            "Quick safety check: Is this a project you created or one you trust?",
            "",
            "Security guide",
            "",
            "> No, exit",
            "  Yes, I trust this folder",
            "",
            "Enter to confirm · Esc to cancel",
        ]);
        let menu = screen_prompt(&home_trust, "claude").unwrap();
        assert_eq!(menu.options, vec!["No, exit", "Yes, I trust this folder"]);
        assert_eq!(menu.numbers, vec![None, None]);
        assert_eq!(menu.selected, 0);
        assert!(
            menu.question.starts_with("Quick safety check:"),
            "{}",
            menu.question
        );

        let mut moved = home_trust.clone();
        moved[9] = "  No, exit".into();
        moved[10] = "> Yes, I trust this folder".into();
        let menu2 = screen_prompt(&moved, "claude").unwrap();
        assert_eq!(menu2.id, menu.id);
        assert_eq!(menu2.selected, 1);

        assert_eq!(answer(&menu, "Yes, I trust this folder"), ["down", "enter"]);
    }

    #[test]
    fn test_claude_lowercase_enter_to_confirm_home_trust_menu() {
        let rule = "─".repeat(80);
        let screen = s(&[
            rule.as_str(),
            " Accessing workspace:",
            "",
            " /home/eason",
            "",
            " Quick safety check: Is this a project you created or one you trust? (Like your own code, a well-known open source project, or work from your team). If not,",
            " take a moment to review what's in this folder first.",
            "",
            " Claude Code'll be able to read, edit, and execute files here. This is your home folder, so Yes lasts for this session only.",
            "",
            " Security guide",
            "",
            " ❯ No, exit",
            "   Yes, I trust this folder",
            "",
            " enter to confirm · esc to cancel",
        ]);
        let menu = screen_prompt(&screen, "claude").unwrap();
        assert_eq!(menu.options, vec!["No, exit", "Yes, I trust this folder"]);
        assert_eq!(menu.numbers, vec![None, None]);
        assert_eq!(menu.selected, 0);
        assert!(
            menu.question.starts_with("Quick safety check:"),
            "{}",
            menu.question
        );
        assert_eq!(answer(&menu, "Yes, I trust this folder"), ["down", "enter"]);
    }

    #[test]
    fn test_screen_menu_matches_are_case_insensitive() {
        assert_eq!(
            block_left("Will automatically BLOCK THIS REQUEST IN 0:12"),
            Some(12)
        );
        let lower_ask = s(&[
            "────────",
            " quick safety check: trust?",
            " Detail line",
            " ❯ 1. Yes",
            "   2. no, cancel",
            " enter to confirm · esc to cancel",
        ]);
        let menu = screen_prompt(&lower_ask, "claude").unwrap();
        assert_eq!(menu.question, "quick safety check: trust?");
        assert_eq!(
            screen_keys(&menu, &menu.question, false, None).unwrap(),
            ["2"]
        );

        let agy_rows = s(&[
            " question 1/2: Pick one",
            " > 1. Alpha",
            "   2. Beta",
            "   3. write-in...",
            " ↑/↓ Navigate · ENTER SELECT · esc Skip",
        ]);
        let agy = screen_prompt(&agy_rows, "agy").unwrap();
        assert_eq!(agy.question, "Pick one");
        assert_eq!(agy.options, vec!["Alpha", "Beta"]);
        assert!(agy.esc_skips);
    }

    #[test]
    fn test_claude_footerless_auto_mode_modal_card() {
        let modal = [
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
        let lines = |t: &str| t.lines().map(String::from).collect::<Vec<_>>();
        let p = screen_prompt(&lines(&modal), "claude").unwrap();
        assert_eq!(p.question, "Make auto mode your default permission mode?");
        assert_eq!(
            p.options,
            vec![
                "Yes, set auto mode as my default permission mode",
                "No, keep bypass permissions"
            ]
        );
        assert_eq!(p.numbers, vec![None, None]);
        assert_eq!(p.selected, 1);

        let moved = modal.replace(
            "    Yes, set auto mode as my default permission mode\n  ❯ No, keep bypass permissions",
            "  ❯ Yes, set auto mode as my default permission mode\n    No, keep bypass permissions",
        );
        let p_yes = screen_prompt(&lines(&moved), "claude").unwrap();
        assert_eq!(p.id, p_yes.id);

        assert_eq!(answer(&p, "No, keep bypass permissions"), ["enter"]);
        assert_eq!(
            answer(&p, "Yes, set auto mode as my default permission mode"),
            ["up", "enter"]
        );

        assert_eq!(
            screen_prompt(&lines("────\n❯ a\n  b\n────"), "claude"),
            None
        );
        assert_eq!(screen_prompt(&s(&[" ❯ a", "   b"]), "claude"), None);
    }

    // ---- HandoffTest: Codex's update menu at start ----

    #[test]
    fn test_codex_update_menu_question() {
        let update = s(&[
            "  Update available",
            "\u{203a} 1. Update now",
            "  2. Skip",
            "  3. Skip until next version",
            "",
            "  enter continue \u{b7} esc skip",
        ]);
        assert_eq!(
            screen_prompt(&update, "codex").unwrap().question,
            "Update available"
        );
    }

    // ---- HeldWhileScreenTest ----

    #[test]
    fn test_a_screen_shows_while_the_message_box_is_hidden() {
        let line40 = "\u{2500}".repeat(40);
        let bx = [
            line40.clone(),
            "\u{276f}\u{a0}".to_string(),
            line40.clone(),
            "  status line".to_string(),
        ];
        let usage = s(&[
            "  Settings  Status   Config   Usage   Stats",
            "  Current week",
            "  Esc to cancel",
        ]);
        let stats = s(&[
            "  Mon \u{2592}\u{2593}",
            "  Active days: 170/193",
            "    \u{2193} stats",
        ]);
        assert!(screen_dialog_open(&usage));
        assert!(screen_dialog_open(&stats)); // its last line differs
        let mut reply = s(&["  some reply"]);
        reply.extend(bx.iter().cloned());
        assert!(!screen_dialog_open(&reply));
        let named = vec![
            format!("{line40} \u{30ec}\u{30d3}\u{30e5}\u{30fc} \u{2500}"),
            "\u{276f}\u{a0}".to_string(),
            line40.clone(),
        ];
        assert!(!screen_dialog_open(&named)); // a named conversation's box
        let mut draft = vec![line40.clone(), "\u{276f} line 1".to_string()];
        draft.extend((2..16).map(|i| format!("  line {i}")));
        draft.extend(bx[2..].iter().cloned());
        draft.extend(s(&["  a", "  b"]));
        assert!(!screen_dialog_open(&draft)); // a long draft in the box
        assert!(!screen_dialog_open(&[]));
        // a long name leaves one ─ at each end of the line above the box
        let long = s(&["  the last reply", "─ Hi, a laptop of mine has its BIOS locked, … ─", "❯\u{a0}", &line40, "  Opus"]);
        assert!(!screen_dialog_open(&long));
        // the same line over a list to pick from, with no line under it, is no box
        assert!(screen_dialog_open(&s(&["─ Pick a model ─", "❯ 1. Opus", "  2. Sonnet", "  Esc to cancel"])));
    }

    #[test]
    fn a_guess_is_read_under_a_long_name() {
        let rule = "─".repeat(40);
        let ansi = format!("─ a long name … ─\n❯\u{a0}\x1b[2mrun the tests\x1b[0m\n{rule}\n  Opus");
        assert_eq!(screen_suggestion(&ansi), "run the tests");
    }

    // ---- GrokMirrorTest: the screen of test_stop_presses_ctrl_c_once_while_grok_works ----

    #[test]
    fn test_grok_draft_from_the_stop_test() {
        let screen = |bx: &str| {
            s(&[
                "Worked for 3s",
                "minimal · /help",
                bx,
                "Grok 4.7 (high) · always-approve",
            ])
        };
        // Ctrl+C would only clear the draft
        assert!(grok_draft(&screen("❯ half a line typed at the desk")));
        assert!(!grok_draft(&screen("❯")));
        assert!(!grok_draft(&[]));
    }

    // ---- the parsing and key-choice part of other Chat-driven tests ----

    #[test]
    fn test_a_menu_the_tab_does_not_report_is_a_card_while_the_handoff_waits() {
        let menu = screen_prompt(&s(AGY_PERMISSION_SCREEN), "agy").unwrap();
        assert_eq!(menu.question, "Run this command?");
        assert_eq!(skip(&menu), ["4"]); // Skip: its No
    }

    #[test]
    fn test_the_same_menu_asked_again_is_a_card_again() {
        let menu = screen_prompt(&s(TRUST_SCREEN), "claude").unwrap();
        assert_eq!(
            screen_prompt(&s(TRUST_SCREEN), "claude").unwrap().id,
            menu.id
        );
        assert_eq!(answer(&menu, "No, exit"), ["enter"]);
    }

    #[test]
    fn test_orphaned_ask_before_later_turn_does_not_block_screen_menu() {
        let menu = screen_prompt(&s(PERMISSION_SCREEN), "claude").unwrap();
        assert!(menu.id.starts_with("scr-"));
    }

    #[test]
    fn test_every_key_waits_for_the_menu_to_be_there() {
        // the keys chosen; that the press stops once the menu is gone is Chat's part
        let menu = screen_prompt(&s(TRUST_SCREEN), "claude").unwrap();
        assert_eq!(answer(&menu, "Yes, I trust this folder"), ["down", "enter"]);
    }

    #[test]
    fn test_block_left_with_a_huge_number_is_none() {
        assert_eq!(block_left("block this request in 99999999999:07"), None);
        assert_eq!(block_left("block this request in 4294967295:07"), None);
    }

    #[test]
    fn test_to_json_has_python_keys() {
        let menu = screen_prompt(&s(PERMISSION_SCREEN), "claude").unwrap();
        let v = menu.to_json();
        let mut keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            ["detail", "id", "numbers", "options", "question", "selected"]
        );
        assert!(v["id"].as_str().unwrap().starts_with("scr-"));
        assert_eq!(v["numbers"], json!([1, 2, 3]));
        let form = screen_prompt(&s(AGY_QUESTION_SCREEN), "agy")
            .unwrap()
            .to_json();
        assert_eq!(form["esc_skips"], json!(true));
        assert_eq!(form["numbers"], json!([null, null, null]));
    }

    // ---- Claude's own AskUserQuestion, from its transcript ----

    fn questions() -> Value {
        json!([
            { "question": "Pick a color", "header": "Color", "multiSelect": false,
              "options": [{ "label": "Red" }, { "label": "Blue" }, { "label": "Green" }] },
            { "question": "Pick a size", "header": "Size", "multiSelect": false,
              "options": [{ "label": "Small" }, { "label": "Large" }] }
        ])
    }

    fn ask_line(qs: &Value, qid: &str) -> Value {
        json!({ "type": "assistant", "message": { "content": [
            { "type": "tool_use", "id": qid, "name": "AskUserQuestion", "input": { "questions": qs } }
        ] } })
    }

    fn result_line(qid: &str) -> Value {
        json!({ "type": "user", "message": { "content": [
            { "type": "tool_result", "tool_use_id": qid, "content": "done" }
        ] } })
    }

    fn transcript(label: &str, lines: &[Value]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("tabit-ask-{label}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("tx.jsonl");
        let body: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(&p, body).unwrap();
        p
    }

    fn picks(pairs: &[(&str, Value)]) -> Map<String, Value> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
    }

    #[test]
    fn test_an_open_question_is_read_from_the_transcript() {
        let p = transcript("open", &[json!({ "type": "user", "message": { "content": "help" } }), ask_line(&questions(), "tu9")]);
        let q = open_question(&p).unwrap();
        assert_eq!(q.id, "tu9");
        assert_eq!(q.questions, questions());
    }

    #[test]
    fn test_an_answered_question_is_not_open() {
        let p = transcript("answered", &[ask_line(&questions(), "tu9"), result_line("tu9")]);
        assert!(unanswered_ask(&p).is_none());
    }

    #[test]
    fn test_a_message_typed_after_an_orphaned_question_closes_it() {
        let p = transcript("orphan", &[ask_line(&questions(), "tu9"), json!({ "type": "user", "message": { "content": "continue" } })]);
        assert!(unanswered_ask(&p).is_none());
        let p = transcript("orphan2", &[ask_line(&questions(), "tu9"),
            json!({ "type": "user", "message": { "content": [{ "type": "text", "text": "go on" }] } })]);
        assert!(unanswered_ask(&p).is_none());
    }

    #[test]
    fn test_a_later_assistant_message_closes_the_question() {
        let mut first = ask_line(&questions(), "tu9");
        first["message"]["id"] = json!("m1");
        let later = json!({ "type": "assistant", "message": { "id": "m2", "content": [{ "type": "text", "text": "never mind" }] } });
        let p = transcript("later", &[first.clone(), later]);
        assert!(unanswered_ask(&p).is_none());
        // the same message going on (same id) keeps it
        let same = json!({ "type": "assistant", "message": { "id": "m1", "content": [{ "type": "text", "text": "…" }] } });
        let p = transcript("same", &[first, same]);
        assert_eq!(unanswered_ask(&p).unwrap().id, "tu9");
    }

    #[test]
    fn test_a_sub_agents_question_is_not_the_tabs() {
        let mut side = ask_line(&questions(), "tu9");
        side["isSidechain"] = json!(true);
        assert!(unanswered_ask(&transcript("side", &[side])).is_none());
    }

    #[test]
    fn test_no_card_for_an_oversized_question() {
        let five: Vec<Value> = (0..5).map(|i| json!({ "label": i.to_string() })).collect();
        let too_many = json!([{ "question": "Pick a color", "options": five }]);
        let p = transcript("big", &[ask_line(&too_many, "tu10")]);
        assert!(unanswered_ask(&p).is_some());
        assert!(open_question(&p).is_none());
        let no_label = TranscriptAsk { id: "x".into(), questions: json!([{ "question": "q", "options": [{ "text": "a" }] }]) };
        assert!(!card_question(&no_label));
        assert!(!card_question(&TranscriptAsk { id: "x".into(), questions: json!([]) }));
    }

    #[test]
    fn test_tapping_the_answers_presses_the_numbers_and_submit() {
        let a = picks(&[("Pick a color", json!("Blue")), ("Pick a size", json!("Small"))]);
        assert_eq!(transcript_keys(&questions(), true, Some(&a)).unwrap(), ["2", "1", "1"]);
    }

    #[test]
    fn test_one_question_needs_no_submit_and_skip_presses_escape() {
        let one = json!([questions()[0].clone()]);
        let a = picks(&[("Pick a color", json!("Green"))]);
        assert_eq!(transcript_keys(&one, true, Some(&a)).unwrap(), ["3"]);
        assert_eq!(transcript_keys(&one, false, None).unwrap(), ["esc"]);
    }

    #[test]
    fn test_a_question_with_previews_takes_enter_after_its_number() {
        let color = json!({ "question": "Pick a color", "multiSelect": false, "options": [
            { "label": "Red", "preview": "[red]" }, { "label": "Blue", "preview": "[blue]" },
            { "label": "Green", "preview": "[green]" }] });
        let a = picks(&[("Pick a color", json!("Green"))]);
        assert_eq!(transcript_keys(&json!([color.clone()]), true, Some(&a)).unwrap(), ["3", "enter"]);
        let two = json!([color, questions()[1].clone()]);
        let a = picks(&[("Pick a color", json!("Blue")), ("Pick a size", json!("Large"))]);
        assert_eq!(transcript_keys(&two, true, Some(&a)).unwrap(), ["2", "enter", "2", "1"]);
    }

    #[test]
    fn test_a_wrong_answer_to_the_form_is_refused() {
        let a = picks(&[("Pick a color", json!("Purple"))]);
        let e = transcript_keys(&questions(), true, Some(&a)).unwrap_err();
        assert_eq!(e, "pick one of the options for: Pick a color");
    }

    #[test]
    fn test_multi_select_toggles_each_once_then_right_and_submit() {
        let mut multi = questions()[0].clone();
        multi["multiSelect"] = json!(true);
        let qs = json!([multi]);
        let a = picks(&[("Pick a color", json!(["Red", "Green", "Red"]))]);
        assert_eq!(transcript_keys(&qs, true, Some(&a)).unwrap(), ["1", "3", "right", "1"]);
        let one = picks(&[("Pick a color", json!("Blue"))]);
        assert_eq!(transcript_keys(&qs, true, Some(&one)).unwrap(), ["2", "right", "1"]);
        for bad in [json!([]), json!(["Purple"]), json!([1]), json!(null)] {
            let a = picks(&[("Pick a color", bad)]);
            assert_eq!(transcript_keys(&qs, true, Some(&a)).unwrap_err(), "pick one or more options for: Pick a color");
        }
    }

    #[test]
    fn test_mixed_multi_and_single_select_press_right_then_submit() {
        let mut qs = questions();
        qs[0]["multiSelect"] = json!(true);
        let a = picks(&[("Pick a color", json!(["Red", "Blue"])), ("Pick a size", json!("Small"))]);
        assert_eq!(transcript_keys(&qs, true, Some(&a)).unwrap(), ["1", "2", "right", "1", "1"]);
    }

    // ---- screen_suggestion, as ScreenSuggestionTest in tests/test_tabit_chat.py ----

    fn pane(rows: &[&str]) -> String {
        let border = format!("\x1b[38;5;244m{}", "─".repeat(40));
        let below = "\x1b[39m  \x1b[38;5;105m◆\x1b[38;5;246m Opus 5.5\x1b[39m";
        let mut all = vec!["\x1b[39m● Done.".to_string(), String::new(), border.clone()];
        all.extend(rows.iter().map(|r| r.to_string()));
        all.extend([border, below.to_string(), String::new()]);
        all.join("\n")
    }

    #[test]
    fn a_faint_guess_is_read_from_the_box() {
        assert_eq!(screen_suggestion(&pane(&["\x1b[39m❯\u{a0}\x1b[2m可以commit\x1b[0m\x1b[39m\x1b[49m"])), "可以commit");
        assert_eq!(
            screen_suggestion(&pane(&["\x1b[39m❯\u{a0}\x1b[2m給我\x1b[0m\x1b[39m\x1b[49m \x1b[2mDoctor's\x1b[0m\x1b[39m\x1b[49m \x1b[2mBest\x1b[0m\x1b[39m\x1b[49m \x1b[2m的連結\x1b[0m\x1b[39m\x1b[49m"])),
            "給我 Doctor's Best 的連結"
        );
        // Claude's cursor on the first letter
        assert_eq!(screen_suggestion(&pane(&["\x1b[39m❯\u{a0}\x1b[7mr\x1b[27m\x1b[2mun the tests\x1b[0m"])), "run the tests");
        // a long guess goes on in the next line
        assert_eq!(
            screen_suggestion(&pane(&["\x1b[39m❯\u{a0}\x1b[2mcommit the fix and\x1b[0m", "  \x1b[2mpush it\x1b[0m"])),
            "commit the fix and push it"
        );
    }

    #[test]
    fn typed_text_a_hint_or_no_box_is_no_guess() {
        assert_eq!(screen_suggestion(&pane(&["\x1b[39m❯\u{a0}fix the bug"])), "");
        assert_eq!(screen_suggestion(&pane(&["\x1b[39m❯\u{a0}fix \x1b[2mthe bug\x1b[0m"])), "");
        assert_eq!(screen_suggestion(&pane(&["\x1b[39m❯\u{a0}"])), "");
        assert_eq!(screen_suggestion(&pane(&["\x1b[39m❯\u{a0}\x1b[2mTry \"fix lint errors\"\x1b[0m"])), "");
        assert_eq!(screen_suggestion("──────────\n❯\u{a0}\x1b[2mtry \"hello\"\x1b[22m\n──────────\n"), "");
        // a colour is not read as faint
        assert_eq!(screen_suggestion(&pane(&["\x1b[39m❯\u{a0}\x1b[38;2;200;200;200mtyped\x1b[39m"])), "");
        // an old message above is not the box
        let border = format!("\x1b[38;5;244m{}", "─".repeat(40));
        let old = ["\x1b[39m❯\u{a0}\x1b[2mold\x1b[0m", "", &border, "\x1b[39m❯\u{a0}", &border, "below"].join("\n");
        assert_eq!(screen_suggestion(&old), "");
        for s in ["", "$ ls\nfoo\n"] {
            assert_eq!(screen_suggestion(s), "");
        }
        // a box with no line under it
        assert_eq!(screen_suggestion("──────────\n❯\u{a0}\x1b[2mrun it\x1b[0m"), "");
    }
}
