//! The desktop view on a Mac: the screen's picture and the mouse, keys and
//! text, through CoreGraphics. macOS gives neither before the owner allows
//! tabit in System Settings: Screen Recording for the picture, Accessibility
//! for the input (System & App Protection Override since macOS 27.3). It ties
//! that to tabit's signature, see `scripts/mac-app.sh`. What runs in a tab
//! counts as tabit there, and is allowed the same.
//!
//! Text goes in as Unicode, so Chinese and emoji need no clipboard. An input
//! method would change it: for that moment a plain keyboard layout is chosen.
//! Typed text can be a password: never logged, never in an error.

use libc::{c_char, c_void};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use tabit_server::desk::{is_ime_switch, DeskInput};

/// The modifier keys' names (X keysyms), as tabit's page sends them.
const XK_SHIFT_L: u32 = 0xffe1;
const XK_CONTROL_L: u32 = 0xffe3;
const XK_ALT_L: u32 = 0xffe9;
const XK_SUPER_L: u32 = 0xffeb;

type Ref = *const c_void;
type Failed = (u16, String);

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Point {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Area {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn CGMainDisplayID() -> u32;
    fn CGDisplayBounds(d: u32) -> Area;
    fn CGDisplayIsAsleep(d: u32) -> u32;
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
    fn CGPreflightPostEventAccess() -> bool;
    fn CGRequestPostEventAccess() -> bool;
    fn CGImageGetWidth(im: Ref) -> usize;
    fn CGImageGetHeight(im: Ref) -> usize;
    fn CGColorSpaceCreateWithName(name: Ref) -> Ref;
    fn CGBitmapContextCreate(data: *mut c_void, w: usize, h: usize, bits: usize, stride: usize, space: Ref, info: u32) -> Ref;
    fn CGContextDrawImage(c: Ref, r: Area, im: Ref);
    fn CGEventSourceCreate(state: i32) -> Ref;
    fn CGEventCreateMouseEvent(src: Ref, kind: u32, at: Point, button: u32) -> Ref;
    fn CGEventCreateScrollWheelEvent2(src: Ref, units: u32, wheels: u32, w1: i32, w2: i32, w3: i32) -> Ref;
    fn CGEventCreateKeyboardEvent(src: Ref, key: u16, down: bool) -> Ref;
    fn CGEventKeyboardSetUnicodeString(e: Ref, len: usize, text: *const u16);
    fn CGEventSetFlags(e: Ref, flags: u64);
    fn CGEventSetIntegerValueField(e: Ref, field: u32, v: i64);
    fn CGEventSetLocation(e: Ref, at: Point);
    fn CGEventPost(tap: u32, e: Ref);
    static kCGColorSpaceSRGB: Ref;
    fn AXUIElementCreateSystemWide() -> Ref;
    fn AXUIElementCopyElementAtPosition(all: Ref, x: f32, y: f32, out: *mut Ref) -> i32;
    fn AXUIElementCopyAttributeValue(e: Ref, name: Ref, out: *mut Ref) -> i32;
    fn AXUIElementPerformAction(e: Ref, action: Ref) -> i32;
    fn AXValueGetValue(v: Ref, kind: u32, out: *mut c_void) -> u8;
    fn AXUIElementGetPid(e: Ref, pid: *mut i32) -> i32;
    fn AXUIElementSetMessagingTimeout(e: Ref, seconds: f32) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(r: Ref);
    fn CFRetain(r: Ref) -> Ref;
    fn CFEqual(a: Ref, b: Ref) -> u8;
    fn CFArrayGetCount(a: Ref) -> isize;
    fn CFArrayGetValueAtIndex(a: Ref, i: isize) -> Ref;
    fn CFBooleanGetValue(b: Ref) -> u8;
    fn CFStringGetCString(s: Ref, buf: *mut c_char, size: isize, enc: u32) -> u8;
    fn CFStringCreateWithCString(a: Ref, s: *const c_char, enc: u32) -> Ref;
}

#[link(name = "Carbon", kind = "framework")]
extern "C" {
    fn TISCopyCurrentKeyboardInputSource() -> Ref;
    fn TISCopyCurrentASCIICapableKeyboardLayoutInputSource() -> Ref;
    fn TISCreateInputSourceList(filter: Ref, all: u8) -> Ref;
    fn TISGetInputSourceProperty(s: Ref, key: Ref) -> Ref;
    fn TISSelectInputSource(s: Ref) -> i32;
    static kTISPropertyInputSourceID: Ref;
    static kTISPropertyInputSourceType: Ref;
    static kTISPropertyInputSourceCategory: Ref;
    static kTISPropertyInputSourceIsSelectCapable: Ref;
    static kTISCategoryKeyboardInputSource: Ref;
    static kTISTypeKeyboardLayout: Ref;
}

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOPMAssertionDeclareUserActivity(name: Ref, kind: u32, id: *mut u32) -> i32;
}

