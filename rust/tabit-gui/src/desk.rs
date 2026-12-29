//! The desktop view's hands and eyes (`/api/desk/*`): the screen as JPEG and
//! taps, scrolls and keys through XTest. Only reading the screen (GDK) runs on
//! the GTK thread; finding what changed and packing it runs on the asker's.
//!
//! libX11 and libXtst are loaded at run time, so tabit starts without them.
//! The input goes through a connection of our own, behind a Mutex. Xlib ends
//! the whole process on an X protocol error, so every value is checked
//! before it is sent: buttons 1..=5, keycodes 8..=255, points on the screen.
//! Typed text can be a password: it is never logged, and never put in an
//! error, an argv or a file. Text with a character that has no key (Chinese,
//! an emoji), and any shown text while a Chinese input method is on, is
//! pasted instead: it is on the clipboard for a moment.
//!
//! On a Mac the picture and the input come from `desk_mac`; what changed on
//! the screen and when to look is the same here.
#![cfg_attr(target_os = "macos", allow(dead_code, unused_imports))]

use crate::bridge_impl::GtkTabitBridge;
use std::ffi::{c_char, c_int, c_uint, c_ulong, c_void, CStr, CString};
use std::io::Read;
use std::process::{Command, Stdio};
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Condvar, Mutex, OnceLock, TryLockError};
use std::time::{Duration, Instant};
use tabit_server::desk::{
    changed_parts, char_keysym, clamp_width, frac_to_px, ime_takes_letters, is_ime_switch, DeskFrame, DeskInput, DeskLive, DeskPart, Rect, XK_INSERT, XK_SHIFT_L,
};

pub const WHY_OFF: &str = "the desktop view is off (Settings > Remote)";
pub const WHY_WAYLAND: &str = "the desktop view needs an X11 session";
pub const WHY_NO_LIB: &str = "the input library cannot be loaded (libX11.so.6, libXtst.so.6)";
const WHY_NO_DISPLAY: &str = "the input library cannot open the X display";
const WHY_NO_XTEST: &str = "the X server has no XTEST extension for input";
/// Pause after each typed key, so a busy app keeps the order.
const KEY_PAUSE: Duration = Duration::from_millis(6);

/// A Wayland session: the picture would be black and the input lost.
pub fn is_wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
        || std::env::var("XDG_SESSION_TYPE").is_ok_and(|v| v.eq_ignore_ascii_case("wayland"))
}

type Dpy = *mut c_void;

/// XKB's state record (X11/extensions/XKBstr.h). Only `group` is read: the
/// keyboard layout in use.
#[repr(C)]
#[derive(Default)]
struct XkbState {
    group: u8,
    locked_group: u8,
    base_group: u16,
    latched_group: u16,
    mods: u8,
    base_mods: u8,
    latched_mods: u8,
    locked_mods: u8,
    compat_state: u8,
    grab_mods: u8,
    compat_grab_mods: u8,
    lookup_mods: u8,
    compat_lookup_mods: u8,
    ptr_buttons: u16,
}

const XKB_USE_CORE_KBD: c_uint = 0x0100;

/// The Xlib and XTest calls used, found with dlopen/dlsym.
struct XLib {
    open_display: unsafe extern "C" fn(*const c_char) -> Dpy,
    close_display: unsafe extern "C" fn(Dpy) -> c_int,
    default_root: unsafe extern "C" fn(Dpy) -> c_ulong,
    get_geometry: unsafe extern "C" fn(
        Dpy,
        c_ulong,
        *mut c_ulong,
        *mut c_int,
        *mut c_int,
        *mut c_uint,
        *mut c_uint,
        *mut c_uint,
        *mut c_uint,
    ) -> c_int,
    keycode_to_keysym: unsafe extern "C" fn(Dpy, u8, c_int, c_int) -> c_ulong,
    xkb_get_state: unsafe extern "C" fn(Dpy, c_uint, *mut XkbState) -> c_int,
    sync: unsafe extern "C" fn(Dpy, c_int) -> c_int,
    query_pointer: unsafe extern "C" fn(
        Dpy,
        c_ulong,
        *mut c_ulong,
        *mut c_ulong,
        *mut c_int,
        *mut c_int,
        *mut c_int,
        *mut c_int,
        *mut c_uint,
    ) -> c_int,
    query_xtest: unsafe extern "C" fn(Dpy, *mut c_int, *mut c_int, *mut c_int, *mut c_int) -> c_int,
    fake_motion: unsafe extern "C" fn(Dpy, c_int, c_int, c_int, c_ulong) -> c_int,
    fake_button: unsafe extern "C" fn(Dpy, c_uint, c_int, c_ulong) -> c_int,
    fake_key: unsafe extern "C" fn(Dpy, c_uint, c_int, c_ulong) -> c_int,
}

unsafe fn sym(lib: *mut c_void, name: &CStr) -> Option<*mut c_void> {
    let p = libc::dlsym(lib, name.as_ptr());
    (!p.is_null()).then_some(p)
}

