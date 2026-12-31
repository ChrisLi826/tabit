//! Direct C-FFI GTK3 + VTE 2.91 wrapper and console output layout engine.
//!
//! Uses direct C library symbols (`libgtk-3` + `libvte-2.91`) instead of the
//! archived `gtk3-rs` crate, plus runtime `dlsym` lookup for VTE >= 0.72's
//! `vte_terminal_get_text_range_format` so one Ubuntu 22.04 binary runs cleanly
//! on both Ubuntu 22.04 (VTE 0.68) and 24.04 (VTE 0.76+).

pub mod events;
pub mod gtk;
#[cfg(target_os = "macos")]
mod mac_dialogs;
pub mod optional;
pub mod tap;

use libc::{c_char, c_double, c_int, c_long, c_uint, c_void};
use std::cell::Cell;
use std::ffi::{CStr, CString};
use std::ptr;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

pub const PLAIN_SCROLLBACK_LINES: c_long = 10000;
pub const TMUX_SCROLLBACK_LINES: c_long = 1000;
pub const DEFAULT_LINE_SPACING: f64 = 1.20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TermSize {
    pub cols: c_long,
    pub rows: c_long,
}

/// Clamp `term_line_spacing` to `[1.0, 2.0]` matching `tabit.py`.
pub fn clamp_line_spacing(val: f64) -> f64 {
    if val.is_nan() {
        DEFAULT_LINE_SPACING
    } else {
        val.clamp(1.0, 2.0)
    }
}

/// Compute VTE grid `(cols, rows)` from widget allocation and cell metrics.
/// The 2 px are VTE's own padding (1 px a side); `VteTerminal::grid_in`
/// takes off what the theme adds.
pub fn compute_grid_size(
    alloc_w: i32,
    alloc_h: i32,
    char_w: c_long,
    char_h: c_long,
) -> Option<TermSize> {
    if alloc_w <= 10 || alloc_h <= 10 || char_w <= 0 || char_h <= 0 {
        return None;
    }
    let cols = ((alloc_w - 2) as c_long / char_w).max(2);
    let rows = ((alloc_h - 2) as c_long / char_h).max(1);
    Some(TermSize { cols, rows })
}

