//! Lazy runtime `dlopen` bindings for optional shared libraries:
//! WebKit2GTK (`4.1` or `4.0`), GtkSourceView 4, and libnotify (`0.7`).

use crate::gtk::cstr;
use crate::OptionalLib;
use libc::{c_char, c_int, c_uint, c_void};
use std::ptr;
use std::sync::OnceLock;

/// Optional WebKit2GTK handle loaded on demand ONLY when a note Preview is opened.
pub struct WebKitPreview {
    webview: *mut c_void,
}

type WebKitNewFn = unsafe extern "C" fn() -> *mut c_void;
type WebKitLoadHtmlFn =
    unsafe extern "C" fn(view: *mut c_void, content: *const c_char, base_uri: *const c_char);
type PtrStrFn = unsafe extern "C" fn(*mut c_void, *const c_char);
type PtrRetStrFn = unsafe extern "C" fn(*mut c_void) -> *const c_char;
type PtrRetPtrFn = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
type PtrRetIntFn = unsafe extern "C" fn(*mut c_void) -> c_int;
type PtrBoolFn = unsafe extern "C" fn(*mut c_void, c_int);
type PtrFn = unsafe extern "C" fn(*mut c_void);
type FindSearchFn = unsafe extern "C" fn(*mut c_void, *const c_char, u32, c_uint);
type AsyncReadyFn = unsafe extern "C" fn(source: *mut c_void, res: *mut c_void, data: *mut c_void);
type EvalJsFn = unsafe extern "C" fn(
    view: *mut c_void,
    script: *const c_char,
    length: isize,
    world: *const c_char,
    source_uri: *const c_char,
    cancellable: *mut c_void,
    callback: AsyncReadyFn,
    data: *mut c_void,
);
type EvalJsFinishFn = unsafe extern "C" fn(view: *mut c_void, res: *mut c_void, err: *mut *mut c_void) -> *mut c_void;
type PtrRetOwnedStrFn = unsafe extern "C" fn(*mut c_void) -> *mut c_char;

struct WebKitSyms {
    _lib: OptionalLib,
    new_fn: WebKitNewFn,
    load_html_fn: WebKitLoadHtmlFn,
    load_uri_fn: Option<PtrStrFn>,
    get_uri_fn: Option<PtrRetStrFn>,
    get_settings_fn: Option<PtrRetPtrFn>,
    set_js_fn: Option<PtrBoolFn>,
    set_js_markup_fn: Option<PtrBoolFn>,
    set_file_access_fn: Option<PtrBoolFn>,
    nav_action_fn: Option<PtrRetPtrFn>,
    nav_type_fn: Option<PtrRetIntFn>,
    nav_request_fn: Option<PtrRetPtrFn>,
    request_uri_fn: Option<PtrRetStrFn>,
    decision_ignore_fn: Option<PtrFn>,
    find_controller_fn: Option<PtrRetPtrFn>,
    find_search_fn: Option<FindSearchFn>,
    find_next_fn: Option<PtrFn>,
    find_prev_fn: Option<PtrFn>,
    find_finish_fn: Option<PtrFn>,
    find_text_fn: Option<PtrRetStrFn>,
    eval_js_fn: Option<EvalJsFn>,
    eval_js_finish_fn: Option<EvalJsFinishFn>,
    js_to_string_fn: Option<PtrRetOwnedStrFn>,
}

/// Look up an optional symbol and cast it to a function pointer type.
///
/// # Safety
///
/// `T` must be the exact `extern "C"` fn type of the named C function.
unsafe fn sym<T: Copy>(lib: &OptionalLib, name: &str) -> Option<T> {
    let p = lib.symbol(name)?;
    debug_assert_eq!(std::mem::size_of::<T>(), std::mem::size_of::<*mut c_void>());
    Some(std::mem::transmute_copy::<*mut c_void, T>(&p))
}

