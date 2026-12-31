//! The +AI dialog, its "Edit list…" dialog, and the AI part of the rename
//! dialog, as Python tabit has them (tabit.py `_on_add_ai`,
//! `_on_manage_ai_clis`, `_rename_session`). The choices they make are the
//! pure functions at the top; the GTK code below only gathers them.

use crate::ai_launch::{
    ai_argv, ai_argv_plain, ai_cli_path_of, ai_effort_of, ai_has_bypass, ai_model_of, ai_tmux_session, ai_tmux_unwrap, ai_tmux_wrap,
    ai_tries_of, default_ai_clis, format_tries, is_claude, load_ai_clis, parse_tries, prog_of, save_ai_clis_to, tries_with_id, AiCliEntry,
    AiOpts, AiTokens, DEFAULT_AI_TRY, ICON_AI, ICON_AI_TMUX,
};
use crate::ai_sessions::{ago, claude_free_sessions, FreeSession};
use crate::session::{expand_tilde, SavedTab};
use libc::{c_char, c_int, c_void};
use serde_json::{json, Map, Value};
use tabit_core::lang::{tr, trf};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::rc::Rc;
use tabit_vte::events::{connect_event, connect_ptr, connect_void, idle_add, timeout_add};
use tabit_vte::gtk::{
    add_class, cstr, gtk_image_new_from_icon_name, gtk_widget_set_can_focus, file_chooser_filename, g_object_ref, g_object_unref, gtk_box_new, gtk_box_pack_start, gtk_button_new_with_label, gtk_check_button_new_with_label,
    gtk_combo_box_get_active_id, gtk_combo_box_set_active_id, gtk_combo_box_text_append, gtk_combo_box_text_new, gtk_container_add,
    gtk_dialog_add_button, gtk_dialog_get_content_area, gtk_dialog_new, gtk_dialog_response, gtk_dialog_run, gtk_dialog_set_default_response,
    gtk_entry_get_text, gtk_entry_new, gtk_entry_set_activates_default, gtk_entry_set_placeholder_text, gtk_entry_set_text,
    gtk_file_chooser_set_current_folder, gtk_label_new, gtk_label_set_ellipsize, gtk_label_set_text, gtk_label_set_xalign, gtk_list_box_new,
    gtk_list_box_row_new, gtk_list_box_row_set_selectable, gtk_scrolled_window_new, gtk_scrolled_window_set_policy,
    gtk_toggle_button_get_active, gtk_toggle_button_set_active, gtk_widget_destroy, gtk_widget_set_hexpand, gtk_widget_set_no_show_all,
    gtk_widget_set_sensitive, gtk_widget_set_size_request, gtk_widget_set_tooltip_text, gtk_widget_set_vexpand, gtk_widget_set_visible,
    gtk_widget_show_all, gtk_window_set_default_size, gtk_window_set_modal, gtk_window_set_position, gtk_window_set_title,
    gtk_window_set_transient_for, new_file_chooser, ptr_to_string, show_message, GTK_MESSAGE_WARNING, GTK_ORIENTATION_HORIZONTAL,
    GTK_ORIENTATION_VERTICAL, GTK_POLICY_AUTOMATIC, GTK_POLICY_NEVER, GTK_RESPONSE_CANCEL, GTK_RESPONSE_OK, GTK_WIN_POS_CENTER_ON_PARENT,
};

// GTK calls not wrapped by tabit-vte (the library is linked there).
extern "C" {
    fn gtk_combo_box_text_new_with_entry() -> *mut c_void;
    fn gtk_combo_box_text_get_active_text(cb: *mut c_void) -> *mut c_char;
    fn gtk_combo_box_text_remove_all(cb: *mut c_void);
    fn gtk_combo_box_set_active(cb: *mut c_void, index: c_int);
    fn gtk_bin_get_child(bin: *mut c_void) -> *mut c_void;
    fn gtk_grid_new() -> *mut c_void;
    fn gtk_grid_attach(grid: *mut c_void, child: *mut c_void, left: c_int, top: c_int, width: c_int, height: c_int);
    fn gtk_grid_set_row_spacing(grid: *mut c_void, spacing: u32);
    fn gtk_grid_set_column_spacing(grid: *mut c_void, spacing: u32);
    fn gtk_container_set_border_width(c: *mut c_void, width: u32);
    fn gtk_label_set_line_wrap(label: *mut c_void, wrap: c_int);
    fn gtk_separator_new(orientation: c_int) -> *mut c_void;
    fn g_free(p: *mut c_void);
    fn gtk_main_iteration_do(blocking: c_int) -> c_int;
    fn gtk_label_set_max_width_chars(label: *mut c_void, n_chars: c_int);
}

const GTK_FILE_CHOOSER_ACTION_SELECT_FOLDER: c_int = 2;
type W = *mut c_void;
/// A tmux agent picked to attach: (session, cli, folder).
type Attach = Option<(String, String, String)>;
/// A function the rows' buttons can run once it exists.
type LateFn = Rc<RefCell<Option<Rc<dyn Fn()>>>>;
const GTK_RESPONSE_APPLY: c_int = -10;

// ---- choices (pure) -----------------------------------------------------

/// `~/.config/tabit/ai_last.json` (Python AI_LAST_FILE).
pub fn ai_last_file() -> std::path::PathBuf {
    tabit_core::config::config_dir().join("ai_last.json")
}

/// Python `_load_ai_last`.
pub fn load_ai_last(path: &Path) -> Map<String, Value> {
    std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).and_then(|v| v.as_object().cloned()).unwrap_or_default()
}

/// Python `_save_ai_last`.
pub fn save_ai_last(path: &Path, cli: &str, cwd: &str, use_tmux: bool, account: Option<&str>) {
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let v = json!({ "cli": cli, "path": cwd, "use_tmux": use_tmux, "account": account });
    let _ = std::fs::write(path, serde_json::to_string_pretty(&v).unwrap_or_default());
}

/// The tries of a CLI in the list, or Python's DEFAULT_AI_TRY for one
/// typed by hand (Python `cli_tries`).
pub fn cli_tries(entries: &[AiCliEntry], tool: &str) -> Vec<String> {
    match entries.iter().find(|e| e.cli == tool) {
        Some(e) => e.tries.clone(),
        None => DEFAULT_AI_TRY.iter().map(|t| t.to_string()).collect(),
    }
}

/// Python `update_try_hint`: what the tab does now and after a restart.
/// `newest`: the newest free claude session of the folder (id, title, ago).
pub fn try_hint(entries: &[AiCliEntry], tool: &str, now_on: bool, later_on: bool, given: &str, newest: Option<(&str, &str, &str)>) -> String {
    let given = if now_on { given.trim() } else { "" };
    let later_resume = if later_on { tr("After restart: this session") } else { tr("After restart: new session") };
    let later_cont = if later_on { tr("After restart: continue") } else { tr("After restart: new session") };
    let (now, later) = if !given.is_empty() {
        let first = tries_with_id(tool, &[], given, entries).remove(0);
        (trf(format!("Now: {first} only")), later_resume)
    } else if now_on && is_claude(tool) {
        match newest {
            Some((id, title, when)) => (
                trf(format!("Now: the newest free session, “{}” ({}, {})", title.chars().take(40).collect::<String>(), trf(when), &id[..id.len().min(8)])),
                later_resume,
            ),
            None => (tr("Now: no session to resume here, so a new one").to_string(), later_cont),
        }
    } else {
        let tries = cli_tries(entries, tool);
        let chain = if tries.is_empty() { tr("plain start only").to_string() } else { trf(format!("{} → plain", tries.join(" → "))) };
        (if now_on { trf(format!("Now: {chain}")) } else { tr("Now: new session").to_string() }, later_cont)
    };
    format!("{now}\n{later}")
}

/// Python `_on_ai_response`'s choice of what to continue: (continue now,
/// exact session). With no id, claude continues the newest free session,
/// and a folder with none starts a new one.
pub fn pick_resume(now_on: bool, given: &str, tool: &str, newest: Option<&str>) -> (bool, Option<String>) {
    let mut now = now_on;
    let mut rid = if now { given.trim().to_string() } else { String::new() };
    if now && rid.is_empty() && is_claude(tool) {
        match newest {
            Some(id) => rid = id.to_string(),
            None => now = false,
        }
    }
    (now, (!rid.is_empty()).then_some(rid))
}

/// Python `store_to_entries`: the edited rows as the list to save; a
/// hand-added resume_id stays, and an empty list is the defaults.
pub fn rows_to_entries(rows: &[(String, String)], old: &[AiCliEntry]) -> Vec<AiCliEntry> {
    let mut out: Vec<AiCliEntry> = Vec::new();
    let mut seen = HashSet::new();
    for (cli, tries) in rows {
        let name = cli.trim();
        if name.is_empty() || !seen.insert(name.to_string()) {
            continue;
        }
        let resume_id = old.iter().find(|e| e.cli == name).and_then(|e| e.resume_id.clone());
        out.push(AiCliEntry { cli: name.into(), tries: parse_tries(tries), resume_id });
    }
    if out.is_empty() {
        default_ai_clis()
    } else {
        out
    }
}

/// Python `_rename_session`'s `has_resume`: the tab's command has tries to
/// strip, or a new Codex/agy tab whose id is not known yet.
pub fn rename_has_resume(argv: &[String], hunt: bool) -> bool {
    argv.len() == 3 && (ai_argv_plain(argv) != argv || hunt)
}

/// Python `_rename_session` apply(): the tab's new command when the resume
/// or tmux box moved, as (argv, icon, hunt). None: leave it.
pub fn rename_new_argv(argv: &[String], hunt: bool, want_resume: bool, want_tmux: bool, entries: &[AiCliEntry], t: &AiTokens) -> Option<(Vec<String>, &'static str, bool)> {
    let has_resume = rename_has_resume(argv, hunt);
    let (inner, cur_session) = ai_tmux_unwrap(argv);
    if (want_resume == has_resume && want_tmux == cur_session.is_some()) || argv.len() != 3 {
        return None;
    }
    let (cli, path) = ai_cli_path_of(&inner)?;
    let tries = if !want_resume {
        Vec::new()
    } else if has_resume {
        // keep what the tab had (a session id from +AI) when only tmux moved
        ai_tries_of(&inner[2], t)
    } else if crate::ai_launch::names_own_session(prog_of(&cli)) {
        Vec::new() // a plain start until its id is known, not another tab's session
    } else {
        cli_tries(entries, &cli)
    };
    let o = AiOpts { bypass: ai_has_bypass(argv), model: ai_model_of(argv), effort: ai_effort_of(argv) };
    let mut new = ai_argv(&cli, &path, &tries, &o, t);
    if want_tmux {
        let acct = crate::session::ai_accounts_root(prog_of(&cli)).and_then(|r| crate::session::ai_account_of_in(&r, &cli));
        let sess = cur_session.unwrap_or_else(|| ai_tmux_session(&cli, &path, !want_resume, acct.as_deref()));
        new = ai_tmux_wrap(&new, &sess);
    }
    Some((new, if want_tmux { ICON_AI_TMUX } else { ICON_AI }, want_resume))
}

