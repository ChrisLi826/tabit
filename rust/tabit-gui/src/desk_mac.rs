//! The desktop view on a Mac: tabit's side of the line to "tabit Desktop",
//! the small program that macOS lets see the screen and use the keys (see
//! `rust/tabit_desktop`). It starts when the view is first used, and ends
//! with tabit. Typed text can be a password: never logged, never in an error.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tabit_server::desk::{is_ime_switch, DeskInput};

type Failed = (u16, String);

const NOT_INSTALLED: &str = "\"tabit Desktop\" is missing: install tabit again";
const NO_START: &str = "\"tabit Desktop\" did not start";
const GONE: &str = "\"tabit Desktop\" ended: try again";
/// What macOS allows is asked again this long after a yes: it can be taken back.
const YES_FOR: Duration = Duration::from_secs(5);

struct Link {
    eyes: Mutex<BufReader<UnixStream>>,
    hands: Mutex<BufReader<UnixStream>>,
    allowed: Mutex<Option<Instant>>,
}

static LINK: Mutex<Option<Arc<Link>>> = Mutex::new(None);
/// macOS asked the owner since this tabit started: once is enough.
static ASKED: AtomicBool = AtomicBool::new(false);
static STARTS: AtomicU64 = AtomicU64::new(0);

/// It is inside the tabit.app that runs; a tabit started from elsewhere (a
/// build, a test) takes the installed one.
fn app() -> PathBuf {
    const INSIDE: &str = "Contents/Helpers/tabit Desktop.app";
    let own = std::env::current_exe().and_then(|e| e.canonicalize()).ok();
    let own = own.and_then(|e| Some(e.ancestors().nth(3)?.join(INSIDE))).filter(|a| a.is_dir());
    own.unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("Applications/tabit.app").join(INSIDE))
}

/// The program at the other end of the line.
fn peer(s: &UnixStream) -> Option<PathBuf> {
    const SOL_LOCAL: i32 = 0;
    const LOCAL_PEERPID: i32 = 2;
    let (mut pid, mut len) = (0i32, 4u32);
    let mut buf = vec![0u8; 4096];
    unsafe {
        if libc::getsockopt(s.as_raw_fd(), SOL_LOCAL, LOCAL_PEERPID, (&mut pid as *mut i32).cast(), &mut len) != 0 {
            return None;
        }
        let n = libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32);
        buf.truncate(usize::try_from(n).ok().filter(|n| *n > 0)?);
    }
    PathBuf::from(std::ffi::OsString::from_vec(buf)).canonicalize().ok()
}

/// Start the program and wait for its two lines. `open` starts it, so that
/// macOS does not count it as a part of tabit.
fn start() -> Result<Link, String> {
    let exe = app().join("Contents/MacOS/tabit_desktop").canonicalize().map_err(|_| NOT_INSTALLED)?;
    let sock = std::env::temp_dir().join(format!("tabit-desk-{}-{}.sock", std::process::id(), STARTS.fetch_add(1, Ordering::Relaxed)));
    let _ = std::fs::remove_file(&sock);
    let door = UnixListener::bind(&sock).map_err(|e| format!("{NO_START}: {e}"))?;
    let lines = (|| {
        std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o600)).ok()?;
        door.set_nonblocking(true).ok()?;
        let ok = Command::new("/usr/bin/open").args(["-g", "-n", "-a"]).arg(app()).arg("--args").arg(&sock).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
        if !ok.is_ok_and(|s| s.success()) {
            return None;
        }
        let until = Instant::now() + Duration::from_secs(8);
        let (mut eyes, mut hands) = (None, None);
        while Instant::now() < until && (eyes.is_none() || hands.is_none()) {
            let Ok((s, _)) = door.accept() else {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            };
            s.set_nonblocking(false).ok()?;
            // text of 500 characters takes 3 seconds
            s.set_read_timeout(Some(Duration::from_secs(20))).ok()?;
            if peer(&s).as_ref() != Some(&exe) {
                continue;
            }
            let mut s = BufReader::new(s);
            let mut who = String::new();
            let _ = s.by_ref().take(16).read_line(&mut who);
            match who.trim() {
                "eyes" => eyes = Some(s),
                "hands" => hands = Some(s),
                _ => {}
            }
        }
        Some(Link { eyes: Mutex::new(eyes?), hands: Mutex::new(hands?), allowed: Mutex::new(None) })
    })();
    let _ = std::fs::remove_file(&sock);
    lines.ok_or_else(|| NO_START.to_string())
}

