//! Record Log: what a terminal tab prints, kept in a text file.
//!
//! Right-click a tab or its terminal, Record Log. The file holds what the
//! tab showed already, then each finished line with its time. It is in
//! `~/tabit-logs`, only its owner can read it, and there is a new one each
//! day and after `MAX_BYTES`. No file is ever deleted by tabit.
//!
//! The lines are made from the bytes the program sends (`tabit_core::lines`),
//! never from the screen: what the screen shows does not say what was
//! cleared, drawn twice, or drawn by vi. The bytes come from
//! - a tmux tab: tmux hands over what the pane prints (`pipe-pane`);
//! - a serial tab on `screen`: the raw log that `screen` writes itself, which
//!   goes on while tabit is closed;
//! - any other tab: a relay between the program and VTE (`tabit_vte::tap`).
//!
//! AI tabs are left out: they keep their conversation themselves.

use crate::app::{main_window, TabitApp};
use crate::session::{sh_quote, tmux_exact, SavedTab, TMUX_GTK_LIMIT};
use libc::c_void;
use serde_json::{json, Value};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tabit_core::lines::LineMaker;
use tabit_vte::events::{connect_void, timeout_add};
use tabit_vte::gtk::{cstr, gtk_menu_item_new_with_label, gtk_menu_shell_append, gtk_separator_menu_item_new};
use tabit_vte::tap::Tap;

/// A file that is this big gets a new one after it.
const MAX_BYTES: u64 = 50_000_000;
/// So many files in one day are enough: something prints without an end.
const MAX_FILES: u32 = 40;
/// A log must not fill the disk: it stops with this much left.
const KEEP_FREE: u64 = 500_000_000;
/// The end of the last file that is read to go on after it.
const LOOK_AT: u64 = 100_000;
/// The end of screen's raw log that a new recording begins with.
const SHOWN: u64 = 1_000_000;
const MISSING: &str = "some lines may be missing here";
/// So many last lines tell the place in what tmux still holds.
const SAME: usize = 5;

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
    /// Files of this recording today.
    files: u32,
    /// Bytes until the disk is looked at again.
    check: u64,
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
        let mut log = LogFile { dir: dir.into(), label: label.into(), path, file, day: day.clone(), bytes: 0, files: 1, check: 0, times };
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
                files: 1,
                check: 0,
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
        let len = text.len() as u64;
        self.check = self.check.saturating_sub(len);
        if self.check == 0 {
            self.check = 1_000_000;
            if free_space(&self.dir).is_some_and(|free| free < KEEP_FREE) {
                return Err(io::Error::other("the disk is nearly full"));
            }
        }
        self.file.write_all(text.as_bytes())?;
        self.bytes += len;
        Ok(())
    }

    fn lines(&mut self, lines: &[String]) -> io::Result<()> {
        if lines.is_empty() {
            return Ok(());
        }
        let (day, time, ms) = now();
        if day != self.day || self.bytes >= MAX_BYTES {
            let files = if day == self.day { self.files + 1 } else { 1 };
            if files > MAX_FILES {
                return Err(io::Error::other(format!("{MAX_FILES} full files today are enough")));
            }
            *self = LogFile { files, ..LogFile::create(&self.dir, &self.label, self.times)? };
        }
        let head = if self.times { format!("[{time}.{ms:03}] ") } else { String::new() };
        self.put(&lines.iter().map(|l| format!("{head}{l}\n")).collect::<String>())
    }

    /// Lines whose time nobody knows.
    fn plain(&mut self, lines: &[String]) -> io::Result<()> {
        if lines.iter().all(|l| l.trim().is_empty()) {
            return Ok(());
        }
        self.put(&format!("{}\n", lines.join("\n")))
    }

    /// A line of tabit's own.
    fn mark(&mut self, what: &str) -> io::Result<()> {
        let (_, time, _) = now();
        self.put(&format!("# --- {what} {time} ---\n"))
    }
}

fn free_space(dir: &Path) -> Option<u64> {
    let c = std::ffi::CString::new(dir.to_string_lossy().as_bytes()).ok()?;
    let mut v: libc::statvfs = unsafe { std::mem::zeroed() };
    #[allow(clippy::unnecessary_cast)] // u32 on a Mac
    (unsafe { libc::statvfs(c.as_ptr(), &mut v) } == 0).then(|| v.f_bavail as u64 * v.f_frsize as u64)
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

/// The log being written, fed from the thread that has the bytes.
struct Writer {
    maker: LineMaker,
    file: LogFile,
    /// It ended, or could not write.
    over: bool,
    failed: Box<dyn Fn(String) + Send>,
}

type Shared = Arc<Mutex<Writer>>;

fn lock(w: &Shared) -> MutexGuard<'_, Writer> {
    w.lock().unwrap_or_else(|e| e.into_inner())
}

impl Writer {
    fn feed(&mut self, bytes: &[u8]) {
        if !self.over {
            let lines = self.maker.feed(bytes);
            let done = self.file.lines(&lines);
            self.check(done);
        }
    }

