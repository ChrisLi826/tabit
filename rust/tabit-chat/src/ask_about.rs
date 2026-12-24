//! What a permission card says first. Claude Code's prompt on a tab's screen
//! is the whole command, and a long one pushes its purpose off the top. This
//! finds the command in the transcript, with the line Claude wrote about it,
//! and picks the few lines of it the question is about. No AI is asked.

use regex::Regex;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

macro_rules! re {
    ($p:expr) => {{
        static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
        RE.get_or_init(|| Regex::new($p).unwrap())
    }};
}

/// How much of a transcript's end is read for the open command.
const TAIL: u64 = 1 << 20;
/// A helper's transcript older than this is not the one that asks.
const HELPER_AGE: Duration = Duration::from_secs(30 * 60);
const HELPERS: usize = 12;
/// Of a longer command the card has this much of its start and of its end.
const CMD_HEAD: usize = 20_000;
const CMD_TAIL: usize = 10_000;
const MAX_LINE: usize = 240;
const MAX_LINES: usize = 14;
const MAX_DELETES: usize = 6;

/// A command prompt, as the screen shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct CommandPrompt {
    /// The command without any white space: all of it, or its end.
    seen: String,
    whole: bool,
    purpose: String,
    helper: bool,
    pub why: String,
}

fn squeeze(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

fn cut(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// Read Claude Code's command prompt from a menu's detail. None for any other
/// menu (a file edit, a trust question, another AI's), which stays as it is.
pub fn command_prompt(detail: &str) -> Option<CommandPrompt> {
    let bar = re!(r"^\s*[│┃] ?");
    let mut blocks: Vec<Vec<&str>> = vec![Vec::new()];
    for l in detail.lines() {
        if l.contains("╌╌╌") {
            blocks.push(Vec::new());
        } else {
            blocks.last_mut()?.push(l);
        }
    }
    let n = blocks.len();
    if n < 2 || !blocks[n - 1].iter().any(|l| l.contains("Do you want to proceed?")) {
        return None;
    }
    let (mut purpose, mut helper) = (String::new(), false);
    // rows of the command above the last block: it has a ╌ line of its own, so only its end is known
    let whole = n > 2 && !blocks[n - 3].iter().any(|l| bar.is_match(l));
    if n > 2 && !whole && !detail.starts_with("… (the top is cut") {
        return None;
    }
    if whole {
        // "Bash command", then its purpose; of a prompt cut at the top, what is left of them
        let head: Vec<&str> = blocks[n - 3].iter().map(|l| l.trim()).filter(|l| !l.is_empty() && !l.starts_with("… (the top is cut")).collect();
        let titled = head.first().is_some_and(|t| t.starts_with("Bash command"));
        if !titled && !detail.starts_with("… (the top is cut") {
            return None;
        }
        helper = titled && head[0].contains(" agent");
        purpose = head[usize::from(titled)..].join(" ");
    }
    let seen = squeeze(&blocks[n - 2].iter().filter(|l| bar.is_match(l)).map(|l| bar.replace(l, "")).collect::<String>());
    if seen.is_empty() {
        return None;
    }
    let said = blocks[n - 1]
        .iter()
        .map(|l| bar.replace(l, "").trim().to_string())
        .take_while(|l| !l.contains("Do you want to proceed?"))
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let why = re!(r"⚠?\s*Claude Code will automatically block this request in \d+:\d\d(?:, to avoid holding up an unattended session)?\.?")
        .replace(&said, "")
        .trim()
        .to_string();
    Some(CommandPrompt { seen, whole, purpose, helper, why })
}

struct Call {
    cmd: String,
    purpose: String,
}

/// The commands in a transcript that have no result yet and could be the one
/// on the screen, the newest first; and how long the file was.
fn open_calls(path: &Path, p: &CommandPrompt) -> Option<(Vec<Call>, u64)> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(TAIL))).ok()?;
    let mut data = Vec::new();
    f.read_to_end(&mut data).ok()?;
    let mut done: HashSet<String> = HashSet::new();
    let mut calls = Vec::new();
    for line in data.split(|&b| b == b'\n').rev() {
        // the first line may be cut in half: it does not parse
        let Ok(e) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        let Some(blocks) = e.pointer("/message/content").and_then(Value::as_array) else {
            continue;
        };
        for b in blocks.iter().rev() {
            let text = |k: &str| b.get(k).and_then(Value::as_str).unwrap_or("");
            match text("type") {
                "tool_result" => {
                    done.insert(text("tool_use_id").to_string());
                }
                "tool_use" if !done.contains(text("id")) => {
                    let Some(cmd) = b.pointer("/input/command").and_then(Value::as_str) else {
                        continue;
                    };
                    let flat = squeeze(cmd);
                    if flat == p.seen || (!p.whole && flat.ends_with(&p.seen)) {
                        let purpose = b.pointer("/input/description").and_then(Value::as_str).unwrap_or("");
                        calls.push(Call { cmd: cmd.to_string(), purpose: purpose.trim().to_string() });
                    }
                }
                _ => {}
            }
        }
    }
    Some((calls, len))
}

