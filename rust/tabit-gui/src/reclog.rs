//! Record Log: what a terminal tab shows, kept in a text file.
//!
//! Right-click a tab or its terminal, Record Log. The file holds what the
//! tab showed already, then each finished line with its time. It is in
//! `~/tabit-logs`, only its owner can read it, and there is a new one each
//! day and after `MAX_BYTES`. No file is ever deleted by tabit.
//!
//! The lines are read from the terminal (`tabit_vte::rowlog`), so a tab that
//! runs already can be recorded. A tmux tab shows only tmux's own drawing:
//! there tmux hands over what the pane prints (`pipe-pane`), and a terminal
//! that is never shown turns it into lines.
//!
//! AI tabs are left out: they keep their conversation themselves.

use crate::app::{main_window, TabitApp};
use crate::session::{sh_quote, tmux_exact, SavedTab, TMUX_GTK_LIMIT};
use libc::c_void;
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};
use tabit_vte::events::{connect_void, idle_add, timeout_add};
use tabit_vte::gtk::{cstr, gtk_menu_item_new_with_label, gtk_menu_shell_append, gtk_separator_menu_item_new};
use tabit_vte::rowlog::RowLog;
use tabit_vte::VteTerminal;

/// A file that is this big gets a new one after it.
const MAX_BYTES: u64 = 50_000_000;
/// So long the screen must be quiet before the place in the log is looked
/// for again, after a new size or a full-screen program.
const QUIET: Duration = Duration::from_millis(400);
/// A device that never stops talking gets no longer than this.
const LONGEST: Duration = Duration::from_millis(1500);
/// The same after a start of tabit: a serial tab joins its console again
/// (2 s later on a Mac) and that draws its last page.
const JOINED: Duration = Duration::from_secs(4);
/// The end of the last file that is read to go on after it.
const LOOK_AT: u64 = 100_000;

pub fn log_dir() -> PathBuf {
    PathBuf::from(crate::session::expand_tilde("~/tabit-logs"))
}

/// The local time: (date, time to the second, milliseconds).
fn now() -> (String, String, u32) {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let secs = t.as_secs() as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&secs, &mut tm) };
    (
        format!("{:04}-{:02}-{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday),
        format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec),
        t.subsec_millis(),
    )
}

/// A tab's name as part of a file name.
fn file_stem(label: &str) -> String {
    let s: String = label.chars().map(|c| if c.is_alphanumeric() || "-.".contains(c) { c } else { '_' }).take(60).collect();
    let s = s.trim_matches(|c| c == '_' || c == '.').to_string();
    if s.is_empty() { "terminal".into() } else { s }
}

struct LogFile {
    dir: PathBuf,
    label: String,
    path: PathBuf,
    file: File,
    day: String,
    bytes: u64,
    /// The time at the start of each line.
    times: bool,
}

impl LogFile {
    fn create(dir: &Path, label: &str, times: bool) -> io::Result<Self> {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        let (day, time, _) = now();
        let base = format!("{}_{day}_{}", file_stem(label), time.replace(':', ""));
        let mut n = 1;
        let (path, file) = loop {
            let path = dir.join(if n == 1 { format!("{base}.log") } else { format!("{base}_{n}.log") });
            match OpenOptions::new().append(true).create_new(true).mode(0o600).open(&path) {
                Ok(f) => break (path, f),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && n < 1000 => n += 1,
                Err(e) => return Err(e),
            }
        };
        let mut log = LogFile { dir: dir.into(), label: label.into(), path, file, day: day.clone(), bytes: 0, times };
        log.put(&format!("# {} \u{2014} {day} {time}\n", label.replace(char::is_control, " ")))?;
        Ok(log)
    }

    /// Go on in `path` if it is of today, else in a new file. Also gives
    /// the last lines there, without their times.
    fn reopen(path: &Path, dir: &Path, label: &str, times: bool) -> io::Result<(Self, Vec<String>)> {
        let last = last_lines(path).unwrap_or_default();
        let (day, ..) = now();
        let meta = fs::metadata(path);
        let same_day = path.file_name().is_some_and(|n| n.to_string_lossy().contains(&format!("_{day}_")));
        let log = match (same_day, meta) {
            (true, Ok(m)) if m.is_file() && m.len() < MAX_BYTES => LogFile {
                dir: dir.into(),
                label: label.into(),
                path: path.into(),
                file: OpenOptions::new().append(true).open(path)?,
                day,
                bytes: m.len(),
                times,
            },
            _ => LogFile::create(dir, label, times)?,
        };
        Ok((log, last))
    }