const UTF8: u32 = 0x0800_0100;
const NO_PICTURE: &str = "could not read the screen";
const NO_INPUT: &str = "could not send the input";
/// Pause after each key, so a busy app keeps the order.
const KEY_PAUSE: Duration = Duration::from_millis(6);
/// How long the apps take to notice another input method.
const IME_PAUSE: Duration = Duration::from_millis(120);
/// A wider picture is made this wide: a Retina screen has four times the
/// pixels a phone can show.
const MAX_W: usize = 1920;

/// Something CoreFoundation gave us to keep: let go when dropped.
struct Held(Ref);

// SAFETY: CoreFoundation counts its users atomically, and what is held here
// does not change after it was made.
unsafe impl Send for Held {}

impl Held {
    fn of(r: Ref) -> Option<Self> {
        (!r.is_null()).then_some(Self(r))
    }

    /// For an input source: use it from now on. First thread only.
    unsafe fn select(self) {
        TISSelectInputSource(self.0);
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) };
    }
}

// ---- What the owner allows ----

/// Whether macOS lets tabit see the screen and use the mouse and the keys. A
/// "no" is remembered until the program ends.
fn allowed() -> (bool, bool) {
    unsafe { (CGPreflightScreenCaptureAccess(), CGPreflightPostEventAccess()) }
}

/// `tabit --desk-allowed`: what a tabit started now is allowed.
pub fn say_allowed() {
    let (see, touch) = allowed();
    println!("{see} {touch}");
}

fn allowed_when_new() -> bool {
    let out = std::env::current_exe().and_then(|e| std::process::Command::new(e).arg("--desk-allowed").output());
    out.is_ok_and(|o| o.stdout == b"true true\n")
}

/// macOS asked the owner since this tabit started: once is enough.
static ASKED: AtomicBool = AtomicBool::new(false);

/// Why the view cannot be used yet. The first time, macOS shows its own
/// questions on the Mac's screen. Not for GTK's thread: it may wait.
pub fn why() -> Option<String> {
    let (see, touch) = allowed();
    let what = match (see, touch) {
        (true, true) => return None,
        (false, false) => "Screen Recording, and in System & App Protection Override (Accessibility before macOS 27.3)",
        (false, true) => "Screen Recording",
        _ => "System & App Protection Override (Accessibility before macOS 27.3)",
    };
    if allowed_when_new() {
        return Some("macOS allows it now. Restart tabit once (Settings > Restart), then open this page again.".into());
    }
    if !ASKED.swap(true, Ordering::Relaxed) {
        unsafe {
            if !see {
                CGRequestScreenCaptureAccess();
            }
            if !touch {
                CGRequestPostEventAccess();
            }
        }
    }
    Some(format!("macOS does not allow this yet. On the Mac, open System Settings > Privacy & Security and allow \"tabit\" in {what}. Then restart tabit."))
}

// ---- The picture ----

/// The main screen as plain RGB, row after row.
pub struct Rgb {
    pub w: i32,
    pub h: i32,
    pub pixels: Vec<u8>,
}