/// Return scrollback limit (`1000` when backed by tmux, `10000` for plain/serial).
pub fn scrollback_lines_for_argv(argv: &[&str]) -> c_long {
    if argv.first().copied() == Some("tmux") {
        return TMUX_SCROLLBACK_LINES;
    }
    if argv.len() >= 3 && matches!(argv[0], "/bin/sh" | "sh") && argv[1] == "-c" {
        let cmd = argv[2].trim_start();
        if cmd.starts_with("tmux ") || cmd.starts_with("exec tmux ") {
            return TMUX_SCROLLBACK_LINES;
        }
    }
    PLAIN_SCROLLBACK_LINES
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct GdkRgba {
    pub red: c_double,
    pub green: c_double,
    pub blue: c_double,
    pub alpha: c_double,
}

#[allow(non_camel_case_types)]
type GetTextRangeFormatFn = unsafe extern "C" fn(
    terminal: *mut c_void,
    format: c_int,
    start_row: c_long,
    start_col: c_long,
    end_row: c_long,
    end_col: c_long,
    length: *mut usize,
) -> *mut c_char;

extern "C" {
    fn gtk_init_check(argc: *mut c_int, argv: *mut *mut *mut c_char) -> c_int;
    fn gtk_events_pending() -> c_int;
    fn gtk_main_iteration_do(blocking: c_int) -> c_int;
    pub fn gtk_window_new(kind: c_int) -> *mut c_void;
    pub fn gtk_window_set_default_size(window: *mut c_void, width: c_int, height: c_int);
    pub fn gtk_container_add(container: *mut c_void, widget: *mut c_void);
    pub fn gtk_widget_realize(widget: *mut c_void);
    fn gtk_widget_set_size_request(widget: *mut c_void, width: c_int, height: c_int);
    fn gtk_widget_set_hexpand(widget: *mut c_void, expand: c_int);
    fn gtk_widget_set_vexpand(widget: *mut c_void, expand: c_int);
    fn gtk_widget_destroy(widget: *mut c_void);

    fn g_object_ref_sink(object: *mut c_void) -> *mut c_void;
    fn g_object_unref(object: *mut c_void);
    fn g_free(mem: *mut c_void);
    fn g_signal_emit_by_name(instance: *mut c_void, detailed_signal: *const c_char, ...);

    fn gdk_rgba_parse(rgba: *mut GdkRgba, spec: *const c_char) -> c_int;

    fn pango_font_description_from_string(str: *const c_char) -> *mut c_void;
    fn pango_font_description_free(desc: *mut c_void);

    fn vte_terminal_new() -> *mut c_void;
    fn vte_terminal_set_scrollback_lines(terminal: *mut c_void, lines: c_long);
    fn vte_terminal_set_allow_hyperlink(terminal: *mut c_void, allow: c_int);
    fn vte_terminal_set_rewrap_on_resize(terminal: *mut c_void, rewrap: c_int);
    fn vte_terminal_set_cell_height_scale(terminal: *mut c_void, scale: c_double);
    fn vte_terminal_set_font(terminal: *mut c_void, font_desc: *const c_void);
    fn vte_terminal_set_colors(
        terminal: *mut c_void,
        fg: *const GdkRgba,
        bg: *const GdkRgba,
        palette: *const GdkRgba,
        palette_size: usize,
    );
    fn vte_terminal_set_size(terminal: *mut c_void, columns: c_long, rows: c_long);
    fn vte_terminal_get_column_count(terminal: *mut c_void) -> c_long;
    fn vte_terminal_get_row_count(terminal: *mut c_void) -> c_long;
    fn vte_terminal_get_char_width(terminal: *mut c_void) -> c_long;
    fn vte_terminal_get_char_height(terminal: *mut c_void) -> c_long;
    fn vte_terminal_feed(terminal: *mut c_void, data: *const c_char, length: isize);
    fn vte_terminal_feed_child(terminal: *mut c_void, text: *const c_char, length: isize);
    fn vte_terminal_paste_text(terminal: *mut c_void, text: *const c_char);
    fn vte_terminal_get_text_range(
        terminal: *mut c_void,
        start_row: c_long,
        start_col: c_long,
        end_row: c_long,
        end_col: c_long,
        is_selected: *const c_void,
        user_data: *const c_void,
        attributes: *mut c_void,
    ) -> *mut c_char;
    fn vte_terminal_get_text(
        terminal: *mut c_void,
        is_selected: *const c_void,
        user_data: *const c_void,
        attributes: *mut c_void,
    ) -> *mut c_char;
    fn vte_terminal_spawn_async(
        terminal: *mut c_void,
        pty_flags: c_int,
        working_directory: *const c_char,
        argv: *const *const c_char,
        envv: *const *const c_char,
        spawn_flags: c_int,
        child_setup: *const c_void,
        child_setup_data: *mut c_void,
        child_setup_destroy: *const c_void,
        timeout: c_int,
        cancellable: *mut c_void,
        callback: Option<extern "C" fn(*mut c_void, c_int, *mut GErrorRaw, *mut c_void)>,
        user_data: *mut c_void,
    );
    fn vte_terminal_copy_clipboard_format(terminal: *mut c_void, format: c_int);
    fn vte_terminal_paste_clipboard(terminal: *mut c_void);
    fn vte_terminal_get_has_selection(terminal: *mut c_void) -> c_int;
    fn vte_terminal_get_cursor_position(terminal: *mut c_void, col: *mut c_long, row: *mut c_long);
    fn vte_terminal_get_window_title(terminal: *mut c_void) -> *const c_char;
    fn vte_terminal_set_font_scale(terminal: *mut c_void, scale: c_double);
    fn vte_terminal_get_font_scale(terminal: *mut c_void) -> c_double;
    fn vte_terminal_reset(terminal: *mut c_void, clear_tabstops: c_int, clear_history: c_int);
    fn vte_terminal_set_mouse_autohide(terminal: *mut c_void, setting: c_int);
    fn vte_regex_new_for_search(
        pattern: *const c_char,
        pattern_length: isize,
        flags: c_uint,
        error: *mut *mut GErrorRaw,
    ) -> *mut c_void;
    fn vte_regex_new_for_match(
        pattern: *const c_char,
        pattern_length: isize,
        flags: c_uint,
        error: *mut *mut GErrorRaw,
    ) -> *mut c_void;
    fn vte_regex_unref(regex: *mut c_void) -> *mut c_void;
    fn vte_terminal_search_set_regex(terminal: *mut c_void, regex: *mut c_void, flags: c_uint);
    fn vte_terminal_search_set_wrap_around(terminal: *mut c_void, wrap_around: c_int);
    fn vte_terminal_search_find_previous(terminal: *mut c_void) -> c_int;
    fn vte_terminal_search_find_next(terminal: *mut c_void) -> c_int;
    fn vte_terminal_match_add_regex(terminal: *mut c_void, regex: *mut c_void, flags: c_uint) -> c_int;
    fn vte_terminal_match_set_cursor_name(terminal: *mut c_void, tag: c_int, cursor_name: *const c_char);
    fn vte_terminal_match_check_event(terminal: *mut c_void, event: *mut c_void, tag: *mut c_int) -> *mut c_char;
    fn vte_terminal_hyperlink_check_event(terminal: *mut c_void, event: *mut c_void) -> *mut c_char;
    fn vte_terminal_select_all(terminal: *mut c_void);
    fn gtk_adjustment_get_value(adjustment: *mut c_void) -> c_double;
    fn gtk_scrollable_get_vadjustment(scrollable: *mut c_void) -> *mut c_void;
}

#[repr(C)]
struct GErrorRaw {
    _domain: u32,
    _code: c_int,
    message: *const c_char,
}

const PCRE2_CASELESS: c_uint = 0x0000_0008;
const PCRE2_MULTILINE: c_uint = 0x0000_0400;
const PCRE2_UTF: c_uint = 0x0008_0000;

/// Clickable URLs (Python `TERM_URL_PATTERN`). Deliberately narrow: brackets
/// and quotes end a URL, and the last character is never sentence
/// punctuation, so the hover underline ends where the URL does.
pub const TERM_URL_PATTERN: &str = concat!(
    r"(?:https?|ftp)://",
    r"(?:\[[^\]\s]+\])?",
    r#"[^\s'"<>()\[\]{}|\\^`]*"#,
    r#"[^\s'"<>()\[\]{}|\\^`.,;:!?]"#,
);

/// Absolute or `~` file paths with an optional `:line` (Python
/// `TERM_PATH_PATTERN`). Not inside a word or a URL; a colon only counts as
/// "inside" after an ASCII word character, so `文件:/home/x` still matches.
pub const TERM_PATH_PATTERN: &str = concat!(
    r"(?<![\w/~.-])(?<![A-Za-z0-9_.~-]:)",
    r"~?/",
    r"(?:[A-Za-z0-9._+@~-]+/)*",
    r"[A-Za-z0-9._+@~-]+",
    r"(?::\d+)?",
);

/// Compile a VTE match regex; None (error freed) when PCRE2 rejects it.
fn new_match_regex(pattern: &str) -> Option<*mut c_void> {
    let cs = gtk::cstr(pattern);
    let mut err: *mut GErrorRaw = ptr::null_mut();
    let rx = unsafe { vte_regex_new_for_match(cs.as_ptr(), -1, PCRE2_MULTILINE, &mut err) };
    if !err.is_null() {
        unsafe { gtk::g_error_free(err as *mut c_void) };
    }
    (!rx.is_null()).then_some(rx)
}

/// Whether VTE's PCRE2 accepts `pattern` as a match regex.
pub fn match_regex_compiles(pattern: &str) -> bool {
    match new_match_regex(pattern) {
        Some(rx) => {
            unsafe { vte_regex_unref(rx) };
            true
        }
        None => false,
    }
}

/// Copy a g_malloc'd C string into a `String` and free it.
fn take_gstring(raw: *mut c_char) -> Option<String> {
    if raw.is_null() {
        return None;
    }
    let s = unsafe { CStr::from_ptr(raw) }.to_string_lossy().into_owned();
    unsafe { g_free(raw as *mut c_void) };
    Some(s)
}

extern "C" fn spawn_async_trampoline<F: FnOnce(Result<i32, String>)>(
    _term: *mut c_void,
    pid: c_int,
    err: *mut GErrorRaw,
    data: *mut c_void,
) {
    if data.is_null() {
        return;
    }
    let cb = unsafe { Box::from_raw(data as *mut F) };
    crate::events::guarded("spawn-async", (), move || {
        if !err.is_null() {
            let msg = unsafe { gtk::ptr_to_string((*err).message) };
            cb(Err(msg));
        } else if pid < 0 {
            cb(Err("spawn failed (pid < 0)".to_string()));
        } else {
            cb(Ok(pid));
        }
    });
}

static GTK_READY: AtomicBool = AtomicBool::new(false);

pub fn is_gtk_ready() -> bool {
    GTK_READY.load(Ordering::Acquire)
}

/// Safe GTK initialization check (must run on main/UI thread when DISPLAY exists).
pub fn init_gtk() -> bool {
    if GTK_READY.load(Ordering::Acquire) {
        return true;
    }
    let ok = unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) != 0 };
    if ok {
        #[cfg(target_os = "macos")]
        mac_dialogs::solid_title_bars();
        GTK_READY.store(true, Ordering::Release);
    }
    ok
}