fn webkit_syms() -> Option<&'static WebKitSyms> {
    static SYMS: OnceLock<Option<WebKitSyms>> = OnceLock::new();
    SYMS.get_or_init(|| {
        let lib = OptionalLib::open_first(&["libwebkit2gtk-4.1.so.0", "libwebkit2gtk-4.0.so.37"])?;
        unsafe {
            Some(WebKitSyms {
                new_fn: sym::<WebKitNewFn>(&lib, "webkit_web_view_new")?,
                load_html_fn: sym::<WebKitLoadHtmlFn>(&lib, "webkit_web_view_load_html")?,
                load_uri_fn: sym(&lib, "webkit_web_view_load_uri"),
                get_uri_fn: sym(&lib, "webkit_web_view_get_uri"),
                get_settings_fn: sym(&lib, "webkit_web_view_get_settings"),
                set_js_fn: sym(&lib, "webkit_settings_set_enable_javascript"),
                set_js_markup_fn: sym(&lib, "webkit_settings_set_enable_javascript_markup"),
                set_file_access_fn: sym(&lib, "webkit_settings_set_allow_file_access_from_file_urls"),
                nav_action_fn: sym(&lib, "webkit_navigation_policy_decision_get_navigation_action"),
                nav_type_fn: sym(&lib, "webkit_navigation_action_get_navigation_type"),
                nav_request_fn: sym(&lib, "webkit_navigation_action_get_request"),
                request_uri_fn: sym(&lib, "webkit_uri_request_get_uri"),
                decision_ignore_fn: sym(&lib, "webkit_policy_decision_ignore"),
                find_controller_fn: sym(&lib, "webkit_web_view_get_find_controller"),
                find_search_fn: sym(&lib, "webkit_find_controller_search"),
                find_next_fn: sym(&lib, "webkit_find_controller_search_next"),
                find_prev_fn: sym(&lib, "webkit_find_controller_search_previous"),
                find_finish_fn: sym(&lib, "webkit_find_controller_search_finish"),
                find_text_fn: sym(&lib, "webkit_find_controller_get_search_text"),
                // WebKit 2.40+; jsc_* comes from JavaScriptCore, which WebKit loads
                eval_js_fn: sym(&lib, "webkit_web_view_evaluate_javascript"),
                eval_js_finish_fn: sym(&lib, "webkit_web_view_evaluate_javascript_finish"),
                js_to_string_fn: sym(&lib, "jsc_value_to_string"),
                _lib: lib,
            })
        }
    })
    .as_ref()
}

/// WEBKIT_POLICY_DECISION_TYPE_NAVIGATION_ACTION
const WK_DECISION_NAVIGATION: c_int = 0;
/// WEBKIT_NAVIGATION_TYPE_LINK_CLICKED
const WK_NAV_LINK_CLICKED: c_int = 0;
/// WEBKIT_FIND_OPTIONS_CASE_INSENSITIVE | WRAP_AROUND
const WK_FIND_CASE_INSENSITIVE: u32 = 1;
const WK_FIND_BACKWARDS: u32 = 8;
const WK_FIND_WRAP_AROUND: u32 = 16;

/// What the preview does with a navigation (Python `_on_preview_policy`).
#[derive(Debug, PartialEq, Eq)]
pub enum PreviewNav {
    /// Let WebKit load it (the first load, an anchor in this page).
    Allow,
    /// Block it: a refresh tag or an iframe must not load a web site.
    Block,
    /// Block it and hand the URI to the desktop.
    OpenOutside,
}

/// Decide a preview navigation. A clicked link leaves for the browser,
/// because the pane has no address bar or Back, so a page loaded in it
/// could pass as tabit.
pub fn preview_nav_verdict(link_clicked: bool, uri: &str, here: &str) -> PreviewNav {
    if !link_clicked {
        let scheme = uri.split(':').next().unwrap_or("").to_ascii_lowercase();
        return if scheme == "http" || scheme == "https" {
            PreviewNav::Block
        } else {
            PreviewNav::Allow
        };
    }
    let here = here.split('#').next().unwrap_or("");
    if !here.is_empty() && uri.split('#').next().unwrap_or("") == here {
        return PreviewNav::Allow; // an anchor in this note: scroll
    }
    PreviewNav::OpenOutside
}

