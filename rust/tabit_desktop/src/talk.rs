//! The line to tabit.

use crate::hands;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

/// The longest question: 500 characters of text, escaped.
const MAX_LINE: u64 = 64 * 1024;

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
    Some(PathBuf::from(std::ffi::OsString::from_vec(buf)))
}

/// Any program can start this one and name a socket. Only the installed tabit
/// is obeyed, never one beside this program: a copy of it keeps what macOS
/// allows it. (A program that may change tabit's own files gets past this.)
fn is_tabit(s: &UnixStream) -> bool {
    if cfg!(debug_assertions) {
        return true;        // the tests
    }
    // the home folder of the account, not what $HOME says
    let home = unsafe {
        let p = libc::getpwuid(libc::getuid());
        if p.is_null() {
            return false;
        }
        std::ffi::CStr::from_ptr((*p).pw_dir).to_string_lossy().into_owned()
    };
    let Some(p) = peer(s).and_then(|p| p.canonicalize().ok()) else { return false };
    [PathBuf::from(home).join("Applications"), PathBuf::from("/Applications")]
        .iter()
        .any(|a| a.join("tabit.app/Contents/MacOS/tabit").canonicalize().is_ok_and(|w| w == p))
}

/// One question. The picture's bytes come beside the answer.
fn answer(q: &Value) -> Result<(Value, Vec<u8>), (u16, String)> {
    let num = |k: &str| q[k].as_f64().unwrap_or(0.0);
    let plain = |v: Value| Ok((v, Vec::new()));
    let done = |r: Result<(), (u16, String)>| r.map(|()| (json!({}), Vec::new()));
    match q["op"].as_str().unwrap_or("") {
        "allowed" => {
            let (see, touch) = hands::allowed();
            plain(json!({ "see": see, "touch": touch }))
        }
        "ask" => {
            hands::ask();
            plain(json!({}))
        }
        "info" => {
            let (w, h, ime) = hands::info();
            plain(json!({ "w": w, "h": h, "ime": ime }))
        }
        "grab" => {
            let p = hands::grab().map_err(|e| (503, e))?;
            Ok((json!({ "w": p.w, "h": p.h, "bytes": p.pixels.len() }), p.pixels))
        }
        "tap" => {
            let via = hands::tap(num("x"), num("y"), num("button") as u32, num("presses") as u32, q["double"] == true)?;
            plain(json!({ "via": via }))
        }
        "scroll" => done(hands::scroll(num("x"), num("y"), num("dy") as i32)),
        "type" => {
            let missed = hands::type_text(q["text"].as_str().unwrap_or(""))?;
            plain(json!({ "missed": missed }))
        }
        "ime" => done(hands::next_ime()),
        "key" => {
            let mods: Vec<u32> = q["mods"].as_array().map(|a| a.iter().filter_map(|m| m.as_u64()).map(|m| m as u32).collect()).unwrap_or_default();
            done(hands::key(num("keysym") as u32, &mods))
        }
        _ => Err((400, "unknown question".into())),
    }
}

fn serve(line: UnixStream) -> std::io::Result<()> {
    let mut out = line.try_clone()?;
    let mut inp = BufReader::new(line);
    loop {
        let mut q = String::new();
        if inp.by_ref().take(MAX_LINE).read_line(&mut q)? == 0 {
            return Ok(());
        }
        let (say, bytes) = match serde_json::from_str(&q).map_err(|_| (400, "not a question".to_string())).and_then(|q| answer(&q)) {
            Ok(a) => a,
            Err((code, why)) => (json!({ "code": code, "error": why }), Vec::new()),
        };
        out.write_all(format!("{say}\n").as_bytes())?;
        out.write_all(&bytes)?;
    }
}

pub fn run() {
    // opened by hand: there is nothing to do
    let Some(path) = std::env::args_os().nth(1) else { return };
    for who in ["eyes", "hands"] {
        let Ok(mut s) = UnixStream::connect(&path) else { return };
        if !is_tabit(&s) || s.write_all(format!("{who}\n").as_bytes()).is_err() {
            return;
        }
        std::thread::spawn(move || {
            let _ = serve(s);
            // tabit hung up
            std::process::exit(0);
        });
    }
    hands::first_thread_waits();
}