/// `init_gtk` for a test. On a Mac GTK makes every program an app with an icon
/// in the Dock. A test run in a tab shares the tab's group of processes, so its
/// icon stayed for as long as the tabs lived, and Force Quit on it ended every
/// AI tab with it (2026-12-29).
#[doc(hidden)]
pub fn init_gtk_for_test() -> bool {
    let ok = init_gtk();
    #[cfg(target_os = "macos")]
    if ok {
        #[link(name = "ApplicationServices", kind = "framework")]
        extern "C" {
            fn TransformProcessType(psn: *const [u32; 2], to: u32) -> i32;
        }
        const THIS_PROCESS: [u32; 2] = [0, 2];
        const NO_APP: u32 = 2;
        let e = unsafe { TransformProcessType(&THIS_PROCESS, NO_APP) };
        assert_eq!(e, 0, "the test would leave an icon in the Dock");
    }
    ok
}

pub fn pump_events() {
    unsafe {
        while gtk_events_pending() != 0 {
            gtk_main_iteration_do(0);
        }
    }
}

/// Pump GLib/GTK events briefly so VTE's asynchronous frame-coalesced feed
/// buffer flushes into the terminal screen grid.
pub fn settle_vte() {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(30);
    loop {
        pump_events();
        if std::time::Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

fn get_text_range_format_fn() -> Option<GetTextRangeFormatFn> {
    static SYM: OnceLock<Option<usize>> = OnceLock::new();
    let addr = *SYM.get_or_init(|| {
        let name = b"vte_terminal_get_text_range_format\0";
        let ptr = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr() as *const c_char) };
        if ptr.is_null() {
            None
        } else {
            Some(ptr as usize)
        }
    });
    addr.map(|a| unsafe { std::mem::transmute::<usize, GetTextRangeFormatFn>(a) })
}

/// Optional shared library handle (`dlopen`) for lazy WebKit2 / libnotify loading.
pub struct OptionalLib {
    handle: *mut c_void,
}

unsafe impl Send for OptionalLib {}
unsafe impl Sync for OptionalLib {}

impl OptionalLib {
    pub fn open_first(candidates: &[&str]) -> Option<Self> {
        for name in candidates {
            let Ok(cname) = CString::new(*name) else {
                continue;
            };
            let handle = unsafe { libc::dlopen(cname.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
            if !handle.is_null() {
                return Some(Self { handle });
            }
        }
        None
    }

    pub fn symbol(&self, name: &str) -> Option<*mut c_void> {
        let cname = CString::new(name).ok()?;
        let ptr = unsafe { libc::dlsym(self.handle, cname.as_ptr()) };
        if ptr.is_null() {
            None
        } else {
            Some(ptr)
        }
    }
}

impl Drop for OptionalLib {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                libc::dlclose(self.handle);
            }
        }
    }
}

/// Owned `VteTerminal` widget wrapper with tabit's default layout & formatting settings.
pub struct VteTerminal {
    ptr: *mut c_void,
    /// Match tag of the file path regex, -1 until it is added.
    path_tag: Cell<c_int>,
}

impl VteTerminal {
    pub fn new() -> Self {
        let raw = unsafe { vte_terminal_new() };
        assert!(!raw.is_null(), "vte_terminal_new returned NULL");
        unsafe {
            g_object_ref_sink(raw);
            gtk_widget_set_hexpand(raw, 1);
            gtk_widget_set_vexpand(raw, 1);
            gtk_widget_set_size_request(raw, 1, 1);
            // VTE 0.68 only links to GtkSettings on "screen-changed", which
            // GTK sends when the widget first lands in a window. Its
            // finalize then disconnects from those settings without a NULL
            // check, so a terminal freed before it was ever shown logs
            // "g_signal_handlers_disconnect_matched: assertion failed".
            // Send the signal once now (old screen NULL): VTE links to the
            // default screen's settings, and the later real emission is a
            // no-op because the settings object is the same.
            let sig = CString::new("screen-changed").unwrap();
            g_signal_emit_by_name(raw, sig.as_ptr(), ptr::null_mut::<c_void>());
        }
        Self {
            ptr: raw,
            path_tag: Cell::new(-1),
        }
    }

    pub fn as_ptr(&self) -> *mut c_void {
        self.ptr
    }

    pub fn set_scrollback_lines(&self, lines: c_long) {
        unsafe { vte_terminal_set_scrollback_lines(self.ptr, lines) }
    }

    pub fn set_allow_hyperlink(&self, allow: bool) {
        unsafe { vte_terminal_set_allow_hyperlink(self.ptr, i32::from(allow)) }
    }

    pub fn set_rewrap_on_resize(&self, rewrap: bool) {
        unsafe { vte_terminal_set_rewrap_on_resize(self.ptr, i32::from(rewrap)) }
    }

    pub fn set_cell_height_scale(&self, scale: f64) {
        unsafe { vte_terminal_set_cell_height_scale(self.ptr, clamp_line_spacing(scale)) }
    }

    pub fn set_font(&self, family: &str, size: i32) {
        let spec = format!("{family} {size}");
        if let Ok(cstr) = CString::new(spec) {
            unsafe {
                let desc = pango_font_description_from_string(cstr.as_ptr());
                if !desc.is_null() {
                    vte_terminal_set_font(self.ptr, desc);
                    pango_font_description_free(desc);
                }
            }
        }
    }

    pub fn set_colors(&self, fg_hex: &str, bg_hex: &str, palette_hex: &[&str]) -> bool {
        let parse = |s: &str| -> Option<GdkRgba> {
            let cs = CString::new(s).ok()?;
            let mut c = GdkRgba::default();
            if unsafe { gdk_rgba_parse(&mut c, cs.as_ptr()) } != 0 {
                Some(c)
            } else {
                None
            }
        };
        let Some(fg) = parse(fg_hex) else {
            return false;
        };
        let Some(bg) = parse(bg_hex) else {
            return false;
        };
        let mut pal = Vec::with_capacity(palette_hex.len());
        for &h in palette_hex {
            let Some(c) = parse(h) else {
                return false;
            };
            pal.push(c);
        }
        unsafe {
            vte_terminal_set_colors(self.ptr, &fg, &bg, pal.as_ptr(), pal.len());
        }
        true
    }

    pub fn set_size(&self, cols: c_long, rows: c_long) {
        unsafe { vte_terminal_set_size(self.ptr, cols.max(2), rows.max(1)) }
        tap::pass_size(self);
    }

    /// The lines above the cursor's, as far back as they are kept, and the
    /// part of the cursor's own line before it.
    pub fn text_so_far(&self) -> (Vec<String>, String) {
        let (col, row) = self.cursor_position();
        // a row that is gone reads as an empty one
        let first = (row - self.row_count() - PLAIN_SCROLLBACK_LINES).max(0);
        let text = self.text_range(first, 0, row, col).unwrap_or_default();
        let (above, own) = text.rsplit_once('\n').unwrap_or(("", &text));
        let above = above.trim_start_matches('\n');
        let lines = if above.trim().is_empty() { Vec::new() } else { above.lines().map(|l| l.trim_end().to_string()).collect() };
        (lines, own.to_string())
    }