fn load_xlib() -> Option<XLib> {
    unsafe {
        let x11 = libc::dlopen(c"libX11.so.6".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
        let xtst = libc::dlopen(c"libXtst.so.6".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
        if x11.is_null() || xtst.is_null() {
            return None;
        }
        // the libraries stay loaded: no dlclose
        Some(XLib {
            open_display: std::mem::transmute(sym(x11, c"XOpenDisplay")?),
            close_display: std::mem::transmute(sym(x11, c"XCloseDisplay")?),
            default_root: std::mem::transmute(sym(x11, c"XDefaultRootWindow")?),
            get_geometry: std::mem::transmute(sym(x11, c"XGetGeometry")?),
            keycode_to_keysym: std::mem::transmute(sym(x11, c"XkbKeycodeToKeysym")?),
            xkb_get_state: std::mem::transmute(sym(x11, c"XkbGetState")?),
            sync: std::mem::transmute(sym(x11, c"XSync")?),
            query_pointer: std::mem::transmute(sym(x11, c"XQueryPointer")?),
            query_xtest: std::mem::transmute(sym(xtst, c"XTestQueryExtension")?),
            fake_motion: std::mem::transmute(sym(xtst, c"XTestFakeMotionEvent")?),
            fake_button: std::mem::transmute(sym(xtst, c"XTestFakeButtonEvent")?),
            fake_key: std::mem::transmute(sym(xtst, c"XTestFakeKeyEvent")?),
        })
    }
}

fn xlib() -> Option<&'static XLib> {
    static LIB: OnceLock<Option<XLib>> = OnceLock::new();
    LIB.get_or_init(load_xlib).as_ref()
}

/// Our own X connection; it is only used behind `CONN`'s lock.
pub struct Conn {
    dpy: Dpy,
    root: c_ulong,
}

// SAFETY: the Display is used by one thread at a time (the CONN lock).
unsafe impl Send for Conn {}

impl Drop for Conn {
    /// Only a connection that never reached `CONN` is dropped (the GTK
    /// thread made it after the asker gave up): close it there.
    fn drop(&mut self) {
        if let Some(x) = xlib() {
            unsafe { (x.close_display)(self.dpy) };
        }
    }
}

static CONN: Mutex<Option<Conn>> = Mutex::new(None);
/// The X server was found without XTEST: not asked again until restart.
static NO_XTEST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Open the X display of $DISPLAY and check it has XTEST. The bridge runs
/// this on the GTK thread, so Xlib's shared state is never touched by two
/// threads at once while the connection is made.
pub fn open_display() -> Result<Conn, String> {
    let x = xlib().ok_or(WHY_NO_LIB)?;
    if NO_XTEST.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(WHY_NO_XTEST.into());
    }
    unsafe {
        let dpy = (x.open_display)(ptr::null());
        if dpy.is_null() {
            return Err(WHY_NO_DISPLAY.into());
        }
        let (mut a, mut b, mut c, mut d) = (0, 0, 0, 0);
        if (x.query_xtest)(dpy, &mut a, &mut b, &mut c, &mut d) == 0 {
            // remembered, so a polling page does not open one more each time
            NO_XTEST.store(true, std::sync::atomic::Ordering::Relaxed);
            (x.close_display)(dpy);
            return Err(WHY_NO_XTEST.into());
        }
        Ok(Conn { dpy, root: (x.default_root)(dpy) })
    }
}

/// Have a connection, made by `open` the first time. Err: why there is none.
pub fn ensure(open: impl FnOnce() -> Result<Conn, String>) -> Result<(), String> {
    if is_wayland() {
        return Err(WHY_WAYLAND.into());
    }
    if xlib().is_none() {
        return Err(WHY_NO_LIB.into());
    }
    let mut g = match CONN.try_lock() {
        Ok(g) => g,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        // in use, so there is one: a long text being typed must not stop the picture
        Err(TryLockError::WouldBlock) => return Ok(()),
    };
    if g.is_none() {
        *g = Some(open()?);
    }
    Ok(())
}

fn with_conn<R>(f: impl FnOnce(&XLib, &Conn) -> R) -> Result<R, (u16, String)> {
    let x = xlib().ok_or((403, WHY_NO_LIB.to_string()))?;
    let g = CONN.lock().unwrap_or_else(|e| e.into_inner());
    let c = g.as_ref().ok_or((403, WHY_NO_DISPLAY.to_string()))?;
    Ok(f(x, c))
}

/// The screen size in device pixels, asked of the X server each time (it
/// changes when a monitor does). (0, 0) when unknown.
fn screen_size(x: &XLib, c: &Conn) -> (i32, i32) {
    let (mut root, mut px, mut py) = (0, 0, 0);
    let (mut w, mut h, mut bw, mut depth) = (0, 0, 0, 0);
    let ok = unsafe { (x.get_geometry)(c.dpy, c.root, &mut root, &mut px, &mut py, &mut w, &mut h, &mut bw, &mut depth) };
    if ok == 0 {
        return (0, 0);
    }
    (w as i32, h as i32)
}

/// `GET /api/desk/state`'s numbers: screen width, height, input method.
pub fn info() -> (i32, i32, String) {
    let (w, h) = with_conn(screen_size).unwrap_or((0, 0));
    (w, h, ime_name())
}

/// The input method name last read, and when (see `ime_name`).
static IME: Mutex<Option<(Instant, String)>> = Mutex::new(None);
/// After the input-source switch key: the desktop needs a moment to change it.
const IME_SWITCH_PAUSE: Duration = Duration::from_millis(250);

/// The current input method (`ibus engine`), "" when unknown; asked at
/// most every 2 s, and given up after 1 s.
pub fn ime_name() -> String {
    let mut g = IME.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, name)) = g.as_ref() {
        if at.elapsed() < Duration::from_secs(2) {
            return name.clone();
        }
    }
    let name = ibus_engine();
    *g = Some((Instant::now(), name.clone()));
    name
}

fn ibus_engine() -> String {
    let Ok(mut child) = Command::new("ibus")
        .arg("engine")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return String::new();
    };
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                let mut out = String::new();
                if st.success() {
                    if let Some(mut so) = child.stdout.take() {
                        let _ = so.read_to_string(&mut out);
                    }
                }
                return out.trim().chars().take(80).collect();
            }
            Ok(None) if start.elapsed() < Duration::from_secs(1) => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return String::new();
            }
        }
    }
}

/// What each key gives in the keyboard layout in use now, plain and with
/// Shift. Read anew for each input: the desktop may have switched layout,
/// and a key found in another layout would type the wrong character.
struct Keys {
    lo: [c_ulong; 256],
    hi: [c_ulong; 256],
}

fn keys(x: &XLib, c: &Conn) -> Keys {
    let mut st = XkbState::default();
    // the first layout when the state cannot be asked
    let group = if unsafe { (x.xkb_get_state)(c.dpy, XKB_USE_CORE_KBD, &mut st) } == 0 { c_int::from(st.group) } else { 0 };
    let mut k = Keys { lo: [0; 256], hi: [0; 256] };
    for kc in 8..=255u8 {
        // a key with fewer layouts than the one in use (Shift, Enter, ...): XKB wraps the number around
        let n = (0..4).take_while(|g| unsafe { (x.keycode_to_keysym)(c.dpy, kc, *g, 0) } != 0).count() as c_int;
        let g = if n > 0 { group % n } else { 0 };
        k.lo[usize::from(kc)] = unsafe { (x.keycode_to_keysym)(c.dpy, kc, g, 0) };
        k.hi[usize::from(kc)] = unsafe { (x.keycode_to_keysym)(c.dpy, kc, g, 1) };
    }
    k
}

