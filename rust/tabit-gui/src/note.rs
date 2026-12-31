//! Note tab widget: optional GtkSourceView 4 / GtkTextView editor, inline
//! Find bar (next / previous), Ctrl+S save, Base64 / JSON tools, a lazy
//! WebKit2 preview (Markdown, HTML, image, PDF) and the YAML browser.
//! Ported from Python tabit `_add_note_session` and the `_note_*` helpers.

use crate::note_tools::{
    b64_decode, b64_encode, file_too_big, has_source, is_binary_render, is_browser_page,
    json_format, md_to_html, opens_full_width, result_too_big, yaml_browser_doc, yaml_parse,
};
use libc::{c_int, c_void};
use serde_json::{Map, Value};
use std::cell::{Cell, RefCell};
use std::fs;
use std::path::{Path, PathBuf};
use std::ptr;
use std::rc::{Rc, Weak};
use tabit_core::lang::{tr, trf};
use tabit_vte::events::{connect_drag_data_received, connect_event, connect_int, connect_void, idle_add, timeout_add};
use tabit_vte::gtk::{
    add_class, container_clear, cstr, drag_dest_set_uri_list, event_button, event_type, file_chooser_filename,
    filename_from_uri, filename_to_uri, g_free, g_object_ref_sink, g_object_unref, gtk_box_new, gtk_box_pack_start,
    gtk_button_new_with_label, gtk_drag_finish, gtk_editable_select_region,
    gtk_entry_get_text, gtk_entry_set_placeholder_text, gtk_entry_set_text,
    gtk_file_chooser_set_current_name, gtk_file_chooser_set_do_overwrite_confirmation, gtk_label_new,
    gtk_label_set_text, gtk_menu_item_new_with_label, gtk_menu_new, gtk_menu_popup_at_pointer,
    gtk_menu_shell_append, gtk_paned_new, gtk_paned_pack1, gtk_paned_pack2, gtk_paned_set_position,
    gtk_scrolled_window_new, gtk_scrolled_window_set_policy, gtk_text_buffer_begin_user_action,
    gtk_text_buffer_delete, gtk_text_buffer_end_user_action, gtk_text_buffer_get_bounds,
    gtk_text_buffer_get_insert, gtk_text_buffer_get_iter_at_line, gtk_text_buffer_get_iter_at_mark,
    gtk_text_buffer_get_iter_at_offset, gtk_text_buffer_get_modified, gtk_text_buffer_get_selection_bounds,
    gtk_text_buffer_get_text, gtk_text_buffer_insert, gtk_text_buffer_place_cursor,
    gtk_text_buffer_select_range, gtk_text_buffer_set_modified, gtk_text_buffer_set_text,
    gtk_text_iter_get_offset, gtk_text_view_scroll_to_iter, gtk_text_view_set_editable,
    gtk_text_view_set_monospace, gtk_text_view_set_wrap_mode, gtk_widget_destroy,
    gtk_widget_get_allocated_width, gtk_widget_grab_focus, gtk_widget_hide, gtk_widget_set_hexpand,
    gtk_widget_set_no_show_all, gtk_widget_set_size_request, gtk_widget_set_vexpand, gtk_widget_show_all,
    new_file_chooser, ptr_to_string, selection_uris, show_message, GtkTextIter, GDK_BUTTON_PRESS,
    GTK_FILE_CHOOSER_ACTION_SAVE, GTK_MESSAGE_ERROR, GTK_MESSAGE_WARNING, GTK_ORIENTATION_HORIZONTAL,
    GTK_ORIENTATION_VERTICAL, GTK_POLICY_AUTOMATIC, GTK_RESPONSE_OK, GTK_WRAP_NONE, GTK_WRAP_WORD_CHAR,
};
use tabit_vte::optional::{
    new_note_editor_widget, note_buffer_language, set_note_editor_scheme, note_buffer_set_language, note_guess_language, note_language_by_id,
    note_not_undoable, note_view_highlight_line, NoteSearch, WebKitPreview,
};

/// Python `NOTE_BIG_CHARS` / `NOTE_LONG_LINE`: past either, GtkSourceView
/// colours and the current-line highlight can freeze the editor.
const NOTE_BIG_CHARS: usize = 200_000;
const NOTE_LONG_LINE: usize = 8_000;

/// Python `_note_tune_perf`: a note this big, or with a line this long,
/// is shown without syntax colours or the current-line highlight.
fn note_is_heavy(text: &str) -> bool {
    text.chars().count() >= NOTE_BIG_CHARS || text.lines().any(|l| l.chars().count() >= NOTE_LONG_LINE)
}

/// Python `_update_note_search_status`: "" with no search text, "2/5"
/// when the selection is a match, "5 matches" when it is not.
fn find_status(needle: &str, all: &[(usize, usize)], sel: Option<(usize, usize)>) -> String {
    if needle.is_empty() {
        return String::new();
    }
    if all.is_empty() {
        return tr("No matches").into();
    }
    match sel.and_then(|s| all.iter().position(|m| *m == s)) {
        Some(i) => format!("{}/{}", i + 1, all.len()),
        None => trf(format!("{} matches", all.len())),
    }
}

/// What the page find's answer shows in the count label; None when the
/// page cannot mark matches and WebKit's own find must run (Python
/// `_note_page_find_js` `done`).
fn page_find_label(text: &str, out: Option<&str>) -> Option<String> {
    match out {
        None | Some("nohl") => None,
        Some(_) if text.is_empty() => Some(String::new()),
        Some("0") => Some(tr("No matches").into()),
        Some(out) => Some(out.to_string()),
    }
}

/// A right-click menu label with its shortcut, as Python
/// `_on_note_button` writes it.
fn menu_label(label: &str, accel: &str) -> String {
    if accel.is_empty() { label.to_string() } else { format!("{label}    {accel}") }
}

/// Python `PREVIEW_FIND_CSS`: tabit's colours for matches in a page.
const PREVIEW_FIND_CSS: &str =
    "::highlight(tabit-all){background-color:#e0af68;color:#1a1b26}::highlight(tabit-cur){background-color:#7dcfff;color:#1a1b26}";

/// Python `PREVIEW_FIND_JS`: find in a page preview with CSS highlights.
/// Called with [text, match case, whole word, step, highlight all, css];
/// step 1 next, -1 previous, 0 again from the start. Returns "2/5", "0",
/// or "nohl" where CSS highlights do not exist.
const PREVIEW_FIND_JS: &str = r#"(function (a) {
  const [q, cs, word, step, all, css] = a;
  if (typeof Highlight === "undefined" || !window.CSS || !CSS.highlights) return "nohl";
  const S = window.__tabitFind || (window.__tabitFind = {});
  if (!S.sheet) {
    S.sheet = new CSSStyleSheet(); S.sheet.replaceSync(css);
    document.adoptedStyleSheets = [...document.adoptedStyleSheets, S.sheet];
    // registered once and only emptied after: WebKit does not repaint
    // when a highlight is taken out of the registry
    S.all = new Highlight(); S.cur = new Highlight(); S.cur.priority = 1;
    CSS.highlights.set("tabit-all", S.all); CSS.highlights.set("tabit-cur", S.cur);
  }
  const key = JSON.stringify([q, cs, word]);
  if (S.key !== key || step === 0) {
    S.key = key; S.ranges = []; S.i = -1;
    if (q) {
      const nq = cs ? q : q.toLowerCase(), isW = c => /[\p{L}\p{N}_]/u.test(c || "");
      const tw = document.createTreeWalker(document.body || document.documentElement, NodeFilter.SHOW_TEXT, {
        acceptNode: n => /^(SCRIPT|STYLE|NOSCRIPT|TEMPLATE)$/.test(n.parentNode.nodeName)
          ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT });
      for (let n; (n = tw.nextNode());) {
        const t = cs ? n.data : n.data.toLowerCase();
        for (let k = t.indexOf(nq); k >= 0; k = t.indexOf(nq, k + nq.length)) {
          if (word && (isW(t[k - 1]) || isW(t[k + nq.length]))) continue;
          const r = document.createRange(); r.setStart(n, k); r.setEnd(n, k + nq.length);
          S.ranges.push(r);
        }
      }
    }
  }
  const n = S.ranges.length;
  S.all.clear(); S.cur.clear();
  if (!n) return "0";
  S.i = step === 0 || S.i < 0 ? (step < 0 ? n - 1 : 0) : (S.i + step + n) % n;
  if (all) for (const r of S.ranges) S.all.add(r);
  S.cur.add(S.ranges[S.i]);
  const b = S.ranges[S.i].getBoundingClientRect();
  if (b.top < 0 || b.bottom > innerHeight) window.scrollBy(0, b.top - innerHeight / 2);
  if (b.left < 0 || b.right > innerWidth) window.scrollBy(b.left - innerWidth / 2, 0);
  return (S.i + 1) + "/" + n;
})"#;

