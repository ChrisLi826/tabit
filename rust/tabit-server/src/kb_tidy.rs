//! The daily tidy-up of the notes. How it is done is the folder's own script
//! (`setup/kb_organize.sh`): it knows its index, its secret check, its rules.
//! tabit is the clock (06:00, or later when it was closed then), picks the AI
//! the user chose, and keeps what came out.
//!
//! The script runs on its own, so a restart of tabit does not cut it in half:
//! `flock` holds the lock file as long as it lives, and its exit code lands in
//! a file. The AI in it is not shut in: it uses git and a shell, as it must.

use crate::kb_curator::{Find, Writer};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const SCRIPT: &str = "setup/kb_organize.sh";
const HOUR: i32 = 6;
/// The network may not be up yet when tabit starts with the computer.
const FIRST_LOOK: Duration = Duration::from_secs(5 * 60);
const LOOK: Duration = Duration::from_secs(60);
const AGAIN: Duration = Duration::from_secs(30 * 60);
/// A run that takes longer than this hangs, and holds up the note keeper.
const LIMIT: Duration = Duration::from_secs(3 * 3600);
/// What the script says when another run of it is on, and `timeout` at its end.
const BUSY: i32 = 75;
const LATE: i32 = 124;

/// Whether these notes have a tidy-up of their own.
pub fn has_script(dir: &Path) -> bool {
    dir.join(SCRIPT).is_file()
}

/// Which AI does the short daily one, and which model the long one on Sunday.
#[derive(Debug, Clone, PartialEq)]
pub struct Who {
    pub day: Writer,
    pub sunday: String,
}