/// The key that gives `sym` with nothing held (a modifier, Enter, ...).
fn keycode(k: &Keys, sym: u32) -> Option<u8> {
    let s = c_ulong::from(sym);
    (8..=255u8).find(|kc| k.lo[usize::from(*kc)] == s)
}

/// The character a keysym stands for (Latin-1 and Unicode keysyms).
fn keysym_char(sym: c_ulong) -> Option<char> {
    match sym {
        0x20..=0x7e | 0xa0..=0xff => char::from_u32(sym as u32),
        0x0100_0100..=0x0110_ffff => char::from_u32((sym - 0x0100_0000) as u32),
        _ => None,
    }
}

/// A letter key: lower case plain, upper case with Shift (the rule XKB
/// itself uses). On such a key Caps Lock swaps the two. On any other key
/// it leaves the key alone but the app then makes a lower-case letter upper
/// case: the Italian key with e-grave and e-acute gives E-grave, E-acute.
fn caps_key(lo: c_ulong, hi: c_ulong) -> bool {
    matches!((keysym_char(lo), keysym_char(hi)), (Some(l), Some(h)) if l.is_lowercase() && h.is_uppercase())
}

/// The keycode for `sym` and whether Shift must be held for it. None: no
/// key of the layout in use gives it plain or with Shift (a char only on
/// AltGr is not typed, rather than typed wrong). With `caps` (Caps Lock
/// on), a letter key gives its other case, so Shift is turned around; a
/// lower-case letter on any other key cannot be typed then, so None.
fn plan_key(k: &Keys, sym: u32, caps: bool) -> Option<(u8, bool)> {
    let s = c_ulong::from(sym);
    let (kc, mut shift) = match keycode(k, sym) {
        Some(kc) => (kc, false),
        None => ((8..=255u8).find(|kc| k.hi[usize::from(*kc)] == s)?, true),
    };
    let (lo, hi) = (k.lo[usize::from(kc)], k.hi[usize::from(kc)]);
    if caps {
        if caps_key(lo, hi) {
            shift = !shift;
        } else if keysym_char(s).is_some_and(char::is_lowercase) {
            return None;
        }
    }
    Some((kc, shift))
}

fn caps_on(x: &XLib, c: &Conn) -> bool {
    let (mut r, mut ch) = (0, 0);
    let (mut a, mut b, mut d, mut e) = (0, 0, 0, 0);
    let mut mask: c_uint = 0;
    let ok = unsafe { (x.query_pointer)(c.dpy, c.root, &mut r, &mut ch, &mut a, &mut b, &mut d, &mut e, &mut mask) };
    ok != 0 && mask & 2 != 0
}

fn key(x: &XLib, c: &Conn, kc: u8, down: bool) {
    unsafe { (x.fake_key)(c.dpy, c_uint::from(kc), c_int::from(down), 0) };
}

fn button(x: &XLib, c: &Conn, b: u32, down: bool) {
    // XTest pointers have more, but 1..=5 is all that is asked for
    if (1..=5).contains(&b) {
        unsafe { (x.fake_button)(c.dpy, b, c_int::from(down), 0) };
    }
}

/// Move the pointer to a fraction of the screen, clamped onto it.
fn move_to(x: &XLib, c: &Conn, fx: f64, fy: f64) -> Result<(), (u16, String)> {
    let (w, h) = screen_size(x, c);
    if w <= 0 || h <= 0 {
        return Err((503, "the screen size is unknown".into()));
    }
    unsafe { (x.fake_motion)(c.dpy, -1, frac_to_px(fx, w), frac_to_px(fy, h), 0) };
    Ok(())
}

/// Type `text`; give back the chars the keyboard layout has no key for.
fn type_text(x: &XLib, c: &Conn, text: &str) -> String {
    let caps = caps_on(x, c);
    let k = keys(x, c);
    let shift_kc = keycode(&k, XK_SHIFT_L);
    let mut missed = String::new();
    for ch in text.chars() {
        let plan = char_keysym(ch).and_then(|s| plan_key(&k, s, caps));
        let Some((kc, shift)) = plan.filter(|(_, sh)| !sh || shift_kc.is_some()) else {
            missed.push(ch);
            continue;
        };
        if shift {
            key(x, c, shift_kc.unwrap_or(0), true);
        }
        key(x, c, kc, true);
        key(x, c, kc, false);
        if shift {
            key(x, c, shift_kc.unwrap_or(0), false);
        }
        unsafe { (x.sync)(c.dpy, 0) };
        std::thread::sleep(KEY_PAUSE);
    }
    missed
}

/// Whether the keyboard layout in use has a key for every char of `text`.
fn all_have_keys(x: &XLib, c: &Conn, text: &str) -> bool {
    let caps = caps_on(x, c);
    let k = keys(x, c);
    text.chars().all(|ch| char_keysym(ch).and_then(|s| plan_key(&k, s, caps)).is_some())
}

/// Press `sym` with the modifiers held, then let all go. Every keycode is
/// found first, so nothing is left held down.
fn press_combo(x: &XLib, c: &Conn, sym: u32, mods: &[u32]) -> Result<(), (u16, String)> {
    let no_key = || (409, "this keyboard layout has no key for that".to_string());
    let k = keys(x, c);
    let mut held = Vec::new();
    for m in mods {
        held.push(keycode(&k, *m).ok_or_else(no_key)?);
    }
    let caps = mods.is_empty() && caps_on(x, c);
    let (kc, shift) = plan_key(&k, sym, caps).ok_or_else(no_key)?;
    if shift && !mods.contains(&XK_SHIFT_L) {
        held.push(keycode(&k, XK_SHIFT_L).ok_or_else(no_key)?);
    }
    for k in &held {
        key(x, c, *k, true);
    }
    key(x, c, kc, true);
    key(x, c, kc, false);
    for k in held.iter().rev() {
        key(x, c, *k, false);
    }
    unsafe { (x.sync)(c.dpy, 0) };
    Ok(())
}

