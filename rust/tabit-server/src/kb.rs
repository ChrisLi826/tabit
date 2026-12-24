//! The knowledge base view (`/kb`): a folder of Markdown notes that link to
//! each other with `[[name]]`, as Obsidian keeps them. Read only: an index
//! (titles, tags, links both ways), one note as HTML, search, and a pull
//! from its git remote. No AI and no tokens anywhere here.

use crate::routes::{expand_tilde, html_escape};
use pulldown_cmark::{html, CowStr, Event, LinkType, Options, Parser, Tag, TagEnd};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, UNIX_EPOCH};

/// Bigger folders and files than any set of notes: not read.
const MAX_NOTES: usize = 20_000;
pub(crate) const MAX_NOTE_BYTES: u64 = 2 * 1024 * 1024;
/// How many backlinks come with the line they are in.
const MAX_BACK: usize = 60;
const MAX_HITS: usize = 60;
/// The index is not looked over again more often than this.
const FRESH: Duration = Duration::from_secs(2);

#[derive(Debug, Clone)]
struct Note {
    /// Below the root, with "/": `learnings/a.md`.
    path: String,
    title: String,
    tags: Vec<String>,
    mtime: i64,
    size: u64,
    /// Link targets as written, each once.
    links: Vec<String>,
}

#[derive(Default)]
struct Index {
    root: PathBuf,
    notes: Vec<Note>,
    /// Lower-case path without `.md`, and lower-case file name without it.
    by_path: HashMap<String, usize>,
    by_name: HashMap<String, Vec<usize>>,
    out: Vec<Vec<usize>>,
    back: Vec<Vec<usize>>,
    missing: Vec<usize>,
    looked: Option<Instant>,
}

#[derive(Default)]
pub struct Kb {
    index: Mutex<Index>,
}

/// The folder in use: the user's own choice, else one that is there
/// already, else the place tabit suggests.
pub fn folder(settings: &Map<String, Value>) -> PathBuf {
    let own = settings.get("kb_dir").and_then(|v| v.as_str()).unwrap_or("").trim();
    if own.is_empty() {
        suggested()
    } else {
        expand_tilde(own)
    }
}

pub fn suggested() -> PathBuf {
    let old = expand_tilde("~/knowledge-base");
    if old.is_dir() {
        old
    } else {
        expand_tilde("~/tabit-kb")
    }
}

/// Why this folder cannot be the notes' folder, or None.
pub fn folder_problem(dir: &Path) -> Option<&'static str> {
    if !dir.is_absolute() || dir.components().any(|c| c == Component::ParentDir) {
        return Some("give a full path, like ~/notes");
    }
    problem_in(&expand_tilde("~"), dir)
}

fn problem_in(home: &Path, dir: &Path) -> Option<&'static str> {
    // of a folder that is still to be made: the real place of what is there
    let real = |p: &Path| {
        let there = p.ancestors().find_map(|a| Some((a, fs::canonicalize(a).ok()?)));
        there.map_or(p.to_path_buf(), |(a, r)| p.strip_prefix(a).map_or(r.clone(), |rest| r.join(rest)))
    };
    // everything in it can be read on the phone
    let (home, dir) = (real(home), real(dir));
    if home.starts_with(&dir) {
        return Some("that is your whole home folder: pick one that holds only notes");
    }
    let Ok(below) = dir.strip_prefix(&home) else {
        return Some("pick a folder inside your home folder");
    };
    let hidden = below.components().any(|c| c.as_os_str().to_string_lossy().starts_with('.'));
    hidden.then_some("a hidden folder may hold keys: pick another one")
}

/// (YAML front matter, the rest).
fn split_front(text: &str) -> (&str, &str) {
    let t = text.strip_prefix('\u{feff}').unwrap_or(text);
    if let Some(after) = t.strip_prefix("---\n") {
        if let Some(end) = after.find("\n---\n") {
            return (&after[..end], &after[end + 5..]);
        }
        if let Some(front) = after.strip_suffix("\n---") {
            return (front, "");
        }
    }
    ("", t)
}

/// Windows ends its lines with two signs: here it is one.
fn read_text(path: &Path) -> Option<String> {
    let b = fs::read(path).ok()?;
    let s = String::from_utf8_lossy(&b);
    Some(if s.contains('\r') { s.replace("\r\n", "\n") } else { s.into_owned() })
}

fn unquote(s: &str) -> &str {
    let s = s.trim();
    for q in ['"', '\''] {
        if let Some(x) = s.strip_prefix(q).and_then(|x| x.strip_suffix(q)) {
            return x;
        }
    }
    s
}

/// The simple part of YAML that notes use: `key: value`, `key: [a, b]` and
/// a list of `- a` lines below its key. Deeper things stay as text.
fn props(front: &str) -> Vec<(String, Vec<String>)> {
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    for line in front.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if let Some(item) = t.strip_prefix("- ") {
            if let Some((_, v)) = out.last_mut() {
                v.push(unquote(item).to_string());
            }
            continue;
        }
        let Some((k, v)) = line.split_once(':').filter(|(k, _)| !line.starts_with([' ', '\t']) && !k.trim().is_empty()) else {
            // more of the value above
            if let Some((_, v)) = out.last_mut() {
                match v.last_mut() {
                    Some(l) => {
                        l.push(' ');
                        l.push_str(t);
                    }
                    None => v.push(t.to_string()),
                }
            }
            continue;
        };
        let v = v.trim();
        let list = v.strip_prefix('[').and_then(|x| x.strip_suffix(']')).filter(|_| !v.starts_with("[["));
        let vals = match list {
            // [[a]] inside a list has brackets of its own, never a comma
            Some(l) => l.split(',').map(unquote).filter(|x| !x.is_empty()).map(str::to_string).collect(),
            None if v.is_empty() || v == ">" || v == "|" => Vec::new(),
            None => vec![unquote(v).to_string()],
        };
        out.push((k.trim().to_string(), vals));
    }
    out
}

fn prop<'a>(p: &'a [(String, Vec<String>)], key: &str) -> &'a [String] {
    p.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v.as_slice()).unwrap_or_default()
}

fn options() -> Options {
    Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS | Options::ENABLE_WIKILINKS
}

fn wiki_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\[\[([^\[\]|\n]+)(?:\|([^\[\]\n]*))?\]\]").unwrap())
}

/// `[words](file.md)`, to find the line a link is in.
fn file_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\[[^\]]*\]\(\s*<?([^)>#?]+\.(?:md|markdown))").unwrap())
}

/// `https:`, `mailto:` and the like: not a file here.
fn has_scheme(s: &str) -> bool {
    s.starts_with("//")
        || s.split_once(':').is_some_and(|(a, _)| {
            a.len() > 1 && a.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) && a.chars().all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
        })
}

fn pct(s: &str) -> String {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(b.len()), 0);
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())).flatten();
        match hex {
            Some(v) => {
                out.push(v);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A relative link of the note in `dir` as a path below the root; None when
/// it leaves the root.
fn join_rel(dir: &str, link: &str) -> Option<String> {
    let mut parts: Vec<&str> = if link.starts_with('/') { Vec::new() } else { dir.split('/').filter(|p| !p.is_empty()).collect() };
    for p in link.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            p => parts.push(p),
        }
    }
    Some(parts.join("/"))
}

fn dir_of(path: &str) -> &str {
    path.rsplit_once('/').map(|(d, _)| d).unwrap_or("")
}

fn strip_md(s: &str) -> &str {
    s.strip_suffix(".md").or_else(|| s.strip_suffix(".markdown")).unwrap_or(s)
}

/// Every link target in a note: `[[x]]` in the text and in the front
/// matter, and `[text](x.md)`. Nothing from code blocks.
fn links_of(front: &str, body: &str) -> Vec<String> {
    let mut out: Vec<String> = wiki_re().captures_iter(front).map(|c| c[1].split('#').next().unwrap_or("").to_string()).collect();
    for ev in Parser::new_ext(body, options()) {
        if let Event::Start(Tag::Link { link_type, dest_url, .. }) = ev {
            let wiki = matches!(link_type, LinkType::WikiLink { .. });
            let file = dest_url.split(['#', '?']).next().unwrap_or("");
            if wiki {
                out.push(file.trim().trim_end_matches('\\').to_string());
            } else if !has_scheme(&dest_url) && (file.ends_with(".md") || file.ends_with(".markdown")) {
                out.push(format!("./{}", pct(file)));
            }
        }
    }
    out.retain(|x| !x.is_empty() && x != "./");
    let mut seen = std::collections::HashSet::new();
    out.retain(|x| seen.insert(x.clone()));
    out
}