// ---- small GTK helpers --------------------------------------------------

fn text_of(entry: *mut c_void) -> String {
    unsafe { ptr_to_string(gtk_entry_get_text(entry)) }
}

fn combo_text(cb: *mut c_void) -> String {
    unsafe {
        let p = gtk_combo_box_text_get_active_text(cb);
        if p.is_null() {
            // a name typed into the entry
            return ptr_to_string(gtk_entry_get_text(gtk_bin_get_child(cb))).trim().to_string();
        }
        let s = ptr_to_string(p);
        g_free(p as *mut c_void);
        s.trim().to_string()
    }
}

fn active(chk: *mut c_void) -> bool {
    unsafe { gtk_toggle_button_get_active(chk) != 0 }
}

fn label(text: &str) -> *mut c_void {
    let l = unsafe { gtk_label_new(cstr(text).as_ptr()) };
    unsafe { gtk_label_set_xalign(l, 0.0) };
    l
}

fn new_dialog(parent: *mut c_void, title: &str, buttons: &[(&str, c_int)]) -> *mut c_void {
    let dlg = unsafe { gtk_dialog_new() };
    unsafe {
        gtk_window_set_title(dlg, cstr(title).as_ptr());
        gtk_window_set_transient_for(dlg, parent);
        gtk_window_set_modal(dlg, 1);
        gtk_window_set_position(dlg, GTK_WIN_POS_CENTER_ON_PARENT);
        for (t, r) in buttons {
            let b = gtk_dialog_add_button(dlg, cstr(t).as_ptr(), *r);
            if *t == tr("Open") {
                add_class(b, "suggested-action");
            }
        }
    }
    dlg
}

/// A question with Cancel and `yes`; true when `yes` was pressed.
fn confirm(parent: *mut c_void, title: &str, text: &str, yes: &str) -> bool {
    let dlg = new_dialog(parent, title, &[(tr("Cancel"), GTK_RESPONSE_CANCEL), (yes, GTK_RESPONSE_OK)]);
    unsafe {
        let l = label(text);
        gtk_label_set_line_wrap(l, 1);
        // wrap at a readable width instead of one long line
        gtk_label_set_max_width_chars(l, 60);
        // the border goes on the box: a label is no container
        let area = gtk_dialog_get_content_area(dlg);
        gtk_container_set_border_width(area, 12);
        gtk_box_pack_start(area, l, 1, 1, 4);
        gtk_dialog_set_default_response(dlg, GTK_RESPONSE_CANCEL);
        gtk_widget_show_all(dlg);
        let go = gtk_dialog_run(dlg) == GTK_RESPONSE_OK;
        gtk_widget_destroy(dlg);
        go
    }
}

fn fill_cli_combo(cb: *mut c_void, entries: &[AiCliEntry], prefer: &str) {
    unsafe {
        gtk_combo_box_text_remove_all(cb);
        for e in entries {
            gtk_combo_box_text_append(cb, cstr(&e.cli).as_ptr(), cstr(&e.cli).as_ptr());
        }
        let prefer = if prefer.is_empty() { entries.first().map(|e| e.cli.as_str()).unwrap_or("") } else { prefer };
        if let Some(i) = entries.iter().position(|e| e.cli == prefer) {
            gtk_combo_box_set_active(cb, i as c_int);
        } else if !prefer.is_empty() {
            gtk_entry_set_text(gtk_bin_get_child(cb), cstr(prefer).as_ptr());
            gtk_combo_box_set_active(cb, -1);
        } else if !entries.is_empty() {
            gtk_combo_box_set_active(cb, 0);
        }
    }
}

// ---- Edit list… ----------------------------------------------------------

/// Python `_on_manage_ai_clis`: edit the CLI names and their continue tries
/// in a two-column list (cells edit in place, drag or the side buttons to
/// reorder). Saved to ai_clis.json; `combo` is refilled keeping what it showed.
pub fn run_manage_ai_clis(parent: *mut c_void, combo: Option<*mut c_void>) {
    use crate::ui_util::ffi as uf;
    use tree_ffi::*;
    let entries = load_ai_clis();
    let dlg = new_dialog(
        parent,
        tr("Manage AI CLI list"),
        &[(tr("Reset defaults"), GTK_RESPONSE_APPLY), (tr("Cancel"), GTK_RESPONSE_CANCEL), (tr("Save"), GTK_RESPONSE_OK)],
    );
    unsafe {
        gtk_window_set_default_size(dlg, 560, 360);
        gtk_dialog_set_default_response(dlg, GTK_RESPONSE_OK);
    }
    let root = unsafe { gtk_dialog_get_content_area(dlg) };
    unsafe { uf::gtk_box_set_spacing(root, 10) };
    crate::ui_util::set_margin(root, 12);
    let head = label("");
    unsafe {
        uf::gtk_label_set_markup(
            head,
            cstr(&format!(
                "<b>{}</b>\n<span size='small' foreground='#7a7a88'>{}</span>",
                tr("AI command list"),
                trf(
                    "Continue tries: arguments after the CLI, tried left→right with <tt>||</tt>, then a plain start. \
                     Example: <tt>--continue</tt> or <tt>resume --last</tt>"
                )
            ))
            .as_ptr(),
        );
        gtk_box_pack_start(root, head, 0, 0, 0);
    }
    // the list: column 0 the CLI, column 1 its tries as typed
    let types: [usize; 2] = [G_TYPE_STRING, G_TYPE_STRING];
    let store = unsafe { gtk_list_store_newv(2, types.as_ptr()) };
    let fill = move |list: &[AiCliEntry]| unsafe {
        gtk_list_store_clear(store);
        for e in list {
            let mut it = Iter::default();
            gtk_list_store_append(store, &mut it);
            gtk_list_store_set(store, &mut it, 0, cstr(&e.cli).as_ptr(), 1, cstr(&format_tries(&e.tries)).as_ptr(), -1);
        }
    };
    fill(&entries);
    let tree = unsafe { gtk_tree_view_new_with_model(store) };
    let sel = unsafe { gtk_tree_view_get_selection(tree) };
    unsafe {
        gtk_tree_view_set_headers_visible(tree, 1);
        gtk_tree_view_set_reorderable(tree, 1);
    }
    for (col, title) in [(0, "CLI"), (1, &trf("Continue tries ( || separated)"))] {
        let cell = unsafe { gtk_cell_renderer_text_new() };
        unsafe {
            g_object_set(cell, c"editable".as_ptr(), 1 as libc::c_int, c"ypad".as_ptr(), 6 as libc::c_int, c"xpad".as_ptr(), 8 as libc::c_int, std::ptr::null::<libc::c_char>());
        }
        connect_edited(cell, move |path, text| unsafe {
            let mut it = Iter::default();
            if gtk_tree_model_get_iter_from_string(store, &mut it, cstr(path).as_ptr()) == 0 {
                return;
            }
            let text = text.trim();
            if col == 0 {
                // a CLI name: not empty, not one the list has already
                if text.is_empty() || all_rows(store).iter().enumerate().any(|(i, r)| r.0 == text && i.to_string() != path) {
                    return;
                }
            }
            gtk_list_store_set(store, &mut it, col, cstr(text).as_ptr(), -1);
        });
        let c = unsafe { gtk_tree_view_column_new_with_attributes(cstr(title).as_ptr(), cell, c"text".as_ptr(), col, std::ptr::null::<libc::c_char>()) };
        unsafe {
            gtk_tree_view_column_set_resizable(c, 1);
            if col == 0 {
                gtk_tree_view_column_set_min_width(c, 120);
            } else {
                gtk_tree_view_column_set_expand(c, 1);
            }
            gtk_tree_view_append_column(tree, c);
        }
    }
    let scroll = unsafe { gtk_scrolled_window_new(std::ptr::null_mut(), std::ptr::null_mut()) };
    unsafe {
        gtk_scrolled_window_set_policy(scroll, GTK_POLICY_AUTOMATIC, GTK_POLICY_AUTOMATIC);
        gtk_scrolled_window_set_shadow_type(scroll, 1); // GTK_SHADOW_IN
        gtk_widget_set_hexpand(scroll, 1);
        gtk_widget_set_vexpand(scroll, 1);
        uf::gtk_scrolled_window_set_min_content_height(scroll, 200);
        gtk_container_add(scroll, tree);
    }
    let mid = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 8) };
    let side = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, 4) };
    let mut side_btns = Vec::new();
    for (icon, tip) in [("go-up-symbolic", tr("Move up")), ("go-down-symbolic", tr("Move down")), ("list-remove-symbolic", tr("Remove"))] {
        let b = unsafe { uf::gtk_button_new_from_icon_name(cstr(icon).as_ptr(), uf::GTK_ICON_SIZE_BUTTON) };
        unsafe {
            gtk_widget_set_tooltip_text(b, cstr(tip).as_ptr());
            gtk_box_pack_start(side, b, 0, 0, 0);
        }
        side_btns.push(b);
    }
    unsafe {
        gtk_box_pack_start(mid, scroll, 1, 1, 0);
        gtk_box_pack_start(mid, side, 0, 0, 0);
        gtk_box_pack_start(root, mid, 1, 1, 0);
    }
    let selected = move || -> Option<Iter> {
        let mut it = Iter::default();
        (unsafe { gtk_tree_selection_get_selected(sel, std::ptr::null_mut(), &mut it) } != 0).then_some(it)
    };
    connect_void(side_btns[0], "clicked", move || unsafe {
        if let Some(mut it) = selected() {
            let mut prev = it;
            if gtk_tree_model_iter_previous(store, &mut prev) != 0 {
                gtk_list_store_swap(store, &mut it, &mut prev);
            }
        }
    });
    connect_void(side_btns[1], "clicked", move || unsafe {
        if let Some(mut it) = selected() {
            let mut next = it;
            if gtk_tree_model_iter_next(store, &mut next) != 0 {
                gtk_list_store_swap(store, &mut it, &mut next);
            }
        }
    });
    connect_void(side_btns[2], "clicked", move || unsafe {
        if let Some(mut it) = selected() {
            gtk_list_store_remove(store, &mut it);
        }
    });
    let add_box = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6) };
    let (add_cli, add_try) = unsafe { (gtk_entry_new(), gtk_entry_new()) };
    let add_btn = unsafe { uf::gtk_button_new_from_icon_name(c"list-add-symbolic".as_ptr(), uf::GTK_ICON_SIZE_BUTTON) };
    unsafe {
        uf::gtk_button_set_label(add_btn, cstr(tr("Add")).as_ptr());
        uf::gtk_button_set_always_show_image(add_btn, 1);
        gtk_entry_set_placeholder_text(add_cli, cstr(tr("CLI, e.g. claude")).as_ptr());
        uf::gtk_entry_set_width_chars(add_cli, 12);
        gtk_entry_set_placeholder_text(add_try, cstr(tr("Continue tries, e.g. --continue")).as_ptr());
        gtk_widget_set_hexpand(add_try, 1);
        gtk_box_pack_start(add_box, add_cli, 0, 0, 0);
        gtk_box_pack_start(add_box, add_try, 1, 1, 0);
        gtk_box_pack_start(add_box, add_btn, 0, 0, 0);
        gtk_box_pack_start(root, add_box, 0, 0, 0);
        gtk_box_pack_start(
            root,
            crate::ui_util::hint_label(&trf("Saved to ~/.config/tabit/ai_clis.json  ·  Runs: cd <path> && (cli <try1> || cli <try2> || … || cli)")),
            0,
            0,
            0,
        );
    }
    let on_add = Rc::new(move || unsafe {
        let name = text_of(add_cli).trim().to_string();
        if name.is_empty() {
            return;
        }
        if !all_rows(store).iter().any(|r| r.0 == name) {
            let mut it = Iter::default();
            gtk_list_store_append(store, &mut it);
            gtk_list_store_set(store, &mut it, 0, cstr(&name).as_ptr(), 1, cstr(text_of(add_try).trim()).as_ptr(), -1);
            // Python: the new row is selected and scrolled into view
            gtk_tree_selection_select_iter(sel, &mut it);
            let tp = gtk_tree_model_get_path(store, &mut it);
            gtk_tree_view_scroll_to_cell(tree, tp, std::ptr::null_mut(), 0, 0.0, 0.0);
            gtk_tree_path_free(tp);
        }
        gtk_entry_set_text(add_cli, cstr("").as_ptr());
        gtk_entry_set_text(add_try, cstr("").as_ptr());
    });
    {
        let f = Rc::clone(&on_add);
        connect_void(add_btn, "clicked", move || f());
    }
    for w in [add_cli, add_try] {
        let f = Rc::clone(&on_add);
        connect_void(w, "activate", move || f());
    }
    unsafe { gtk_widget_show_all(dlg) };
    loop {
        let resp = unsafe { gtk_dialog_run(dlg) };
        if resp == GTK_RESPONSE_APPLY {
            fill(&default_ai_clis());
            continue;
        }
        if resp == GTK_RESPONSE_OK {
            let ordered = rows_to_entries(&all_rows(store), &entries);
            if let Err(e) = save_ai_clis_to(&crate::ai_launch::ai_clis_file(), &ordered) {
                show_message(dlg, GTK_MESSAGE_WARNING, tr("The list was not saved"), Some(&e.to_string()));
            }
            if let Some(cb) = combo {
                let cur = combo_text(cb);
                fill_cli_combo(cb, &ordered, &cur);
            }
        }
        break;
    }
    unsafe {
        gtk_widget_destroy(dlg);
        g_object_unref(store);
    }
}