/// The last left click sent as a single one: when, and where.
static LAST_TAP: Mutex<Option<(Instant, f64, f64)>> = Mutex::new(None);

/// A double click whose first click went out `since` ago as a tap of its own:
/// how long to wait and how many presses to send. In time, one more press
/// makes it a double click. Too late for that, a new pair is sent, but only
/// once the apps have forgotten the first (most give it 400 to 500 ms), or
/// they would see a triple click.
fn rest_of_double(since: Option<Duration>) -> (Duration, u32) {
    const IN_TIME: Duration = Duration::from_millis(350);
    const FORGOTTEN: Duration = Duration::from_millis(600);
    match since {
        Some(t) if t < IN_TIME => (Duration::ZERO, 1),
        Some(t) => (FORGOTTEN.saturating_sub(t), 2),
        None => (Duration::ZERO, 2),
    }
}

/// Send one input. Ok: the chars that could not be typed ("" for the rest).
/// Not for the GTK thread: text that must be pasted waits for that thread.
pub fn send(input: &DeskInput) -> Result<String, (u16, String)> {
    if matches!(input, DeskInput::Type { .. }) {
        look_soon();        // long text shows while it is typed
    }
    let out = send_now(input);
    look_soon();
    out
}

fn send_now(input: &DeskInput) -> Result<String, (u16, String)> {
    #[cfg(target_os = "macos")]
    if !matches!(input, DeskInput::Tap { .. }) {
        return crate::desk_mac::send(input);
    }
    #[cfg(not(target_os = "macos"))]
    if let DeskInput::Type { text, hidden } = input {
        if !with_conn(|x, c| all_have_keys(x, c, text))? {
            return paste_text(text);
        }
        if ime_takes_letters(&ime_name()) {
            // a password stays off the clipboard, and must not go in as Chinese
            return if *hidden { Err((409, IME_ON.into())) } else { paste_text(text) };
        }
    }
    let mut presses = 1;
    if let DeskInput::Tap { x, y, button, count } = input {
        let mut last = LAST_TAP.lock().unwrap_or_else(|e| e.into_inner());
        if *count > 1 {
            let (rest, n) = rest_of_double(last.filter(|t| t.1 == *x && t.2 == *y).map(|t| t.0.elapsed()));
            std::thread::sleep(rest);
            presses = n;
        }
        *last = (*count == 1 && *button == 1).then(|| (Instant::now(), *x, *y));
        #[cfg(target_os = "macos")]
        return crate::desk_mac::tap(*x, *y, *button, presses, *count > 1).map(|()| String::new());
    }
    with_conn(|x, c| {
        let out = match input {
            DeskInput::Tap { x: fx, y: fy, button: b, .. } => {
                move_to(x, c, *fx, *fy)?;
                for _ in 0..presses {
                    button(x, c, *b, true);
                    button(x, c, *b, false);
                }
                unsafe { (x.sync)(c.dpy, 0) };
                String::new()
            }
            DeskInput::Scroll { x: fx, y: fy, dy } => {
                move_to(x, c, *fx, *fy)?;
                let b = if *dy < 0 { 4 } else { 5 };
                for _ in 0..dy.unsigned_abs().min(10) {
                    button(x, c, b, true);
                    button(x, c, b, false);
                }
                unsafe { (x.sync)(c.dpy, 0) };
                String::new()
            }
            DeskInput::Type { text, .. } => type_text(x, c, text),
            DeskInput::Key { keysym, mods } => {
                press_combo(x, c, *keysym, mods)?;
                if is_ime_switch(input) {
                    // the input-source switch: wait for it, then the name is read anew
                    std::thread::sleep(IME_SWITCH_PAUSE);
                    *IME.lock().unwrap_or_else(|e| e.into_inner()) = None;
                }
                String::new()
            }
        };
        Ok(out)
    })?
}

// ---- Text with no keys: pasted ----

/// The desktop's own clipboard keeper reads each new text at once; wait for
/// that, so its read is not taken for the app's.
const CLIP_SETTLE: Duration = Duration::from_millis(120);
/// How long the app may take to ask for the text.
const CLIP_WAIT: Duration = Duration::from_millis(1500);
/// An app can read the text more than once for one paste.
const CLIP_AFTER: Duration = Duration::from_millis(300);
const IME_ON: &str = "Not typed: the desktop's Chinese input method is on and would change it. Tap IME to switch, then send it again.";
const NOT_TAKEN: &str = "Nothing took the text. Tap a text box on the screen first, then send it again.";
/// Shift+Insert pastes CLIPBOARD in most apps and PRIMARY in terminals, so
/// the text goes on both and the app need not be known.
const SELECTIONS: [&CStr; 2] = [c"CLIPBOARD", c"PRIMARY"];

/// How many times an app has read our text.
static CLIP_READS: AtomicU32 = AtomicU32::new(0);
/// One paste at a time: a second one would save the first one's text as "old".
static PASTING: Mutex<()> = Mutex::new(());

#[repr(C)]
struct TargetEntry {
    target: *const c_char,
    flags: c_uint,
    info: c_uint,
}

type ClipGet = extern "C" fn(*mut c_void, *mut c_void, c_uint, *mut c_void);
type ClipClear = extern "C" fn(*mut c_void, *mut c_void);
type ClipText = extern "C" fn(*mut c_void, *const c_char, *mut c_void);

extern "C" {
    fn gtk_clipboard_set_with_data(cb: *mut c_void, targets: *const TargetEntry, n: c_uint, get: ClipGet, clear: ClipClear, data: *mut c_void) -> c_int;
    fn gtk_clipboard_request_text(cb: *mut c_void, got: ClipText, data: *mut c_void);
    fn gtk_clipboard_clear(cb: *mut c_void);
    fn gtk_selection_data_set_text(sel: *mut c_void, text: *const c_char, len: c_int) -> c_int;
}