fn read_note(path: String, text: &str, mtime: i64, size: u64) -> Note {
    let (front, body) = split_front(text);
    let p = props(front);
    let stem = strip_md(path.rsplit('/').next().unwrap_or(&path)).to_string();
    let heading = || body.lines().take(40).find_map(|l| l.strip_prefix("# ")).map(|h| h.trim().trim_end_matches('#').trim().to_string());
    let title = prop(&p, "title").first().cloned().filter(|t| !t.is_empty()).or_else(heading).filter(|t| !t.is_empty()).unwrap_or(stem);
    let mut tags: Vec<String> = prop(&p, "tags").iter().flat_map(|t| t.split([',', ' '])).map(|t| t.trim().trim_start_matches('#').to_string()).filter(|t| !t.is_empty()).collect();
    tags.dedup();
    Note { path, title, tags, mtime, size, links: links_of(front, body) }
}

/// The Markdown files below `root` (no hidden folders, no links to other
/// places), with their time and size.
/// Every note: path below `root`, time (ms), size.
pub fn files(root: &Path) -> Vec<(String, i64, u64)> {
    walk(root)
}

/// A file's time (ms) and size.
pub fn stamp(f: &Path) -> Option<(i64, u64)> {
    let md = fs::symlink_metadata(f).ok().filter(|m| m.is_file())?;
    let t = md.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as i64);
    Some((t, md.len()))
}

pub fn home() -> PathBuf {
    expand_tilde("~")
}

fn walk(root: &Path) -> Vec<(String, i64, u64)> {
    let (mut out, mut todo) = (Vec::new(), vec![(root.to_path_buf(), String::new(), 0)]);
    while let Some((dir, rel, depth)) = todo.pop() {
        for e in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let Ok(name) = e.file_name().into_string() else { continue };
            let Ok(kind) = e.file_type() else { continue };
            if name.starts_with('.') || name == "node_modules" || kind.is_symlink() {
                continue;
            }
            let rel = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
            if kind.is_dir() {
                if depth < 20 {
                    todo.push((e.path(), rel, depth + 1));
                }
            } else if name.ends_with(".md") || name.ends_with(".markdown") {
                let Some((t, size)) = stamp(&e.path()) else { continue };
                if size <= MAX_NOTE_BYTES && out.len() < MAX_NOTES {
                    out.push((rel, t, size));
                }
            }
        }
    }
    out.sort();
    out
}

impl Index {
    /// Look the folder over; read only what changed since the last look.
    fn look(&mut self, root: &Path) {
        if self.root != root {
            *self = Index { root: root.to_path_buf(), ..Index::default() };
        }
        if self.looked.is_some_and(|t| t.elapsed() < FRESH) {
            return;
        }
        let files = walk(root);
        let same = files.len() == self.notes.len() && files.iter().zip(&self.notes).all(|(f, n)| f.0 == n.path && f.1 == n.mtime && f.2 == n.size);
        if !same {
            let mut old: HashMap<String, Note> = std::mem::take(&mut self.notes).into_iter().map(|n| (n.path.clone(), n)).collect();
            self.notes = files
                .into_iter()
                .filter_map(|(path, mtime, size)| {
                    if let Some(n) = old.remove(&path).filter(|n| n.mtime == mtime && n.size == size) {
                        return Some(n);
                    }
                    let text = read_text(&root.join(&path))?;
                    Some(read_note(path, &text, mtime, size))
                })
                .collect();
            self.connect();
        }
        self.looked = Some(Instant::now());
    }

    fn connect(&mut self) {
        self.by_path.clear();
        self.by_name.clear();
        for (i, n) in self.notes.iter().enumerate() {
            let p = strip_md(&n.path).to_lowercase();
            self.by_name.entry(p.rsplit('/').next().unwrap_or(&p).to_string()).or_default().push(i);
            self.by_path.insert(p, i);
        }
        let n = self.notes.len();
        let (mut out, mut back, mut missing) = (vec![Vec::new(); n], vec![Vec::new(); n], vec![0; n]);
        for (i, note) in self.notes.iter().enumerate() {
            for l in &note.links {
                match self.resolve(&note.path, l) {
                    Some(j) if j != i && !out[i].contains(&j) => {
                        out[i].push(j);
                        back[j].push(i);
                    }
                    Some(_) => {}
                    None => missing[i] += 1,
                }
            }
        }
        (self.out, self.back, self.missing) = (out, back, missing);
    }

    /// The note a link written in `from` means: a path from the root or from
    /// that note, else a note of that name (in the same folder first, then
    /// the one nearest to the root).
    fn resolve(&self, from: &str, link: &str) -> Option<usize> {
        let link = link.split('#').next().unwrap_or("").trim().trim_end_matches('\\');
        let want = strip_md(link).to_lowercase();
        let here = dir_of(from).to_lowercase();
        if let Some(i) = join_rel(&here, &want).and_then(|p| self.by_path.get(&p)) {
            return Some(*i);
        }
        let bare = want.trim_start_matches("./").trim_start_matches('/');
        if bare.is_empty() {
            return None;
        }
        if let Some(i) = self.by_path.get(bare) {
            return Some(*i);
        }
        let name = bare.rsplit('/').next()?;
        let tail = format!("/{bare}");
        let depth = |i: &usize| (self.notes[*i].path.matches('/').count(), self.notes[*i].path.len());
        let hits = self.by_name.get(name)?;
        hits.iter().filter(|i| !bare.contains('/') || strip_md(&self.notes[**i].path).to_lowercase().ends_with(&tail)).min_by_key(|i| depth(i)).copied()
    }

    fn text(&self, i: usize) -> String {
        read_text(&self.root.join(&self.notes[i].path)).unwrap_or_default()
    }
}

fn anchor(text: &str) -> String {
    let mut out = String::new();
    for c in text.trim().to_lowercase().chars() {
        if c.is_alphanumeric() || c == '_' || c == '-' {
            out.push(c);
        } else if c == ' ' {
            out.push('-');
        }
    }
    out
}

fn note_link(ix: &Index, from: &str, link: &str, label: &str) -> String {
    let head = link.split_once('#').map(|(_, h)| anchor(h)).unwrap_or_default();
    if link.trim_start().starts_with('#') {
        return format!("<a class=\"h\" href=\"#\" data-h=\"{}\">{label}", html_escape(&head));
    }
    match ix.resolve(from, link) {
        Some(i) => format!("<a class=\"n\" href=\"#\" data-p=\"{}\" data-h=\"{}\">{label}", html_escape(&ix.notes[i].path), html_escape(&head)),
        None => format!("<a class=\"miss\" title=\"no note of this name\">{label}"),
    }
}

/// What a link without words of its own shows: the title of its note.
fn title_for(ix: &Index, from: &str, link: &str) -> Option<String> {
    if link.trim_start().starts_with('#') {
        return None;
    }
    let title = ix.notes[ix.resolve(from, link)?].title.clone();
    Some(link.split_once('#').map_or(title.clone(), |(_, h)| format!("{title} \u{203a} {h}")))
}

/// The body of a note as HTML. HTML written in the note is shown as text,
/// links open notes here or web pages in a new tab, pictures come from the
/// notes' folder only: nothing in a note runs or is fetched from elsewhere.
fn body_html(ix: &Index, from: &str, body: &str) -> String {
    let events: Vec<Event> = Parser::new_ext(body, options()).collect();
    let mut out: Vec<Event> = Vec::with_capacity(events.len());
    // a heading's own text, for its place in the page
    let text_from = |i: usize| {
        let mut t = String::new();
        for e in &events[i + 1..] {
            match e {
                Event::End(TagEnd::Heading(_)) => break,
                Event::Text(x) | Event::Code(x) => t.push_str(x),
                _ => {}
            }
        }
        anchor(&t)
    };
    let raw = |s: String| Event::Html(CowStr::from(s));
    let mut pictures = 0;
    let mut name = None; // of the note a bare `[[file-name]]` means
    for (i, ev) in events.iter().enumerate() {
        match ev {
            Event::Text(_) if name.is_some() => out.push(Event::Text(CowStr::from(name.take().unwrap_or_default()))),
            Event::Start(Tag::Image { .. }) if pictures > 0 => pictures += 1,
            Event::End(TagEnd::Image) => pictures -= 1,
            _ if pictures > 0 => {} // inside a picture: its alt text says it
            Event::Html(t) | Event::InlineHtml(t) => out.push(Event::Text(t.clone())),
            Event::Start(Tag::Heading { level, .. }) => out.push(raw(format!("<{level} data-a=\"{}\">", html_escape(&text_from(i))))),
            Event::Start(Tag::Link { link_type, dest_url, .. }) => {
                let wiki = matches!(link_type, LinkType::WikiLink { .. });
                let file = dest_url.split(['#', '?']).next().unwrap_or("");
                name = matches!(link_type, LinkType::WikiLink { has_pothole: false }).then(|| title_for(ix, from, dest_url)).flatten();
                let web = ["http://", "https://", "mailto:"].iter().any(|s| dest_url.to_ascii_lowercase().starts_with(s));
                out.push(raw(if wiki {
                    note_link(ix, from, dest_url, "")
                } else if web {
                    format!("<a href=\"{}\" target=\"_blank\" rel=\"noopener noreferrer\">", html_escape(dest_url))
                } else if let Some(h) = dest_url.strip_prefix('#') {
                    format!("<a class=\"h\" href=\"#\" data-h=\"{}\">", html_escape(&anchor(&pct(h))))
                } else if !has_scheme(dest_url) && (file.ends_with(".md") || file.ends_with(".markdown")) {
                    note_link(ix, from, &format!("./{}", pct(dest_url)), "")
                } else {
                    format!("<a class=\"miss\" title=\"{}\">", html_escape(dest_url))
                }));
            }
            Event::Start(Tag::Image { dest_url, .. }) => {
                pictures += 1;
                let mut alt = String::new();
                for e in &events[i + 1..] {
                    match e {
                        Event::End(TagEnd::Image) => break,
                        Event::Text(x) | Event::Code(x) | Event::Html(x) | Event::InlineHtml(x) => alt.push_str(x),
                        _ => {}
                    }
                }
                let alt = html_escape(&alt);
                let rel = (!has_scheme(dest_url)).then(|| join_rel(dir_of(from), &pct(dest_url))).flatten();
                out.push(raw(match rel {
                    Some(p) => format!("<img loading=\"lazy\" src=\"api/kb/file?p={}\" alt=\"{alt}\">", enc(&p)),
                    None => format!("<span class=\"miss\">[picture elsewhere: {alt}]</span>"),
                }));
            }
            other => out.push(other.clone()),
        }
    }
    let mut s = String::with_capacity(body.len() * 3 / 2);
    html::push_html(&mut s, out.into_iter());
    s
}

