//! Glue from the note and terminal-link modules into the app: open a path
//! from terminal text, the Open dialog (blank note or a file), the
//! huge-file guard dialog, oversized results to $EDITOR, Save As for an
//! untitled note, and the note shortcut actions.
//!
//! A child module of `app`, so it reaches the app's own tab list. Every
//! dialog here is non-blocking (a "response" handler, never a nested main
//! loop), and every app change runs later from the main loop, so no app
//! borrow is ever held across one.

use super::{main_window, TabContent, TabitApp, GTK_APP};
use crate::note::NotePane;
use crate::note_tools::{b64_decode_file, file_too_big, result_too_big};
use crate::session::SavedTab;
use crate::term_menu::{decide_open, resolve_term_path, shlex_quote, PathOpen};
use serde_json::Map;
use std::path::{Path, PathBuf};
use std::ptr;
use std::rc::Rc;
use tabit_core::lang::{tr, trf};
use tabit_vte::events::{connect_int, timeout_add};
use tabit_vte::gtk::{
    cstr, file_chooser_filename, filename_to_uri, gtk_box_pack_start, gtk_dialog_add_button,
    gtk_dialog_get_content_area, gtk_dialog_new, gtk_dialog_set_default_response,
    gtk_file_chooser_set_current_folder, gtk_file_chooser_set_current_name,
    gtk_file_chooser_set_do_overwrite_confirmation, gtk_label_new, gtk_label_set_xalign,
    gtk_message_dialog_format_secondary_text, gtk_message_dialog_new, gtk_widget_destroy, gtk_widget_show_all,
    gtk_window_set_modal, gtk_window_set_title, gtk_window_set_transient_for, new_file_chooser, open_uri,
    open_uri_in_browser, show_message, GTK_BUTTONS_NONE, GTK_DIALOG_MODAL, GTK_FILE_CHOOSER_ACTION_OPEN,
    GTK_FILE_CHOOSER_ACTION_SAVE, GTK_MESSAGE_ERROR, GTK_MESSAGE_QUESTION, GTK_MESSAGE_WARNING,
    GTK_RESPONSE_CANCEL, GTK_RESPONSE_OK, GTK_RESPONSE_REJECT, GTK_RESPONSE_YES,
};
use tabit_vte::optional::WebKitPreview;
use tabit_vte::VteTerminal;

/// Response id of the huge-file dialog's "Base64 decode" button.
const RESP_B64: i32 = 2;

fn win() -> *mut libc::c_void {
    main_window().unwrap_or(ptr::null_mut())
}

/// Run `f` on the app from the main loop, after the current handler (and
/// any app borrow it sits under) has returned.
/// While the app is busy (borrowed), it tries again, for about a second.
fn with_app_later(f: impl FnOnce(&mut TabitApp) + 'static) {
    let mut f = Some(f);
    let mut tries = 0;
    timeout_add(20, move || {
        let Some(rc) = GTK_APP.with(|cell| cell.borrow().as_ref().map(Rc::clone)) else {
            return false;
        };
        let Ok(mut app) = rc.try_borrow_mut() else {
            tries += 1;
            return tries < 50; // busy: try again on the next tick
        };
        if let Some(f) = f.take() {
            f(&mut app);
        }
        false
    });
}

fn editor_cmd() -> String {
    std::env::var("EDITOR").ok().filter(|e| !e.is_empty()).unwrap_or_else(|| "vi".into())
}

fn base_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string())
}

fn dir_name(path: &str) -> String {
    Path::new(path).parent().map(|d| d.display().to_string()).unwrap_or_default()
}

fn tab(label: String, sub: String, icon: &str, argv: Vec<String>, preview: bool) -> SavedTab {
    SavedTab {
        label,
        sub,
        icon: icon.into(),
        argv,
        cwd: "~".into(),
        color: None,
        asleep: false,
        preview,
        ai_sessions: None,
        tg: None,
        hunt: false,
        track_cwd: false,
        extra: Map::new(),
    }
}

/// A note tab for `path` (None = untitled), as Python `_add_note_session`
/// labels it: the file name over its folder, or "untitled" / "note".
fn note_tab(path: Option<&str>, preview: bool) -> SavedTab {
    match path {
        Some(p) => tab(
            base_name(p),
            dir_name(p),
            "text-x-generic-symbolic",
            vec!["__tabit_note__".into(), p.into()],
            preview,
        ),
        None => tab(
            "untitled".into(),
            "note".into(),
            "text-x-generic-symbolic",
            vec!["__tabit_note__".into(), String::new()],
            false,
        ),
    }
}