    pub fn column_count(&self) -> c_long {
        unsafe { vte_terminal_get_column_count(self.ptr) }
    }

    pub fn row_count(&self) -> c_long {
        unsafe { vte_terminal_get_row_count(self.ptr) }
    }

    pub fn char_width(&self) -> c_long {
        unsafe { vte_terminal_get_char_width(self.ptr) }
    }

    pub fn char_height(&self) -> c_long {
        unsafe { vte_terminal_get_char_height(self.ptr) }
    }

    /// The grid that fits a widget of this size, the theme's padding off.
    pub fn grid_in(&self, alloc_w: i32, alloc_h: i32) -> Option<TermSize> {
        let (px, py) = gtk::padding_of(self.ptr);
        compute_grid_size(alloc_w - (px - 2).max(0), alloc_h - (py - 2).max(0), self.char_width(), self.char_height())
    }

    /// Feed raw terminal output bytes (VT/ANSI/UTF-8) directly into VTE buffer.
    pub fn feed(&self, data: &[u8]) {
        unsafe {
            vte_terminal_feed(self.ptr, data.as_ptr() as *const c_char, data.len() as isize);
        }
    }

    /// A key press and release on this terminal, as from the keyboard
    /// (Python `_press_key`): VTE then sends what the program's mode
    /// asks for (ESC O A or ESC [ A). False when it has no window (not
    /// on screen).
    pub fn press_key(&self, keyval: u32) -> bool {
        // GdkEventKey up to `group` (GTK 3)
        #[repr(C)]
        struct EventKey {
            kind: c_int,
            window: *mut c_void,
            send_event: i8,
            time: u32,
            state: u32,
            keyval: u32,
            length: c_int,
            string: *mut c_char,
            hardware_keycode: u16,
            group: u8,
        }
        #[repr(C)]
        struct KeymapKey {
            keycode: u32,
            group: c_int,
            level: c_int,
        }
        extern "C" {
            fn gtk_widget_get_display(w: *mut c_void) -> *mut c_void;
            fn gtk_widget_get_mapped(w: *mut c_void) -> c_int;
            fn gtk_widget_event(w: *mut c_void, ev: *mut c_void) -> c_int;
            fn gdk_event_new(kind: c_int) -> *mut c_void;
            fn gdk_event_free(ev: *mut c_void);
            fn gdk_event_set_device(ev: *mut c_void, dev: *mut c_void);
            fn gdk_display_get_default_seat(d: *mut c_void) -> *mut c_void;
            fn gdk_seat_get_keyboard(s: *mut c_void) -> *mut c_void;
            fn gdk_keymap_get_for_display(d: *mut c_void) -> *mut c_void;
            fn gdk_keymap_get_entries_for_keyval(k: *mut c_void, kv: u32, keys: *mut *mut KeymapKey, n: *mut c_int) -> c_int;
            fn g_free(p: *mut c_void);
        }
        const GDK_KEY_PRESS: c_int = 8;
        const GDK_KEY_RELEASE: c_int = 9;
        unsafe {
            let win = gtk::gtk_widget_get_window(self.ptr);
            if win.is_null() || gtk_widget_get_mapped(self.ptr) == 0 {
                return false;
            }
            let disp = gtk_widget_get_display(self.ptr);
            let (mut keys, mut n): (*mut KeymapKey, c_int) = (std::ptr::null_mut(), 0);
            let found = gdk_keymap_get_entries_for_keyval(gdk_keymap_get_for_display(disp), keyval, &mut keys, &mut n) != 0 && n > 0 && !keys.is_null();
            let seat = gdk_display_get_default_seat(disp);
            for kind in [GDK_KEY_PRESS, GDK_KEY_RELEASE] {
                let ev = gdk_event_new(kind);
                let k = &mut *(ev as *mut EventKey);
                // the event owns a ref to its window: gdk_event_free drops it
                k.window = gtk::g_object_ref(win);
                k.send_event = 1;
                k.time = 0;
                k.state = 0;
                k.keyval = keyval;
                if found {
                    k.hardware_keycode = (*keys).keycode as u16;
                    k.group = (*keys).group as u8;
                }
                if !seat.is_null() {
                    gdk_event_set_device(ev, gdk_seat_get_keyboard(seat));
                }
                gtk_widget_event(self.ptr, ev);
                gdk_event_free(ev);
            }
            if !keys.is_null() {
                g_free(keys as *mut c_void);
            }
        }
        true
    }

    /// Send input bytes to the child PTY.
    pub fn feed_child(&self, data: &[u8]) {
        unsafe {
            vte_terminal_feed_child(self.ptr, data.as_ptr() as *const c_char, data.len() as isize);
        }
    }

    /// Paste UTF-8 text into the child PTY: VTE wraps it in bracketed-paste
    /// markers when the child requested them (matching Python `term.paste_text`).
    pub fn paste_text(&self, text: &str) {
        let cs = std::ffi::CString::new(text).unwrap_or_else(|_| {
            let clean: Vec<u8> = text.bytes().filter(|&b| b != 0).collect();
            std::ffi::CString::new(clean).unwrap()
        });
        unsafe {
            vte_terminal_paste_text(self.ptr, cs.as_ptr());
        }
    }

    /// Extract plain text from row/col range across both VTE 0.68 and >= 0.72.
    pub fn text_range(
        &self,
        start_row: c_long,
        start_col: c_long,
        end_row: c_long,
        end_col: c_long,
    ) -> Option<String> {
        let raw = if let Some(f) = get_text_range_format_fn() {
            let mut len = 0usize;
            // VTE_FORMAT_TEXT = 1
            unsafe { f(self.ptr, 1, start_row, start_col, end_row, end_col, &mut len) }
        } else {
            unsafe {
                vte_terminal_get_text_range(
                    self.ptr,
                    start_row,
                    start_col,
                    end_row,
                    end_col,
                    ptr::null(),
                    ptr::null(),
                    ptr::null_mut(),
                )
            }
        };
        if raw.is_null() {
            return None;
        }
        let s = unsafe { CStr::from_ptr(raw) }.to_string_lossy().into_owned();
        unsafe {
            g_free(raw as *mut c_void);
        }
        Some(s)
    }

    pub fn text_all(&self) -> Option<String> {
        let raw = unsafe {
            vte_terminal_get_text(self.ptr, ptr::null(), ptr::null(), ptr::null_mut())
        };
        if raw.is_null() {
            return None;
        }
        let s = unsafe { CStr::from_ptr(raw) }.to_string_lossy().into_owned();
        unsafe {
            g_free(raw as *mut c_void);
        }
        Some(s)
    }

    pub fn cursor_position(&self) -> (c_long, c_long) {
        let mut col = 0;
        let mut row = 0;
        unsafe { vte_terminal_get_cursor_position(self.ptr, &mut col, &mut row) };
        (col, row)
    }