fn enc(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~/".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// One value of the front matter: `[[links]]` in it work too.
fn prop_html(ix: &Index, from: &str, v: &str) -> String {
    let (mut out, mut at) = (String::new(), 0);
    for c in wiki_re().captures_iter(v) {
        let m = c.get(0).unwrap();
        out.push_str(&html_escape(&v[at..m.start()]));
        let label = c.get(2).map(|x| x.as_str().to_string()).or_else(|| title_for(ix, from, &c[1])).unwrap_or_else(|| c[1].to_string());
        out.push_str(&note_link(ix, from, &c[1], &html_escape(&label)));
        out.push_str("</a>");
        at = m.end();
    }
    out + &html_escape(&v[at..])
}

/// At most `n` characters around byte `at` of a line.
fn around(line: &str, at: usize, n: usize) -> String {
    let before = line[..at.min(line.len())].chars().count();
    let skip = before.saturating_sub(n / 3);
    let total = line.chars().count();
    let s: String = line.chars().skip(skip).take(n).collect();
    format!("{}{}{}", if skip > 0 { "\u{2026}" } else { "" }, s.trim(), if skip + n < total { "\u{2026}" } else { "" })
}

impl Kb {
    fn with<T>(&self, root: &Path, f: impl FnOnce(&Index) -> T) -> T {
        let mut ix = self.index.lock().unwrap_or_else(PoisonError::into_inner);
        ix.look(root);
        f(&ix)
    }

    /// Everything the page needs for its list, tags and graph.
    pub fn list(&self, root: &Path) -> Value {
        self.with(root, |ix| {
            let notes: Vec<Value> = ix
                .notes
                .iter()
                .enumerate()
                .map(|(i, n)| json!({ "p": n.path, "t": n.title, "g": n.tags, "m": n.mtime / 1000, "o": ix.out[i], "x": ix.missing[i] }))
                .collect();
            let name = ix.root.file_name().and_then(|n| n.to_str()).unwrap_or("notes");
            json!({ "name": name, "notes": notes })
        })
    }

    pub fn note(&self, root: &Path, path: &str) -> Option<Value> {
        self.with(root, |ix| {
            let i = ix.notes.iter().position(|n| n.path == path)?;
            let text = ix.text(i);
            let (front, body) = split_front(&text);
            let shown: Vec<Value> = props(front)
                .iter()
                .filter(|(k, v)| !v.is_empty() && !k.eq_ignore_ascii_case("title") && !k.eq_ignore_ascii_case("tags"))
                .map(|(k, v)| json!([k, v.iter().map(|x| prop_html(ix, path, x)).collect::<Vec<_>>().join(", ")]))
                .collect();
            let back: Vec<Value> = ix.back[i]
                .iter()
                .take(MAX_BACK)
                .map(|&j| {
                    let from = &ix.notes[j];
                    let text = ix.text(j);
                    let line = text.lines().find_map(|l| {
                        let here = |link: &str| ix.resolve(&from.path, link) == Some(i);
                        let wiki = wiki_re().captures_iter(l).find(|c| here(&c[1]));
                        let at = wiki.or_else(|| file_re().captures_iter(l).find(|c| here(&format!("./{}", pct(&c[1])))));
                        at.map(|c| around(l, c.get(0).unwrap().start(), 160))
                    });
                    json!({ "p": from.path, "s": line.unwrap_or_default() })
                })
                .collect();
            Some(json!({ "p": path, "html": body_html(ix, path, body), "props": shown, "back": back, "more": ix.back[i].len().saturating_sub(MAX_BACK) }))
        })
    }

    /// The pages that sort the other notes by topic (tagged `moc`, or in a
    /// folder `topics`), each with its headings and the notes named below them.
    pub fn topics(&self, root: &Path) -> Value {
        self.with(root, |ix| {
            let page = |n: &Note| (n.path.starts_with("topics/") || n.tags.iter().any(|t| t.eq_ignore_ascii_case("moc"))) && !is_index(&n.path);
            let pages = (0..ix.notes.len()).filter(|&i| page(&ix.notes[i])).map(|i| {
                let (from, text) = (&ix.notes[i], ix.text(i));
                let mut parts: Vec<(String, Vec<&str>)> = vec![(String::new(), Vec::new())];
                let (mut head, mut seen) = (None, HashSet::new());
                for ev in Parser::new_ext(split_front(&text).1, options()) {
                    match ev {
                        Event::Start(Tag::Heading { .. }) => head = Some(String::new()),
                        Event::End(TagEnd::Heading(_)) => parts.push((head.take().unwrap_or_default(), Vec::new())),
                        Event::Text(t) | Event::Code(t) => {
                            if let Some(h) = &mut head {
                                h.push_str(&t);
                            }
                        }
                        Event::Start(Tag::Link { link_type, dest_url, .. }) => {
                            let link = if matches!(link_type, LinkType::WikiLink { .. }) { dest_url.to_string() } else { format!("./{}", pct(&dest_url)) };
                            let to = (!has_scheme(&dest_url)).then(|| ix.resolve(&from.path, &link)).flatten().filter(|&j| j != i);
                            if let Some(j) = to.filter(|j| seen.insert((parts.len(), *j))) {
                                parts.last_mut().unwrap().1.push(&ix.notes[j].path);
                            }
                        }
                        _ => {}
                    }
                }
                let parts: Vec<Value> = parts.into_iter().filter(|(_, o)| !o.is_empty()).map(|(h, o)| json!({ "h": h, "o": o })).collect();
                json!({ "p": from.path, "parts": parts })
            });
            Value::Array(pages.collect())
        })
    }

    /// The notes that fit `q` best. A word says more the fewer notes hold it
    /// (BM25), and most in a title; a missing word puts a note lower, it does
    /// not hide it. `"a phrase"`, `-not`, `tag:x` and `path:x` work too.
    pub fn search(&self, root: &Path, q: &str) -> Value {
        let ask = Ask::of(q);
        if ask.words.is_empty() && ask.phrases.is_empty() && ask.tags.is_empty() && ask.paths.is_empty() {
            return json!({ "hits": [], "all": 0 });
        }
        // a copy of what is needed: reading every file must not hold the lock
        let mut notes: Vec<(String, String, Vec<String>, i64)> =
            self.with(root, |ix| ix.notes.iter().map(|n| (n.path.clone(), n.title.to_lowercase(), n.tags.iter().map(|t| t.to_lowercase()).collect(), n.mtime)).collect());
        notes.retain(|(p, _, tags, _)| {
            let p = p.to_lowercase();
            ask.paths.iter().all(|x| p.contains(x)) && ask.tags.iter().all(|x| tags.iter().any(|t| t == x || t.starts_with(&format!("{x}/"))))
        });
        let texts: Vec<String> = notes.iter().map(|n| read_text(&root.join(&n.0)).unwrap_or_default()).collect();
        let lows: Vec<String> = texts.iter().map(|t| t.to_lowercase()).collect();
        let keep: Vec<usize> = (0..notes.len())
            .filter(|&i| {
                let holds = |x: &String| lows[i].contains(x) || notes[i].1.contains(x);
                ask.phrases.iter().all(holds) && !ask.not.iter().any(holds)
            })
            .collect();
        // a word nobody wrote is likely a slip: take the nearest one there is
        let mut words = ask.words.clone();
        let mut fixed = serde_json::Map::new();
        for w in &mut words {
            let known = keep.iter().any(|&i| lows[i].contains(w.as_str()) || notes[i].1.contains(w.as_str()) || notes[i].0.to_lowercase().contains(w.as_str()));
            if !known {
                if let Some(better) = nearest_word(w, keep.iter().map(|&i| lows[i].as_str())) {
                    fixed.insert(w.clone(), json!(better));
                    *w = better;
                }
            }
        }
        let count = keep.len() as f64;
        let long = keep.iter().map(|&i| lows[i].len() as f64).sum::<f64>() / count.max(1.0);
        // per word: how often in the text, and whether in the title / name / tags
        let mut rows: Vec<(usize, Vec<(f64, f64)>)> = Vec::with_capacity(keep.len());
        let mut held = vec![0.0; words.len()];
        for &i in &keep {
            let (path, title, tags, _) = &notes[i];
            let name = path.to_lowercase();
            let row: Vec<(f64, f64)> = words
                .iter()
                .enumerate()
                .map(|(k, w)| {
                    let (text, head) = (times(&lows[i], w), times(title, w).min(1.0) * 3.0 + times(&name, w).min(1.0) * 0.4 + f64::from(tags.iter().any(|t| t == w)));
                    held[k] += (text + head).min(1.0);
                    (text, head)
                })
                .collect();
            rows.push((i, row));
        }
        let rare: Vec<f64> = held.iter().map(|h| (1.0 + (count - h + 0.5) / (h + 0.5)).ln()).collect();
        let all_rare: f64 = rare.iter().sum();
        let mut hits: Vec<(f64, f64, usize)> = rows
            .into_iter()
            .map(|(i, row)| {
                let size = 0.15 + 0.85 * lows[i].len() as f64 / long;
                let (mut score, mut have) = (0.0, 0.0);
                for (k, (text, head)) in row.iter().enumerate() {
                    if text + head > 0.0 {
                        have += rare[k];
                        score += rare[k] * (2.2 * text / (text + 1.2 * size) + head);
                    }
                }
                let share = if words.is_empty() { 1.0 } else { have / all_rare };
                (score * share.powi(3), share, i)
            })
            .filter(|(_, share, _)| *share > 0.0)
            .collect();
        // with a note that has it all, one with less than half is only noise
        if hits.iter().any(|h| h.1 > 0.999) {
            hits.retain(|h| h.1 >= 0.5);
        }
        let all = hits.len();
        hits.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| notes[b.2].3.cmp(&notes[a.2].3)).then_with(|| notes[b.2].0.cmp(&notes[a.2].0)));
        hits.truncate(MAX_HITS);
        let see: Vec<(String, f64)> = words.iter().cloned().zip(rare.iter().copied()).chain(ask.phrases.iter().map(|p| (p.clone(), 3.0))).collect();
        let hits: Vec<Value> = hits
            .into_iter()
            .map(|(_, _, i)| {
                let (line, head) = best_line(split_front(&texts[i]).1, &see);
                json!({ "p": notes[i].0, "s": line, "h": head })
            })
            .collect();
        json!({ "all": all, "hits": hits, "words": see.iter().map(|(w, _)| w).collect::<Vec<_>>(), "fixed": fixed })
    }
}