/// The transcripts of the helpers (sub-agents) of a session, the newest first.
fn helpers(transcript: &Path) -> Vec<PathBuf> {
    let mut found: Vec<(SystemTime, PathBuf)> = Vec::new();
    let mut dirs = vec![(transcript.with_extension("").join("subagents"), 0)];
    while let Some((dir, deep)) = dirs.pop() {
        for f in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let (path, Ok(meta)) = (f.path(), f.metadata()) else {
                continue;
            };
            if meta.is_dir() && deep < 3 {
                dirs.push((path, deep + 1));
            } else if path.extension().is_some_and(|x| x == "jsonl") {
                let at = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                if at.elapsed().map_or(true, |age| age < HELPER_AGE) {
                    found.push((at, path));
                }
            }
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().take(HELPERS).map(|f| f.1).collect()
}

/// The file a card's command was read in, and its length then: once it has
/// grown, the tab may ask about another command.
pub type ReadAt = Option<(PathBuf, u64)>;

pub fn grown(at: &ReadAt) -> bool {
    at.as_ref().is_some_and(|(f, len)| std::fs::metadata(f).map_or(true, |m| m.len() != *len))
}

/// What the card says about a command prompt: `for` (Claude's own words, ""
/// when there are none), `helper`, `why` (Claude Code's words), `look` (the
/// lines that delete), `cmd` (all of it, "" when it was not found) with its
/// `lines` and its `key`. Two open commands that both fit what the screen
/// shows count as not found: a yes must never be for the one not shown.
/// `was` is where it was read before: that file is looked at, old or not.
pub fn about_prompt(p: &CommandPrompt, transcript: &Path, was: &ReadAt) -> (Value, ReadAt) {
    let mut files = vec![(transcript.to_path_buf(), false)];
    if !transcript.as_os_str().is_empty() {
        files.extend(helpers(transcript).into_iter().map(|f| (f, true)));
    }
    if let Some((f, _)) = was.as_ref().filter(|(f, _)| files.iter().all(|x| x.0 != *f)) {
        files.push((f.clone(), true));
    }
    let mut found: Option<(Call, bool, ReadAt)> = None;
    for (file, sub) in files {
        let Some((calls, len)) = open_calls(&file, p) else {
            continue;
        };
        for c in calls {
            match &mut found {
                None => found = Some((c, sub, Some((file.clone(), len)))),
                Some((first, ..)) if first.cmd != c.cmd => return (about("", &p.purpose, &p.why, p.helper), None),
                Some((first, ..)) if first.purpose != c.purpose => first.purpose.clear(),
                _ => {}
            }
        }
    }
    let Some((c, sub, at)) = found else {
        return (about("", &p.purpose, &p.why, p.helper), None);
    };
    (about(&c.cmd, if c.purpose.is_empty() { &p.purpose } else { &c.purpose }, &p.why, p.helper || sub), at)
}

/// The same for a command tabit was given whole.
pub fn about(cmd: &str, purpose: &str, why: &str, helper: bool) -> Value {
    let key = if cmd.is_empty() {
        String::new()
    } else {
        let mut h = DefaultHasher::new();
        cmd.hash(&mut h);
        format!("{:x}", h.finish())
    };
    let n = cmd.chars().count();
    let all = if n > CMD_HEAD + CMD_TAIL {
        let end: String = cmd.chars().skip(n - CMD_TAIL).collect();
        format!("{}\n\n… ({} characters are left out here) …\n\n{end}", cut(cmd, CMD_HEAD), n - CMD_HEAD - CMD_TAIL)
    } else {
        cmd.to_string()
    };
    // odd input must not stop the caller, which looks after every chat: with
    // no lines the card opens the whole command
    let look = std::panic::catch_unwind(|| delete_lines(cmd, why)).unwrap_or_default();
    json!({ "for": cut(purpose, 300), "helper": helper, "why": cut(why, 600), "look": look,
        "cmd": all, "lines": cmd.trim().lines().count(), "key": key })
}

/// A command of a shell line, and the ( ) it is in.
struct Part {
    text: String,
    sub: Vec<usize>,
}

/// A shell line's commands, one by one; a pipe stays whole. Quotes, $( ),
/// comments and here-documents are not cut open. Nothing is left out.
fn split_shell(cmd: &str) -> Vec<Part> {
    let cs: Vec<char> = cmd.replace("\\\n", " ").chars().collect();
    let mut out: Vec<Part> = Vec::new();
    let (mut cur, mut sub): (String, Option<Vec<usize>>) = (String::new(), None);
    let (mut quote, mut deep, mut i) = (None, 0usize, 0usize);
    let (mut subs, mut opened): (Vec<usize>, usize) = (Vec::new(), 0);
    let mut docs: Vec<String> = Vec::new();
    let line_end = |from: usize| cs[from..].iter().position(|&c| c == '\n').map_or(cs.len(), |n| from + n);
    while i < cs.len() {
        let (c, next) = (cs[i], cs.get(i + 1).copied());
        i += 1;
        if sub.is_none() && !c.is_whitespace() && !matches!(c, '(' | '{') {
            sub = Some(subs.clone());
        }
        let mut end = false;
        match (quote, c) {
            (q, '\\') if q != Some('\'') => {
                cur.push(c);
                if let Some(n) = next {
                    cur.push(n);
                    i += 1;
                }
                continue;
            }
            (Some(q), _) => {
                if c == q {
                    quote = None;
                }
            }
            (None, '\'' | '"') => quote = Some(c),
            (None, '#') if cur.is_empty() || cur.ends_with(char::is_whitespace) => {
                let stop = line_end(i);
                cur.push(c);
                cur.extend(&cs[i..stop]);
                i = stop;
                continue;
            }
            (None, '<') if next == Some('<') => {
                let rest: String = cs[i + 1..line_end(i)].iter().collect();
                cur.push_str("<<");
                i += 1;
                if rest.starts_with('<') {
                    cur.push('<');
                    i += 1;
                } else if let Some(m) = re!(r#"^-?\s*\\?(?:'([^']+)'|"([^"]+)"|([\w.-]+))"#).captures(&rest) {
                    docs.push(m.iter().skip(1).flatten().next().map_or("", |w| w.as_str()).to_string());
                    cur.push_str(&m[0]);
                    i += m[0].chars().count();
                }
                continue;
            }
            (None, '\n') if !docs.is_empty() => {
                for word in docs.drain(..) {
                    while i < cs.len() {
                        let stop = line_end(i);
                        let line: String = cs[i..stop].iter().collect();
                        i = (stop + 1).min(cs.len());
                        cur.push('\n');
                        cur.push_str(&line);
                        if line.trim() == word {
                            break;
                        }
                    }
                }
                end = deep == 0;
            }
            (None, '(') if deep > 0 || cur.ends_with('$') => deep += 1,
            (None, ')') if deep > 0 => deep -= 1,
            (None, '(') => {
                opened += 1;
                subs.push(opened);
            }
            (None, ')') => {
                subs.pop();
            }
            (None, '\n' | ';') if deep == 0 => end = true,
            (None, '|') if deep == 0 && next == Some('|') => {
                i += 1;
                end = true;
            }
            (None, '&') if deep == 0 && !cur.ends_with('>') && next != Some('>') => {
                i += usize::from(next == Some('&'));
                end = true;
            }
            _ => {}
        }
        if end {
            out.push(Part { text: std::mem::take(&mut cur), sub: sub.take().unwrap_or_default() });
        } else {
            cur.push(c);
        }
    }
    out.push(Part { text: cur, sub: sub.unwrap_or_default() });
    out.iter_mut().for_each(|p| p.text = tidy(&p.text));
    out.retain(|p| !p.text.is_empty());
    out
}

/// Without the shell's own words in front, and without needless white space.
fn tidy(s: &str) -> String {
    let lines: Vec<String> = s.lines().map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|l| !l.is_empty()).collect();
    let lead = re!(r"^(?:(?:do|then|else|elif|if|while|until|time|!)\s+|(?:function\s+)?[\w-]+\s*\(\)\s*|[({]\s*)+");
    lead.replace(&lines.join("\n"), "").into_owned()
}

