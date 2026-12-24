//! The knowledge base's folder as a git repository: make it (new, or a
//! clone of the user's own GitHub repository), say how it stands, and sync
//! it. Never asks for a password and never forces anything.

use crate::tailscale::{RunOut, Runner};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

const QUICK: Duration = Duration::from_secs(15);
const NET: Duration = Duration::from_secs(120);
/// The first copy of a repository, with its pictures, over a slow line.
const CLONE: Duration = Duration::from_secs(20 * 60);
/// Under a commit the note keeper made; what has no such line is a person's.
const KEEPER: &str = "Written-by: tabit's note keeper";

/// Why a sync stopped.
#[derive(Debug, Clone, PartialEq)]
pub enum Stop {
    Why(String),
    /// Something new in these files looks like a password or a key.
    Held(Vec<String>),
}

impl From<String> for Stop {
    fn from(s: String) -> Self {
        Stop::Why(s)
    }
}

impl std::fmt::Display for Stop {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Stop::Why(s) => f.write_str(s),
            Stop::Held(l) => write!(f, "{} may hold a password or a key.", l.join(", ")),
        }
    }
}

/// One git job at a time: a sync beside the AI's own commit would mix both.
static BUSY: Mutex<()> = Mutex::new(());

/// The address git is given, from what a person types: a full address, or
/// GitHub's `name/repo` and `github.com/name/repo`. "" stays "".
pub fn address(typed: &str) -> Result<String, String> {
    let t = typed.trim().trim_end_matches('/');
    if t.is_empty() {
        return Ok(String::new());
    }
    let bad = || "That is not a git address. It looks like github.com/you/notes or git@github.com:you/notes.git".to_string();
    if t.starts_with('-') || t.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(bad());
    }
    if let Some((scheme, rest)) = t.split_once("://") {
        // a password typed into the address would be kept in plain text
        let who = rest.split('/').next().unwrap_or("").rsplit_once('@').map_or("", |(w, _)| w);
        if scheme == "https" && who.is_empty() && rest.contains('/') {
            return Ok(t.to_string());
        }
        if scheme == "ssh" && !who.contains(':') && rest.contains('/') {
            return Ok(t.to_string());
        }
        return Err(if who.is_empty() { bad() } else { "Leave the name and password out of the address: git asks its own keys for them.".to_string() });
    }
    if let Some((host, path)) = t.split_once(':') {
        let ok = host.split_once('@').is_some_and(|(u, h)| !u.is_empty() && h.contains('.')) && !path.is_empty();
        return if ok { Ok(t.to_string()) } else { Err(bad()) };
    }
    let word = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    match t.split('/').collect::<Vec<_>>()[..] {
        [a, b] if word(a) && word(b) && !a.contains('.') => Ok(format!("https://github.com/{a}/{b}")),
        [h, a, b] if h.contains('.') && word(h) && word(a) && word(b) => Ok(format!("https://{h}/{a}/{b}")),
        _ => Err(bad()),
    }
}

fn git(r: &dyn Runner, dir: &Path, args: &[&str], time: Duration) -> Result<RunOut, String> {
    let mut argv: Vec<String> = vec!["git".into(), "-C".into(), dir.to_string_lossy().into_owned()];
    argv.extend(args.iter().map(|a| a.to_string()));
    let env = [
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GIT_ASKPASS", "true"),
        ("SSH_ASKPASS", "true"),
        ("GIT_EDITOR", "true"),
        ("GIT_SSH_COMMAND", "ssh -o BatchMode=yes -o ConnectTimeout=15"),
        // a note may be called "*.md": a name, never a pattern
        ("GIT_LITERAL_PATHSPECS", "1"),
        ("LC_ALL", "C"),
    ];
    let env: Vec<(String, String)> = env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    r.run(&argv, &env, time)
}

fn line(r: &dyn Runner, dir: &Path, args: &[&str]) -> Option<String> {
    git(r, dir, args, QUICK).ok().filter(RunOut::ok).map(|o| o.stdout.trim().to_string())
}

/// git's words, made plain where the cause is known.
fn why(o: &RunOut) -> String {
    let t = o.both();
    let low = t.to_lowercase();
    if o.code.is_none() {
        return "It took too long. Is the network up?".into();
    }
    for (find, say) in [
        ("could not resolve host", "No network: the address could not be found."),
        ("host key verification failed", "This computer has not met that server yet. Run this once in a terminal tab: ssh -T git@github.com"),
        ("permission denied", "The server does not know this computer's key. Add it at github.com/settings/keys, or run: gh auth login"),
        ("could not read username", "The server wants a login. Run this once in a terminal tab: gh auth login   or use the address that starts with git@github.com:"),
        ("authentication failed", "The login was refused. Run this in a terminal tab: gh auth login"),
        ("repository not found", "No such repository, or this computer may not see it. Make it on GitHub first (private), then try again."),
        ("tell me who you are", "git does not know your name yet. Run in a terminal tab: git config --global user.name \"Your name\"   and: git config --global user.email you@example.com"),
        ("index.lock", "Another git job is running in this folder. Try again in a moment. If it stays so, a job was cut off: ask an AI tab to remove .git/index.lock."),
    ] {
        if low.contains(find) {
            return say.into();
        }
    }
    let last = t.lines().rev().find(|l| !l.trim().is_empty() && !l.starts_with("hint:")).unwrap_or("git failed").trim();
    last.chars().take(300).collect()
}

fn must(r: &dyn Runner, dir: &Path, args: &[&str], time: Duration) -> Result<String, String> {
    let o = git(r, dir, args, time)?;
    if o.ok() {
        Ok(o.stdout.trim().to_string())
    } else {
        Err(why(&o))
    }
}

/// The folder is the top of a repository (not merely inside one).
pub fn is_repo(dir: &Path) -> bool {
    dir.join(".git").exists()
}

/// How the folder stands: {repo, remote, changed, ahead, behind}. Asks only
/// this computer, so "behind" is as of the last sync.
pub fn state(r: &dyn Runner, dir: &Path) -> Value {
    if !is_repo(dir) {
        return json!({ "repo": false });
    }
    let changed = line(r, dir, &["status", "--porcelain"]).map_or(0, |s| s.lines().count());
    let remote = line(r, dir, &["remote", "get-url", "origin"]).is_some();
    let two = line(r, dir, &["rev-list", "--left-right", "--count", "HEAD...@{u}"]).unwrap_or_default();
    let mut n = two.split_whitespace().map(|x| x.parse::<u32>().unwrap_or(0));
    json!({ "repo": true, "remote": remote, "changed": changed, "ahead": n.next().unwrap_or(0), "behind": n.next().unwrap_or(0) })
}