fn c_str_lossy(p: *const c_char) -> String {
    unsafe { crate::gtk::ptr_to_string(p) }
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
        let me = Self { webview: wv };
        me.guard_navigation();
        Some(me)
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

    /// Load a URI (a local image or PDF the buffer cannot render from).
    pub fn load_uri(&self, uri: &str) {
        let Some(f) = webkit_syms().and_then(|s| s.load_uri_fn) else {
            return;
        };
        let cs = cstr(uri);
        unsafe { f(self.webview, cs.as_ptr()) }
    }

    /// Page scripts and file access (Python `_set_page_scripts` plus
    /// `set_allow_file_access_from_file_urls`). Where WebKit can tell them
    /// apart (2.24+), JavaScript stays on with only the page's own scripts
    /// switched by `scripts`; an older WebKit switches all script.
    pub fn set_page_policy(&self, scripts: bool, file_access: bool) {
        let Some(syms) = webkit_syms() else {
            return;
        };
        let Some(get) = syms.get_settings_fn else {
            return;
        };
        let st = unsafe { get(self.webview) };
        if st.is_null() {
            return;
        }
        unsafe {
            match (syms.set_js_markup_fn, syms.set_js_fn) {
                (Some(markup), Some(js)) => {
                    js(st, 1);
                    markup(st, c_int::from(scripts));
                }
                (None, Some(js)) => js(st, c_int::from(scripts)),
                _ => {}
            }
            if let Some(fa) = syms.set_file_access_fn {
                fa(st, c_int::from(file_access));
            }
        }
    }

    fn guard_navigation(&self) {
        let view = self.webview;
        crate::events::connect_ptr_int_bool(view, "decide-policy", move |decision, kind| {
            if kind != WK_DECISION_NAVIGATION || decision.is_null() {
                return false;
            }
            let Some(syms) = webkit_syms() else {
                return false;
            };
            let (Some(get_action), Some(get_type), Some(get_req), Some(req_uri), Some(ignore)) = (
                syms.nav_action_fn,
                syms.nav_type_fn,
                syms.nav_request_fn,
                syms.request_uri_fn,
                syms.decision_ignore_fn,
            ) else {
                return false;
            };
            let (link, uri) = unsafe {
                let action = get_action(decision);
                if action.is_null() {
                    return false;
                }
                let req = get_req(action);
                let uri = if req.is_null() { String::new() } else { c_str_lossy(req_uri(req)) };
                (get_type(action) == WK_NAV_LINK_CLICKED, uri)
            };
            let here = syms.get_uri_fn.map(|f| c_str_lossy(unsafe { f(view) })).unwrap_or_default();
            match preview_nav_verdict(link, &uri, &here) {
                PreviewNav::Allow => false,
                PreviewNav::Block => {
                    unsafe { ignore(decision) };
                    true
                }
                PreviewNav::OpenOutside => {
                    unsafe { ignore(decision) };
                    crate::gtk::open_uri(&uri);
                    true
                }
            }
        });
    }

    /// Find in the page (WebKit's find controller), case-insensitive and
    /// wrapping. The same text again steps to the next or previous match.
    pub fn find(&self, text: &str, forward: bool) {
        let Some(syms) = webkit_syms() else {
            return;
        };
        let Some(fc) = syms.find_controller_fn.map(|f| unsafe { f(self.webview) }) else {
            return;
        };
        if fc.is_null() {
            return;
        }
        unsafe {
            if text.is_empty() {
                if let Some(fin) = syms.find_finish_fn {
                    fin(fc);
                }
                return;
            }
            let same = syms.find_text_fn.map(|f| c_str_lossy(f(fc)) == text).unwrap_or(false);
            if same {
                let step = if forward { syms.find_next_fn } else { syms.find_prev_fn };
                if let Some(step) = step {
                    step(fc);
                }
                return;
            }
            if let Some(search) = syms.find_search_fn {
                let mut opts = WK_FIND_CASE_INSENSITIVE | WK_FIND_WRAP_AROUND;
                if !forward {
                    opts |= WK_FIND_BACKWARDS;
                }
                let cs = cstr(text);
                search(fc, cs.as_ptr(), opts, 1000);
            }
        }
    }
}