/// An app asks for the text.
extern "C" fn clip_get(_cb: *mut c_void, sel: *mut c_void, _info: c_uint, data: *mut c_void) {
    // SAFETY: `data` is the CString of `clip_put`, alive until `clip_clear`.
    unsafe { gtk_selection_data_set_text(sel, (*data.cast::<CString>()).as_ptr(), -1) };
    CLIP_READS.fetch_add(1, Ordering::AcqRel);
}

/// Something else is on the clipboard now: the text is let go.
extern "C" fn clip_clear(_cb: *mut c_void, data: *mut c_void) {
    drop(unsafe { Box::from_raw(data.cast::<CString>()) });
}

type OldText = (usize, Option<CString>);

/// The answer to `gtk_clipboard_request_text`; GTK calls it exactly once.
extern "C" fn clip_old(_cb: *mut c_void, text: *const c_char, data: *mut c_void) {
    let ask = unsafe { Box::from_raw(data.cast::<(usize, Sender<OldText>)>()) };
    let old = (!text.is_null()).then(|| unsafe { CStr::from_ptr(text) }.to_owned());
    let _ = ask.1.send((ask.0, old));
}

fn clipboard(i: usize) -> *mut c_void {
    use tabit_vte::gtk::{gdk_atom_intern, gtk_clipboard_get};
    unsafe { gtk_clipboard_get(gdk_atom_intern(SELECTIONS[i].as_ptr(), 0)) }
}

fn clip_put(text: &CStr) {
    let t = |target: &'static CStr| TargetEntry { target: target.as_ptr(), flags: 0, info: 0 };
    let targets = [t(c"UTF8_STRING"), t(c"text/plain;charset=utf-8"), t(c"text/plain")];
    for i in 0..SELECTIONS.len() {
        let data = Box::into_raw(Box::new(text.to_owned())).cast();
        if unsafe { gtk_clipboard_set_with_data(clipboard(i), targets.as_ptr(), targets.len() as c_uint, clip_get, clip_clear, data) } == 0 {
            clip_clear(ptr::null_mut(), data);
        }
    }
}

/// Paste `text` into the app in front, then put back the text that was on
/// the clipboard (a copied picture is lost). Gives back the control
/// characters, which are left out.
fn paste_text(text: &str) -> Result<String, (u16, String)> {
    let on_gtk = |f: Box<dyn FnOnce() + Send>| GtkTabitBridge::dispatch_on_idle(f).map_err(|e| (503, e));
    let _one = PASTING.lock().unwrap_or_else(|e| e.into_inner());
    let (good, missed): (String, String) = text.chars().partition(|ch| char_keysym(*ch).is_some());
    let Ok(good) = CString::new(good) else { return Ok(missed) };
    if good.is_empty() {
        return Ok(missed);
    }
    let (tx, rx) = channel::<OldText>();
    on_gtk(Box::new(move || {
        for i in 0..SELECTIONS.len() {
            let ask = Box::into_raw(Box::new((i, tx.clone())));
            unsafe { gtk_clipboard_request_text(clipboard(i), clip_old, ask.cast()) };
        }
    }))?;
    let mut old = [None, None];
    let until = Instant::now() + Duration::from_secs(1);
    // ends early when both have answered: the last sender is gone then
    while let Ok((i, t)) = rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
        old[i] = t;
    }
    on_gtk(Box::new(move || clip_put(&good)))?;
    std::thread::sleep(CLIP_SETTLE);
    CLIP_READS.store(0, Ordering::Release);
    let pressed = with_conn(|x, c| press_combo(x, c, XK_INSERT, &[XK_SHIFT_L])).and_then(|r| r);
    let since = Instant::now();
    let taken = || CLIP_READS.load(Ordering::Acquire) > 0;
    while pressed.is_ok() && !taken() && since.elapsed() < CLIP_WAIT {
        std::thread::sleep(Duration::from_millis(10));
    }
    let taken = taken();
    if taken {
        std::thread::sleep(CLIP_AFTER);
    }
    on_gtk(Box::new(move || {
        for (i, t) in old.iter().enumerate() {
            match t {
                Some(t) => unsafe { tabit_vte::gtk::gtk_clipboard_set_text(clipboard(i), t.as_ptr(), -1) },
                None => unsafe { gtk_clipboard_clear(clipboard(i)) },
            }
        }
    }))?;
    pressed?;
    if taken { Ok(missed) } else { Err((409, NOT_TAKEN.into())) }
}

// ---- The picture ----

extern "C" {
    fn gdk_get_default_root_window() -> *mut c_void;
    fn gdk_window_get_width(win: *mut c_void) -> c_int;
    fn gdk_window_get_height(win: *mut c_void) -> c_int;
    fn gdk_pixbuf_get_from_window(win: *mut c_void, x: c_int, y: c_int, w: c_int, h: c_int) -> *mut c_void;
    #[cfg(target_os = "macos")]
    fn gdk_pixbuf_new(colors: c_int, alpha: c_int, bits: c_int, w: c_int, h: c_int) -> *mut c_void;
    #[cfg(target_os = "macos")]
    fn gdk_pixbuf_get_pixels(pb: *mut c_void) -> *mut u8;
    fn gdk_pixbuf_get_width(pb: *mut c_void) -> c_int;
    fn gdk_pixbuf_get_height(pb: *mut c_void) -> c_int;
    fn gdk_pixbuf_get_n_channels(pb: *mut c_void) -> c_int;
    fn gdk_pixbuf_get_rowstride(pb: *mut c_void) -> c_int;
    fn gdk_pixbuf_get_byte_length(pb: *mut c_void) -> usize;
    fn gdk_pixbuf_read_pixels(pb: *mut c_void) -> *const u8;
    fn gdk_pixbuf_new_subpixbuf(pb: *mut c_void, x: c_int, y: c_int, w: c_int, h: c_int) -> *mut c_void;
    fn gdk_pixbuf_scale_simple(pb: *mut c_void, w: c_int, h: c_int, interp: c_int) -> *mut c_void;
}

const GDK_INTERP_BILINEAR: c_int = 2;

/// A pixbuf of ours, let go when dropped.
struct Pixbuf(*mut c_void);

// SAFETY: the pixels are written once, before anyone else has the pixbuf, and
// only read after that; GObject counts its users atomically.
unsafe impl Send for Pixbuf {}
unsafe impl Sync for Pixbuf {}