/// The address it is synced with now ("" = none), without a password in it.
pub fn origin(r: &dyn Runner, dir: &Path) -> String {
    let url = if is_repo(dir) { line(r, dir, &["remote", "get-url", "origin"]).unwrap_or_default() } else { String::new() };
    match url.split_once("://") {
        Some((s, rest)) if s != "ssh" => match rest.split_once('/') {
            Some((host, path)) => format!("{s}://{}/{path}", host.rsplit('@').next().unwrap_or(host)),
            None => url,
        },
        _ => url,
    }
}

/// What changed and is not committed yet: (new to git, path).
fn changes(r: &dyn Runner, dir: &Path) -> Vec<(bool, String)> {
    // not `line`: it takes away the space a line begins with
    let all = git(r, dir, &["status", "--porcelain", "-z", "--no-renames", "-uall"], QUICK);
    let all = all.map(|o| o.stdout).unwrap_or_default();
    all.split('\0').filter_map(|l| Some((l.starts_with("??"), l.get(3..)?.to_string()))).collect()
}

/// The files somebody changed and did not commit yet.
pub fn changed(r: &dyn Runner, dir: &Path) -> Vec<String> {
    changes(r, dir).into_iter().map(|(_, p)| p).collect()
}

/// Every file git knows or would take: all but the ignored ones.
pub fn known(r: &dyn Runner, dir: &Path) -> Option<HashSet<String>> {
    let o = git(r, dir, &["ls-files", "-z", "--cached", "--others", "--exclude-standard"], QUICK).ok().filter(RunOut::ok)?;
    Some(o.stdout.split('\0').filter(|p| !p.is_empty()).map(String::from).collect())
}

/// The lines each changed file got since the last commit, and in the commits
/// that are not sent yet; of a file that is new to git, all of them.
fn new_text(r: &dyn Runner, dir: &Path) -> Vec<(String, String)> {
    let whole = |p: &String| {
        let small = fs::metadata(dir.join(p)).is_ok_and(|m| m.is_file() && m.len() < 4 << 20);
        let b = if small { fs::read(dir.join(p)).unwrap_or_default() } else { Vec::new() };
        (p.clone(), String::from_utf8_lossy(&b).into_owned())
    };
    let all = changes(r, dir);
    let mut out: Vec<(String, String)> = all.iter().filter(|(new, _)| *new).map(|(_, p)| whole(p)).collect();
    let diff = |what: &[&str]| {
        let how = ["--no-color", "--no-ext-diff", "--no-renames", "--src-prefix=a/", "--dst-prefix=b/", "-U0"];
        let args = [&["-c", "core.quotePath=off"], &what[..1], &how, &what[1..]].concat();
        git(r, dir, &args, NET).ok().filter(RunOut::ok).map(|o| o.stdout)
    };
    // no branch over there yet: nothing to compare with
    let mut text = diff(&["log", "-p", "--format=", "@{u}..HEAD"]).unwrap_or_default();
    if out.len() < all.len() {
        match diff(&["diff", "HEAD"]) {
            Some(t) => text.push_str(&format!("\n{t}")),
            // nothing committed yet
            None => out.extend(all.iter().filter(|(new, _)| !new).map(|(_, p)| whole(p))),
        }
    }
    let mut head = true;
    for l in text.lines() {
        if l.starts_with("diff --git ") {
            head = true;
        } else if head && l.starts_with("+++ ") {
            let p = l[4..].trim_end_matches('\t').trim_matches('"');
            out.push((p.strip_prefix("b/").unwrap_or(p).to_string(), String::new()));
        } else if l.starts_with("@@") {
            head = false;
        } else if let (false, Some(t), Some((_, to))) = (head, l.strip_prefix('+'), out.last_mut()) {
            to.push_str(t);
            to.push('\n');
        }
    }
    out
}

/// The changed files with something new in them that looks like a password
/// or a key: they are not sent before a person said so.
pub fn held(r: &dyn Runner, dir: &Path) -> Vec<String> {
    let mut l: Vec<String> = new_text(r, dir).into_iter().filter(|(_, t)| secret_in(t)).map(|(p, _)| p).collect();
    l.sort();
    l.dedup();
    l
}

/// Whether a text seems to hold a login. A net, not a wall: it knows the usual
/// ways to write one, also as Markdown.
pub fn secret_in(text: &str) -> bool {
    static KEYS: OnceLock<Regex> = OnceLock::new();
    static SAID: OnceLock<[Regex; 3]> = OnceLock::new();
    let keys = KEYS.get_or_init(|| {
        Regex::new(
            r"(?x)-----BEGIN\ [A-Z\ ]*PRIVATE\ KEY | \bgh[pousr]_[A-Za-z0-9]{30,} | \bgithub_pat_\w{30,} | \bsk-[A-Za-z0-9_-]{20,}
              | \bAKIA[0-9A-Z]{16}\b | \bxox[abprs]-[A-Za-z0-9-]{10,} | \btskey-[a-z]+-\w{10,} | \bglpat-[\w-]{18,} | \bAIza[\w-]{35}
              | \beyJ[\w-]{10,}\.eyJ[\w-]{10,} | ://[^/\s:@]+:[^/\s:@]{6,}@",
        )
        .unwrap()
    });
    let said = SAID.get_or_init(|| {
        let word = r"(?i)(?:password|passwd|passphrase|passcode|(?:^|[^a-z])(?:pass|pwd|psk)|密碼|密码)s?";
        let key = r"(?i)(?:token|secret|(?:api|access|secret|private|auth)[ _-]?key|credential)s?";
        let sep = r"\s*(?:[:=|]|\sis\s|是|為|为)[\s:=|]*";
        [
            Regex::new(&format!(r"{word}(?:\s*\([^)]*\))?\s*[:=]+\s*([^\s|]{{6,}})")).unwrap(),
            Regex::new(&format!(r"{word}(?:[^a-z:=|][^:=|]{{0,40}}?)?{sep}([^\s|]{{8,}})")).unwrap(),
            Regex::new(&format!(r"{key}(?:[ _-][^:=|]{{0,20}}?)?{sep}([^\s|]{{8,}})")).unwrap(),
        ]
    });
    // `$PW`, <yours>, a path or a call only say where it is
    let place = |v: &str| v.starts_with(['$', '<', '{', '[', '(', '/', '~', '%']) || v.starts_with("http") || (v.contains(['(', '[']) && v.ends_with([')', ']']));
    let same = |v: &str| v.chars().all(|c| Some(c) == v.chars().next());
    let mixed = |v: &str| {
        let digits = v.chars().filter(char::is_ascii_digit).count();
        digits > 0 && (v.chars().any(|c| c.is_ascii_alphabetic()) || digits == v.len())
    };
    keys.is_match(text)
        || text.lines().any(|l| {
            let l: String = l.chars().filter(|c| !"*`\"'\\".contains(*c)).map(|c| if c == '：' { ':' } else if c == '＝' { '=' } else { c }).collect();
            said.iter().enumerate().any(|(i, re)| {
                re.captures_iter(&l).any(|c| {
                    let v = c[1].trim_end_matches(['.', ',', ';']);
                    !place(v) && !same(v) && (i == 0 || mixed(v))
                })
            })
        })
}