/// Every row of the CLI list: (cli, tries as typed).
fn all_rows(store: *mut c_void) -> Vec<(String, String)> {
    use tree_ffi::*;
    let mut out = Vec::new();
    let mut it = Iter::default();
    unsafe {
        let mut ok = gtk_tree_model_get_iter_first(store, &mut it);
        while ok != 0 {
            let (mut a, mut b): (*mut libc::c_char, *mut libc::c_char) = (std::ptr::null_mut(), std::ptr::null_mut());
            gtk_tree_model_get(store, &mut it, 0, &mut a, 1, &mut b, -1);
            out.push((ptr_to_string(a), ptr_to_string(b)));
            g_free(a as *mut c_void);
            g_free(b as *mut c_void);
            ok = gtk_tree_model_iter_next(store, &mut it);
        }
    }
    out
}

/// A cell's "edited" signal: (row path, new text).
fn connect_edited<F: Fn(&str, &str) + 'static>(cell: *mut c_void, f: F) {
    extern "C" fn tramp<F: Fn(&str, &str)>(_c: *mut c_void, path: *const libc::c_char, text: *const libc::c_char, data: *mut c_void) {
        tabit_vte::events::guarded("cell-edited", (), || {
            let f = unsafe { &*(data as *const F) };
            let (p, t) = unsafe { (ptr_to_string(path), ptr_to_string(text)) };
            f(&p, &t);
        });
    }
    extern "C" fn drop_box<F>(data: *mut c_void, _closure: *mut c_void) {
        drop(unsafe { Box::from_raw(data as *mut F) });
    }
    let data = Box::into_raw(Box::new(f)) as *mut c_void;
    unsafe {
        tree_ffi::g_signal_connect_data(cell, c"edited".as_ptr(), tramp::<F> as *const c_void, data, Some(drop_box::<F>), 0);
    }
}

/// The GtkTreeView / GtkListStore calls the CLI list needs.
mod tree_ffi {
    use libc::{c_char, c_int, c_void};
    pub const G_TYPE_STRING: usize = 16 << 2;
    /// GtkTreeIter: a stamp and three pointers, filled in by GTK.
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct Iter {
        stamp: c_int,
        p: [*mut c_void; 3],
    }
    impl Default for Iter {
        fn default() -> Self {
            Iter { stamp: 0, p: [std::ptr::null_mut(); 3] }
        }
    }
    extern "C" {
        pub fn gtk_list_store_newv(n: c_int, types: *const usize) -> *mut c_void;
        pub fn gtk_list_store_append(s: *mut c_void, it: *mut Iter);
        pub fn gtk_list_store_set(s: *mut c_void, it: *mut Iter, ...);
        pub fn gtk_list_store_clear(s: *mut c_void);
        pub fn gtk_list_store_swap(s: *mut c_void, a: *mut Iter, b: *mut Iter);
        pub fn gtk_list_store_remove(s: *mut c_void, it: *mut Iter) -> c_int;
        pub fn gtk_tree_model_get(m: *mut c_void, it: *mut Iter, ...);
        pub fn gtk_tree_model_get_iter_first(m: *mut c_void, it: *mut Iter) -> c_int;
        pub fn gtk_tree_model_iter_next(m: *mut c_void, it: *mut Iter) -> c_int;
        pub fn gtk_tree_model_iter_previous(m: *mut c_void, it: *mut Iter) -> c_int;
        pub fn gtk_tree_model_get_iter_from_string(m: *mut c_void, it: *mut Iter, path: *const c_char) -> c_int;
        pub fn gtk_tree_view_new_with_model(m: *mut c_void) -> *mut c_void;
        pub fn gtk_tree_view_get_selection(t: *mut c_void) -> *mut c_void;
        pub fn gtk_tree_view_set_headers_visible(t: *mut c_void, on: c_int);
        pub fn gtk_tree_view_set_reorderable(t: *mut c_void, on: c_int);
        pub fn gtk_tree_view_append_column(t: *mut c_void, c: *mut c_void) -> c_int;
        pub fn gtk_tree_view_column_new_with_attributes(title: *const c_char, cell: *mut c_void, ...) -> *mut c_void;
        pub fn gtk_tree_view_column_set_resizable(c: *mut c_void, on: c_int);
        pub fn gtk_tree_view_column_set_min_width(c: *mut c_void, w: c_int);
        pub fn gtk_tree_view_column_set_expand(c: *mut c_void, on: c_int);
        pub fn gtk_tree_selection_get_selected(sel: *mut c_void, model: *mut *mut c_void, it: *mut Iter) -> c_int;
        pub fn gtk_tree_selection_select_iter(sel: *mut c_void, it: *mut Iter);
        pub fn gtk_tree_model_get_path(m: *mut c_void, it: *mut Iter) -> *mut c_void;
        pub fn gtk_tree_path_free(p: *mut c_void);
        pub fn gtk_tree_view_scroll_to_cell(t: *mut c_void, p: *mut c_void, col: *mut c_void, align: c_int, ra: f32, ca: f32);
        pub fn gtk_cell_renderer_text_new() -> *mut c_void;
        pub fn gtk_scrolled_window_set_shadow_type(sw: *mut c_void, t: c_int);
        pub fn g_object_set(obj: *mut c_void, first: *const c_char, ...);
        pub fn g_signal_connect_data(
            obj: *mut c_void,
            sig: *const c_char,
            cb: *const c_void,
            data: *mut c_void,
            destroy: Option<extern "C" fn(*mut c_void, *mut c_void)>,
            flags: libc::c_uint,
        ) -> libc::c_ulong;
    }
}

// ---- New AI session -------------------------------------------------------

/// What the +AI dialog asks tabit to open.
pub enum NewAi {
    /// a new tab: (stored tab, the command that runs now)
    Tab(SavedTab, Vec<String>),
    /// open an agent still running in tmux in a new tab
    Attach(SavedTab),
}

/// The Claude logins on this computer, for the "@account · " part of an
/// AI tab's subtitle.
pub(crate) struct Logins {
    /// how many logins there are (Python `_claude_logged_in_count`)
    pub count: usize,
    /// where the extra Claude accounts live
    pub root: Option<std::path::PathBuf>,
}

impl Logins {
    pub fn here() -> Self {
        let root = crate::session::ai_accounts_root("claude");
        let count = claude_logged_in_count_in(&tabit_server::usage::fetch::claude_default_dir(), root.as_deref());
        Logins { count, root }
    }