/// The Rust side of one `evaluate_javascript` call.
type JsDone = Box<dyn FnOnce(Option<String>)>;

unsafe extern "C" fn js_done(source: *mut c_void, res: *mut c_void, data: *mut c_void) {
    let done = Box::from_raw(data as *mut JsDone);
    let out = webkit_syms().and_then(|syms| {
        let (finish, to_string) = (syms.eval_js_finish_fn?, syms.js_to_string_fn?);
        let mut err: *mut c_void = ptr::null_mut();
        let value = finish(source, res, &mut err);
        if !err.is_null() {
            crate::gtk::g_error_free(err);
        }
        if value.is_null() {
            return None;
        }
        let raw = to_string(value);
        let s = c_str_lossy(raw);
        if !raw.is_null() {
            crate::gtk::g_free(raw as *mut c_void);
        }
        crate::gtk::g_object_unref(value);
        Some(s)
    });
    crate::events::guarded("evaluate_javascript", (), move || done(out));
}

impl WebKitPreview {
    /// Run `script` in a script world of its own (the page's scripts may
    /// be off) and hand its result, as text, to `done`; None on an error.
    /// False when this WebKit cannot (older than 2.40): `done` never runs.
    pub fn evaluate_js(&self, script: &str, world: &str, done: impl FnOnce(Option<String>) + 'static) -> bool {
        let Some(syms) = webkit_syms() else { return false };
        let (Some(eval), Some(_), Some(_)) = (syms.eval_js_fn, syms.eval_js_finish_fn, syms.js_to_string_fn) else {
            return false;
        };
        let data = Box::into_raw(Box::new(Box::new(done) as JsDone)) as *mut c_void;
        let (cs, cw) = (cstr(script), cstr(world));
        unsafe { eval(self.webview, cs.as_ptr(), -1, cw.as_ptr(), ptr::null(), ptr::null_mut(), js_done, data) };
        true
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
type ViewBoolFn = unsafe extern "C" fn(view: *mut c_void, on: c_int);
type ViewUintFn = unsafe extern "C" fn(view: *mut c_void, n: libc::c_uint);
type NoArgPtrFn = unsafe extern "C" fn() -> *mut c_void;
type GetByNameFn = unsafe extern "C" fn(mgr: *mut c_void, name: *const c_char) -> *mut c_void;
type GuessLangFn = unsafe extern "C" fn(mgr: *mut c_void, file: *const c_char, ctype: *const c_char) -> *mut c_void;
type BufSetFn = unsafe extern "C" fn(buf: *mut c_void, obj: *mut c_void);
type SearchContextNewFn = unsafe extern "C" fn(buf: *mut c_void, settings: *mut c_void) -> *mut c_void;

struct SourceViewSyms {
    _lib: OptionalLib,
    new_fn: SourceViewNewFn,
    /// Python `_add_note_session`: line numbers, auto indent, the current
    /// line, tab width 4 with spaces.
    bools: Vec<(ViewBoolFn, c_int)>,
    tab_width: Option<ViewUintFn>,
    scheme_mgr: Option<NoArgPtrFn>,
    get_scheme: Option<GetByNameFn>,
    set_scheme: Option<BufSetFn>,
    lang_mgr: Option<NoArgPtrFn>,
    guess_lang: Option<GuessLangFn>,
    set_lang: Option<BufSetFn>,
    get_lang: Option<PtrRetPtrFn>,
    lang_by_id: Option<GetByNameFn>,
    hl_line: Option<ViewBoolFn>,
    begin_not_undoable: Option<PtrFn>,
    end_not_undoable: Option<PtrFn>,
    search_settings_new: Option<NoArgPtrFn>,
    search_context_new: Option<SearchContextNewFn>,
    search_set_text: Option<PtrStrFn>,
    search_set_case: Option<PtrBoolFn>,
    search_set_word: Option<PtrBoolFn>,
    search_set_wrap: Option<PtrBoolFn>,
    search_set_highlight: Option<PtrBoolFn>,
}

fn source_view_syms() -> Option<&'static SourceViewSyms> {
    static SYMS: OnceLock<Option<SourceViewSyms>> = OnceLock::new();
    SYMS.get_or_init(|| {
        let lib = OptionalLib::open_first(&["libgtksourceview-4.so.0"])?;
        let p_new = lib.symbol("gtk_source_view_new")?;
        unsafe {
            let f = |name: &str| lib.symbol(name);
            let mut bools = Vec::new();
            for (name, on) in [
                ("gtk_source_view_set_show_line_numbers", 1),
                ("gtk_source_view_set_auto_indent", 1),
                ("gtk_source_view_set_highlight_current_line", 1),
                ("gtk_source_view_set_insert_spaces_instead_of_tabs", 1),
            ] {
                if let Some(p) = f(name) {
                    bools.push((std::mem::transmute::<*mut c_void, ViewBoolFn>(p), on));
                }
            }
            Some(SourceViewSyms {
                new_fn: std::mem::transmute::<*mut c_void, SourceViewNewFn>(p_new),
                bools,
                tab_width: f("gtk_source_view_set_tab_width").map(|p| std::mem::transmute::<*mut c_void, ViewUintFn>(p)),
                scheme_mgr: f("gtk_source_style_scheme_manager_get_default").map(|p| std::mem::transmute::<*mut c_void, NoArgPtrFn>(p)),
                get_scheme: f("gtk_source_style_scheme_manager_get_scheme").map(|p| std::mem::transmute::<*mut c_void, GetByNameFn>(p)),
                set_scheme: f("gtk_source_buffer_set_style_scheme").map(|p| std::mem::transmute::<*mut c_void, BufSetFn>(p)),
                lang_mgr: f("gtk_source_language_manager_get_default").map(|p| std::mem::transmute::<*mut c_void, NoArgPtrFn>(p)),
                guess_lang: f("gtk_source_language_manager_guess_language").map(|p| std::mem::transmute::<*mut c_void, GuessLangFn>(p)),
                set_lang: f("gtk_source_buffer_set_language").map(|p| std::mem::transmute::<*mut c_void, BufSetFn>(p)),
                get_lang: sym(&lib, "gtk_source_buffer_get_language"),
                lang_by_id: sym(&lib, "gtk_source_language_manager_get_language"),
                hl_line: sym(&lib, "gtk_source_view_set_highlight_current_line"),
                begin_not_undoable: sym(&lib, "gtk_source_buffer_begin_not_undoable_action"),
                end_not_undoable: sym(&lib, "gtk_source_buffer_end_not_undoable_action"),
                search_settings_new: sym(&lib, "gtk_source_search_settings_new"),
                search_context_new: sym(&lib, "gtk_source_search_context_new"),
                search_set_text: sym(&lib, "gtk_source_search_settings_set_search_text"),
                search_set_case: sym(&lib, "gtk_source_search_settings_set_case_sensitive"),
                search_set_word: sym(&lib, "gtk_source_search_settings_set_at_word_boundaries"),
                search_set_wrap: sym(&lib, "gtk_source_search_settings_set_wrap_around"),
                search_set_highlight: sym(&lib, "gtk_source_search_context_set_highlight"),
                _lib: lib,
            })
        }
    })
    .as_ref()
}

/// Create a `GtkSourceView` if `libgtksourceview-4.so.0` is installed, otherwise `GtkTextView`.
/// The source view gets Python's settings and its `oblivion` colours.
pub fn new_note_editor_widget() -> (*mut c_void, bool) {
    if let Some(syms) = source_view_syms() {
        let w = unsafe { (syms.new_fn)() };
        if !w.is_null() {
            unsafe {
                for (f, on) in &syms.bools {
                    f(w, *on);
                }
                if let Some(f) = syms.tab_width {
                    f(w, 4);
                }
            }
            set_note_editor_scheme(w, false);
            return (w, true);
        }
    }
    (unsafe { crate::gtk::gtk_text_view_new() }, false)
}

/// The source view's colours: Python's dark `oblivion`, or a light
/// scheme for a light tabit theme. Nothing without GtkSourceView.
pub fn set_note_editor_scheme(w: *mut c_void, light: bool) {
    let Some(syms) = source_view_syms() else { return };
    if let (Some(mgr), Some(get), Some(set)) = (syms.scheme_mgr, syms.get_scheme, syms.set_scheme) {
        let names: &[&str] = if light { &["classic", "tango", "solarized-light"] } else { &["oblivion", "solarized-dark", "classic"] };
        unsafe {
            let m = mgr();
            if let Some(sc) = names.iter().map(|n| get(m, cstr(n).as_ptr())).find(|p| !p.is_null()) {
                set(crate::gtk::gtk_text_view_get_buffer(w), sc);
            }
        }
    }
}

/// The language GtkSourceView guesses from a file name (NULL when none,
/// or without GtkSourceView). Languages belong to the default manager and
/// live for good, so the pointer needs no ref.
pub fn note_guess_language(path: &str) -> *mut c_void {
    let Some(syms) = source_view_syms() else { return ptr::null_mut() };
    match (syms.lang_mgr, syms.guess_lang) {
        (Some(mgr), Some(guess)) if !path.is_empty() => unsafe { guess(mgr(), cstr(path).as_ptr(), ptr::null()) },
        _ => ptr::null_mut(),
    }
}

/// A language by its id, such as "json" (NULL when unknown).
pub fn note_language_by_id(id: &str) -> *mut c_void {
    let Some(syms) = source_view_syms() else { return ptr::null_mut() };
    match (syms.lang_mgr, syms.lang_by_id) {
        (Some(mgr), Some(get)) => unsafe { get(mgr(), cstr(id).as_ptr()) },
        _ => ptr::null_mut(),
    }
}

/// The buffer's language. `buf` must be a GtkSourceBuffer.
#[allow(clippy::not_unsafe_ptr_arg_deref)] // a GTK object handed to GTK, never read here
pub fn note_buffer_language(buf: *mut c_void) -> *mut c_void {
    match source_view_syms().and_then(|s| s.get_lang) {
        Some(get) => unsafe { get(buf) },
        None => ptr::null_mut(),
    }
}

/// Set the buffer's language; NULL turns syntax colours off. `buf` must
/// be a GtkSourceBuffer.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub fn note_buffer_set_language(buf: *mut c_void, lang: *mut c_void) {
    if let Some(set) = source_view_syms().and_then(|s| s.set_lang) {
        unsafe { set(buf, lang) }
    }
}