fn alone<T, E>(f: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
    // a second one waits: then there is mostly nothing left to do
    let _one = BUSY.lock().unwrap_or_else(PoisonError::into_inner);
    f()
}

/// Somebody is in the middle of a merge, or left its marks in a file.
fn half_done(r: &dyn Runner, dir: &Path) -> bool {
    in_git_dir(r, dir, &["rebase-merge", "rebase-apply", "MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD"])
        || line(r, dir, &["ls-files", "-u"]).is_some_and(|l| !l.is_empty())
}

/// git's own folder is elsewhere in a second working tree.
fn in_git_dir(r: &dyn Runner, dir: &Path, names: &[&str]) -> bool {
    let at = line(r, dir, &["rev-parse", "--absolute-git-dir"]).unwrap_or_default();
    names.iter().any(|f| Path::new(&at).join(f).exists())
}

const HALF_DONE: &str = "A merge is half done in this folder. Finish it first (an AI tab can do that).";

/// Keep what changed here, take in what others sent, send ours. With `only`
/// it is the note keeper: these files are kept, and nothing else is sent.
/// `anyway`: a person looked at what `held` names.
pub fn sync(r: &dyn Runner, dir: &Path, message: &str, only: Option<&[String]>, anyway: bool) -> Result<String, Stop> {
    let stop = |s: &str| Err(Stop::Why(s.to_string()));
    alone(|| {
        if !is_repo(dir) {
            return stop("This folder is not a git folder, so there is nothing to sync.");
        }
        if half_done(r, dir) {
            return stop(HALF_DONE);
        }
        let hold = if anyway { Vec::new() } else { held(r, dir) };
        let hold: Vec<String> = hold.into_iter().filter(|p| only.is_none_or(|o| o.contains(p))).collect();
        if !hold.is_empty() {
            return Err(Stop::Held(hold));
        }
        let mut said = Vec::new();
        let kept = commit(r, dir, message, only)?;
        if kept > 0 {
            said.push(format!("{kept} changed file{} kept", if kept == 1 { "" } else { "s" }));
        }
        if line(r, dir, &["remote", "get-url", "origin"]).is_none() {
            said.push(if kept > 0 { "on this computer only".into() } else { "Nothing new. The notes stay on this computer only".to_string() });
            return Ok(said.join(", "));
        }
        let has_up = line(r, dir, &["rev-parse", "--abbrev-ref", "@{u}"]).is_some();
        let count = |args: &[&str]| line(r, dir, args).and_then(|n| n.parse::<u32>().ok());
        if only.is_some() {
            let theirs = count(&["rev-list", "--count", "--invert-grep", "--fixed-strings", "--grep", KEEPER, "@{u}..HEAD"]);
            if theirs != Some(0) {
                return stop("Changes of your own wait to be sent too. Press Sync on the notes page to send all of it.");
            }
        }
        if has_up {
            must(r, dir, &["fetch", "--quiet"], NET)?;
            if count(&["rev-list", "--count", "HEAD..@{u}"]) != Some(0) {
                // an edit that is not kept yet is put back on top of theirs, and
                // where both changed a file git writes its marks into it
                let theirs = git(r, dir, &["diff", "--name-only", "-z", "--no-renames", "HEAD...@{u}"], QUICK)?.stdout;
                if let Some(f) = changed(r, dir).iter().find(|f| theirs.split('\0').any(|t| t == f.as_str())) {
                    return Err(Stop::Why(format!("{f} changed on GitHub, and here too. Press Sync on the notes page.")));
                }
                let o = git(r, dir, &["rebase", "--autostash", "--quiet", "@{u}"], NET)?;
                if !o.ok() {
                    if in_git_dir(r, dir, &["rebase-merge", "rebase-apply"]) {
                        let _ = git(r, dir, &["rebase", "--abort"], NET);
                        return stop("The same lines changed here and on GitHub. Nothing is lost; ask an AI tab to merge them.");
                    }
                    return Err(Stop::Why(why(&o)));
                }
                if half_done(r, dir) {
                    return stop(HALF_DONE);
                }
                said.push("new notes taken in".into());
            }
        }
        if count(&["rev-list", "--count", "@{u}..HEAD"]) != Some(0) {
            let push: &[&str] = if has_up { &["push", "--quiet"] } else { &["push", "--quiet", "-u", "origin", "HEAD"] };
            let o = git(r, dir, push, NET)?;
            if !o.ok() {
                return Err(Stop::Why(match (o.both().contains("[rejected]"), has_up) {
                    (true, true) => "Somebody sent notes at the same moment. Press Sync again.".into(),
                    (true, false) => "The repository holds other notes already, and the two were never joined. Ask an AI tab to merge them.".into(),
                    _ => why(&o),
                }));
            }
            said.push("sent to GitHub".into());
        }
        Ok(if said.is_empty() { "Everything is up to date".into() } else { said.join(", ") })
    })
}