fn link() -> Result<Arc<Link>, Failed> {
    let mut g = LINK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(l) = &*g {
        return Ok(Arc::clone(l));
    }
    let l = Arc::new(start().map_err(|e| (503, e))?);
    *g = Some(Arc::clone(&l));
    Ok(l)
}

/// Hang up on `l`: the program ends, and the next question starts a new one.
fn drop_link(l: &Arc<Link>) {
    let mut g = LINK.lock().unwrap_or_else(|e| e.into_inner());
    if g.as_ref().is_some_and(|now| Arc::ptr_eq(now, l)) {
        *g = None;
    }
}

fn ask_on(l: &Arc<Link>, line: &Mutex<BufReader<UnixStream>>, q: &Value) -> Result<(Value, Vec<u8>), Failed> {
    let mut line = line.lock().unwrap_or_else(|e| e.into_inner());
    let mut talk = || -> Option<(Value, Vec<u8>)> {
        line.get_mut().write_all(format!("{q}\n").as_bytes()).ok()?;
        let mut a = String::new();
        line.read_line(&mut a).ok()?;
        let a: Value = serde_json::from_str(&a).ok()?;
        let mut bytes = vec![0; a["bytes"].as_u64().unwrap_or(0).min(256 << 20) as usize];
        line.read_exact(&mut bytes).ok()?;
        Some((a, bytes))
    };
    let Some((a, bytes)) = talk() else {
        drop_link(l);
        return Err((503, GONE.into()));
    };
    match a["error"].as_str() {
        Some(e) => Err((a["code"].as_u64().unwrap_or(503) as u16, e.to_string())),
        None => Ok((a, bytes)),
    }
}

/// Why the view cannot be used yet. The first time, macOS shows its own
/// questions on the Mac's screen. Not for GTK's thread: it may wait.
pub fn why() -> Option<String> {
    let l = match link() {
        Ok(l) => l,
        Err((_, e)) => return Some(e),
    };
    if l.allowed.lock().unwrap_or_else(|e| e.into_inner()).is_some_and(|t| t.elapsed() < YES_FOR) {
        return None;
    }
    // on the eyes' line: the other may be typing a long text
    let a = match ask_on(&l, &l.eyes, &json!({ "op": "allowed" })) {
        Ok((a, _)) => a,
        Err((_, e)) => return Some(e),
    };
    let what = match (a["see"] == true, a["touch"] == true) {
        (true, true) => {
            *l.allowed.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
            return None;
        }
        (false, false) => "Screen Recording, and in System & App Protection Override (Accessibility before macOS 27.3)",
        (false, true) => "Screen Recording",
        _ => "System & App Protection Override (Accessibility before macOS 27.3)",
    };
    if !ASKED.swap(true, Ordering::Relaxed) {
        let _ = ask_on(&l, &l.eyes, &json!({ "op": "ask" }));
        // it is inside tabit.app, where nobody finds it: show it in Finder,
        // to drag it into macOS's list
        let _ = Command::new("/usr/bin/open").arg("-R").arg(app()).status();
    }
    // a program is told "no" until it ends: the next look starts a new one
    drop_link(&l);
    Some(format!("macOS does not allow this yet. On the Mac, open System Settings > Privacy & Security and allow \"tabit Desktop\" in {what}. If it is not in the list, drag it there: it is inside tabit.app, and Finder shows it on the Mac. Then open this page again."))
}