/// Apple's headers no longer name it, so it is looked up: where a later macOS
/// has none, the view says so and tabit still starts.
fn display_image(d: u32) -> Option<Held> {
    type Make = unsafe extern "C" fn(u32) -> Ref;
    unsafe {
        let f = libc::dlsym(libc::RTLD_DEFAULT, c"CGDisplayCreateImage".as_ptr());
        if f.is_null() {
            return None;
        }
        Held::of(std::mem::transmute::<*mut c_void, Make>(f)(d))
    }
}

/// Turn a sleeping screen on, as a key would.
fn wake(d: u32) {
    unsafe {
        if CGDisplayIsAsleep(d) == 0 {
            return;
        }
        if let Some(name) = Held::of(CFStringCreateWithCString(ptr::null(), c"tabit desktop view".as_ptr(), UTF8)) {
            let mut id = 0;
            IOPMAssertionDeclareUserActivity(name.0, 0, &mut id);
        }
    }
    std::thread::sleep(Duration::from_millis(700));
}

/// The size of the picture of a `w` x `h` screen.
fn picture_size(w: usize, h: usize) -> (usize, usize) {
    if w <= MAX_W { (w, h) } else { (MAX_W, ((h * MAX_W + w / 2) / w).max(1)) }
}

pub fn grab() -> Result<Rgb, String> {
    unsafe {
        let d = CGMainDisplayID();
        wake(d);
        let im = display_image(d).ok_or(NO_PICTURE)?;
        let (sw, sh) = (CGImageGetWidth(im.0), CGImageGetHeight(im.0));
        if sw == 0 || sh == 0 {
            return Err(NO_PICTURE.into());
        }
        let (w, h) = picture_size(sw, sh);
        let mut four = vec![0u8; w * h * 4];
        let space = Held::of(CGColorSpaceCreateWithName(kCGColorSpaceSRGB)).ok_or(NO_PICTURE)?;
        // 5: R G B and one byte not used
        let c = Held::of(CGBitmapContextCreate(four.as_mut_ptr().cast(), w, h, 8, w * 4, space.0, 5)).ok_or(NO_PICTURE)?;
        CGContextDrawImage(c.0, Area { x: 0.0, y: 0.0, w: w as f64, h: h as f64 }, im.0);
        drop(c);
        let mut pixels = Vec::with_capacity(w * h * 3);
        for p in four.chunks_exact(4) {
            pixels.extend_from_slice(&p[..3]);
        }
        Ok(Rgb { w: w as i32, h: h as i32, pixels })
    }
}

// ---- The input method. macOS wants these on the first thread ----

unsafe fn is_layout(s: Ref) -> bool {
    let kind = TISGetInputSourceProperty(s, kTISPropertyInputSourceType);
    !kind.is_null() && CFEqual(kind, kTISTypeKeyboardLayout) != 0
}

/// The input method in use; a plain keyboard layout is named "xkb:…", as on Linux.
unsafe fn source_name() -> String {
    let Some(s) = Held::of(TISCopyCurrentKeyboardInputSource()) else { return String::new() };
    let id = TISGetInputSourceProperty(s.0, kTISPropertyInputSourceID);
    let mut buf = [0u8; 256];
    if id.is_null() || CFStringGetCString(id, buf.as_mut_ptr().cast(), buf.len() as isize, UTF8) == 0 {
        return String::new();
    }
    let name = String::from_utf8_lossy(buf.split(|b| *b == 0).next().unwrap_or_default()).into_owned();
    if is_layout(s.0) { format!("xkb:{name}") } else { name }
}

/// Choose the next input source of the ones the owner has on.
unsafe fn next_source() {
    let (Some(now), Some(all)) = (Held::of(TISCopyCurrentKeyboardInputSource()), Held::of(TISCreateInputSourceList(ptr::null(), 0))) else { return };
    let id = |s: Ref| TISGetInputSourceProperty(s, kTISPropertyInputSourceID);
    let list: Vec<Ref> = (0..CFArrayGetCount(all.0))
        .map(|i| CFArrayGetValueAtIndex(all.0, i))
        .filter(|s| {
            let (kind, can) = (TISGetInputSourceProperty(*s, kTISPropertyInputSourceCategory), TISGetInputSourceProperty(*s, kTISPropertyInputSourceIsSelectCapable));
            !kind.is_null() && CFEqual(kind, kTISCategoryKeyboardInputSource) != 0 && !can.is_null() && CFBooleanGetValue(can) != 0 && !id(*s).is_null()
        })
        .collect();
    let at = list.iter().position(|s| CFEqual(id(*s), id(now.0)) != 0).map_or(0, |i| i + 1);
    if let Some(s) = list.get(at % list.len().max(1)) {
        TISSelectInputSource(*s);
    }
}