/// The current-line highlight on or off. `view` must be a GtkSourceView.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub fn note_view_highlight_line(view: *mut c_void, on: bool) {
    if let Some(f) = source_view_syms().and_then(|s| s.hl_line) {
        unsafe { f(view, c_int::from(on)) }
    }
}

/// Run `f` as a change undo cannot step back over (a file loaded in).
/// `buf` must be a GtkSourceBuffer; without GtkSourceView `f` just runs.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub fn note_not_undoable(buf: *mut c_void, f: impl FnOnce()) {
    let pair = source_view_syms().and_then(|s| s.begin_not_undoable.zip(s.end_not_undoable));
    if let Some((begin, _)) = pair {
        unsafe { begin(buf) };
    }
    f();
    if let Some((_, end)) = pair {
        unsafe { end(buf) };
    }
}

/// A GtkSourceView search on a buffer: it marks every match while
/// highlight is on, and follows edits by itself (Python
/// `GtkSource.SearchContext`).
pub struct NoteSearch {
    settings: *mut c_void,
    context: *mut c_void,
}

impl NoteSearch {
    /// `buf` must be a GtkSourceBuffer. None without GtkSourceView.
    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    pub fn new(buf: *mut c_void) -> Option<Self> {
        let syms = source_view_syms()?;
        let (new_settings, new_context) = (syms.search_settings_new?, syms.search_context_new?);
        unsafe {
            let settings = new_settings();
            if settings.is_null() {
                return None;
            }
            let context = new_context(buf, settings);
            if context.is_null() {
                crate::gtk::g_object_unref(settings);
                return None;
            }
            if let Some(wrap) = syms.search_set_wrap {
                wrap(settings, 1);
            }
            Some(Self { settings, context })
        }
    }