    /// The OSC 0/2 window title the program set ("" when none). The
    /// string is VTE's own: copied, never freed.
    pub fn window_title(&self) -> String {
        Self::window_title_of(self.ptr)
    }

    /// `window_title` of the VteTerminal at `ptr`, for a signal handler
    /// that only holds the widget.
    #[allow(clippy::not_unsafe_ptr_arg_deref)] // a live VteTerminal from its own signal
    pub fn window_title_of(ptr: *mut c_void) -> String {
        if ptr.is_null() {
            return String::new();
        }
        let p = unsafe { vte_terminal_get_window_title(ptr) };
        if p.is_null() {
            return String::new();
        }
        unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
    }

    /// Read bottom `n_lines` ending near the cursor row for AI status detection.
    pub fn bottom_lines(&self, n_lines: usize) -> Vec<String> {
        let (_col, cur_row) = self.cursor_position();
        let rows = self.row_count().max(1);
        let cols = self.column_count().max(2);
        let end_row = cur_row.max(rows - 1);
        let start_row = (end_row + 1).saturating_sub(n_lines as c_long);
        let Some(txt) = self.text_range(start_row, 0, end_row, cols) else {
            return Vec::new();
        };
        let mut lines: Vec<String> = txt.lines().map(str::to_string).collect();
        while lines.last().is_some_and(|l| l.trim().is_empty()) {
            lines.pop();
        }
        if lines.len() > n_lines {
            lines.drain(0..(lines.len() - n_lines));
        }
        lines
    }

    pub fn vadjustment(&self) -> *mut c_void {
        unsafe { gtk_scrollable_get_vadjustment(self.ptr) }
    }

    pub fn set_mouse_autohide(&self, autohide: bool) {
        unsafe { vte_terminal_set_mouse_autohide(self.ptr, i32::from(autohide)) }
    }

    pub fn copy_clipboard(&self) {
        unsafe { vte_terminal_copy_clipboard_format(self.ptr, 1) }
    }

    pub fn paste_clipboard(&self) {
        unsafe { vte_terminal_paste_clipboard(self.ptr) }
    }

    pub fn has_selection(&self) -> bool {
        unsafe { vte_terminal_get_has_selection(self.ptr) != 0 }
    }

    pub fn set_font_scale(&self, scale: f64) {
        unsafe { vte_terminal_set_font_scale(self.ptr, scale) }
    }

    pub fn font_scale(&self) -> f64 {
        unsafe { vte_terminal_get_font_scale(self.ptr) }
    }

    pub fn reset(&self, clear_tabstops: bool, clear_history: bool) {
        unsafe {
            vte_terminal_reset(
                self.ptr,
                i32::from(clear_tabstops),
                i32::from(clear_history),
            )
        }
    }

    pub fn search_set_pattern(&self, pattern: &str, wrap_around: bool) -> bool {
        unsafe {
            vte_terminal_search_set_wrap_around(self.ptr, i32::from(wrap_around));
            if pattern.is_empty() {
                vte_terminal_search_set_regex(self.ptr, ptr::null_mut(), 0);
                return true;
            }
            let cs = gtk::cstr(pattern);
            let mut err: *mut GErrorRaw = ptr::null_mut();
            let rx = vte_regex_new_for_search(cs.as_ptr(), -1, PCRE2_CASELESS | PCRE2_MULTILINE, &mut err);
            if !err.is_null() {
                gtk::g_error_free(err as *mut c_void);
            }
            if rx.is_null() {
                return false;
            }
            vte_terminal_search_set_regex(self.ptr, rx, 0);
            vte_regex_unref(rx);
            true
        }
    }

    /// Search for plain text (Python `_build_term_search_bar.apply_regex`):
    /// the text is escaped, `whole_word` wraps it in `\b`, and the match
    /// ignores case unless `match_case`.
    pub fn search_set_text(&self, text: &str, match_case: bool, whole_word: bool) -> bool {
        let mut pat = String::with_capacity(text.len() * 2 + 4);
        for c in text.chars() {
            if "\\.^$|?*+()[]{}".contains(c) {
                pat.push('\\');
            }
            pat.push(c);
        }
        if whole_word {
            pat = format!("\\b{pat}\\b");
        }
        let mut flags = PCRE2_MULTILINE | PCRE2_UTF;
        if !match_case {
            flags |= PCRE2_CASELESS;
        }
        unsafe {
            vte_terminal_search_set_wrap_around(self.ptr, 1);
            let cs = gtk::cstr(&pat);
            let mut err: *mut GErrorRaw = ptr::null_mut();
            let rx = vte_regex_new_for_search(cs.as_ptr(), -1, flags, &mut err);
            if !err.is_null() {
                gtk::g_error_free(err as *mut c_void);
            }
            if rx.is_null() {
                return false;
            }
            vte_terminal_search_set_regex(self.ptr, rx, 0);
            vte_regex_unref(rx);
            true
        }
    }

    /// Stop painting search hits; the current selection stays.
    pub fn search_clear(&self) {
        unsafe { vte_terminal_search_set_regex(self.ptr, ptr::null_mut(), 0) };
    }

    pub fn search_find_previous(&self) -> bool {
        unsafe { vte_terminal_search_find_previous(self.ptr) != 0 }
    }

    pub fn search_find_next(&self) -> bool {
        unsafe { vte_terminal_search_find_next(self.ptr) != 0 }
    }

    /// Add the clickable URL and file path matchers (Python's
    /// `TERM_URL_PATTERN` / `TERM_PATH_PATTERN`), with a pointer cursor
    /// over a match. The path tag is kept for `match_check_event`.
    pub fn match_add_link_regexes(&self) {
        if let Some(tag) = self.add_match_regex(TERM_URL_PATTERN) {
            self.set_match_cursor(tag, "pointer");
        }
        if let Some(tag) = self.add_match_regex(TERM_PATH_PATTERN) {
            self.set_match_cursor(tag, "pointer");
            self.path_tag.set(tag);
        }
    }

    /// Compile `pattern` for VTE matching (PCRE2, multiline) and add it.
    /// The match tag, or None when VTE rejects the pattern.
    pub fn add_match_regex(&self, pattern: &str) -> Option<c_int> {
        let rx = new_match_regex(pattern)?;
        let tag = unsafe { vte_terminal_match_add_regex(self.ptr, rx, 0) };
        unsafe { vte_regex_unref(rx) };
        (tag >= 0).then_some(tag)
    }

    pub fn set_match_cursor(&self, tag: c_int, cursor_name: &str) {
        let cs = gtk::cstr(cursor_name);
        unsafe { vte_terminal_match_set_cursor_name(self.ptr, tag, cs.as_ptr()) }
    }

    /// Match tag of the file path regex, or -1.
    pub fn path_tag(&self) -> c_int {
        self.path_tag.get()
    }