/// Put a plain layout in the place of an input method. Gives back the method.
unsafe fn plain_layout() -> Option<Held> {
    let now = Held::of(TISCopyCurrentKeyboardInputSource())?;
    if is_layout(now.0) {
        return None;
    }
    let plain = Held::of(TISCopyCurrentASCIICapableKeyboardLayoutInputSource())?;
    (TISSelectInputSource(plain.0) == 0).then_some(now)
}

/// Run `f` on GTK's thread and wait for it: macOS wants the input methods to
/// be used on the first one. Never call it from there.
fn on_first_thread<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, Failed> {
    let (tell, hear) = std::sync::mpsc::channel();
    tabit_vte::events::idle_add(move || {
        let _ = tell.send(f());
    });
    hear.recv().map_err(|_| (503, NO_INPUT.to_string()))
}

/// The picture's size and the input method in use.
pub fn info() -> (i32, i32, String) {
    let (w, h) = display_image(unsafe { CGMainDisplayID() }).map_or((0, 0), |im| unsafe { picture_size(CGImageGetWidth(im.0), CGImageGetHeight(im.0)) });
    (w as i32, h as i32, on_first_thread(|| unsafe { source_name() }).unwrap_or_default())
}

// ---- Mouse and keys ----

const SHIFT: u64 = 0x2_0000;
const CONTROL: u64 = 0x4_0000;
const OPTION: u64 = 0x8_0000;
const COMMAND: u64 = 0x10_0000;
/// What a real arrow key also carries (keypad and fn).
const ARROW: u64 = 0xa0_0000;

/// The key of an ASCII character on a US keyboard, and whether it needs Shift.
fn us_key(c: char) -> Option<(u16, bool)> {
    const LETTERS: [u16; 26] = [0, 11, 8, 2, 14, 3, 5, 4, 34, 38, 40, 37, 46, 45, 31, 35, 12, 15, 1, 17, 32, 9, 13, 7, 16, 6];
    const DIGITS: [u16; 10] = [29, 18, 19, 20, 21, 23, 22, 26, 28, 25];
    const MARKS: [(char, char, u16); 11] =
        [('-', '_', 27), ('=', '+', 24), ('[', '{', 33), (']', '}', 30), ('\\', '|', 42), (';', ':', 41), ('\'', '"', 39), (',', '<', 43), ('.', '>', 47), ('/', '?', 44), ('`', '~', 50)];
    match c {
        'a'..='z' => Some((LETTERS[c as usize - 'a' as usize], false)),
        'A'..='Z' => Some((LETTERS[c as usize - 'A' as usize], true)),
        '0'..='9' => Some((DIGITS[c as usize - '0' as usize], false)),
        ' ' => Some((49, false)),
        _ => match ")!@#$%^&*(".find(c) {
            Some(i) => Some((DIGITS[i], true)),
            None => MARKS.iter().find(|m| m.0 == c || m.1 == c).map(|m| (m.2, m.1 == c)),
        },
    }
}

/// The key of a keysym the page can send, and the flags the key has itself.
fn named_key(sym: u32) -> Option<(u16, u64)> {
    Some(match sym {
        0xff0d => (36, 0),
        0xff09 => (48, 0),
        0xff1b => (53, 0),
        0xff08 => (51, 0),
        0xffff => (117, 0),
        0xff52 => (126, ARROW),
        0xff54 => (125, ARROW),
        0xff51 => (123, ARROW),
        0xff53 => (124, ARROW),
        0xff50 => (115, 0),
        0xff57 => (119, 0),
        0xff55 => (116, 0),
        0xff56 => (121, 0),
        _ => {
            let (key, shift) = us_key(char::from_u32(sym)?)?;
            (key, if shift { SHIFT } else { 0 })
        }
    })
}