    fn check(&mut self, done: io::Result<()>) {
        if let Err(e) = done {
            self.over = true;
            (self.failed)(e.to_string());
        }
    }

    /// The unfinished line, then `why` it ends here. True: there was one.
    fn finish(&mut self, why: &str) -> bool {
        if self.over {
            return false;
        }
        let rest: Vec<String> = self.maker.rest().into_iter().collect();
        let _ = self.file.lines(&rest).and_then(|()| self.file.mark(why));
        self.over = true;
        !rest.is_empty()
    }
}

/// Where the bytes come from; dropped, they stop.
enum Source {
    Tap(Tap),
    Tmux { _open: TmuxPipe },
    Follow(Follow),
}

impl Drop for Source {
    fn drop(&mut self) {
        if let Source::Tap(t) = self {
            t.listen(None);
            t.go();
        }
    }
}

pub struct Recorder {
    writer: Shared,
    source: Source,
}

impl Recorder {
    fn finish(&self, why: &str) -> bool {
        if let Source::Follow(f) = &self.source {
            // what screen has written by now
            f.read();
        }
        lock(&self.writer).finish(why)
    }

    fn path(&self) -> PathBuf {
        lock(&self.writer).file.path.clone()
    }
}

// ---- tmux tabs ------------------------------------------------------

/// tmux's `pipe-pane` of one pane, into a pipe that a thread reads.
struct TmuxPipe {
    pane: String,
    stop: Arc<AtomicBool>,
}

impl Drop for TmuxPipe {
    fn drop(&mut self) {
        // also when tmux does not answer: the thread closes its end
        self.stop.store(true, Ordering::Relaxed);
        // no command: tmux closes the pipe it has, and the thread ends
        if tmux(&["pipe-pane", "-t", &self.pane]).is_err() {
            let pane = self.pane.clone();
            std::thread::spawn(move || {
                let mut close = Command::new("tmux");
                crate::ai_launch::run_timeout(close.args(["pipe-pane", "-t", &pane]), Duration::from_secs(20))
            });
        }
    }
}

fn tmux(args: &[&str]) -> Result<String, String> {
    match crate::ai_launch::run_timeout(Command::new("tmux").args(args), TMUX_GTK_LIMIT) {
        Some((true, out)) => Ok(out),
        Some((false, out)) => Err(out.trim().to_string()),
        None => Err("tmux does not answer".into()),
    }
}

/// The shown pane of a session as tmux has it.
struct Pane {
    id: String,
    cols: usize,
    other_screen: bool,
    /// tmux writes it to a file or a program already.
    piped: bool,
    /// When its session was made, in seconds.
    made: u64,
}

fn tmux_pane(session: &str) -> Result<Pane, String> {
    let facts = tmux(&["display-message", "-p", "-t", &tmux_exact(session), "#{pane_id} #{pane_width} #{alternate_on} #{pane_pipe} #{session_created}"])?;
    let f: Vec<&str> = facts.split_whitespace().collect();
    let [id, cols, other, piped, made] = f[..] else { return Err(format!("tmux says: {facts}")) };
    Ok(Pane { id: id.into(), cols: cols.parse().unwrap_or(80), other_screen: other == "1", piped: piped == "1", made: made.parse().unwrap_or(0) })
}

