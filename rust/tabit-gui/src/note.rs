//! Note tab widget: optional GtkSourceView 4 / GtkTextView editor,
//! inline Find bar, Ctrl+S file save, and lazy WebKit2 Markdown/YAML preview.

use libc::{c_int, c_void};
use std::cell::{Cell, RefCell};
use std::fs;
use std::path::PathBuf;
use std::ptr;
use std::rc::Rc;
use tabit_vte::events::{connect_void, timeout_add};
use tabit_vte::gtk::{
    add_class, container_clear, cstr, g_free, g_object_ref_sink, g_object_unref, gtk_box_new,
    gtk_box_pack_start, gtk_button_new_with_label, gtk_button_set_label, gtk_entry_get_text,
    gtk_entry_new, gtk_entry_set_placeholder_text, gtk_label_new, gtk_label_set_text,
    gtk_paned_new, gtk_paned_pack1, gtk_paned_pack2, gtk_scrolled_window_new,
    gtk_scrolled_window_set_policy, gtk_text_buffer_get_bounds, gtk_text_buffer_get_insert,
    gtk_text_buffer_get_iter_at_mark, gtk_text_buffer_get_modified, gtk_text_buffer_get_start_iter,
    gtk_text_buffer_get_text, gtk_text_buffer_select_range, gtk_text_buffer_set_modified,
    gtk_text_buffer_set_text, gtk_text_iter_forward_search, gtk_text_view_scroll_to_iter,
    gtk_text_view_set_monospace, gtk_text_view_set_wrap_mode, gtk_widget_destroy,
    gtk_widget_grab_focus, gtk_widget_hide, gtk_widget_set_hexpand, gtk_widget_set_no_show_all,
    gtk_widget_set_size_request, gtk_widget_set_vexpand, gtk_widget_show_all,
    ptr_to_string, GtkTextIter, GTK_ORIENTATION_HORIZONTAL, GTK_ORIENTATION_VERTICAL,
    GTK_POLICY_AUTOMATIC, GTK_WRAP_NONE, GTK_WRAP_WORD_CHAR,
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
    pub preview: RefCell<Option<WebKitPreview>>,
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

        let toolbar = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 4) };
        add_class(toolbar, "note-tools");
        let cs_save = cstr("Save");
        let cs_wrap = cstr("Wrap");
        let cs_find = cstr("Find");
        let cs_prev = cstr(if initial_preview {
            "Hide Preview"
        } else {
            "Preview"
        });
        let save_btn = unsafe { gtk_button_new_with_label(cs_save.as_ptr()) };
        let wrap_btn = unsafe { gtk_button_new_with_label(cs_wrap.as_ptr()) };
        let find_btn = unsafe { gtk_button_new_with_label(cs_find.as_ptr()) };
        let preview_btn = unsafe { gtk_button_new_with_label(cs_prev.as_ptr()) };
        let cs_empty = cstr("");
        let status_lbl = unsafe { gtk_label_new(cs_empty.as_ptr()) };

        unsafe {
            gtk_box_pack_start(toolbar, save_btn, 0, 0, 0);
            gtk_box_pack_start(toolbar, wrap_btn, 0, 0, 0);
            gtk_box_pack_start(toolbar, find_btn, 0, 0, 0);
            gtk_box_pack_start(toolbar, preview_btn, 0, 0, 0);
            gtk_box_pack_start(toolbar, status_lbl, 1, 1, 4);
            gtk_box_pack_start(container, toolbar, 0, 0, 0);
        }

        // Inline Find bar (hidden until Ctrl+F or Find button clicked)
        let find_bar = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 4) };
        add_class(find_bar, "find-bar");
        let find_entry = unsafe { gtk_entry_new() };
        let cs_ph = cstr("Find in note...");
        unsafe { gtk_entry_set_placeholder_text(find_entry, cs_ph.as_ptr()) };
        let cs_next = cstr("Next");
        let find_next_btn = unsafe { gtk_button_new_with_label(cs_next.as_ptr()) };
        let cs_close = cstr("x");
        let find_close_btn = unsafe { gtk_button_new_with_label(cs_close.as_ptr()) };
        unsafe {
            gtk_box_pack_start(find_bar, find_entry, 1, 1, 0);
            gtk_box_pack_start(find_bar, find_next_btn, 0, 0, 0);
            gtk_box_pack_start(find_bar, find_close_btn, 0, 0, 0);
            gtk_widget_set_no_show_all(find_bar, 1);
            gtk_widget_hide(find_bar);
            gtk_box_pack_start(container, find_bar, 0, 0, 0);
        }

        let (editor, _is_src_view) = new_note_editor_widget();
        let buffer = unsafe {
            gtk_text_view_set_monospace(editor, 1);
            gtk_text_view_set_wrap_mode(
                editor,
                if wrap {
                    GTK_WRAP_WORD_CHAR
                } else {
                    GTK_WRAP_NONE
                },
            );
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
        }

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
            preview_on: Cell::new(initial_preview && WebKitPreview::is_available()),
            preview: RefCell::new(None),
        });

        if let Some(p) = initial_path {
            if let Ok(raw) = fs::read_to_string(&p) {
                note.set_text(&raw);
                note.set_modified(false);
            }
        }

        // Wire toolbar signals
        let n_save = Rc::clone(&note);
        connect_void(save_btn, "clicked", move || {
            n_save.save();
        });

        let wrap_state = Rc::new(Cell::new(wrap));
        let ed_wrap = editor;
        connect_void(wrap_btn, "clicked", move || {
            let next = !wrap_state.get();
            wrap_state.set(next);
            unsafe {
                gtk_text_view_set_wrap_mode(
                    ed_wrap,
                    if next {
                        GTK_WRAP_WORD_CHAR
                    } else {
                        GTK_WRAP_NONE
                    },
                );
            }
        });

        let n_find = Rc::clone(&note);
        connect_void(find_btn, "clicked", move || {
            n_find.show_find();
        });
        let n_fnext = Rc::clone(&note);
        connect_void(find_next_btn, "clicked", move || {
            n_fnext.find_next();
        });
        let n_fact = Rc::clone(&note);
        connect_void(find_entry, "activate", move || {
            n_fact.find_next();
        });
        let n_fhide = Rc::clone(&note);
        connect_void(find_close_btn, "clicked", move || unsafe {
            gtk_widget_hide(n_fhide.find_bar);
            gtk_widget_grab_focus(n_fhide.editor);
        });

        let n_prev = Rc::clone(&note);
        connect_void(preview_btn, "clicked", move || {
            n_prev.toggle_preview();
        });

        // Lazy live refresh of Markdown preview only while WebKit view is open
        let n_chg = Rc::clone(&note);
        let refresh_pending = Rc::new(Cell::new(false));
        connect_void(buffer, "changed", move || {
            if !n_chg.preview_on.get() || refresh_pending.get() {
                return;
            }
            refresh_pending.set(true);
            let n2 = Rc::clone(&n_chg);
            let flag = Rc::clone(&refresh_pending);
            timeout_add(250, move || {
                flag.set(false);
                if n2.preview_on.get() {
                    n2.render_preview();
                }
                false
            });
        });

        if let Some(ref p) = *note.file_path.borrow() {
            let cs = cstr(&format!(
                "{}{}",
                p.display(),
                if note.is_modified() { " *" } else { "" }
            ));
            unsafe { gtk_label_set_text(note.status_lbl, cs.as_ptr()) };
        }
        note
    }

    pub fn text(&self) -> String {
        unsafe {
            let mut start = GtkTextIter::default();
            let mut end = GtkTextIter::default();
            gtk_text_buffer_get_bounds(self.buffer, &mut start, &mut end);
            let raw = gtk_text_buffer_get_text(self.buffer, &start, &end, 1);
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

    pub fn save(&self) -> bool {
        let Some(ref p) = *self.file_path.borrow() else {
            let cs = cstr("No file path assigned");
            unsafe { gtk_label_set_text(self.status_lbl, cs.as_ptr()) };
            return false;
        };
        if let Some(parent) = p.parent() {
            let _ = fs::create_dir_all(parent);
        }
        match fs::write(p, self.text().as_bytes()) {
            Ok(()) => {
                self.set_modified(false);
                let cs = cstr("Saved");
                unsafe { gtk_label_set_text(self.status_lbl, cs.as_ptr()) };
                true
            }
            Err(e) => {
                let cs = cstr(&format!("Save error: {e}"));
                unsafe { gtk_label_set_text(self.status_lbl, cs.as_ptr()) };
                false
            }
        }
    }

    pub fn show_find(&self) {
        unsafe {
            gtk_widget_show_all(self.find_bar);
            gtk_widget_grab_focus(self.find_entry);
        }
    }

    pub fn find_next(&self) {
        let needle = unsafe { ptr_to_string(gtk_entry_get_text(self.find_entry)) };
        if needle.is_empty() {
            return;
        }
        let cs = cstr(&needle);
        unsafe {
            let mark = gtk_text_buffer_get_insert(self.buffer);
            let mut cur = GtkTextIter::default();
            gtk_text_buffer_get_iter_at_mark(self.buffer, &mut cur, mark);
            let mut ms = GtkTextIter::default();
            let mut me = GtkTextIter::default();
            let mut hit = gtk_text_iter_forward_search(
                &cur,
                cs.as_ptr(),
                1, // GTK_TEXT_SEARCH_CASE_INSENSITIVE? Wait: 1 is VISIBLE_ONLY, 2 is TEXT_ONLY, 4 is CASE_INSENSITIVE
                &mut ms,
                &mut me,
                ptr::null(),
            );
            if hit == 0 {
                gtk_text_buffer_get_start_iter(self.buffer, &mut cur);
                hit = gtk_text_iter_forward_search(&cur, cs.as_ptr(), 4, &mut ms, &mut me, ptr::null());
            }
            if hit != 0 {
                gtk_text_buffer_select_range(self.buffer, &ms, &me);
                gtk_text_view_scroll_to_iter(self.editor, &mut ms, 0.1, 0, 0.0, 0.0);
            }
        }
    }

    pub fn toggle_preview(&self) {
        if !WebKitPreview::is_available() {
            let cs = cstr("WebKit2 not installed");
            unsafe { gtk_label_set_text(self.status_lbl, cs.as_ptr()) };
            return;
        }
        let next = !self.preview_on.get();
        self.preview_on.set(next);
        let lbl = cstr(if next { "Hide Preview" } else { "Preview" });
        unsafe { gtk_button_set_label(self.preview_btn, lbl.as_ptr()) };
        if next {
            self.sync_visible(true);
        } else {
            self.unload_webview();
        }
    }

    /// Lazy-create WebKit2 preview ONLY while visible and preview_on is true;
    /// destroy it completely when switching away (`0 MB` idle WebKit PSS).
    pub fn sync_visible(&self, visible: bool) {
        if visible && self.preview_on.get() {
            if self.preview.borrow().is_none() {
                if let Some(wv) = WebKitPreview::new() {
                    container_clear(self.preview_box);
                    unsafe {
                        gtk_box_pack_start(self.preview_box, wv.widget(), 1, 1, 0);
                        gtk_widget_show_all(self.preview_box);
                    }
                    *self.preview.borrow_mut() = Some(wv);
                }
            }
            self.render_preview();
        } else {
            self.unload_webview();
        }
    }

    fn unload_webview(&self) {
        container_clear(self.preview_box);
        *self.preview.borrow_mut() = None;
        unsafe { gtk_widget_hide(self.preview_box) };
    }

    fn render_preview(&self) {
        let borrow = self.preview.borrow();
        let Some(ref wv) = *borrow else {
            return;
        };
        let raw = self.text();
        let html = format!(
            "<!doctype html><html><meta charset=utf-8><style>body{{background:#1a1b26;color:#c0caf5;font:14px/1.55 sans-serif;padding:16px;white-space:pre-wrap}}</style><body>{}</body></html>",
            raw.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
        );
        wv.load_html(&html, None);
    }
}

impl Drop for NotePane {
    fn drop(&mut self) {
        *self.preview.borrow_mut() = None;
        if !self.container.is_null() {
            unsafe {
                gtk_widget_destroy(self.container);
                g_object_unref(self.container);
            }
            self.container = ptr::null_mut();
        }
    }
}