fn note_of(app: &TabitApp, id: &str) -> Option<Rc<NotePane>> {
    app.tabs.iter().find(|t| t.id == id).and_then(|t| match &t.content {
        Some(TabContent::Note(np)) => Some(Rc::clone(np)),
        _ => None,
    })
}

/// Open a file as a note tab, then put the cursor on `line` (1-based).
fn open_note_tab(path: Option<String>, preview: bool, line: u32) {
    with_app_later(move |app| {
        let id = app.create_and_focus_tab(note_tab(path.as_deref(), preview));
        if line > 0 {
            if let Some(np) = note_of(app, &id) {
                let weak = Rc::downgrade(&np);
                // after the tab is mapped, as Python's 80 ms timer
                timeout_add(80, move || {
                    if let Some(n) = weak.upgrade() {
                        n.goto_line(line);
                    }
                    false
                });
            }
        }
    });
}

/// A file dropped on a note: open it as a note of its own.
pub(crate) fn open_note_file(path: String) {
    open_note_tab(Some(path), false, 0);
}

/// Open a path from terminal text (Python `_open_path`). `in_browser` is
/// the right-click escape hatch for handing a page to the browser.
pub(crate) fn open_terminal_path(target: &str, in_browser: bool) {
    if in_browser {
        if let Some((p, _)) = resolve_term_path(target) {
            if let Some(uri) = filename_to_uri(&p.to_string_lossy()) {
                open_uri_in_browser(&uri);
            }
        }
        return;
    }
    match decide_open(target, WebKitPreview::is_available()) {
        None => {}
        Some(PathOpen::Note { path, line, read }) => open_note_tab(Some(path), read, line),
        Some(PathOpen::BigFile(path)) => show_big_file_dialog(path),
        Some(PathOpen::Desktop(path)) => {
            if let Some(uri) = filename_to_uri(&path) {
                open_uri(&uri);
            }
        }
    }
}

/// A tab's recorded log, as a note tab (a very big one asks how).
pub(crate) fn open_log_file(path: &Path) {
    open_terminal_path(&path.to_string_lossy(), false);
}

/// Wire terminal links, the right-click menu and file drops.
pub(crate) fn attach_terminal(term: &Rc<VteTerminal>) {
    crate::term_menu::attach(term, Rc::new(open_terminal_path));
}

/// A terminal tab running $EDITOR on `path`.
fn open_editor_tab(path: &str) {
    let editor = editor_cmd();
    let argv = vec!["/bin/sh".into(), "-c".into(), format!("exec {editor} {}", shlex_quote(path))];
    let saved = tab(base_name(path), editor, "utilities-terminal-symbolic", argv, false);
    with_app_later(move |app| {
        app.create_and_focus_tab(saved);
    });
}

/// Large or long-lined file: offer $EDITOR (and Base64 decode when the
/// file is Base64) instead of freezing the note editor (Python
/// `_open_big_file`).
pub(crate) fn show_big_file_dialog(path: String) {
    let editor = editor_cmd();
    std::thread::spawn(move || {
        let size_mb = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0) as f64 / 1_000_000.0;
        let decoded = b64_decode_file(Path::new(&path));
        tabit_vte::events::idle_add(move || {
            show_big_file_dialog_ui(path, size_mb, editor, decoded);
        });
    });
}