/// Have tmux hand over what the pane prints from now on: `feed` gets it, and
/// `ended` is called when tmux closes it. Gives what the pane held already
/// and its unfinished line.
fn tmux_pipe(
    pane: &Pane,
    fifo: &Path,
    mut feed: impl FnMut(&[u8]) + Send + 'static,
    ended: impl FnOnce() + Send + 'static,
) -> Result<(TmuxPipe, Vec<String>, String), String> {
    let _ = fs::remove_file(fifo);
    let c = std::ffi::CString::new(fifo.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
    if unsafe { libc::mkfifo(c.as_ptr(), 0o600) } != 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    let path = fifo.to_path_buf();
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = Arc::clone(&stop);
    std::thread::spawn(move || {
        // opens once tmux's `cat` has it open too
        let Ok(mut f) = File::open(&path) else { return };
        let _ = fs::remove_file(&path);
        let mut buf = vec![0u8; 65536];
        while let Ok(n @ 1..) = f.read(&mut buf) {
            if stopped.load(Ordering::Relaxed) {
                break;
            }
            feed(&buf[..n]);
        }
        ended();
    });
    // one call, so nothing is printed between the picture and the pipe
    let quoted = sh_quote(&fifo.to_string_lossy());
    let cat = format!("[ -p {quoted} ] && exec cat > {quoted}");
    let id = pane.id.as_str();
    let got = tmux(&[
        "display-message", "-p", "-t", id, "#{cursor_x}", ";", "capture-pane", "-p", "-J", "-t", id, "-S", "-", ";", "pipe-pane", "-t", id, &cat,
    ]);
    let got = match got {
        Ok(g) => g,
        Err(e) => {
            // the thread still waits for a writer
            let _ = OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(fifo);
            return Err(e);
        }
    };
    let pipe = TmuxPipe { pane: pane.id.clone(), stop };
    let (x, shown) = got.split_once('\n').unwrap_or(("0", &got));
    let mut lines: Vec<String> = if pane.other_screen { Vec::new() } else { shown.lines().map(|l| l.trim_end().to_string()).collect() };
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    // the cursor's own line is not finished; it ends where the cursor is
    let x: usize = x.trim().parse().unwrap_or(0);
    let open = if x == 0 { String::new() } else { format!("{:x$}", lines.pop().unwrap_or_default()) };
    Ok((pipe, lines, open))
}

/// The lines of `now` after the place where `old` ends, and whether that
/// place is sure: a line that comes over and over can fit in many places.
/// None: it is not there.
fn after<'a>(old: &[String], now: &'a [String]) -> Option<(&'a [String], bool)> {
    let old: Vec<&String> = old.iter().filter(|l| !l.trim().is_empty()).collect();
    // enough to tell, and quick when tmux holds many lines that are the same
    let old = &old[old.len().saturating_sub(200)..];
    let at: Vec<usize> = (0..now.len()).filter(|i| !now[*i].trim().is_empty()).collect();
    // how many lines before the end of `n` lines are the last ones of `old`
    let same = |n: usize| (0..n.min(old.len())).take_while(|k| now[at[n - 1 - k]] == *old[old.len() - 1 - k]).count();
    let fits: Vec<(usize, usize)> = (1..=at.len()).map(|n| (same(n), n)).filter(|(s, _)| *s >= SAME.min(old.len()).max(1)).collect();
    let (most, n) = fits.iter().max()?;
    Some((&now[at[n - 1] + 1..], fits.iter().filter(|(s, _)| s == most).count() == 1))
}

// ---- serial tabs on `screen` ----------------------------------------

/// Where a file is read.
struct Place {
    path: PathBuf,
    at: u64,
    /// The start of the line that is not finished.
    line: u64,
}

type Feed = Box<dyn FnMut(&[u8]) + Send>;
/// The raw log there is by now: that of a `screen` that has just started
/// may come a moment later.
type Newest = Box<dyn Fn() -> Option<PathBuf> + Send>;

/// Reads what is added to a file.
struct Follow {
    place: Arc<Mutex<(Place, Feed)>>,
    stop: Arc<AtomicBool>,
}