impl Who {
    /// From `kb_tidy_account`, `kb_tidy_model` and `kb_tidy_big`.
    pub fn of(settings: &serde_json::Map<String, Value>) -> Self {
        let get = |k: &str| settings.get(k).and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
        let who = get("kb_tidy_account");
        let (cli, account) = who.split_once(':').unwrap_or((&who, ""));
        let claudes = ["haiku", "sonnet", "opus"];
        let other = cli == "codex" || cli == "agy";
        let model = |k: &str, usual: &str| {
            let m = Some(get(k)).filter(|m| m != "auto").unwrap_or_default();
            match (other, claudes.contains(&m.as_str())) {
                (true, true) => String::new(),
                (false, false) => usual.to_string(),
                _ => m,
            }
        };
        let day = Writer { cli: if other { cli.into() } else { "claude".into() }, account: account.into(), model: model("kb_tidy_model", "sonnet") };
        Self { day, sunday: model("kb_tidy_big", "opus") }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Now {
    at: u64,
    /// The 06:00 it is for.
    slot: u64,
    big: bool,
    month: bool,
    by: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Book {
    /// Up to which 06:00 each kind is done. 0 = never looked.
    day: u64,
    sunday: u64,
    month: u64,
    run: Option<Now>,
    last_at: u64,
    last: String,
    ok: bool,
    by: String,
    /// The user asked for one now.
    asked: bool,
}

struct Files {
    share: PathBuf,
}

impl Files {
    fn f(&self, name: &str) -> PathBuf {
        self.share.join(name)
    }
    fn book(&self) -> Book {
        fs::read(self.f("kb_tidy.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }
    fn keep(&self, b: &Book) {
        let tmp = self.f(".kb_tidy.tmp");
        if serde_json::to_vec(b).is_ok_and(|v| write(&tmp, &v, 0o600)) {
            let _ = fs::rename(&tmp, self.f("kb_tidy.json"));
        }
    }
}

fn write(to: &Path, what: &[u8], mode: u32) -> bool {
    let _ = fs::remove_file(to);
    fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(to).and_then(|mut f| f.write_all(what)).is_ok()
}

/// The lock both AIs of the notes take, so they never work at the same time.
pub fn lock_file(share: &Path) -> PathBuf {
    share.join("kb_notes.lock")
}

/// Take that lock; it is given back when the file is dropped.
pub fn lock(share: &Path) -> Option<Held> {
    locked(share).map(Held)
}

/// The locked file itself: the lock lasts until the last program that has it
/// open closes it.
fn locked(share: &Path) -> Option<fs::File> {
    use std::os::fd::AsRawFd;
    let f = fs::OpenOptions::new().write(true).create(true).truncate(false).mode(0o600).open(lock_file(share)).ok()?;
    (unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0).then_some(f)
}

/// The lock, given back when dropped. By name, not just by closing the file: a
/// program that another thread starts at that moment has it open for an
/// instant too, and would keep the lock that long.
pub struct Held(fs::File);

impl Drop for Held {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        // SAFETY: a file of our own that is still open
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The newest 06:00 that is not after `t`, `back` days earlier: (when, day of
/// the week with Sunday 0, day of the month).
fn six(t: u64, back: i32) -> (u64, i32, i32) {
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        let at = t as libc::time_t;
        libc::localtime_r(&at, &mut tm);
        (tm.tm_hour, tm.tm_min, tm.tm_sec, tm.tm_isdst) = (HOUR, 0, 0, -1);
        let mut probe = tm;
        tm.tm_mday -= back + i32::from(libc::mktime(&mut probe) > at);
        let when = libc::mktime(&mut tm);
        (when.max(0) as u64, tm.tm_wday, tm.tm_mday)
    }
}

impl Book {
    /// The run that is due at `t`: (its 06:00, the long one, the monthly look).
    /// One that was missed is made up for once, however many days it was.
    /// "Tidy now" is always the short one.
    fn due(&self, t: u64) -> Option<(u64, bool, bool)> {
        let (slot, ..) = six(t, 0);
        // written while the clock was ahead: it says nothing about today
        let real = |done: u64| if done > t { slot.saturating_sub(1) } else { done };
        let missed = |done: u64, hit: fn(i32, i32) -> bool| {
            let done = real(done);
            !self.asked && (0..35).map(|back| six(t, back)).take_while(|(at, ..)| *at > done).any(|(_, week, month)| hit(week, month))
        };
        (self.asked || slot > real(self.day)).then(|| (slot, missed(self.sunday, |w, _| w == 0), missed(self.month, |_, m| m == 1)))
    }
}

fn quoted(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The program the script calls: its argument is "small" or "big", the prompt
/// is on its stdin.
fn ai_script(program: &str, who: &Who, path: &str) -> String {
    // its own folder first: Codex needs the node that lies beside it
    let own = Path::new(program).parent().map(|p| p.display().to_string()).filter(|p| p.starts_with('/'));
    let path = own.map_or_else(|| path.to_string(), |p| format!("{p}:{path}"));
    let mut s = format!("#!/bin/sh\n# written by tabit for one run\nexport PATH={}\n", quoted(&path));
    // tabit may itself have been started from an AI's shell
    s += "unset CLAUDECODE CLAUDE_CODE_ENTRYPOINT CLAUDE_CODE_SESSION_ID\n";
    if who.day.id() != "claude" {
        // keys and tokens around it would win over the account's own login
        s += "for v in $(env | sed -n 's/^\\(ANTHROPIC_[A-Za-z0-9_]*\\)=.*/\\1/p; s/^\\(CLAUDE_CODE_[A-Za-z0-9_]*\\)=.*/\\1/p'); do unset \"$v\"; done\n";
    }
    s += &format!("case \"$1\" in big) m={};; *) m={};; esac\n", quoted(&who.sunday), quoted(&who.day.model));
    let program = quoted(program);
    s += &match who.day.cli.as_str() {
        // no session file: the folder's own sweep would read it as a talk of yours
        "codex" => format!("exec {program} exec --ephemeral --dangerously-bypass-approvals-and-sandbox --skip-git-repo-check --color never ${{m:+-m \"$m\"}} -\n"),
        "agy" => format!("exec {program} --dangerously-skip-permissions ${{m:+--model \"$m\"}} -p \"$(cat)\"\n"),
        _ => format!("exec {program} -p --model \"$m\" --dangerously-skip-permissions\n"),
    };
    s
}

/// The command that runs `script` for at most `limit`, holds the lock as long
/// as it lives, and does not end with tabit. What it says goes to `out`, how it
/// ended to `code`: that one is written outside the lock, so that "someone else
/// has it" is told too. None when it is known already that someone has it.
#[cfg(not(target_os = "macos"))]
fn on_its_own(files: &Files, script: &Path, out: &Path, code: &Path, limit: Duration) -> Option<Command> {
    let mut c = Command::new("setsid");
    let line = "flock -n -o -E \"$5\" \"$6\" timeout -k 60 \"$1\" bash \"$2\" >\"$3\" 2>&1; echo $? >\"$4.new\"; mv \"$4.new\" \"$4\"";
    c.args(["-f", "sh", "-c", line, "sh"]).arg(limit.as_secs().to_string());
    c.arg(script).arg(out).arg(code).arg(BUSY.to_string()).arg(lock_file(&files.share));
    Some(c)
}

/// A Mac has no setsid, flock or timeout. The lock is taken here and handed
/// on as file 9; the script is a group of programs of its own (`set -m`), so
/// that the AI in it is stopped too when it takes too long.
#[cfg(target_os = "macos")]
fn on_its_own(files: &Files, script: &Path, out: &Path, code: &Path, limit: Duration) -> Option<Command> {
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    const LINE: &str = r#"set -m
bash "$2" >"$3" 2>&1 9>&- &
run=$!
(sleep "$1"; : >"$4.late"; kill -TERM -$run; sleep 60; kill -KILL -$run) 9>&- &
clock=$!
wait $run
c=$?
kill -TERM -$clock
[ -e "$4.late" ] && c="$5"
rm -f "$4.late"
exec 9>&-
echo $c >"$4.new"
mv "$4.new" "$4""#;
    let lock = locked(&files.share)?;
    let _ = fs::remove_file(format!("{}.late", code.display()));
    let mut c = Command::new("/bin/sh");
    // the outer one ends at once, so nobody has to wait for the inner one
    c.args(["-c", "/bin/sh -c \"$0\" sh \"$@\" &", LINE]).arg(limit.as_secs().to_string());
    c.arg(script).arg(out).arg(code).arg(LATE.to_string());
    unsafe {
        c.pre_exec(move || {
            if libc::setsid() < 0 || libc::dup2(lock.as_raw_fd(), 9) < 0 || libc::fcntl(9, libc::F_SETFD, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Some(c)
}

/// Start the script on its own.
fn start(files: &Files, dir: &Path, program: &str, who: &Who, run: &Now, asked: bool) -> Result<(), String> {
    let (ai, out, code) = (files.f("kb_tidy_ai.sh"), files.f("kb_tidy.out"), files.f("kb_tidy.code"));
    let _ = fs::remove_file(&code);
    let path = std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".into());
    if !write(&ai, ai_script(program, who, &path).as_bytes(), 0o700) || !write(&out, b"", 0o600) {
        return Err(format!("{} cannot be written", files.share.display()));
    }
    let Some(mut c) = on_its_own(files, &dir.join(SCRIPT), &out, &code, LIMIT) else {
        return write(&code, BUSY.to_string().as_bytes(), 0o600).then_some(()).ok_or_else(|| "it did not start".into());
    };
    c.current_dir(dir).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    c.env("KB_DIR", dir).env("KB_AI_RUN", &ai).env("KB_ORGANIZE_MODE", if run.big { "big" } else { "small" });
    c.env("KB_ORGANIZE_MONTHLY", if run.month { "1" } else { "0" });
    if !asked {
        c.env("KB_ORGANIZE_DUE", run.slot.to_string());
    }
    match c.status() {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(format!("it did not start ({s})")),
        Err(e) => Err(format!("it did not start: {e}")),
    }
}

/// The last thing the script said, for one line on a page.
fn words(out: &str) -> String {
    let line = out.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").trim_start_matches("kb: ");
    line.chars().filter(|c| !c.is_control()).take(400).collect()
}

/// Look whether the run that is on has ended, and write down how.
fn finish(files: &Files, b: &mut Book, t: u64) {
    let Some(run) = b.run.clone() else { return };
    let code = fs::read_to_string(files.f("kb_tidy.code")).ok().and_then(|s| s.trim().parse::<i32>().ok());
    // it takes the lock a moment after it was started, and writes its code a
    // moment after it gave it back
    if code.is_none() && ((run.at..run.at + 15).contains(&t) || lock(&files.share).is_none() || files.f("kb_tidy.code.new").exists()) {
        return;
    }
    let said = words(&fs::read_to_string(files.f("kb_tidy.out")).unwrap_or_default());
    for f in ["kb_tidy.code", "kb_tidy.out", "kb_tidy_ai.sh"] {
        let _ = fs::remove_file(files.f(f));
    }
    b.run = None;
    if code == Some(BUSY) {
        return; // another run of it is on: asked again later
    }
    (b.day, b.last_at, b.by, b.ok) = (run.slot, t, run.by.clone(), code == Some(0));
    if b.ok {
        // a long one that failed is still owed tomorrow
        b.sunday = if run.big { run.slot } else { b.sunday };
        b.month = if run.month { run.slot } else { b.month };
    }
    b.last = match code {
        Some(0) if said.is_empty() => "Tidied.".into(),
        Some(LATE) => "It was stopped: not finished after 3 hours.".into(),
        None => "It was cut off (the computer went off, or it was stopped).".into(),
        Some(n) if said.is_empty() => format!("It ended with an error ({n})."),
        _ => said,
    };
}

struct Ctl {
    over: AtomicBool,
}

/// Runs beside the web server while its switch is on.
pub struct Tidy {
    ctl: Arc<Ctl>,
    thread: std::thread::Thread,
}

/// The thread that looks, for `ask`.
static LOOKS: Mutex<Option<std::thread::Thread>> = Mutex::new(None);
/// One reads and writes the book at a time.
static BOOK: Mutex<()> = Mutex::new(());

impl Tidy {
    pub fn start(share: PathBuf, dir: PathBuf, who: Who, find: Find) -> Self {
        let ctl = Arc::new(Ctl { over: AtomicBool::new(false) });
        let c = Arc::clone(&ctl);
        let files = Files { share };
        {
            let _one = BOOK.lock().unwrap_or_else(|e| e.into_inner());
            let mut b = files.book();
            if b.day == 0 {
                // the first one is the next 06:00, not the moment it is turned on
                let (slot, ..) = six(now(), 0);
                (b.day, b.sunday, b.month) = (slot, slot, slot);
                files.keep(&b);
            }
        }
        let t = std::thread::spawn(move || {
            let mut wait = Instant::now() + FIRST_LOOK;
            while !c.over.load(Ordering::Acquire) {
                step(&files, &dir, &who, &find, &mut wait, &c);
                // someone may wait for the end of it
                let runs = files.book().run.is_some();
                std::thread::park_timeout(if runs { Duration::from_secs(3) } else { LOOK });
            }
        });
        let thread = t.thread().clone();
        *LOOKS.lock().unwrap_or_else(|e| e.into_inner()) = Some(thread.clone());
        Self { ctl, thread }
    }
}

impl Drop for Tidy {
    /// No more runs. One that is on ends by itself.
    fn drop(&mut self) {
        self.ctl.over.store(true, Ordering::Release);
        self.thread.unpark();
        let mut l = LOOKS.lock().unwrap_or_else(|e| e.into_inner());
        if l.as_ref().is_some_and(|t| t.id() == self.thread.id()) {
            *l = None;
        }
    }
}

fn step(files: &Files, dir: &Path, who: &Who, find: &Find, wait: &mut Instant, ctl: &Ctl) {
    let t = now();
    let (run, asked) = {
        let _one = BOOK.lock().unwrap_or_else(|e| e.into_inner());
        let mut b = files.book();
        if b.run.is_some() {
            finish(files, &mut b, t);
            if b.run.is_none() {
                *wait = Instant::now() + AGAIN;
                files.keep(&b);
            }
            return;
        }
        if !b.asked && Instant::now() < *wait {
            return;
        }
        let Some((slot, big, month)) = b.due(t) else { return };
        (Now { at: t, slot, big, month, by: who.day.label() }, b.asked)
    };
    let started = if !has_script(dir) {
        Err(format!("{SCRIPT} is not in these notes any more."))
    } else if lock(&files.share).is_none() {
        return; // the note keeper is at work: a minute later
    } else {
        find(&who.day)
    };
    if ctl.over.load(Ordering::Acquire) {
        return; // turned off while it looked
    }
    *wait = Instant::now() + AGAIN;
    let _one = BOOK.lock().unwrap_or_else(|e| e.into_inner());
    let mut b = files.book();
    b.asked = false;
    // written before it starts: a crash must not start it again and again
    b.run = Some(Now { at: now(), ..run.clone() });
    files.keep(&b);
    if let Err(why) = started.and_then(|p| start(files, dir, &p, who, &run, asked)) {
        (b.run, b.last_at, b.last, b.ok, b.by) = (None, now(), why, false, who.day.label());
        files.keep(&b);
    }
}

/// "Tidy now". False when it is not turned on.
pub fn ask(share: &Path) -> bool {
    let looks = LOOKS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let Some(t) = looks else { return false };
    {
        let _one = BOOK.lock().unwrap_or_else(|e| e.into_inner());
        let files = Files { share: share.into() };
        let mut b = files.book();
        if b.run.is_none() {
            b.asked = true;
            files.keep(&b);
        }
    }
    t.unpark();
    true
}

/// For the pages: whether it is on, runs, and how the last one ended.
pub fn state(share: &Path, dir: &Path) -> Value {
    let on = LOOKS.lock().unwrap_or_else(|e| e.into_inner()).is_some();
    let b = Files { share: share.into() }.book();
    let mut v = json!({ "has": has_script(dir), "on": on, "runs": on && (b.run.is_some() || b.asked) });
    if b.last_at > 0 {
        v["last"] = json!({ "at": b.last_at, "said": b.last, "ok": b.ok, "by": b.by });
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(y: i32, m: i32, d: i32, h: i32) -> u64 {
        unsafe {
            let mut tm: libc::tm = std::mem::zeroed();
            (tm.tm_year, tm.tm_mon, tm.tm_mday, tm.tm_hour, tm.tm_isdst) = (y - 1900, m - 1, d, h, -1);
            libc::mktime(&mut tm) as u64
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tabit-tidy-{name}-{}-{}", std::process::id(), now()));
        fs::create_dir_all(d.join("kb/setup")).unwrap();
        d
    }

    #[test]
    fn once_a_day_and_what_was_missed_once() {
        // 2026-12-27 is a Sunday
        let sat = at(2026, 12, 26, 6);
        let b = Book { day: sat, sunday: sat, month: sat, ..Book::default() };
        assert_eq!(b.due(at(2026, 12, 26, 23)), None, "done today");
        assert_eq!(b.due(at(2026, 12, 27, 5)), None, "not six yet");
        assert_eq!(b.due(at(2026, 12, 27, 7)), Some((at(2026, 12, 27, 6), true, false)));
        // closed on Sunday: Monday makes up for the long one
        assert_eq!(b.due(at(2026, 12, 28, 9)), Some((at(2026, 12, 28, 6), true, false)));
        // away over New Year: one run, long, with the monthly look
        assert_eq!(b.due(at(2027, 1, 6, 9)), Some((at(2027, 1, 6, 6), true, true)));
        let b = Book { day: at(2026, 12, 28, 6), sunday: at(2026, 12, 28, 6), month: sat, ..Book::default() };
        assert_eq!(b.due(at(2026, 12, 29, 6)), Some((at(2026, 12, 29, 6), false, false)));
        assert_eq!(Book { asked: true, ..b }.due(at(2026, 12, 28, 9)), Some((at(2026, 12, 28, 6), false, false)), "asked for");
        // by hand it is the short one; the long one is still owed
        assert_eq!(Book { day: sat, sunday: sat, month: sat, asked: true, ..Book::default() }.due(at(2026, 12, 28, 9)), Some((at(2026, 12, 28, 6), false, false)));
        // the clock was a month ahead when it was written
        let far = at(2027, 1, 30, 6);
        let b = Book { day: far, sunday: far, month: far, ..Book::default() };
        assert_eq!(b.due(at(2026, 12, 28, 9)), Some((at(2026, 12, 28, 6), false, false)));
    }

    #[test]
    fn the_picked_ai_gets_its_own_models() {
        let who = |v: Value| Who::of(v.as_object().unwrap());
        let w = who(json!({}));
        assert_eq!((w.day.id(), w.day.model, w.sunday), ("claude".into(), "sonnet".into(), "opus".into()));
        let w = who(json!({ "kb_tidy_account": "codex:work", "kb_tidy_model": "sonnet", "kb_tidy_big": "gpt-6" }));
        assert_eq!((w.day.id(), w.day.model, w.sunday), ("codex:work".into(), String::new(), "gpt-6".into()));
        let w = who(json!({ "kb_tidy_account": "claude:me", "kb_tidy_model": "gpt-6", "kb_tidy_big": "auto" }));
        assert_eq!((w.day.id(), w.day.model, w.sunday), ("claude:me".into(), "sonnet".into(), "opus".into()));
    }

    /// The whole way with a stand-in script and AI, for each kind of program.
    #[test]
    fn a_run_starts_the_script_and_keeps_its_last_words() {
        let d = scratch("run");
        let (kb, share) = (d.join("kb"), d.clone());
        fs::write(kb.join(SCRIPT), "echo first; echo \"$KB_ORGANIZE_MODE $KB_ORGANIZE_MONTHLY ${KB_ORGANIZE_DUE:-asked} $PWD\" >> mode; printf 'do it' | \"$KB_AI_RUN\" big; exit \"$(cat code 2>/dev/null || echo 0)\"\n").unwrap();
        let ai = d.join("it's ai");
        write(&ai, b"#!/bin/sh\necho \"$@ [$(cat)] $ANTHROPIC_X\"\n", 0o755);
        let files = Files { share: share.clone() };
        let run_with = |id: &str, big: &str| {
            let who = Who::of(json!({ "kb_tidy_account": id, "kb_tidy_big": big }).as_object().unwrap());
            let run = Now { at: now(), slot: 100, big: true, month: true, by: who.day.label() };
            let mut b = Book { day: 1, sunday: 1, month: 1, run: Some(run.clone()), ..Book::default() };
            start(&files, &kb, ai.to_str().unwrap(), &who, &run, true).unwrap();
            for _ in 0..200 {
                finish(&files, &mut b, now());
                if b.run.is_none() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(b.run.is_none(), "it ended");
            b
        };
        let b = run_with("claude", "opus");
        assert_eq!((b.last.as_str(), b.ok, b.day, b.sunday, b.month), ("-p --model opus --dangerously-skip-permissions [do it]", true, 100, 100, 100));
        assert_eq!(run_with("codex", "auto").last, "exec --ephemeral --dangerously-bypass-approvals-and-sandbox --skip-git-repo-check --color never - [do it]");
        assert_eq!(run_with("codex:work", "gpt-6").last, "exec --ephemeral --dangerously-bypass-approvals-and-sandbox --skip-git-repo-check --color never -m gpt-6 - [do it]");
        assert_eq!(run_with("agy", "gemini").last, "--dangerously-skip-permissions --model gemini -p do it []");
        assert_eq!(fs::read_to_string(kb.join("mode")).unwrap().lines().next().unwrap(), format!("big 1 asked {}", kb.canonicalize().unwrap().display()));
        // one that fails: told, and the long one is still owed
        fs::write(kb.join("code"), "3").unwrap();
        let b = run_with("claude", "opus");
        assert_eq!((b.ok, b.day, b.sunday, b.month), (false, 100, 1, 1));
        // the note keeper took the lock first: not today's run lost, but asked again
        fs::remove_file(kb.join("code")).unwrap();
        let held = lock(&share).unwrap();
        let b = run_with("claude", "opus");
        assert_eq!((b.last.as_str(), b.day, b.last_at), ("", 1, 0));
        drop(held);
        // another run of the script is on: nothing is written down
        fs::write(kb.join("code"), "75").unwrap();
        let b = run_with("claude", "opus");
        assert_eq!((b.last.as_str(), b.day, b.last_at), ("", 1, 0));
        assert!(!files.f("kb_tidy_ai.sh").exists(), "nothing is left behind");
        fs::remove_dir_all(&d).unwrap();
    }

    /// One that hangs is stopped with all it started, the lock is held until
    /// then, and it is told.
    #[test]
    fn a_run_that_hangs_is_stopped() {
        let d = scratch("late");
        let script = d.join("kb").join(SCRIPT);
        // the AI in it is a program of its own
        fs::write(&script, "sleep 300 & echo $! > pid; wait\n").unwrap();
        let (files, out, code) = (Files { share: d.clone() }, d.join("kb_tidy.out"), d.join("kb_tidy.code"));
        let mut c = on_its_own(&files, &script, &out, &code, Duration::from_secs(1)).unwrap();
        let from = Instant::now();
        assert!(c.current_dir(&d).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap().success());
        drop(c);
        assert!(from.elapsed() < Duration::from_millis(900), "it does not wait for the script");
        while !d.join("pid").exists() && from.elapsed() < Duration::from_secs(1) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(lock(&d).is_none(), "held while it runs");
        while !code.exists() && from.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(fs::read_to_string(&code).unwrap().trim(), LATE.to_string());
        assert!(lock(&d).is_some(), "given back");
        let pid: i32 = fs::read_to_string(d.join("pid")).unwrap().trim().parse().unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert_ne!(unsafe { libc::kill(pid, 0) }, 0, "what it started is stopped too");
        fs::remove_dir_all(&d).unwrap();
    }

    /// For a real run by hand: writes what tabit would run, for `TABIT_TIDY_WHO`
    /// (claude, codex, agy) with `TABIT_TIDY_MODEL`, into `TABIT_TIDY_TO`.
    #[test]
    #[ignore = "a tool, not a check"]
    fn writes_what_would_run() {
        let var = |k: &str| std::env::var(k).unwrap();
        let who = Who { day: Writer { cli: var("TABIT_TIDY_WHO"), account: String::new(), model: var("TABIT_TIDY_MODEL") }, sunday: var("TABIT_TIDY_MODEL") };
        assert!(write(Path::new(&var("TABIT_TIDY_TO")), ai_script(&var("TABIT_TIDY_PROGRAM"), &who, "/usr/local/bin:/usr/bin:/bin").as_bytes(), 0o700));
    }

    #[test]
    fn it_waits_for_the_note_keeper_and_is_told_when_it_was_cut_off() {
        let d = scratch("lock");
        let held = lock(&d).unwrap();
        assert!(lock(&d).is_none());
        let files = Files { share: d.clone() };
        let mut b = Book { run: Some(Now { at: now() - 60, slot: 7, ..Now::default() }), ..Book::default() };
        finish(&files, &mut b, now());
        assert!(b.run.is_some(), "someone holds the lock: it still runs");
        drop(held);
        finish(&files, &mut b, now());
        assert_eq!((b.run, b.ok, b.day), (None, false, 7));
        assert!(b.last.contains("cut off"));
        fs::remove_dir_all(&d).unwrap();
    }
}