fn mod_flags(mods: &[u32]) -> u64 {
    [(XK_SHIFT_L, SHIFT), (XK_CONTROL_L, CONTROL), (XK_ALT_L, OPTION), (XK_SUPER_L, COMMAND)].iter().filter(|(m, _)| mods.contains(m)).fold(0, |all, (_, f)| all | f)
}

fn post(e: Option<Held>) -> Result<(), Failed> {
    let e = e.ok_or((503, NO_INPUT.to_string()))?;
    unsafe { CGEventPost(0, e.0) };
    Ok(())
}

/// Keys the owner holds down on the Mac itself do not mix in.
fn source() -> Option<Held> {
    Held::of(unsafe { CGEventSourceCreate(-1) })
}

fn press(key: u16, flags: u64, text: &str) -> Result<(), Failed> {
    let src = source();
    let units: Vec<u16> = text.encode_utf16().collect();
    for down in [true, false] {
        let e = Held::of(unsafe { CGEventCreateKeyboardEvent(src.as_ref().map_or(ptr::null(), |s| s.0), key, down) });
        if let Some(e) = &e {
            unsafe {
                CGEventSetFlags(e.0, flags);
                if !units.is_empty() {
                    CGEventKeyboardSetUnicodeString(e.0, units.len(), units.as_ptr());
                }
            }
        }
        post(e)?;
    }
    std::thread::sleep(KEY_PAUSE);
    Ok(())
}

/// A fraction of the screen (0..1) to a place inside it.
fn frac_to_px(f: f64, size: i32) -> i32 {
    ((f.clamp(0.0, 1.0) * f64::from(size)).floor() as i32).clamp(0, (size - 1).max(0))
}

/// The point of the main screen at a fraction of it.
fn point(fx: f64, fy: f64) -> Point {
    let b = unsafe { CGDisplayBounds(CGMainDisplayID()) };
    Point { x: b.x + f64::from(frac_to_px(fx, b.w as i32)), y: b.y + f64::from(frac_to_px(fy, b.h as i32)) }
}

fn mouse(kind: u32, at: Point, button: u32, clicks: i64) -> Result<(), Failed> {
    let src = source();
    let e = Held::of(unsafe { CGEventCreateMouseEvent(src.as_ref().map_or(ptr::null(), |s| s.0), kind, at, button) });
    if let Some(e) = &e {
        unsafe {
            CGEventSetFlags(e.0, 0);
            CGEventSetIntegerValueField(e.0, 1, clicks);
        }
    }
    post(e)
}

// ---- The Dock ----

fn cf_text(s: &std::ffi::CStr) -> Option<Held> {
    Held::of(unsafe { CFStringCreateWithCString(ptr::null(), s.as_ptr(), UTF8) })
}

/// What a part of a program's window says about itself.
fn ax(e: Ref, name: &std::ffi::CStr) -> Option<Held> {
    let mut v = ptr::null();
    unsafe { AXUIElementCopyAttributeValue(e, cf_text(name)?.0, &mut v) };
    Held::of(v)
}

fn is(v: Option<Held>, text: &std::ffi::CStr) -> bool {
    matches!((v, cf_text(text)), (Some(v), Some(t)) if unsafe { CFEqual(v.0, t.0) } != 0)
}

fn ax_area(e: Ref) -> Option<Area> {
    // a CGSize is two numbers too
    let (mut at, mut size) = (Point { x: 0.0, y: 0.0 }, Point { x: 0.0, y: 0.0 });
    let (p, s) = (ax(e, c"AXPosition")?, ax(e, c"AXSize")?);
    let ok = unsafe { AXValueGetValue(p.0, 1, (&mut at as *mut Point).cast()) != 0 && AXValueGetValue(s.0, 2, (&mut size as *mut Point).cast()) != 0 };
    ok.then_some(Area { x: at.x, y: at.y, w: size.x, h: size.y })
}