    fn account_of(&self, cli: &str) -> Option<String> {
        self.root.as_deref().and_then(|r| crate::session::ai_account_of_in(r, cli))
    }

    /// Python `_ai_account_tag`: "@<account> · " for a Claude tab
    /// (@Default for claude itself) while two or more logins are here.
    pub fn tag(&self, cli: &str) -> String {
        if cli.is_empty() || !is_claude(cli) || self.count <= 1 {
            return String::new();
        }
        format!("@{} \u{b7} ", self.account_of(cli).unwrap_or_else(|| "Default".into()))
    }

    /// Python `_ai_sub`: the short folder, the account first while there
    /// is more than one login.
    pub fn sub(&self, path: &str, cli: &str) -> String {
        if path.is_empty() {
            return String::new();
        }
        self.tag(cli) + &crate::tmux_ui::short_path(&crate::session::expand_tilde(path))
    }

    /// Python `_ai_account_sub`: a saved Claude tab's subtitle with its
    /// account first, or without it, as the logins here are now.
    pub fn account_sub(&self, argv: &[String], sub: &str) -> String {
        let Some((cli, _)) = ai_cli_path_of(argv).filter(|(c, _)| is_claude(c)) else {
            return sub.to_string();
        };
        let own = format!("@{} \u{b7} ", self.account_of(&cli).unwrap_or_else(|| "Default".into()));
        let bare = sub.strip_prefix(&own).unwrap_or(sub);
        let tag = self.tag(&cli);
        match (tag.is_empty(), bare.is_empty()) {
            (false, false) => format!("{tag}{bare}"),
            (false, true) => tag.trim_end_matches(" \u{b7} ").to_string(),
            _ => bare.to_string(),
        }
    }
}

/// Python `_claude_logged_in_count`: the default login and each account
/// with a login file (Linux keeps it in the account's config folder).
pub(crate) fn claude_logged_in_count_in(default_dir: &Path, accounts_root: Option<&Path>) -> usize {
    let mut dirs = vec![default_dir.to_path_buf()];
    if let Some(root) = accounts_root {
        dirs.extend(crate::session::ai_accounts_in(root, "claude").into_iter().map(|(n, _)| root.join(n).join("config")));
    }
    dirs.iter().filter(|d| d.join(".credentials.json").is_file()).count()
}

/// The subtitle of an AI tab running `cli` in `path` (Python `_ai_sub`).
pub(crate) fn ai_sub(path: &str, cli: &str) -> String {
    Logins::here().sub(path, cli)
}

pub(crate) fn ai_tab(label: &str, argv: Vec<String>, icon: &str, cwd: &str, hunt: bool) -> SavedTab {
    let cli = ai_cli_path_of(&argv).map(|(c, _)| c).unwrap_or_default();
    SavedTab {
        label: label.into(),
        sub: ai_sub(cwd, &cli),
        icon: icon.into(),
        argv,
        cwd: cwd.into(),
        color: None,
        asleep: false,
        preview: false,
        ai_sessions: None,
        tg: None,
        hunt,
        track_cwd: false,
        extra: Map::new(),
    }
}