    /// Text and tag of the regex match under a button event.
    #[allow(clippy::not_unsafe_ptr_arg_deref)] // NULL or the GdkEvent GTK passed to a handler
    pub fn match_check_event(&self, event: *mut c_void) -> Option<(String, c_int)> {
        if event.is_null() {
            return None;
        }
        let mut tag: c_int = -1;
        let raw = unsafe { vte_terminal_match_check_event(self.ptr, event, &mut tag) };
        take_gstring(raw).filter(|s| !s.is_empty()).map(|s| (s, tag))
    }

    /// Target of the OSC 8 hyperlink under a button event.
    #[allow(clippy::not_unsafe_ptr_arg_deref)] // NULL or the GdkEvent GTK passed to a handler
    pub fn hyperlink_check_event(&self, event: *mut c_void) -> Option<String> {
        if event.is_null() {
            return None;
        }
        let raw = unsafe { vte_terminal_hyperlink_check_event(self.ptr, event) };
        take_gstring(raw).filter(|s| !s.is_empty())
    }

    pub fn select_all(&self) {
        unsafe { vte_terminal_select_all(self.ptr) }
    }

    /// Everything on screen as one string (Python `_term_screen_text`).
    /// Two windows: the scrolled view, and the rows around the cursor,
    /// because the scrollbar reads 0 the whole time a tmux tab shows the
    /// alternate screen. The seam is a blank line, so no path rejoins
    /// across it.
    pub fn screen_text(&self) -> String {
        let rows = self.row_count();
        let cols = self.column_count();
        if rows <= 0 || cols <= 0 {
            return String::new();
        }
        let adj = self.vadjustment();
        let first = if adj.is_null() {
            0
        } else {
            unsafe { gtk_adjustment_get_value(adj) as c_long }
        };
        let cursor = self.cursor_position().1;
        let window = |lo: c_long, hi: c_long| self.text_range(lo.max(0), 0, hi, cols).unwrap_or_default();
        let mut text = window(first, first + rows - 1);
        if !(first..=first + rows - 1).contains(&cursor) {
            text.push_str("\n\n");
            text.push_str(&window(cursor - rows + 1, cursor + rows - 1));
        }
        text
    }

    /// Spawn a child command asynchronously in a real PTY (`G_SPAWN_SEARCH_PATH`).
    pub fn spawn_async<F>(
        &self,
        cwd: Option<&str>,
        argv: &[String],
        envv: &[String],
        on_spawn: F,
    ) where
        F: FnOnce(Result<i32, String>) + 'static,
    {
        let c_cwd = cwd.map(gtk::cstr);
        let c_argv: Vec<CString> = argv.iter().map(|s| gtk::cstr(s)).collect();
        let mut p_argv: Vec<*const c_char> = c_argv.iter().map(|s| s.as_ptr()).collect();
        p_argv.push(ptr::null());

        let c_envv: Vec<CString> = envv.iter().map(|s| gtk::cstr(s)).collect();
        let mut p_envv: Vec<*const c_char> = c_envv.iter().map(|s| s.as_ptr()).collect();
        p_envv.push(ptr::null());

        let data = Box::into_raw(Box::new(on_spawn)) as *mut c_void;
        unsafe {
            vte_terminal_spawn_async(
                self.ptr,
                0, // VTE_PTY_DEFAULT
                c_cwd.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
                p_argv.as_ptr(),
                if envv.is_empty() {
                    ptr::null()
                } else {
                    p_envv.as_ptr()
                },
                if envv.is_empty() {
                    4 // G_SPAWN_SEARCH_PATH
                } else {
                    4 | (1 << 25) // G_SPAWN_SEARCH_PATH | VTE_SPAWN_NO_PARENT_ENVV
                },
                ptr::null(),
                ptr::null_mut(),
                ptr::null(),
                -1,
                ptr::null_mut(),
                Some(spawn_async_trampoline::<F>),
                data,
            );
        }
    }
}

/// Composite terminal layout widget: `GtkBox(HORIZONTAL)` containing
/// `[VteTerminal | GtkScrollbar(VERTICAL, vte.vadjustment())]` with exact grid
/// resize synchronization and zero `GtkScrolledWindow` or `GtkStack` clipping.
pub struct TerminalPane {
    pub container: *mut c_void,
    pub term: Rc<VteTerminal>,
    pub last_grid: Rc<Cell<(c_long, c_long)>>,
    /// PID of the program started in it, 0 until the spawn is done.
    pub child_pid: Rc<Cell<i32>>,
    /// When its program was last started (a terminal can start one again
    /// once the last one ended).
    pub spawned_at: Rc<Cell<Option<std::time::Instant>>>,
    /// tabit fed a `[tabit]` note into it: the next contents-changed is
    /// that note, not output of its program.
    pub note_fed: Rc<Cell<bool>>,
}

impl TerminalPane {
    pub fn new(scrollback_lines: c_long, line_spacing: f64, font_family: &str, font_size: i32) -> Self {
        let term = Rc::new(VteTerminal::new());
        term.set_scrollback_lines(scrollback_lines);
        term.set_allow_hyperlink(true);
        term.set_rewrap_on_resize(true);
        term.set_cell_height_scale(line_spacing);
        term.set_font(font_family, font_size);
        // bell and scrolling stay at VTE's defaults, as Python leaves them
        term.set_mouse_autohide(true);
        term.match_add_link_regexes();

        let container = unsafe { gtk::gtk_box_new(gtk::GTK_ORIENTATION_HORIZONTAL, 0) };
        unsafe {
            gtk::g_object_ref_sink(container);
            gtk::gtk_widget_set_hexpand(container, 1);
            gtk::gtk_widget_set_vexpand(container, 1);
            gtk::gtk_widget_set_size_request(container, 1, 1);
            gtk::gtk_box_pack_start(container, term.as_ptr(), 1, 1, 0);
            let sb = gtk::gtk_scrollbar_new(gtk::GTK_ORIENTATION_VERTICAL, term.vadjustment());
            // Python styles this one scrollbar (`scrollbar.term-scroll`)
            gtk::add_class(sb, "term-scroll");
            gtk::gtk_box_pack_start(container, sb, 0, 0, 0);
        }

        let last_grid = Rc::new(Cell::new((0, 0)));
        let t_weak = Rc::downgrade(&term);
        let grid_cell = Rc::clone(&last_grid);
        events::connect_size_allocate(term.as_ptr(), move |alloc| {
            let Some(t) = t_weak.upgrade() else {
                return;
            };
            if let Some(sz) = t.grid_in(alloc.width, alloc.height) {
                let prev = grid_cell.get();
                if prev != (sz.cols, sz.rows) {
                    grid_cell.set((sz.cols, sz.rows));
                    t.set_size(sz.cols, sz.rows);
                }
            }
        });

        Self {
            container,
            term,
            last_grid,
            child_pid: Rc::new(Cell::new(0)),
            spawned_at: Rc::new(Cell::new(None)),
            note_fed: Rc::new(Cell::new(false)),
        }
    }
}