/// Commit the changed files; how many. Files another program staged are
/// left as they are when `only` names ours.
fn commit(r: &dyn Runner, dir: &Path, message: &str, only: Option<&[String]>) -> Result<usize, String> {
    // a hook of the user's own, or the question for a signing key, takes its time
    let run = |args: &[&str]| -> Result<(), String> {
        let o = git(r, dir, args, NET)?;
        match (o.ok(), o.code) {
            (true, _) => Ok(()),
            (_, None) => Err("git took too long to keep the changes (a hook, or a question about a signing key?).".into()),
            _ => Err(why(&o)),
        }
    };
    if let Some(files) = only {
        if files.is_empty() {
            return Ok(0);
        }
        let mut args = vec!["add", "--"];
        args.extend(files.iter().map(String::as_str));
        run(&args)?;
        let mut args = vec!["commit", "--quiet", "-m", message, "-m", KEEPER, "--"];
        args.extend(files.iter().map(String::as_str));
        run(&args)?;
        return Ok(files.len());
    }
    let changed = must(r, dir, &["status", "--porcelain"], QUICK)?.lines().count();
    if changed > 0 {
        run(&["add", "-A"])?;
        run(&["commit", "--quiet", "-m", message])?;
    }
    Ok(changed)
}

/// Whether everybody can read the repository: asked with no login at all.
/// None: no answer (no network, or a server that has no web address).
pub fn is_public(r: &dyn Runner, url: &str) -> Option<bool> {
    if url.starts_with('/') || url.starts_with("file:") {
        return Some(false);
    }
    let web = match url.split_once("://") {
        Some(("ssh", rest)) => {
            let (host, path) = rest.split_once('/')?;
            let host = host.rsplit('@').next()?;
            format!("https://{}/{path}", host.split(':').next()?)
        }
        Some(_) => url.to_string(),
        None => {
            let (host, path) = url.split_once(':')?;
            format!("https://{}/{path}", host.rsplit('@').next()?)
        }
    };
    let argv = ["git", "-C", "/", "ls-remote", "--", &web, "HEAD"].map(String::from);
    // no settings and no home: no saved login answers in the user's name
    let env = [
        ("HOME", "/nonexistent"),
        ("XDG_CONFIG_HOME", "/nonexistent"),
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GIT_ASKPASS", "true"),
        ("LC_ALL", "C"),
    ];
    let o = r.run(&argv, &env.map(|(k, v)| (k.to_string(), v.to_string())), Duration::from_secs(20)).ok()?;
    let low = o.both().to_lowercase();
    if o.ok() {
        return Some(true);
    }
    ["authentication failed", "could not read username", "not found", "error: 403"].iter().any(|w| low.contains(w)).then_some(false)
}

const README: &str = "# My notes\n\nThis folder is a knowledge base: small Markdown notes that link to each other.\nYou and your AI tabs both write here. Start with [[how-this-works]].\n";
const HOW: &str = "---\ntitle: How this works\ntags: [start]\n---\n# How this works\n\n- One note, one thing. Write what you would want to find again in three months.\n- Put the name of another note in double brackets to link to it: [[README]].\n- tabit shows the links both ways, the tags, a search and a map of all notes.\n- These are plain files. Any editor works, and Obsidian opens this folder as it is.\n";
const RULES: &str = "# Rules for AI writers\n\nThis folder is a knowledge base of small Markdown notes.\n\n- Write only what helps in three months: a cause that was hard to find, a decision and its reason, how a thing is set up. No diary, no\n  copies of code or logs, nothing the project's own files already say.\n- Search first. A note on the same thing gets the new part; a second note on it is worse than none.\n- One note, one thing, in `notes/<short-name-with-dashes>.md`, starting with front matter:\n\n      ---\n      title: One plain sentence\n      tags: [two, or-three]\n      date: YYYY-MM-DD\n      ---\n\n- Link the notes it belongs to with [[note-name]] (the file name without .md).\n- Never write a password, a token, a key or somebody's private data.\n- Short words, short sentences.\n";

fn is_empty(dir: &Path) -> bool {
    fs::read_dir(dir).map_or(true, |mut d| d.next().is_none())
}

/// Whether `dir` can become the home of a repository that is still to be
/// made: asked before it is made on GitHub. How many files it holds already,
/// all of which would go there.
pub fn can_take(r: &dyn Runner, dir: &Path) -> Result<usize, String> {
    if is_empty(dir) {
        return Ok(0);
    }
    let now = origin(r, dir);
    if !now.is_empty() {
        return Err(format!("{} already belongs to {now}. Pick an empty folder.", dir.display()));
    }
    if is_repo(dir) {
        let all = must(r, dir, &["ls-files", "-z", "--cached", "--others", "--exclude-standard"], QUICK)?;
        return Ok(all.split('\0').filter(|f| !f.is_empty()).count());
    }
    let (mut n, mut todo) = (0, vec![dir.to_path_buf()]);
    while let Some(d) = todo.pop().filter(|_| n < 100_000) {
        for e in fs::read_dir(d).into_iter().flatten().flatten() {
            match e.file_type() {
                Ok(t) if t.is_dir() => todo.push(e.path()),
                _ => n += 1,
            }
        }
    }
    Ok(n)
}