/// What was typed into the search box.
#[derive(Default)]
struct Ask {
    words: Vec<String>,
    phrases: Vec<String>,
    not: Vec<String>,
    tags: Vec<String>,
    paths: Vec<String>,
}

impl Ask {
    fn of(q: &str) -> Self {
        let mut a = Self::default();
        // quotes first: an odd one at the end is still being typed
        for (k, part) in q.to_lowercase().replace(['\u{201c}', '\u{201d}'], "\"").split('"').enumerate() {
            if k % 2 == 1 && !part.trim().is_empty() {
                a.phrases.push(part.trim().to_string());
                continue;
            }
            for w in part.split_whitespace() {
                let rest = |key: &str| w.strip_prefix(key).map(|x| x.trim_start_matches('#').to_string());
                if let Some(t) = rest("tag:").or_else(|| w.strip_prefix('#').map(str::to_string)) {
                    a.tags.extend(Some(t).filter(|t| !t.is_empty()));
                } else if let Some(p) = rest("path:") {
                    a.paths.extend(Some(p).filter(|p| !p.is_empty()));
                } else if let Some(n) = w.strip_prefix('-').filter(|n| n.chars().next().is_some_and(char::is_alphanumeric)) {
                    a.not.push(n.to_string());
                } else {
                    a.words.extend(terms(w));
                }
            }
        }
        let mut seen = HashSet::new();
        a.words.retain(|w| seen.insert(w.clone()));
        a.words.truncate(24);
        a
    }
}

/// Chinese has no spaces: a long run of it is asked for in pairs of signs, so
/// that the same words in another order are found too. The rest stays whole.
fn terms(w: &str) -> Vec<String> {
    let signs: Vec<char> = w.chars().collect();
    let wide = |c: &char| !c.is_ascii() && c.is_alphanumeric() && !c.is_lowercase() && !c.is_uppercase();
    if !signs.iter().any(wide) {
        return vec![w.to_string()];
    }
    let mut out = Vec::new();
    for run in signs.chunk_by(|a, b| wide(a) == wide(b)) {
        if wide(&run[0]) && run.len() > 2 {
            out.extend(run.windows(2).map(|p| p.iter().collect::<String>()));
        } else if run.iter().any(|c| c.is_alphanumeric()) {
            out.push(run.iter().collect());
        }
    }
    out
}

/// How often `w` is in `text`: a word of its own counts whole, the start of a
/// longer one a little less, a piece from the middle of one least.
fn times(text: &str, w: &str) -> f64 {
    let letter = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric());
    let plain = w.is_ascii();
    text.match_indices(w)
        .take(40)
        .map(|(at, _)| match (plain && letter(text[..at].chars().next_back()), plain && letter(text[at + w.len()..].chars().next())) {
            (false, false) => 1.0,
            (false, true) => 0.5,
            _ => 0.05,
        })
        .sum()
}

/// The word in the notes that is one slip away from `w` (two in a long word),
/// the most used one.
fn nearest_word<'a>(w: &str, texts: impl Iterator<Item = &'a str>) -> Option<String> {
    if w.len() < 4 || !w.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    let far = if w.len() >= 8 { 2 } else { 1 };
    let mut found: HashMap<&str, usize> = HashMap::new();
    for t in texts {
        for x in t.split(|c: char| !c.is_ascii_alphanumeric()) {
            if x.len().abs_diff(w.len()) <= far && x.len() > 3 {
                *found.entry(x).or_default() += 1;
            }
        }
    }
    let near = found.into_iter().filter_map(|(x, n)| Some((slips(w.as_bytes(), x.as_bytes(), far)?, n, x)));
    near.min_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)).then(a.2.cmp(b.2))).map(|(_, _, x)| x.to_string())
}

/// Letters to add, drop, change or swap to make `a` into `b`, up to `most`.
fn slips(a: &[u8], b: &[u8], most: usize) -> Option<usize> {
    let mut rows = vec![(0..=b.len()).collect::<Vec<usize>>()];
    for i in 1..=a.len() {
        let mut row = vec![i];
        for j in 1..=b.len() {
            let mut d = (rows[i - 1][j] + 1).min(row[j - 1] + 1).min(rows[i - 1][j - 1] + usize::from(a[i - 1] != b[j - 1]));
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                d = d.min(rows[i - 2][j - 2] + 1);
            }
            row.push(d);
        }
        if row.iter().all(|d| *d > most) {
            return None;
        }
        rows.push(row);
    }
    Some(rows[a.len()][b.len()]).filter(|d| *d <= most)
}

/// The line that says the most of the words, and the heading it is under.
fn best_line(body: &str, words: &[(String, f64)]) -> (String, String) {
    let (mut best, mut head, mut code) = ((0.0, "", String::new()), String::new(), false);
    for l in body.lines() {
        if l.trim_start().starts_with("```") {
            code = !code;
        }
        let title = if code { None } else { l.trim_start_matches('#').strip_prefix(' ').filter(|_| l.starts_with('#')) };
        if let Some(t) = title {
            head = t.trim().trim_end_matches('#').trim().to_string();
        }
        let low = l.to_lowercase();
        let has: f64 = words.iter().filter(|(w, _)| low.contains(w.as_str())).map(|(_, r)| r).sum();
        // a heading is told anyway: a line below it that says the same is better
        let has = if title.is_some() { has * 0.95 } else { has };
        if has > best.0 {
            best = (has, l, head.clone());
        }
    }
    if best.0 == 0.0 {
        return (String::new(), String::new());
    }
    let low = best.1.to_lowercase();
    let at = words.iter().filter_map(|(w, _)| low.find(w.as_str())).min().unwrap_or(0);
    // lower-case letters can be longer: stay on a letter's edge
    let at = (0..=at.min(best.1.len())).rev().find(|k| best.1.is_char_boundary(*k)).unwrap_or(0);
    (around(best.1, at, 180), best.2)
}