    /// The text to mark; empty marks nothing.
    pub fn set_text(&self, text: &str) {
        if let Some(f) = source_view_syms().and_then(|s| s.search_set_text) {
            let cs = cstr(text);
            unsafe { f(self.settings, if text.is_empty() { ptr::null() } else { cs.as_ptr() }) }
        }
    }

    pub fn set_options(&self, case: bool, word: bool, highlight: bool) {
        let Some(syms) = source_view_syms() else { return };
        unsafe {
            if let Some(f) = syms.search_set_case {
                f(self.settings, c_int::from(case));
            }
            if let Some(f) = syms.search_set_word {
                f(self.settings, c_int::from(word));
            }
            if let Some(f) = syms.search_set_highlight {
                f(self.context, c_int::from(highlight));
            }
        }
    }
}

impl Drop for NoteSearch {
    fn drop(&mut self) {
        unsafe {
            crate::gtk::g_object_unref(self.context);
            crate::gtk::g_object_unref(self.settings);
        }
    }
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
type NotifyActionCb = unsafe extern "C" fn(notif: *mut c_void, action: *mut c_char, data: *mut c_void);
type NotifyAddActionFn = unsafe extern "C" fn(
    notif: *mut c_void,
    action: *const c_char,
    label: *const c_char,
    callback: NotifyActionCb,
    data: *mut c_void,
    free: Option<unsafe extern "C" fn(*mut c_void)>,
);
type NotifyCloseFn = unsafe extern "C" fn(notif: *mut c_void, error: *mut *mut c_void) -> c_int;

struct NotifySyms {
    _lib: OptionalLib,
    new_fn: NotifyNewFn,
    show_fn: NotifyShowFn,
    urgency_fn: Option<NotifySetUrgencyFn>,
    action_fn: Option<NotifyAddActionFn>,
    close_fn: Option<NotifyCloseFn>,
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
                action_fn: sym::<NotifyAddActionFn>(&lib, "notify_notification_add_action"),
                close_fn: sym::<NotifyCloseFn>(&lib, "notify_notification_close"),
                _lib: lib,
            })
        }
    })
    .as_ref()
}