/// Which of the icons is nearest to a place beside them.
fn nearest(icons: &[Area], at: Point) -> Option<usize> {
    let away = |a: &Area| {
        let out = |v: f64, from: f64, long: f64| (from - v).max(v - from - long).max(0.0);
        out(at.x, a.x, a.w) + out(at.y, a.y, a.h)
    };
    (0..icons.len()).min_by(|a, b| away(&icons[*a]).total_cmp(&away(&icons[*b])))
}

enum Dock {
    /// The icon there, or the nearest one.
    Icon(Held),
    /// The line between two parts of the Dock.
    Line,
    /// Not the Dock, or one of its menus.
    No,
    /// macOS does not let us ask.
    Barred,
}

fn dock_at(at: Point) -> Dock {
    unsafe {
        let Some(all) = Held::of(AXUIElementCreateSystemWide()) else { return Dock::No };
        AXUIElementSetMessagingTimeout(all.0, 1.0);
        let mut e = ptr::null();
        match AXUIElementCopyElementAtPosition(all.0, at.x as f32, at.y as f32, &mut e) {
            0 => {}
            API_DISABLED => return Dock::Barred,
            _ => return Dock::No,
        }
        let Some(e) = Held::of(e) else { return Dock::No };
        let (mut pid, mut path) = (0, [0u8; 1024]);
        if AXUIElementGetPid(e.0, &mut pid) != 0 {
            return Dock::No;
        }
        let n = libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32);
        if !path[..usize::try_from(n).unwrap_or(0)].ends_with(b"/Dock.app/Contents/MacOS/Dock") {
            return Dock::No;
        }
        let icon = if is(ax(e.0, c"AXRole"), c"AXDockItem") {
            e
        } else if is(ax(e.0, c"AXRole"), c"AXList") {
            // between two icons
            let Some(all) = ax(e.0, c"AXChildren") else { return Dock::No };
            let of: Vec<(Ref, Area)> = (0..CFArrayGetCount(all.0))
                .map(|i| CFArrayGetValueAtIndex(all.0, i))
                .filter(|c| is(ax(*c, c"AXRole"), c"AXDockItem") && !is(ax(*c, c"AXSubrole"), LINE))
                .filter_map(|c| Some((c, ax_area(c)?)))
                .collect();
            let areas: Vec<Area> = of.iter().map(|x| x.1).collect();
            let Some(icon) = nearest(&areas, at).and_then(|n| Held::of(CFRetain(of[n].0))) else { return Dock::No };
            icon
        } else {
            return Dock::No;
        };
        if is(ax(icon.0, c"AXSubrole"), LINE) {
            return Dock::Line;
        }
        Dock::Icon(icon)
    }
}

const API_DISABLED: i32 = -25211;
const LINE: &std::ffi::CStr = c"AXSeparatorDockItem";

/// The Dock at a place; also in the strip between it and the screen's edge,
/// where macOS counts a click as one on the Dock.
fn dock(at: Point) -> Dock {
    const STRIP: f64 = 10.0;
    let found = dock_at(at);
    if !matches!(found, Dock::No) {
        return found;
    }
    let s = unsafe { CGDisplayBounds(CGMainDisplayID()) };
    let (left, right, low) = (at.x - s.x, s.x + s.w - at.x, s.y + s.h - at.y);
    let inner = if low < STRIP {
        Point { x: at.x, y: at.y - STRIP }
    } else if left < STRIP {
        Point { x: at.x + STRIP, y: at.y }
    } else if right < STRIP {
        Point { x: at.x - STRIP, y: at.y }
    } else {
        return found;
    };
    dock_at(inner)
}