/// What a page that writes gets back: a code and words for the user.
pub type Refused = (u16, String);

fn mark(t: (i64, u64)) -> String {
    format!("{}-{}", t.0, t.1)
}

impl Kb {
    /// A note's own text, to write in, and the mark that says which one it was.
    pub fn raw(&self, root: &Path, path: &str) -> Result<Value, Refused> {
        let f = self.file_of(root, path)?;
        let gone = || (404, "that note is not here any more".to_string());
        let have = mark(stamp(&f).ok_or_else(gone)?);
        let text = String::from_utf8(fs::read(&f).map_err(|_| gone())?).map_err(|_| (409, "this file is not plain text (UTF-8): it can only be read here".to_string()))?;
        Ok(json!({ "p": path, "text": text.replace("\r\n", "\n"), "have": have }))
    }

    /// Only what the list shows can be written: never a path from outside.
    fn file_of(&self, root: &Path, path: &str) -> Result<PathBuf, Refused> {
        let known = self.with(root, |ix| ix.notes.iter().any(|n| n.path == path));
        if known { Ok(root.join(path)) } else { Err((404, "that note is not here any more".into())) }
    }

    /// Write a note, unless somebody else did since `have`.
    pub fn save(&self, root: &Path, path: &str, text: &str, have: &str) -> Result<Value, Refused> {
        let f = self.file_of(root, path)?;
        if stamp(&f).map(mark).as_deref() != Some(have) {
            return Err((409, "this note was changed by someone else meanwhile".into()));
        }
        let old = fs::read(&f).unwrap_or_default();
        let text = if old.windows(2).any(|w| w == b"\r\n") { text.replace("\r\n", "\n").replace('\n', "\r\n") } else { text.to_string() };
        self.put(&f, &text)?;
        Ok(json!({ "p": path, "have": stamp(&f).map(mark) }))
    }

    /// A whole file or none of it, with the rights the old one had.
    fn put(&self, f: &Path, text: &str) -> Result<(), Refused> {
        if text.len() as u64 > MAX_NOTE_BYTES || text.contains('\0') {
            return Err((413, "too long for a note".into()));
        }
        let name = f.file_name().and_then(|n| n.to_str()).unwrap_or("note.md");
        let tmp = f.with_file_name(format!(".{name}.tabit-new"));
        let done = fs::write(&tmp, text).and_then(|()| match fs::metadata(f) {
            Ok(m) => fs::set_permissions(&tmp, m.permissions()),
            Err(_) => Ok(()),
        });
        if let Err(e) = done.and_then(|()| fs::rename(&tmp, f)) {
            let _ = fs::remove_file(&tmp);
            return Err((500, format!("it could not be written: {e}")));
        }
        // the next look must see it, however soon it comes
        self.index.lock().unwrap_or_else(PoisonError::into_inner).looked = None;
        Ok(())
    }

    /// A new note in the folder `dir`, named and headed as its neighbours are.
    pub fn create(&self, root: &Path, dir: &str, title: &str, tags: &[String], body: &str, today: &str) -> Result<Value, Refused> {
        let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
        if title.is_empty() {
            return Err((400, "give it a title".into()));
        }
        let dir = dir.trim_matches('/');
        let (known, near) = self.with(root, |ix| {
            let below = format!("{dir}/");
            let known = dir.is_empty() || ix.notes.iter().any(|n| n.path.starts_with(&below));
            let mut near: Vec<(i64, String)> = ix.notes.iter().filter(|n| dir_of(&n.path) == dir && !is_index(&n.path)).map(|n| (n.mtime, n.path.clone())).collect();
            near.sort_by(|a, b| b.cmp(a));
            (known, near.into_iter().take(20).map(|(_, p)| p).collect::<Vec<_>>())
        });
        if !known {
            return Err((400, "that folder is not in your notes".into()));
        }
        let dated = near.iter().filter(|p| starts_with_date(p.rsplit('/').next().unwrap_or(p))).count() * 2 > near.len();
        let stem = if dated { format!("{today}-{}", slug(&title)) } else { slug(&title) };
        let at = |k: usize| root.join(dir).join(if k == 1 { format!("{stem}.md") } else { format!("{stem}-{k}.md") });
        let f = (1..100).map(at).find(|f| !f.exists()).ok_or((409, "there are many notes of that name already".to_string()))?;
        let heads: Vec<Vec<(String, Vec<String>)>> = near.iter().filter_map(|p| read_text(&root.join(p))).map(|t| props(split_front(&t).0)).collect();
        let text = format!("{}# {title}\n\n{}\n", front_like(&heads, &title, tags, today), body.trim());
        self.put(&f, &text)?;
        let path = f.strip_prefix(root).ok().and_then(|p| p.to_str()).unwrap_or_default().to_string();
        Ok(json!({ "p": path, "have": stamp(&f).map(mark) }))
    }
}

fn is_index(path: &str) -> bool {
    let n = path.rsplit('/').next().unwrap_or(path).to_lowercase();
    ["readme.md", "index.md", "agents.md", "claude.md"].contains(&n.as_str())
}

fn starts_with_date(name: &str) -> bool {
    let b = name.as_bytes();
    b.len() > 10 && b[..10].iter().enumerate().all(|(i, c)| if i == 4 || i == 7 { *c == b'-' } else { c.is_ascii_digit() })
}

/// A file name from a title, in any script.
fn slug(title: &str) -> String {
    let mut s = String::new();
    for c in title.to_lowercase().chars() {
        if c.is_alphanumeric() {
            s.push(c);
        } else if !s.is_empty() && !s.ends_with('-') {
            s.push('-');
        }
        if s.len() > 90 {
            break;
        }
    }
    let s = s.trim_matches('-');
    if s.is_empty() { "note".into() } else { s.into() }
}

/// The lines of facts on top, with the keys most neighbours have, where it is
/// clear what belongs there: the title, the tags, a day, or what they all say.
fn front_like(heads: &[Vec<(String, Vec<String>)>], title: &str, tags: &[String], today: &str) -> String {
    let safe = |s: &str| {
        let plain = s.chars().next().is_some_and(char::is_alphanumeric) && !s.contains(": ") && !s.contains(" #") && !s.ends_with(':');
        if plain { s.to_string() } else if s.contains('\'') { format!("\"{}\"", s.replace(['"', '\\'], "'")) } else { format!("'{s}'") }
    };
    let list = |t: &[String]| format!("[{}]", t.iter().map(|x| safe(&x.replace([',', '[', ']'], " "))).collect::<Vec<_>>().join(", "));
    let mut keys: Vec<&str> = Vec::new();
    for (k, _) in heads.iter().flatten() {
        let n = heads.iter().filter(|h| h.iter().any(|(x, _)| x == k)).count();
        if n * 2 > heads.len() && !keys.contains(&k.as_str()) {
            keys.push(k);
        }
    }
    if keys.is_empty() && !tags.is_empty() {
        keys = vec!["title", "date", "tags"];
    }
    let mut out = String::new();
    for k in keys {
        let same = || {
            let first = prop(&heads[0], k);
            (!first.is_empty() && heads.len() > 1 && heads.iter().all(|h| prop(h, k) == first)).then(|| if first.len() == 1 { safe(&first[0]) } else { list(first) })
        };
        let v = match k.to_lowercase().as_str() {
            "title" => Some(safe(title)),
            "tags" => Some(list(tags)),
            "date" | "created" | "updated" | "modified" | "last_updated" => Some(today.to_string()),
            // who wrote it: a person this time
            "source_agent" | "session_id" | "author" => None,
            _ => same(),
        };
        if let Some(v) = v {
            out += &format!("{k}: {v}\n");
        }
    }
    if out.is_empty() { out } else { format!("---\n{out}---\n\n") }
}

fn words_of(text: &str) -> HashSet<String> {
    let low = text.to_lowercase();
    let mut out = HashSet::new();
    for run in low.split(|c: char| !c.is_alphanumeric()) {
        let signs: Vec<char> = run.chars().collect();
        for part in signs.chunk_by(|a, b| a.is_ascii() == b.is_ascii()) {
            if part[0].is_ascii() {
                if part.len() > 2 {
                    out.insert(part.iter().collect());
                }
            } else {
                out.extend(part.windows(2).map(|w| w.iter().collect::<String>()));
            }
        }
    }
    out
}