/// A desktop notification that stays alive after it is shown, so its
/// buttons still work and it can be closed again (Python keeps
/// `row._agent_note`: "the callback only fires while the object is
/// alive"). Dropping the last handle lets the object go.
pub struct DesktopNote(*mut c_void);

// Only GObject refcounting and libnotify's own calls touch the pointer;
// the D-Bus calls all run on one worker thread (see `note_worker`).
unsafe impl Send for DesktopNote {}

impl Clone for DesktopNote {
    fn clone(&self) -> Self {
        unsafe { crate::gtk::g_object_ref(self.0) };
        DesktopNote(self.0)
    }
}

impl Drop for DesktopNote {
    fn drop(&mut self) {
        unsafe { crate::gtk::g_object_unref(self.0) };
    }
}

type ActionFn = std::sync::Arc<dyn Fn() + Send + Sync>;

unsafe extern "C" fn note_action(_n: *mut c_void, _action: *mut c_char, data: *mut c_void) {
    let f = &*(data as *const ActionFn);
    crate::events::guarded("notify action", (), || f());
}

unsafe extern "C" fn note_action_free(data: *mut c_void) {
    drop(Box::from_raw(data as *mut ActionFn));
}

enum NoteJob {
    Show(DesktopNote),
    Close(DesktopNote),
}