/// The commands inside a long part (a quoted script, a here-document): cut
/// at every ; && || and line, for there is no telling its quotes apart.
fn segments(part: &str) -> Vec<String> {
    if part.chars().count() <= MAX_LINE && !part.contains('\n') {
        return vec![part.to_string()];
    }
    let mut out = vec![String::new()];
    let mut cs = part.chars().peekable();
    while let Some(c) = cs.next() {
        let two = matches!(c, '&' | '|') && cs.peek() == Some(&c);
        if c == '\\' {
            out.last_mut().unwrap().extend([Some(c), cs.next()].into_iter().flatten());
        } else if two || matches!(c, ';' | '\n') {
            if two {
                cs.next();
            }
            out.push(String::new());
        } else {
            out.last_mut().unwrap().push(c);
        }
    }
    out.iter().map(|s| tidy(s)).filter(|s| !s.is_empty()).collect()
}

/// What deletes files: rm and the like, find -delete, rsync --delete, git
/// clean, Python's own. A word in a text counts too: better one too many.
fn deletes() -> &'static Regex {
    re!(r#"(?:^|[\s"'(){};&|`/\\…]|\\n)(?:rm|rmdir|unlink|shred)(?:\s|$)|\s--?delete(?:-\w+)?\b|\bgit(?:\s+-\S+(?:\s+[/~$.]\S*)?)*\s+clean\b|["']rm["']|\brmtree\(|\.unlink\(|\bos\.(?:remove|removedirs|rmdir)\("#)
}