/// The `n` notes that share the most with a talk: (path, title), the nearest
/// first. A word counts more the fewer notes hold it, and more in a title.
pub fn near(root: &Path, talk: &str, n: usize) -> Vec<(String, String)> {
    let said = words_of(talk);
    let mut found = Vec::new();
    let mut in_notes: HashMap<String, f64> = HashMap::new();
    for (path, t, size) in walk(root) {
        let Some(text) = read_text(&root.join(&path)) else { continue };
        let title = read_note(path.clone(), &text, t, size).title;
        let (all, head) = (words_of(&text), words_of(&format!("{path} {title}")));
        let both: Vec<(String, f64)> = said.iter().filter(|w| all.contains(*w) || head.contains(*w)).map(|w| (w.clone(), if head.contains(w) { 4.0 } else { 1.0 })).collect();
        for (w, _) in &both {
            *in_notes.entry(w.clone()).or_default() += 1.0;
        }
        found.push((path, title, both, all.len() as f64));
    }
    let count = found.len() as f64;
    let mut rows: Vec<(f64, String, String)> = found
        .into_iter()
        .map(|(p, title, both, len)| (both.iter().map(|(w, k)| k * (1.0 + count / in_notes[w]).ln()).sum::<f64>() / (50.0 + len).sqrt(), p, title))
        .filter(|r| r.0 > 0.0)
        .collect();
    rows.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    rows.into_iter().take(n).map(|(_, p, t)| (p, t)).collect()
}