fn show_big_file_dialog_ui(path: String, size_mb: f64, editor: String, decoded: Option<Vec<u8>>) {
    let fmt = cstr("%s");
    let text = cstr(&trf(format!(
        "\u{201c}{}\u{201d} is large ({size_mb:.1} MB) or has very long lines.",
        base_name(&path)
    )));
    let secondary = cstr(&trf(format!(
        "The note editor would freeze on it. Open it in {editor} (terminal){}",
        if decoded.is_some() { ", or decode it?" } else { " instead?" }
    )));
    let dlg = unsafe {
        gtk_message_dialog_new(win(), GTK_DIALOG_MODAL, GTK_MESSAGE_QUESTION, GTK_BUTTONS_NONE, fmt.as_ptr(), text.as_ptr())
    };
    if dlg.is_null() {
        return;
    }
    let b_cancel = cstr(tr("Cancel"));
    let b_anyway = cstr(tr("Open in editor anyway"));
    let b_dec = cstr(tr("Base64 decode"));
    let b_ed = cstr(&trf(format!("Open in {editor}")));
    unsafe {
        gtk_message_dialog_format_secondary_text(dlg, fmt.as_ptr(), secondary.as_ptr());
        gtk_dialog_add_button(dlg, b_cancel.as_ptr(), GTK_RESPONSE_CANCEL);
        gtk_dialog_add_button(dlg, b_anyway.as_ptr(), GTK_RESPONSE_REJECT);
        if decoded.is_some() {
            gtk_dialog_add_button(dlg, b_dec.as_ptr(), RESP_B64);
        }
        gtk_dialog_add_button(dlg, b_ed.as_ptr(), GTK_RESPONSE_OK);
        gtk_dialog_set_default_response(dlg, GTK_RESPONSE_OK);
    }
    let mut decoded = decoded;
    connect_int(dlg, "response", move |resp| {
        unsafe { gtk_widget_destroy(dlg) };
        match resp {
            GTK_RESPONSE_OK => open_editor_tab(&path),
            // as Python: the note tab keeps such a file unloaded
            GTK_RESPONSE_REJECT => open_note_file(path.clone()),
            RESP_B64 => {
                if let Some(data) = decoded.take() {
                    open_decoded(data, base_name(&path));
                }
            }
            _ => {}
        }
    });
    unsafe { gtk_widget_show_all(dlg) };
}

/// Decoded Base64 file content as an untitled, unsaved note (Python
/// `_open_decoded`); still too big goes to a file and $EDITOR.
fn open_decoded(data: Vec<u8>, name: String) {
    let Ok(text) = String::from_utf8(data) else {
        show_message(
            win(),
            GTK_MESSAGE_WARNING,
            tr("Decoded content is binary"),
            Some(tr("It is not UTF-8 text, so it can't open as a note.")),
        );
        return;
    };
    if result_too_big(&text) {
        result_to_editor(text, None);
        return;
    }
    let mut saved = note_tab(None, false);
    saved.label = format!("{name} (decoded)");
    saved.sub = "decoded".into();
    with_app_later(move |app| {
        let id = app.create_and_focus_tab(saved);
        if let Some(np) = note_of(app, &id) {
            np.load_text(&text);
            np.set_modified(true); // decoded content is unsaved
        }
    });
}

/// A result too big for the note editor: choose a file, save it there,
/// and open it in $EDITOR (Python `_note_result_to_editor`).
pub(crate) fn result_to_editor(text: String, file_path: Option<PathBuf>) {
    let editor = editor_cmd();
    let ch = new_file_chooser(
        win(),
        tr("Result is too large for the note editor \u{2014} save to a file"),
        GTK_FILE_CHOOSER_ACTION_SAVE,
        &trf(format!("Save & open in {editor}")),
    );
    if ch.is_null() {
        return;
    }
    unsafe { gtk_file_chooser_set_do_overwrite_confirmation(ch, 1) };
    match file_path.as_deref() {
        Some(p) => {
            let dir = cstr(&p.parent().map(|d| d.display().to_string()).unwrap_or_default());
            let name = cstr(&format!("{}.b64", base_name(&p.to_string_lossy())));
            unsafe {
                gtk_file_chooser_set_current_folder(ch, dir.as_ptr());
                gtk_file_chooser_set_current_name(ch, name.as_ptr());
            }
        }
        None => {
            let name = cstr("output.b64");
            unsafe { gtk_file_chooser_set_current_name(ch, name.as_ptr()) };
        }
    }
    connect_int(ch, "response", move |resp| {
        let file = if resp == GTK_RESPONSE_OK { file_chooser_filename(ch) } else { None };
        unsafe { gtk_widget_destroy(ch) };
        let Some(path) = file else {
            return;
        };
        match std::fs::write(&path, text.as_bytes()) {
            Ok(()) => open_editor_tab(&path),
            Err(e) => show_message(win(), GTK_MESSAGE_ERROR, tr("Could not save"), Some(&e.to_string())),
        }
    });
    unsafe { gtk_widget_show_all(ch) };
}