/// The +AI dialog (Python `_on_add_ai`). Runs modal; `None` when cancelled.
/// `settings`: tabit's settings; `focused_cwd`: the focused tab's folder;
/// `used`: the session ids AI tabs hold, left out of the pick list;
/// `held`: (tmux session, tab title) of each live tab, for the running rows.
pub fn run_new_ai_dialog(
    parent: *mut c_void,
    settings: &Map<String, Value>,
    focused_cwd: Option<String>,
    used: HashSet<String>,
    held: Vec<(String, String)>,
) -> Option<NewAi> {
    let flag = |k: &str, d: bool| settings.get(k).and_then(|v| v.as_bool()).unwrap_or(d);
    let last = load_ai_last(&ai_last_file());
    let entries = load_ai_clis();
    let dlg = new_dialog(parent, tr("New AI tab"), &[(tr("Cancel"), GTK_RESPONSE_CANCEL), (tr("Open"), GTK_RESPONSE_OK)]);
    let grid = unsafe { gtk_grid_new() };
    unsafe {
        gtk_grid_set_row_spacing(grid, 6);
        gtk_grid_set_column_spacing(grid, 6);
        gtk_container_set_border_width(grid, 12);
    }
    let cli = unsafe { gtk_combo_box_text_new_with_entry() };
    fill_cli_combo(cli, &entries, last.get("cli").and_then(|v| v.as_str()).unwrap_or(""));
    let manage = unsafe { gtk_button_new_with_label(cstr(tr("Edit list…")).as_ptr()) };
    connect_void(manage, "clicked", move || run_manage_ai_clis(dlg, Some(cli)));
    let cli_box = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 4) };
    unsafe {
        gtk_widget_set_hexpand(cli, 1);
        gtk_box_pack_start(cli_box, cli, 1, 1, 0);
        gtk_box_pack_start(cli_box, manage, 0, 0, 0);
    }

    // which Claude login the tab uses (Settings > AI adds more)
    let accounts: Vec<(String, String)> = crate::session::ai_accounts_root("claude").map(|r| crate::session::ai_accounts_in(&r, "claude")).unwrap_or_default();
    let acct = unsafe { gtk_combo_box_text_new() };
    unsafe {
        gtk_combo_box_text_append(acct, cstr("").as_ptr(), cstr(tr("Default")).as_ptr());
        for (n, _) in &accounts {
            gtk_combo_box_text_append(acct, cstr(n).as_ptr(), cstr(n).as_ptr());
        }
        let want = last.get("account").and_then(|v| v.as_str()).unwrap_or("");
        if gtk_combo_box_set_active_id(acct, cstr(want).as_ptr()) == 0 {
            gtk_combo_box_set_active_id(acct, cstr("").as_ptr());
        }
        gtk_widget_set_tooltip_text(acct, cstr(tr("The Claude account this tab logs in with. Add one in Settings > AI.")).as_ptr());
    }
    let acct_lbl = label(tr("Account"));

    let path_default = default_folder(
        flag("shell_inherit_cwd", false),
        focused_cwd,
        last.get("path").and_then(|v| v.as_str()),
    );
    let path = unsafe { gtk_entry_new() };
    unsafe { gtk_entry_set_text(path, cstr(&path_default).as_ptr()) };
    let browse = unsafe { gtk_button_new_with_label(cstr(tr("Browse…")).as_ptr()) };
    connect_void(browse, "clicked", move || {
        let ch = new_file_chooser(dlg, tr("Working directory"), GTK_FILE_CHOOSER_ACTION_SELECT_FOLDER, tr("Select"));
        let cur = text_of(path);
        if Path::new(&cur).is_dir() {
            unsafe { gtk_file_chooser_set_current_folder(ch, cstr(&cur).as_ptr()) };
        }
        if unsafe { gtk_dialog_run(ch) } == GTK_RESPONSE_OK {
            if let Some(f) = file_chooser_filename(ch) {
                unsafe { gtk_entry_set_text(path, cstr(&f).as_ptr()) };
            }
        }
        unsafe { gtk_widget_destroy(ch) };
    });
    let path_box = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 4) };
    unsafe {
        gtk_widget_set_hexpand(path, 1);
        gtk_box_pack_start(path_box, path, 1, 1, 0);
        gtk_box_pack_start(path_box, browse, 0, 0, 0);
    }

    let resume_chk = unsafe { gtk_check_button_new_with_label(cstr(tr("Resume session")).as_ptr()) };
    unsafe {
        gtk_widget_set_tooltip_text(
            resume_chk,
            cstr(&trf("Unticked: start a new session.\nTicked: continue one: the Session ID below, or else the newest session in this folder that no AI tab holds.")).as_ptr(),
        )
    };
    let later_chk = unsafe { gtk_check_button_new_with_label(cstr(tr("Resume when tabit reopens")).as_ptr()) };
    unsafe {
        gtk_toggle_button_set_active(later_chk, i32::from(!flag("ai_fresh_on_restore", false)));
        gtk_widget_set_tooltip_text(
            later_chk,
            cstr(&trf("Ticked: after tabit restarts, this tab continues its session.\nClaude resumes this tab's own session: the new one, or the one it resumed.\nUnticked: it starts a new one each time.\nIn tmux, a still-running agent is always reattached; this only matters once the tmux session is gone (reboot, killed).")).as_ptr(),
        );
    }
    let sid = unsafe { gtk_entry_new() };
    unsafe {
        gtk_entry_set_placeholder_text(sid, cstr(tr("Session ID (optional)")).as_ptr());
        gtk_widget_set_tooltip_text(
            sid,
            cstr(&trf("Resume one specific session instead of the most recent one.\nWith an id, only that session: if this folder has no such session, the tab says so instead of opening another one.")).as_ptr(),
        );
    }
    // Python: a menu button with a down arrow that drops a popover list
    let pick = unsafe { crate::ui_util::ffi::gtk_button_new() };
    unsafe {
        crate::ui_util::ffi::gtk_button_set_image(pick, gtk_image_new_from_icon_name(cstr("pan-down-symbolic").as_ptr(), 4));
        gtk_widget_set_tooltip_text(pick, cstr(tr("Sessions of this folder that no AI tab holds")).as_ptr());
    }
    let sid_box = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 4) };
    unsafe {
        gtk_widget_set_hexpand(sid, 1);
        gtk_box_pack_start(sid_box, sid, 1, 1, 0);
        gtk_box_pack_start(sid_box, pick, 0, 0, 0);
    }
    let sid_lbl = label(tr("Session ID"));
    // true while a check runs off the GTK thread: a close would destroy
    // the dialog under that wait
    let busy = Rc::new(std::cell::Cell::new(false));
    {
        let b = Rc::clone(&busy);
        connect_event(dlg, "delete-event", move |_| b.get());
    }
    // destroyed under us (its X window killed): our ref keeps the pointer
    // valid, and `gone` says not to use or destroy it again
    let gone = Rc::new(std::cell::Cell::new(false));
    {
        let g = Rc::clone(&gone);
        connect_void(dlg, "destroy", move || g.set(true));
        unsafe { g_object_ref(dlg) };
    }
    let projects = tabit_server::usage::fetch::claude_default_dir().join("projects");
    // Python `_ai_session_ids_in_use`: the ids AI tabs hold, and those
    // `claude agents` says run now (asked again when the list opens)
    let mut clis = vec!["claude".to_string()];
    clis.extend(accounts.iter().map(|(_, c)| c.clone()));
    let used = InUse { held: used, running: Rc::new(RefCell::new(HashSet::new())) };
    {
        let (used, projects, busy, gone, clis) = (used.clone(), projects.clone(), Rc::clone(&busy), Rc::clone(&gone), clis.clone());
        connect_void(pick, "clicked", move || {
            // slow (`claude agents --json` per account): never on the GTK thread
            let clis = clis.clone();
            let running = wait_off_gtk(dlg, &busy, move || active_session_ids(&crate::ai_sessions::claude_active_sessions(&clis)));
            if gone.get() {
                return;
            }
            *used.running.borrow_mut() = running;
            let folder = expand_tilde(text_of(path).trim());
            let found = claude_free_sessions(&projects, &folder, &used.all(), 30);
            show_session_picker(pick, sid, &found);
        });
    }

    let hint = label("");
    add_class(hint, "session-sub");
    unsafe {
        gtk_label_set_line_wrap(hint, 1);
    }
    let tmux_chk = unsafe { gtk_check_button_new_with_label(cstr(tr("Run inside tmux session (survives tabit restart)")).as_ptr()) };
    unsafe {
        gtk_toggle_button_set_active(tmux_chk, i32::from(flag("ai_use_tmux", true)));
        gtk_widget_set_tooltip_text(
            tmux_chk,
            cstr(&trf("The agent keeps running when tabit closes; reopening the tab reattaches instead of starting over.\nDefault comes from Settings → +AI run in tmux; uncheck here for this session only.")).as_ptr(),
        );
    }
    let bypass_chk = unsafe { gtk_check_button_new_with_label(cstr(tr("Claude: bypass permissions (--dangerously-skip-permissions)")).as_ptr()) };
    unsafe {
        gtk_toggle_button_set_active(bypass_chk, i32::from(flag("ai_claude_bypass", false)));
        gtk_widget_set_tooltip_text(bypass_chk, cstr(tr("Launch claude with --dangerously-skip-permissions so the tab starts in bypass (not auto). Uncheck here for this session.")).as_ptr());
    }
    for w in [acct_lbl, acct, sid_lbl, sid_box, pick, bypass_chk] {
        unsafe { gtk_widget_set_no_show_all(w, 1) };
    }

    let newest_free = {
        let (used, projects) = (used.clone(), projects.clone());
        move |tool: &str, folder: &str| -> Option<FreeSession> {
            if !is_claude(tool) {
                return None;
            }
            claude_free_sessions(&projects, &expand_tilde(if folder.is_empty() { "~" } else { folder }), &used.all(), 1).into_iter().next()
        }
    };
    let newest_free = Rc::new(newest_free);
    let has_accounts = !accounts.is_empty();
    let update: Rc<dyn Fn()> = {
        let newest_free = Rc::clone(&newest_free);
        Rc::new(move || {
            let on = active(resume_chk);
            let tool = combo_text(cli);
            unsafe {
                for w in [sid_lbl, sid_box, sid] {
                    gtk_widget_set_visible(w, i32::from(on));
                }
                gtk_widget_set_visible(pick, i32::from(on && is_claude(&tool)));
                gtk_widget_set_visible(bypass_chk, i32::from(is_claude(&tool)));
                for w in [acct_lbl, acct] {
                    gtk_widget_set_visible(w, i32::from(has_accounts && is_claude(&tool)));
                }
            }
            let entries = load_ai_clis();
            let given = text_of(sid);
            let found = if on && given.trim().is_empty() { newest_free(&tool, text_of(path).trim()) } else { None };
            let when = found.as_ref().map(|f| ago(f.mtime)).unwrap_or_default();
            let newest = found.as_ref().map(|f| (f.id.as_str(), f.title.as_str(), when.as_str()));
            let text = try_hint(&entries, &tool, on, active(later_chk), &given, newest);
            unsafe { gtk_label_set_text(hint, cstr(&text).as_ptr()) };
        })
    };
    for (w, sig) in [(cli, "changed"), (resume_chk, "toggled"), (later_chk, "toggled"), (sid, "changed")] {
        let u = Rc::clone(&update);
        connect_void(w, sig, move || u());
    }
    // the hint names the session it would resume: follow the folder once
    // typing pauses (it reads session files). Bumped again when the dialog
    // goes, so a timer still pending then does nothing.
    let path_wait = Rc::new(RefCell::new(0u64));
    {
        let wait = Rc::clone(&path_wait);
        let u = Rc::clone(&update);
        connect_void(path, "changed", move || {
            let n = {
                let mut w = wait.borrow_mut();
                *w += 1;
                *w
            };
            let (wait, u) = (Rc::clone(&wait), Rc::clone(&u));
            timeout_add(400, move || {
                if *wait.borrow() == n {
                    u();
                }
                false
            });
        });
    }

    // agents left running in tmux: the only trace of them after a restart
    let live_box = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, 4) };
    unsafe { crate::ui_util::ffi::gtk_widget_set_margin_top(live_box, 8) };
    let attach_pick: Rc<RefCell<Attach>> = Rc::new(RefCell::new(None));
    let refresh_live: LateFn = Rc::new(RefCell::new(None));
    let refresh: Rc<dyn Fn()> = {
        let (attach_pick, refresh_live) = (Rc::clone(&attach_pick), Rc::clone(&refresh_live));
        Rc::new(move || {
            tabit_vte::gtk::container_clear(live_box);
            let rows = crate::ai_sessions::tmux_ai_sessions();
            let head = label(if rows.is_empty() { tr("No AI sessions running in tmux") } else { tr("Running AI sessions (tmux):") });
            add_class(head, "session-sub");
            unsafe { gtk_box_pack_start(live_box, head, 0, 0, 0) };
            for (name, cli_name, spath, attached) in rows {
                let r = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6) };
                let shown = format!("{cli_name} · {}", crate::tmux_ui::short_path(&spath));
                let l = label(&shown);
                unsafe {
                    gtk_label_set_ellipsize(l, 2);
                    gtk_label_set_max_width_chars(l, 26);
                    gtk_widget_set_hexpand(l, 1);
                    gtk_widget_set_tooltip_text(l, cstr(&format!("{name}\n{spath}")).as_ptr());
                    gtk_box_pack_start(r, l, 1, 1, 0);
                }
                // which tab has it open, or "open" when attached elsewhere
                if let Some(tag) = crate::tmux_ui::open_tag_label(crate::serial::held_by(&held, &name), attached) {
                    unsafe { gtk_box_pack_start(r, tag, 0, 0, 0) };
                }
                let att = unsafe { gtk_button_new_with_label(cstr(tr("Attach")).as_ptr()) };
                unsafe {
                    gtk_widget_set_tooltip_text(att, cstr(tr("Open this running agent in a new tab")).as_ptr());
                    gtk_widget_set_can_focus(att, 0);
                }
                {
                    let (pickc, n, c, p) = (Rc::clone(&attach_pick), name.clone(), cli_name.clone(), spath.clone());
                    connect_void(att, "clicked", move || {
                        *pickc.borrow_mut() = Some((n.clone(), c.clone(), p.clone()));
                        unsafe { gtk_dialog_response(dlg, GTK_RESPONSE_OK) };
                    });
                }
                let copy = crate::ui_util::copy_name_button(&name);
                let kill = crate::ui_util::flat_icon_button("user-trash-symbolic", tr("Kill this session (the agent stops)"));
                {
                    let (n, rl) = (name.clone(), Rc::clone(&refresh_live));
                    connect_void(kill, "clicked", move || {
                        if crate::ui_util::confirm(dlg, tr("Kill AI session"), &format!("Kill AI session “{n}”?\nIts running programs will be terminated."), tr("Kill")) {
                            crate::session::tmux_kill_session(&n);
                            let f = rl.borrow().clone();
                            if let Some(f) = f {
                                f();
                            }
                        }
                    });
                }
                unsafe {
                    gtk_box_pack_start(r, att, 0, 0, 0);
                    gtk_box_pack_start(r, copy, 0, 0, 0);
                    gtk_box_pack_start(r, kill, 0, 0, 0);
                    gtk_box_pack_start(live_box, r, 0, 0, 0);
                }
            }
            unsafe { gtk_widget_show_all(live_box) };
        })
    };
    *refresh_live.borrow_mut() = Some(Rc::clone(&refresh));
    refresh();

    unsafe {
        let at = |w: *mut c_void, l: c_int, t: c_int, wd: c_int| gtk_grid_attach(grid, w, l, t, wd, 1);
        at(label("CLI"), 0, 0, 1);
        at(cli_box, 1, 0, 1);
        at(acct_lbl, 0, 1, 1);
        at(acct, 1, 1, 1);
        at(label(tr("Path")), 0, 2, 1);
        at(path_box, 1, 2, 1);
        at(resume_chk, 1, 3, 1);
        at(sid_lbl, 0, 4, 1);
        at(sid_box, 1, 4, 1);
        at(later_chk, 1, 5, 1);
        at(tmux_chk, 1, 6, 1);
        at(bypass_chk, 1, 7, 1);
        at(hint, 0, 8, 2);
        at(gtk_separator_new(GTK_ORIENTATION_HORIZONTAL), 0, 9, 2);
        at(live_box, 0, 10, 2);
        gtk_container_add(gtk_dialog_get_content_area(dlg), grid);
        gtk_dialog_set_default_response(dlg, GTK_RESPONSE_OK);
        // Python: Enter in the CLI box opens too
        for e in [path, sid, gtk_bin_get_child(cli)] {
            gtk_entry_set_activates_default(e, 1);
        }
        // and on a check box or the combo
        crate::ui_util::enter_is_ok(dlg);
        gtk_widget_show_all(dlg);
    }
    update();
    // what runs now, asked once off the GTK thread: the hint's "newest
    // free session" follows when the answer comes
    {
        let got: std::sync::Arc<std::sync::Mutex<Option<HashSet<String>>>> = Default::default();
        let g2 = std::sync::Arc::clone(&got);
        std::thread::spawn(move || {
            let ids = active_session_ids(&crate::ai_sessions::claude_active_sessions(&clis));
            *g2.lock().unwrap_or_else(|e| e.into_inner()) = Some(ids);
        });
        let (used, u, gone) = (used.clone(), Rc::clone(&update), Rc::clone(&gone));
        timeout_add(200, move || {
            if gone.get() {
                return false;
            }
            let Some(ids) = got.lock().unwrap_or_else(|e| e.into_inner()).take() else {
                return true;
            };
            *used.running.borrow_mut() = ids;
            u();
            false
        });
    }

    let mut out = None;
    loop {
        if unsafe { gtk_dialog_run(dlg) } != GTK_RESPONSE_OK {
            break;
        }
        if let Some((name, cli_name, spath)) = attach_pick.borrow_mut().take() {
            // Python attach_session: the agent's own session, attached
            let inner = ai_argv(&cli_name, &spath, &[], &AiOpts { bypass: flag("ai_claude_bypass", false), ..Default::default() }, &AiTokens::real());
            let argv = ai_tmux_wrap(&inner, &name);
            let cwd = if Path::new(&spath).is_dir() { spath.clone() } else { "~".into() };
            out = Some(NewAi::Attach(ai_tab(&cli_name, argv, ICON_AI_TMUX, &cwd, false)));
            break;
        }
        let tool = combo_text(cli);
        if tool.is_empty() {
            break;
        }
        let raw = text_of(path);
        let cwd = expand_tilde(if raw.trim().is_empty() { "~" } else { raw.trim() });
        // an account is its own claude: the path of its wrapper
        let account = if has_accounts && is_claude(&tool) {
            let id = unsafe { ptr_to_string(gtk_combo_box_get_active_id(acct)) };
            (!id.is_empty()).then_some(id)
        } else {
            None
        };
        let run = account.as_ref().and_then(|a| accounts.iter().find(|(n, _)| n == a)).map(|(_, c)| c.clone()).unwrap_or_else(|| tool.clone());
        let newest = newest_free(&tool, &cwd).map(|f| f.id);
        let (now, resume_id) = pick_resume(active(resume_chk), &text_of(sid), &tool, newest.as_deref());
        if let Some(rid) = resume_id.as_deref().filter(|_| is_claude(&tool)) {
            // two Claudes writing one session fork its history
            let mut clis = vec!["claude".to_string()];
            clis.extend(accounts.iter().map(|(_, c)| c.clone()));
            // slow (`claude agents --json` per account): never on the GTK thread
            let open = wait_off_gtk(dlg, &busy, move || crate::ai_sessions::claude_active_sessions(&clis))
                .into_iter()
                .find(|d| d.get("sessionId").and_then(|v| v.as_str()) == Some(rid) && d.get("kind").and_then(|v| v.as_str()) != Some("background"));
            if gone.get() {
                break;
            }
            if let Some(d) = open {
                let s = |k: &str| d.get(k).map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string())).unwrap_or_else(|| "?".into());
                let text = trf(format!(
                    "This session is already open\n\nClaude runs it in {} (process {}). Two Claudes writing one session fork its history, and a later resume can land on the older part. Close the other one first.",
                    s("cwd"),
                    s("pid")
                ));
                if !confirm(dlg, tr("Session already open"), &text, tr("Open anyway")) {
                    continue; // the +AI dialog stays open
                }
            }
        }
        let later = active(later_chk);
        let use_tmux = active(tmux_chk);
        let entries = load_ai_clis();
        let (launch, stored, icon) = crate::ai_launch::ai_launch_pair_here(&crate::ai_launch::LaunchReq {
            cli: run.clone(),
            cwd: cwd.clone(),
            tries: cli_tries(&entries, &tool),
            opts: AiOpts { bypass: active(bypass_chk) && is_claude(&tool), ..Default::default() },
            tmux: use_tmux,
            continue_now: now,
            resume_later: later,
            new_sid: crate::ai_launch::ai_takes_new_id(&run).then(crate::ai_launch::uuid4),
            resume_id,
            account: account.clone(),
        });
        let title = match &account {
            Some(a) => format!("{tool} · {a}"),
            None => tool.clone(),
        };
        // a tab that resumes later looks for its session even while its
        // stored command is still a plain start
        out = Some(NewAi::Tab(ai_tab(&title, stored, icon, &cwd, later), launch));
        save_ai_last(&ai_last_file(), &tool, &cwd, use_tmux, account.as_deref());
        break;
    }
    *path_wait.borrow_mut() += 1;
    unsafe {
        if !gone.get() {
            gtk_widget_destroy(dlg);
        }
        g_object_unref(dlg);
    }
    out
}