pub struct NotePane {
    pub container: *mut c_void,
    pub editor: *mut c_void,
    pub buffer: *mut c_void,
    pub preview_box: *mut c_void,
    pub preview_btn: *mut c_void,
    pub status_lbl: *mut c_void,
    pub find_bar: *mut c_void,
    pub find_entry: *mut c_void,
    pub file_path: RefCell<Option<PathBuf>>,
    pub preview_on: Cell<bool>,
    /// Cloned out before each call, so no borrow is held while WebKit
    /// runs or emits signals.
    pub preview: RefCell<Option<Rc<WebKitPreview>>>,
    /// The editor's scroller: hidden while a page preview fills the tab.
    source_sw: *mut c_void,
    paned: *mut c_void,
    yaml_btn: *mut c_void,
    /// Find bar check boxes: Match Case, Whole Word, Highlight.
    find_opts: [*mut c_void; 3],
    /// Set while code flips a toggle button, so its "clicked" is ignored.
    syncing: Cell<bool>,
    pub yaml_on: Cell<bool>,
    /// Why the file was not read in ("missing", "too big to open here");
    /// such a note is read-only and never written back.
    pub unloaded: Option<&'static str>,
    preview_pos_set: Cell<bool>,
    /// The editor is a GtkSourceView: the source-only calls are safe.
    is_src: bool,
    /// Colours and the current-line highlight are off for size.
    heavy: Cell<bool>,
    /// The language to give back when the note is no longer heavy.
    wanted_lang: Cell<*mut c_void>,
    /// The pending 300 ms size check after an edit (0 = none).
    tune_src: Cell<u32>,
    /// Marks every match while Highlight is ticked (GtkSourceView only).
    search: Option<NoteSearch>,
    find_open: Cell<bool>,
    /// False once a page showed it has no CSS highlights: WebKit's own
    /// find runs instead (Python `_page_find_js`).
    page_find_js: Rc<Cell<bool>>,
}

/// The note font from settings: the terminal font family and size
/// (Python `term_font` / `term_font_size`, "Monospace" 12 by default).
pub fn note_font(s: &Map<String, Value>) -> (String, i64) {
    let family = s.get("term_font").and_then(|v| v.as_str()).unwrap_or("Monospace");
    // Python may save the size as a float (12.0)
    let size = s.get("term_font_size").and_then(|v| v.as_f64()).map(|f| f.round() as i64).unwrap_or(12);
    (family.to_string(), size)
}

/// A note menu entry: label, the action whose key it shows, and the
/// NotePane method it runs.
type MenuEntry = (&'static str, &'static str, fn(&NotePane));

/// The main window, for dialogs; NULL before it exists.
fn parent_win() -> *mut c_void {
    crate::app::main_window().unwrap_or(ptr::null_mut())
}

fn set_label(lbl: *mut c_void, text: &str) {
    let cs = cstr(text);
    unsafe { gtk_label_set_text(lbl, cs.as_ptr()) };
}


/// Emit a signal that takes no arguments and returns nothing.
fn emit_signal(widget: *mut c_void, signal: &str) {
    extern "C" {
        fn g_signal_emit_by_name(instance: *mut c_void, signal: *const libc::c_char, ...);
    }
    let cs = cstr(signal);
    unsafe { g_signal_emit_by_name(widget, cs.as_ptr()) };
}

/// Connect `clicked` (or another void signal) to a NotePane method through a Weak.
fn on_note(widget: *mut c_void, signal: &str, note: &Rc<NotePane>, f: fn(&NotePane)) {
    let w = Rc::downgrade(note);
    connect_void(widget, signal, move || {
        if let Some(n) = w.upgrade() {
            f(&n);
        }
    });
}

