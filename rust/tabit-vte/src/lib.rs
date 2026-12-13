//! Direct C-FFI GTK3 + VTE 2.91 wrapper and console output layout engine.
//!
//! Uses direct C library symbols (`libgtk-3` + `libvte-2.91`) instead of the
//! archived `gtk3-rs` crate, plus runtime `dlsym` lookup for VTE >= 0.72's
//! `vte_terminal_get_text_range_format` so one Ubuntu 22.04 binary runs cleanly
//! on both Ubuntu 22.04 (VTE 0.68) and 24.04 (VTE 0.76+).

pub mod events;
pub mod gtk;
pub mod optional;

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
    fn vte_terminal_set_font_scale(terminal: *mut c_void, scale: c_double);
    fn vte_terminal_get_font_scale(terminal: *mut c_void) -> c_double;
    fn vte_terminal_reset(terminal: *mut c_void, clear_tabstops: c_int, clear_history: c_int);
    fn vte_terminal_set_audible_bell(terminal: *mut c_void, is_audible: c_int);
    fn vte_terminal_set_scroll_on_output(terminal: *mut c_void, scroll: c_int);
    fn vte_terminal_set_scroll_on_keystroke(terminal: *mut c_void, scroll: c_int);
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
    if !err.is_null() {
        let msg = unsafe { gtk::ptr_to_string((*err).message) };
        cb(Err(msg));
    } else if pid < 0 {
        cb(Err("spawn failed (pid < 0)".to_string()));
    } else {
        cb(Ok(pid));
    }
}

static GTK_READY: AtomicBool = AtomicBool::new(false);

/// Safe GTK initialization check (must run on main/UI thread when DISPLAY exists).
pub fn init_gtk() -> bool {
    if GTK_READY.load(Ordering::Acquire) {
        return true;
    }
    let ok = unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) != 0 };
    if ok {
        GTK_READY.store(true, Ordering::Release);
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
        }
        Self { ptr: raw }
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

    /// Feed raw terminal output bytes (VT/ANSI/UTF-8) directly into VTE buffer.
    pub fn feed(&self, data: &[u8]) {
        unsafe {
            vte_terminal_feed(self.ptr, data.as_ptr() as *const c_char, data.len() as isize);
        }
    }

    /// Send input bytes to the child PTY.
    pub fn feed_child(&self, data: &[u8]) {
        unsafe {
            vte_terminal_feed_child(self.ptr, data.as_ptr() as *const c_char, data.len() as isize);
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

    pub fn set_audible_bell(&self, audible: bool) {
        unsafe { vte_terminal_set_audible_bell(self.ptr, i32::from(audible)) }
    }

    pub fn set_scroll_on_output(&self, scroll: bool) {
        unsafe { vte_terminal_set_scroll_on_output(self.ptr, i32::from(scroll)) }
    }

    pub fn set_scroll_on_keystroke(&self, scroll: bool) {
        unsafe { vte_terminal_set_scroll_on_keystroke(self.ptr, i32::from(scroll)) }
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

    pub fn search_find_previous(&self) -> bool {
        unsafe { vte_terminal_search_find_previous(self.ptr) != 0 }
    }

    pub fn search_find_next(&self) -> bool {
        unsafe { vte_terminal_search_find_next(self.ptr) != 0 }
    }

    pub fn match_add_url_regex(&self) {
        let pat = r"https?://[^\s<>()\[\]{}]+";
        let cs = gtk::cstr(pat);
        let mut err: *mut GErrorRaw = ptr::null_mut();
        unsafe {
            let rx = vte_regex_new_for_match(cs.as_ptr(), -1, PCRE2_MULTILINE, &mut err);
            if !err.is_null() {
                gtk::g_error_free(err as *mut c_void);
            }
            if !rx.is_null() {
                vte_terminal_match_add_regex(self.ptr, rx, 0);
                vte_regex_unref(rx);
            }
        }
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
                4, // G_SPAWN_SEARCH_PATH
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
}

impl TerminalPane {
    pub fn new(scrollback_lines: c_long, line_spacing: f64, font_family: &str, font_size: i32) -> Self {
        let term = Rc::new(VteTerminal::new());
        term.set_scrollback_lines(scrollback_lines);
        term.set_allow_hyperlink(true);
        term.set_rewrap_on_resize(true);
        term.set_cell_height_scale(line_spacing);
        term.set_font(font_family, font_size);
        term.set_audible_bell(false);
        term.set_scroll_on_output(false);
        term.set_scroll_on_keystroke(true);
        term.set_mouse_autohide(true);
        term.match_add_url_regex();

        let container = unsafe { gtk::gtk_box_new(gtk::GTK_ORIENTATION_HORIZONTAL, 0) };
        unsafe {
            gtk::g_object_ref_sink(container);
            gtk::gtk_widget_set_hexpand(container, 1);
            gtk::gtk_widget_set_vexpand(container, 1);
            gtk::gtk_widget_set_size_request(container, 1, 1);
            gtk::gtk_box_pack_start(container, term.as_ptr(), 1, 1, 0);
            let sb = gtk::gtk_scrollbar_new(gtk::GTK_ORIENTATION_VERTICAL, term.vadjustment());
            gtk::gtk_box_pack_start(container, sb, 0, 0, 0);
        }

        let last_grid = Rc::new(Cell::new((0, 0)));
        let t_weak = Rc::downgrade(&term);
        let grid_cell = Rc::clone(&last_grid);
        events::connect_size_allocate(term.as_ptr(), move |alloc| {
            let Some(t) = t_weak.upgrade() else {
                return;
            };
            let cw = t.char_width();
            let ch = t.char_height();
            if let Some(sz) = compute_grid_size(alloc.width, alloc.height, cw, ch) {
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

    static GTK_TEST_LOCK: Mutex<()> = Mutex::new(());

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

    #[test]
    fn console_output_cjk_box_ansi_rewrap_and_no_rwx_leak() {
        let _guard = GTK_TEST_LOCK.lock().unwrap();
        if !init_gtk() {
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
        assert_eq!(rows.get(0).copied(), Some("┌────────┬────────┐"));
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
    fn gtk_text_iter_alignment_matches_pointer() {
        assert_eq!(std::mem::size_of::<gtk::GtkTextIter>(), 80);
        assert_eq!(
            std::mem::align_of::<gtk::GtkTextIter>(),
            std::mem::align_of::<*const c_void>()
        );
    }
}