fn count(s: &str) -> usize {
    deletes().find_iter(s).count()
}

/// Does what it deletes depend on the folder it runs in?
fn in_folder(line: &str, set: &dyn Fn(&str) -> Vec<String>) -> bool {
    let fixed = |w: &str| w.trim_start_matches(['"', '\'']).starts_with(['/', '~', '$', '`']);
    deletes().find_iter(line).any(|m| {
        if !re!(r"(?:rm|rmdir|unlink|shred)\s?$").is_match(m.as_str()) {
            return true;
        }
        let mut names = line[m.end()..].split([';', '|', '&', '\n']).next().unwrap_or("").split_whitespace();
        let names: Vec<&str> = names.by_ref().filter(|w| !w.starts_with('-') && !re!(r"^\d*[<>]").is_match(w)).collect();
        names.is_empty()
            || names.iter().any(|w| {
                let var = re!(r#"^["']*\$\{?([A-Za-z_]\w*)"#).captures(w);
                !fixed(w) || var.is_some_and(|v| set(&v[1]).iter().any(|l| {
                    let of = Regex::new(&format!(r"(?:\b{0}=|\b{0}\s+in\s+)(\S*)", &v[1])).unwrap().captures(l);
                    of.is_none_or(|o| !o[1].is_empty() && !fixed(&o[1]))
                }))
            })
    })
}

/// The commands that delete, with where their names come from: the `cd`s
/// before and the lines that set their variables, as they stand in the
/// command. What has no room is counted: a yes is a yes to all of it.
fn delete_lines(cmd: &str, why: &str) -> Vec<String> {
    let parts = split_shell(cmd);
    let segs: Vec<Vec<String>> = parts.iter().map(|p| segments(&p.text)).collect();
    let every: Vec<(usize, usize)> = (0..segs.len()).flat_map(|i| (0..segs[i].len()).map(move |k| (i, k))).collect();
    let text = |&(i, k): &(usize, usize)| segs[i][k].as_str();
    let total: usize = parts.iter().map(|p| count(&p.text)).sum();
    let mut show: Vec<(usize, usize)> = every.iter().copied().filter(|at| count(text(at)) > 0).collect();
    // the one Claude Code names, in `...` or '...', is never the one with no room
    if let Some(named) = re!(r"`([^`]+)`").captures(why).or_else(|| re!(r"'([^']+)'").captures(why)).map(|c| squeeze(&c[1])) {
        show.sort_by_key(|at| !squeeze(text(at)).contains(&named));
    }
    show.truncate(MAX_DELETES);
    let set = |name: &str| -> Vec<(usize, usize)> {
        let re = Regex::new(&format!(r#"(?:^|[\s'"({{])(?:{name}=|for\s+{name}\s+in\b|read\s[^|]*\b{name}\b)|^{name}=|^for\s+{name}\s+in\b"#)).unwrap();
        every.iter().copied().filter(|at| re.is_match(text(at))).collect()
    };
    let mut more: Vec<(usize, usize)> = Vec::new();
    for &(i, k) in &show {
        if k > 0 {
            more.push((i, 0));      // what the script it stands in is given to
        }
        if !in_folder(text(&(i, k)), &|v| set(v).iter().map(|at| text(at).to_string()).collect()) {
            continue;
        }
        let mut left = 0;
        for at in every.iter().rev().filter(|&&at| at < (i, k)) {
            // another script's folder is its own, and one in ( ) that ended is over
            if at.0 != i && segs[at.0].len() > 1 {
                continue;
            }
            let line = text(at).trim_start_matches(['"', '\'', '(', '{', ' ']);
            if line.starts_with("popd") {
                left += 1;
            } else if left > 0 && line.starts_with("pushd") {
                left -= 1;
            } else if re!(r"^(?:cd|pushd)(?:\s|$)").is_match(line) && parts[i].sub.starts_with(&parts[at.0].sub) {
                more.push(*at);
                if re!(r#"^\w+(?:\s+-\S*)*(?:\s+["']?[/~$]|\s*$)"#).is_match(line) {
                    break;
                }
            }
        }
    }
    show.extend(more);
    let mut at = 0;
    while at < show.len() && show.len() < 4 * MAX_LINES {
        for v in re!(r"\$\{?([A-Za-z_]\w*)").captures_iter(text(&show[at])) {
            for k in set(&v[1]) {
                if !show.contains(&k) {
                    show.push(k);
                }
            }
        }
        at += 1;
    }
    let mut seen = HashSet::new();
    show.retain(|i| seen.insert(*i));
    let short = show.len() > MAX_LINES;
    show.truncate(MAX_LINES);
    show.sort_unstable();
    // the same line twice stays twice: it may run in two folders
    let mut out: Vec<String> = show.iter().map(|at| format!("{}{}", if at.1 > 0 { "  " } else { "" }, fit(text(at)))).collect();
    let left = total.saturating_sub(out.iter().map(|l| count(l)).sum());
    if left > 0 {
        out.push(format!("… and {left} more that delete: see the whole command"));
    } else if short {
        out.push("… not every line that sets these names is here: see the whole command".into());
    }
    out
}

/// A line that fits; of a long one, its start or the parts around what deletes.
fn fit(line: &str) -> String {
    let cs: Vec<char> = line.chars().collect();
    if cs.len() <= MAX_LINE {
        return line.to_string();
    }
    let mut keep: Vec<(usize, usize)> = Vec::new();
    for m in deletes().find_iter(line) {
        let at = line[..m.start()].chars().count();
        let (from, to) = (at.saturating_sub(100), (at + MAX_LINE).min(cs.len()));
        let before = keep.last().copied().unwrap_or((0, 0));
        if !keep.is_empty() && from <= before.1 && to - before.0 <= 2 * MAX_LINE {
            keep.last_mut().unwrap().1 = to;
        } else if keep.len() < 3 {
            keep.push((from.max(before.1), to.max(before.1)));
        } else {
            break;
        }
    }
    if keep.is_empty() {
        keep.push((0, MAX_LINE));
    }
    let shown: Vec<String> = keep.iter().map(|&(a, b)| cs[a..b].iter().collect()).collect();
    format!("{}{}{}", if keep[0].0 > 0 { "…" } else { "" }, shown.join(" … "), if keep[keep.len() - 1].1 < cs.len() { "…" } else { "" })
}

#[cfg(test)]
mod tests {
    use super::*;

    const WHOLE: &str = " Bash command\n Restart the server\n╌╌╌╌╌╌\n │ cd /tmp/x/pad; rm -f serve2/*; nohup python3\n │  up.py > s.log 2>&1 &\n │ sleep 1\n╌╌╌╌╌╌\n \
        │ Dangerous rm operation on 'serve2/*': Claude Code can't follow the directory\n │ changes in this command\n ⚠ Claude Code will automatically block this request in 1:58, to avoid holding\n up an unattended session\n Do you want to proceed?";
    const CMD: &str = "cd /tmp/x/pad; rm -f serve2/*; nohup python3 up.py > s.log 2>&1 &\nsleep 1";

    fn line(kind: &str, block: Value) -> String {
        json!({ "type": kind, "message": { "content": [block] } }).to_string()
    }
    fn call(id: &str, cmd: &str, what: &str) -> String {
        line("assistant", json!({ "type": "tool_use", "id": id, "name": "Bash", "input": { "command": cmd, "description": what } }))
    }
    fn result(id: &str) -> String {
        line("user", json!({ "type": "tool_result", "tool_use_id": id, "content": "ok" }))
    }

    #[test]
    fn a_prompt_gives_its_command_and_its_reason() {
        let p = command_prompt(WHOLE).unwrap();
        assert_eq!((p.seen.as_str(), p.whole, p.purpose.as_str(), p.helper), (squeeze(CMD).as_str(), true, "Restart the server", false));
        assert_eq!(p.why, "Dangerous rm operation on 'serve2/*': Claude Code can't follow the directory changes in this command");
        // the top is cut: only the end of the command is there; a reason without a bar
        let p = command_prompt("… (the top is cut: open the tab to see all of it)\n │  up.py > s.log 2>&1 &\n │ sleep 1\n╌╌╌╌\n This shell -c script runs rm and could not be checked\n Do you want to proceed?").unwrap();
        assert_eq!((p.seen.as_str(), p.whole, p.why.as_str()), ("up.py>s.log2>&1&sleep1", false, "This shell -c script runs rm and could not be checked"));
        assert!(command_prompt(&WHOLE.replace("Bash command", "Bash command · from the general-purpose agent")).unwrap().helper);
        // cut right under the title: the command is whole, the purpose half there
        let top = "… (the top is cut: open the tab to see all of it)\n";
        let p = command_prompt(&WHOLE.replace(" Bash command\n Restart the server\n", top)).unwrap();
        assert_eq!((p.whole, p.purpose.as_str()), (true, ""));
        assert_eq!(command_prompt(&WHOLE.replace(" Bash command\n", top)).unwrap().purpose, "Restart the server");
        // other menus stay as they are
        for other in ["Accessing workspace:\n /tmp\n Is this a project you trust?", " Edit file\n a.rs\n╌╌╌╌\n 1 + x\n╌╌╌╌\n Do you want to make this edit to a.rs?",
                      " Fetch\n╌╌╌╌\n │ https://a.b\n╌╌╌╌\n Do you want to proceed?", "Do you want to proceed?", ""] {
            assert_eq!(command_prompt(other), None, "{other}");
        }
    }

    #[test]
    fn the_open_command_is_found_with_its_purpose() {
        let dir = std::env::temp_dir().join(format!("tabit-about-{}", std::process::id()));
        let subs = dir.join("s1/subagents");
        std::fs::create_dir_all(&subs).unwrap();
        let main = dir.join("s1.jsonl");
        let p = command_prompt(WHOLE).unwrap();
        // the same command ran before; the open one is the last. A half line and another open call do not matter
        std::fs::write(&main, ["half\"}", &call("a", CMD, "the first time"), &result("a"), &call("b", CMD, "Restart it"), &call("c", "ls", "look")].join("\n")).unwrap();
        let v = about_prompt(&p, &main, &None).0;
        assert_eq!((v["for"].as_str(), v["cmd"].as_str(), v["helper"].as_bool()), (Some("Restart it"), Some(CMD), Some(false)));
        assert_eq!(v["look"], json!(["cd /tmp/x/pad", "rm -f serve2/*"]));
        // answered: not this one any more; what the screen said is what is left
        std::fs::write(&main, [call("b", CMD, "Restart it"), result("b")].join("\n")).unwrap();
        let v = about_prompt(&p, &main, &None).0;
        assert_eq!((v["for"].as_str(), v["cmd"].as_str()), (Some("Restart the server"), Some("")));
        // a helper asks: its own transcript has it; one found by the end of the command
        std::fs::write(subs.join("agent-1.jsonl"), call("z", CMD, "Helper's work")).unwrap();
        let end = CommandPrompt { seen: "up.py>s.log2>&1&sleep1".into(), whole: false, purpose: String::new(), helper: false, why: String::new() };
        let v = about_prompt(&end, &main, &None).0;
        assert_eq!((v["for"].as_str(), v["helper"].as_bool()), (Some("Helper's work"), Some(true)));
        // a helper that has been silent for long is still found, where it was read before
        let at = about_prompt(&end, &main, &None).1;
        let old = SystemTime::now() - 2 * HELPER_AGE;
        std::fs::File::options().append(true).open(subs.join("agent-1.jsonl")).unwrap().set_modified(old).unwrap();
        assert_eq!(about_prompt(&end, &main, &None).0["cmd"], json!(""));
        assert_eq!(about_prompt(&end, &main, &at).0["for"], json!("Helper's work"));
        // the end alone is not enough when the screen had all of it
        assert_eq!(about_prompt(&CommandPrompt { whole: true, ..end }, &main, &None).0["cmd"], json!(""));
        assert_eq!(about_prompt(&p, Path::new("/nonexistent/x.jsonl"), &None).0["for"], json!("Restart the server"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Not a check: prints what real cards would say. TABIT_ASKS is a file of
    /// [[detail, command, purpose], ...].
    #[test]
    #[ignore]
    fn prints_what_real_cards_say() {
        let all: Vec<[String; 3]> = serde_json::from_str(&std::fs::read_to_string(std::env::var("TABIT_ASKS").unwrap()).unwrap()).unwrap();
        for [detail, cmd, purpose] in all {
            let p = command_prompt(&detail).unwrap();
            assert!(squeeze(&cmd).ends_with(&p.seen));
            println!("{}", about(&cmd, &purpose, &p.why, p.helper));
        }
    }

    #[test]
    fn two_that_look_the_same_count_as_not_found() {
        let dir = std::env::temp_dir().join(format!("tabit-about2-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let main = dir.join("s1.jsonl");
        let same = "\necho 1\necho 2";
        let (a, b) = (format!("rm -rf /home/x/data{same}"), format!("rm -rf /tmp/scratch{same}"));
        let end = CommandPrompt { seen: "echo1echo2".into(), whole: false, purpose: String::new(), helper: false, why: String::new() };
        std::fs::write(&main, [call("a", &a, "Drop the data"), call("b", &b, "Empty the scratch folder")].join("\n")).unwrap();
        let (v, at) = about_prompt(&end, &main, &None);
        assert_eq!((v["cmd"].as_str(), v["for"].as_str(), v["key"].as_str(), at.is_none()), (Some(""), Some(""), Some(""), true));
        // one answered: the other it is. The file grew, so a card made before is looked at again
        std::fs::write(&main, [call("a", &a, "Drop the data"), call("b", &b, "Empty the scratch folder"), result("a")].join("\n")).unwrap();
        let (v, at) = about_prompt(&end, &main, &None);
        assert_eq!((v["cmd"].as_str(), grown(&at)), (Some(b.as_str()), false));
        std::fs::write(&main, [call("b", &b, "Empty the scratch folder"), result("b")].join("\n") + &" ".repeat(500)).unwrap();
        assert!(grown(&at) && !grown(&None));
        // the same command twice is no doubt, but for what it is for
        std::fs::write(&main, [call("a", &a, "One"), call("b", &a, "Two")].join("\n")).unwrap();
        let v = about_prompt(&end, &main, &None).0;
        assert_eq!((v["cmd"].as_str(), v["for"].as_str()), (Some(a.as_str()), Some("")));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_ne!(about(&a, "", "", false)["key"], about(&b, "", "", false)["key"]);
    }

    #[test]
    fn a_long_command_says_what_is_left_out_and_keeps_its_end() {
        let cmd = format!("cat > f <<'E'\n{}E\nrm -rf /home/x/data", "a line that doesn't matter\n".repeat(2000));
        let v = about(&cmd, "", "This command requires approval", false);
        let all = v["cmd"].as_str().unwrap();
        assert!(all.contains("characters are left out here") && all.ends_with("rm -rf /home/x/data") && all.chars().count() < CMD_HEAD + CMD_TAIL + 100);
        assert_eq!((v["lines"].as_u64(), v["look"].clone()), (Some(2003), json!(["rm -rf /home/x/data"])));
    }

    #[test]
    fn every_line_that_deletes_is_shown_or_counted() {
        let look = |c: &str| delete_lines(c, "");
        // two in one quoted script; what the script is given to stands above them
        let far = format!("con.sh box '{} N=/a/b; rm -rf $N/segment; sleep 1; rm -f /tmp/tsc.pid; ls'", "echo hello; ".repeat(30));
        assert_eq!(look(&far), ["con.sh box 'echo hello", "  N=/a/b", "  rm -rf $N/segment", "  rm -f /tmp/tsc.pid"]);
        // an apostrophe in a comment or in a here-document hides nothing
        let pad = "echo a short line\n".repeat(25);
        assert_eq!(look(&format!("# don't keep the old build\nrm -rf /tmp/a\n{pad}rm -rf /home/x/data")), ["rm -rf /tmp/a", "rm -rf /home/x/data"]);
        assert_eq!(look(&format!("cat > f <<EOF\nit doesn't\nEOF\nrm -rf /tmp/a\n{pad}rm -rf /home/x/data")), ["rm -rf /tmp/a", "rm -rf /home/x/data"]);
        assert_eq!(look(&format!("echo it isn't so\nrm -rf /tmp/a\n{pad}rm -rf /home/x/data")).iter().filter(|l| l.contains("rm -rf")).count(), 2);
        assert_eq!(look("ssh box <<'EOF'\ncd /srv\nrm -rf old\nEOF\nls"), ["ssh box <<'EOF'", "  cd /srv", "  rm -rf old"]);
        // other ways to delete, and what picks the files
        assert_eq!(look("rm -f a.txt; find / -name core | xargs rm; ls"), ["rm -f a.txt", "find / -name core | xargs rm"]);
        assert_eq!(look("find /x -delete; \\rm -rf /y; case $1 in clean)rm -rf /z;; esac; git clean -fd; rsync -a --delete /a /b"),
            ["find /x -delete", "\\rm -rf /y", "case $1 in clean)rm -rf /z", "git clean -fd", "rsync -a --delete /a /b"]);
        assert_eq!(look("git -C /home/x/app clean -fdx; git status; make clean"), ["git -C /home/x/app clean -fdx"]);
        assert_eq!(look("rm -f a.txt; python3 - <<E\np.unlink()\nrun([\"rm\", \"-rf\", d])\nE").len(), 4);
        assert_eq!(look("ls /q/* | while read f; do rm \"$f\"; done"), ["ls /q/* | while read f", "rm \"$f\""]);
        assert_eq!(look("printf 'cd /x\\nrm -rf y\\n' | sh"), ["printf 'cd /x\\nrm -rf y\\n' | sh"]);
        assert!(look("echo farm; ls form rm.txt; charm x; echo --deleted; confirm y").is_empty());
        // all of them counted, how long the line may be
        for n in [7, 30, 200] {
            let many = (0..n).map(|k| format!("rm f{k}")).collect::<Vec<_>>();
            for cmd in [many.join("; "), many.join("\n"), format!("sh -c '{}'", many.join(" ; ")), format!("x {}", many.join(" | "))] {
                let got = look(&cmd);
                let left: usize = got.last().unwrap().strip_prefix("… and ").map_or(0, |l| l.split(' ').next().unwrap().parse().unwrap());
                assert_eq!(got.iter().map(|l| count(l)).sum::<usize>() + left, n, "{got:?}");
            }
        }
    }

    #[test]
    fn a_delete_comes_with_the_folder_it_is_in() {
        let look = |c: &str| delete_lines(c, "");
        assert_eq!(look("(cd web && npm run build); rm -rf dist"), ["rm -rf dist"]);
        assert_eq!(look("(cd web && rm -rf dist)"), ["cd web", "rm -rf dist)"]);
        assert_eq!(look("cd /home/x/work; rm -rf \"build\""), ["cd /home/x/work", "rm -rf \"build\""]);
        assert_eq!(look("cd /home/x/work; rm -rf 2025-logs"), ["cd /home/x/work", "rm -rf 2025-logs"]);
        assert_eq!(look("if cd /home/x; then rm -rf a; fi"), ["cd /home/x", "rm -rf a"]);
        assert_eq!(look("cd /q; cd /home/x; cd work; rm -rf build"), ["cd /home/x", "cd work", "rm -rf build"]);
        assert_eq!(look("cd /x; find . -name '*.o' | xargs rm -f"), ["cd /x", "find . -name '*.o' | xargs rm -f"]);
        assert_eq!(look("cd /x; D=out; rm -rf $D; rm -rf /tmp/z 2>/dev/null"), ["cd /x", "D=out", "rm -rf $D", "rm -rf /tmp/z 2>/dev/null"]);
        // the folder of another script, or one it left again
        assert_eq!(look("cd /home/x/app\ncat > run.sh <<'EOF'\ncd /srv/other\nmake\nEOF\nrm -rf build"), ["cd /home/x/app", "rm -rf build"]);
        assert_eq!(look("bash -c '\ncd web\nmake'\nrm -rf build"), ["rm -rf build"]);
        assert_eq!(look("cd /q; pushd web; npm run build; popd; rm -rf dist"), ["cd /q", "rm -rf dist"]);
        // the folder does not matter
        assert_eq!(look("cd /x; D=/out; rm -rf $D /tmp/z ~/q 2>/dev/null"), ["D=/out", "rm -rf $D /tmp/z ~/q 2>/dev/null"]);
    }

    #[test]
    fn only_the_lines_about_deleting_are_shown() {
        let look = |c: &str, w: &str| delete_lines(c, w);
        // the variable's line comes with it, and what that one is made of
        let cmd = "B=/tmp/b; O=$B/out; mkdir -p $O && for f in a b; do echo $f > $O/$f; done\nrm -rf $O/* 2>/dev/null; ls | wc -l";
        assert_eq!(look(cmd, "Dangerous rm operation on possibly-empty variable path: $O/* in `rm -rf $O/*` (use a literal path)"), ["B=/tmp/b", "O=$B/out", "rm -rf $O/* 2>/dev/null"]);
        // no name given: every one that deletes
        assert_eq!(look("rm a; x && rm b", "This shell -c script runs rm and could not be checked"), ["rm a", "rm b"]);
        assert_eq!(look("cd /a; cd /b; rm c", ""), ["cd /b", "rm c"]);
        // set in a function
        assert_eq!(look("S=/t; mk(){ d=$S/$2; rm -rf $d; }; mk a b", "`rm -rf $d`"), ["S=/t", "d=$S/$2", "rm -rf $d"]);
        // asked for another reason: what deletes is there all the same
        assert_eq!(look("rm a", "This command needs the network"), ["rm a"]);
        assert!(look("ls; farm x; echo $(date; id)", "").is_empty());
        // quotes, $( ) and 2>&1 are not cut open; a long line shows the part that deletes
        let cuts: Vec<String> = split_shell("a 2>&1 | b $(c; d | e) 'x;y' \"p&&q\" & f \\; g || h \\\n i").into_iter().map(|p| p.text).collect();
        assert_eq!(cuts, ["a 2>&1 | b $(c; d | e) 'x;y' \"p&&q\"", "f \\; g", "h i"]);
        let long = format!("sh -c \"{} rm -rf /q/z {}\"", "a ".repeat(300), "b ".repeat(300));
        let got = look(&long, "rm");
        assert!(got.len() == 1 && got[0].contains("rm -rf /q/z") && got[0].starts_with('…') && got[0].chars().count() <= MAX_LINE + 102);
        // many: the first few, and how many more
        let many = (0..9).map(|n| format!("rm f{n}")).collect::<Vec<_>>().join("; ");
        assert_eq!(look(&many, "rm").last().unwrap(), "… and 3 more that delete: see the whole command");
        // a yes is for all of it: the others are there too, and the named one always
        assert_eq!(look("rm -f a; rm -rf $o/*", "`rm -rf $o/*`"), ["rm -f a", "rm -rf $o/*"]);
        assert!(look(&many, "Dangerous rm operation on 'f8'").contains(&"rm f8".to_string()));
        // odd input does not panic
        for odd in ["", "'", "\\", "$(", "rm", "rm ", "a\\\n", "é rm \u{3000}ü", "$ $( ) ) ( rm x", "a <<", "a <<'", "a <<E", "a <<E\nrm", "#", "# rm", "<<<", "cat <<A <<B\n1\nA\nrm x\nB\nrm y"] {
            look(odd, "rm");
        }
    }
}