impl NotePane {
    pub fn new(initial_path: Option<PathBuf>, wrap: bool, initial_preview: bool) -> Rc<Self> {
        let container = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, 0) };
        unsafe {
            g_object_ref_sink(container);
            gtk_widget_set_hexpand(container, 1);
            gtk_widget_set_vexpand(container, 1);
            gtk_widget_set_size_request(container, 1, 1);
        }

        // Python `_add_note_session`: the tools at the foot, labels with
        // their keys; the find bar over the editor
        let tools = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 4) };
        add_class(tools, "note-tools");
        let with_key = |text: &str, action: &str| {
            let a = crate::chrome::action_accel_label(action);
            if a.is_empty() { (text.to_string(), text.to_string()) } else { (format!("{text}  ({a})"), format!("{text} — {a}")) }
        };
        let tool = |text: &'static str, action: &'static str, tip: &'static str, toggle: bool| {
            let empty = cstr("");
            let b = unsafe {
                if toggle {
                    tabit_vte::gtk::gtk_toggle_button_new_with_label(empty.as_ptr())
                } else {
                    gtk_button_new_with_label(empty.as_ptr())
                }
            };
            crate::ui_util::in_lang(b, move || {
                let (label, tip_k) = with_key(tr(text), action);
                let tip = if tip.is_empty() { tip_k } else { format!("{}{}", tr(tip), tip_k.strip_prefix(tr(text)).unwrap_or("")) };
                unsafe {
                    tabit_vte::gtk::gtk_button_set_label(b, cstr(&label).as_ptr());
                    tabit_vte::gtk::gtk_widget_set_tooltip_text(b, cstr(&tip).as_ptr());
                }
            });
            unsafe { gtk_box_pack_start(tools, b, 0, 0, 0) };
            b
        };
        let has_web = WebKitPreview::is_available();
        let preview_btn = if has_web { tool("Preview", "note_preview", "Markdown preview", true) } else { ptr::null_mut() };
        let yaml_btn = if has_web { tool("YAML Browser", "note_yaml_browser", "YAML interactive tree browser", true) } else { ptr::null_mut() };
        let b64e_btn = tool("Base64 Enc", "note_b64_enc", "", false);
        let b64d_btn = tool("Base64 Dec", "note_b64_dec", "", false);
        let json_btn = tool("JSON Format", "note_json_fmt", "", false);
        let find_btn = tool("Find", "note_find", "Search the note", false);
        let tip = unsafe { gtk_label_new(cstr("").as_ptr()) };
        crate::ui_util::in_lang(tip, move || set_label(tip, &format!("  {}", tr("(selection, or whole note if none)"))));
        add_class(tip, "session-sub");
        unsafe {
            tabit_vte::gtk::gtk_label_set_xalign(tip, 0.0);
            gtk_box_pack_start(tools, tip, 0, 0, 0);
        }
        let tools_sw = unsafe { gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut()) };
        add_class(tools_sw, "note-tools-scroll");
        unsafe {
            gtk_scrolled_window_set_policy(tools_sw, GTK_POLICY_AUTOMATIC, 2); // NEVER
            tabit_vte::gtk::gtk_container_add(tools_sw, tools);
        }

        // Python `_build_search_bar`
        let find_bar = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6) };
        add_class(find_bar, "search-bar");
        add_class(find_bar, "find-bar");
        let find_entry = unsafe { crate::chrome::ffi::gtk_search_entry_new() };
        unsafe {
            crate::ui_util::in_lang(find_entry, move || gtk_entry_set_placeholder_text(find_entry, cstr(tr("Search note...")).as_ptr()));
            crate::chrome::ffi::gtk_entry_set_width_chars(find_entry, 30);
            for f in [
                crate::chrome::ffi::gtk_widget_set_margin_start,
                crate::chrome::ffi::gtk_widget_set_margin_end,
                crate::chrome::ffi::gtk_widget_set_margin_top,
                crate::chrome::ffi::gtk_widget_set_margin_bottom,
            ] {
                f(find_bar, 4);
            }
        }
        let icon_btn = |name: &std::ffi::CStr| unsafe {
            crate::chrome::ffi::gtk_button_new_from_icon_name(name.as_ptr(), crate::chrome::ffi::GTK_ICON_SIZE_BUTTON)
        };
        let (find_prev_btn, find_next_btn) = (icon_btn(c"go-up-symbolic"), icon_btn(c"go-down-symbolic"));
        let chk = || unsafe { tabit_vte::gtk::gtk_check_button_new_with_label(cstr("").as_ptr()) };
        let (chk_case, chk_word, chk_hl) = (chk(), chk(), chk());
        unsafe { tabit_vte::gtk::gtk_toggle_button_set_active(chk_hl, 1) };
        let find_close_btn = icon_btn(c"window-close-symbolic");
        crate::ui_util::in_lang(find_bar, move || crate::chrome::find_bar_says([find_prev_btn, find_next_btn, chk_case, chk_word, chk_hl, find_close_btn]));
        unsafe { crate::chrome::ffi::gtk_button_set_relief(find_close_btn, crate::chrome::ffi::GTK_RELIEF_NONE) };
        let status_lbl = unsafe { gtk_label_new(cstr("").as_ptr()) };
        add_class(status_lbl, "session-sub");
        unsafe {
            for w in [find_entry, find_prev_btn, find_next_btn, chk_case, chk_word, chk_hl, find_close_btn, status_lbl] {
                gtk_box_pack_start(find_bar, w, 0, 0, 0);
            }
            gtk_widget_set_no_show_all(find_bar, 1);
            gtk_widget_hide(find_bar);
            gtk_box_pack_start(container, find_bar, 0, 0, 0);
        }

        let (editor, is_src) = new_note_editor_widget();
        if is_src && !crate::chrome::ui_dark() {
            set_note_editor_scheme(editor, true);
        }
        let buffer = unsafe {
            gtk_text_view_set_monospace(editor, 1);
            gtk_text_view_set_wrap_mode(editor, if wrap { GTK_WRAP_WORD_CHAR } else { GTK_WRAP_NONE });
            tabit_vte::gtk::gtk_text_view_get_buffer(editor)
        };

        let sw = unsafe { gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut()) };
        unsafe {
            gtk_scrolled_window_set_policy(sw, GTK_POLICY_AUTOMATIC, GTK_POLICY_AUTOMATIC);
            tabit_vte::gtk::gtk_container_add(sw, editor);
            gtk_widget_set_hexpand(sw, 1);
            gtk_widget_set_vexpand(sw, 1);
        }

        let preview_box = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, 0) };
        unsafe {
            gtk_widget_set_no_show_all(preview_box, 1);
            gtk_widget_hide(preview_box);
        }

        let paned = unsafe { gtk_paned_new(GTK_ORIENTATION_HORIZONTAL) };
        unsafe {
            gtk_paned_pack1(paned, sw, 1, 1);
            gtk_paned_pack2(paned, preview_box, 1, 1);
            gtk_box_pack_start(container, paned, 1, 1, 0);
            gtk_box_pack_start(container, tools_sw, 0, 0, 0);
        }

        // A saved note whose file is gone, or too big for the editor (it
        // would freeze tabit at start): keep the path, show nothing, never
        // write over it (Python `note_unloaded`).
        let unloaded = match initial_path.as_deref() {
            Some(p) if !p.is_file() => Some("missing"),
            Some(p) if !is_binary_render(&p.to_string_lossy()) && file_too_big(p) => Some("too big to open here"),
            _ => None,
        };

        let note = Rc::new(Self {
            container,
            editor,
            buffer,
            preview_box,
            preview_btn,
            status_lbl,
            find_bar,
            find_entry,
            file_path: RefCell::new(initial_path.clone()),
            // a file reopens showing what it was showing; one not loaded
            // has nothing to show (Python skips `note_unloaded`)
            preview_on: Cell::new(initial_preview && unloaded.is_none() && WebKitPreview::is_available()),
            preview: RefCell::new(None),
            source_sw: sw,
            paned,
            yaml_btn,
            find_opts: [chk_case, chk_word, chk_hl],
            syncing: Cell::new(false),
            yaml_on: Cell::new(false),
            unloaded,
            preview_pos_set: Cell::new(false),
            is_src,
            heavy: Cell::new(false),
            wanted_lang: Cell::new(ptr::null_mut()),
            tune_src: Cell::new(0),
            search: if is_src { NoteSearch::new(buffer) } else { None },
            find_open: Cell::new(false),
            page_find_js: Rc::new(Cell::new(true)),
        });

        if unloaded.is_some() {
            // the row's subtitle says why (app.rs, Python `note_unloaded`)
            unsafe { gtk_text_view_set_editable(editor, 0) };
        } else if let Some(p) = initial_path.as_deref() {
            // An image or a PDF has no text: the buffer stays empty and the
            // preview shows the file. Other files read lossily, so a stray
            // non-UTF-8 byte cannot leave an empty buffer on a live path.
            if !is_binary_render(&p.to_string_lossy()) {
                match fs::read(p) {
                    Ok(raw) => {
                        note.load_text(&String::from_utf8_lossy(&raw));
                        // syntax colours come from tune_perf below, unless
                        // the note is heavy
                        note.wanted_lang.set(note_guess_language(&p.to_string_lossy()));
                    }
                    Err(e) => set_label(status_lbl, &trf(format!("open failed: {e}"))),
                }
            }
            note.set_modified(false);
        }
        note.tune_perf();

        // Wire toolbar signals. Each closure holds only a Weak: the widgets
        // own the closures, so a strong Rc here would keep the NotePane
        // alive for good and its Drop (which frees the widgets) never runs.
        note.sync_toggles();
        on_note(find_btn, "clicked", &note, NotePane::show_find);
        on_note(find_next_btn, "clicked", &note, NotePane::find_next);
        on_note(find_prev_btn, "clicked", &note, NotePane::find_prev);
        on_note(find_entry, "activate", &note, NotePane::find_next);
        // jump to the first match as you type; a box ticked searches again
        for (w, sig) in [(find_entry, "search-changed"), (chk_case, "toggled"), (chk_word, "toggled"), (chk_hl, "toggled")] {
            on_note(w, sig, &note, NotePane::find_again);
        }
        on_note(find_close_btn, "clicked", &note, NotePane::close_find);
        let w_key = Rc::downgrade(&note);
        connect_event(find_entry, "key-press-event", move |ev| {
            let Some(n) = w_key.upgrade() else { return false };
            let (kv, state) = tabit_vte::gtk::event_key(ev);
            match kv {
                0xff1b => n.close_find(),
                0xffc0 if state & tabit_vte::gtk::GDK_SHIFT_MASK != 0 => n.find_prev(),
                0xffc0 => n.find_next(),
                _ => return false,
            }
            true
        });
        if !preview_btn.is_null() {
            on_note(preview_btn, "clicked", &note, |n| {
                if !n.syncing.get() {
                    n.toggle_preview();
                    n.sync_toggles();
                }
            });
        }
        if !yaml_btn.is_null() {
            on_note(yaml_btn, "clicked", &note, |n| {
                if !n.syncing.get() {
                    n.toggle_yaml_browser();
                    n.sync_toggles();
                }
            });
        }
        on_note(b64e_btn, "clicked", &note, NotePane::b64_encode);
        on_note(b64d_btn, "clicked", &note, NotePane::b64_decode);
        on_note(json_btn, "clicked", &note, NotePane::json_format);

        // Right-click on the editor: Python `_on_note_button` menu.
        let w_menu = Rc::downgrade(&note);
        connect_event(editor, "button-press-event", move |ev| {
            if event_type(ev) != GDK_BUTTON_PRESS || event_button(ev).0 != 3 {
                return false;
            }
            let Some(n) = w_menu.upgrade() else {
                return false;
            };
            n.show_menu(ev);
            true
        });

        // Files dropped on the editor open as notes of their own.
        drag_dest_set_uri_list(editor);
        connect_drag_data_received(editor, move |ctx, sel, time| {
            for uri in selection_uris(sel) {
                if let Some(path) = filename_from_uri(&uri) {
                    if Path::new(&path).is_file() {
                        crate::app::glue::open_note_file(path);
                    }
                }
            }
            if !ctx.is_null() {
                unsafe { gtk_drag_finish(ctx, 1, 0, time) };
            }
        });

        // Python `_note_schedule_tune`: check the size again 300 ms after
        // the last edit; the Find count follows edits too
        let w_tune = Rc::downgrade(&note);
        connect_void(buffer, "changed", move || {
            let Some(n) = w_tune.upgrade() else { return };
            let old = n.tune_src.replace(0);
            if old != 0 {
                tabit_vte::events::source_remove(old);
            }
            let w2 = Rc::downgrade(&n);
            n.tune_src.set(timeout_add(300, move || {
                if let Some(n2) = w2.upgrade() {
                    n2.tune_src.set(0);
                    n2.tune_perf();
                    if n2.find_open.get() && n2.page_find().is_none() {
                        n2.refresh_find_status();
                    }
                }
                false
            }));
        });

        // Lazy live refresh of the preview only while the WebKit view is open
        let w_chg = Rc::downgrade(&note);
        let refresh_pending = Rc::new(Cell::new(false));
        connect_void(buffer, "changed", move || {
            let Some(n) = w_chg.upgrade() else {
                return;
            };
            if !(n.preview_on.get() || n.yaml_on.get()) || refresh_pending.get() {
                return;
            }
            refresh_pending.set(true);
            let w2: Weak<NotePane> = Rc::downgrade(&n);
            let flag = Rc::clone(&refresh_pending);
            timeout_add(300, move || {
                flag.set(false);
                // the tab may have closed in the meantime
                if let Some(n2) = w2.upgrade() {
                    n2.render_webview();
                }
                false
            });
        });

        note
    }

    /// Show the note in `family` at `size` pt (Python `_apply_editor_font`).
    pub fn set_font(&self, family: &str, size: i64) {
        crate::settings_extra::set_widget_font(self.editor, family, size);
    }

    /// Follow a theme change: the editor's colours and an open preview.
    pub fn apply_theme(&self) {
        if self.is_src {
            set_note_editor_scheme(self.editor, !crate::chrome::ui_dark());
        }
        self.render_webview();
    }

    /// Wrap long lines or not (Python `_apply_note_wrap_setting`).
    pub fn set_wrap(&self, wrap: bool) {
        unsafe { gtk_text_view_set_wrap_mode(self.editor, if wrap { GTK_WRAP_WORD_CHAR } else { GTK_WRAP_NONE }) };
    }

    pub fn text(&self) -> String {
        unsafe {
            let mut start = GtkTextIter::default();
            let mut end = GtkTextIter::default();
            gtk_text_buffer_get_bounds(self.buffer, &mut start, &mut end);
            self.text_between(&start, &end)
        }
    }

    fn text_between(&self, start: &GtkTextIter, end: &GtkTextIter) -> String {
        unsafe {
            let raw = gtk_text_buffer_get_text(self.buffer, start, end, 1);
            let out = ptr_to_string(raw);
            if !raw.is_null() {
                g_free(raw as *mut c_void);
            }
            out
        }
    }

    pub fn set_text(&self, txt: &str) {
        let cs = cstr(txt);
        unsafe {
            gtk_text_buffer_set_text(self.buffer, cs.as_ptr(), -1);
        }
    }

    /// Fill the buffer from a file (or decoded text) as a step undo cannot
    /// go back over: Ctrl+Z right after opening must not empty the note
    /// (Python `begin_not_undoable_action`).
    pub fn load_text(&self, txt: &str) {
        if self.is_src {
            note_not_undoable(self.buffer, || self.set_text(txt));
        } else {
            self.set_text(txt);
        }
    }

    /// Python `_note_tune_perf`: colours and the current-line highlight off
    /// while the note is heavy, back on (with the language it had, or one
    /// guessed from its file name) once it is not.
    fn tune_perf(&self) {
        if !self.is_src {
            return;
        }
        let heavy = note_is_heavy(&self.text());
        let was_heavy = self.heavy.replace(heavy);
        if heavy {
            let lang = note_buffer_language(self.buffer);
            if !lang.is_null() {
                self.wanted_lang.set(lang);
            }
            note_buffer_set_language(self.buffer, ptr::null_mut());
            note_view_highlight_line(self.editor, false);
            return;
        }
        note_view_highlight_line(self.editor, true);
        if was_heavy || note_buffer_language(self.buffer).is_null() {
            if self.wanted_lang.get().is_null() {
                self.wanted_lang.set(note_guess_language(&self.path_string()));
            }
            let lang = self.wanted_lang.get();
            if !lang.is_null() {
                note_buffer_set_language(self.buffer, lang);
            }
        }
    }

    /// A new language for the note (Save As, JSON Format); it shows now
    /// unless the note is heavy, and comes back when it is not.
    fn set_language(&self, lang: *mut c_void) {
        if !self.is_src {
            return;
        }
        self.wanted_lang.set(lang);
        if !self.heavy.get() {
            note_buffer_set_language(self.buffer, lang);
        }
    }

    /// The copy key in a note (Python `view.emit("copy-clipboard")`).
    pub fn copy_clipboard(&self) {
        emit_signal(self.editor, "copy-clipboard");
    }

    /// The paste key in a note (Python `view.emit("paste-clipboard")`).
    pub fn paste_clipboard(&self) {
        emit_signal(self.editor, "paste-clipboard");
    }

    pub fn is_modified(&self) -> bool {
        unsafe { gtk_text_buffer_get_modified(self.buffer) != 0 }
    }

    pub fn set_modified(&self, m: bool) {
        unsafe { gtk_text_buffer_set_modified(self.buffer, c_int::from(m)) }
    }

    fn path_string(&self) -> String {
        self.file_path
            .borrow()
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// Save to the note's file (Python `_save_note`). An unloaded note, or
    /// an image / PDF whose buffer was never filled, is never written: that
    /// would empty the file. An untitled note asks where to save.
    pub fn save(&self) -> bool {
        if self.unloaded.is_some() {
            return true;
        }
        let path = self.file_path.borrow().clone();
        let Some(p) = path else {
            self.save_as();
            return false;
        };
        if is_binary_render(&p.to_string_lossy()) {
            return true;
        }
        self.write_to(&p)
    }

    fn write_to(&self, p: &Path) -> bool {
        if let Some(parent) = p.parent() {
            let _ = fs::create_dir_all(parent);
        }
        match write_text_atomic(p, self.text().as_bytes()) {
            Ok(()) => {
                self.set_modified(false);
                true
            }
            Err(e) => {
                show_message(parent_win(), GTK_MESSAGE_ERROR, tr("Could not save"), Some(&e.to_string()));
                false
            }
        }
    }

    /// Save an untitled note: a non-blocking chooser, then write and tell
    /// the app the tab now belongs to that file.
    fn save_as(&self) {
        let ch = new_file_chooser(parent_win(), tr("Save note"), GTK_FILE_CHOOSER_ACTION_SAVE, tr("Save"));
        if ch.is_null() {
            return;
        }
        let name = cstr("untitled.txt");
        unsafe {
            gtk_file_chooser_set_do_overwrite_confirmation(ch, 1);
            gtk_file_chooser_set_current_name(ch, name.as_ptr());
        }
        let key = self.container as usize;
        connect_int(ch, "response", move |resp| {
            let file = if resp == GTK_RESPONSE_OK { file_chooser_filename(ch) } else { None };
            unsafe { gtk_widget_destroy(ch) };
            if let Some(f) = file {
                crate::app::glue::note_save_as(key, PathBuf::from(f));
            }
        });
        unsafe { gtk_widget_show_all(ch) };
    }

    /// Finish Save As: write the text and adopt the new path.
    pub fn save_to_new_path(&self, p: PathBuf) -> bool {
        if !self.write_to(&p) {
            return false;
        }
        // Python `_save_note`: the language follows the new file name
        self.set_language(note_guess_language(&p.to_string_lossy()));
        *self.file_path.borrow_mut() = Some(p);
        true
    }

    /// Show the Find bar; a short one-line selection becomes the search
    /// text (Python `_note_find_trigger`).
    pub fn show_find(&self) {
        unsafe {
            let mut s = GtkTextIter::default();
            let mut e = GtkTextIter::default();
            if gtk_text_buffer_get_selection_bounds(self.buffer, &mut s, &mut e) != 0 {
                let sel = self.text_between(&s, &e);
                if !sel.contains('\n') && sel.chars().count() < 100 {
                    let cs = cstr(&sel);
                    gtk_entry_set_text(self.find_entry, cs.as_ptr());
                }
            }
            gtk_widget_set_no_show_all(self.find_bar, 0);
            gtk_widget_show_all(self.find_bar);
            gtk_widget_grab_focus(self.find_entry);
            gtk_editable_select_region(self.find_entry, 0, -1);
        }
        // closing cleared the marks: put them back for the text kept
        self.find_open.set(true);
        self.sync_search();
    }

    /// Close the find bar (Esc or its close button), back to the editor.
    pub fn close_find(&self) {
        self.find_open.set(false);
        if let Some(s) = &self.search {
            s.set_text("");
        }
        if let Some(wv) = self.page_find() {
            wv.find("", true);
            if self.page_find_js.get() {
                self.page_find_run(&wv, "", 0); // empty text: clears the marks
            }
        }
        unsafe {
            gtk_widget_set_no_show_all(self.find_bar, 1);
            gtk_widget_hide(self.find_bar);
            set_label(self.status_lbl, "");
            gtk_widget_grab_focus(self.editor);
        }
    }

    /// The entry text and the boxes, as the search settings that mark the
    /// matches (Python `search_settings`, `search_context.set_highlight`).
    fn sync_search(&self) {
        let Some(s) = &self.search else { return };
        let (case, word, hl) = self.find_flags();
        s.set_options(case, word, hl);
        s.set_text(&self.find_text());
    }

    fn find_text(&self) -> String {
        unsafe { ptr_to_string(gtk_entry_get_text(self.find_entry)) }
    }

    /// Match Case, Whole Word, Highlight.
    fn find_flags(&self) -> (bool, bool, bool) {
        let on = |w: *mut c_void| unsafe { tabit_vte::gtk::gtk_toggle_button_get_active(w) } != 0;
        (on(self.find_opts[0]), on(self.find_opts[1]), on(self.find_opts[2]))
    }

    /// The selection's bounds as offsets, if any.
    fn selection(&self) -> Option<(usize, usize)> {
        let mut s = GtkTextIter::default();
        let mut e = GtkTextIter::default();
        unsafe {
            (gtk_text_buffer_get_selection_bounds(self.buffer, &mut s, &mut e) != 0)
                .then(|| (gtk_text_iter_get_offset(&s).max(0) as usize, gtk_text_iter_get_offset(&e).max(0) as usize))
        }
    }

    /// Python `_update_note_search_status` for the editor.
    fn refresh_find_status(&self) {
        let needle = self.find_text();
        let (case, word, _) = self.find_flags();
        let all = if needle.is_empty() { Vec::new() } else { crate::note_tools::all_matches(&self.text(), &needle, case, word) };
        set_label(self.status_lbl, &find_status(&needle, &all, self.selection()));
    }

    /// The page preview, when it stands in for the source (HTML,
    /// Markdown): Find searches the page (Python `_note_find_page`).
    fn page_find(&self) -> Option<Rc<WebKitPreview>> {
        if self.preview_on.get() && opens_full_width(&self.path_string()) {
            self.webview()
        } else {
            None
        }
    }

    /// Python `_note_page_find_js`: mark the matches in tabit's colours and
    /// count them "2/5". Where the page has no CSS highlights (or WebKit is
    /// older than 2.40), WebKit's own find runs from then on.
    fn page_find_run(&self, wv: &Rc<WebKitPreview>, needle: &str, step: i32) {
        let (case, word, hl) = self.find_flags();
        let args = serde_json::json!([needle, case, word, step, hl, PREVIEW_FIND_CSS]);
        let script = format!("{PREVIEW_FIND_JS}({args})");
        // the label lives until the answer comes, even if the tab closes
        let lbl = unsafe { tabit_vte::gtk::g_object_ref(self.status_lbl) } as usize;
        let (flag, wv2, text) = (Rc::clone(&self.page_find_js), Rc::clone(wv), needle.to_string());
        let ran = wv.evaluate_js(&script, "tabit-find", move |out| {
            let lbl = lbl as *mut c_void;
            match page_find_label(&text, out.as_deref()) {
                Some(shown) => set_label(lbl, &shown),
                None => {
                    flag.set(false);
                    if !text.is_empty() {
                        wv2.find(&text, step >= 0);
                    }
                }
            }
            unsafe { g_object_unref(lbl) };
        });
        if !ran {
            unsafe { g_object_unref(lbl as *mut c_void) };
            self.page_find_js.set(false);
            if !needle.is_empty() {
                wv.find(needle, step >= 0);
            }
        }
    }

    /// Typing or a box ticked: search from the selection's start.
    fn find_again(&self) {
        self.sync_search();
        if let Some(wv) = self.page_find() {
            // a page's marks are made once: make them again
            let needle = self.find_text();
            if self.page_find_js.get() {
                self.page_find_run(&wv, &needle, 0);
            } else {
                wv.find(&needle, true);
            }
            return;
        }
        unsafe {
            let mut s = GtkTextIter::default();
            let mut e = GtkTextIter::default();
            if gtk_text_buffer_get_selection_bounds(self.buffer, &mut s, &mut e) != 0 {
                gtk_text_buffer_place_cursor(self.buffer, &s);
            }
        }
        self.find_step(true);
    }

    /// The Preview / YAML Browser toggles follow what is shown.
    fn sync_toggles(&self) {
        self.syncing.set(true);
        for (b, on) in [(self.preview_btn, self.preview_on.get()), (self.yaml_btn, self.yaml_on.get())] {
            if !b.is_null() {
                unsafe { tabit_vte::gtk::gtk_toggle_button_set_active(b, on as c_int) };
            }
        }
        self.syncing.set(false);
    }

    pub fn find_next(&self) {
        self.find_step(true);
    }

    /// Find the previous match (Python `note_find_prev`), wrapping to the end.
    pub fn find_prev(&self) {
        self.find_step(false);
    }

    fn find_step(&self, forward: bool) {
        let needle = self.find_text();
        // A page preview standing in for the source searches the page.
        if let Some(wv) = self.page_find() {
            if self.page_find_js.get() {
                self.page_find_run(&wv, &needle, if forward { 1 } else { -1 });
            } else {
                wv.find(&needle, forward);
                if needle.is_empty() {
                    set_label(self.status_lbl, "");
                }
            }
            return;
        }
        if needle.is_empty() {
            // the search emptied: no count (Python `_update_note_search_status`)
            set_label(self.status_lbl, "");
            return;
        }
        let hay = self.text();
        let (case, word, _) = self.find_flags();
        unsafe {
            let mut s = GtkTextIter::default();
            let mut e = GtkTextIter::default();
            let (sel_start, sel_end) = if gtk_text_buffer_get_selection_bounds(self.buffer, &mut s, &mut e) != 0 {
                (gtk_text_iter_get_offset(&s), gtk_text_iter_get_offset(&e))
            } else {
                let mut cur = GtkTextIter::default();
                gtk_text_buffer_get_iter_at_mark(self.buffer, &mut cur, gtk_text_buffer_get_insert(self.buffer));
                let o = gtk_text_iter_get_offset(&cur);
                (o, o)
            };
            let all = crate::note_tools::all_matches(&hay, &needle, case, word);
            let Some((ms, me)) = crate::note_tools::find_match_opts(
                &hay,
                &needle,
                sel_start.max(0) as usize,
                sel_end.max(0) as usize,
                forward,
                case,
                word,
            ) else {
                set_label(self.status_lbl, tr("No matches"));
                return;
            };
            // Python `_update_note_search_status`: "2/5"
            set_label(self.status_lbl, &find_status(&needle, &all, Some((ms, me))));
            let mut it_s = GtkTextIter::default();
            let mut it_e = GtkTextIter::default();
            gtk_text_buffer_get_iter_at_offset(self.buffer, &mut it_s, ms as c_int);
            gtk_text_buffer_get_iter_at_offset(self.buffer, &mut it_e, me as c_int);
            // insert mark at the match end: the next search starts after it
            gtk_text_buffer_select_range(self.buffer, &it_e, &it_s);
            gtk_text_view_scroll_to_iter(self.editor, &mut it_s, 0.1, 0, 0.0, 0.0);
        }
    }

    /// Put the cursor on a 1-based line (Python `_note_goto_line`).
    pub fn goto_line(&self, line: u32) {
        unsafe {
            let mut it = GtkTextIter::default();
            gtk_text_buffer_get_iter_at_line(self.buffer, &mut it, line.saturating_sub(1) as c_int);
            gtk_text_buffer_place_cursor(self.buffer, &it);
            gtk_text_view_scroll_to_iter(self.editor, &mut it, 0.0, 1, 0.0, 0.3);
        }
    }

    /// Selection text and bounds, or the whole note (Python `_note_get_range`).
    fn get_range(&self) -> (String, GtkTextIter, GtkTextIter) {
        let mut s = GtkTextIter::default();
        let mut e = GtkTextIter::default();
        unsafe {
            if gtk_text_buffer_get_selection_bounds(self.buffer, &mut s, &mut e) == 0 {
                gtk_text_buffer_get_bounds(self.buffer, &mut s, &mut e);
            }
        }
        (self.text_between(&s, &e), s, e)
    }

    /// Replace the range as one undo step; a result too big for the editor
    /// is saved to a file and opened in $EDITOR instead.
    fn replace_range(&self, mut s: GtkTextIter, mut e: GtkTextIter, new_text: &str) {
        if result_too_big(new_text) {
            crate::app::glue::result_to_editor(new_text.to_string(), self.file_path.borrow().clone());
            return;
        }
        let cs = cstr(new_text);
        unsafe {
            gtk_text_buffer_begin_user_action(self.buffer);
            gtk_text_buffer_delete(self.buffer, &mut s, &mut e);
            gtk_text_buffer_insert(self.buffer, &mut s, cs.as_ptr(), -1);
            gtk_text_buffer_end_user_action(self.buffer);
        }
    }

    fn read_only(&self) -> bool {
        self.unloaded.is_some()
    }

    /// Python `_note_b64_encode`: selection, or the whole note.
    pub fn b64_encode(&self) {
        if self.read_only() {
            return;
        }
        let (text, s, e) = self.get_range();
        if text.is_empty() {
            return;
        }
        self.replace_range(s, e, &b64_encode(&text));
    }

    /// Python `_note_b64_decode`: wrapped Base64 is fine.
    pub fn b64_decode(&self) {
        if self.read_only() {
            return;
        }
        let (text, s, e) = self.get_range();
        if text.is_empty() {
            return;
        }
        match b64_decode(&text) {
            Ok(out) => self.replace_range(s, e, &out),
            Err(msg) => show_message(parent_win(), GTK_MESSAGE_ERROR, tr("Base64 decode failed"), Some(&msg)),
        }
    }

    /// Python `_note_json_format`: indent 2, key order kept. On an error
    /// the cursor goes where the parser stopped.
    pub fn json_format(&self) {
        if self.read_only() {
            return;
        }
        let (text, s, e) = self.get_range();
        if text.trim().is_empty() {
            return;
        }
        match json_format(&text) {
            Ok(out) => {
                self.replace_range(s, e, &out);
                // Python: the note is JSON now
                let lang = note_language_by_id("json");
                if !lang.is_null() {
                    self.set_language(lang);
                }
            }
            Err(err) => {
                unsafe {
                    let base = gtk_text_iter_get_offset(&s);
                    let mut it = GtkTextIter::default();
                    gtk_text_buffer_get_iter_at_offset(self.buffer, &mut it, base + err.pos as c_int);
                    gtk_text_buffer_place_cursor(self.buffer, &it);
                    gtk_text_view_scroll_to_iter(self.editor, &mut it, 0.1, 0, 0.0, 0.0);
                    gtk_widget_grab_focus(self.editor);
                }
                show_message(parent_win(), GTK_MESSAGE_ERROR, tr("Invalid JSON"), Some(&err.to_string()));
            }
        }
    }

    /// Run a note shortcut action on this note; false when it is not one.
    pub fn run_action(&self, act: &str) -> bool {
        match act {
            "note_b64_enc" => self.b64_encode(),
            "note_b64_dec" => self.b64_decode(),
            "note_json_fmt" => self.json_format(),
            "note_yaml_browser" => {
                self.toggle_yaml_browser();
            }
            "note_find_prev" => self.find_prev(),
            _ => return false,
        }
        true
    }

    fn show_menu(self: &Rc<Self>, ev: *mut c_void) {
        let menu = unsafe { gtk_menu_new() };
        let items: [MenuEntry; 4] = [
            (tr("Markdown Preview"), "note_preview", |n| {
                n.toggle_preview();
            }),
            (tr("Base64 Encode"), "note_b64_enc", NotePane::b64_encode),
            (tr("Base64 Decode"), "note_b64_dec", NotePane::b64_decode),
            (tr("JSON Format"), "note_json_fmt", NotePane::json_format),
        ];
        for (label, action, f) in items {
            // each item with its key from the current key map (Python)
            let cs = cstr(&menu_label(label, &crate::chrome::action_accel_label(action)));
            let item = unsafe { gtk_menu_item_new_with_label(cs.as_ptr()) };
            on_note(item, "activate", self, f);
            unsafe { gtk_menu_shell_append(menu, item) };
        }
        // free the menu after the chosen item's "activate" has run
        let addr = menu as usize;
        let mut freed = false;
        connect_void(menu, "deactivate", move || {
            if !std::mem::replace(&mut freed, true) {
                idle_add(move || unsafe { gtk_widget_destroy(addr as *mut c_void) });
            }
        });
        unsafe {
            gtk_widget_show_all(menu);
            gtk_menu_popup_at_pointer(menu, ev);
        }
    }

    /// Whether the buffer is empty for a preview that renders from it.
    fn empty_for_render(&self) -> bool {
        !is_binary_render(&self.path_string()) && self.text().trim().is_empty()
    }

    /// Python `_note_toggle_preview`.
    pub fn toggle_preview(&self) {
        if !WebKitPreview::is_available() {
            show_message(
                parent_win(),
                GTK_MESSAGE_WARNING,
                tr("Markdown preview needs WebKit2"),
                Some(&trf("Install gir1.2-webkit2-4.0 and python3-markdown.")),
            );
            return;
        }
        let next = !self.preview_on.get();
        if next && self.empty_for_render() {
            show_message(
                parent_win(),
                GTK_MESSAGE_WARNING,
                tr("Empty Note Content"),
                Some(tr("Cannot render Markdown preview for an empty note. Please type or paste some Markdown content first.")),
            );
            return;
        }
        self.set_preview(next);
    }

    /// Python `_note_set_preview`: a page, picture or Markdown file fills
    /// the tab; anything else splits it with the source on the left.
    pub fn set_preview(&self, on: bool) {
        if !WebKitPreview::is_available() {
            return;
        }
        if on && self.yaml_on.get() {
            self.yaml_on.set(false);
        }
        self.preview_on.set(on);
        self.sync_toggles();
        self.sync_visible(on);
        if on && opens_full_width(&self.path_string()) {
            if let Some(wv) = self.webview() {
                unsafe { gtk_widget_grab_focus(wv.widget()) };
            }
        } else {
            unsafe { gtk_widget_grab_focus(self.editor) };
        }
    }

    /// Python `_note_toggle_yaml_browser`: warns on empty text and on a
    /// syntax error (then shows the error page).
    pub fn toggle_yaml_browser(&self) -> bool {
        if !WebKitPreview::is_available() {
            show_message(
                parent_win(),
                GTK_MESSAGE_WARNING,
                tr("YAML browser needs WebKit2"),
                Some(&trf("Install gir1.2-webkit2-4.0.")),
            );
            return false;
        }
        let next = !self.yaml_on.get();
        if next {
            let text = self.text();
            if text.trim().is_empty() {
                show_message(
                    parent_win(),
                    GTK_MESSAGE_WARNING,
                    tr("Empty Note Content"),
                    Some(tr("Cannot render YAML tree for an empty note. Please type or paste YAML content first.")),
                );
                return false;
            }
            if let Err(e) = yaml_parse(&text) {
                show_message(
                    parent_win(),
                    GTK_MESSAGE_WARNING,
                    tr("Invalid YAML Syntax Warning"),
                    Some(&trf(format!(
                        "The note content contains invalid YAML syntax:\n\n{e}\n\nOpening tree browser with syntax error view."
                    ))),
                );
            }
        }
        self.set_yaml_browser(next);
        true
    }

    pub fn set_yaml_browser(&self, on: bool) {
        if !WebKitPreview::is_available() {
            return;
        }
        if on && self.preview_on.get() {
            self.preview_on.set(false);
        }
        self.yaml_on.set(on);
        self.sync_toggles();
        self.sync_visible(on);
        unsafe { gtk_widget_grab_focus(self.editor) };
    }

    /// Lazy-create WebKit2 preview ONLY while visible and a preview is on;
    /// destroy it completely when switching away (`0 MB` idle WebKit PSS).
    pub fn sync_visible(&self, visible: bool) {
        if visible && (self.preview_on.get() || self.yaml_on.get()) {
            if self.preview.borrow().is_none() {
                if let Some(wv) = WebKitPreview::new() {
                    container_clear(self.preview_box);
                    unsafe { gtk_box_pack_start(self.preview_box, wv.widget(), 1, 1, 0) };
                    *self.preview.borrow_mut() = Some(Rc::new(wv));
                }
            }
            unsafe {
                gtk_widget_set_no_show_all(self.preview_box, 0);
                gtk_widget_show_all(self.preview_box);
            }
            let full = self.preview_on.get() && opens_full_width(&self.path_string());
            unsafe {
                if full {
                    // no_show_all as well as hide: a later show_all on the
                    // page would otherwise put the source back
                    gtk_widget_set_no_show_all(self.source_sw, 1);
                    gtk_widget_hide(self.source_sw);
                } else {
                    gtk_widget_set_no_show_all(self.source_sw, 0);
                    gtk_widget_show_all(self.source_sw);
                    if !self.preview_pos_set.get() {
                        // the middle, the first time only: a user's drag stays
                        let w = gtk_widget_get_allocated_width(self.paned);
                        if w > 1 {
                            gtk_paned_set_position(self.paned, w / 2);
                            self.preview_pos_set.set(true);
                        }
                    }
                }
            }
            self.render_webview();
        } else {
            self.unload_webview();
        }
    }

    fn webview(&self) -> Option<Rc<WebKitPreview>> {
        self.preview.borrow().as_ref().map(Rc::clone)
    }

    fn unload_webview(&self) {
        container_clear(self.preview_box);
        let old = self.preview.borrow_mut().take();
        drop(old); // destroyed with no borrow held
        unsafe {
            gtk_widget_set_no_show_all(self.preview_box, 1);
            gtk_widget_hide(self.preview_box);
            gtk_widget_set_no_show_all(self.source_sw, 0);
            gtk_widget_show_all(self.source_sw);
        }
    }

    fn render_webview(&self) {
        if self.yaml_on.get() {
            self.render_yaml();
        } else if self.preview_on.get() {
            self.render_preview();
        }
    }

    /// Python `_note_render_preview`. Scripts stay on for an HTML page (a
    /// real report needs them) but may not read the disk; Markdown runs no
    /// page script at all.
    fn render_preview(&self) {
        let path = self.path_string();
        let page = is_browser_page(&path);
        let Some(wv) = self.webview() else {
            return;
        };
        wv.set_page_policy(page, false);
        if page && !has_source(&path) {
            // an image or a PDF has nothing in the buffer to render from
            if let Some(uri) = filename_to_uri(&path) {
                wv.load_uri(&uri);
            }
            return;
        }
        let text = self.text();
        let doc = if page { text } else { md_to_html(&text) };
        let base = match Path::new(&path).parent() {
            Some(dir) if !path.is_empty() => format!("file://{}/", dir.display()),
            _ => "file:///".to_string(),
        };
        wv.load_html(&doc, Some(&base));
    }

    /// Python `_note_render_yaml`: the tree reads no file.
    fn render_yaml(&self) {
        let Some(wv) = self.webview() else {
            return;
        };
        wv.set_page_policy(true, false);
        wv.load_html(&yaml_browser_doc(&self.text()), Some("file:///"));
    }
}