impl Drop for Follow {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Follow {
    fn start(place: Place, newest: Option<Newest>, feed: impl FnMut(&[u8]) + Send + 'static) -> Self {
        let f = Follow { place: Arc::new(Mutex::new((place, Box::new(feed)))), stop: Arc::default() };
        let (place, stop) = (Arc::clone(&f.place), Arc::clone(&f.stop));
        std::thread::spawn(move || {
            let mut turn = 0;
            while !stop.load(Ordering::Relaxed) {
                Follow::read_on(&place);
                turn += 1;
                // for half a minute, twice a second
                if turn < 300 && turn % 5 == 0 {
                    if let Some(new) = newest.as_ref().and_then(|n| n()) {
                        let mut p = place.lock().unwrap_or_else(|e| e.into_inner());
                        if new > p.0.path {
                            if p.0.at > p.0.line {
                                (p.1)(b"\n");
                            }
                            p.0 = Place { path: new, at: 0, line: 0 };
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        f
    }

    fn read_on(place: &Mutex<(Place, Feed)>) {
        let mut p = place.lock().unwrap_or_else(|e| e.into_inner());
        let (place, feed) = &mut *p;
        if !fs::metadata(&place.path).is_ok_and(|m| m.len() > place.at) {
            return;
        }
        let Ok(mut f) = File::open(&place.path) else { return };
        if f.seek(SeekFrom::Start(place.at)).is_err() {
            return;
        }
        let mut buf = vec![0u8; 65536];
        while let Ok(n @ 1..) = f.read(&mut buf) {
            feed(&buf[..n]);
            if let Some(i) = buf[..n].iter().rposition(|b| *b == b'\n') {
                place.line = place.at + i as u64 + 1;
            }
            place.at += n as u64;
        }
    }

    fn read(&self) {
        Follow::read_on(&self.place);
    }

    /// The file, and where the line that is not finished begins.
    fn place(&self) -> (PathBuf, u64) {
        let p = self.place.lock().unwrap_or_else(|e| e.into_inner());
        (p.0.path.clone(), p.0.line)
    }
}

/// The raw log of the `screen` that a serial tab shows, and the session's
/// name; screen.sh names both after the device.
fn screen_log(argv: &[String], dir: &Path) -> Option<(PathBuf, String)> {
    let dev = argv.first().filter(|a| a.ends_with("/screen.sh")).and(argv.get(1))?;
    let name = dev.rsplit('/').next().filter(|n| !n.is_empty())?;
    let start = format!("screen-{name}-");
    let log = fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).filter(|p| {
        let n = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        // screen-ttyUSB0-20261230-154620.log
        n.strip_prefix(&start).and_then(|r| r.strip_suffix(".log")).is_some_and(|t| t.len() == 15 && t.bytes().all(|b| b.is_ascii_digit() || b == b'-'))
    });
    Some((log.max()?, format!("ap-{name}")))
}

// ---- the tabs -------------------------------------------------------

/// The tab's log: its path, and whether it is being written (also after a
/// restart of tabit).
fn saved_log(saved: &SavedTab) -> Option<(PathBuf, bool)> {
    let v = saved.extra.get("log")?;
    let path = v.get("path")?.as_str().filter(|p| !p.is_empty())?;
    Some((path.into(), v.get("on").and_then(Value::as_bool).unwrap_or(false)))
}

/// The last line of the log is one that was not finished when tabit ended.
fn saved_open(saved: &SavedTab) -> bool {
    saved.extra.get("log").and_then(|v| v.get("open")).and_then(Value::as_bool).unwrap_or(false)
}

fn set_saved_log(saved: &mut SavedTab, path: &Path, on: bool) {
    saved.extra.insert("log".into(), json!({ "path": path.to_string_lossy(), "on": on }));
}

/// How far `screen`'s raw log was read when tabit ended.
fn saved_place(saved: &SavedTab) -> Option<(PathBuf, u64)> {
    let v = saved.extra.get("log")?;
    Some((v.get("raw")?.as_str()?.into(), v.get("at")?.as_u64()?))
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

/// A plain tab's recording begins once VTE has drawn all it was sent.
struct TapStart {
    writer: Shared,
    tap: Tap,
    term: std::rc::Weak<tabit_vte::VteTerminal>,
    resume: bool,
    /// The last lines of the log, when the terminal still shows them.
    known: Vec<String>,
}

impl TapStart {
    fn begin(&self) {
        let mut w = lock(&self.writer);
        // stopped meanwhile: that let the program go on
        let Some(term) = self.term.upgrade().filter(|_| !w.over) else { return };
        let other = self.tap.answer() == Some(true);
        let (shown, open) = if other { Default::default() } else { term.text_so_far() };
        let new = if self.known.is_empty() { &shown[..] } else { after(&self.known, &shown).map_or(&[][..], |(new, _)| new) };
        let what = if self.resume { "tabit was started again" } else { "recording from here" };
        let late = self.tap.answer().is_none() && self.tap.is_on();
        let said = if late { w.file.mark(MISSING) } else { Ok(()) };
        let done = said.and_then(|()| w.file.plain(new)).and_then(|()| w.file.mark(what));
        w.check(done);
        let maker = LineMaker::new(self.tap.cols().unwrap_or(80), &open);
        w.maker = if other { maker.on_other_screen() } else { maker };
        drop(w);
        let (to, tap) = (Arc::clone(&self.writer), self.tap.clone());
        self.tap.listen(Some(Box::new(move |b| {
            let mut w = lock(&to);
            if let Some(c) = tap.cols() {
                w.maker.set_cols(c);
            }
            w.feed(b);
        })));
        self.tap.go();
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
        let on = self.tabs.iter().filter(|t| t.rec.is_none() && t.child_alive && !t.saved.is_ai());
        let on: Vec<(String, PathBuf)> = on.filter_map(|t| Some((t.id.clone(), saved_log(&t.saved).filter(|(_, on)| *on)?.0))).collect();
        for (id, path) in on {
            self.log_resume(id, path, 0);
        }
    }

    /// The tab's program has just been started: tmux or `screen` may not be
    /// there yet, so it is tried for ten seconds.
    fn log_resume(&mut self, id: String, path: PathBuf, tried: u32) {
        let still = |app: &TabitApp| app.tabs.iter().any(|t| t.id == id && t.rec.is_none() && t.child_alive);
        if !still(self) {
            return;
        }
        let Err(why) = self.log_open(&id, Some(&path)) else { return };
        if tried < 40 {
            let mut next = Some((id, path));
            timeout_add(if tried < 20 { 50 } else { 450 }, move || {
                let Some(rc) = crate::chrome::app_rc() else { return false };
                let Ok(mut app) = rc.try_borrow_mut() else { return true };
                if let Some((id, path)) = next.take() {
                    app.log_resume(id, path, tried + 1);
                }
                false
            });
            return;
        }
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
            set_saved_log(&mut t.saved, &path, false);
            log_failed(&format!("\u{201c}{}\u{201d} is not recorded any more", t.saved.label), &why);
        }
        self.save_state_soon();
    }

    fn log_open(&mut self, id: &str, resume: Option<&Path>) -> Result<(), String> {
        let begin = |file: &mut LogFile, before: &[String]| {
            let what = if resume.is_some() { "tabit was started again" } else { "recording from here" };
            file.plain(before).and_then(|()| file.mark(what))
        };
        let times = self.settings.get("log_times").and_then(Value::as_bool).unwrap_or(true);
        let fifo = self.cfg_dir.join(format!("log-{id}.fifo"));
        let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) else { return Ok(()) };
        let Some(term) = t.terminal() else { return Ok(()) };
        if t.rec.is_some() {
            return Ok(());
        }
        // what can fail for a tab that has just been started comes first
        let session = t.saved.tmux_session();
        let pane = session.as_deref().map(tmux_pane).transpose()?;
        if pane.as_ref().is_some_and(|p| p.piped) && resume.is_none() {
            return Err("tmux already writes this pane to a file or a program (pipe-pane).".into());
        }
        // a restart that failed: the tab still shows what the log has
        let same_terminal = resume.is_some() && self.log_kept;
        let raw = if pane.is_none() { serial_log(&t.saved.argv, resume.is_some())? } else { None };
        let tap = if pane.is_none() && raw.is_none() { Some(Tap::of(&term).map_err(|e| e.to_string())?) } else { None };

        let (dir, label) = (log_dir(), t.saved.label.clone());
        let bad = |e: io::Error| format!("{}: {e}", dir.display());
        // when the log was written last: what began later is all new
        let written = resume.and_then(|p| fs::metadata(p).ok()?.modified().ok());
        let opened = match resume {
            Some(p) => LogFile::reopen(p, &dir, &label, times),
            None => LogFile::create(&dir, &label, times).map(|f| (f, Vec::new())),
        };
        if let (Err(_), Some(tap)) = (&opened, &tap) {
            // a new tap holds the program back
            tap.go();
        }
        let (mut file, mut last) = opened.map_err(bad)?;
        let path = file.path.clone();
        let cols = usize::try_from(term.column_count()).unwrap_or(80);
        if saved_open(&t.saved) {
            last.pop();
        }
        // the lines of `shown` that are not in the log; it says so when that
        // is not sure
        let find = |file: &mut LogFile, shown: &[String], all_new: bool| {
            let (new, sure) = match after(&last, shown) {
                _ if all_new => (shown, true),
                Some(found) => found,
                None => (&shown[shown.len()..], false),
            };
            let said = if sure { Ok(()) } else { file.mark(MISSING) };
            said.and_then(|()| begin(file, new))
        };
        let id_f = id.to_string();
        let failed = Box::new(move |e: String| {
            let id = id_f.clone();
            crate::remote_setup::on_app(move |app| {
                let now = app.tabs.iter().find(|t| t.id == id).and_then(|t| t.rec.as_ref());
                if let Some(path) = now.filter(|r| lock(&r.writer).over).map(Recorder::path) {
                    app.log_stop(&id, "stopped");
                    log_failed("The recording stopped", &format!("{}: {e}", path.display()));
                }
            });
        });
        let writer = |maker: LineMaker, file: LogFile| Arc::new(Mutex::new(Writer { maker, file, over: false, failed }));

        let rec = if let Some(pane) = pane {
            // held until the start of the log is written
            let slot: Arc<Mutex<Option<Shared>>> = Arc::default();
            let mut held = slot.lock().unwrap_or_else(|e| e.into_inner());
            let width = Arc::new(AtomicUsize::new(pane.cols));
            if pane.cols == cols {
                // the only pane of its window: as wide as the tab
                let (w, t) = (Arc::downgrade(&width), std::rc::Rc::downgrade(&term));
                tabit_vte::events::connect_size_allocate(term.as_ptr(), move |_| {
                    if let (Some(w), Some(t)) = (w.upgrade(), t.upgrade()) {
                        w.store(usize::try_from(t.column_count()).unwrap_or(80), Ordering::Relaxed);
                    }
                });
            }
            let to = Arc::clone(&slot);
            let feed = move |b: &[u8]| {
                if let Some(w) = to.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                    let mut w = lock(w);
                    w.maker.set_cols(width.load(Ordering::Relaxed));
                    w.feed(b);
                }
            };
            let (id_e, mine) = (id.to_string(), Arc::clone(&slot));
            let ended = move || {
                crate::remote_setup::on_app(move |app| {
                    // not one that was started since
                    let mine = mine.lock().unwrap_or_else(|e| e.into_inner()).take();
                    let now = app.tabs.iter().find(|t| t.id == id_e).and_then(|t| t.rec.as_ref());
                    if mine.is_some_and(|m| now.is_some_and(|r| Arc::ptr_eq(&r.writer, &m))) {
                        app.log_stop(&id_e, "tmux ended it");
                    }
                })
            };
            let (pipe, shown, open) = tmux_pipe(&pane, &fifo, feed, ended).inspect_err(|_| {
                if resume.is_none() {
                    let _ = fs::remove_file(&path);
                }
            })?;
            if resume.is_none() {
                begin(&mut file, &shown)
            } else {
                let made = std::time::UNIX_EPOCH + Duration::from_secs(pane.made);
                find(&mut file, &shown, written.is_some_and(|w| made > w))
            }
            .map_err(bad)?;
            let maker = LineMaker::new(pane.cols, &open);
            let w = writer(if pane.other_screen { maker.on_other_screen() } else { maker }, file);
            *held = Some(Arc::clone(&w));
            drop(held);
            Recorder { writer: w, source: Source::Tmux { _open: pipe } }
        } else if let Some(raw) = raw {
            let end = fs::metadata(&raw).map(|m| m.len()).unwrap_or(0);
            let mut maker = LineMaker::new(cols, "");
            // the tab may show its last page twice, or has joined late:
            // screen's log is what the device said, also while tabit was closed
            let from = saved_place(&t.saved).filter(|(p, at)| resume.is_some() && *p == raw && *at <= end).map(|(_, at)| at);
            let begins = from.unwrap_or(if resume.is_none() { end.saturating_sub(SHOWN) } else { 0 });
            let (bytes, all) = read_part(&raw, begins, end);
            let lines = maker.feed(&bytes);
            let line = end - bytes.iter().rev().take_while(|b| **b != b'\n').count() as u64;
            if resume.is_none() {
                // the first one may be cut
                begin(&mut file, &lines[usize::from(begins > 0).min(lines.len())..])
            } else if from.is_some() {
                let said = if all { Ok(()) } else { file.mark(MISSING) };
                said.and_then(|()| begin(&mut file, &lines))
            } else {
                // tabit was killed, or it is another `screen` by now
                let made = fs::metadata(&raw).and_then(|m| m.created()).ok();
                find(&mut file, &lines, all && made.zip(written).is_some_and(|(m, w)| m > w))
            }
            .map_err(bad)?;
            let w = writer(maker, file);
            let (to, argv) = (Arc::clone(&w), t.saved.argv.clone());
            let newest: Option<Newest> = resume.map(|_| Box::new(move || Some(screen_log(&argv, &screen_log_dir())?.0)) as Newest);
            Recorder { writer: w, source: Source::Follow(Follow::start(Place { path: raw, at: end, line }, newest, move |b| lock(&to).feed(b))) }
        } else if let Some(tap) = tap {
            tap.pause();
            let w = writer(LineMaker::new(cols, ""), file);
            let start = TapStart {
                writer: Arc::clone(&w),
                tap: tap.clone(),
                term: std::rc::Rc::downgrade(&term),
                resume: resume.is_some(),
                known: if same_terminal { last } else { Vec::new() },
            };
            let mut turns = 0;
            timeout_add(5, move || {
                turns += 1;
                let wait = start.tap.answer().is_none() && start.tap.is_on() && turns < 300;
                if !wait {
                    start.begin();
                }
                wait
            });
            Recorder { writer: w, source: Source::Tap(tap) }
        } else {
            return Ok(());
        };
        set_saved_log(&mut t.saved, &path, true);
        t.rec = Some(rec);
        crate::groups_ui::set_rec_dot(t.status_lbl, Some(&path.to_string_lossy()));
        self.save_state_soon();
        Ok(())
    }

    pub(crate) fn log_stop(&mut self, id: &str, why: &str) {
        let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) else { return };
        let path = match t.rec.take() {
            Some(rec) => {
                rec.finish(why);
                crate::groups_ui::set_rec_dot(t.status_lbl, None);
                rec.path()
            }
            // it was to go on after a restart, and has not yet
            None => match saved_log(&t.saved) {
                Some((path, true)) => path,
                _ => return,
            },
        };
        set_saved_log(&mut t.saved, &path, false);
        self.save_state_soon();
    }

    /// tabit ends: the lines so far are written, and the next start goes on.
    pub(crate) fn log_quit(&mut self) {
        for t in &mut self.tabs {
            let Some(rec) = t.rec.take() else { continue };
            let open = rec.finish("tabit ended");
            set_saved_log(&mut t.saved, &rec.path(), true);
            let Some(Value::Object(log)) = t.saved.extra.get_mut("log") else { continue };
            log.insert("open".into(), json!(open));
            if let Source::Follow(f) = &rec.source {
                let (raw, at) = f.place();
                log.insert("raw".into(), json!(raw.to_string_lossy()));
                log.insert("at".into(), json!(at));
            }
        }
    }

    /// A new day or a big file: the tab knows the file it is in now.
    pub(crate) fn log_paths_now(&mut self) {
        for t in &mut self.tabs {
            if let Some(r) = &t.rec {
                set_saved_log(&mut t.saved, &r.path(), true);
            }
        }
    }
}

/// Bytes `from..to` of a file, at most the last few MB: (bytes, all of them).
fn read_part(path: &Path, from: u64, to: u64) -> (Vec<u8>, bool) {
    let start = from.max(to.saturating_sub(5_000_000));
    let mut bytes = Vec::new();
    let read = File::open(path).and_then(|mut f| {
        f.seek(SeekFrom::Start(start))?;
        f.take(to - start).read_to_end(&mut bytes)
    });
    (bytes, read.is_ok() && start == from)
}

/// Where screen.sh puts its raw logs.
fn screen_log_dir() -> PathBuf {
    std::env::var_os("SCREEN_SH_LOG_DIR").filter(|d| !d.is_empty()).unwrap_or_else(|| "/tmp".into()).into()
}

/// The raw log of a serial tab's `screen`, and tell that `screen` to write
/// each letter at once: it keeps them for ten seconds else. None: the tab
/// has no such log. `just_started`: its session must be there first.
fn serial_log(argv: &[String], just_started: bool) -> Result<Option<PathBuf>, String> {
    let is_screen = argv.first().is_some_and(|a| a.ends_with("/screen.sh"));
    let found = screen_log(argv, &screen_log_dir());
    let runs = |name: &str| crate::serial::screen_sessions().iter().any(|(n, _)| n.rsplit('.').next() == Some(name) || n == name);
    let Some((path, name)) = found.filter(|(_, name)| runs(name)) else {
        return if is_screen && just_started { Err("its screen session is not there".into()) } else { Ok(None) };
    };
    let flush = ["-S", &name, "-X", "logfile", "flush", "0"];
    let _ = crate::ai_launch::run_timeout(Command::new("screen").args(flush), TMUX_GTK_LIMIT);
    Ok(Some(path))
}

fn log_failed(what: &str, why: &str) {
    let win = main_window().unwrap_or(std::ptr::null_mut());
    tabit_vte::gtk::show_message(win, tabit_vte::gtk::GTK_MESSAGE_ERROR, what, Some(why));
}

#[cfg(test)]
mod tests {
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
        let end = std::time::Instant::now() + Duration::from_secs(8);
        while !ok() {
            assert!(std::time::Instant::now() < end, "waited for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn writer(d: &Path) -> (Shared, PathBuf) {
        let file = LogFile::create(d, "t", true).unwrap();
        let path = file.path.clone();
        (Arc::new(Mutex::new(Writer { maker: LineMaker::new(80, ""), file, over: false, failed: Box::new(|e| panic!("{e}")) })), path)
    }

    #[test]
    fn a_writer_ends_once_and_says_when_it_cannot_write() {
        let d = tmp("writer");
        let (w, path) = writer(&d);
        lock(&w).feed(b"one\r\nlog");
        lock(&w).feed(b"in: ");
        lock(&w).finish("stopped");
        lock(&w).feed(b"late\r\n");
        lock(&w).finish("stopped");
        let got = read(&path);
        assert_eq!(got[1..3], v(&["T one", "T login:"]));
        assert!(got.len() == 4 && got[3].starts_with("# --- stopped "));

        let said = Arc::new(Mutex::new(Vec::new()));
        let s2 = Arc::clone(&said);
        lock(&w).over = false;
        lock(&w).failed = Box::new(move |e| s2.lock().unwrap().push(e));
        lock(&w).file.files = MAX_FILES;
        lock(&w).file.bytes = MAX_BYTES;
        lock(&w).feed(b"a\r\nb\r\n");
        lock(&w).feed(b"c\r\n");
        assert_eq!(said.lock().unwrap().len(), 1);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn the_place_in_what_tmux_holds_is_after_the_last_lines() {
        let now = v(&["a", "b", "", "c", "d", "e", "b", "c", "d", "e", "f", "", "g"]);
        assert_eq!(after(&v(&["x", "b", "c", "d", "", "e", "f"]), &now).unwrap(), (&now[11..], true));
        assert_eq!(after(&v(&["a", "b"]), &now).unwrap(), (&now[2..], true));
        assert_eq!(after(&v(&["g"]), &now).unwrap(), (&now[13..], true));
        assert!(after(&v(&["b", "x"]), &now).is_none());
        assert!(after(&[], &now).is_none());
        // the same line over and over: counted from what was before it
        let beats = |n: usize| [v(&["start"]), vec!["ok".to_string(); n]].concat();
        assert_eq!(after(&beats(20), &beats(30)).unwrap(), (&beats(30)[21..], true));
        // nothing before it: it says that this is a guess
        assert_eq!(after(&beats(20), &beats(30)[1..]).unwrap(), (&[][..], false));
    }

    #[test]
    fn a_serial_tab_is_known_by_its_screen_log() {
        let d = tmp("screen");
        fs::create_dir_all(&d).unwrap();
        for f in ["screen-ttyUSB0-20261224-154506.log", "screen-ttyUSB0-20261211-105711.log", "screen-ttyUSB01-20271211-105711.log", "screen-ttyUSB0-20271211-105711.log.gz"] {
            fs::write(d.join(f), "x").unwrap();
        }
        let argv = v(&["/home/me/.config/tabit/screen.sh", "/dev/ttyUSB0", "115200"]);
        assert_eq!(screen_log(&argv, &d), Some((d.join("screen-ttyUSB0-20261224-154506.log"), "ap-ttyUSB0".into())));
        assert_eq!(screen_log(&v(&["/home/me/.config/tabit/screen.sh", "/dev/ttyUSB7"]), &d), None);
        assert_eq!(screen_log(&v(&["/usr/bin/picocom", "/dev/ttyUSB0"]), &d), None);
        assert_eq!(screen_log(&v(&["/bin/bash"]), &d), None);

        // what is added is read, from the place that is asked for
        let raw = d.join("raw");
        fs::write(&raw, "old\r\nnew\r\n").unwrap();
        let (w, path) = writer(&d);
        let to = Arc::clone(&w);
        let next = d.join("raw2");
        let (n2, r2) = (next.clone(), raw.clone());
        let newest = move || Some(if n2.exists() { n2.clone() } else { r2.clone() });
        let f = Follow::start(Place { path: raw.clone(), at: 5, line: 5 }, Some(Box::new(newest)), move |b| lock(&to).feed(b));
        wait_for("the first line", || read(&path).len() == 2);
        let mut add = OpenOptions::new().append(true).open(&raw).unwrap();
        add.write_all(b"more\r\nand mo").unwrap();
        wait_for("the next line", || read(&path).len() == 3);
        add.write_all(b"re\r\n").unwrap();
        f.read();
        assert_eq!(read(&path)[1..], v(&["T new", "T more", "T and more"]));
        let len = fs::metadata(&raw).unwrap().len();
        assert_eq!(f.place(), (raw.clone(), len));
        // it goes on from the start of the line that is not finished
        add.write_all(b"half a li").unwrap();
        f.read();
        assert_eq!(f.place(), (raw.clone(), len));
        // the log of a new `screen` comes a moment later
        fs::write(&next, "first\r\n").unwrap();
        wait_for("the new log", || read(&path).last().unwrap() == "T first");
        assert_eq!(read(&path)[4..], v(&["T half a li", "T first"]));
        assert_eq!(read_part(&raw, 5, 10), (b"new\r\n".to_vec(), true));
        assert!(!read_part(&d.join("none"), 0, 10).1);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_tmux_pane_is_recorded() {
        // the tests' own tmux server (TMUX_TMPDIR), never the user's
        let own = std::env::var_os("TMUX_TMPDIR").is_some() && std::env::var_os("TMUX").is_none();
        if crate::session::which("tmux").is_none() || !own {
            return;
        }
        let d = tmp("tmux");
        fs::create_dir_all(&d).unwrap();
        let sess = format!("reclog{}", std::process::id());
        assert!(tmux_pane(&sess).is_err());
        let say = d.join("say");
        let sh = format!("echo before; printf 'open '; while [ ! -e '{0}' ]; do sleep 0.05; done; cat '{0}'; sleep 60", say.display());
        tmux(&["new-session", "-d", "-x", "70", "-y", "20", "-s", &sess, &sh]).unwrap();
        wait_for("tmux", || tmux(&["capture-pane", "-p", "-t", &tmux_exact(&sess)]).is_ok_and(|t| t.contains("open")));
        let pane = tmux_pane(&sess).unwrap();
        assert_eq!((pane.cols >= 70, pane.other_screen, pane.piped), (true, false, false));
        let (w, path) = writer(&d);
        let (to, ended) = (Arc::clone(&w), Arc::new(AtomicBool::new(false)));
        let e2 = Arc::clone(&ended);
        let set = move || e2.store(true, Ordering::Relaxed);
        let (pipe, before, open) = tmux_pipe(&pane, &d.join("p.fifo"), move |b| lock(&to).feed(b), set).unwrap();
        assert_eq!((before, open.as_str()), (v(&["before"]), "open "));
        // a second one would end the first: the tab is refused then
        assert!(tmux_pane(&sess).unwrap().piped);
        lock(&w).maker = LineMaker::new(pane.cols, &open);
        let long = "long ".repeat(4000);
        fs::write(d.join("say.new"), format!("end\n\x1b[31mred\x1b[0m\n{long}\n")).unwrap();
        fs::rename(d.join("say.new"), &say).unwrap();
        wait_for("its lines", || read(&path).len() >= 4);
        assert_eq!(read(&path)[1..], v(&["T open end", "T red", &format!("T {}", long.trim_end())]));
        assert!(!d.join("p.fifo").exists());
        // stopped: tmux closes it, and the thread ends
        drop(pipe);
        wait_for("the end", || ended.load(Ordering::Relaxed));
        assert!(!tmux_pane(&sess).unwrap().piped);
        // begun and stopped at once, again and again: nothing stays behind
        for _ in 0..10 {
            drop(tmux_pipe(&pane, &d.join("p.fifo"), |_| (), || ()).unwrap());
        }
        wait_for("the pipes to go", || !d.join("p.fifo").exists());
        tmux(&["kill-session", "-t", &tmux_exact(&sess)]).unwrap();
        fs::remove_dir_all(&d).unwrap();
    }
}