/// Click at a place. Says how: "dock", "mouse", or "no-dock" (with the mouse,
/// as macOS does not let us look for the Dock's icons).
///
/// An icon of the Dock is opened, or its menu, with the pointer left where it
/// is: when the pointer comes, the Dock makes its icons bigger and moves
/// them, and another one is there by the time of the click.
///
/// `presses` 1 with `double` is the second half of a double click.
pub fn tap(fx: f64, fy: f64, button: u32, presses: u32, double: bool) -> Result<String, Failed> {
    let _one = HANDS.lock().unwrap_or_else(|e| e.into_inner());
    let at = point(fx, fy);
    let via = match dock(at) {
        // the first half opened it
        Dock::Icon(_) if double && presses == 1 => return Ok("dock".into()),
        Dock::Icon(icon) => {
            let what = cf_text(if button == 3 { c"AXShowMenu" } else { c"AXPress" }).ok_or((503, "macOS did not take the input".to_string()))?;
            // an open menu keeps the Dock from answering: it did take it
            const NO_ANSWER: i32 = -25204;
            return match unsafe { AXUIElementPerformAction(icon.0, what.0) } {
                0 | NO_ANSWER => Ok("dock".into()),
                // never the mouse now: it would open another one
                n => Err((503, format!("the Dock did not take the click ({n})"))),
            };
        }
        Dock::Line if button != 3 => return Ok("dock".into()),
        Dock::Line | Dock::No => "mouse",
        Dock::Barred => "no-dock",
    };
    let (down, up, b) = if button == 3 { (3, 4, 1) } else { (1, 2, 0) };
    mouse(5, at, 0, 0)?;
    std::thread::sleep(Duration::from_millis(20));
    let last = if double { 2 } else { 1 };
    for n in (last + 1 - i64::from(presses).min(last))..=last {
        mouse(down, at, b, n)?;
        std::thread::sleep(Duration::from_millis(15));
        mouse(up, at, b, n)?;
    }
    Ok(via.into())
}

/// The characters that belong together, so that an emoji of many parts goes
/// in at once.
fn clusters(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let flag = |c: char| ('\u{1f1e6}'..='\u{1f1ff}').contains(&c);
    for c in text.chars() {
        let joins = matches!(c, '\u{200d}' | '\u{fe0e}' | '\u{fe0f}' | '\u{20e3}' | '\u{300}'..='\u{36f}' | '\u{1f3fb}'..='\u{1f3ff}' | '\u{e0020}'..='\u{e007f}');
        match out.last_mut() {
            Some(s) if joins || s.ends_with('\u{200d}') || (flag(c) && s.chars().count() == 1 && s.chars().all(flag)) => s.push(c),
            _ => out.push(c.to_string()),
        }
    }
    out
}

/// Type `text`. Gives back the characters that no key makes.
fn type_text(text: &str) -> Result<String, Failed> {
    let _one = HANDS.lock().unwrap_or_else(|e| e.into_inner());
    let old = on_first_thread(|| unsafe { plain_layout() })?;
    if old.is_some() {
        std::thread::sleep(IME_PAUSE);
    }
    let mut missed = String::new();
    let mut typed = Ok(());
    for s in clusters(text) {
        let c = s.chars().next().unwrap_or('\0');
        typed = match c {
            '\n' => press(36, 0, ""),
            '\t' => press(48, 0, ""),
            _ if c.is_control() => {
                missed.push(c);
                Ok(())
            }
            _ => {
                let (key, shift) = us_key(c).unwrap_or((0, false));
                press(key, if shift { SHIFT } else { 0 }, &s)
            }
        };
        if typed.is_err() {
            break;
        }
    }
    if let Some(old) = old {
        // the apps must have read the last key first
        std::thread::sleep(IME_PAUSE);
        on_first_thread(move || unsafe { old.select() })?;
    }
    typed.map(|()| missed)
}

/// One input at a time.
static HANDS: Mutex<()> = Mutex::new(());