/// The picture's size and the input method in use.
pub fn info() -> (i32, i32, String) {
    let a = link().and_then(|l| ask_on(&l, &l.eyes, &json!({ "op": "info" }))).map(|a| a.0).unwrap_or_default();
    let n = |k: &str| a[k].as_i64().unwrap_or(0) as i32;
    (n("w"), n("h"), a["ime"].as_str().unwrap_or("").to_string())
}

/// The main screen as plain RGB, row after row.
pub struct Rgb {
    pub w: i32,
    pub h: i32,
    pub pixels: Vec<u8>,
}

pub fn grab() -> Result<Rgb, String> {
    let l = link().map_err(|e| e.1)?;
    let (a, pixels) = ask_on(&l, &l.eyes, &json!({ "op": "grab" })).map_err(|e| e.1)?;
    let n = |k: &str| a[k].as_i64().unwrap_or(0) as i32;
    let (w, h) = (n("w"), n("h"));
    if w <= 0 || h <= 0 || pixels.len() != w as usize * h as usize * 3 {
        return Err("could not read the screen".into());
    }
    Ok(Rgb { w, h, pixels })
}

fn hand(q: &Value) -> Result<Value, Failed> {
    let l = link()?;
    ask_on(&l, &l.hands, q).map(|a| a.0)
}

/// `presses` 1 with `double` is the second half of a double click.
pub fn tap(x: f64, y: f64, button: u32, presses: u32, double: bool) -> Result<String, Failed> {
    hand(&json!({ "op": "tap", "x": x, "y": y, "button": button, "presses": presses, "double": double })).map(|a| a["via"].as_str().unwrap_or("").to_string())
}

/// Send one input. Ok: the characters that no key makes; of a tap, which way
/// it went (`hands::tap`).
pub fn send(input: &DeskInput) -> Result<String, Failed> {
    let a = match input {
        DeskInput::Tap { x, y, button, count } => return tap(*x, *y, *button, *count, *count > 1),
        DeskInput::Scroll { x, y, dy } => hand(&json!({ "op": "scroll", "x": x, "y": y, "dy": dy })),
        DeskInput::Type { text, .. } => hand(&json!({ "op": "type", "text": text })),
        DeskInput::Key { .. } if is_ime_switch(input) => hand(&json!({ "op": "ime" })),
        DeskInput::Key { keysym, mods } => hand(&json!({ "op": "key", "keysym": keysym, "mods": mods })),
    }?;
    Ok(a["missed"].as_str().unwrap_or("").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With a HOME of its own that holds a "tabit Desktop" of a debug build
    /// (a release build obeys only the installed tabit). It asks nothing of
    /// macOS that shows a question.
    #[test]
    #[ignore]
    fn the_program_answers_and_ends_with_its_line() {
        let l = link().unwrap();
        let t = Instant::now();
        let (a, _) = ask_on(&l, &l.eyes, &json!({ "op": "allowed" })).unwrap();
        assert!(a["see"].is_boolean() && a["touch"].is_boolean(), "{a}");
        println!("answered {a} in {:?}", t.elapsed());
        assert_eq!(ask_on(&l, &l.hands, &json!({ "op": "no such" })).unwrap_err().0, 400);
        let pid = |l: &Link| {
            let (s, mut pid, mut len) = (l.eyes.lock().unwrap(), 0i32, 4u32);
            unsafe { libc::getsockopt(s.get_ref().as_raw_fd(), 0, 2, (&mut pid as *mut i32).cast(), &mut len) };
            pid
        };
        let old = pid(&l);
        // killed: the question fails, the next one gets a new program
        unsafe { libc::kill(old, libc::SIGKILL) };
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(ask_on(&l, &l.hands, &json!({ "op": "allowed" })).unwrap_err(), (503, GONE.to_string()));
        drop(l);
        let l = link().unwrap();
        let new = pid(&l);
        assert_ne!(old, new);
        drop_link(&l);
        drop(l);
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(unsafe { libc::kill(new, 0) }, -1, "it ended when the line closed");
    }
}