impl Drop for Pixbuf {
    fn drop(&mut self) {
        unsafe { tabit_vte::gtk::g_object_unref(self.0) };
    }
}

impl Pixbuf {
    fn of(pb: *mut c_void) -> Option<Self> {
        (!pb.is_null()).then_some(Self(pb))
    }

    /// Width and height in pixels.
    fn size(&self) -> (i32, i32) {
        unsafe { (gdk_pixbuf_get_width(self.0), gdk_pixbuf_get_height(self.0)) }
    }

    fn jpeg(&self, quality: &CStr) -> Option<Vec<u8>> {
        use tabit_vte::gtk::{g_error_free, g_free, gdk_pixbuf_save_to_buffer};
        let (mut buf, mut len, mut err): (*mut u8, usize, *mut c_void) = (ptr::null_mut(), 0, ptr::null_mut());
        unsafe {
            let ok = gdk_pixbuf_save_to_buffer(
                self.0,
                &mut buf,
                &mut len,
                c"jpeg".as_ptr(),
                &mut err,
                c"quality".as_ptr(),
                quality.as_ptr(),
                ptr::null::<c_char>(),
            );
            if !err.is_null() {
                g_error_free(err);
            }
            if buf.is_null() {
                return None;
            }
            let jpeg = (ok != 0 && len > 0).then(|| std::slice::from_raw_parts(buf, len).to_vec());
            g_free(buf as *mut c_void);
            jpeg
        }
    }
}

const NO_PICTURE: &str = "could not read the screen";

/// The main screen of a Mac. Any thread.
#[cfg(target_os = "macos")]
fn grab() -> Result<Pixbuf, String> {
    let p = crate::desk_mac::grab()?;
    let pb = Pixbuf::of(unsafe { gdk_pixbuf_new(0, 0, 8, p.w, p.h) }).ok_or(NO_PICTURE)?;
    let row = p.w as usize * 3;
    unsafe {
        let (to, stride) = (gdk_pixbuf_get_pixels(pb.0), gdk_pixbuf_get_rowstride(pb.0) as usize);
        for (y, line) in p.pixels.chunks_exact(row).enumerate() {
            ptr::copy_nonoverlapping(line.as_ptr(), to.add(y * stride), row);
        }
    }
    Ok(pb)
}

/// The whole screen in device pixels, whatever the window scale. GTK thread only.
#[cfg(not(target_os = "macos"))]
fn grab() -> Result<Pixbuf, String> {
    unsafe {
        let root = gdk_get_default_root_window();
        if root.is_null() {
            return Err(NO_PICTURE.into());
        }
        Pixbuf::of(gdk_pixbuf_get_from_window(root, 0, 0, gdk_window_get_width(root), gdk_window_get_height(root))).ok_or(NO_PICTURE.into())
    }
}

/// The whole screen as a JPEG (quality 60), `width` wide (clamped to
/// 320..=screen width). Run it on the GTK thread.
pub fn grab_jpeg(width: i32) -> Result<DeskFrame, String> {
    let mut pb = grab()?;
    let (sw, sh) = pb.size();
    let w = clamp_width(width, sw);
    if w != sw {
        let h = ((i64::from(sh) * i64::from(w) + i64::from(sw) / 2) / i64::from(sw)).max(1) as c_int;
        pb = Pixbuf::of(unsafe { gdk_pixbuf_scale_simple(pb.0, w, h, GDK_INTERP_BILINEAR) }).ok_or(NO_PICTURE)?;
    }
    Ok(DeskFrame { jpeg: pb.jpeg(c"60").ok_or(NO_PICTURE)?, screen_w: sw, screen_h: sh })
}

// ---- What changed on the screen ----

/// A picture a page may have.
struct Shot {
    id: String,
    pic: Pixbuf,
    at: Instant,
}

impl Shot {
    /// The pixels and the bytes from one row to the next, for plain RGB.
    fn rgb(&self) -> Option<(&[u8], usize)> {
        unsafe {
            if gdk_pixbuf_get_n_channels(self.pic.0) != 3 {
                return None;
            }
            let bytes = std::slice::from_raw_parts(gdk_pixbuf_read_pixels(self.pic.0), gdk_pixbuf_get_byte_length(self.pic.0));
            Some((bytes, gdk_pixbuf_get_rowstride(self.pic.0) as usize))
        }
    }

    /// Where this one differs from `old`: the whole screen when they cannot be compared.
    fn changes_since(&self, old: &Shot) -> Vec<Rect> {
        let (w, h) = self.pic.size();
        match (old.rgb(), self.rgb()) {
            (Some((a, sa)), Some((b, sb))) if sa == sb && a.len() == b.len() && old.pic.size() == (w, h) => changed_parts(a, b, sa, w, h),
            _ => vec![(0, 0, w, h)],
        }
    }
}

/// The pictures the pages have, and when to look again.
struct Eyes {
    shots: Vec<Arc<Shot>>,
    /// How many were made, for their names.
    made: u64,
    input: Option<Instant>,
    used: Instant,
    /// A thread waits to forget the pictures.
    tidy: bool,
}

static EYES: Mutex<Option<Eyes>> = Mutex::new(None);
/// An input was sent: the screen is about to change.
static INPUT: Condvar = Condvar::new();
/// One for each page that looks; a picture is 6 MB on a 1920x1080 screen.
const KEEP_SHOTS: usize = 4;
/// The pictures are forgotten this long after the last look.
const FORGET_AFTER: Duration = Duration::from_secs(12);

fn eyes<R>(f: impl FnOnce(&mut Eyes) -> R) -> R {
    let mut g = EYES.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(|| Eyes { shots: Vec::new(), made: 0, input: None, used: Instant::now(), tidy: false }))
}

fn look_soon() {
    eyes(|e| e.input = Some(Instant::now()));
    INPUT.notify_all();
}

/// How long after a look the next one is due. Quick right after an input, to
/// show what it did; else once a second: a clock or a spinner must not cost
/// the phone's data all day.
fn pace(since_input: Option<Duration>) -> Duration {
    match since_input {
        Some(t) if t < Duration::from_millis(800) => Duration::from_millis(60),
        Some(t) if t < Duration::from_secs(3) => Duration::from_millis(150),
        _ => Duration::from_secs(1),
    }
}