    fn put(&mut self, text: &str) -> io::Result<()> {
        // moved, deleted, or saved anew by an editor: the lines go where
        // the name is, not into a file nobody can see
        let there = fs::metadata(&self.path).ok().map(|m| (m.dev(), m.ino()));
        let ours = self.file.metadata().ok().map(|m| (m.dev(), m.ino()));
        if there != ours {
            fs::DirBuilder::new().recursive(true).mode(0o700).create(&self.dir)?;
            self.file = OpenOptions::new().append(true).create(true).mode(0o600).open(&self.path)?;
        }
        self.file.write_all(text.as_bytes())?;
        self.bytes += text.len() as u64;
        Ok(())
    }

    fn lines(&mut self, lines: &[String]) -> io::Result<()> {
        if lines.is_empty() {
            return Ok(());
        }
        let (day, time, ms) = now();
        if day != self.day || self.bytes >= MAX_BYTES {
            *self = LogFile::create(&self.dir, &self.label, self.times)?;
        }
        let head = if self.times { format!("[{time}.{ms:03}] ") } else { String::new() };
        self.put(&lines.iter().map(|l| format!("{head}{l}\n")).collect::<String>())
    }

    /// A line of tabit's own.
    fn mark(&mut self, what: &str) -> io::Result<()> {
        let (_, time, _) = now();
        self.put(&format!("# --- {what} {time} ---\n"))
    }
}

/// The last lines of a log, without times and without tabit's own.
fn last_lines(path: &Path) -> io::Result<Vec<String>> {
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(LOOK_AT)))?;
    let mut raw = Vec::new();
    f.read_to_end(&mut raw)?;
    let text = String::from_utf8_lossy(&raw);
    // the first one may be cut
    Ok(text.lines().skip(usize::from(len > LOOK_AT)).filter(|l| !l.starts_with("# ")).map(|l| bare(l).to_string()).collect())
}

/// `[15:30:12.345] text` without the time.
fn bare(line: &str) -> &str {
    let time = |t: &str| {
        t.len() == 12
            && t.bytes().enumerate().all(|(i, b)| match i {
                2 | 5 => b == b':',
                8 => b == b'.',
                _ => b.is_ascii_digit(),
            })
    };
    match line.strip_prefix('[').and_then(|r| r.split_once("] ")) {
        Some((t, rest)) if time(t) => rest,
        _ => line,
    }
}

pub struct Recorder {
    /// The tab's own terminal, or the one tmux's output is put in.
    term: Rc<VteTerminal>,
    log: RowLog,
    file: LogFile,
    /// The place in the log is lost since then, and the last output.
    lost: Instant,
    moved: Instant,
    /// The longest wait before it is looked for.
    wait: Duration,
    waiting: bool,
    pipe: Option<TmuxPipe>,
    /// The tab's own terminal of a tmux tab and its last size: tmux sizes
    /// the pane after it.
    shown: Option<(Weak<VteTerminal>, (i64, i64))>,
    /// It could not write: told once, by `failed`.
    broken: bool,
    failed: Box<dyn Fn(String)>,
}

type Shared = Rc<RefCell<Recorder>>;

impl Recorder {
    fn new(term: Rc<VteTerminal>, log: RowLog, file: LogFile, wait: Duration, failed: Box<dyn Fn(String)>) -> Shared {
        let ptr = term.as_ptr();
        term.set_scrollback_lines(tabit_vte::rowlog::SCROLLBACK);
        let rec = Rc::new(RefCell::new(Recorder { term, log, file, lost: Instant::now(), moved: Instant::now(), wait, waiting: false, pipe: None, shown: None, broken: false, failed }));
        // the terminal keeps this for good; after Stop there is no recorder
        let weak = Rc::downgrade(&rec);
        connect_void(ptr, "contents-changed", move || {
            if let Some(rec) = weak.upgrade() {
                Recorder::on_output(&rec);
            }
        });
        rec
    }