impl Drop for TerminalPane {
    fn drop(&mut self) {
        if !self.container.is_null() {
            unsafe {
                gtk::gtk_widget_destroy(self.container);
                gtk::g_object_unref(self.container);
            }
            self.container = ptr::null_mut();
        }
    }
}

impl Default for VteTerminal {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for VteTerminal {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe {
                gtk_widget_destroy(self.ptr);
                g_object_unref(self.ptr);
            }
            self.ptr = ptr::null_mut();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::Mutex;

    pub(crate) static GTK_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn rwxp_pss_kb() -> i64 {
        let Ok(raw) = fs::read_to_string("/proc/self/smaps") else {
            return 0;
        };
        let mut tot = 0i64;
        let mut in_rwx = false;
        for line in raw.lines() {
            let mut parts = line.split_whitespace();
            if let (Some(addr), Some(perms)) = (parts.next(), parts.next()) {
                if addr.contains('-') {
                    let has_path = line.splitn(6, ' ').nth(5).is_some_and(|p| !p.trim().is_empty());
                    in_rwx = !has_path && perms.contains('x');
                    continue;
                }
            }
            if in_rwx && line.starts_with("Pss:") {
                if let Some(kb) = line.split_whitespace().nth(1).and_then(|v| v.parse::<i64>().ok()) {
                    tot += kb;
                }
            }
        }
        tot
    }

    #[test]
    fn grid_geometry_line_spacing_and_scrollback_rules() {
        assert_eq!(clamp_line_spacing(0.5), 1.0);
        assert_eq!(clamp_line_spacing(1.2), 1.2);
        assert_eq!(clamp_line_spacing(3.0), 2.0);
        assert_eq!(clamp_line_spacing(f64::NAN), 1.20);

        assert_eq!(
            compute_grid_size(802, 482, 10, 20),
            Some(TermSize { cols: 80, rows: 24 })
        );
        assert_eq!(compute_grid_size(5, 5, 10, 20), None);
        assert_eq!(scrollback_lines_for_argv(&["bash"]), 10000);
        assert_eq!(scrollback_lines_for_argv(&["tmux", "attach", "-t", "x"]), 1000);
        assert_eq!(
            scrollback_lines_for_argv(&["/bin/sh", "-c", "tmux new-session -A -s ai-x claude"]),
            1000
        );
    }

    static GOBJECT_WARNINGS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    extern "C" fn count_gobject_log(_d: *const c_char, _l: c_int, _m: *const c_char, _u: *mut c_void) {
        GOBJECT_WARNINGS.fetch_add(1, Ordering::SeqCst);
    }

    extern "C" {
        fn g_log_set_handler(
            domain: *const c_char,
            levels: c_int,
            func: extern "C" fn(*const c_char, c_int, *const c_char, *mut c_void),
            data: *mut c_void,
        ) -> c_uint;
        fn g_log_remove_handler(domain: *const c_char, id: c_uint);
    }

    #[test]
    #[cfg_attr(target_os = "macos", ignore = "GTK works in the first thread only there: --smoke-test-layout")]
    fn freeing_a_never_shown_terminal_logs_no_gobject_critical() {
        let _guard = GTK_TEST_LOCK.lock().unwrap();
        if !init_gtk_for_test() {
            return;
        }
        // G_LOG_LEVEL_CRITICAL | G_LOG_LEVEL_WARNING
        let domain = CString::new("GLib-GObject").unwrap();
        let id = unsafe { g_log_set_handler(domain.as_ptr(), (1 << 3) | (1 << 4), count_gobject_log, ptr::null_mut()) };
        GOBJECT_WARNINGS.store(0, Ordering::SeqCst);
        // a bare terminal, a pane, and one that really sat in a window
        drop(VteTerminal::new());
        drop(TerminalPane::new(100, 1.0, "Monospace", 11));
        let win = unsafe { gtk_window_new(0) };
        let term = VteTerminal::new();
        unsafe {
            gtk_container_add(win, term.as_ptr());
            gtk_widget_realize(win);
        }
        drop(term);
        unsafe { gtk_widget_destroy(win) };
        pump_events();
        let seen = GOBJECT_WARNINGS.load(Ordering::SeqCst);
        unsafe { g_log_remove_handler(domain.as_ptr(), id) };
        assert_eq!(seen, 0, "VTE logged a GObject warning while freeing a terminal");
    }

    #[test]
    #[cfg_attr(target_os = "macos", ignore = "GTK works in the first thread only there: --smoke-test-layout")]
    fn a_list_rebuilt_by_listbox_clear_can_select_its_old_row_again() {
        let _guard = GTK_TEST_LOCK.lock().unwrap();
        if !init_gtk_for_test() {
            return;
        }
        let new_list = || unsafe {
            let lb = gtk::gtk_list_box_new();
            g_object_ref_sink(lb);
            let rows = [gtk::gtk_list_box_row_new(), gtk::gtk_list_box_row_new()];
            for r in rows {
                g_object_ref_sink(r); // kept while out of the list
                gtk_container_add(lb, r);
            }
            gtk::gtk_list_box_select_row(lb, rows[0]);
            (lb, rows)
        };
        let readd = |lb: *mut c_void, rows: [*mut c_void; 2]| unsafe {
            for r in rows {
                gtk_container_add(lb, r);
            }
        };
        unsafe {
            // GTK alone: the row put back looks selected, the list says
            // none is, and select_row on it does nothing
            let (lb, rows) = new_list();
            gtk::container_clear(lb);
            readd(lb, rows);
            assert!(gtk::gtk_list_box_get_selected_row(lb).is_null());
            assert_ne!(gtk::gtk_list_box_row_is_selected(rows[0]), 0);
            gtk::gtk_list_box_select_row(lb, rows[0]);
            assert!(gtk::gtk_list_box_get_selected_row(lb).is_null());

            // listbox_clear: the old row comes back clean and selects
            let (lb, rows) = new_list();
            assert_eq!(gtk::listbox_clear(lb), rows[0]);
            assert_eq!(gtk::gtk_list_box_row_is_selected(rows[0]), 0);
            readd(lb, rows);
            gtk::gtk_list_box_select_row(lb, rows[0]);
            assert_eq!(gtk::gtk_list_box_get_selected_row(lb), rows[0]);
            assert_eq!(gtk::listbox_clear(lb), rows[0]);
            assert_eq!(gtk::listbox_clear(lb), ptr::null_mut());
        }
    }