/// Make the folder ready: a clone of `url`, or a new one with a first
/// note. No file that is in the folder already is changed.
/// `helper`: who gives git the login for github.com, in this folder only.
pub fn set_up(r: &dyn Runner, dir: &Path, url: &str, helper: Option<&str>) -> Result<String, String> {
    let url = address(url)?;
    let helper = helper.filter(|_| url.starts_with("https://github.com/"));
    // the empty one first: no other helper is asked for this place
    let (none, own) = (format!("{HELPER}="), format!("{HELPER}={}", helper.unwrap_or("")));
    let login: &[&str] = if helper.is_some() { &["-c", &none, "-c", &own] } else { &[] };
    let dir = &fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    alone(|| {
        if !is_empty(dir) {
            let now = origin(r, dir);
            if url.is_empty() && now.is_empty() {
                return Ok("Your notes are ready.".into());
            }
            if url.is_empty() {
                return Err(format!("{} is synced with {now} already, so it would not stay on this computer only. Pick another folder.", dir.display()));
            }
            if same_place(&now, &url) {
                return Ok("Your notes are ready.".into());
            }
            if !now.is_empty() {
                return Err(format!("{} already belongs to {now}. Pick another folder for {url}.", dir.display()));
            }
            // notes on both sides that never met: git would refuse for ever
            if !must(r, dir, &[login, &["ls-remote", "--", &url]].concat(), NET)?.is_empty() {
                return Err(format!("{} holds files, and {url} does too. Pick an empty folder: the ones from there come into it, then move yours over.", dir.display()));
            }
            if !is_repo(dir) {
                must(r, dir, &["init", "--quiet"], QUICK)?;
            }
            must(r, dir, &["remote", "add", "origin", &url], QUICK)?;
            if let Some(h) = helper {
                must(r, dir, &["config", "--local", "--replace-all", HELPER, ""], QUICK)?;
                must(r, dir, &["config", "--local", "--add", HELPER, h], QUICK)?;
            }
            return Ok("Your notes are ready. Press Sync to send them to GitHub.".into());
        }
        let parent = dir.parent().ok_or("pick another folder")?;
        fs::create_dir_all(parent).map_err(|e| format!("Could not make {}: {e}", parent.display()))?;
        if !url.is_empty() {
            // beside it first: a copy that was cut off must not look like notes
            let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
            let tmp = parent.join(format!(".tabit-clone-{}-{ms}", std::process::id()));
            let to = tmp.to_string_lossy();
            // -c after "clone" is kept in the clone
            let args = [&["clone", "--quiet"], login, &["--", &url, &to]].concat();
            let done = must(r, parent, &args, CLONE).and_then(|_| fs::rename(&tmp, dir).map_err(|e| format!("Could not make {}: {e}", dir.display())));
            if let Err(e) = done {
                let _ = fs::remove_dir_all(&tmp);
                return Err(e);
            }
            let blank = !fs::read_dir(dir).is_ok_and(|d| d.flatten().any(|e| e.file_name() != ".git"));
            if !blank {
                own_times(r, dir);
                return Ok("Your notes from GitHub are here.".into());
            }
        }
        starter(dir).map_err(|e| format!("Could not write into {}: {e}", dir.display()))?;
        // no git, or no name set in it: the notes work without history
        let mut kept = is_repo(dir) || git(r, dir, &["init", "--quiet"], QUICK).is_ok_and(|o| o.ok());
        kept = kept && commit(r, dir, "Start the notes", None).is_ok();
        Ok(match (url.is_empty(), kept) {
            (false, _) => "Your new notes are ready. Press Sync to send them to GitHub.",
            (true, true) => "Your new notes are ready. They stay on this computer.",
            (true, false) => "Your new notes are ready, without a history: git is missing, or does not know your name yet.",
        }
        .into())
    })
}

/// A clone makes every file new today. Give each the day it last changed,
/// which "New" on the notes page goes by.
fn own_times(r: &dyn Runner, dir: &Path) {
    let Some(log) = line(r, dir, &["-c", "core.quotePath=off", "log", "--format=%x00%ct", "--name-only", "--no-renames"]) else { return };
    let mut seen = std::collections::HashSet::new();
    for part in log.split('\0').skip(1) {
        let mut l = part.lines();
        let Some(t) = l.next().and_then(|t| t.trim().parse::<u64>().ok()) else { continue };
        for name in l.filter(|n| !n.is_empty()) {
            if seen.insert(name) {
                if let Ok(f) = fs::File::open(dir.join(name)) {
                    let _ = f.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(t));
                }
            }
        }
    }
}

const HELPER: &str = "credential.https://github.com.helper";

fn starter(dir: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dir.join("notes"))?;
    for (name, text) in [("README.md", README), ("AGENTS.md", RULES), ("notes/how-this-works.md", HOW)] {
        fs::write(dir.join(name), text)?;
    }
    Ok(())
}