/// The session ids the +AI pick list leaves out: those AI tabs hold, and
/// those running now anywhere (`claude agents`).
#[derive(Clone)]
struct InUse {
    held: HashSet<String>,
    running: Rc<RefCell<HashSet<String>>>,
}

impl InUse {
    fn all(&self) -> HashSet<String> {
        self.held.union(&self.running.borrow()).cloned().collect()
    }
}

/// The session ids in `claude agents --json` entries (Python
/// `_ai_session_ids_in_use`, its first half).
pub(crate) fn active_session_ids(found: &[Value]) -> HashSet<String> {
    found.iter().filter_map(|d| d.get("sessionId").and_then(|v| v.as_str())).filter(|s| !s.is_empty()).map(str::to_string).collect()
}

/// Run `work` on a worker thread and wait for its result (sent back with
/// `idle_add`) while GTK keeps drawing. `dlg` is insensitive meanwhile;
/// `busy` makes its delete-event handler hold back a close until then.
fn wait_off_gtk<T: Send + 'static>(dlg: W, busy: &Rc<std::cell::Cell<bool>>, work: impl FnOnce() -> T + Send + 'static) -> T {
    let slot: std::sync::Arc<std::sync::Mutex<Option<T>>> = std::sync::Arc::new(std::sync::Mutex::new(None));
    let s2 = std::sync::Arc::clone(&slot);
    std::thread::spawn(move || {
        let v = work();
        idle_add(move || *s2.lock().unwrap_or_else(|e| e.into_inner()) = Some(v));
    });
    busy.set(true);
    // GTK drops the grab of a modal dialog made insensitive: put it back
    // after, or tabit's window takes clicks while the dialog still runs
    let had_grab = unsafe { wait_ffi::gtk_widget_has_grab(dlg) } != 0;
    unsafe { gtk_widget_set_sensitive(dlg, 0) };
    let v = loop {
        if let Some(v) = slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
            break v;
        }
        // blocks until an event or the idle above comes
        unsafe { gtk_main_iteration_do(1) };
    };
    unsafe {
        gtk_widget_set_sensitive(dlg, 1);
        if had_grab && wait_ffi::gtk_widget_has_grab(dlg) == 0 {
            wait_ffi::gtk_grab_add(dlg);
        }
    }
    busy.set(false);
    v
}

mod wait_ffi {
    extern "C" {
        pub fn gtk_widget_has_grab(w: *mut libc::c_void) -> libc::c_int;
        pub fn gtk_grab_add(w: *mut libc::c_void);
    }
}

/// The list of a folder's free Claude sessions (Python's pick popover):
/// title, when, short id, the last prompt; the last reply on hover. A
/// pick fills `sid` and closes the popover.
fn show_session_picker(pick: *mut c_void, sid: *mut c_void, found: &[FreeSession]) {
    use crate::ui_util::ffi as uf;
    let pop = unsafe { uf::gtk_popover_new(pick) };
    // under the button like Python's menu button, nothing picked yet
    unsafe { uf::gtk_popover_set_position(pop, uf::GTK_POS_BOTTOM) };
    let sw = unsafe { gtk_scrolled_window_new(std::ptr::null_mut(), std::ptr::null_mut()) };
    let lb = unsafe { gtk_list_box_new() };
    unsafe {
        gtk_scrolled_window_set_policy(sw, GTK_POLICY_NEVER, GTK_POLICY_AUTOMATIC);
        uf::gtk_scrolled_window_set_propagate_natural_height(sw, 1);
        uf::gtk_scrolled_window_set_max_content_height(sw, 360);
        gtk_widget_set_size_request(sw, 440, -1); // wide enough for a title
        tabit_vte::gtk::gtk_list_box_set_selection_mode(lb, 0); // GTK_SELECTION_NONE
        gtk_container_add(sw, lb);
        gtk_container_add(pop, sw);
    }
    let ids: Rc<RefCell<HashMap<usize, String>>> = Rc::new(RefCell::new(HashMap::new()));
    if found.is_empty() {
        let row = unsafe { gtk_list_box_row_new() };
        let l = unsafe { gtk_label_new(cstr(tr("No other sessions in this folder")).as_ptr()) };
        crate::ui_util::set_margin(l, 10);
        unsafe {
            gtk_list_box_row_set_selectable(row, 0);
            gtk_container_add(row, l);
            gtk_container_add(lb, row);
        }
    }
    for s in found {
        let row = unsafe { gtk_list_box_row_new() };
        let vb = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, 2) };
        crate::ui_util::set_margin(vb, 6);
        let t = label("");
        let sub = label(&format!("{} · {}", trf(ago(s.mtime)), &s.id[..8]));
        add_class(sub, "dim-label");
        unsafe {
            let esc = glib_markup_escape(&s.title);
            uf::gtk_label_set_markup(t, cstr(&format!("<b>{esc}</b>")).as_ptr());
            gtk_label_set_ellipsize(t, 3);
            gtk_box_pack_start(vb, t, 0, 0, 0);
            gtk_box_pack_start(vb, sub, 0, 0, 0);
        }
        if let Some(q) = &s.last_prompt {
            let q: String = trf("You: \0").replace('\0', &q.split_whitespace().collect::<Vec<_>>().join(" ")).chars().take(165).collect();
            let ql = label(&q);
            unsafe {
                gtk_label_set_ellipsize(ql, 3);
                gtk_box_pack_start(vb, ql, 0, 0, 0);
            }
        }
        if let Some(a) = &s.last_reply {
            let a: String = if a.chars().count() <= 400 { a.clone() } else { format!("{}…", a.chars().take(400).collect::<String>()) };
            unsafe { gtk_widget_set_tooltip_text(row, cstr(&format!("Claude: {a}")).as_ptr()) };
        }
        unsafe {
            gtk_container_add(row, vb);
            gtk_container_add(lb, row);
        }
        ids.borrow_mut().insert(row as usize, s.id.clone());
    }
    connect_ptr(lb, "row-activated", move |row| {
        if let Some(id) = ids.borrow().get(&(row as usize)) {
            unsafe {
                gtk_entry_set_text(sid, cstr(id).as_ptr());
                uf::gtk_popover_popdown(pop);
            }
        }
    });
    // a closed popover is not needed again: the next click builds a fresh one
    connect_void(pop, "closed", move || unsafe { gtk_widget_destroy(pop) });
    unsafe {
        gtk_widget_show_all(sw);
        uf::gtk_popover_popup(pop);
    }
}