    fn on_output(rec: &Shared) {
        let Ok(mut r) = rec.try_borrow_mut() else { return };
        r.follow_size();
        let term = Rc::clone(&r.term);
        match r.log.grab(&term) {
            Some(lines) => r.write(&lines),
            None => {
                r.moved = Instant::now();
                if !std::mem::replace(&mut r.waiting, true) {
                    r.lost = r.moved;
                    let weak = Rc::downgrade(rec);
                    timeout_add(100, move || Recorder::settle_soon(&weak));
                }
            }
        }
    }

    /// The tab has another size now: ask tmux for the pane's, off this thread.
    fn follow_size(&mut self) {
        let (Some((shown, size)), Some(pipe)) = (&mut self.shown, &self.pipe) else { return };
        let Some(t) = shown.upgrade() else { return };
        let is = (t.column_count(), t.row_count());
        if std::mem::replace(size, is) == is {
            return;
        }
        let (key, pane) = (pipe.key, pipe.pane.clone());
        std::thread::spawn(move || {
            let got = tmux(&["display-message", "-p", "-t", &pane, "#{pane_width} #{pane_height}"]).unwrap_or_default();
            let n: Vec<i64> = got.split_whitespace().filter_map(|n| n.parse().ok()).filter(|n| *n > 0).collect();
            if let [w, h] = n[..] {
                idle_add(move || {
                    if let Some(t) = HIDDEN.with(|h| h.borrow().get(&key).and_then(Weak::upgrade)) {
                        t.set_size(w, h);
                    }
                });
            }
        });
    }

    fn settle_soon(weak: &Weak<RefCell<Recorder>>) -> bool {
        let Some(rec) = weak.upgrade() else { return false };
        let Ok(mut r) = rec.try_borrow_mut() else { return true };
        // a console that is joined again draws its page late: no short cut
        let quiet = r.wait == LONGEST && r.moved.elapsed() >= QUIET;
        if !quiet && r.lost.elapsed() < r.wait {
            return true;
        }
        r.settle();
        false
    }

    fn settle(&mut self) {
        (self.waiting, self.wait) = (false, LONGEST);
        let term = Rc::clone(&self.term);
        let lines = self.log.settle(&term);
        self.write(&lines);
    }

    fn write(&mut self, lines: &[String]) {
        let missed = self.log.missed();
        if self.broken {
            return;
        }
        let said = match missed {
            Some(0) => self.file.mark("some lines may be missing here"),
            Some(n) => self.file.mark(&format!("{n} lines came too fast and are missing here")),
            None => Ok(()),
        };
        if let Err(e) = said.and_then(|()| self.file.lines(lines)) {
            self.broken = true;
            (self.failed)(e.to_string());
        }
    }

    /// The last lines and the unfinished one, then `why` it ends here.
    fn finish(&mut self, why: &str) {
        self.settle();
        if let Some(line) = self.log.unfinished(&self.term) {
            self.write(&[line]);
        }
        if !self.broken {
            let _ = self.file.mark(why);
        }
        self.pipe = None;
        self.term.set_scrollback_lines(tabit_vte::PLAIN_SCROLLBACK_LINES);
    }
}

// ---- tmux tabs ------------------------------------------------------

thread_local! {
    /// The terminals no one sees, by the number their reader has.
    static HIDDEN: RefCell<HashMap<u64, Weak<VteTerminal>>> = RefCell::new(HashMap::new());
}

/// tmux's `pipe-pane` of one pane, into a pipe that a thread reads.
struct TmuxPipe {
    key: u64,
    pane: String,
    fifo: PathBuf,
}

impl Drop for TmuxPipe {
    fn drop(&mut self) {
        HIDDEN.with(|h| h.borrow_mut().remove(&self.key));
        let _ = fs::remove_file(&self.fifo);
        // no command: tmux closes the pipe it has
        let _ = crate::ai_launch::run_timeout(Command::new("tmux").args(["pipe-pane", "-t", &self.pane]), TMUX_GTK_LIMIT);
    }
}