/// Save As of an untitled note finished: write it, and point the tab
/// (label, folder, sessions.json argv) at the new file.
pub(crate) fn note_save_as(container: usize, path: PathBuf) {
    with_app_later(move |app| {
        let Some(t) = app.tabs.iter_mut().find(|t| match &t.content {
            Some(TabContent::Note(np)) => np.container as usize == container,
            _ => false,
        }) else {
            return;
        };
        let Some(TabContent::Note(np)) = &t.content else {
            return;
        };
        let np = Rc::clone(np);
        if !np.save_to_new_path(path.clone()) {
            return;
        }
        let ps = path.to_string_lossy().into_owned();
        t.saved.argv = vec!["__tabit_note__".into(), ps.clone()];
        t.saved.label = base_name(&ps);
        t.saved.sub = dir_name(&ps);
        let (title, sub, tip) = (cstr(&t.saved.label), cstr(&t.saved.sub), cstr(&ps));
        unsafe {
            tabit_vte::gtk::gtk_label_set_text(t.title_lbl, title.as_ptr());
            tabit_vte::gtk::gtk_label_set_text(t.sub_lbl, sub.as_ptr());
            // the row's tooltip is the note's path (chrome::dress_note_row)
            tabit_vte::gtk::gtk_widget_set_tooltip_text(t.row, tip.as_ptr());
        }
        // writes sessions.json now (Python `_save_sessions`)
        app.save_state_soon();
    });
}

/// Note shortcut actions without a handler of their own in the app
/// (Base64, JSON, YAML browser, find previous). True when handled.
pub(crate) fn run_note_action(app: &TabitApp, act: &str) -> bool {
    if !matches!(act, "note_b64_enc" | "note_b64_dec" | "note_json_fmt" | "note_yaml_browser" | "note_find_prev") {
        return false;
    }
    let Some(np) = focused_note(app) else {
        return false;
    };
    np.run_action(act)
}

/// The focused tab's note, when it is a note tab.
pub(crate) fn focused_note(app: &TabitApp) -> Option<Rc<NotePane>> {
    app.focused_tab_id().and_then(|id| note_of(app, &id))
}

/// Python `_on_add_note`: a blank buffer to type in, or a file to read.
/// Non-blocking; a too-big file goes to the huge-file dialog.
pub(crate) fn run_open_note_dialog() {
    let dlg = unsafe { gtk_dialog_new() };
    if dlg.is_null() {
        return;
    }
    let title = cstr(tr("Open"));
    let lab = cstr(tr("Blank buffer to type in, or open a file to read."));
    let (b_cancel, b_blank, b_open) = (cstr(tr("Cancel")), cstr(tr("Blank note")), cstr(tr("Open file\u{2026}")));
    unsafe {
        gtk_window_set_title(dlg, title.as_ptr());
        gtk_window_set_transient_for(dlg, win());
        gtk_window_set_modal(dlg, 1);
        gtk_dialog_add_button(dlg, b_cancel.as_ptr(), GTK_RESPONSE_CANCEL);
        gtk_dialog_add_button(dlg, b_blank.as_ptr(), GTK_RESPONSE_YES);
        gtk_dialog_add_button(dlg, b_open.as_ptr(), GTK_RESPONSE_OK);
        gtk_dialog_set_default_response(dlg, GTK_RESPONSE_YES);
        let l = gtk_label_new(lab.as_ptr());
        gtk_label_set_xalign(l, 0.0);
        crate::ui_util::set_margin(l, 12); // Python: margin=12 on all sides
        gtk_box_pack_start(gtk_dialog_get_content_area(dlg), l, 1, 1, 0);
    }
    connect_int(dlg, "response", move |resp| {
        unsafe { gtk_widget_destroy(dlg) };
        if resp == GTK_RESPONSE_YES {
            open_note_tab(None, false, 0);
        } else if resp == GTK_RESPONSE_OK {
            choose_note_file();
        }
    });
    unsafe { gtk_widget_show_all(dlg) };
}

fn choose_note_file() {
    let ch = new_file_chooser(win(), tr("Open note"), GTK_FILE_CHOOSER_ACTION_OPEN, tr("Open"));
    if ch.is_null() {
        return;
    }
    unsafe { gtk_window_set_modal(ch, 1) };
    connect_int(ch, "response", move |resp| {
        let file = if resp == GTK_RESPONSE_OK { file_chooser_filename(ch) } else { None };
        unsafe { gtk_widget_destroy(ch) };
        let Some(f) = file else {
            return;
        };
        if Path::new(&f).is_file() && file_too_big(Path::new(&f)) {
            show_big_file_dialog(f);
        } else {
            open_note_file(f);
        }
    });
    unsafe { gtk_widget_show_all(ch) };
}
