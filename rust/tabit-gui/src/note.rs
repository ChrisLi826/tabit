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
use tabit_vte::optional::{new_note_editor_widget, WebKitPreview};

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
}

/// The note font from settings: the terminal font family and size
/// (Python `term_font` / `term_font_size`, "Monospace" 12 by default).
pub fn note_font(s: &Map<String, Value>) -> (String, i64) {
    let family = s.get("term_font").and_then(|v| v.as_str()).unwrap_or("Monospace");
    // Python may save the size as a float (12.0)
    let size = s.get("term_font_size").and_then(|v| v.as_f64()).map(|f| f.round() as i64).unwrap_or(12);
    (family.to_string(), size)
}

/// A note menu entry: label and the NotePane method it runs.
type MenuEntry = (&'static str, fn(&NotePane));

/// The main window, for dialogs; NULL before it exists.
fn parent_win() -> *mut c_void {
    crate::app::main_window().unwrap_or(ptr::null_mut())
}

fn set_label(lbl: *mut c_void, text: &str) {
    let cs = cstr(text);
    unsafe { gtk_label_set_text(lbl, cs.as_ptr()) };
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
        let acc = |action: &str| crate::chrome::action_accel_label(action);
        let with_key = |text: &str, action: &str| {
            let a = acc(action);
            if a.is_empty() { (text.to_string(), text.to_string()) } else { (format!("{text}  ({a})"), format!("{text} — {a}")) }
        };
        let tool = |text: &str, action: &str, tip: &str, toggle: bool| {
            let (label, tip_k) = with_key(text, action);
            let b = unsafe {
                if toggle {
                    tabit_vte::gtk::gtk_toggle_button_new_with_label(cstr(&label).as_ptr())
                } else {
                    gtk_button_new_with_label(cstr(&label).as_ptr())
                }
            };
            let tip = if tip.is_empty() { tip_k } else { format!("{tip}{}", tip_k.strip_prefix(text).unwrap_or("")) };
            unsafe {
                tabit_vte::gtk::gtk_widget_set_tooltip_text(b, cstr(&tip).as_ptr());
                gtk_box_pack_start(tools, b, 0, 0, 0);
            }
            b
        };
        let has_web = WebKitPreview::is_available();
        let preview_btn = if has_web { tool("Preview", "note_preview", "Markdown preview", true) } else { ptr::null_mut() };
        let yaml_btn = if has_web { tool("YAML Browser", "note_yaml_browser", "YAML interactive tree browser", true) } else { ptr::null_mut() };
        let b64e_btn = tool("Base64 Enc", "note_b64_enc", "", false);
        let b64d_btn = tool("Base64 Dec", "note_b64_dec", "", false);
        let json_btn = tool("JSON Format", "note_json_fmt", "", false);
        let find_btn = tool("Find", "note_find", "Search the note", false);
        let tip = unsafe { gtk_label_new(cstr("  (selection, or whole note if none)").as_ptr()) };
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
            gtk_entry_set_placeholder_text(find_entry, cstr("Search note...").as_ptr());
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
        let icon_btn = |name: &std::ffi::CStr, tip: &str| unsafe {
            let b = crate::chrome::ffi::gtk_button_new_from_icon_name(name.as_ptr(), crate::chrome::ffi::GTK_ICON_SIZE_BUTTON);
            tabit_vte::gtk::gtk_widget_set_tooltip_text(b, cstr(tip).as_ptr());
            b
        };
        let find_prev_btn = icon_btn(c"go-up-symbolic", "Previous occurrence");
        let find_next_btn = icon_btn(c"go-down-symbolic", "Next occurrence");
        let chk = |l: &str| unsafe { tabit_vte::gtk::gtk_check_button_new_with_label(cstr(l).as_ptr()) };
        let (chk_case, chk_word, chk_hl) = (chk("Match Case"), chk("Whole Word"), chk("Highlight"));
        unsafe {
            tabit_vte::gtk::gtk_toggle_button_set_active(chk_hl, 1);
            tabit_vte::gtk::gtk_widget_set_tooltip_text(chk_hl, cstr("Highlight all matches").as_ptr());
        }
        let find_close_btn = icon_btn(c"window-close-symbolic", "Close search");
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

        let (editor, _is_src_view) = new_note_editor_widget();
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
                        let text = String::from_utf8_lossy(&raw);
                        note.set_text(&text);
                        // syntax colours, unless the note is huge (Python
                        // `_note_tune_perf`, NOTE_BIG_CHARS)
                        if text.chars().count() <= 200_000 {
                            tabit_vte::optional::note_editor_set_language(editor, &p.to_string_lossy());
                        }
                    }
                    Err(e) => set_label(status_lbl, &format!("open failed: {e}")),
                }
            }
            note.set_modified(false);
        }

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
                show_message(parent_win(), GTK_MESSAGE_ERROR, "Could not save", Some(&e.to_string()));
                false
            }
        }
    }

    /// Save an untitled note: a non-blocking chooser, then write and tell
    /// the app the tab now belongs to that file.
    fn save_as(&self) {
        let ch = new_file_chooser(parent_win(), "Save note", GTK_FILE_CHOOSER_ACTION_SAVE, "Save");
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
    }

    /// Close the find bar (Esc or its close button), back to the editor.
    pub fn close_find(&self) {
        unsafe {
            gtk_widget_set_no_show_all(self.find_bar, 1);
            gtk_widget_hide(self.find_bar);
            set_label(self.status_lbl, "");
            gtk_widget_grab_focus(self.editor);
        }
    }

    /// Typing or a box ticked: search from the selection's start.
    fn find_again(&self) {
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
        let needle = unsafe { ptr_to_string(gtk_entry_get_text(self.find_entry)) };
        if needle.is_empty() {
            return;
        }
        // A page preview standing in for the source searches the page.
        if self.preview_on.get() && opens_full_width(&self.path_string()) {
            if let Some(wv) = self.webview() {
                wv.find(&needle, forward);
                return;
            }
        }
        let hay = self.text();
        let on = |w: *mut c_void| unsafe { tabit_vte::gtk::gtk_toggle_button_get_active(w) } != 0;
        let (case, word) = (on(self.find_opts[0]), on(self.find_opts[1]));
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
                set_label(self.status_lbl, "No matches");
                return;
            };
            // Python `_update_note_search_status`: "2/5"
            let pos = all.iter().position(|m| m.0 == ms).map(|i| i + 1).unwrap_or(0);
            set_label(self.status_lbl, &format!("{pos}/{}", all.len()));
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
            Err(msg) => show_message(parent_win(), GTK_MESSAGE_ERROR, "Base64 decode failed", Some(&msg)),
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
            Ok(out) => self.replace_range(s, e, &out),
            Err(err) => {
                unsafe {
                    let base = gtk_text_iter_get_offset(&s);
                    let mut it = GtkTextIter::default();
                    gtk_text_buffer_get_iter_at_offset(self.buffer, &mut it, base + err.pos as c_int);
                    gtk_text_buffer_place_cursor(self.buffer, &it);
                    gtk_text_view_scroll_to_iter(self.editor, &mut it, 0.1, 0, 0.0, 0.0);
                    gtk_widget_grab_focus(self.editor);
                }
                show_message(parent_win(), GTK_MESSAGE_ERROR, "Invalid JSON", Some(&err.to_string()));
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
            ("Markdown Preview", |n| {
                n.toggle_preview();
            }),
            ("Base64 Encode", NotePane::b64_encode),
            ("Base64 Decode", NotePane::b64_decode),
            ("JSON Format", NotePane::json_format),
        ];
        for (label, f) in items {
            let cs = cstr(label);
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
                "Markdown preview needs WebKit2",
                Some("Install gir1.2-webkit2-4.0 and python3-markdown."),
            );
            return;
        }
        let next = !self.preview_on.get();
        if next && self.empty_for_render() {
            show_message(
                parent_win(),
                GTK_MESSAGE_WARNING,
                "Empty Note Content",
                Some("Cannot render Markdown preview for an empty note. Please type or paste some Markdown content first."),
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
                "YAML browser needs WebKit2",
                Some("Install gir1.2-webkit2-4.0."),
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
                    "Empty Note Content",
                    Some("Cannot render YAML tree for an empty note. Please type or paste YAML content first."),
                );
                return false;
            }
            if let Err(e) = yaml_parse(&text) {
                show_message(
                    parent_win(),
                    GTK_MESSAGE_WARNING,
                    "Invalid YAML Syntax Warning",
                    Some(&format!(
                        "The note content contains invalid YAML syntax:\n\n{e}\n\nOpening tree browser with syntax error view."
                    )),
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
        if !tabit_vte::init_gtk() {
            return;
        }
        note_pane_is_freed_when_the_tab_drops_it();
        unloaded_and_binary_notes_are_never_written_back();
        transforms_replace_the_selection_or_whole_note();
        find_prev_and_next_walk_matches();
        set_wrap_rewraps_an_open_note();
        terminal_links_and_webkit_smoke();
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