fn tmux(args: &[&str]) -> Result<String, String> {
    match crate::ai_launch::run_timeout(Command::new("tmux").args(args), TMUX_GTK_LIMIT) {
        Some((true, out)) => Ok(out),
        Some((false, out)) => Err(out.trim().to_string()),
        None => Err("tmux does not answer".into()),
    }
}

const PANE_FACTS: &str = "#{pane_id} #{pane_width} #{pane_height} #{cursor_x} #{alternate_on} #{pane_pipe}";

/// What tmux's pane shows, and its hidden terminal with that in it.
struct TmuxStart {
    term: Rc<VteTerminal>,
    pipe: TmuxPipe,
    /// The finished lines the pane held already.
    before: Vec<String>,
}

/// Have tmux hand over what the shown pane of `session` prints. `resume`:
/// a pipe that is there already is the one of the last tabit.
fn tmux_start(session: &str, fifo: &Path, resume: bool, on_end: impl Fn() + Send + 'static) -> Result<TmuxStart, String> {
    let facts = tmux(&["display-message", "-p", "-t", &tmux_exact(session), PANE_FACTS])?;
    let f: Vec<&str> = facts.split_whitespace().collect();
    let [pane, w, h, _, alt, piped] = f[..] else { return Err(format!("tmux says: {facts}")) };
    if piped == "1" && !resume {
        return Err("tmux already writes this pane to a file or a program (pipe-pane).".into());
    }
    let (w, h) = (w.parse().unwrap_or(80), h.parse().unwrap_or(24));
    let term = Rc::new(VteTerminal::new());
    term.set_scrollback_lines(tabit_vte::rowlog::SCROLLBACK);
    term.set_rewrap_on_resize(true);
    term.set_size(w, h);

    static KEY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let key = KEY.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let _ = fs::remove_file(fifo);
    let c = std::ffi::CString::new(fifo.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
    if unsafe { libc::mkfifo(c.as_ptr(), 0o600) } != 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    let pipe = TmuxPipe { key, pane: pane.to_string(), fifo: fifo.into() };
    HIDDEN.with(|h| h.borrow_mut().insert(key, Rc::downgrade(&term)));
    let path = fifo.to_path_buf();
    std::thread::spawn(move || {
        // opens once tmux's `cat` has it open too
        if let Ok(mut f) = File::open(&path) {
            let _ = fs::remove_file(&path);
            let mut buf = vec![0u8; 65536];
            while let Ok(n @ 1..) = f.read(&mut buf) {
                let part = buf[..n].to_vec();
                idle_add(move || {
                    if let Some(t) = HIDDEN.with(|h| h.borrow().get(&key).and_then(Weak::upgrade)) {
                        t.feed(&part);
                    }
                });
            }
        }
        idle_add(move || {
            // not when Stop closed it
            if HIDDEN.with(|h| h.borrow().contains_key(&key)) {
                on_end();
            }
        });
    });
    // one call, so nothing is printed between the picture and the pipe
    let cat = format!("exec cat > {}", sh_quote(&fifo.to_string_lossy()));
    let got = tmux(&[
        "display-message", "-p", "-t", pane, "#{cursor_x}", ";", "capture-pane", "-p", "-J", "-t", pane, "-S", "-", ";", "pipe-pane", "-t", pane, &cat,
    ]);
    let got = match got {
        Ok(g) => g,
        Err(e) => {
            // the thread still waits for a writer
            let _ = OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(fifo);
            return Err(e);
        }
    };
    let (x, shown) = got.split_once('\n').unwrap_or(("0", &got));
    let mut lines: Vec<String> = if alt == "1" { Vec::new() } else { shown.lines().map(str::to_string).collect() };
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    // the cursor's own line is not finished; it ends where the cursor is
    let x: usize = x.trim().parse().unwrap_or(0);
    let open = if x == 0 { String::new() } else { format!("{:x$}", lines.pop().unwrap_or_default().trim_end()) };
    let before: Vec<String> = lines.iter().map(|l| l.trim_end().to_string()).collect();
    let mut text: String = before.iter().map(|l| format!("{l}\r\n")).collect();
    text.push_str(&open);
    if !text.is_empty() {
        term.feed(text.as_bytes());
    }
    Ok(TmuxStart { term, pipe, before })
}

// ---- the tabs -------------------------------------------------------

/// The tab's log: its path, and whether it is being written (also after a
/// restart of tabit).
fn saved_log(saved: &SavedTab) -> Option<(PathBuf, bool)> {
    let v = saved.extra.get("log")?;
    let path = v.get("path")?.as_str().filter(|p| !p.is_empty())?;
    Some((path.into(), v.get("on").and_then(Value::as_bool).unwrap_or(false)))
}

fn set_saved_log(saved: &mut SavedTab, path: &Path, on: bool) {
    saved.extra.insert("log".into(), json!({ "path": path.to_string_lossy(), "on": on }));
}

/// What the menus offer for tab `id`: (label, what it does).
pub fn menu_items(app: &TabitApp, id: &str) -> Vec<(&'static str, &'static str)> {
    let Some(t) = app.tabs.iter().find(|t| t.id == id) else { return Vec::new() };
    if t.saved.is_note() || t.saved.is_ai() {
        return Vec::new();
    }
    let mut items = Vec::new();
    if t.rec.is_some() {
        items.push(("Stop Recording", "log-stop"));
    } else if t.child_alive {
        items.push(("Record Log", "log-start"));
    }
    if saved_log(&t.saved).is_some_and(|(p, _)| p.is_file()) {
        items.push(("Open Log", "log-open"));
        items.push(("Open Log Folder", "log-folder"));
    }
    items
}

/// Those items at the end of `menu`, below a line.
pub fn append_menu(app: &TabitApp, menu: *mut c_void, id: &str) {
    let items = menu_items(app, id);
    if !items.is_empty() {
        unsafe { gtk_menu_shell_append(menu, gtk_separator_menu_item_new()) };
    }
    for (label, op) in items {
        let mi = unsafe { gtk_menu_item_new_with_label(cstr(label).as_ptr()) };
        unsafe { gtk_menu_shell_append(menu, mi) };
        let id = id.to_string();
        connect_void(mi, "activate", move || {
            let id = id.clone();
            crate::remote_setup::on_app(move |app| app.log_action(&id, op));
        });
    }
}

impl TabitApp {
    /// A menu item of `menu_items`.
    pub(crate) fn log_action(&mut self, id: &str, op: &str) {
        match op {
            "log-start" => {
                if let Err(e) = self.log_start(id) {
                    log_failed("Could not record this tab", &e);
                }
            }
            "log-stop" => self.log_stop(id, "stopped"),
            _ => {
                let Some(path) = self.tabs.iter().find(|t| t.id == id).and_then(|t| Some(saved_log(&t.saved)?.0)) else { return };
                if op == "log-open" {
                    crate::app::glue::open_log_file(&path);
                } else if let Some(uri) = path.parent().and_then(|d| tabit_vte::gtk::filename_to_uri(&d.to_string_lossy())) {
                    tabit_vte::gtk::open_uri(&uri);
                }
            }
        }
    }

    fn log_start(&mut self, id: &str) -> Result<(), String> {
        self.log_open(id, None)
    }

    /// The tabs that were recorded when tabit ended go on.
    pub(crate) fn log_resume_all(&mut self) {
        let on: Vec<(String, PathBuf)> = self
            .tabs
            .iter()
            .filter(|t| t.rec.is_none() && t.child_alive && !t.saved.is_ai())
            .filter_map(|t| saved_log(&t.saved).filter(|(_, on)| *on).map(|(p, _)| (t.id.clone(), p)))
            .collect();
        for (id, path) in on {
            if let Err(e) = self.log_open(&id, Some(&path)) {
                eprintln!("[tabit] log of tab {id} not resumed: {e}");
            }
        }
    }

    fn log_open(&mut self, id: &str, resume: Option<&Path>) -> Result<(), String> {
        let times = self.settings.get("log_times").and_then(Value::as_bool).unwrap_or(true);
        let fifo = self.cfg_dir.join(format!("log-{id}.fifo"));
        let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) else { return Ok(()) };
        let Some(own) = t.terminal() else { return Ok(()) };
        if t.rec.is_some() {
            return Ok(());
        }
        let (dir, label) = (log_dir(), t.saved.label.clone());
        let session = t.saved.tmux_session();
        // asked first: a tab that cannot be recorded leaves no empty file
        let from_tmux = match &session {
            Some(s) => {
                let id = id.to_string();
                let end = move || {
                    let id = id.clone();
                    crate::remote_setup::on_app(move |app| app.log_stop(&id, "tmux ended it"));
                };
                Some(tmux_start(s, &fifo, resume.is_some(), end)?)
            }
            None => None,
        };
        let bad = |e: io::Error| format!("{}: {e}", dir.display());
        let (mut file, last) = match resume {
            Some(p) => LogFile::reopen(p, &dir, &label, times).map_err(bad)?,
            None => (LogFile::create(&dir, &label, times).map_err(bad)?, Vec::new()),
        };
        let (term, log, before, wait) = match (&from_tmux, resume) {
            (Some(s), Some(_)) => (Rc::clone(&s.term), RowLog::resume(&last), Vec::new(), LONGEST),
            (Some(s), None) => (Rc::clone(&s.term), RowLog::resume(&s.before), s.before.clone(), LONGEST),
            (None, Some(_)) => (Rc::clone(&own), RowLog::resume(&last), Vec::new(), JOINED),
            (None, None) => {
                let (log, before) = RowLog::start(&own);
                (Rc::clone(&own), log, before, LONGEST)
            }
        };
        let started = (|| {
            if resume.is_some() {
                return file.mark("tabit was started again");
            }
            // what was there has no time of its own
            if before.iter().any(|l| !l.trim().is_empty()) {
                file.put(&format!("{}\n", before.join("\n").trim_start_matches('\n')))?;
            }
            file.mark("recording from here")
        })();
        started.map_err(bad)?;
        let path = file.path.clone();
        let id_f = id.to_string();
        let failed = Box::new(move |e: String| {
            let id = id_f.clone();
            crate::remote_setup::on_app(move |app| {
                let path = app.log_path(&id).unwrap_or_default();
                app.log_stop(&id, "stopped");
                log_failed("The recording stopped", &format!("{}: {e}", path.display()));
            });
        });
        let rec = Recorder::new(term, log, file, wait, failed);
        if let Some(s) = from_tmux {
            let mut r = rec.borrow_mut();
            r.shown = Some((Rc::downgrade(&own), (own.column_count(), own.row_count())));
            r.pipe = Some(s.pipe);
        }
        set_saved_log(&mut t.saved, &path, true);
        t.rec = Some(rec);
        crate::groups_ui::set_rec_dot(t.status_lbl, Some(&path.to_string_lossy()));
        self.save_state_soon();
        Ok(())
    }

    fn log_path(&self, id: &str) -> Option<PathBuf> {
        let t = self.tabs.iter().find(|t| t.id == id)?;
        Some(t.rec.as_ref()?.try_borrow().ok()?.file.path.clone())
    }

    pub(crate) fn log_stop(&mut self, id: &str, why: &str) {
        let path = self.log_path(id);
        let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) else { return };
        let Some(rec) = t.rec.take() else { return };
        if let Ok(mut r) = rec.try_borrow_mut() {
            r.finish(why);
        }
        if let Some(p) = path {
            set_saved_log(&mut t.saved, &p, false);
        }
        crate::groups_ui::set_rec_dot(t.status_lbl, None);
        self.save_state_soon();
    }

    /// tabit ends: the lines so far are written, and the next start goes on.
    pub(crate) fn log_quit(&mut self) {
        for t in &mut self.tabs {
            let Some(rec) = t.rec.take() else { continue };
            if let Ok(mut r) = rec.try_borrow_mut() {
                r.finish("tabit ended");
                set_saved_log(&mut t.saved, &r.file.path, true);
            };
        }
    }

    /// A new day or a big file: the tab knows the file it is in now.
    pub(crate) fn log_paths_now(&mut self) {
        for t in &mut self.tabs {
            if let Some(r) = t.rec.as_ref().and_then(|r| r.try_borrow().ok()) {
                set_saved_log(&mut t.saved, &r.file.path, true);
            }
        }
    }
}