/// GLib's markup escape, for a session title shown in bold.
fn glib_markup_escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

// ---- rename an AI tab -----------------------------------------------------

/// What the rename popover of a tab gives back. `ai` only for an AI tab:
/// (resume when tabit reopens, run in tmux, account when one is shown).
pub struct RenameOut {
    pub name: String,
    pub color: Option<String>,
    pub ai: Option<(bool, bool, Option<String>)>,
}

/// The AI boxes of the rename popover: what the tab does now, and the
/// tab program's logins ((name, cli); `cur_account` "" for Default).
pub struct AiBoxes {
    pub has_resume: bool,
    pub in_tmux: bool,
    pub prog: String,
    pub accounts: Vec<(String, String)>,
    pub cur_account: String,
}

/// A swatch's colour (None for ungrouped) and its check mark label.
type Mark = (Option<String>, W);

/// Python `_build_color_swatch_grid` (include_none): None and the 13 base
/// colours in two rows, then "More colors (64)". A click only marks the
/// pick; returns (the box, the colour now picked).
pub fn swatch_grid(current: Option<&str>, used: &HashSet<String>, names: &Map<String, Value>) -> (W, Rc<RefCell<Option<String>>>) {
    use crate::ui_util::ffi as uf;
    let used: HashSet<String> = used.iter().filter(|c| Some(c.as_str()) != current).cloned().collect();
    let color_box = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, 8) };
    unsafe {
        uf::gtk_widget_set_margin_top(color_box, 6);
        uf::gtk_widget_set_margin_bottom(color_box, 4);
    }
    let picked: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(current.map(str::to_string)));
    // (colour, its check mark label) of every swatch, to move the mark
    let marks: Rc<RefCell<Vec<Mark>>> = Rc::new(RefCell::new(Vec::new()));
    let hex = crate::theme::group_hex_map();
    let add = |row: W, c: Option<&str>, size: i32| {
        let btn = unsafe { crate::ui_util::ffi::gtk_button_new() };
        unsafe { gtk_widget_set_can_focus(btn, 0) };
        add_class(btn, "color-swatch");
        let tip = match c {
            None => tr("None (Ungrouped)").to_string(),
            Some(c) => {
                let n = crate::theme::group_shown(c, Some(&Value::Object(names.clone())));
                if used.contains(c) { trf(format!("{n} (In use)")) } else { n }
            }
        };
        unsafe { gtk_widget_set_tooltip_text(btn, cstr(&tip).as_ptr()) };
        let overlay = unsafe { tabit_vte::gtk::gtk_overlay_new() };
        let dot = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 0) };
        unsafe {
            gtk_widget_set_size_request(dot, size, size);
            tabit_vte::gtk::gtk_widget_set_valign(dot, 3);
            tabit_vte::gtk::gtk_widget_set_halign(dot, 3);
        }
        add_class(dot, "group-dot");
        add_class(dot, &format!("grp-{}", c.unwrap_or("none")));
        let mark = if current == c { if c.is_none() { "✕" } else { "✔" } } else { "" };
        let check = unsafe { gtk_label_new(cstr(mark).as_ptr()) };
        add_class(check, "swatch-check");
        let light = c.and_then(|c| hex.get(c)).filter(|h| h.len() == 7).is_some_and(|h| {
            let v = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).unwrap_or(0) as f64;
            0.299 * v(1) + 0.587 * v(3) + 0.114 * v(5) >= 200.0
        });
        if light {
            add_class(check, "dark-text");
        }
        unsafe {
            gtk_box_pack_start(dot, check, 1, 1, 0);
            gtk_container_add(overlay, dot);
        }
        if c.is_some_and(|c| used.contains(c)) {
            let badge = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 0) };
            unsafe {
                gtk_widget_set_size_request(badge, 6, 6);
                tabit_vte::gtk::gtk_widget_set_valign(badge, 1); // START
                tabit_vte::gtk::gtk_widget_set_halign(badge, 2); // END
                add_class(badge, "in-use-badge");
                tabit_vte::gtk::gtk_overlay_add_overlay(overlay, badge);
            }
        }
        unsafe {
            gtk_container_add(btn, overlay);
            gtk_box_pack_start(row, btn, 0, 0, 0);
        }
        marks.borrow_mut().push((c.map(str::to_string), check));
        let (picked, marks, c) = (Rc::clone(&picked), Rc::clone(&marks), c.map(str::to_string));
        connect_void(btn, "clicked", move || {
            for (k, l) in marks.borrow().iter() {
                let m = if *k == c { if k.is_none() { "✕" } else { "✔" } } else { "" };
                unsafe { gtk_label_set_text(*l, cstr(m).as_ptr()) };
            }
            *picked.borrow_mut() = c.clone();
        });
    };
    let mut base: Vec<Option<&str>> = vec![None];
    base.extend(crate::theme::BASE_GROUP_COLORS.iter().map(|(c, _)| Some(*c)));
    let half = base.len().div_ceil(2);
    let (row1, row2) = unsafe { (gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 8), gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 8)) };
    unsafe {
        gtk_box_pack_start(color_box, row1, 0, 0, 0);
        gtk_box_pack_start(color_box, row2, 0, 0, 0);
    }
    for (i, c) in base.iter().enumerate() {
        add(if i < half { row1 } else { row2 }, *c, 22);
    }
    let rgb: Vec<&str> = crate::theme::all_group_colors().iter().map(|(c, _)| c.as_str()).filter(|c| c.starts_with("rgb")).collect();
    let exp = unsafe { gtk_expander_new(cstr(&trf(format!("More colors ({})", rgb.len()))).as_ptr()) };
    let rgb_box = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, 4) };
    unsafe {
        gtk_expander_set_expanded(exp, i32::from(current.is_some_and(|c| c.starts_with("rgb"))));
        uf::gtk_widget_set_margin_top(rgb_box, 4);
    }
    for chunk in rgb.chunks(8) {
        let r = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 4) };
        for c in chunk {
            add(r, Some(c), 20);
        }
        unsafe { gtk_box_pack_start(rgb_box, r, 0, 0, 0) };
    }
    unsafe {
        gtk_container_add(exp, rgb_box);
        gtk_box_pack_start(color_box, exp, 0, 0, 0);
    }
    (color_box, picked)
}

/// Python `_rename_session`: a popover to the right of the tab's row with
/// the name and OK, for an AI tab "Resume when tabit reopens", tmux and the
/// account, then the group colour swatches. Enter or OK applies, Esc closes.
/// Gives the popover, for its "closed" signal.
#[allow(clippy::too_many_arguments)]
pub fn show_rename_popover(
    row: W,
    initial: &str,
    ai: Option<AiBoxes>,
    cur_color: Option<&str>,
    used: &HashSet<String>,
    names: &Map<String, Value>,
    apply: impl Fn(RenameOut) + 'static,
) -> W {
    use crate::ui_util::ffi as uf;
    let pop = unsafe { uf::gtk_popover_new(row) };
    unsafe {
        uf::gtk_popover_set_position(pop, uf::GTK_POS_RIGHT);
        gtk_popover_set_modal(pop, 1);
    }
    let vbox = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, 6) };
    crate::ui_util::set_margin(vbox, 8);
    let hbox = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6) };
    let entry = unsafe { gtk_entry_new() };
    let ok = unsafe { gtk_button_new_with_label(cstr(tr("OK")).as_ptr()) };
    add_class(ok, "suggested-action");
    unsafe {
        gtk_entry_set_text(entry, cstr(initial).as_ptr());
        uf::gtk_entry_set_width_chars(entry, 18);
        gtk_box_pack_start(hbox, entry, 1, 1, 0);
        gtk_box_pack_start(hbox, ok, 0, 0, 0);
        gtk_box_pack_start(vbox, hbox, 1, 1, 0);
    }
    let ai_w = ai.map(|a| {
        let resume_chk = unsafe { gtk_check_button_new_with_label(cstr(tr("Resume when tabit reopens")).as_ptr()) };
        let tmux_chk = unsafe { gtk_check_button_new_with_label(cstr(tr("Run inside tmux session")).as_ptr()) };
        unsafe {
            gtk_toggle_button_set_active(resume_chk, i32::from(a.has_resume));
            gtk_widget_set_tooltip_text(
                resume_chk,
                cstr(&trf("Ticked: after tabit restarts, this tab continues its session. Unticked: it starts a new one.\nIn tmux, a still-running agent is always reattached.")).as_ptr(),
            );
            gtk_toggle_button_set_active(tmux_chk, i32::from(a.in_tmux));
            gtk_widget_set_tooltip_text(
                tmux_chk,
                cstr(&trf("Takes effect the next time this tab starts — the process running now stays where it is.\nUnticking leaves an existing tmux session running; close it from + tmux.")).as_ptr(),
            );
            gtk_box_pack_start(vbox, resume_chk, 0, 0, 0);
            gtk_box_pack_start(vbox, tmux_chk, 0, 0, 0);
        }
        let acct = (!a.accounts.is_empty()).then(|| {
            let cb = unsafe { gtk_combo_box_text_new() };
            unsafe {
                gtk_combo_box_text_append(cb, cstr("").as_ptr(), cstr(&trf(format!("Account: {}", tr("Default")))).as_ptr());
                for (n, _) in &a.accounts {
                    gtk_combo_box_text_append(cb, cstr(n).as_ptr(), cstr(&trf(format!("Account: {n}"))).as_ptr());
                }
                gtk_combo_box_set_active_id(cb, cstr(&a.cur_account).as_ptr());
                let prog = &a.prog;
                let who = format!("{}{}", prog.get(..1).unwrap_or("").to_uppercase(), prog.get(1..).unwrap_or(""));
                gtk_widget_set_tooltip_text(
                    cb,
                    cstr(&trf(format!("Another account goes on with this conversation in this tab, now: {prog} restarts and resumes the same session.\nNot while {who} is working or asking something."))).as_ptr(),
                );
                gtk_box_pack_start(vbox, cb, 0, 0, 0);
            }
            cb
        });
        (resume_chk, tmux_chk, acct)
    });
    let (color_box, picked) = swatch_grid(cur_color, used, names);
    unsafe {
        gtk_box_pack_start(vbox, color_box, 0, 0, 0);
        gtk_container_add(pop, vbox);
        gtk_widget_show_all(vbox);
    }
    let apply = Rc::new(apply);
    let go = Rc::new(move || {
        let out = RenameOut {
            name: text_of(entry).trim().to_string(),
            color: picked.borrow().clone(),
            ai: ai_w.map(|(r, t, a)| (active(r), active(t), a.map(|cb| unsafe { ptr_to_string(gtk_combo_box_get_active_id(cb)) }))),
        };
        unsafe { uf::gtk_popover_popdown(pop) };
        apply(out);
    });
    {
        let g = Rc::clone(&go);
        connect_void(entry, "activate", move || g());
    }
    {
        let g = Rc::clone(&go);
        connect_void(ok, "clicked", move || g());
    }
    connect_void(pop, "closed", move || unsafe { gtk_widget_destroy(pop) });
    unsafe {
        uf::gtk_popover_popup(pop);
        tabit_vte::gtk::gtk_widget_grab_focus(entry);
        tabit_vte::gtk::gtk_editable_select_region(entry, 0, -1);
    }
    pop
}