/// Write `data` to `path` through a temp file and a rename, so a crash or a
/// full disk never leaves the note cut short. A symlink is followed (its
/// target is replaced), and an old file keeps its permissions.
pub fn write_text_atomic(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "note".to_string());
    let tmp = target.with_file_name(format!(".{name}.tabit-save.{}", std::process::id()));
    let mut first = match fs::File::create(&tmp) {
        Ok(f) => Some(f),
        // a folder we may not add files to, but the note itself is writable
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => return fs::write(&target, data),
        Err(e) => return Err(e),
    };
    let res = (|| {
        let mut f = first.take().expect("temp file");
        if let Ok(meta) = fs::metadata(&target) {
            let _ = f.set_permissions(meta.permissions());
        }
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, &target)
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}

impl Drop for NotePane {
    fn drop(&mut self) {
        let old = self.preview.borrow_mut().take();
        drop(old);
        if !self.container.is_null() {
            unsafe {
                gtk_widget_destroy(self.container);
                g_object_unref(self.container);
            }
            self.container = ptr::null_mut();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "tabit-note-{label}-{}-{}",
            std::process::id(),
            crate::session::generate_tab_id()
        ));
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn atomic_note_save_keeps_mode_and_follows_symlink() {
        use std::os::unix::fs::PermissionsExt;
        let d = temp_dir("save");
        let real = d.join("real.md");
        fs::write(&real, "old").unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o640)).unwrap();
        let link = d.join("link.md");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        write_text_atomic(&link, b"new text").unwrap();
        assert_eq!(fs::read_to_string(&real).unwrap(), "new text");
        assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert_eq!(fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o640);
        // no temp file left behind
        assert_eq!(fs::read_dir(&d).unwrap().count(), 2);
        let fresh = d.join("sub-new.md");
        write_text_atomic(&fresh, b"x").unwrap();
        assert_eq!(fs::read_to_string(&fresh).unwrap(), "x");
        let _ = fs::remove_dir_all(&d);
    }

    /// GTK may only be used from one thread at a time, and test threads
    /// run in parallel, so every widget check runs here, in order.
    #[test]
    fn note_pane_widget_checks() {
        // needs a display; skip quietly in a headless run
        if !tabit_vte::init_gtk_for_test() {
            return;
        }
        note_pane_is_freed_when_the_tab_drops_it();
        unloaded_and_binary_notes_are_never_written_back();
        transforms_replace_the_selection_or_whole_note();
        find_prev_and_next_walk_matches();
        set_wrap_rewraps_an_open_note();
        terminal_links_and_webkit_smoke();
        a_loaded_file_is_not_undoable();
        heavy_notes_lose_colours_until_they_shrink();
        language_follows_save_as_and_json_format();
        find_count_label_follows_python();
    }

    #[test]
    fn heavy_note_limits_match_python() {
        assert!(!note_is_heavy(""));
        assert!(!note_is_heavy(&"a\n".repeat(1000)));
        // 200,000 characters, counted as characters, not bytes
        assert!(!note_is_heavy(&"é\n".repeat(99_999)));
        assert!(note_is_heavy(&"é\n".repeat(100_000)));
        // one line of 8,000 characters is enough
        assert!(!note_is_heavy(&format!("x\n{}\ny", "z".repeat(7_999))));
        assert!(note_is_heavy(&format!("x\n{}\ny", "z".repeat(8_000))));
    }

    #[test]
    fn find_status_text_matches_python() {
        let all = [(0, 2), (5, 7), (10, 12)];
        assert_eq!(find_status("", &all, None), "");
        assert_eq!(find_status("ab", &[], None), "No matches");
        assert_eq!(find_status("ab", &all, None), "3 matches");
        assert_eq!(find_status("ab", &all, Some((5, 7))), "2/3");
        // a selection that is not exactly a match only counts
        assert_eq!(find_status("ab", &all, Some((5, 6))), "3 matches");
    }

    #[test]
    fn page_find_answers_become_labels() {
        assert_eq!(page_find_label("word", Some("2/4")).as_deref(), Some("2/4"));
        assert_eq!(page_find_label("word", Some("0")).as_deref(), Some("No matches"));
        // an emptied search only clears the marks
        assert_eq!(page_find_label("", Some("0")).as_deref(), Some(""));
        // no CSS highlights, or a script error: WebKit's find takes over
        assert_eq!(page_find_label("word", Some("nohl")), None);
        assert_eq!(page_find_label("word", None), None);
    }

    #[test]
    fn menu_labels_show_their_keys() {
        assert_eq!(menu_label("JSON Format", "Ctrl+Shift+J"), "JSON Format    Ctrl+Shift+J");
        assert_eq!(menu_label("JSON Format", ""), "JSON Format");
    }

    fn buffer_lang(n: &NotePane) -> *mut c_void {
        note_buffer_language(n.buffer)
    }

    fn a_loaded_file_is_not_undoable() {
        let d = temp_dir("undo");
        let f = d.join("a.txt");
        fs::write(&f, "hello").unwrap();
        let n = NotePane::new(Some(f), true, false);
        if !n.is_src {
            return; // a plain GtkTextView has no undo at all
        }
        emit_signal(n.editor, "undo");
        assert_eq!(n.text(), "hello", "Ctrl+Z right after opening emptied the note");
        // an edit is still undoable, back to the loaded text only
        // (set_text is two steps: delete, then insert)
        n.set_text("edited");
        for _ in 0..3 {
            emit_signal(n.editor, "undo");
        }
        assert_eq!(n.text(), "hello");
        // decoded content loads the same way
        n.load_text("decoded");
        emit_signal(n.editor, "undo");
        assert_eq!(n.text(), "decoded");
        let _ = fs::remove_dir_all(&d);
    }

    fn heavy_notes_lose_colours_until_they_shrink() {
        let d = temp_dir("heavy");
        let f = d.join("a.py");
        fs::write(&f, "x = 1\n").unwrap();
        let n = NotePane::new(Some(f), true, false);
        if !n.is_src {
            return;
        }
        let py = note_guess_language("a.py");
        assert!(!py.is_null());
        assert_eq!(buffer_lang(&n), py);
        // a long line (a big paste): colours off
        n.set_text(&format!("x = '{}'\n", "q".repeat(NOTE_LONG_LINE)));
        n.tune_perf();
        assert!(n.heavy.get() && buffer_lang(&n).is_null());
        // shrunk again: the language comes back
        n.set_text("x = 2\n");
        n.tune_perf();
        assert!(!n.heavy.get());
        assert_eq!(buffer_lang(&n), py);
        // a file heavy at open starts with no colours
        let big = d.join("big.py");
        fs::write(&big, "y\n".repeat(NOTE_BIG_CHARS / 2)).unwrap();
        let n2 = NotePane::new(Some(big), true, false);
        assert!(n2.heavy.get() && buffer_lang(&n2).is_null());
        let _ = fs::remove_dir_all(&d);
    }

    fn language_follows_save_as_and_json_format() {
        let d = temp_dir("lang");
        let n = NotePane::new(None, true, false);
        if !n.is_src {
            return;
        }
        n.set_text("print(1)\n");
        assert!(n.save_to_new_path(d.join("x.py")));
        assert_eq!(buffer_lang(&n), note_guess_language("x.py"));
        n.set_text("[1,2]");
        n.json_format();
        assert_eq!(buffer_lang(&n), note_language_by_id("json"));
        let _ = fs::remove_dir_all(&d);
    }

    fn find_count_label_follows_python() {
        let label = |n: &NotePane| unsafe { ptr_to_string(tabit_vte::gtk::gtk_label_get_text(n.status_lbl)) };
        let n = NotePane::new(None, true, false);
        n.set_text("ab x ab y AB");
        unsafe { gtk_entry_set_text(n.find_entry, cstr("ab").as_ptr()) };
        n.refresh_find_status();
        assert_eq!(label(&n), "3 matches");
        n.find_next();
        assert_eq!(label(&n), "1/3");
        n.find_next();
        assert_eq!(label(&n), "2/3");
        // emptying the search clears the count
        unsafe { gtk_entry_set_text(n.find_entry, cstr("").as_ptr()) };
        n.find_again();
        assert_eq!(label(&n), "");
        n.show_find();
        n.close_find();
    }

    fn set_wrap_rewraps_an_open_note() {
        extern "C" {
            fn gtk_text_view_get_wrap_mode(v: *mut c_void) -> c_int;
        }
        let n = NotePane::new(None, true, false);
        assert_eq!(unsafe { gtk_text_view_get_wrap_mode(n.editor) }, GTK_WRAP_WORD_CHAR as c_int);
        n.set_wrap(false);
        assert_eq!(unsafe { gtk_text_view_get_wrap_mode(n.editor) }, GTK_WRAP_NONE as c_int);
        n.set_wrap(true);
        assert_eq!(unsafe { gtk_text_view_get_wrap_mode(n.editor) }, GTK_WRAP_WORD_CHAR as c_int);
        // the font call runs on a live editor
        n.set_font("DejaVu Sans Mono", 14);
    }

    #[test]
    fn note_font_follows_the_terminal_font() {
        let mut s = Map::new();
        assert_eq!(note_font(&s), ("Monospace".to_string(), 12));
        s.insert("term_font".into(), serde_json::json!("Fira Code"));
        s.insert("term_font_size".into(), serde_json::json!(15));
        assert_eq!(note_font(&s), ("Fira Code".to_string(), 15));
        // a size Python saved as a float
        s.insert("term_font_size".into(), serde_json::json!(13.0));
        assert_eq!(note_font(&s), ("Fira Code".to_string(), 13));
    }

    fn terminal_links_and_webkit_smoke() {
        // the link matchers are really added, and attach/drop is clean
        let term = Rc::new(tabit_vte::VteTerminal::new());
        term.match_add_link_regexes();
        assert!(term.path_tag() >= 0);
        crate::term_menu::attach(&term, Rc::new(|_: &str, _: bool| {}));
        let weak = Rc::downgrade(&term);
        drop(term);
        assert!(weak.upgrade().is_none(), "a terminal signal closure holds the terminal");
        // the optional WebKit calls run (a missing symbol is a silent no-op)
        if let Some(wv) = WebKitPreview::new() {
            wv.set_page_policy(false, false);
            wv.load_html("<p>hello</p>", Some("file:///"));
            wv.find("hello", true);
            wv.find("hello", false);
            wv.find("", true);
        }
        // a note with the preview on renders and unloads without a borrow panic
        let d = temp_dir("pv");
        let md = d.join("r.md");
        fs::write(&md, "# t\n").unwrap();
        let n = NotePane::new(Some(md), true, true);
        // saved with Preview on: it reopens with Preview on
        assert_eq!(n.preview_on.get(), WebKitPreview::is_available());
        n.sync_visible(true);
        n.set_preview(false);
        n.set_yaml_browser(true);
        n.sync_visible(false);
        let _ = fs::remove_dir_all(&d);
    }

    fn note_pane_is_freed_when_the_tab_drops_it() {
        let note = NotePane::new(None, true, false);
        let weak = Rc::downgrade(&note);
        drop(note);
        assert!(weak.upgrade().is_none(), "a signal closure still holds the NotePane");
    }

    fn unloaded_and_binary_notes_are_never_written_back() {
        let d = temp_dir("guard");
        // too big: kept unread, read-only, and save leaves the file alone
        let big = d.join("big.txt");
        let body = "q".repeat(crate::note_tools::NOTE_MAX_OPEN_LINE + 10);
        fs::write(&big, &body).unwrap();
        let n = NotePane::new(Some(big.clone()), true, false);
        assert_eq!(n.unloaded, Some("too big to open here"));
        assert!(n.text().is_empty());
        assert!(n.save());
        assert_eq!(fs::read_to_string(&big).unwrap(), body);
        // a missing file stays missing
        let gone = d.join("gone.md");
        let n2 = NotePane::new(Some(gone.clone()), true, false);
        assert_eq!(n2.unloaded, Some("missing"));
        n2.save();
        assert!(!gone.exists());
        // saved with Preview on: a file not loaded has nothing to show
        assert!(!NotePane::new(Some(gone.clone()), true, true).preview_on.get());
        // an image has no text; saving must not replace it
        let png = d.join("a.png");
        fs::write(&png, b"\x89PNG\r\n").unwrap();
        let n3 = NotePane::new(Some(png.clone()), true, false);
        assert!(n3.unloaded.is_none() && n3.text().is_empty());
        n3.save();
        assert_eq!(fs::read(&png).unwrap(), b"\x89PNG\r\n");
        // a non-UTF-8 byte still loads the rest of the text
        let lat = d.join("latin1.txt");
        fs::write(&lat, b"caf\xe9 ok").unwrap();
        let n4 = NotePane::new(Some(lat), true, false);
        assert!(n4.text().ends_with(" ok"));
        let _ = fs::remove_dir_all(&d);
    }

    fn transforms_replace_the_selection_or_whole_note() {
        let n = NotePane::new(None, true, false);
        n.set_text("{\"b\":1,\"a\":2}");
        n.json_format();
        assert_eq!(n.text(), "{\n  \"b\": 1,\n  \"a\": 2\n}");
        n.set_text("hello");
        n.b64_encode();
        assert_eq!(n.text(), "aGVsbG8=");
        n.b64_decode();
        assert_eq!(n.text(), "hello");
        assert!(n.run_action("note_find_prev"));
        assert!(!n.run_action("not_a_note_action"));
    }

    fn find_prev_and_next_walk_matches() {
        let n = NotePane::new(None, true, false);
        n.set_text("ab x ab y AB");
        let cs = cstr("ab");
        unsafe { gtk_entry_set_text(n.find_entry, cs.as_ptr()) };
        let sel = |n: &NotePane| unsafe {
            let mut s = GtkTextIter::default();
            let mut e = GtkTextIter::default();
            gtk_text_buffer_get_selection_bounds(n.buffer, &mut s, &mut e);
            (gtk_text_iter_get_offset(&s), gtk_text_iter_get_offset(&e))
        };
        // set_text leaves the cursor at the end: next wraps to the top
        n.find_next();
        assert_eq!(sel(&n), (0, 2));
        n.find_next();
        assert_eq!(sel(&n), (5, 7));
        n.find_prev();
        assert_eq!(sel(&n), (0, 2));
        n.find_prev();
        assert_eq!(sel(&n), (10, 12));
    }
}