/// Show and close wait on D-Bus (up to its 25 s timeout when the
/// notification server hangs), so they run on one worker thread rather
/// than on the GTK one, in the order they were asked for.
fn note_worker() -> &'static std::sync::mpsc::Sender<NoteJob> {
    static TX: OnceLock<std::sync::mpsc::Sender<NoteJob>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<NoteJob>();
        std::thread::spawn(move || {
            for job in rx {
                let Some(syms) = notify_syms() else { continue };
                let mut err: *mut c_void = ptr::null_mut();
                unsafe {
                    match &job {
                        NoteJob::Show(n) => {
                            (syms.show_fn)(n.0, &mut err);
                        }
                        NoteJob::Close(n) => {
                            if let Some(close) = syms.close_fn {
                                close(n.0, &mut err);
                            }
                        }
                    }
                    if !err.is_null() {
                        crate::gtk::g_error_free(err);
                    }
                }
            }
        });
        tx
    })
}

impl DesktopNote {
    /// `urgency`: libnotify's 0 low, 1 normal, 2 critical. `on_click` runs
    /// for a click on the popup itself ("default", not drawn as a button)
    /// and for its `label` button; without `notify_notification_add_action`
    /// the popup simply has neither. None when libnotify is not there.
    pub fn new(summary: &str, body: &str, urgency: c_int, label: &str, on_click: impl Fn() + Send + Sync + 'static) -> Option<Self> {
        let syms = notify_syms()?;
        let (s, b, ico) = (cstr(summary), cstr(body), cstr("tabit"));
        let n = unsafe { (syms.new_fn)(s.as_ptr(), b.as_ptr(), ico.as_ptr()) };
        if n.is_null() {
            return None;
        }
        unsafe {
            if let Some(uf) = syms.urgency_fn {
                uf(n, urgency.clamp(0, 2));
            }
            if let Some(add) = syms.action_fn {
                let f: ActionFn = std::sync::Arc::new(on_click);
                let lbl = cstr(label);
                for action in ["default", "switch"] {
                    let data = Box::into_raw(Box::new(f.clone())) as *mut c_void;
                    add(n, cstr(action).as_ptr(), lbl.as_ptr(), note_action, data, Some(note_action_free));
                }
            }
        }
        Some(DesktopNote(n))
    }

    /// Put it on screen (from the worker thread).
    pub fn show(&self) {
        let _ = note_worker().send(NoteJob::Show(self.clone()));
    }

    /// Take it off screen (from the worker thread); a no-op when
    /// libnotify has no `notify_notification_close`.
    pub fn close(self) {
        let _ = note_worker().send(NoteJob::Close(self));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_navigation_verdicts_match_python() {
        // the first load of the note itself, and file: images inside it
        assert_eq!(preview_nav_verdict(false, "file:///tmp/a.md", ""), PreviewNav::Allow);
        // a refresh tag or an iframe may not load a site
        assert_eq!(preview_nav_verdict(false, "HTTPS://evil.example/", ""), PreviewNav::Block);
        // an anchor in this page scrolls
        assert_eq!(
            preview_nav_verdict(true, "file:///tmp/a.html#sec", "file:///tmp/a.html"),
            PreviewNav::Allow
        );
        // any other clicked link goes to the desktop
        assert_eq!(
            preview_nav_verdict(true, "https://example.com/", "file:///tmp/a.html"),
            PreviewNav::OpenOutside
        );
        assert_eq!(preview_nav_verdict(true, "#top", ""), PreviewNav::OpenOutside);
    }
}