extern "C" {
    fn gtk_popover_set_modal(p: *mut c_void, on: c_int);
    fn gtk_expander_new(label: *const c_char) -> *mut c_void;
    fn gtk_expander_set_expanded(e: *mut c_void, on: c_int);
}

/// The folder the +AI dialog starts with (Python `_on_add_ai`): the last
/// one used, or home; the focused tab's folder instead when "open new tabs
/// in the current tab's folder" is on and that folder is known.
pub fn default_folder(inherit: bool, focused_cwd: Option<String>, last_path: Option<&str>) -> String {
    match focused_cwd.filter(|c| inherit && !c.is_empty()) {
        Some(c) => c,
        None => last_path.filter(|p| !p.is_empty()).map(str::to_string).unwrap_or_else(|| expand_tilde("~")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn running_claude_sessions_are_in_use() {
        let found = vec![json!({"sessionId": "a", "kind": "background"}), json!({"sessionId": ""}), json!({"pid": 3}), json!({"sessionId": "b"})];
        let ids = active_session_ids(&found);
        assert_eq!(ids, ["a".to_string(), "b".to_string()].into_iter().collect());
        let used = InUse { held: ["c".to_string()].into_iter().collect(), running: Rc::new(RefCell::new(ids)) };
        assert_eq!(used.all().len(), 3);
    }

    #[test]
    fn ai_subs_put_the_account_first_with_two_logins() {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("tabit-logins-{}", crate::ai_launch::uuid4()));
        let (def, root) = (d.join("default"), d.join("accounts"));
        let work_cli = root.join("work/bin/claude");
        std::fs::create_dir_all(work_cli.parent().unwrap()).unwrap();
        std::fs::create_dir_all(root.join("work/config")).unwrap();
        std::fs::create_dir_all(&def).unwrap();
        std::fs::write(&work_cli, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&work_cli, std::fs::Permissions::from_mode(0o755)).unwrap();
        // no login file yet: none counts
        assert_eq!(claude_logged_in_count_in(&def, Some(&root)), 0);
        std::fs::write(def.join(".credentials.json"), "{}").unwrap();
        assert_eq!(claude_logged_in_count_in(&def, Some(&root)), 1);
        let one = Logins { count: 1, root: Some(root.clone()) };
        assert_eq!(one.tag("claude"), "");
        std::fs::write(root.join("work/config/.credentials.json"), "{}").unwrap();
        assert_eq!(claude_logged_in_count_in(&def, Some(&root)), 2);
        let two = Logins { count: 2, root: Some(root.clone()) };
        let work = work_cli.to_string_lossy().into_owned();
        assert_eq!(two.tag("claude"), "@Default \u{b7} ");
        assert_eq!(two.tag(&work), "@work \u{b7} ");
        assert_eq!(two.tag("codex"), "");
        let home = expand_tilde("~");
        assert_eq!(two.sub(&format!("{home}/p"), &work), "@work \u{b7} ~/p");
        assert_eq!(two.sub("", &work), "");
        assert_eq!(one.sub("~/p", "claude"), "~/p");
        // a saved tab gains the tag, or loses it with one login left
        let argv = ai_argv(&work, "/p", &[], &AiOpts::default(), &AiTokens::real());
        assert_eq!(two.account_sub(&argv, "~/p"), "@work \u{b7} ~/p");
        assert_eq!(two.account_sub(&argv, "@work \u{b7} ~/p"), "@work \u{b7} ~/p");
        assert_eq!(one.account_sub(&argv, "@work \u{b7} ~/p"), "~/p");
        assert_eq!(two.account_sub(&argv, ""), "@work");
        // not a Claude tab: as it was
        let codex = ai_argv("codex", "/p", &[], &AiOpts::default(), &AiTokens::real());
        assert_eq!(two.account_sub(&codex, "~/p"), "~/p");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn default_folder_follows_the_inherit_setting() {
        let home = expand_tilde("~");
        let f = || Some("/srv/work".to_string());
        assert_eq!(default_folder(true, f(), Some("/last")), "/srv/work");
        assert_eq!(default_folder(false, f(), Some("/last")), "/last");
        // unknown folder: the last one, then home
        assert_eq!(default_folder(true, None, Some("/last")), "/last");
        assert_eq!(default_folder(true, Some(String::new()), None), home);
        assert_eq!(default_folder(false, None, Some("")), home);
    }

    const SID: &str = "0f0e0d0c-1111-2222-3333-444455556666";

    #[test]
    fn hint_says_what_runs_now_and_later() {
        let e = default_ai_clis();
        assert_eq!(try_hint(&e, "claude", false, true, "", None), "Now: new session\nAfter restart: continue");
        assert_eq!(try_hint(&e, "codex", true, false, "", None), "Now: resume --last → plain\nAfter restart: new session");
        assert_eq!(try_hint(&e, "mine", true, true, "", None), "Now: --continue → resume --last → --resume latest → plain\nAfter restart: continue");
        assert_eq!(try_hint(&e, "claude", true, true, SID, None), format!("Now: --resume {SID} only\nAfter restart: this session"));
        assert_eq!(
            try_hint(&e, "claude", true, true, "", Some((SID, "Fix it", "2 h ago"))),
            "Now: the newest free session, “Fix it” (2 h ago, 0f0e0d0c)\nAfter restart: this session"
        );
        assert_eq!(try_hint(&e, "claude", true, false, "", None), "Now: no session to resume here, so a new one\nAfter restart: new session");
    }

    #[test]
    fn resume_choice_follows_python() {
        assert_eq!(pick_resume(false, SID, "claude", None), (false, None));
        assert_eq!(pick_resume(true, SID, "codex", None), (true, Some(SID.into())));
        assert_eq!(pick_resume(true, "", "claude", Some(SID)), (true, Some(SID.into())));
        assert_eq!(pick_resume(true, "", "claude", None), (false, None));
        assert_eq!(pick_resume(true, "", "codex", None), (true, None));
    }

    #[test]
    fn edited_rows_keep_resume_id_and_drop_doubles() {
        let old = vec![AiCliEntry { cli: "claude".into(), tries: vec![], resume_id: Some("-r {id}".into()) }];
        let rows = vec![("claude".to_string(), "--continue || -c".to_string()), ("claude".into(), "x".into()), (" ".into(), "y".into()), ("mine".into(), "".into())];
        let got = rows_to_entries(&rows, &old);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0], AiCliEntry { cli: "claude".into(), tries: vec!["--continue".into(), "-c".into()], resume_id: Some("-r {id}".into()) });
        assert!(got[1].tries.is_empty());
        assert_eq!(rows_to_entries(&[], &old), default_ai_clis());
    }

    #[test]
    fn rename_boxes_rebuild_the_command() {
        let t = AiTokens { hooks_file: "/h/claude-hooks.json".into(), notify_file: "/h/n.sh".into() };
        let e = default_ai_clis();
        let o = AiOpts { model: "opus".into(), ..Default::default() };
        let with_id = ai_argv("claude", "/w", &tries_with_id("claude", &[], SID, &e), &o, &t);
        assert!(rename_has_resume(&with_id, false));
        // nothing moved: the command stays
        assert!(rename_new_argv(&with_id, false, true, false, &e, &t).is_none());
        // tmux on: the session id survives inside the wrapper
        let (argv, icon, hunt) = rename_new_argv(&with_id, false, true, true, &e, &t).unwrap();
        assert_eq!(icon, ICON_AI_TMUX);
        assert!(hunt);
        assert_eq!(ai_tmux_unwrap(&argv).0, with_id);
        // resume off: a plain start, model kept
        let (plain, icon, hunt) = rename_new_argv(&with_id, false, false, false, &e, &t).unwrap();
        assert_eq!((icon, hunt), (ICON_AI, false));
        assert_eq!(plain[2], "cd /w || exit 1; exec claude --settings /h/claude-hooks.json --model opus");
        assert!(!rename_has_resume(&plain, false));
        // resume back on: the list's tries
        let (back, _, _) = rename_new_argv(&plain, false, true, false, &e, &t).unwrap();
        assert!(back[2].contains("claude --continue"));
        // a Codex tab starts plain until its id is known
        let cx = ai_argv("codex", "/w", &[], &AiOpts::default(), &t);
        let (cx2, _, hunt) = rename_new_argv(&cx, false, true, false, &e, &t).unwrap();
        assert_eq!((cx2, hunt), (cx, true));
    }

    #[test]
    fn last_choice_round_trips() {
        let d = std::env::temp_dir().join(format!("tabit-ailast-{}", crate::ai_launch::uuid4()));
        let p = d.join("ai_last.json");
        assert!(load_ai_last(&p).is_empty());
        save_ai_last(&p, "claude", "/w", true, Some("work"));
        let got = load_ai_last(&p);
        assert_eq!(Value::Object(got), json!({"cli": "claude", "path": "/w", "use_tmux": true, "account": "work"}));
        let _ = std::fs::remove_dir_all(&d);
    }
}