/// Turn the wheel `dy` steps at a place; less than 0 is up.
fn scroll(fx: f64, fy: f64, dy: i32) -> Result<(), Failed> {
    let _one = HANDS.lock().unwrap_or_else(|e| e.into_inner());
    let at = point(fx, fy);
    mouse(5, at, 0, 0)?;
    std::thread::sleep(Duration::from_millis(20));
    let src = source();
    for _ in 0..dy.unsigned_abs().min(10) {
        // one step is three lines; for macOS, up is more than 0
        let e = Held::of(unsafe { CGEventCreateScrollWheelEvent2(src.as_ref().map_or(ptr::null(), |s| s.0), 1, 1, -3 * dy.signum(), 0, 0) });
        if let Some(e) = &e {
            unsafe { CGEventSetLocation(e.0, at) };
        }
        post(e)?;
        std::thread::sleep(KEY_PAUSE);
    }
    Ok(())
}

/// Press a key with the modifiers held.
fn key(keysym: u32, mods: &[u32]) -> Result<(), Failed> {
    let _one = HANDS.lock().unwrap_or_else(|e| e.into_inner());
    let (key, own) = named_key(keysym).ok_or((400, "unknown key".to_string()))?;
    press(key, own | mod_flags(mods), "")
}

/// Go to the next input method.
fn next_ime() -> Result<(), Failed> {
    let _one = HANDS.lock().unwrap_or_else(|e| e.into_inner());
    on_first_thread(|| unsafe { next_source() })?;
    std::thread::sleep(IME_PAUSE);
    Ok(())
}

/// Send one input. Ok: the characters that no key makes; of a tap, which way
/// it went.
pub fn send(input: &DeskInput) -> Result<String, Failed> {
    match input {
        DeskInput::Tap { x, y, button, count } => tap(*x, *y, *button, *count, *count > 1),
        DeskInput::Scroll { x, y, dy } => scroll(*x, *y, *dy).map(|()| String::new()),
        DeskInput::Type { text, .. } => type_text(text),
        DeskInput::Key { .. } if is_ime_switch(input) => next_ime().map(|()| String::new()),
        DeskInput::Key { keysym, mods } => key(*keysym, mods).map(|()| String::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn characters_find_their_key() {
        assert_eq!([us_key('a'), us_key('Z'), us_key('1'), us_key('!'), us_key('?'), us_key(' ')], [Some((0, false)), Some((6, true)), Some((18, false)), Some((18, true)), Some((44, true)), Some((49, false))]);
        assert!((' '..='~').all(|c| us_key(c).is_some()));
        assert_eq!(us_key('測'), None);
    }

    #[test]
    fn every_key_of_the_page_is_known() {
        // enter tab esc backspace delete, the arrows, home end pgup pgdn, space, c
        for sym in [0xff0d, 0xff09, 0xff1b, 0xff08, 0xffff, 0xff52, 0xff54, 0xff51, 0xff53, 0xff50, 0xff57, 0xff55, 0xff56, 0x20, 0x63] {
            assert!(named_key(sym).is_some(), "{sym:#x}");
        }
        assert_eq!(mod_flags(&[XK_SUPER_L, XK_SHIFT_L]), COMMAND | SHIFT);
    }

    #[test]
    fn an_emoji_of_many_parts_stays_whole() {
        assert_eq!(clusters("a測👨‍👩‍👧❤️👍🏽🇹🇼🇯🇵"), ["a", "測", "👨‍👩‍👧", "❤️", "👍🏽", "🇹🇼", "🇯🇵"]);
    }

    #[test]
    fn a_tap_beside_the_icons_finds_the_nearest() {
        let icon = |x: f64| Area { x, y: 700.0, w: 50.0, h: 50.0 };
        let all = [icon(100.0), icon(160.0), icon(220.0)];
        let at = |x: f64, y: f64| nearest(&all, Point { x, y });
        assert_eq!([at(153.0, 720.0), at(158.0, 720.0), at(90.0, 760.0), at(400.0, 720.0), at(180.0, 720.0)], [Some(0), Some(1), Some(0), Some(2), Some(1)]);
        assert_eq!(nearest(&[], Point { x: 0.0, y: 0.0 }), None);
    }

    #[test]
    fn a_retina_picture_is_made_smaller() {
        assert_eq!(picture_size(2560, 1664), (1920, 1248));
        assert_eq!(picture_size(1280, 832), (1280, 832));
    }
}
