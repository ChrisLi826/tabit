//! Lazy runtime `dlopen` bindings for optional shared libraries:
//! WebKit2GTK (`4.1` or `4.0`), GtkSourceView 4, and libnotify (`0.7`).

use crate::gtk::cstr;
use crate::OptionalLib;
use libc::{c_char, c_int, c_void};
use std::ptr;
use std::sync::OnceLock;

/// Optional WebKit2GTK handle loaded on demand ONLY when a note Preview is opened.
pub struct WebKitPreview {
    webview: *mut c_void,
}

type WebKitNewFn = unsafe extern "C" fn() -> *mut c_void;
type WebKitLoadHtmlFn =
    unsafe extern "C" fn(view: *mut c_void, content: *const c_char, base_uri: *const c_char);

struct WebKitSyms {
    _lib: OptionalLib,
    new_fn: WebKitNewFn,
    load_html_fn: WebKitLoadHtmlFn,
}

fn webkit_syms() -> Option<&'static WebKitSyms> {
    static SYMS: OnceLock<Option<WebKitSyms>> = OnceLock::new();
    SYMS.get_or_init(|| {
        let lib = OptionalLib::open_first(&["libwebkit2gtk-4.1.so.0", "libwebkit2gtk-4.0.so.37"])?;
        let p_new = lib.symbol("webkit_web_view_new")?;
        let p_load = lib.symbol("webkit_web_view_load_html")?;
        unsafe {
            Some(WebKitSyms {
                new_fn: std::mem::transmute::<*mut c_void, WebKitNewFn>(p_new),
                load_html_fn: std::mem::transmute::<*mut c_void, WebKitLoadHtmlFn>(p_load),
                _lib: lib,
            })
        }
    })
    .as_ref()
}

impl WebKitPreview {
    pub fn is_available() -> bool {
        webkit_syms().is_some()
    }

    pub fn new() -> Option<Self> {
        let syms = webkit_syms()?;
        let wv = unsafe { (syms.new_fn)() };
        if wv.is_null() {
            return None;
        }
        unsafe {
            crate::gtk::g_object_ref_sink(wv);
        }
        Some(Self { webview: wv })
    }

    pub fn widget(&self) -> *mut c_void {
        self.webview
    }

    pub fn load_html(&self, html: &str, base_uri: Option<&str>) {
        let Some(syms) = webkit_syms() else {
            return;
        };
        let c_html = cstr(html);
        let c_base = base_uri.map(cstr);
        unsafe {
            (syms.load_html_fn)(
                self.webview,
                c_html.as_ptr(),
                c_base.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
            );
        }
    }
}

impl Drop for WebKitPreview {
    fn drop(&mut self) {
        if !self.webview.is_null() {
            unsafe {
                crate::gtk::gtk_widget_destroy(self.webview);
                crate::gtk::g_object_unref(self.webview);
            }
            self.webview = ptr::null_mut();
        }
    }
}

/// Optional GtkSourceView 4 (`libgtksourceview-4.so.0`) loader; falls back cleanly to `GtkTextView`.
type SourceViewNewFn = unsafe extern "C" fn() -> *mut c_void;
type SourceViewShowNumsFn = unsafe extern "C" fn(view: *mut c_void, show: c_int);

struct SourceViewSyms {
    _lib: OptionalLib,
    new_fn: SourceViewNewFn,
    show_nums_fn: Option<SourceViewShowNumsFn>,
}

fn source_view_syms() -> Option<&'static SourceViewSyms> {
    static SYMS: OnceLock<Option<SourceViewSyms>> = OnceLock::new();
    SYMS.get_or_init(|| {
        let lib = OptionalLib::open_first(&["libgtksourceview-4.so.0"])?;
        let p_new = lib.symbol("gtk_source_view_new")?;
        let p_nums = lib.symbol("gtk_source_view_set_show_line_numbers");
        unsafe {
            Some(SourceViewSyms {
                new_fn: std::mem::transmute::<*mut c_void, SourceViewNewFn>(p_new),
                show_nums_fn: p_nums
                    .map(|p| std::mem::transmute::<*mut c_void, SourceViewShowNumsFn>(p)),
                _lib: lib,
            })
        }
    })
    .as_ref()
}

/// Create a `GtkSourceView` if `libgtksourceview-4.so.0` is installed, otherwise `GtkTextView`.
pub fn new_note_editor_widget() -> (*mut c_void, bool) {
    if let Some(syms) = source_view_syms() {
        let w = unsafe { (syms.new_fn)() };
        if !w.is_null() {
            if let Some(f) = syms.show_nums_fn {
                unsafe { f(w, 1) };
            }
            return (w, true);
        }
    }
    (unsafe { crate::gtk::gtk_text_view_new() }, false)
}

/// Optional desktop notification helper via `libnotify.so.4`.
type NotifyInitFn = unsafe extern "C" fn(app_name: *const c_char) -> c_int;
type NotifyNewFn = unsafe extern "C" fn(
    summary: *const c_char,
    body: *const c_char,
    icon: *const c_char,
) -> *mut c_void;
type NotifyShowFn = unsafe extern "C" fn(notif: *mut c_void, error: *mut *mut c_void) -> c_int;
type NotifySetUrgencyFn = unsafe extern "C" fn(notif: *mut c_void, urgency: c_int);

struct NotifySyms {
    _lib: OptionalLib,
    new_fn: NotifyNewFn,
    show_fn: NotifyShowFn,
    urgency_fn: Option<NotifySetUrgencyFn>,
}

fn notify_syms() -> Option<&'static NotifySyms> {
    static SYMS: OnceLock<Option<NotifySyms>> = OnceLock::new();
    SYMS.get_or_init(|| {
        let lib = OptionalLib::open_first(&["libnotify.so.4"])?;
        let p_init = lib.symbol("notify_init")?;
        let p_new = lib.symbol("notify_notification_new")?;
        let p_show = lib.symbol("notify_notification_show")?;
        let p_urg = lib.symbol("notify_notification_set_urgency");
        unsafe {
            let init_fn = std::mem::transmute::<*mut c_void, NotifyInitFn>(p_init);
            let app = cstr("tabit");
            if init_fn(app.as_ptr()) == 0 {
                return None;
            }
            Some(NotifySyms {
                new_fn: std::mem::transmute::<*mut c_void, NotifyNewFn>(p_new),
                show_fn: std::mem::transmute::<*mut c_void, NotifyShowFn>(p_show),
                urgency_fn: p_urg
                    .map(|p| std::mem::transmute::<*mut c_void, NotifySetUrgencyFn>(p)),
                _lib: lib,
            })
        }
    })
    .as_ref()
}

pub fn send_desktop_notification(summary: &str, body: &str, critical: bool) {
    let Some(syms) = notify_syms() else {
        return;
    };
    let s = cstr(summary);
    let b = cstr(body);
    let ico = cstr("tabit");
    unsafe {
        let n = (syms.new_fn)(s.as_ptr(), b.as_ptr(), ico.as_ptr());
        if n.is_null() {
            return;
        }
        if let Some(uf) = syms.urgency_fn {
            // 2 = critical, 1 = normal
            uf(n, if critical { 2 } else { 1 });
        }
        let mut err: *mut c_void = ptr::null_mut();
        (syms.show_fn)(n, &mut err);
        if !err.is_null() {
            crate::gtk::g_error_free(err);
        }
        crate::gtk::g_object_unref(n);
    }
}