/// `https://github.com/a/b`, `git@github.com:a/b.git`: one place.
fn same_place(a: &str, b: &str) -> bool {
    let key = |u: &str| {
        let u = u.trim_end_matches('/').trim_end_matches(".git").to_lowercase();
        let u = u.split_once("://").map_or(u.clone(), |(_, r)| r.to_string());
        let u = u.split_once('@').map_or(u.clone(), |(_, r)| r.to_string());
        u.replacen(':', "/", 1)
    };
    key(a) == key(b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tailscale::SystemRunner;
    use std::path::PathBuf;

    fn tmp(label: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tabit-kbgit-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn sh(dir: &Path, script: &str) -> String {
        let o = std::process::Command::new("sh").arg("-ec").arg(script).current_dir(dir).output().unwrap();
        assert!(o.status.success(), "{script}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    }

    fn named(dir: &Path) {
        sh(dir, "git config user.name T; git config user.email t@example.com; git config commit.gpgsign false");
    }

    /// Runs with a home of its own, where github.com/me/x is the folder x.
    struct At(PathBuf);

    impl Runner for At {
        fn run(&self, argv: &[String], env: &[(String, String)], timeout: Duration) -> Result<RunOut, String> {
            let mut env = env.to_vec();
            env.extend([("HOME".into(), self.0.to_string_lossy().into_owned()), ("GIT_CONFIG_NOSYSTEM".into(), "1".into())]);
            SystemRunner.run(argv, &env, timeout)
        }
        fn stream(&self, _: &[String], _: &[(String, String)], _: Duration, _: &mut dyn FnMut(&str), _: &(dyn Fn() -> bool + Sync)) -> Result<Option<i32>, String> {
            unreachable!()
        }
        fn which(&self, _: &str) -> bool {
            true
        }
    }

    fn at(base: &Path) -> At {
        let conf = format!(
            "[user]\n name = T\n email = t@example.com\n[url \"{}/\"]\n insteadOf = https://github.com/me/\n[init]\n defaultBranch = main\n",
            base.display()
        );
        fs::write(base.join(".gitconfig"), conf).unwrap();
        At(base.to_path_buf())
    }

    /// A hub and two clones of it that both hold a.md and plan.md.
    fn three(base: &Path) -> (PathBuf, PathBuf) {
        sh(base, "git init -q --bare hub.git; git clone -q hub.git one 2>/dev/null");
        let (one, two) = (base.join("one"), base.join("two"));
        named(&one);
        sh(&one, "echo a > a.md; echo plan > plan.md; git add .; git commit -qm one; git push -q -u origin HEAD");
        sh(base, "git clone -q hub.git two");
        named(&two);
        (one, two)
    }

    fn why_not(r: Result<String, Stop>) -> String {
        r.unwrap_err().to_string()
    }

    #[test]
    fn no_marks_of_a_clash_are_ever_sent() {
        let base = tmp("marks");
        let r = SystemRunner;
        let (one, two) = three(&base);
        let keep = |f: &str| sync(&r, &two, "m", Some(&[f.to_string()]), false);
        // the keeper wrote c.md; the person is at work in plan.md, and so was the other computer
        sh(&one, "echo theirs > plan.md; git commit -qam two; git push -q");
        fs::write(two.join("plan.md"), "mine\n").unwrap();
        fs::write(two.join("c.md"), "c\n").unwrap();
        assert!(why_not(keep("c.md")).starts_with("plan.md changed on GitHub, and here too"));
        assert_eq!(fs::read_to_string(two.join("plan.md")).unwrap(), "mine\n");
        assert_eq!(sh(&two, "git status --porcelain; git stash list"), "M plan.md");
        assert!(why_not(sync(&r, &two, "m", None, false)).contains("same lines"));
        assert_eq!(sh(&two, "git status --porcelain; cat plan.md"), "mine");
        // another file of theirs: the half-done edit stays as it was
        sh(&two, "git fetch -q; git reset -q --hard origin/HEAD 2>/dev/null || git reset -q --hard @{u}");
        sh(&one, "echo b > a.md; git commit -qam three; git push -q");
        fs::write(two.join("plan.md"), "mine\n").unwrap();
        fs::write(two.join("c.md"), "c\n").unwrap();
        assert!(keep("c.md").unwrap().contains("sent to GitHub"));
        assert_eq!(sh(&two, "git status --porcelain; cat a.md plan.md"), "M plan.md\nb\nmine");
        // a revert, or a stash that clashed: hands off
        sh(&two, "git commit -qam mine; echo other > plan.md; git stash -q; echo more > plan.md; git commit -qam more; git stash pop -q || true");
        let head = sh(&two, "git rev-parse HEAD; git status --porcelain");
        assert_eq!(why_not(sync(&r, &two, "m", None, false)), HALF_DONE);
        assert_eq!(sh(&two, "git rev-parse HEAD; git status --porcelain"), head);
        sh(&two, "git reset -q --hard; git stash drop -q; git revert HEAD~1 >/dev/null 2>&1 || true; git add -A");
        assert_eq!(why_not(sync(&r, &two, "m", None, false)), HALF_DONE);
        // a second working tree keeps git's own folder elsewhere
        sh(&two, "git revert --abort; git worktree add -q ../tree -b side; git -C ../tree branch -q -u @{u} 2>/dev/null || git -C ../tree branch -q -u origin/$(git branch --show-current)");
        let tree = base.join("tree");
        sh(&one, "git pull -q; echo x > a.md; git commit -qam four; git push -q");
        fs::write(tree.join("a.md"), "y\n").unwrap();
        assert!(why_not(sync(&r, &tree, "m", None, false)).contains("same lines"));
        assert_eq!(sh(&tree, "git status --porcelain; cat a.md; git branch --show-current"), "y\nside");
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_password_waits_for_a_yes_and_the_keeper_sends_only_its_own() {
        let base = tmp("held");
        let r = SystemRunner;
        let (one, two) = three(&base);
        let keep = |f: &str| sync(&r, &two, "kb: note", Some(&[f.to_string()]), false);
        let hub = || sh(&base, "git -C hub.git log --format=%s HEAD | head -1");
        fs::write(two.join("wifi.md"), "# Lab\n- **Password:** `hunter2hunter`\n").unwrap();
        sh(&two, "printf 'login: psk = abcd12345\\n' >> a.md");
        assert_eq!(held(&r, &two), ["a.md", "wifi.md"]);
        assert_eq!(sync(&r, &two, "m", None, false), Err(Stop::Held(vec!["a.md".into(), "wifi.md".into()])));
        assert_eq!(keep("wifi.md"), Err(Stop::Held(vec!["wifi.md".into()])));
        assert_eq!(hub(), "one");
        // of its own files only
        fs::write(two.join("c.md"), "c\n").unwrap();
        assert!(keep("c.md").unwrap().contains("sent"));
        assert_eq!((hub(), held(&r, &two).len()), ("kb: note".into(), 2));
        assert!(sync(&r, &two, "m", None, true).unwrap().contains("sent"));
        // it is there now: the next new line does not ask again
        sh(&two, "echo more >> wifi.md");
        assert_eq!(held(&r, &two).len(), 0);
        // a commit of the person's own is not sent on the side
        sh(&two, "git commit -qam 'not ready'; echo d > d.md");
        assert!(why_not(keep("d.md")).contains("Press Sync"));
        assert_eq!(hub(), "m");
        assert!(sync(&r, &two, "m", None, false).unwrap().contains("sent"));
        assert_eq!(sh(&base, "git -C hub.git ls-tree --name-only HEAD | tr '\\n' ' '"), "a.md c.md d.md plan.md wifi.md");
        // the keeper's own, left behind by a bad network, go with the next one
        sh(&two, "git remote set-url origin /none; echo e > e.md");
        assert!(keep("e.md").is_err());
        sh(&two, "git remote set-url origin \"$PWD/../hub.git\"; echo f > f.md");
        assert!(keep("f.md").unwrap().contains("sent"));
        // one in a commit that waits, also when a later commit took it out
        sh(&two, "echo 'Password: hunter2hunter' > g.md; git add g.md; git commit -qm mine; echo gone > g.md; git commit -qam mine");
        assert_eq!(held(&r, &two), ["g.md"]);
        assert_eq!(sync(&r, &two, "m", None, false), Err(Stop::Held(vec!["g.md".into()])));
        assert!(sync(&r, &two, "m", None, true).unwrap().contains("sent"));
        assert_eq!(held(&r, &two).len(), 0);
        // a folder without a commit yet
        sh(&base, "git init -q new; echo 'token: abcd1234efgh' > new/t.md; git -C new add t.md");
        assert_eq!(held(&r, &base.join("new")), ["t.md"]);
        let _ = one;
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn secrets_are_seen() {
        for s in [
            "password: hunter2hunter", "-----BEGIN OPENSSH PRIVATE KEY-----", &format!("ghp_{}", "a".repeat(36)), "密碼: abcd1234", "PASSWORD=abc12345",
            "password: `hunter2hunter`", "- **Password:** hunter2hunter", "login: **password:** `hunter2hunter`", "| password | hunter2hunter |", "| Wi-Fi password | hunter2hunter | lab |",
            "The password is hunter2hunter", "The password for the lab is `hunter2hunter`.", "api_key: abcd1234efgh", "token = abcd1234efgh", "aws_secret_access_key = wJalrXUtnFEMI/K7MDENG",
            "PSK: abcd12345", "密碼：abcd1234", "密碼是 abcd1234", "Password (admin): correcthorse", "\"password\": \"Pa$$w0rd\"", "WIFI_PASSWORD=correcthorse", "db_pass: hunter2hunter",
            "git clone https://me:hunter2hunter@host.example/x", "psk | 12345678",
        ] {
            assert!(secret_in(s), "{s}");
        }
        for s in [
            "the password is in the vault", "password: <yours>", "password: `$PW`", "tokens: 1200", "sk-short", "Password field: hidden", "password: ******", "| password | where it is |",
            "The password is stored in 1Password", "token = request.token", "token: os.environ['X_TOKEN1']", "password file: /etc/wpa2/file1.conf", "secret: ~/.config/x/key1", "compass: north-east-2",
            "Tokens used: 120000 of 200000", "the password expires: 2026-12-23", "API key: see https://example.com/a1",
        ] {
            assert!(!secret_in(s), "{s}");
        }
    }

    #[test]
    fn a_folder_in_use_meets_a_repository() {
        let base = tmp("meet");
        let r = at(&base);
        sh(&base, "git init -q --bare empty; git init -q --bare full; git clone -q full f 2>/dev/null; echo x > f/README.md");
        named(&base.join("f"));
        sh(&base.join("f"), "git add .; git commit -qm x; git push -q origin HEAD");
        // a plain folder of notes, no git in it
        let vault = base.join("vault");
        fs::create_dir_all(vault.join("sub")).unwrap();
        fs::write(vault.join("sub/n.md"), "n\n").unwrap();
        assert_eq!(can_take(&r, &vault), Ok(1));
        assert!(set_up(&r, &vault, "me/full", None).unwrap_err().contains("does too"));
        assert!(!is_repo(&vault) && set_up(&r, &vault, "me/none", None).is_err() && !is_repo(&vault));
        assert!(set_up(&r, &vault, "me/empty", Some("!h")).unwrap().contains("Press Sync"));
        assert_eq!(sh(&vault, "git config --local --get-all credential.https://github.com.helper"), "!h");
        assert!(sync(&r, &vault, "m", None, false).unwrap().contains("sent"));
        assert!(can_take(&r, &vault).unwrap_err().contains("already belongs"));
        // "on this computer only" is no word for a folder that is synced
        assert!(set_up(&r, &vault, "", None).unwrap_err().contains("is synced with"));
        // joined by hand to one that has other notes: said in plain words
        sh(&base, "git init -q hand; echo h > hand/h.md; git -C hand remote add origin https://github.com/me/full");
        assert!(why_not(sync(&r, &base.join("hand"), "m", None, false)).contains("never joined"));
        // a repository that is not empty comes into an empty folder
        fs::create_dir_all(base.join("got")).unwrap();
        assert!(set_up(&r, &base.join("got"), "me/full", None).unwrap().contains("are here"));
        assert!(base.join("got/README.md").is_file());
        assert!(!fs::read_dir(&base).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with(".tabit-clone")));
        fs::remove_dir_all(&base).unwrap();
    }

    /// Cut off half way, a copy must not pass for the notes the next time.
    #[test]
    fn half_a_copy_is_no_copy() {
        struct Slow;
        impl Runner for Slow {
            fn run(&self, argv: &[String], _: &[(String, String)], _: Duration) -> Result<RunOut, String> {
                assert_eq!(argv[3], "clone");
                fs::create_dir_all(Path::new(argv.last().unwrap()).join(".git")).unwrap();
                Ok(RunOut { code: None, stdout: String::new(), stderr: String::new() })
            }
            fn stream(&self, _: &[String], _: &[(String, String)], _: Duration, _: &mut dyn FnMut(&str), _: &(dyn Fn() -> bool + Sync)) -> Result<Option<i32>, String> {
                unreachable!()
            }
            fn which(&self, _: &str) -> bool {
                true
            }
        }
        let base = tmp("half");
        for _ in 0..2 {
            assert!(set_up(&Slow, &base.join("kb"), "me/notes", None).unwrap_err().contains("too long"));
        }
        assert_eq!(fs::read_dir(&base).unwrap().count(), 0);
        fs::remove_dir_all(&base).unwrap();
    }

    /// Stopped in the middle of a commit, git must not leave its lock.
    #[test]
    fn a_slow_commit_leaves_no_lock() {
        let base = tmp("lock");
        sh(&base, "git init -q .; printf '#!/bin/sh\\nsleep 5\\n' > .git/hooks/pre-commit; chmod +x .git/hooks/pre-commit; echo a > a; git add a");
        named(&base);
        let o = git(&SystemRunner, &base, &["commit", "-qm", "x", "--", "a"], Duration::from_millis(700)).unwrap();
        assert_eq!(o.code, None);
        assert!(!base.join(".git/index.lock").exists());
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn who_can_read_it() {
        struct Web(std::sync::Mutex<Vec<String>>);
        impl Runner for Web {
            fn run(&self, argv: &[String], env: &[(String, String)], _: Duration) -> Result<RunOut, String> {
                assert!(env.contains(&("HOME".into(), "/nonexistent".into())));
                self.0.lock().unwrap().push(argv[5].clone());
                let (code, stderr) = match argv[5].rsplit('/').next().unwrap() {
                    "site" | "site.git" => (0, ""),
                    "own" => (128, "fatal: unable to access 'x': Could not resolve host: x"),
                    _ => (128, "fatal: Authentication failed for 'x'"),
                };
                Ok(RunOut { code: Some(code), stdout: String::new(), stderr: stderr.into() })
            }
            fn stream(&self, _: &[String], _: &[(String, String)], _: Duration, _: &mut dyn FnMut(&str), _: &(dyn Fn() -> bool + Sync)) -> Result<Option<i32>, String> {
                unreachable!()
            }
            fn which(&self, _: &str) -> bool {
                true
            }
        }
        let w = Web(std::sync::Mutex::new(Vec::new()));
        for u in ["git@github.com:me/site.git", "ssh://git@github.com:22/me/site", "https://gitlab.com/me/site"] {
            assert_eq!(is_public(&w, u), Some(true), "{u}");
        }
        assert_eq!((is_public(&w, "https://github.com/me/notes"), is_public(&w, "git@own.example:me/own"), is_public(&w, "/mnt/nas/notes.git")), (Some(false), None, Some(false)));
        assert_eq!(w.0.lock().unwrap()[..3], ["https://github.com/me/site.git", "https://github.com/me/site", "https://gitlab.com/me/site"]);
    }

    #[test]
    #[ignore = "asks GitHub and GitLab about two well-known repositories"]
    fn who_can_really_read_it() {
        for (u, want) in [
            ("git@github.com:cli/cli.git", Some(true)),
            ("https://gitlab.com/gitlab-org/gitlab-runner", Some(true)),
            ("https://github.com/cli/no-such-thing-here", Some(false)),
            ("https://no-such-host.invalid/a/b", None),
        ] {
            assert_eq!(is_public(&SystemRunner, u), want, "{u}");
        }
    }

    /// How often plain notes are taken for a login: numbers only.
    #[test]
    #[ignore = "reads the folder TABIT_KB_COUNT"]
    fn how_many_real_lines_look_like_a_login() {
        let d = PathBuf::from(std::env::var("TABIT_KB_COUNT").unwrap());
        let (mut n, mut hit, mut notes) = (0, 0, 0);
        for (p, _, _) in crate::kb::files(&d) {
            let t = fs::read_to_string(d.join(p)).unwrap_or_default();
            let k = t.lines().filter(|l| secret_in(l)).count();
            (n, hit, notes) = (n + t.lines().count(), hit + k, notes + usize::from(k > 0));
        }
        println!("{hit} of {n} lines, in {notes} notes");
    }

    #[test]
    fn addresses_people_type() {
        for (typed, want) in [
            ("", ""),
            ("me/notes", "https://github.com/me/notes"),
            ("github.com/me/notes/", "https://github.com/me/notes"),
            ("https://github.com/me/notes.git", "https://github.com/me/notes.git"),
            ("git@github.com:me/notes.git", "git@github.com:me/notes.git"),
            ("ssh://git@host.example:22/me/notes", "ssh://git@host.example:22/me/notes"),
        ] {
            assert_eq!(address(typed).as_deref(), Ok(want), "{typed}");
        }
        for bad in ["notes", "--upload-pack=x", "ext::sh -c x", "file:///etc", "/home/me/x", "http://github.com/a/b", "https://me:pw@github.com/a/b", "a/b/c/d", "a b/c", "../x"] {
            assert!(address(bad).is_err(), "{bad}");
        }
        assert!(same_place("git@github.com:Me/notes.git", "https://github.com/me/notes"));
        assert!(!same_place("git@github.com:me/notes", "https://github.com/me/other"));
    }

    #[test]
    fn a_new_folder_gets_a_first_note_and_a_full_one_is_left_alone() {
        let base = tmp("new");
        let r = at(&base);
        sh(&base, "git init -q --bare notes");
        let dir = base.join("a/kb");
        set_up(&r, &dir, "", None).unwrap();
        assert!(dir.join("notes/how-this-works.md").is_file() && is_repo(&dir));
        fs::write(dir.join("README.md"), "mine").unwrap();
        set_up(&r, &dir, "", None).unwrap();
        assert_eq!(fs::read_to_string(dir.join("README.md")).unwrap(), "mine");
        let full = base.join("full");
        fs::create_dir_all(&full).unwrap();
        fs::write(full.join("x.txt"), "x").unwrap();
        assert!(set_up(&r, &full, "", None).is_ok() && !is_repo(&full));
        // an address joins a repository without one, and never replaces one
        assert_eq!((can_take(&r, &dir), can_take(&r, &full), can_take(&r, &base.join("none"))), (Ok(3), Ok(1), Ok(0)));
        set_up(&r, &dir, "me/notes", Some("!'gh' auth git-credential")).unwrap();
        assert_eq!(sh(&dir, "git config --local --get-all credential.https://github.com.helper"), "!'gh' auth git-credential");
        assert!(can_take(&r, &dir).is_err());
        let r = SystemRunner; // without the stand-in for github.com
        assert_eq!(origin(&r, &dir), "https://github.com/me/notes");
        assert!(set_up(&r, &dir, "git@github.com:me/notes.git", None).is_ok());
        assert!(set_up(&r, &dir, "me/other", None).unwrap_err().contains("already belongs to"));
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn sync_goes_both_ways_and_stops_at_a_clash() {
        let base = tmp("sync");
        let r = SystemRunner;
        sh(&base, "git init -q --bare hub.git; git clone -q hub.git one 2>/dev/null; git clone -q hub.git two 2>/dev/null");
        let (one, two) = (base.join("one"), base.join("two"));
        named(&one);
        named(&two);
        fs::write(one.join("a.md"), "a\n").unwrap();
        assert_eq!(state(&r, &one)["changed"], 1);
        assert!(sync(&r, &one, "m", None, false).unwrap().contains("sent to GitHub"));
        assert_eq!(state(&r, &one), json!({ "repo": true, "remote": true, "changed": 0, "ahead": 0, "behind": 0 }));
        assert_eq!(sync(&r, &one, "m", None, false).unwrap(), "Everything is up to date");
        // a clone's files carry the day they changed
        sh(&base, "GIT_COMMITTER_DATE='2020-01-02T00:00:00Z' git -C one commit -q --amend --no-edit; git -C one push -qf; git clone -q hub.git three");
        own_times(&r, &base.join("three"));
        assert_eq!(sh(&base, if cfg!(target_os = "macos") { "stat -f %m three/a.md" } else { "stat -c %Y three/a.md" }), "1577923200");
        sh(&two, "git pull -q origin \"$(git -C ../one branch --show-current)\"; git branch -q -u \"origin/$(git -C ../one branch --show-current)\" 2>/dev/null || git checkout -q -B \"$(git -C ../one branch --show-current)\" \"origin/$(git -C ../one branch --show-current)\"");
        // only the files named are kept
        fs::write(two.join("b.md"), "b\n").unwrap();
        fs::write(two.join("half.md"), "somebody else's\n").unwrap();
        assert!(sync(&r, &two, "m", Some(&["b.md".to_string()]), false).unwrap().starts_with("1 changed file kept"));
        assert_eq!(state(&r, &two)["changed"], 1);
        fs::remove_file(two.join("half.md")).unwrap();
        assert!(sync(&r, &one, "m", None, false).unwrap().contains("new notes taken in"));
        assert!(one.join("b.md").is_file());
        // the same line on both sides: said, nothing half done, nothing lost
        fs::write(one.join("a.md"), "one\n").unwrap();
        fs::write(two.join("a.md"), "two\n").unwrap();
        sync(&r, &one, "m", None, false).unwrap();
        assert!(sync(&r, &two, "m", None, false).unwrap_err().to_string().contains("same lines"));
        assert_eq!(fs::read_to_string(two.join("a.md")).unwrap(), "two\n");
        assert_eq!(sh(&two, "git status --porcelain"), "");
        fs::remove_dir_all(&base).unwrap();
    }
}
