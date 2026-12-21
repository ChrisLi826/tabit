//! The desktop view's hands and eyes (`/api/desk/*`): the whole screen as a
//! JPEG (GDK, on the GTK thread) and taps, scrolls and keys through XTest.
//!
//! libX11 and libXtst are loaded at run time, so tabit starts without them.
//! The input goes through a connection of our own, behind a Mutex. Xlib ends
//! the whole process on an X protocol error, so every value is checked
//! before it is sent: buttons 1..=5, keycodes 8..=255, points on the screen.
//! Typed text can be a password: it is never logged, and never put in an
//! error, an argv or a file.

use std::ffi::{c_char, c_int, c_uint, c_ulong, c_void, CStr};
use std::io::Read;
use std::process::{Command, Stdio};
use std::ptr;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tabit_server::desk::{char_keysym, clamp_width, frac_to_px, DeskFrame, DeskInput, XK_SHIFT_L, XK_SPACE, XK_SUPER_L};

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
    let mut g = CONN.lock().unwrap_or_else(|e| e.into_inner());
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

/// Send one input. Ok: the typed chars that had no key ("" for the rest).
pub fn send(input: &DeskInput) -> Result<String, (u16, String)> {
    with_conn(|x, c| {
        let out = match input {
            DeskInput::Tap { x: fx, y: fy, button: b, count } => {
                move_to(x, c, *fx, *fy)?;
                for _ in 0..(*count).min(2) {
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
            DeskInput::Type { text } => type_text(x, c, text),
            DeskInput::Key { keysym, mods } => {
                press_combo(x, c, *keysym, mods)?;
                if *keysym == XK_SPACE && mods.contains(&XK_SUPER_L) {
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

// ---- The picture (GTK thread only) ----

extern "C" {
    fn gdk_get_default_root_window() -> *mut c_void;
    fn gdk_window_get_width(win: *mut c_void) -> c_int;
    fn gdk_window_get_height(win: *mut c_void) -> c_int;
    fn gdk_pixbuf_get_from_window(win: *mut c_void, x: c_int, y: c_int, w: c_int, h: c_int) -> *mut c_void;
    fn gdk_pixbuf_get_width(pb: *mut c_void) -> c_int;
    fn gdk_pixbuf_get_height(pb: *mut c_void) -> c_int;
    fn gdk_pixbuf_scale_simple(pb: *mut c_void, w: c_int, h: c_int, interp: c_int) -> *mut c_void;
}

const GDK_INTERP_BILINEAR: c_int = 2;

/// The whole screen as a JPEG (quality 60), `width` wide (clamped to
/// 320..=screen width). Run it on the GTK thread.
pub fn grab_jpeg(width: i32) -> Result<DeskFrame, String> {
    use tabit_vte::gtk::{g_error_free, g_free, g_object_unref, gdk_pixbuf_save_to_buffer};
    let fail = || "could not read the screen".to_string();
    unsafe {
        let root = gdk_get_default_root_window();
        if root.is_null() {
            return Err(fail());
        }
        let shot = gdk_pixbuf_get_from_window(root, 0, 0, gdk_window_get_width(root), gdk_window_get_height(root));
        if shot.is_null() {
            return Err(fail());
        }
        // the pixbuf is in device pixels, whatever the window scale
        let (sw, sh) = (gdk_pixbuf_get_width(shot), gdk_pixbuf_get_height(shot));
        let w = clamp_width(width, sw);
        let pb = if w == sw {
            shot
        } else {
            let h = ((i64::from(sh) * i64::from(w) + i64::from(sw) / 2) / i64::from(sw)).max(1) as c_int;
            let scaled = gdk_pixbuf_scale_simple(shot, w, h, GDK_INTERP_BILINEAR);
            g_object_unref(shot);
            if scaled.is_null() {
                return Err(fail());
            }
            scaled
        };
        let mut buf: *mut u8 = ptr::null_mut();
        let mut len: usize = 0;
        let mut err: *mut c_void = ptr::null_mut();
        let ok = gdk_pixbuf_save_to_buffer(
            pb,
            &mut buf,
            &mut len,
            c"jpeg".as_ptr(),
            &mut err,
            c"quality".as_ptr(),
            c"60".as_ptr(),
            ptr::null::<c_char>(),
        );
        g_object_unref(pb);
        if !err.is_null() {
            g_error_free(err);
        }
        if ok == 0 || buf.is_null() || len == 0 {
            if !buf.is_null() {
                g_free(buf as *mut c_void);
            }
            return Err(fail());
        }
        let jpeg = std::slice::from_raw_parts(buf, len).to_vec();
        g_free(buf as *mut c_void);
        Ok(DeskFrame { jpeg, screen_w: sw, screen_h: sh })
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
        let mut missed = Vec::new();
        for s in steps.as_array().unwrap() {
            if let Some(t) = s.get("tap") {
                let i = DeskInput::Tap { x: t[0].as_f64().unwrap(), y: t[1].as_f64().unwrap(), button: 1, count: 1 };
                send(&i).unwrap();
            } else if let Some(t) = s.get("type") {
                missed.push(send(&DeskInput::Type { text: t.as_str().unwrap().to_string() }).unwrap());
            } else if let Some(k) = s.get("key") {
                let i = tabit_server::desk::parse_input("key", &serde_json::json!({ "key": k[0], "mods": k[1] })).unwrap();
                send(&i).unwrap();
            } else if let Some(ms) = s.get("wait").and_then(|v| v.as_u64()) {
                std::thread::sleep(Duration::from_millis(ms));
            }
        }
        std::fs::write(format!("{out}/missed.json"), serde_json::json!(missed).to_string()).unwrap();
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
                assert_eq!(send(&DeskInput::Type { text: "Ab1!".into() }).unwrap(), "");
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