/// A picture of the notes: its real place, only inside the root and never
/// in a hidden folder.
pub fn picture(root: &Path, rel: &str) -> Option<PathBuf> {
    let root = fs::canonicalize(root).ok()?;
    let real = fs::canonicalize(root.join(rel.trim_start_matches('/'))).ok()?;
    let below = real.strip_prefix(&root).ok()?;
    let hidden = below.components().any(|c| c.as_os_str().to_string_lossy().starts_with('.'));
    (!hidden && real.is_file()).then_some(real)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_near_a_talk() {
        let (d, _) = kb(&[
            ("lab/tp-link.md", "# The box in the lab\nA router with bad firmware.\n"),
            ("lab/camera.md", "# Camera\nThe camera in the lab has new firmware.\n"),
            ("home/tea.md", "# Tea\nGreen.\n"),
            ("home/wifi.md", "# 無線網路\n晚上三點會斷線。\n"),
        ]);
        let names = |q: &str, n: usize| near(&d, q, n).into_iter().map(|(p, _)| p).collect::<Vec<_>>();
        assert_eq!(names("why does the TP-Link router drop at 3?", 1), ["lab/tp-link.md"]);
        assert_eq!(names("半夜無線網路又斷線了", 9), ["home/wifi.md"]);
        assert_eq!(near(&d, "tea", 9), [("home/tea.md".to_string(), "Tea".to_string())]);
        assert!(near(&d, "zzz", 9).is_empty());
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_note_is_written_whole_and_never_over_someone_else() {
        let (d, kb) = kb(&[("a/x.md", "---\ntitle: X\n---\n\n# X\nold\n"), ("a/win.md", "# W\r\none\r\n")]);
        let got = kb.raw(&d, "a/x.md").unwrap();
        let have = got["have"].as_str().unwrap();
        assert!(got["text"].as_str().unwrap().ends_with("old\n"));
        let r = kb.save(&d, "a/x.md", "# New name\nnew [[win]]\n", have).unwrap();
        assert_eq!(kb.list(&d)["notes"][at(&kb.list(&d), "a/x.md")]["t"], "New name", "seen at once");
        // the old mark is no longer good: nothing is written
        assert_eq!(kb.save(&d, "a/x.md", "late", have).unwrap_err().0, 409);
        assert_eq!(fs::read_to_string(d.join("a/x.md")).unwrap(), "# New name\nnew [[win]]\n");
        assert!(kb.save(&d, "a/x.md", "again", r["have"].as_str().unwrap()).is_ok());
        // Windows keeps its line ends
        let w = kb.raw(&d, "a/win.md").unwrap();
        assert_eq!(w["text"], "# W\none\n");
        kb.save(&d, "a/win.md", "# W\ntwo\n", w["have"].as_str().unwrap()).unwrap();
        assert_eq!(fs::read(d.join("a/win.md")).unwrap(), b"# W\r\ntwo\r\n");
        for bad in ["../x.md", "/etc/passwd", "a/none.md", ".git/config", ""] {
            assert_eq!(kb.raw(&d, bad).unwrap_err().0, 404, "{bad}");
            assert_eq!(kb.save(&d, bad, "x", "0-0").unwrap_err().0, 404, "{bad}");
        }
        assert_eq!(fs::read_dir(d.join("a")).unwrap().count(), 2, "nothing is left behind");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_new_note_looks_like_its_neighbours() {
        let one = |t: &str, by: &str| format!("---\ntitle: {t}\ndate: 2026-12-01\ntags: [a]\nkind: lesson\nsource_agent: {by}\n---\n\n# {t}\n");
        let (d, kb) = kb(&[
            ("learnings/2026-12-01-one.md", &one("One", "claude")),
            ("learnings/2026-12-02-two.md", &one("Two", "codex")),
            ("plain/tea.md", "# Tea\n"),
        ]);
        let tags = ["Wi-Fi".to_string(), "家裡".to_string()];
        let r = kb.create(&d, "learnings", " Router:  why it drops ", &tags, "It is old.\n", "2026-12-23").unwrap();
        assert_eq!(r["p"], "learnings/2026-12-23-router-why-it-drops.md");
        let text = fs::read_to_string(d.join(r["p"].as_str().unwrap())).unwrap();
        assert_eq!(text, "---\ntitle: 'Router: why it drops'\ndate: 2026-12-23\ntags: [Wi-Fi, 家裡]\nkind: lesson\n---\n\n# Router: why it drops\n\nIt is old.\n");
        assert_eq!(kb.list(&d)["notes"][at(&kb.list(&d), r["p"].as_str().unwrap())]["g"], json!(["Wi-Fi", "家裡"]));
        // the same title again gets a name of its own
        assert_eq!(kb.create(&d, "learnings", "Router: why it drops", &[], "", "2026-12-23").unwrap()["p"], "learnings/2026-12-23-router-why-it-drops-2.md");
        // neighbours without facts and dates: neither has this one
        let r = kb.create(&d, "plain", "無線網路 怎麼設", &[], "x", "2026-12-23").unwrap();
        assert_eq!((r["p"].as_str().unwrap(), fs::read_to_string(d.join("plain/無線網路-怎麼設.md")).unwrap().as_str()), ("plain/無線網路-怎麼設.md", "# 無線網路 怎麼設\n\nx\n"));
        assert_eq!(kb.create(&d, "", "../../up", &[], "x", "2026-12-23").unwrap()["p"], "up.md");
        for bad in ["..", "../other", "none", ".git"] {
            assert_eq!(kb.create(&d, bad, "x", &[], "", "2026-12-23").unwrap_err().0, 400, "{bad}");
        }
        assert_eq!(kb.create(&d, "plain", "  ", &[], "", "2026-12-23").unwrap_err().0, 400);
        fs::remove_dir_all(&d).unwrap();
    }

    /// Read only: what `near` picks in `TABIT_KB` for the text in the file `TABIT_TALK`.
    #[test]
    #[ignore = "reads a real folder"]
    fn near_in_a_real_folder() {
        let t0 = std::time::Instant::now();
        let talk = fs::read_to_string(std::env::var("TABIT_TALK").unwrap()).unwrap();
        for (p, t) in near(Path::new(&std::env::var("TABIT_KB").unwrap()), &talk, 12) {
            println!("{p} -- {t}");
        }
        println!("{:?}", t0.elapsed());
    }

    fn kb(files: &[(&str, &str)]) -> (PathBuf, Kb) {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let k = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let d = std::env::temp_dir().join(format!("tabit-kb-{}-{k}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        for (p, t) in files {
            let f = d.join(p);
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(f, t).unwrap();
        }
        fs::create_dir_all(&d).unwrap();
        (d, Kb::default())
    }

    fn at(v: &Value, path: &str) -> usize {
        v["notes"].as_array().unwrap().iter().position(|n| n["p"] == path).unwrap_or_else(|| panic!("{path} in {v}"))
    }

    #[test]
    fn links_go_both_ways_and_code_is_no_link() {
        let (d, k) = kb(&[
            ("a.md", "---\ntitle: 'Note A'\ntags: [one, two-x]\nrelated:\n  - \"[[deep/c]]\"\n---\n# Head\nsee [[B]] and [[b|the b]] and [[nowhere]]\n\n```\n[[not-a-link]]\n```\n`[[nor-this]]`\n"),
            ("b.md", "# Title of B\n\nback to [a](a.md#head) and [web](https://x.example/a.md)\n"),
            ("deep/c.md", "no heading, [up](../a.md), [out](../../etc/x.md)\n"),
            ("deep/b.md", "another b\n"),
            (".git/hidden.md", "x"),
        ]);
        let v = k.list(&d);
        assert_eq!(v["notes"].as_array().unwrap().len(), 4, "{v}");
        let (a, b, c) = (at(&v, "a.md"), at(&v, "b.md"), at(&v, "deep/c.md"));
        let n = &v["notes"];
        assert_eq!((n[a]["t"].as_str(), n[b]["t"].as_str(), n[c]["t"].as_str()), (Some("Note A"), Some("Title of B"), Some("c")));
        assert_eq!(n[a]["g"], json!(["one", "two-x"]));
        assert_eq!(n[a]["o"], json!([c, b]));
        assert_eq!(n[a]["x"], 1, "only [[nowhere]] is missing");
        assert_eq!((&n[b]["o"], &n[c]["o"], &n[c]["x"]), (&json!([a]), &json!([a]), &json!(1)));
        let note = k.note(&d, "a.md").unwrap();
        // by path, not by number: the page's list can be older. And the line, also of a plain link
        assert_eq!(note["back"], json!([{ "p": "b.md", "s": "back to [a](a.md#head) and [web](https://x.example/a.md)" }, { "p": "deep/c.md", "s": "no heading, [up](../a.md), [out](../../etc/x.md)" }]));
        let h = note["html"].as_str().unwrap();
        assert!(h.contains("<h1 data-a=\"head\">Head</h1>"), "{h}");
        assert!(h.contains("data-p=\"b.md\" data-h=\"\">Title of B</a>") && h.contains(">the b</a>"), "{h}");
        assert!(h.contains("class=\"miss\"") && h.contains("[[not-a-link]]") && h.contains("<code>[[nor-this]]</code>"), "{h}");
        assert_eq!(note["props"][0][0], "related");
        assert!(note["props"][0][1].as_str().unwrap().contains("data-p=\"deep/c.md\""), "{note}");
        // a name in the same folder comes first
        fs::write(d.join("deep/d.md"), "[[b]]").unwrap();
        let k = Kb::default();
        let v = k.list(&d);
        assert_eq!(v["notes"][at(&v, "deep/d.md")]["o"], json!([at(&v, "deep/b.md")]));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn nothing_in_a_note_runs_or_leaves_the_folder() {
        let (d, k) = kb(&[(
            "x.md",
            "<script>alert(1)</script> <img src=x onerror=alert(2)>\n\n[j](javascript:alert(3)) [d](data:text/html,x) [f](file:///etc/passwd)\n\n\
             ![p\"><script>](https://evil.example/t.png) ![in \"q\"](pic/a%20b.png) ![up](../../secret.png)\n\n# <b>H\" onclick=\"x\n\n[[\"><img src=y>]]\n",
        )]);
        let h = k.note(&d, "x.md").unwrap()["html"].as_str().unwrap().to_string();
        for bad in ["<script", "<img src=x", "<img src=y", "href=\"javascript:", "href=\"data:", "href=\"file:", "src=\"https:", "onclick=\"x\"", "secret.png\""] {
            assert!(!h.contains(bad), "{bad} in {h}");
        }
        assert_eq!((h.matches("<span").count(), h.matches("</span>").count(), h.matches("<img ").count()), (2, 2, 1), "{h}");
        assert!(h.contains("[picture elsewhere: up]</span></p>") && h.contains("[picture elsewhere: p&quot;&gt;&lt;script&gt;]</span>"), "{h}");
        assert!(h.contains("src=\"api/kb/file?p=pic/a%20b.png\" alt=\"in &quot;q&quot;\">"), "{h}");
        assert!(k.note(&d, "../x.md").is_none() && k.note(&d, "/etc/passwd").is_none());
        fs::create_dir_all(d.join("pic")).unwrap();
        fs::create_dir_all(d.join(".git")).unwrap();
        fs::write(d.join("pic/a b.png"), "x").unwrap();
        fs::write(d.join(".git/k.png"), "x").unwrap();
        std::os::unix::fs::symlink("/etc/hostname", d.join("pic/out.png")).unwrap();
        assert!(picture(&d, "pic/a b.png").is_some());
        for p in ["../x.png", ".git/k.png", "pic/out.png", "/etc/hostname", "pic", "none.png"] {
            assert!(picture(&d, p).is_none(), "{p}");
        }
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn search_puts_titles_and_notes_with_every_word_first() {
        let (d, k) = kb(&[
            ("one.md", "# Camera notes\n\nthe stream stops after ten minutes\n"),
            ("two.md", "# Other\n\nlong line before it \u{4e2d}\u{6587}\u{76f8}\u{6a5f} and the Camera stream stops too\n"),
            ("three.md", "# Stream\n\nnothing else\n"),
        ]);
        let s = k.search(&d, "CAMERA stream");
        assert_eq!((s["hits"][0]["p"].as_str(), s["hits"][1]["p"].as_str()), (Some("one.md"), Some("two.md")));
        assert!(s["hits"][1]["s"].as_str().unwrap().contains("Camera stream"));
        assert_eq!(k.search(&d, "\u{4e2d}\u{6587}")["hits"][0]["p"], "two.md");
        assert_eq!(k.search(&d, "  ")["all"], 0);
        assert_eq!(k.search(&d, "nosuchword")["all"], 0);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn search_forgives_and_shows_the_place() {
        let (d, k) = kb(&[
            ("lab/a.md", "---\ntitle: The gate\ntags: [net/wifi, home]\n---\n\n# The gate\n\nintro\n\n## Why it **drops**\n\nThe firmware loses the lease at 3.\n"),
            ("lab/b.md", "# Lamp\n\n```\n# firmware in code is no heading\n```\nfirmware of the lamp\n"),
            ("c.md", "# \u{7121}\u{7dda}\n\n\u{665a}\u{4e0a}\u{7121}\u{7dda}\u{7db2}\u{8def}\u{6703}\u{65b7}\u{7dda}\n"),
        ]);
        let first = |q: &str| k.search(&d, q)["hits"][0]["p"].as_str().unwrap_or("").to_string();
        // the hit names its place
        let s = k.search(&d, "firmware lease");
        assert_eq!((&s["hits"][0]["p"], &s["hits"][0]["h"]), (&json!("lab/a.md"), &json!("Why it **drops**")));
        assert_eq!(anchor("Why it **drops**"), anchor("Why it drops"), "the page finds that heading");
        assert_eq!(k.search(&d, "lamp firmware")["hits"][0]["h"], "Lamp");
        // a word that is not there, a slip, another order of the signs
        assert_eq!(first("firmware lease zebra"), "lab/a.md");
        let s = k.search(&d, "firmwrae lease");
        assert_eq!((&s["hits"][0]["p"], &s["fixed"]), (&json!("lab/a.md"), &json!({ "firmwrae": "firmware" })));
        assert_eq!(first("\u{65b7}\u{7dda} \u{7121}\u{7dda}\u{7db2}\u{8def}"), "c.md");
        assert_eq!(first("\u{7db2}\u{8def}\u{65b7}\u{7dda}\u{7684}\u{539f}\u{56e0}"), "c.md");
        // the signs
        assert_eq!(k.search(&d, "firmware tag:net")["all"], 1);
        assert_eq!(k.search(&d, "#home")["hits"][0]["p"], "lab/a.md");
        assert_eq!(k.search(&d, "path:lab")["all"], 2);
        assert_eq!(k.search(&d, "firmware -lamp")["all"], 1);
        assert_eq!(k.search(&d, "\"of the lamp\"")["hits"][0]["p"], "lab/b.md");
        assert_eq!(k.search(&d, "\"lamp of the\"")["all"], 0);
        for odd in ["\"", "-", "tag:", "path:", "#", "%", "\"\"", "- -"] {
            k.search(&d, odd); // nothing breaks
        }
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn topic_pages_tell_what_is_below_each_heading() {
        let (d, k) = kb(&[
            ("topics/README.md", "# How\n[[x]]\n"),
            ("topics/net/net.md", "# Net\nsee [[x]] and [[x]]\n\n## Wi-Fi `6`\n[[y]] [z](../../n/z.md) [web](https://a.example/z.md) [[gone]]\n\n## Empty\n"),
            ("maps/all.md", "---\ntags: [MOC]\n---\n[[z]]\n"),
            ("n/x.md", "x"), ("n/y.md", "y"), ("n/z.md", "[[x]]"),
        ]);
        assert_eq!(
            k.topics(&d),
            json!([
                { "p": "maps/all.md", "parts": [{ "h": "", "o": ["n/z.md"] }] },
                { "p": "topics/net/net.md", "parts": [{ "h": "Net", "o": ["n/x.md"] }, { "h": "Wi-Fi 6", "o": ["n/y.md", "n/z.md"] }] }
            ])
        );
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_link_shows_the_title() {
        let (d, k) = kb(&[
            ("a.md", "---\nsee: \"[[2026-01-02-x]]\"\n---\n[[2026-01-02-x]] [[2026-01-02-x#Two parts]] [[2026-01-02-x|my words]] [[none]] [[#here]]\n"),
            ("in/2026-01-02-x.md", "# Why <it> stops\n"),
        ]);
        let n = k.note(&d, "a.md").unwrap();
        let html = n["html"].as_str().unwrap();
        assert!(html.contains(">Why &lt;it&gt; stops</a>") && html.contains(">Why &lt;it&gt; stops \u{203a} Two parts</a>"), "{html}");
        assert!(html.contains(">my words</a>") && html.contains(">none</a>") && html.contains("here</a>"), "{html}");
        assert!(n["props"].to_string().contains("Why &lt;it&gt; stops"), "{n}");
        fs::remove_dir_all(&d).unwrap();
    }

    /// How often the note that words were taken from comes first. Read only:
    /// `TABIT_KB` is a real folder.
    #[test]
    #[ignore = "reads a real folder"]
    fn finds_what_it_was_asked_for() {
        let root = PathBuf::from(std::env::var("TABIT_KB").unwrap());
        let k = Kb::default();
        let all = k.list(&root)["notes"].as_array().unwrap().clone();
        let mut seed = 7_u64;
        let mut next = move |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        for (what, n, wide) in [("two words", 2, false), ("three words", 3, false), ("two pairs", 2, true), ("two words, a slip", 2, false)] {
            let (mut first, mut five, mut asked, t0) = (0, 0, 0, Instant::now());
            while asked < 100 {
                let note = &all[next(all.len())];
                let p = note["p"].as_str().unwrap();
                let title = note["t"].as_str().unwrap().to_lowercase();
                let text = read_text(&root.join(p)).unwrap_or_default();
                let mut from: Vec<String> = words_of(split_front(&text).1).into_iter().filter(|w| w.is_ascii() != wide && (wide || (w.len() > 4 && w.bytes().all(|b| b.is_ascii_lowercase()))) && !title.contains(w.as_str())).collect();
                from.sort();
                if from.len() < 8 {
                    continue;
                }
                let mut q: Vec<String> = (0..n).map(|_| from[next(from.len())].clone()).collect();
                if what.ends_with("slip") {
                    let w = &mut q[0];
                    let at = 1 + next(w.len() - 2);
                    w.remove(at);
                }
                let got = k.search(&root, &q.join(" "));
                let at = got["hits"].as_array().unwrap().iter().position(|h| h["p"] == p);
                (first, five, asked) = (first + i32::from(at == Some(0)), five + i32::from(at.is_some_and(|a| a < 5)), asked + 1);
            }
            println!("{what}: first {first}%, in five {five}%, {:?} each", t0.elapsed() / 100);
        }
    }

    #[test]
    fn a_title_beats_any_number_of_other_words() {
        let (d, k) = kb(&[
            ("router/router-log.md", &format!("---\ntitle: Log\ntags: [router]\n---\n{}", "router ".repeat(50))),
            ("z.md", "# The router\n"),
            ("win.md", "---\r\ntitle: From Windows\r\ntags: [a, b]\r\n---\r\ntext\r\n"),
        ]);
        assert_eq!(k.search(&d, "router")["hits"][0]["p"], "z.md");
        let v = k.list(&d);
        assert_eq!((&v["notes"][1]["t"], &v["notes"][1]["g"]), (&json!("From Windows"), &json!(["a", "b"])));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn links_on_the_way_to_the_folder() {
        let (d, _) = kb(&[("real/home/notes/a.md", "a"), ("else/x.md", "x")]);
        let home = d.join("home");
        std::os::unix::fs::symlink(d.join("real/home"), &home).unwrap();
        std::os::unix::fs::symlink(d.join("else"), home.join("out")).unwrap();
        // the home itself may be a link; a folder that is not there yet is no other case
        assert_eq!((problem_in(&home, &home.join("notes")), problem_in(&home, &home.join("tabit-kb"))), (None, None));
        for bad in ["out", "out/new", "out/new/deeper", "", ".x/new"] {
            assert!(problem_in(&home, &home.join(bad)).is_some(), "{bad}");
        }
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_changed_note_is_read_again() {
        let (d, k) = kb(&[("a.md", "# Old\n")]);
        assert_eq!(k.list(&d)["notes"][0]["t"], "Old");
        fs::write(d.join("a.md"), "# New title\n").unwrap();
        fs::write(d.join("b.md"), "[[a]]\n").unwrap();
        k.index.lock().unwrap().looked = None;
        let v = k.list(&d);
        assert_eq!((&v["notes"][0]["t"], &v["notes"][1]["o"]), (&json!("New title"), &json!([0])));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn the_folder_may_not_hold_the_whole_home() {
        let home = expand_tilde("~");
        for bad in [home.clone(), PathBuf::from("/"), home.join(".config"), home.join("a/../../x"), PathBuf::from("notes"), PathBuf::from("/etc"), PathBuf::from("/var/log")] {
            assert!(folder_problem(&bad).is_some(), "{}", bad.display());
        }
        assert_eq!(folder_problem(&home.join("some-notes")), None);
        let m = |v: Value| v.as_object().unwrap().clone();
        assert_eq!(folder(&m(json!({ "kb_dir": "~/n" }))), home.join("n"));
        assert_eq!(folder(&m(json!({ "kb_dir": " " }))), suggested());
    }

    #[test]
    fn front_matter_in_its_usual_shapes() {
        let p = props("title: \"A: b\"\ntags:\n  - x\n  - y z\nempty:\nlong: one\n  two\nlinks: [\"[[a]]\", '[[b|c]]']\nsingle: [[q]]");
        assert_eq!(prop(&p, "Title"), ["A: b"]);
        assert_eq!(prop(&p, "tags"), ["x", "y z"]);
        assert_eq!(prop(&p, "empty"), [] as [&str; 0]);
        assert_eq!(prop(&p, "long"), ["one two"]);
        assert_eq!(prop(&p, "links"), ["[[a]]", "[[b|c]]"]);
        assert_eq!(prop(&p, "single"), ["[[q]]"]);
        assert_eq!(split_front("---\na: 1\n---\nrest"), ("a: 1", "rest"));
        assert_eq!(split_front("no front\n---\n"), ("", "no front\n---\n"));
    }

    #[test]
    fn links_in_tables_and_to_a_heading_here() {
        let (d, k) = kb(&[("a.md", "# A\n\n[[#a]] [[b#Part Two|two]]\n\n| x | y |\n|---|---|\n| [[b\\|the b]] | [[b]] |\n"), ("b.md", "## Part Two\n")]);
        let v = k.list(&d);
        assert_eq!((&v["notes"][0]["o"], &v["notes"][0]["x"]), (&json!([1]), &json!(0)), "{v}");
        let h = k.note(&d, "a.md").unwrap()["html"].as_str().unwrap().to_string();
        assert!(h.contains("class=\"h\" href=\"#\" data-h=\"a\"") && h.contains("data-p=\"b.md\" data-h=\"part-two\">two</a>"), "{h}");
        assert!(h.contains("<td><a class=\"n\" href=\"#\" data-p=\"b.md\" data-h=\"\">the b</a></td>"), "{h}");
        fs::remove_dir_all(&d).unwrap();
    }

    /// `TABIT_KB_TRY=/a/folder cargo test … -- --ignored --nocapture tries_a_real_folder`
    #[test]
    #[ignore = "looks at a real folder, read only"]
    fn tries_a_real_folder() {
        let Some(root) = std::env::var_os("TABIT_KB_TRY").map(PathBuf::from) else { return };
        let k = Kb::default();
        let t = Instant::now();
        let v = k.list(&root);
        println!("first look {:?}, {} notes, {} KB of JSON", t.elapsed(), v["notes"].as_array().unwrap().len(), v.to_string().len() / 1024);
        k.index.lock().unwrap().looked = None;
        let t = Instant::now();
        k.list(&root);
        println!("second look {:?}", t.elapsed());
        for q in ["tabit", "camera stream", "\u{4e2d}\u{6587}", "zzzz-nothing"] {
            let t = Instant::now();
            println!("search {q}: {} in {:?}", k.search(&root, q)["all"], t.elapsed());
        }
        let ix = k.index.lock().unwrap();
        let (hit, miss): (usize, usize) = (ix.out.iter().map(Vec::len).sum(), ix.missing.iter().sum());
        println!("links {hit}, missing {miss}");
        let mut m: Vec<String> = ix.notes.iter().flat_map(|n| n.links.iter().filter(|l| ix.resolve(&n.path, l).is_none()).map(|l| format!("{l}   <- {}", n.path))).collect();
        m.sort();
        m.dedup_by(|a, b| a.split("   ").next() == b.split("   ").next());
        println!("{} different ones\n{}", m.len(), m.iter().take(60).cloned().collect::<Vec<_>>().join("\n"));
    }
}