    #[test]
    #[cfg_attr(target_os = "macos", ignore = "GTK works in the first thread only there: --smoke-test-layout")]
    fn console_output_cjk_box_ansi_rewrap_and_no_rwx_leak() {
        let _guard = GTK_TEST_LOCK.lock().unwrap();
        if !init_gtk_for_test() {
            // Headless CI without Xvfb/Wayland cannot realize GTK widgets.
            return;
        }

        // Helper wrapping a VteTerminal inside a realized (never mapped/shown) GtkWindow
        // so VTE initializes its PTY grid & Pango metrics without popping up windows.
        let attach_realized = |cols: c_long, rows: c_long| -> (*mut c_void, VteTerminal) {
            let win = unsafe { gtk_window_new(0) };
            let term = VteTerminal::new();
            term.set_font("Monospace", 12);
            term.set_cell_height_scale(1.20);
            term.set_scrollback_lines(1000);
            term.set_allow_hyperlink(true);
            term.set_rewrap_on_resize(true);
            unsafe {
                gtk_window_set_default_size(win, 900, 600);
                gtk_container_add(win, term.as_ptr());
                gtk_widget_realize(win);
                gtk_widget_realize(term.as_ptr());
            }
            term.set_size(cols, rows);
            (win, term)
        };

        let (win, term) = attach_realized(80, 24);
        assert!(term.set_colors(
            "#c0caf5",
            "#1a1b26",
            &[
                "#15161e", "#f7768e", "#9ece6a", "#e0af68",
                "#7aa2f7", "#bb9af7", "#7dcfff", "#a9b1d6",
                "#414868", "#f7768e", "#9ece6a", "#e0af68",
                "#7aa2f7", "#bb9af7", "#7dcfff", "#c0caf5",
            ],
        ));
        assert_eq!(term.column_count(), 80);
        assert_eq!(term.row_count(), 24);
        assert!(term.char_width() > 0);
        assert!(term.char_height() > 0);

        // 1. Box-drawing + Traditional Chinese console table formatting
        let table = concat!(
            "┌────────┬────────┐\r\n",
            "│項目名稱│記憶體量│\r\n",
            "├────────┼────────┤\r\n",
            "│主程式  │185.5 MB│\r\n",
            "└────────┴────────┘\r\n",
        );
        term.feed(table.as_bytes());
        settle_vte();
        let captured = term.text_range(0, 0, 5, 79).unwrap();
        let rows: Vec<&str> = captured.lines().collect();
        assert_eq!(rows.first().copied(), Some("┌────────┬────────┐"));
        assert_eq!(rows.get(1).copied(), Some("│項目名稱│記憶體量│"));
        assert_eq!(rows.get(2).copied(), Some("├────────┼────────┤"));
        assert_eq!(rows.get(3).copied(), Some("│主程式  │185.5 MB│"));
        assert_eq!(rows.get(4).copied(), Some("└────────┴────────┘"));
        drop(term);
        unsafe { gtk_widget_destroy(win) };

        // 2. ANSI 256-color / bold output renders clean plain text with no raw ESC escapes
        let (win_ansi, term_ansi) = attach_realized(80, 24);
        term_ansi.feed(b"\x1b[38;5;196mRED\x1b[0m \x1b[1;32mOK\x1b[0m\r\n");
        settle_vte();
        let ansi_txt = term_ansi.text_range(0, 0, 1, 79).unwrap();
        assert_eq!(ansi_txt.lines().next(), Some("RED OK"));
        drop(term_ansi);
        unsafe { gtk_widget_destroy(win_ansi) };

        // 3. Long-line rewrap on terminal resize (80 -> 40 -> 80 cols)
        // VTE tracks soft wraps internally and joins soft-wrapped rows without
        // inserting '\n' when reading across multiple rows, so read each visual
        // row (row 0 cols 0..39 and row 1 cols 0..39) independently to confirm
        // physical line wrap AND logical unwrap.
        let (win_wrap, term_wrap) = attach_realized(80, 24);
        let long_line = "A".repeat(70);
        term_wrap.feed(format!("{long_line}\r\n").as_bytes());
        settle_vte();
        term_wrap.set_size(40, 24);
        pump_events();
        let r0 = term_wrap.text_range(0, 0, 0, 40).unwrap();
        let r1 = term_wrap.text_range(1, 0, 1, 40).unwrap();
        let joined = term_wrap.text_range(0, 0, 2, 40).unwrap();
        assert_eq!(r0.trim_end_matches('\n'), "A".repeat(40));
        assert_eq!(r1.trim_end_matches('\n'), "A".repeat(30));
        assert_eq!(joined.lines().next(), Some(long_line.as_str()));

        term_wrap.set_size(80, 24);
        pump_events();
        let unwrapped = term_wrap.text_range(0, 0, 0, 80).unwrap();
        assert_eq!(unwrapped.trim_end_matches('\n'), long_line.as_str());
        drop(term_wrap);
        unsafe { gtk_widget_destroy(win_wrap) };

        // 4. Optional shared library loader (libgtk-3.so.0 is guaranteed present)
        let opt = OptionalLib::open_first(&["libgtk-3.so.0"]);
        assert!(opt.is_some());
        assert!(opt.unwrap().symbol("gtk_main_quit").is_some());

        // 5. Verify native Rust VTE loop causes zero anon_rwxp leak
        let before = rwxp_pss_kb();
        for _ in 0..200 {
            let (w, t) = attach_realized(80, 24);
            t.feed(b"hello\r\n");
            let _ = t.text_range(0, 0, 1, 10);
            drop(t);
            unsafe { gtk_widget_destroy(w) };
        }
        pump_events();
        let after = rwxp_pss_kb();
        assert!(
            after - before <= 8,
            "unexpected anon_rwxp growth: {before} KB -> {after} KB"
        );
    }

    #[test]
    fn a_panicking_callback_on_the_main_loop_does_not_abort() {
        use std::sync::atomic::AtomicUsize;
        use std::time::{Duration, Instant};
        extern "C" {
            fn g_main_context_iteration(ctx: *mut c_void, may_block: c_int) -> c_int;
        }
        static IDLE_RAN: AtomicBool = AtomicBool::new(false);
        static TICKS: AtomicUsize = AtomicUsize::new(0);
        let _guard = GTK_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        events::idle_add(|| {
            IDLE_RAN.store(true, Ordering::SeqCst);
            panic!("idle broke");
        });
        events::timeout_add(5, || {
            TICKS.fetch_add(1, Ordering::SeqCst);
            panic!("timer broke");
        });
        let spin = |until: Instant, stop: &dyn Fn() -> bool| {
            while Instant::now() < until && !stop() {
                unsafe { g_main_context_iteration(ptr::null_mut(), 0) };
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        let done = || IDLE_RAN.load(Ordering::SeqCst) && TICKS.load(Ordering::SeqCst) > 0;
        spin(Instant::now() + Duration::from_secs(5), &done);
        assert!(done(), "both callbacks ran");
        // the panicked timer was removed: no second tick
        spin(Instant::now() + Duration::from_millis(60), &|| false);
        assert_eq!(TICKS.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn gtk_text_iter_alignment_matches_pointer() {
        assert_eq!(std::mem::size_of::<gtk::GtkTextIter>(), 80);
        assert_eq!(
            std::mem::align_of::<gtk::GtkTextIter>(),
            std::mem::align_of::<*const c_void>()
        );
    }
}