/// Wait until the next look after `last` is due, or `until`.
fn wait_to_look(last: Instant, until: Instant) {
    let mut g = EYES.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        let due = last + pace(g.as_ref().and_then(|e| e.input).map(|t| t.elapsed()));
        let rest = due.min(until).saturating_duration_since(Instant::now());
        if rest.is_zero() {
            return;
        }
        g = INPUT.wait_timeout(g, rest).unwrap_or_else(|e| e.into_inner()).0;
    }
}

/// The screen now, not yet kept.
fn look() -> Result<Shot, (u16, String)> {
    // on a Mac it takes 40 ms: not on the GTK thread
    #[cfg(target_os = "macos")]
    let pic = grab().map_err(|e| (503, e))?;
    #[cfg(not(target_os = "macos"))]
    let pic = GtkTabitBridge::dispatch_on_idle(grab).and_then(|r| r).map_err(|e| (503, e))?;
    let n = eyes(|e| {
        e.used = Instant::now();
        e.made += 1;
        e.made
    });
    static SEED: OnceLock<u128> = OnceLock::new();
    // a page may still name a picture of the tabit before this one
    let seed = SEED.get_or_init(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_micros()));
    Ok(Shot { id: format!("{seed:x}-{n}"), pic, at: Instant::now() })
}

/// `GET /api/desk/live`: see `TabitBridge::desk_live`. `why`: the reason the
/// view cannot be used (any more), asked before each look.
pub fn live(have: &str, wait: Duration, why: impl Fn() -> Option<String>) -> Result<Option<DeskLive>, (u16, String)> {
    let until = Instant::now() + wait;
    let old = eyes(|e| e.shots.iter().find(|s| s.id == have).cloned());
    let Some(old) = old else {
        let shot = look()?;
        let (w, h) = shot.pic.size();
        return pack(shot, vec![(0, 0, w, h)], have).map(Some);
    };
    let mut last = old.at;
    loop {
        wait_to_look(last, until);
        if let Some(why) = why() {
            return Err((403, why));
        }
        let shot = look()?;
        last = shot.at;
        let parts = shot.changes_since(&old);
        if !parts.is_empty() {
            return pack(shot, parts, have).map(Some);
        }
        if Instant::now() >= until {
            return Ok(None);
        }
    }
}

/// The JPEGs of `parts`; the picture is kept for the page's next question,
/// in the place of `had`, the one the page had (a slower page keeps its own).
fn pack(shot: Shot, parts: Vec<Rect>, had: &str) -> Result<DeskLive, (u16, String)> {
    let (screen_w, screen_h) = shot.pic.size();
    let mut out = Vec::with_capacity(parts.len());
    for rect in parts {
        let (x, y, w, h) = rect;
        // small parts can be sharper: they cost little
        let quality = if (w, h) == (screen_w, screen_h) { c"60" } else { c"75" };
        let jpeg = Pixbuf::of(unsafe { gdk_pixbuf_new_subpixbuf(shot.pic.0, x, y, w, h) }).and_then(|p| p.jpeg(quality));
        out.push(DeskPart { rect, jpeg: jpeg.ok_or((503, NO_PICTURE.to_string()))? });
    }
    let id = shot.id.clone();
    let start_tidy = eyes(|e| {
        e.shots.retain(|s| s.id != had);
        if e.shots.len() >= KEEP_SHOTS {
            e.shots.remove(0);
        }
        e.shots.push(Arc::new(shot));
        !std::mem::replace(&mut e.tidy, true)
    });
    if start_tidy {
        std::thread::spawn(tidy);
    }
    Ok(DeskLive { id, screen_w, screen_h, parts: out })
}