fn log_failed(what: &str, why: &str) {
    let win = main_window().unwrap_or(std::ptr::null_mut());
    tabit_vte::gtk::show_message(win, tabit_vte::gtk::GTK_MESSAGE_ERROR, what, Some(why));
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tabit-reclog-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    fn v(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|l| l.to_string()).collect()
    }

    /// The file's lines, a time in them shown as T.
    fn read(path: &Path) -> Vec<String> {
        let text = fs::read_to_string(path).unwrap();
        text.lines().map(|l| if bare(l) == l { l.to_string() } else { format!("T {}", bare(l)) }).collect()
    }

    #[test]
    fn a_tab_name_makes_a_file_name() {
        assert_eq!(file_stem("ttyUSB0"), "ttyUSB0");
        assert_eq!(file_stem("SN12 \u{2192} AP/../x (connect)"), "SN12___AP_.._x__connect");
        assert_eq!(file_stem("機房 3"), "機房_3");
        assert_eq!(file_stem("../.."), "terminal");
        assert_eq!(file_stem(""), "terminal");
        assert_eq!(file_stem(&"x".repeat(200)).len(), 60);
    }

    #[test]
    fn a_time_is_told_from_text_in_brackets() {
        assert_eq!(bare("[15:30:12.345] [    0.1] boot"), "[    0.1] boot");
        assert_eq!(bare("[15:30:12.345] "), "");
        for l in ["[    0.100000] boot", "[12:30] x", "[aa:bb:cc.ddd] x", "", "[15:30:12:345] x"] {
            assert_eq!(bare(l), l);
        }
    }

    #[test]
    fn a_log_is_private_goes_on_the_same_day_and_starts_anew_when_big() {
        let d = tmp("file");
        let mut log = LogFile::create(&d, "ttyUSB0", true).unwrap();
        assert_eq!(fs::metadata(&log.path).unwrap().mode() & 0o777, 0o600);
        assert_eq!(fs::metadata(&d).unwrap().mode() & 0o777, 0o700);
        log.lines(&v(&["one", "", "# reboot"])).unwrap();
        log.mark("stopped").unwrap();
        let path = log.path.clone();
        assert_eq!(read(&path)[1..4], v(&["T one", "T ", "T # reboot"]));
        assert_eq!(last_lines(&path).unwrap(), v(&["one", "", "# reboot"]));

        // the same second: a name of its own
        let two = LogFile::create(&d, "ttyUSB0", true).unwrap();
        assert_ne!(two.path, path);

        let (mut log, last) = LogFile::reopen(&path, &d, "ttyUSB0", false).unwrap();
        assert_eq!((log.path.clone(), last.len()), (path.clone(), 3));
        log.lines(&v(&["two"])).unwrap();
        assert_eq!(read(&path).last().unwrap(), "two");

        // an editor saves the file anew, then someone deletes it
        fs::write(d.join("new"), "edited\n").unwrap();
        fs::rename(d.join("new"), &path).unwrap();
        log.lines(&v(&["three"])).unwrap();
        assert_eq!(read(&path), v(&["edited", "three"]));
        fs::remove_dir_all(&d).unwrap();
        log.lines(&v(&["four"])).unwrap();
        assert_eq!(read(&path), v(&["four"]));

        log.bytes = MAX_BYTES;
        log.lines(&v(&["five"])).unwrap();
        assert_ne!(log.path, path);
        assert_eq!(read(&log.path).last().unwrap(), "five");
        log.day = "2020-01-01".into();
        let big = log.path.clone();
        log.lines(&v(&["six"])).unwrap();
        assert_ne!(log.path, big);

        // yesterday's file: a new one, but its last lines are known
        let old = d.join("ttyUSB0_2020-01-01_101010.log");
        fs::write(&old, "# ttyUSB0\n[10:10:10.001] a\n[10:10:10.002] b\n").unwrap();
        let (log, last) = LogFile::reopen(&old, &d, "ttyUSB0", true).unwrap();
        assert_ne!(log.path, old);
        assert_eq!(last, v(&["a", "b"]));
        fs::remove_dir_all(&d).unwrap();
    }

    fn wait_for(what: &str, mut ok: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(8);
        while !ok() {
            assert!(Instant::now() < end, "waited for {what}");
            tabit_vte::settle_vte();
        }
    }

    /// Called by the one test that may use GTK (note.rs).
    pub(crate) fn widget_checks() {
        a_terminal_is_recorded();
        a_tmux_pane_is_recorded();
    }

    fn rec_of(term: Rc<VteTerminal>, log: RowLog, d: &Path) -> Shared {
        Recorder::new(term, log, LogFile::create(d, "t", true).unwrap(), LONGEST, Box::new(|e| panic!("{e}")))
    }

    fn a_terminal_is_recorded() {
        let d = tmp("widget");
        let term = Rc::new(VteTerminal::new());
        term.set_scrollback_lines(1000);
        term.set_size(80, 24);
        let (log, _) = RowLog::start(&term);
        let rec = rec_of(Rc::clone(&term), log, &d);
        let path = rec.borrow().file.path.clone();
        term.feed(b"one\r\ntwo\r\nlog");
        wait_for("two lines", || read(&path).len() == 3);
        // another size: the place is found again by itself
        term.set_size(60, 20);
        term.feed(b"in: \r\nthree\r\n");
        wait_for("the line after it", || read(&path).last().unwrap() == "T three");
        // also when the device never stops talking
        term.set_size(70, 20);
        let mut n = 0;
        wait_for("a line in time", || {
            n += 1;
            term.feed(format!("n {n}\r\n").as_bytes());
            read(&path).last().unwrap().starts_with("T n ")
        });
        wait_for("all of them", || read(&path).len() == 5 + n);
        let all: Vec<String> = (1..=n).map(|i| format!("T n {i}")).collect();
        assert_eq!(read(&path)[5..], all);
        term.feed(b"last");
        tabit_vte::settle_vte();
        rec.borrow_mut().finish("stopped");
        let got = read(&path);
        assert_eq!(got[1..5], v(&["T one", "T two", "T login:", "T three"]));
        assert_eq!(got[5 + n], "T last");
        assert!(got[6 + n].starts_with("# --- stopped "));
        drop(rec);
        term.feed(b"\r\nafter\r\n");
        tabit_vte::settle_vte();
        assert_eq!(read(&path).len(), 7 + n);
        fs::remove_dir_all(&d).unwrap();
    }

    fn a_tmux_pane_is_recorded() {
        // the tests' own tmux server (TMUX_TMPDIR), never the user's
        if crate::session::which("tmux").is_none() || std::env::var_os("TMUX_TMPDIR").is_none() {
            return;
        }
        let d = tmp("tmux");
        fs::create_dir_all(&d).unwrap();
        let sess = format!("reclog{}", std::process::id());
        let say = d.join("say");
        let sh = format!("echo before; printf 'open '; while [ ! -e '{0}' ]; do sleep 0.05; done; cat '{0}'; sleep 60", say.display());
        tmux(&["new-session", "-d", "-x", "70", "-y", "20", "-s", &sess, &sh]).unwrap();
        wait_for("tmux", || tmux(&["capture-pane", "-p", "-t", &tmux_exact(&sess)]).is_ok_and(|t| t.contains("open")));
        let ended = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let e2 = std::sync::Arc::clone(&ended);
        let set = move || e2.store(true, std::sync::atomic::Ordering::Relaxed);
        let s = tmux_start(&sess, &d.join("p.fifo"), false, set).unwrap();
        assert_eq!(s.before, v(&["before"]));
        // a second one is refused: the first would stop silently
        assert!(tmux_start(&sess, &d.join("q.fifo"), false, || ()).is_err_and(|e| e.contains("pipe-pane")));
        let rec = rec_of(s.term, RowLog::resume(&s.before), &d);
        rec.borrow_mut().pipe = Some(s.pipe);
        let path = rec.borrow().file.path.clone();
        let long = "long ".repeat(40);
        fs::write(d.join("say.new"), format!("end\n\x1b[31mred\x1b[0m\n{long}\n")).unwrap();
        fs::rename(d.join("say.new"), &say).unwrap();
        wait_for("its lines", || read(&path).len() >= 4);
        assert_eq!(read(&path)[1..], v(&["T open end", "T red", &format!("T {}", long.trim_end())]));
        assert!(!d.join("p.fifo").exists());
        // the session ends: the tab is told
        tmux(&["kill-session", "-t", &tmux_exact(&sess)]).unwrap();
        wait_for("the end", || ended.load(std::sync::atomic::Ordering::Relaxed));
        drop(rec);
        fs::remove_dir_all(&d).unwrap();
    }
}