/// Forget the pictures once nobody looks any more.
fn tidy() {
    loop {
        std::thread::sleep(FORGET_AFTER / 3);
        let done = eyes(|e| {
            let idle = e.used.elapsed() > FORGET_AFTER;
            if idle {
                e.shots = Vec::new();
                e.tidy = false;
            }
            idle
        });
        if done {
            // glibc keeps freed pictures for later; give them back
            #[cfg(target_env = "gnu")]
            unsafe {
                libc::malloc_trim(0)
            };
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wayland_is_seen_from_the_environment() {
        // read only: the env of this test process is not changed
        let want = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
            || std::env::var("XDG_SESSION_TYPE").is_ok_and(|v| v.eq_ignore_ascii_case("wayland"));
        assert_eq!(is_wayland(), want);
    }

    #[test]
    fn caps_lock_turns_shift_around_on_letter_keys_only() {
        let mut k = Keys { lo: [0; 256], hi: [0; 256] };
        (k.lo[38], k.hi[38]) = (0x61, 0x41); // a A
        (k.lo[34], k.hi[34]) = (0xe8, 0xe9); // Italian: e-grave, e-acute
        (k.lo[20], k.hi[20]) = (0xdf, 0x3f); // German: sharp s, ?
        (k.lo[10], k.hi[10]) = (0x31, 0x21); // 1 !
        // no Caps Lock: plain is plain
        assert_eq!(plan_key(&k, 0x61, false), Some((38, false)));
        assert_eq!(plan_key(&k, 0x41, false), Some((38, true)));
        // Caps Lock on: a letter key is turned around
        assert_eq!(plan_key(&k, 0x61, true), Some((38, true)));
        assert_eq!(plan_key(&k, 0x41, true), Some((38, false)));
        // ... a lower-case letter on any other key would come out upper case: not typed
        assert_eq!(plan_key(&k, 0xe8, true), None);
        assert_eq!(plan_key(&k, 0xe9, true), None);
        assert_eq!(plan_key(&k, 0xdf, true), None);
        // ... and what is not a lower-case letter is typed as without Caps Lock
        assert_eq!(plan_key(&k, 0x3f, true), Some((20, true)));
        assert_eq!(plan_key(&k, 0x31, true), Some((10, false)));
        assert_eq!(plan_key(&k, 0x21, true), Some((10, true)));
        // without Caps Lock those letters are typed
        assert_eq!(plan_key(&k, 0xe8, false), Some((34, false)));
        assert_eq!(plan_key(&k, 0xe9, false), Some((34, true)));
        // no key gives it: not typed
        assert_eq!(plan_key(&k, 0x7a, true), None);
    }

    #[test]
    fn a_double_tap_is_never_a_triple_click() {
        let ms = Duration::from_millis;
        assert_eq!(rest_of_double(Some(ms(120))), (ms(0), 1));
        assert_eq!(rest_of_double(Some(ms(400))), (ms(200), 2));
        assert_eq!(rest_of_double(Some(ms(5000))), (ms(0), 2));
        assert_eq!(rest_of_double(None), (ms(0), 2));
    }

    #[test]
    fn looks_are_quick_only_after_an_input() {
        let ms = Duration::from_millis;
        assert_eq!([pace(Some(ms(10))), pace(Some(ms(2000))), pace(Some(ms(9000))), pace(None)], [ms(60), ms(150), ms(1000), ms(1000)]);
    }

    #[test]
    fn x_libraries_load_without_a_display() {
        // dlopen and dlsym only: no connection is made
        if std::path::Path::new("/usr/lib/x86_64-linux-gnu/libXtst.so.6").exists() {
            assert!(xlib().is_some());
        }
    }

    /// The display test: the real picture and input code on a private Xvfb.
    /// Never on the real display. A driver starts Xvfb on :198 and an app
    /// to type into, runs this test by its exact name with DISPLAY=:198,
    /// DESK_LIVE_OUT (a folder: frame.jpg, frame.size and missed.json are
    /// written there), DESK_LIVE_W (the frame width) and DESK_LIVE_STEPS
    /// (the inputs, see below), then checks what landed in the app.
    #[test]
    #[ignore]
    fn desk_live_on_private_xvfb() {
        assert_eq!(std::env::var("DISPLAY").as_deref(), Ok(":198"), "only on the private Xvfb :198");
        assert!(tabit_vte::init_gtk());
        ensure(open_display).unwrap();
        let out = std::env::var("DESK_LIVE_OUT").unwrap();
        let width: i32 = std::env::var("DESK_LIVE_W").unwrap().parse().unwrap();
        let f = grab_jpeg(width).unwrap();
        assert_eq!(&f.jpeg[..3], &[0xff, 0xd8, 0xff]);
        std::fs::write(format!("{out}/frame.jpg"), &f.jpeg).unwrap();
        std::fs::write(format!("{out}/frame.size"), format!("{}x{}", f.screen_w, f.screen_h)).unwrap();
        let (w, h, _) = info();
        assert_eq!((w, h), (f.screen_w, f.screen_h));
        // the steps: [{"tap": [x, y]} | {"type": "text"} | {"key": [name, mods]} | {"wait": ms}]
        let steps: serde_json::Value = serde_json::from_str(&std::env::var("DESK_LIVE_STEPS").unwrap()).unwrap();
        // the steps run beside the GTK loop, as in the app: a paste needs it
        let hands = std::thread::spawn(move || {
            let missed = live_steps(&steps);
            tabit_vte::events::idle_add(|| unsafe { tabit_vte::gtk::gtk_main_quit() });
            missed
        });
        unsafe { tabit_vte::gtk::gtk_main() };
        let missed = hands.join().unwrap();
        std::fs::write(format!("{out}/missed.json"), serde_json::json!(missed).to_string()).unwrap();
    }

    fn live_steps(steps: &serde_json::Value) -> Vec<String> {
        let mut missed = Vec::new();
        for s in steps.as_array().unwrap() {
            if let Some(t) = s.get("tap") {
                let i = DeskInput::Tap { x: t[0].as_f64().unwrap(), y: t[1].as_f64().unwrap(), button: 1, count: 1 };
                send(&i).unwrap();
            } else if let Some(t) = s.get("type") {
                let hidden = s.get("hidden").is_some();
                missed.push(send(&DeskInput::Type { text: t.as_str().unwrap().to_string(), hidden }).unwrap_or_else(|(code, why)| format!("{code} {why}")));
            } else if let Some(k) = s.get("key") {
                let i = tabit_server::desk::parse_input("key", &serde_json::json!({ "key": k[0], "mods": k[1] })).unwrap();
                send(&i).unwrap();
            } else if let Some(ms) = s.get("wait").and_then(|v| v.as_u64()) {
                std::thread::sleep(Duration::from_millis(ms));
            }
        }
        missed
    }

    /// Two threads at once, as in the running app: the GTK thread grabs the
    /// screen through GDK's X connection while another thread sends input
    /// through ours. Xlib is not told about threads (no XInitThreads), so
    /// this checks the two connections do not trip over each other. Run by
    /// its exact name with DISPLAY=:198 (a private Xvfb) and DESK_LIVE_SECS.
    #[test]
    #[ignore]
    fn desk_two_threads_on_private_xvfb() {
        assert_eq!(std::env::var("DISPLAY").as_deref(), Ok(":198"), "only on the private Xvfb :198");
        assert!(tabit_vte::init_gtk());
        ensure(open_display).unwrap();
        let secs: u64 = std::env::var("DESK_LIVE_SECS").unwrap().parse().unwrap();
        let until = Instant::now() + Duration::from_secs(secs);
        let hands = std::thread::spawn(move || {
            let mut sent = 0u32;
            while Instant::now() < until {
                let f = f64::from(sent % 97) / 97.0;
                send(&DeskInput::Tap { x: f, y: 1.0 - f, button: 1, count: 1 }).unwrap();
                send(&DeskInput::Scroll { x: f, y: f, dy: 1 }).unwrap();
                assert_eq!(send(&DeskInput::Type { text: "Ab1!".into(), hidden: false }).unwrap(), "");
                let _ = info();
                sent += 3;
            }
            sent
        });
        let mut frames = 0u32;
        while Instant::now() < until {
            let f = grab_jpeg(640).unwrap();
            assert_eq!(&f.jpeg[..3], &[0xff, 0xd8, 0xff]);
            frames += 1;
        }
        let sent = hands.join().unwrap();
        println!("two threads: {frames} frames, {sent} inputs in {secs} s");
        assert!(frames > 50 && sent > 50);
    }
}
