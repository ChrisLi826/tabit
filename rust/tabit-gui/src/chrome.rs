//! UI chrome glue: the shortcuts without a home elsewhere, the extra
//! sidebar buttons (+Serial, +Command, +tmux), the last-tab memory for
//! Ctrl+Tab, and timers that are not about one tab.

use crate::app::TabitApp;
use crate::groups_ui::{move_group, new_group_color, reorder, used_colors};
use crate::session::{save_commands, QuickCmd, SavedTab};
use crate::ui_util::in_lang;
use libc::c_void;
use serde_json::Map;
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use tabit_core::lang::{tr, trf};
use tabit_vte::events::{connect_void, timeout_add};
use tabit_vte::gtk::{
    add_class, container_clear, cstr, g_object_ref, g_object_unref, gtk_box_new,
    gtk_container_add, gtk_container_remove, gtk_box_pack_start, gtk_button_new_with_label,
    gtk_check_button_new_with_label, gtk_dialog_add_button, gtk_dialog_get_content_area, gtk_dialog_new,
    gtk_dialog_run, gtk_entry_get_text, gtk_entry_new, gtk_entry_set_placeholder_text, gtk_entry_set_text,
    gtk_label_new, gtk_label_set_ellipsize, gtk_label_set_text, gtk_label_set_xalign, gtk_list_box_select_row,
    gtk_toggle_button_get_active, gtk_toggle_button_set_active, gtk_widget_destroy, gtk_widget_set_can_focus,
    gtk_paned_pack1, gtk_paned_pack2, gtk_paned_set_position, gtk_widget_get_allocated_width,
    gtk_widget_get_parent, gtk_widget_set_tooltip_text, gtk_widget_show, gtk_widget_show_all,
    gtk_window_set_modal,
    gtk_window_set_position, gtk_window_set_title, gtk_window_set_transient_for, ptr_to_string,
    GTK_ORIENTATION_HORIZONTAL, GTK_ORIENTATION_VERTICAL, GTK_RESPONSE_CANCEL, GTK_WIN_POS_CENTER_ON_PARENT,
};

/// Chrome state kept on `TabitApp` (one field, so the struct barely moves).
#[derive(Default)]
pub struct ChromeState {
    /// The tab settled on and the one before it, for Ctrl+Tab.
    pub dwell: TabDwell,
    /// Tabs picked with Ctrl+click, to group in one go.
    pub picked: HashSet<String>,
    /// Toasts and the sidebar counter bar.
    pub notes: crate::toasts::Toasts,
    /// The tab list and the content column, for `apply_sidebar_layout`.
    pub sidebar: usize,
    pub right_col: usize,
    /// The "+" grid at the sidebar's foot: the cards stay above it.
    pub adder: usize,
    /// The layout now shown: "" (as built: left), left, right.
    pub layout: &'static str,
    /// Sidebar "+" buttons: (action, text, label widget), for the key letter.
    pub accel_labels: Vec<(String, &'static str, usize)>,
    /// The Rust-only Chat… button, shown while the web server runs.
    pub chat_btn: usize,
    /// Knowledge…, shown while the notes can be opened.
    pub kb_btn: usize,
    /// The terminal find bar's check boxes and status.
    pub find: FindBar,
    /// Tab id -> the folder it was saved in but could not start in (a disk
    /// not mounted): kept as its folder until it moves somewhere other
    /// than home (Python `_cwd_wanted`).
    pub cwd_wanted: std::collections::HashMap<String, String>,
    /// The tabs closed by hand and their places, the last one last, for
    /// Reopen closed tab.
    pub closed: Vec<(usize, crate::session::SavedTab)>,
}

/// The tab after `at` (round again) that is "blocked", else one that is "ready" (done, not looked at).
fn next_waiting(tabs: &[(String, String)], at: Option<usize>) -> Option<&str> {
    let n = tabs.len();
    let from = at.map_or(0, |i| i + 1);
    let round = || (0..n).map(move |k| (from + k) % n).filter(move |i| Some(*i) != at);
    ["blocked", "ready"].iter().find_map(|st| round().find(|i| tabs[*i].1 == *st)).map(|i| tabs[i].0.as_str())
}

/// How long a tab must stay shown before Ctrl+Tab counts it as the last
/// one (Python `TAB_DWELL_MS`).
pub const TAB_DWELL_MS: u32 = 800;

/// Python's last-tab memory (`_dwelt_row`, `_prev_dwelt_row`,
/// `_dwell_row`, ...): a tab passed on the way somewhere else, with
/// Ctrl+PageDown held, never becomes the one Ctrl+Tab goes back to. It
/// counts once it has been shown for `TAB_DWELL_MS` and the keys held when
/// it was picked are let go, or when the window loses focus.
#[derive(Default, Debug)]
pub struct TabDwell {
    /// The tab settled on, and the one before it: Ctrl+Tab's target.
    pub settled: Option<String>,
    pub prev: Option<String>,
    /// The tab waiting out its dwell.
    pub cand: Option<String>,
    /// Modifiers held when it was picked.
    mods: u32,
    elapsed: bool,
    /// Bumped on every start and cancel, so a timer of an older
    /// candidate does nothing.
    pub gen: u64,
}

impl TabDwell {
    pub fn cancel(&mut self) {
        self.cand = None;
        self.mods = 0;
        self.elapsed = false;
        self.gen += 1;
    }

    /// Python `_start_tab_dwell`: true when a timer should start (for
    /// `self.gen`); the settled tab itself has nothing to wait for.
    pub fn start(&mut self, id: &str, held: u32) -> bool {
        self.cancel();
        if self.settled.as_deref() == Some(id) {
            return false;
        }
        self.cand = Some(id.to_string());
        self.mods = held;
        true
    }

    /// Python `_tab_dwell_done`: the timer of `gen` ran out.
    pub fn timer_done(&mut self, gen: u64, held: u32, live: impl Fn(&str) -> bool) {
        if gen != self.gen {
            return;
        }
        self.elapsed = true;
        self.commit(false, held, live);
    }

    /// Python `_commit_tab_dwell`: promote the candidate once both the
    /// timer and the keys are done. `ignore_mods` ends the gesture anyway:
    /// a key let go while the window is losing focus is let go somewhere
    /// else, and its release never comes here.
    pub fn commit(&mut self, ignore_mods: bool, held: u32, live: impl Fn(&str) -> bool) {
        let row = self.cand.clone().filter(|c| live(c));
        let Some(row) = row.filter(|_| self.elapsed) else {
            if self.cand.as_deref().is_some_and(|c| !live(c)) {
                self.cancel(); // the candidate tab was closed
            }
            return;
        };
        if !ignore_mods && self.mods != 0 && held & self.mods != 0 {
            return; // mid-gesture: the key release calls back
        }
        // a closed tab cannot be jumped to, so it does not push out the
        // one before it
        self.prev = self.settled.take().filter(|s| live(s)).or_else(|| self.prev.take().filter(|p| live(p)));
        self.settled = Some(row);
        self.cancel();
    }

    /// Python `_jump_to_last_tab`: the tab Ctrl+Tab goes to, if any. The
    /// jump is itself the switch, so the two swap now: pressing again
    /// comes straight back.
    pub fn jump(&mut self, live: impl Fn(&str) -> bool) -> Option<String> {
        // still waiting out its dwell, the candidate is the tab shown:
        // back to the settled one, not the one before that
        let (target, came_from) = if self.cand.is_some() {
            (self.settled.clone(), self.cand.clone())
        } else {
            (self.prev.clone(), self.settled.clone())
        };
        let Some(row) = target.filter(|t| live(t)) else {
            self.prev = self.prev.take().filter(|p| live(p));
            return None;
        };
        self.settled = Some(row.clone());
        self.prev = came_from.filter(|c| live(c));
        self.cancel();
        Some(row)
    }
}

/// Python `MOD_MASK`: Ctrl, Shift, Alt, Super, Meta.
const MOD_MASK: u32 = 1 | (1 << 2) | (1 << 3) | (1 << 26) | (1 << 28);

/// The modifier bit a modifier key carries, or 0 for any other key
/// (Python `_MOD_KEY_NAMES`).
pub fn mod_key_bit(keyval: u32) -> u32 {
    match keyval {
        0xffe1 | 0xffe2 => 1,        // Shift_L/R
        0xffe3 | 0xffe4 => 1 << 2,   // Control_L/R
        0xffe9 | 0xffea => 1 << 3,   // Alt_L/R
        0xffeb | 0xffec => 1 << 26,  // Super_L/R
        0xffe7 | 0xffe8 => 1 << 28,  // Meta_L/R
        _ => 0,
    }
}

/// Python `_held_mods`: modifiers physically down now, read live rather
/// than assumed Ctrl, since the shortcuts can be rebound.
fn held_mods() -> u32 {
    extern "C" {
        fn gdk_display_get_default() -> *mut c_void;
        fn gdk_keymap_get_for_display(d: *mut c_void) -> *mut c_void;
        fn gdk_keymap_get_modifier_state(k: *mut c_void) -> u32;
    }
    unsafe {
        let d = gdk_display_get_default();
        let k = if d.is_null() { std::ptr::null_mut() } else { gdk_keymap_get_for_display(d) };
        if k.is_null() {
            0
        } else {
            gdk_keymap_get_modifier_state(k) & MOD_MASK
        }
    }
}

/// Python `_scroll_to_row`: the scroll position that brings a row at `y`,
/// `h` tall, into a view at `value` of `page` (content `upper` tall), or
/// None when it is in view already or not measured yet.
pub fn scroll_target(y: f64, h: f64, value: f64, page: f64, upper: f64) -> Option<f64> {
    if h <= 1.0 || page <= 1.0 {
        return None;
    }
    if y < value {
        Some((y - 4.0).max(0.0))
    } else if y + h > value + page {
        Some((upper - page).min(y + h - page + 4.0))
    } else {
        None
    }
}

/// Scroll the tab list so `row` shows, 50 ms from now once the list has
/// laid out (Python `GLib.timeout_add(50, self._scroll_to_row, row)`).
/// The row is held meanwhile: a tab closed in between leaves it unparented.
pub(crate) fn scroll_to_row_soon(listbox: *mut c_void, row: *mut c_void) {
    extern "C" {
        fn gtk_widget_get_allocation(w: *mut c_void, a: *mut tabit_vte::gtk::GtkAllocation);
        fn gtk_scrolled_window_get_vadjustment(s: *mut c_void) -> *mut c_void;
        fn gtk_adjustment_get_value(a: *mut c_void) -> f64;
        fn gtk_adjustment_get_page_size(a: *mut c_void) -> f64;
        fn gtk_adjustment_get_upper(a: *mut c_void) -> f64;
        fn gtk_adjustment_set_value(a: *mut c_void, v: f64);
    }
    let (lb, row) = (listbox as usize, unsafe { g_object_ref(row) } as usize);
    timeout_add(50, move || {
        let (lb, row) = (lb as *mut c_void, row as *mut c_void);
        unsafe {
            // listbox -> viewport -> scrolled window
            let scroll = gtk_widget_get_parent(gtk_widget_get_parent(lb));
            let adj = if scroll.is_null() || gtk_widget_get_parent(row) != lb {
                std::ptr::null_mut()
            } else {
                gtk_scrolled_window_get_vadjustment(scroll)
            };
            if !adj.is_null() {
                let mut a = std::mem::zeroed::<tabit_vte::gtk::GtkAllocation>();
                gtk_widget_get_allocation(row, &mut a);
                let (v, p, u) = (gtk_adjustment_get_value(adj), gtk_adjustment_get_page_size(adj), gtk_adjustment_get_upper(adj));
                if let Some(to) = scroll_target(a.y as f64, a.height as f64, v, p, u) {
                    gtk_adjustment_set_value(adj, to);
                }
            }
            g_object_unref(row);
        }
        false
    });
}

/// After every select, by click, key or code: scroll the row into view.
/// Connected on its own, so it runs even while the app is borrowed (the
/// main `row-selected` handler is skipped then).
fn install_scroll_to_selected(listbox: *mut c_void) {
    tabit_vte::events::connect_ptr(listbox, "row-selected", move |row| {
        if !row.is_null() && !QUIET_SELECT.with(|q| q.get()) {
            scroll_to_row_soon(listbox, row);
        }
    });
}

/// Key release and focus loss can end a Ctrl+Tab gesture.
fn install_dwell_events(win: *mut c_void) {
    tabit_vte::events::connect_event(win, "key-release-event", |ev| {
        QUICK_HELD.with(|h| h.borrow_mut().let_go());
        let bit = mod_key_bit(tabit_vte::gtk::event_key(ev).0);
        if bit != 0 {
            if let Some(app) = app_rc() {
                if let Ok(mut m) = app.try_borrow_mut() {
                    // the key let go may still read as held while its
                    // own release is handled
                    let held = held_mods() & !bit;
                    let live = m.live_ids();
                    m.chrome.dwell.commit(false, held, |id| live.contains(id));
                }
            }
        }
        false
    });
    tabit_vte::events::connect_event(win, "focus-out-event", |_| {
        QUICK_HELD.with(|h| h.borrow_mut().let_go());
        if let Some(app) = app_rc() {
            if let Ok(mut m) = app.try_borrow_mut() {
                let live = m.live_ids();
                m.chrome.dwell.commit(true, 0, |id| live.contains(id));
            }
        }
        false
    });
}

/// The +Command tab: Python `_on_add_command` runs it through `/bin/sh
/// -c`, named after its first word.
pub fn command_tab(cmd: &str) -> Option<SavedTab> {
    let cmd = cmd.trim();
    if cmd.is_empty() {
        return None;
    }
    let mut parts = cmd.splitn(2, char::is_whitespace);
    let label = parts.next().unwrap_or(cmd).to_string();
    let sub = parts.next().map(str::trim).unwrap_or("").to_string();
    Some(SavedTab {
        label,
        sub,
        icon: "system-run-symbolic".into(),
        argv: vec!["/bin/sh".into(), "-c".into(), cmd.into()],
        cwd: "~".into(),
        color: None,
        asleep: false,
        preview: false,
        ai_sessions: None,
        tg: None,
        hunt: false,
        track_cwd: false,
        extra: Map::new(),
    })
}

pub fn run_prompt_new_command(app: &Rc<RefCell<TabitApp>>) {
    let Ok(win) = app.try_borrow().map(|b| b.win) else {
        return;
    };
    let Some(cmd) = crate::ui_util::prompt_placeholder(win, tr("New command tab"), tr("e.g. ssh root@192.168.1.1"), tr("Run")) else {
        return;
    };
    if let Some(saved) = command_tab(&cmd) {
        if let Ok(mut m) = app.try_borrow_mut() {
            m.create_and_focus_tab(saved);
        }
    }
}

/// Quick command list edits (pure, for tests).
pub fn edit_commands(cmds: &mut Vec<QuickCmd>, op: CmdEdit) {
    match op {
        CmdEdit::Add(cmd, enter) => {
            let cmd = cmd.trim().to_string();
            if !cmd.is_empty() {
                cmds.push(QuickCmd { cmd, enter, key: String::new() });
            }
        }
        CmdEdit::Change(i, cmd) => {
            let cmd = cmd.trim().to_string();
            if let Some(c) = cmds.get_mut(i).filter(|_| !cmd.is_empty()) {
                c.cmd = cmd;
            }
        }
        CmdEdit::ToggleEnter(i) => {
            if let Some(c) = cmds.get_mut(i) {
                c.enter = !c.enter;
            }
        }
        CmdEdit::Key(i, key) => {
            if let Some(c) = cmds.get_mut(i) {
                c.key = key;
            }
        }
        CmdEdit::Delete(i) => {
            if i < cmds.len() {
                cmds.remove(i);
            }
        }
    }
}

pub enum CmdEdit {
    Add(String, bool),
    Change(usize, String),
    ToggleEnter(usize),
    Key(usize, String),
    Delete(usize),
}

fn apply_cmd_edit(app: &Rc<RefCell<TabitApp>>, op: CmdEdit) {
    if let Ok(mut m) = app.try_borrow_mut() {
        edit_commands(&mut m.commands, op);
        save_commands(&m.cfg_dir.join("commands.json"), &m.commands);
        m.rebuild_cmd_bar();
    }
}

const KEY_HINT: &str = "Set key: click it, then press the keys. Backspace takes the key away, Esc cancels.";

/// The line under the quick commands: what to do, dim, or what is wrong with
/// the keys just pressed, in plain sight.
fn say_key_hint(hint: *mut c_void, wrong: Option<&str>) {
    unsafe { gtk_label_set_text(hint, cstr(wrong.unwrap_or(tr(KEY_HINT))).as_ptr()) };
    match wrong {
        Some(_) => tabit_vte::gtk::remove_class(hint, "session-sub"),
        None => add_class(hint, "session-sub"),
    }
}

/// Python `_on_edit_commands`: the quick command list with edit and
/// delete per row, and a row to add one. Rust only: a shortcut per row.
pub fn run_edit_commands(app: &Rc<RefCell<TabitApp>>) {
    let Ok(win) = app.try_borrow().map(|b| b.win) else {
        return;
    };
    let dlg = unsafe { gtk_dialog_new() };
    unsafe {
        gtk_window_set_title(dlg, cstr(tr("Quick commands")).as_ptr());
        gtk_window_set_transient_for(dlg, win);
        gtk_window_set_modal(dlg, 1);
        gtk_window_set_position(dlg, GTK_WIN_POS_CENTER_ON_PARENT);
        gtk_dialog_add_button(dlg, cstr(tr("Close")).as_ptr(), GTK_RESPONSE_CANCEL);
    }
    // Python: a box with margin 12 and spacing 8: the list, a line, the add row
    let area = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, 8) };
    crate::ui_util::set_margin(area, 12);
    unsafe { gtk_container_add(gtk_dialog_get_content_area(dlg), area) };
    let list = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, 4) };
    let add_row = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6) };
    let entry = unsafe { gtk_entry_new() };
    let enter_chk = unsafe { gtk_check_button_new_with_label(cstr(tr("send Enter")).as_ptr()) };
    let add_btn = unsafe { gtk_button_new_with_label(cstr(tr("Add")).as_ptr()) };
    unsafe {
        gtk_entry_set_placeholder_text(entry, cstr(tr("command")).as_ptr());
        crate::ui_util::ffi::gtk_entry_set_width_chars(entry, 20);
        gtk_toggle_button_set_active(enter_chk, 1);
        gtk_box_pack_start(add_row, entry, 1, 1, 0);
        gtk_box_pack_start(add_row, enter_chk, 0, 0, 0);
        gtk_box_pack_start(add_row, add_btn, 0, 0, 0);
        gtk_box_pack_start(area, list, 1, 1, 0);
        gtk_box_pack_start(area, crate::ui_util::ffi::gtk_separator_new(GTK_ORIENTATION_HORIZONTAL), 0, 0, 0);
        gtk_box_pack_start(area, add_row, 0, 0, 0);
    }
    let hint = crate::ui_util::hint_label(tr(KEY_HINT));
    unsafe {
        crate::ui_util::ffi::gtk_label_set_line_wrap(hint, 1);
        crate::ui_util::ffi::gtk_label_set_max_width_chars(hint, 60);
        gtk_box_pack_start(area, hint, 0, 0, 0);
    }
    // the row whose key is being chosen, with its button and what it said
    type Waiting = Option<(usize, *mut c_void, String)>;
    let waiting: Rc<RefCell<Waiting>> = Rc::new(RefCell::new(None));
    let refresh: crate::ui_util::Refresh = Rc::new(RefCell::new(None));
    let weak = Rc::downgrade(&refresh);
    let app_r = Rc::clone(app);
    let wait_r = Rc::clone(&waiting);
    let refresh_fn: Rc<dyn Fn()> = Rc::new(move || {
        *wait_r.borrow_mut() = None; // its button goes away here
        say_key_hint(hint, None);
        container_clear(list);
        let cmds = app_r.try_borrow().map(|b| b.commands.clone()).unwrap_or_default();
        if cmds.is_empty() {
            let l = crate::ui_util::hint_label(tr("No quick commands yet."));
            unsafe { gtk_box_pack_start(list, l, 0, 0, 0) };
        }
        for (i, c) in cmds.iter().enumerate() {
            let r = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6) };
            let nl = unsafe { gtk_label_new(cstr(&c.cmd).as_ptr()) };
            // Python shows a dim "↵ Enter" tag and a trash button; here the
            // tag is a flat button (click switches it) and a flat pencil edits
            let tag = unsafe { gtk_button_new_with_label(cstr(if c.enter { "\u{21b5} Enter" } else { tr("no Enter") }).as_ptr()) };
            let key_text = if c.key.is_empty() { tr("Set key").to_string() } else { crate::shortcuts::accel_text(&c.key) };
            let key = unsafe { gtk_button_new_with_label(cstr(&key_text).as_ptr()) };
            let ed = crate::ui_util::flat_icon_button("document-edit-symbolic", tr("Edit"));
            let del = crate::ui_util::flat_icon_button("user-trash-symbolic", tr("Delete"));
            unsafe {
                gtk_label_set_xalign(nl, 0.0);
                gtk_label_set_ellipsize(nl, 3); // end
                crate::ui_util::ffi::gtk_button_set_relief(tag, crate::ui_util::ffi::GTK_RELIEF_NONE);
                gtk_widget_set_can_focus(tag, 0);
                add_class(tag, "session-sub");
                gtk_widget_set_tooltip_text(tag, cstr(tr("Click to switch")).as_ptr());
                crate::ui_util::ffi::gtk_button_set_relief(key, crate::ui_util::ffi::GTK_RELIEF_NONE);
                gtk_widget_set_can_focus(key, 0);
                add_class(key, "session-sub");
                gtk_widget_set_tooltip_text(key, cstr(tr("Shortcut: click, then press the keys")).as_ptr());
                gtk_box_pack_start(r, nl, 1, 1, 0);
                for b in [key, tag, ed, del] {
                    gtk_box_pack_start(r, b, 0, 0, 0);
                }
                gtk_box_pack_start(list, r, 0, 0, 0);
            }
            let again = |w: &crate::ui_util::RefreshWeak| {
                if let Some(f) = w.upgrade().and_then(|c| c.borrow().clone()) {
                    f();
                }
            };
            let wait_k = Rc::clone(&wait_r);
            connect_void(key, "clicked", move || {
                let before = wait_k.borrow_mut().replace((i, key, key_text.clone()));
                unsafe {
                    if let Some((_, b, said)) = before {
                        tabit_vte::gtk::gtk_button_set_label(b, cstr(&said).as_ptr());
                    }
                    tabit_vte::gtk::gtk_button_set_label(key, cstr(tr("Press the keys\u{2026}")).as_ptr());
                }
                say_key_hint(hint, None);
            });
            let (a1, w1) = (Rc::clone(&app_r), weak.clone());
            connect_void(tag, "clicked", move || {
                apply_cmd_edit(&a1, CmdEdit::ToggleEnter(i));
                again(&w1);
            });
            let (a2, w2, old) = (Rc::clone(&app_r), weak.clone(), c.cmd.clone());
            connect_void(ed, "clicked", move || {
                if let Some(new) = crate::ui_util::prompt_text(dlg, tr("Edit quick command"), "", &old, tr("Save")) {
                    apply_cmd_edit(&a2, CmdEdit::Change(i, new));
                    again(&w2);
                }
            });
            let (a3, w3) = (Rc::clone(&app_r), weak.clone());
            connect_void(del, "clicked", move || {
                apply_cmd_edit(&a3, CmdEdit::Delete(i));
                again(&w3);
            });
        }
        unsafe { gtk_widget_show_all(list) };
    });
    *refresh.borrow_mut() = Some(Rc::clone(&refresh_fn));
    let (app_k, rf_k) = (Rc::clone(app), Rc::clone(&refresh_fn));
    tabit_vte::events::connect_event(dlg, "key-press-event", move |ev| {
        use crate::shortcuts::{accel_text, key_holder, parse_accel, pick, Pick};
        let Some(i) = waiting.borrow().as_ref().map(|w| w.0) else {
            return false; // no key is being chosen
        };
        let (kv, state) = tabit_vte::gtk::event_key(ev);
        match pick(kv, state) {
            Pick::Wait => {}
            Pick::Bare => say_key_hint(hint, Some(tr("That key is for typing. Hold Ctrl or Alt with it, or take an F key."))),
            Pick::Cancel => rf_k(),
            Pick::Off | Pick::Default => {
                apply_cmd_edit(&app_k, CmdEdit::Key(i, String::new()));
                rf_k();
            }
            Pick::Key(name) => {
                let held = match (parse_accel(&name), app_k.try_borrow()) {
                    (Some(a), Ok(m)) => key_holder(&m.keys, &m.commands, i, a),
                    _ => Some(tr("something else").into()),
                };
                if let Some(who) = held {
                    say_key_hint(hint, Some(&trf(format!("{} is taken by {who}. Press other keys, or Esc.", accel_text(&name)))));
                } else {
                    apply_cmd_edit(&app_k, CmdEdit::Key(i, name));
                    rf_k();
                }
            }
        }
        true
    });
    let app_a = Rc::clone(app);
    let rf = Rc::clone(&refresh_fn);
    let do_add = Rc::new(move || unsafe {
        let cmd = ptr_to_string(gtk_entry_get_text(entry));
        if cmd.trim().is_empty() {
            return;
        }
        apply_cmd_edit(&app_a, CmdEdit::Add(cmd, gtk_toggle_button_get_active(enter_chk) != 0));
        gtk_entry_set_text(entry, cstr("").as_ptr());
        gtk_toggle_button_set_active(enter_chk, 1);
        rf();
    });
    let d1 = Rc::clone(&do_add);
    connect_void(add_btn, "clicked", move || d1());
    let d2 = Rc::clone(&do_add);
    connect_void(entry, "activate", move || d2());
    refresh_fn();
    unsafe {
        gtk_widget_show_all(dlg);
        gtk_dialog_run(dlg);
    }
    *refresh.borrow_mut() = None;
    unsafe { gtk_widget_destroy(dlg) };
}

thread_local! {
    static APP: RefCell<std::rc::Weak<RefCell<TabitApp>>> = const { RefCell::new(std::rc::Weak::new()) };
    /// True while `select_row_quietly` selects a row.
    static QUIET_SELECT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The key of the quick command that ran last, while it is held down.
    pub(crate) static QUICK_HELD: RefCell<crate::shortcuts::Held> = RefCell::default();
}

/// Select a row without scrolling it into view: for a rebuilt list that
/// only selects again the row it had.
pub(crate) fn select_row_quietly(listbox: *mut c_void, row: *mut c_void) {
    QUIET_SELECT.with(|q| q.set(true));
    unsafe { tabit_vte::gtk::gtk_list_box_select_row(listbox, row) };
    QUIET_SELECT.with(|q| q.set(false));
}

/// Set when tabit starts to quit. A static, not a thread-local: GTK still
/// calls back while the window is destroyed and while thread-locals are
/// torn down at exit.
static QUITTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// From now on `app_rc` gives None, so callbacks skip their work: the
/// widgets they would touch are being destroyed.
pub fn begin_quit() {
    QUITTING.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// The app, for GTK callbacks in the chrome modules (set by `install`).
/// None once quitting has begun, or when the app is gone.
pub fn app_rc() -> Option<Rc<RefCell<TabitApp>>> {
    if QUITTING.load(std::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    APP.try_with(|a| a.borrow().upgrade()).ok().flatten()
}

/// The tab list's events and the background timers. Called once from
/// `TabitApp::launch`.
pub fn install(app: &Rc<RefCell<TabitApp>>) {
    APP.with(|a| *a.borrow_mut() = Rc::downgrade(app));
    if let Ok(lb) = app.try_borrow().map(|m| m.listbox) {
        crate::groups_ui::install_listbox(lb);
    }
    if let Ok(m) = app.try_borrow() {
        install_type_to_filter(m.listbox, m.search_entry);
        install_scroll_to_selected(m.listbox);
        install_dwell_events(m.win);
    }
    if let Ok(mut m) = app.try_borrow_mut() {
        unsafe {
            m.chrome.sidebar = gtk_paned_get_child1(m.main_paned) as usize;
            m.chrome.right_col = gtk_paned_get_child2(m.main_paned) as usize;
        }
        m.chrome.layout = "left";
        apply_sidebar_layout(&mut m);
        // as built it is on the left already: give the list its saved width
        if m.chrome.layout == "left" {
            place_sidebar(&m, "left");
        }
        // Python `_on_sidebar_paned_released`: the divider let go keeps
        // the list's width for the next start
        tabit_vte::events::connect_event(m.main_paned, "button-release-event", |_| {
            if let Some(app) = app_rc() {
                if let Ok(mut m) = app.try_borrow_mut() {
                    save_sidebar_width(&mut m);
                }
            }
            false
        });
    }
    crate::settings_extra::start_uploads_timer();
    crate::toasts::install(app);
}

extern "C" {
    fn gtk_paned_get_child1(p: *mut c_void) -> *mut c_void;
    fn gtk_paned_get_child2(p: *mut c_void) -> *mut c_void;
}

/// Which layout a setting gives. Python's "center" puts the list between
/// its two split panes; with no split it is "left", as in Python.
pub fn layout_for(position: &str) -> &'static str {
    match position {
        "right" => "right",
        _ => "left",
    }
}

fn unparent(w: *mut c_void) {
    unsafe {
        let p = gtk_widget_get_parent(w);
        if !p.is_null() {
            gtk_container_remove(p, w);
        }
    }
}

/// Python `_apply_sidebar_layout`: the tab list on the left or on the
/// right.
pub fn apply_sidebar_layout(app: &mut TabitApp) {
    let pos = crate::settings_extra::sidebar_position(app.settings.get("sidebar_position"));
    let want = layout_for(pos);
    let c = &mut app.chrome;
    if c.sidebar == 0 || c.right_col == 0 || c.layout == want {
        return;
    }
    let (sb, rc) = (c.sidebar as *mut c_void, c.right_col as *mut c_void);
    // Python: the list's border moves with it
    tabit_vte::gtk::remove_class(sb, "sidebar-on-right");
    if want == "right" {
        add_class(sb, "sidebar-on-right");
    }
    // keep each widget alive while it has no parent
    let moved = [sb, rc];
    unsafe {
        for w in moved {
            g_object_ref(w);
        }
        for w in moved {
            unparent(w);
        }
        if want == "right" {
            gtk_paned_pack1(app.main_paned, rc, 1, 1);
            gtk_paned_pack2(app.main_paned, sb, 0, 0);
        } else {
            gtk_paned_pack1(app.main_paned, sb, 0, 0);
            gtk_paned_pack2(app.main_paned, rc, 1, 1);
        }
        for w in moved {
            g_object_unref(w);
        }
        gtk_widget_show(sb);
        gtk_widget_show(rc);
    }
    place_sidebar(app, want);
    app.chrome.layout = want;
}

/// Put the divider where the list gets its saved width (Python
/// `sidebar_width`, 200). At start the window has no width yet, so look
/// again once it is drawn.
fn place_sidebar(app: &TabitApp, want: &'static str) {
    let sw = app.settings.get("sidebar_width").and_then(|v| v.as_i64()).unwrap_or(200).clamp(140, 600) as i32;
    let mp = app.main_paned as usize;
    let place = move || unsafe {
        let w = gtk_widget_get_allocated_width(mp as *mut c_void);
        if w <= 300 {
            return false;
        }
        if want == "right" {
            gtk_paned_set_position(mp as *mut c_void, (w - sw).max(200));
        } else {
            gtk_paned_set_position(mp as *mut c_void, sw);
        }
        true
    };
    if !place() {
        let mut tries = 0;
        tabit_vte::events::timeout_add(100, move || {
            tries += 1;
            !place() && tries < 50
        });
    }
}

/// Python `_save_sidebar_geometry`: the list's width from the divider at
/// `pos` in a paned `total` wide; none before it is laid out.
pub fn sidebar_width_of(layout: &str, total: i32, pos: i32) -> Option<i32> {
    if total <= 0 {
        return None;
    }
    Some(if layout == "right" { total - pos } else { pos }.max(140))
}

/// Save the list's width as `sidebar_width`, when it changed.
pub fn save_sidebar_width(app: &mut TabitApp) {
    let (total, pos) = unsafe {
        (gtk_widget_get_allocated_width(app.main_paned), tabit_vte::gtk::gtk_paned_get_position(app.main_paned))
    };
    let Some(w) = sidebar_width_of(app.chrome.layout, total, pos) else {
        return;
    };
    if app.settings.get("sidebar_width").and_then(|v| v.as_i64()) == Some(w as i64) {
        return;
    }
    // apply_sidebar_layout reads it here when the list changes side
    app.settings.insert("sidebar_width".into(), serde_json::json!(w));
    let mut patch = Map::new();
    patch.insert("sidebar_width".into(), serde_json::json!(w));
    let _ = tabit_core::config::save_settings(&app.cfg_dir.join("settings.json"), &patch);
}

/// Shortcuts handled here. `None` leaves the key to `app.rs`.
pub fn dispatch_action(app: &Rc<RefCell<TabitApp>>, act: &str) -> Option<bool> {
    match act {
        "new_serial" => {
            crate::serial::run_prompt_new_serial(app);
            Some(true)
        }
        "new_command" => {
            run_prompt_new_command(app);
            Some(true)
        }
        "new_tmux" => {
            crate::tmux_ui::run_prompt_tmux(app);
            Some(true)
        }
        "focus_filter" => {
            focus_filter(&*app.try_borrow().ok()?);
            Some(true)
        }
        "group_session" | "ungroup_session" | "move_group_up" | "move_group_down" | "focus_other_pane" | "next_waiting" => {
            let mut m = app.try_borrow_mut().ok()?;
            match act {
                "group_session" => Some(m.cycle_group_of_focused()),
                "ungroup_session" => Some(m.ungroup_focused()),
                "move_group_up" => Some(m.move_focused_group(-1)),
                "move_group_down" => Some(m.move_focused_group(1)),
                "next_waiting" => {
                    m.jump_to_waiting();
                    Some(true)
                }
                // there is no other pane: back to the last tab
                _ => Some(m.jump_to_last_tab()),
            }
        }
        _ => None,
    }
}

impl TabitApp {
    /// The user moved to tab `id`: remember it for Ctrl+Tab, and its card
    /// and blue dot go.
    pub(crate) fn chrome_tab_shown(&mut self, id: &str) {
        // Python `_on_row_selected`: a plain tab switch drops any
        // Ctrl+click marks
        if !self.chrome.picked.is_empty() {
            self.clear_marks();
        }
        self.start_tab_dwell(id);
        self.toasts_tab_shown(id);
    }

    /// The ids of the open tabs, for `TabDwell`.
    fn live_ids(&self) -> HashSet<String> {
        self.tabs.iter().map(|t| t.id.clone()).collect()
    }

    /// Python `_start_tab_dwell`: time whether this tab is stayed on.
    fn start_tab_dwell(&mut self, id: &str) {
        if !self.chrome.dwell.start(id, held_mods()) {
            return;
        }
        let gen = self.chrome.dwell.gen;
        timeout_add(TAB_DWELL_MS, move || {
            let Some(app) = app_rc() else { return false };
            let Ok(mut m) = app.try_borrow_mut() else {
                return true; // busy now: look again a dwell later
            };
            let live = m.live_ids();
            m.chrome.dwell.timer_done(gen, held_mods(), |id| live.contains(id));
            false
        });
    }

    /// Python `shell_inherit_cwd`: a new terminal starts in the focused
    /// tab's folder when the setting is on, else in home.
    pub(crate) fn new_tab_folder(&self) -> String {
        let on = self.settings.get("shell_inherit_cwd").and_then(|v| v.as_bool()).unwrap_or(false);
        match self.focused_cwd() {
            Some(c) if on => c,
            _ => "~".into(),
        }
    }

    /// Python `_focused_cwd`: the folder of the focused tab: where its
    /// terminal's program is now, or the folder of its note file. None when
    /// unknown (a tab not started or exited, a blank note).
    pub(crate) fn focused_cwd(&self) -> Option<String> {
        let id = self.focused_id()?;
        let t = self.tabs.iter().find(|t| t.id == id)?;
        match &t.content {
            Some(crate::app::TabContent::Terminal(p)) => (!t.exited).then(|| live_cwd(p.child_pid.get())).flatten(),
            _ => t.saved.note_path().and_then(|f| note_folder(&f)),
        }
    }

    fn focused_id(&self) -> Option<String> {
        self.active_tab.clone()
    }

    fn select_and_show(&mut self, id: &str) {
        // a folded group opens so its tab can be selected
        self.select_row_of(id);
        self.mount_tab(id);
    }

    /// Python `_jump_to_last_tab`: Ctrl+Tab.
    pub(crate) fn jump_to_last_tab(&mut self) -> bool {
        let live = self.live_ids();
        let Some(prev) = self.chrome.dwell.jump(|id| live.contains(id)) else {
            return false;
        };
        // the jump is the switch (settled already, so no new dwell starts)
        self.chrome_tab_shown(&prev);
        self.select_and_show(&prev);
        true
    }

    /// The next tab, down the list and round again, that asks something;
    /// with none, the next one that is done and not looked at yet.
    pub(crate) fn jump_to_waiting(&mut self) {
        let list: Vec<(String, String)> = self.tabs.iter().map(|t| (t.id.clone(), t.last_status.clone())).collect();
        let at = self.active_tab.as_deref().and_then(|a| list.iter().position(|(id, _)| id == a));
        if let Some(id) = next_waiting(&list, at).map(str::to_string) {
            self.chrome_tab_shown(&id);
            self.select_and_show(&id);
        }
    }

    /// Python `_cycle_group_color` for a tab: a new free colour; a lone
    /// member of a named group takes its name and fold along.
    pub(crate) fn cycle_group_of_focused(&mut self) -> bool {
        if let (_, Some(old)) = self.sidebar_selection() {
            // a selected header: the whole group takes a new colour, its
            // name and fold along, and its header stays selected
            let mut st = self.group_state();
            let mut new = new_group_color(&used_colors(&st.slots));
            if new == old {
                let all = crate::theme::all_group_colors();
                let k = all.iter().position(|(c, _)| *c == new).unwrap_or(0);
                new = all[(k + 1) % all.len()].0.clone();
            }
            st.recolor(&old, &new);
            self.apply_group_state(st);
            self.select_header(&new);
            return true;
        }
        let Some(id) = self.focused_id() else {
            return false;
        };
        let mut st = self.group_state();
        let Some(i) = st.slots.iter().position(|s| s.0 == id) else {
            return false;
        };
        let old = st.slots[i].1.clone();
        let mut new = new_group_color(&used_colors(&st.slots));
        if Some(&new) == old.as_ref() {
            let all = crate::theme::all_group_colors();
            let k = all.iter().position(|(c, _)| *c == new).unwrap_or(0);
            new = all[(k + 1) % all.len()].0.clone();
        }
        if let Some(ref oc) = old {
            let alone = st.slots.iter().filter(|s| s.1.as_ref() == Some(oc)).count() == 1;
            if alone {
                st.recolor(oc, &new);
            }
        }
        st.slots[i].1 = Some(new.clone());
        st.collapsed.remove(&new);
        self.apply_group_state(st);
        self.select_and_show(&id);
        true
    }

    /// Python `_set_group(row, None)`.
    pub(crate) fn ungroup_focused(&mut self) -> bool {
        let Some(id) = self.focused_id() else {
            return false;
        };
        let mut st = self.group_state();
        let Some(s) = st.slots.iter_mut().find(|s| s.0 == id) else {
            return false;
        };
        s.1 = None;
        self.apply_group_state(st);
        true
    }

    /// Python `_move_group` on the focused tab's group.
    pub(crate) fn move_focused_group(&mut self, delta: isize) -> bool {
        let Some(id) = self.focused_id() else {
            return false;
        };
        let mut st = self.group_state();
        let Some(color) = st.slots.iter().find(|s| s.0 == id).and_then(|s| s.1.clone()) else {
            return false;
        };
        if let Some(order) = move_group(&st.slots, &color, delta) {
            st.slots = reorder(&st.slots, &order);
            self.apply_group_state(st);
            if let Some(row) = self.tabs.iter().find(|t| t.id == id).map(|t| t.row) {
                unsafe { gtk_list_box_select_row(self.listbox, row) };
            }
        }
        true
    }
}

/// The folder a process is in now (Python `_term_cwd`); None for no PID.
pub fn live_cwd(pid: i32) -> Option<String> {
    tabit_core::procs::cwd(pid)
}

/// The folder of a note file (Python `os.path.dirname`); None when it has none.
pub fn note_folder(file: &str) -> Option<String> {
    let dir = std::path::Path::new(file).parent()?.to_string_lossy().into_owned();
    (!dir.is_empty()).then_some(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focused_folder_helpers_follow_python() {
        // a live process: where it is now
        let me = std::process::id() as i32;
        let here = std::env::current_dir().unwrap().to_string_lossy().into_owned();
        assert_eq!(live_cwd(me), Some(here));
        // not started yet, or gone
        assert_eq!(live_cwd(0), None);
        assert_eq!(live_cwd(i32::MAX), None);
        // a note: its file's folder; a bare name has none
        assert_eq!(note_folder("/home/u/notes/a.md").as_deref(), Some("/home/u/notes"));
        assert_eq!(note_folder("a.md"), None);
    }

    #[test]
    fn command_tab_runs_through_sh_like_python() {
        let t = command_tab("  ssh root@10.0.0.1 -p 22 ").unwrap();
        assert_eq!(t.argv, ["/bin/sh", "-c", "ssh root@10.0.0.1 -p 22"]);
        assert_eq!((t.label.as_str(), t.sub.as_str()), ("ssh", "root@10.0.0.1 -p 22"));
        assert_eq!(t.icon, "system-run-symbolic");
        assert!(command_tab("   ").is_none());
    }

    #[test]
    fn quick_commands_add_edit_toggle_delete() {
        let mut v = Vec::new();
        edit_commands(&mut v, CmdEdit::Add("  ls -la ".into(), true));
        edit_commands(&mut v, CmdEdit::Add("   ".into(), true));
        edit_commands(&mut v, CmdEdit::Add("make".into(), false));
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].cmd, "ls -la");
        edit_commands(&mut v, CmdEdit::Change(1, " make test ".into()));
        edit_commands(&mut v, CmdEdit::Change(1, "".into()));
        assert_eq!(v[1].cmd, "make test");
        edit_commands(&mut v, CmdEdit::ToggleEnter(1));
        assert!(v[1].enter);
        edit_commands(&mut v, CmdEdit::Key(1, "<Primary><Alt>1".into()));
        edit_commands(&mut v, CmdEdit::Key(7, "F5".into()));
        edit_commands(&mut v, CmdEdit::Change(1, "make all".into()));
        edit_commands(&mut v, CmdEdit::Delete(0));
        edit_commands(&mut v, CmdEdit::Delete(5));
        assert_eq!(v.len(), 1);
        assert_eq!((v[0].cmd.as_str(), v[0].key.as_str()), ("make all", "<Primary><Alt>1"), "the key goes with its command");
    }

    #[test]
    fn center_layout_is_left_without_split() {
        // no split view: Python's "center" falls back to left
        assert_eq!(layout_for("center"), "left");
        assert_eq!(layout_for("right"), "right");
        assert_eq!(layout_for("bogus"), "left");
    }

    #[test]
    fn last_tab_memory_swaps() {
        const CTRL: u32 = 1 << 2;
        let all = |_: &str| true;
        let mut d = TabDwell::default();
        // stay on a, then on b: each settles once its timer runs out
        for id in ["a", "b"] {
            assert!(d.start(id, 0));
            d.timer_done(d.gen, 0, all);
        }
        assert_eq!((d.settled.as_deref(), d.prev.as_deref()), (Some("b"), Some("a")));
        assert!(!d.start("b", 0), "the settled tab waits for nothing");
        // Ctrl held through c and d to e: the passed tabs never count
        for id in ["c", "d", "e"] {
            assert!(d.start(id, CTRL));
        }
        let stale = d.gen - 1;
        d.timer_done(stale, CTRL, all);
        d.timer_done(d.gen, CTRL, all);
        assert_eq!(d.settled.as_deref(), Some("b"), "Ctrl still held");
        // letting go of Ctrl ends the gesture
        d.commit(false, 0, all);
        assert_eq!((d.settled.as_deref(), d.prev.as_deref()), (Some("e"), Some("b")));
        // Ctrl+Tab goes back to b, and again comes straight back
        assert_eq!(d.jump(all).as_deref(), Some("b"));
        assert_eq!(d.jump(all).as_deref(), Some("e"));
        // before the dwell is out, Ctrl+Tab goes back to the settled tab
        assert!(d.start("f", 0));
        assert_eq!(d.jump(all).as_deref(), Some("e"));
        assert_eq!(d.prev.as_deref(), Some("f"));
    }

    #[test]
    fn dwell_ends_on_focus_loss_and_skips_closed_tabs() {
        const CTRL: u32 = 1 << 2;
        let mut d = TabDwell::default();
        d.start("a", 0);
        d.timer_done(d.gen, 0, |_| true);
        d.start("b", CTRL);
        d.timer_done(d.gen, CTRL, |_| true);
        // the window lost focus with Ctrl still down
        d.commit(true, CTRL, |_| true);
        assert_eq!((d.settled.as_deref(), d.prev.as_deref()), (Some("b"), Some("a")));
        // a closed candidate is dropped, a closed target jumps nowhere
        d.start("c", 0);
        d.timer_done(d.gen, 0, |id| id != "c");
        assert_eq!((d.cand.as_deref(), d.settled.as_deref()), (None, Some("b")));
        assert_eq!(d.jump(|id| id != "a"), None);
        assert_eq!(d.prev, None);
    }

    #[test]
    fn modifier_keys_and_scroll_target() {
        assert_eq!(mod_key_bit(0xffe3), 1 << 2);
        assert_eq!(mod_key_bit(0xffe9), 1 << 3);
        assert_eq!(mod_key_bit('a' as u32), 0);
        // view 100..300 of 1000: a row above, inside, below
        assert_eq!(scroll_target(50.0, 30.0, 100.0, 200.0, 1000.0), Some(46.0));
        assert_eq!(scroll_target(150.0, 30.0, 100.0, 200.0, 1000.0), None);
        assert_eq!(scroll_target(400.0, 30.0, 100.0, 200.0, 1000.0), Some(234.0));
        assert_eq!(scroll_target(980.0, 30.0, 100.0, 200.0, 1000.0), Some(800.0));
        // not laid out yet
        assert_eq!(scroll_target(400.0, 1.0, 100.0, 200.0, 1000.0), None);
    }
}

// ---- Main window look: Python's widgets, built the same way ----------

/// GTK calls the main window parts below need and `tabit_vte::gtk` lacks.
pub(crate) mod ffi {
    use libc::{c_char, c_int, c_void};
    extern "C" {
        pub fn gtk_settings_get_default() -> *mut c_void;
        pub fn g_object_set(obj: *mut c_void, first: *const c_char, ...);
        pub fn g_object_get(obj: *mut c_void, first: *const c_char, ...);
        pub fn g_free(p: *mut c_void);
        pub fn g_object_set_data(obj: *mut c_void, key: *const c_char, data: *mut c_void);
        pub fn g_object_get_data(obj: *mut c_void, key: *const c_char) -> *mut c_void;
        pub fn gtk_image_new() -> *mut c_void;
        pub fn gtk_image_new_from_pixbuf(pb: *mut c_void) -> *mut c_void;
        pub fn gtk_image_set_pixel_size(img: *mut c_void, size: c_int);
        pub fn gtk_button_new() -> *mut c_void;
        pub fn gtk_button_new_from_icon_name(name: *const c_char, size: c_int) -> *mut c_void;
        pub fn gtk_button_set_relief(b: *mut c_void, relief: c_int);
        pub fn gtk_button_set_image(b: *mut c_void, img: *mut c_void);
        pub fn gtk_button_set_always_show_image(b: *mut c_void, on: c_int);
        pub fn gtk_grid_new() -> *mut c_void;
        pub fn gtk_grid_set_row_spacing(g: *mut c_void, n: u32);
        pub fn gtk_grid_set_column_spacing(g: *mut c_void, n: u32);
        pub fn gtk_grid_attach(g: *mut c_void, w: *mut c_void, l: c_int, t: c_int, wd: c_int, h: c_int);
        pub fn gtk_widget_set_margin_start(w: *mut c_void, m: c_int);
        pub fn gtk_widget_set_margin_end(w: *mut c_void, m: c_int);
        pub fn gtk_widget_set_margin_top(w: *mut c_void, m: c_int);
        pub fn gtk_list_box_set_placeholder(b: *mut c_void, w: *mut c_void);
        pub fn gtk_entry_im_context_filter_keypress(e: *mut c_void, ev: *mut c_void) -> c_int;
        pub fn gtk_widget_set_margin_bottom(w: *mut c_void, m: c_int);
        pub fn gtk_widget_set_hexpand(w: *mut c_void, on: c_int);
        pub fn gtk_label_set_markup(l: *mut c_void, s: *const c_char);
        pub fn gtk_window_set_icon_name(w: *mut c_void, name: *const c_char);
        pub fn gtk_widget_set_focus_on_click(w: *mut c_void, on: c_int);
        pub fn gtk_search_entry_new() -> *mut c_void;
        pub fn gtk_event_box_set_visible_window(eb: *mut c_void, on: c_int);
        pub fn gtk_entry_set_width_chars(e: *mut c_void, n: c_int);
        pub fn gtk_widget_get_visible(w: *mut c_void) -> c_int;
    }
    pub const GTK_ICON_SIZE_MENU: c_int = 1;
    pub const GTK_ICON_SIZE_BUTTON: c_int = 4;
    pub const GTK_RELIEF_NONE: c_int = 2;
}

/// Whether the tabit theme in use is a dark one; pages tabit draws
/// itself (the note preview) follow it.
static UI_DARK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
pub fn ui_dark() -> bool {
    UI_DARK.load(std::sync::atomic::Ordering::Relaxed)
}

thread_local! {
    /// The desktop's "-dark" GTK theme a light tabit theme swapped out.
    static SWAPPED_GTK_THEME: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// A desktop set to a dark GTK theme ("Yaru-dark") ignores the light
/// variant hint, so a light tabit theme uses its light twin ("Yaru")
/// while it is on, and a dark one puts the desktop's theme back.
unsafe fn swap_dark_gtk_theme(s: *mut libc::c_void, dark: bool) {
    let set = |name: &str| {
        let c = std::ffi::CString::new(name).unwrap_or_default();
        ffi::g_object_set(s, c"gtk-theme-name".as_ptr(), c.as_ptr(), std::ptr::null::<libc::c_char>());
    };
    if dark {
        if let Some(name) = SWAPPED_GTK_THEME.with(|t| t.borrow_mut().take()) {
            set(&name);
        }
        return;
    }
    let mut p: *mut libc::c_char = std::ptr::null_mut();
    ffi::g_object_get(s, c"gtk-theme-name".as_ptr(), &mut p as *mut _, std::ptr::null::<libc::c_char>());
    if p.is_null() {
        return;
    }
    let name = std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned();
    ffi::g_free(p.cast());
    if let Some(base) = light_twin(&name) {
        SWAPPED_GTK_THEME.with(|t| *t.borrow_mut() = Some(name));
        set(&base);
    }
}

/// "Yaru-dark" -> "Yaru" when that theme is installed.
fn light_twin(name: &str) -> Option<String> {
    let base = name.strip_suffix("-dark").or_else(|| name.strip_suffix("-Dark"))?;
    let home = std::env::var("HOME").unwrap_or_default();
    [format!("/usr/share/themes/{base}"), format!("{home}/.themes/{base}"), format!("{home}/.local/share/themes/{base}")]
        .iter()
        .any(|d| std::path::Path::new(d).is_dir())
        .then(|| base.to_string())
}

/// Ask for the dark theme variant like Python's `main`: menus, entries
/// and buttons then draw dark, and the WM gets the dark title bar hint.
/// A light tabit theme asks for the light variant instead.
pub fn prefer_dark_theme(dark: bool) {
    UI_DARK.store(dark, std::sync::atomic::Ordering::Relaxed);
    unsafe {
        let s = ffi::gtk_settings_get_default();
        if !s.is_null() {
            ffi::g_object_set(s, c"gtk-application-prefer-dark-theme".as_ptr(), dark as libc::c_int, std::ptr::null::<libc::c_char>());
            swap_dark_gtk_theme(s, dark);
        }
    }
}

/// The window icon: `tabit.svg` from the data folder, else the copy
/// built in, else the theme's `tabit` icon (Python `_set_app_icon`).
pub fn set_app_icon(win: *mut c_void, data_dir: &std::path::Path) {
    const BUILT_IN: &[u8] = include_bytes!("../../../tabit.svg");
    let svg = std::fs::read(data_dir.join("tabit.svg")).unwrap_or_else(|_| BUILT_IN.to_vec());
    let pb = tabit_vte::gtk::pixbuf_from_svg(&svg, 128);
    unsafe {
        if pb.is_null() {
            ffi::gtk_window_set_icon_name(win, c"tabit".as_ptr());
        } else {
            tabit_vte::gtk::gtk_window_set_icon(win, pb);
            g_object_unref(pb);
        }
    }
}

/// Python `ICON_CLASS`: each tab kind's symbolic icon gets its colour.
pub fn icon_class(icon_name: &str) -> Option<&'static str> {
    Some(match icon_name {
        "utilities-terminal-symbolic" => "ic-shell",
        "network-wired-symbolic" => "ic-serial",
        "text-x-generic-symbolic" => "ic-note",
        "system-run-symbolic" => "ic-command",
        "view-grid-symbolic" => "ic-tmux",
        "network-transmit-receive-symbolic" => "ic-connect",
        _ => return None,
    })
}

/// 16x16 badge with a path-drawn "AI" (Python `AI_ICON_SVG`).
const AI_ICON_SVG: &[u8] = br##"<?xml version="1.0" encoding="UTF-8"?>
<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16">
  <rect x="0.5" y="0.5" width="15" height="15" rx="3" ry="3" fill="#1a2744" stroke="#7aa2f7" stroke-width="1"/>
  <path fill="#b4ccff" d="M2.2 12.2 L4.6 4.2 L5.4 4.2 L7.8 12.2 L6.7 12.2 L6.15 10.3 L3.85 10.3 L3.3 12.2 Z M4.2 9.2 L5.8 9.2 L5 6.4 Z"/>
  <path fill="#b4ccff" d="M9.2 4.2 H13.2 V5.3 H11.85 V11.1 H13.2 V12.2 H9.2 V11.1 H10.55 V5.3 H9.2 Z"/>
</svg>"##;

/// The AI mark in the purple tmux frame (Python `AI_TMUX_ICON_SVG`).
const AI_TMUX_ICON_SVG: &[u8] = br##"<?xml version="1.0" encoding="UTF-8"?>
<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16">
  <rect x="0.4" y="0.4" width="15.2" height="15.2" rx="3.6" ry="3.6" fill="#161022" stroke="#bb9af7" stroke-width="1.6"/>
  <g transform="translate(8,8) scale(0.74) translate(-8,-8)">
    <rect x="0.5" y="0.5" width="15" height="15" rx="3" ry="3" fill="#1a2744" stroke="#7aa2f7" stroke-width="1"/>
    <path fill="#b4ccff" d="M2.2 12.2 L4.6 4.2 L5.4 4.2 L7.8 12.2 L6.7 12.2 L6.15 10.3 L3.85 10.3 L3.3 12.2 Z M4.2 9.2 L5.8 9.2 L5 6.4 Z"/>
    <path fill="#b4ccff" d="M9.2 4.2 H13.2 V5.3 H11.85 V11.1 H13.2 V12.2 H9.2 V11.1 H10.55 V5.3 H9.2 Z"/>
  </g>
</svg>"##;

/// Teal connect arrows in the purple tmux frame (Python
/// `CONNECT_TMUX_ICON_SVG`).
const CONNECT_TMUX_ICON_SVG: &[u8] = br##"<?xml version="1.0" encoding="UTF-8"?>
<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16">
  <rect x="0.4" y="0.4" width="15.2" height="15.2" rx="3.6" ry="3.6" fill="#161022" stroke="#bb9af7" stroke-width="1.6"/>
  <g transform="translate(8,8) scale(0.74) translate(-8,-8)">
    <path fill="#73daca" d="M5.5 3.2 L8.0 6.6 L6.4 6.6 L6.4 12.8 L4.6 12.8 L4.6 6.6 L3.0 6.6 Z"/>
    <path fill="#73daca" d="M10.5 12.8 L13.0 9.4 L11.4 9.4 L11.4 3.2 L9.6 3.2 L9.6 9.4 L8.0 9.4 Z"/>
  </g>
</svg>"##;

/// Python `_session_icon`: the 16 px image a tab (or a sidebar button)
/// shows for its kind.
pub fn session_icon(icon_name: &str) -> *mut c_void {
    let svg = match icon_name {
        "tabit-ai" => Some(AI_ICON_SVG),
        "tabit-ai-tmux" => Some(AI_TMUX_ICON_SVG),
        "tabit-connect-tmux" => Some(CONNECT_TMUX_ICON_SVG),
        _ => None,
    };
    if let Some(svg) = svg {
        let pb = tabit_vte::gtk::pixbuf_from_svg(svg, 16);
        if !pb.is_null() {
            let img = unsafe { ffi::gtk_image_new_from_pixbuf(pb) };
            unsafe { g_object_unref(pb) };
            return img;
        }
    }
    let name = match icon_name {
        "tabit-ai" | "tabit-ai-tmux" => "applications-science-symbolic",
        "tabit-connect-tmux" => "network-transmit-receive-symbolic",
        n => n,
    };
    let img = unsafe { tabit_vte::gtk::gtk_image_new_from_icon_name(cstr(name).as_ptr(), ffi::GTK_ICON_SIZE_MENU) };
    if let Some(cls) = icon_class(name) {
        add_class(img, cls);
    }
    img
}

/// Python `_mnemonic_label`: mark the key in the button text, `+ (S)erial`.
pub fn mnemonic_label(text: &str, key: &str) -> String {
    if key.is_empty() {
        return text.to_string();
    }
    if key.chars().count() == 1 {
        if let Some(at) = text.to_lowercase().find(&key.to_lowercase()) {
            let ch_len = text[at..].chars().next().map(char::len_utf8).unwrap_or(1);
            return format!("{}({}){}", &text[..at], key.to_uppercase(), &text[at + ch_len..]);
        }
    }
    format!("{text}({key})")
}

/// Python `_accel_label` / `_action_accel_label`: GTK's own label for
/// an action's key, with its modifiers ("Shift+Ctrl+F") or the bare key
/// ("S", "Page Down"). Empty when the action has no key.
pub fn accel_label(app: &TabitApp, action: &str, with_mods: bool) -> String {
    keys_accel_label(&app.keys, action, with_mods)
}

fn keys_accel_label(keys: &crate::shortcuts::KeyMap, action: &str, with_mods: bool) -> String {
    let Some(a) = keys.parsed.get(action) else {
        return String::new();
    };
    crate::shortcuts::key_label(a.keyval, if with_mods { a.mods } else { 0 })
}

fn bare_key_label(app: &TabitApp, action: &str) -> String {
    accel_label(app, action, false).replace('_', " ")
}

/// The sidebar foot (Python `adders`): a two column grid of "+ kind"
/// buttons that carry their key, then Settings… and Shortcuts…. Returns
/// the box and the label for Remote's state.
pub fn build_adder(app: &Rc<RefCell<TabitApp>>) -> (*mut c_void, *mut c_void) {
    let adders = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, 2) };
    add_class(adders, "adder");
    unsafe {
        ffi::gtk_widget_set_margin_start(adders, 4);
        ffi::gtk_widget_set_margin_end(adders, 4);
        ffi::gtk_widget_set_margin_bottom(adders, 4);
    }
    let grid = unsafe { ffi::gtk_grid_new() };
    unsafe {
        ffi::gtk_grid_set_row_spacing(grid, 2);
        ffi::gtk_grid_set_column_spacing(grid, 4);
    }
    type Act = fn(&Rc<RefCell<TabitApp>>);
    let mut items: Vec<(&'static str, &str, Act, &str)> = vec![
        ("+ Serial", "network-wired-symbolic", crate::serial::run_prompt_new_serial, "new_serial"),
        ("+ Terminal", "utilities-terminal-symbolic", TabitApp::run_prompt_new_shell, "new_shell"),
        ("+ AI", "tabit-ai", TabitApp::run_prompt_new_ai, "new_ai"),
    ];
    if crate::session::has_ssh_tool() {
        items.push(("+ Connect", "network-transmit-receive-symbolic", TabitApp::run_prompt_new_connect, "new_connect"));
    }
    items.extend([
        ("+ Open", "text-x-generic-symbolic", TabitApp::run_prompt_new_note as Act, "new_note"),
        ("+ Command", "system-run-symbolic", run_prompt_new_command, "new_command"),
        ("+ tmux", "view-grid-symbolic", crate::tmux_ui::run_prompt_tmux, "new_tmux"),
    ]);
    let mut accel = Vec::new();
    for (i, (text, icon, act, action)) in items.into_iter().enumerate() {
        let btn = unsafe { ffi::gtk_button_new() };
        let bx = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6) };
        let key = app.try_borrow().map(|m| bare_key_label(&m, action)).unwrap_or_default();
        let lbl = unsafe { gtk_label_new(cstr(&mnemonic_label(tr(text), &key)).as_ptr()) };
        unsafe {
            gtk_label_set_xalign(lbl, 0.0);
            gtk_box_pack_start(bx, session_icon(icon), 0, 0, 0);
            gtk_box_pack_start(bx, lbl, 0, 0, 0);
            gtk_container_add(btn, bx);
            ffi::gtk_widget_set_hexpand(btn, 1);
            ffi::gtk_widget_set_focus_on_click(btn, 0);
            ffi::gtk_grid_attach(grid, btn, (i % 2) as libc::c_int, (i / 2) as libc::c_int, 1, 1);
        }
        accel.push((action.to_string(), text, lbl as usize));
        let a = Rc::clone(app);
        connect_void(btn, "clicked", move || act(&a));
    }
    unsafe { gtk_box_pack_start(adders, grid, 0, 0, 0) };
    if let Ok(mut m) = app.try_borrow_mut() {
        m.chrome.accel_labels = accel;
    }

    let system = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 4) };
    unsafe { ffi::gtk_widget_set_margin_top(system, 6) };
    let sys_items: [(&'static str, &str, Act); 4] = [
        ("Settings…", "preferences-system-symbolic", TabitApp::settings_clicked),
        ("Shortcuts…", "input-keyboard-symbolic", shortcuts_clicked),
        ("Chat…", "user-available-symbolic", TabitApp::chat_clicked),
        ("Knowledge…", "accessories-dictionary-symbolic", TabitApp::kb_clicked),
    ];
    // Rust only: Chat… gets a row of its own, so it never widens the list
    let chat_row = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 4) };
    for (text, icon, act) in sys_items {
        let btn = unsafe { gtk_button_new_with_label(cstr("").as_ptr()) };
        in_lang(btn, move || unsafe { tabit_vte::gtk::gtk_button_set_label(btn, cstr(tr(text)).as_ptr()) });
        unsafe {
            ffi::gtk_button_set_image(btn, tabit_vte::gtk::gtk_image_new_from_icon_name(cstr(icon).as_ptr(), ffi::GTK_ICON_SIZE_MENU));
            ffi::gtk_button_set_always_show_image(btn, 1);
            ffi::gtk_widget_set_hexpand(btn, 1);
            ffi::gtk_widget_set_focus_on_click(btn, 0);
            gtk_box_pack_start(if matches!(text, "Chat…" | "Knowledge…") { chat_row } else { system }, btn, 1, 1, 0);
        }
        if text == "Chat…" {
            // Rust only: shown while tabit's web server runs (see
            // `sync_chat_button`), so the default look is Python's
            unsafe {
                in_lang(btn, move || gtk_widget_set_tooltip_text(btn, cstr(tr("Open Tabit Chat in the browser")).as_ptr()));
                tabit_vte::gtk::gtk_widget_set_no_show_all(btn, 1);
            }
            if let Ok(mut m) = app.try_borrow_mut() {
                m.chrome.chat_btn = btn as usize;
            }
        }
        if text == "Knowledge…" {
            unsafe {
                in_lang(btn, move || gtk_widget_set_tooltip_text(btn, cstr(tr("Your notes, in the browser: links, search, map")).as_ptr()));
                tabit_vte::gtk::gtk_widget_set_no_show_all(btn, 1);
            }
            if let Ok(mut m) = app.try_borrow_mut() {
                m.chrome.kb_btn = btn as usize;
            }
        }
        let a = Rc::clone(app);
        connect_void(btn, "clicked", move || act(&a));
    }
    unsafe {
        gtk_box_pack_start(adders, system, 0, 0, 0);
        gtk_box_pack_start(adders, chat_row, 0, 0, 0);
    }

    // Remote's state, shown once it is on (Python `_remote_label`)
    let remote_label = unsafe { gtk_label_new(cstr("").as_ptr()) };
    unsafe {
        gtk_label_set_xalign(remote_label, 0.0);
        ffi::gtk_widget_set_margin_top(remote_label, 4);
        gtk_label_set_ellipsize(remote_label, 3); // PANGO_ELLIPSIZE_END
        tabit_vte::gtk::gtk_widget_set_no_show_all(remote_label, 1);
        // a click opens the phone window: it says more, and can try again
        let hit = tabit_vte::gtk::gtk_event_box_new();
        gtk_container_add(hit, remote_label);
        tabit_vte::events::connect_event(hit, "button-release-event", |ev| {
            let left = tabit_vte::gtk::event_button(ev).0 == 1;
            if left {
                crate::phone_setup::open();
            }
            left
        });
        gtk_box_pack_start(adders, hit, 0, 0, 0);
    }
    (adders, remote_label)
}

/// Shortcuts… opens the key editor (Python `_on_edit_keys`); a save
/// reloads the keys and the letters on the sidebar buttons.
fn shortcuts_clicked(app: &Rc<RefCell<TabitApp>>) {
    let Ok(win) = app.try_borrow().map(|m| m.win) else { return };
    let a = Rc::clone(app);
    crate::shortcuts::show_shortcuts_dialog(win, move |_| {
        if let Ok(mut m) = a.try_borrow_mut() {
            m.keys = crate::shortcuts::KeyMap::load(&m.cfg_dir.join("keys.json"));
            m.refresh_accel_labels();
        }
    });
}

impl TabitApp {
    /// The row to select at start (Python: the last restored tab, or its
    /// header when its group is folded); never an exited AI tab.
    pub(crate) fn start_row(&self) -> Option<*mut c_void> {
        let t = self.tabs.iter().rev().find(|t| !t.exited)?;
        if let Some(c) = t.saved.color.as_ref().filter(|c| self.collapsed_groups.contains(*c)) {
            if let Some(h) = crate::groups_ui::header_row_of(c) {
                return Some(h);
            }
        }
        Some(t.row)
    }

    /// Python `_refresh_accel_labels`: the key letter on each "+" button.
    pub(crate) fn refresh_accel_labels(&self) {
        for (action, text, lbl) in &self.chrome.accel_labels {
            let key = bare_key_label(self, action);
            unsafe {
                gtk_label_set_text(*lbl as *mut c_void, cstr(&mnemonic_label(tr(text), &key)).as_ptr());
                // the letter alone does not say which keys go with it
                let btn = tabit_vte::gtk::gtk_widget_get_parent(tabit_vte::gtk::gtk_widget_get_parent(*lbl as *mut c_void));
                let full = accel_label(self, action, true);
                let tip = if full.is_empty() { tr("No shortcut (Shortcuts\u{2026} sets one)").to_string() } else { full };
                gtk_widget_set_tooltip_text(btn, cstr(&tip).as_ptr());
            }
        }
    }

    /// Chat… shows only while the web server runs, Knowledge… while the
    /// notes are on.
    pub(crate) fn sync_chat_button(&self) {
        for (b, on) in [(self.chrome.chat_btn, self.server.is_some()), (self.chrome.kb_btn, self.kb_port().is_some())] {
            if b != 0 {
                unsafe { tabit_vte::gtk::gtk_widget_set_visible(b as *mut c_void, on as libc::c_int) };
            }
        }
    }

    /// Python `set_title(f"{row.session_label} — tabit")` on select.
    pub(crate) fn sync_window_title(&self) {
        let shown = self.active_tab.as_deref().and_then(|id| self.tabs.iter().find(|t| t.id == id));
        let title = match shown {
            Some(t) => {
                let label = unsafe { ptr_to_string(tabit_vte::gtk::gtk_label_get_text(t.title_lbl)) };
                let sub = unsafe { ptr_to_string(tabit_vte::gtk::gtk_label_get_text(t.sub_lbl)) };
                let shown_sub = unsafe { ffi::gtk_widget_get_visible(t.sub_lbl) } != 0;
                if shown_sub && !sub.is_empty() {
                    format!("{label} {sub} — tabit")
                } else {
                    format!("{label} — tabit")
                }
            }
            None => "tabit".to_string(),
        };
        unsafe { gtk_window_set_title(self.win, cstr(&title).as_ptr()) };
    }
}

#[cfg(test)]
mod look_tests {
    use super::*;

    #[test]
    fn the_jump_goes_to_who_asks_first_then_to_who_is_done() {
        let t = |v: &[&str]| v.iter().enumerate().map(|(i, s)| (i.to_string(), s.to_string())).collect::<Vec<_>>();
        let l = t(&["blocked", "ready", "idle", "blocked"]);
        assert_eq!(next_waiting(&l, Some(0)), Some("3"));
        assert_eq!(next_waiting(&l, Some(3)), Some("0"), "round again");
        assert_eq!(next_waiting(&l, None), Some("0"));
        assert_eq!(next_waiting(&t(&["idle", "ready", "blocked"]), Some(2)), Some("1"), "the shown one is no news");
        assert_eq!(next_waiting(&t(&["idle", "working"]), Some(0)), None);
        assert_eq!(next_waiting(&[], None), None);
    }


    #[test]
    fn mnemonic_labels_follow_python() {
        assert_eq!(mnemonic_label("+ Serial", "S"), "+ (S)erial");
        assert_eq!(mnemonic_label("+ Open", "N"), "+ Ope(N)");
        assert_eq!(mnemonic_label("+ tmux", "K"), "+ tmux(K)");
        assert_eq!(mnemonic_label("+ tmux", "Page Down"), "+ tmux(Page Down)");
        assert_eq!(mnemonic_label("+ AI", ""), "+ AI");
    }

    #[test]
    fn icon_classes_follow_python() {
        assert_eq!(icon_class("utilities-terminal-symbolic"), Some("ic-shell"));
        assert_eq!(icon_class("view-grid-symbolic"), Some("ic-tmux"));
        assert_eq!(icon_class("tabit-ai"), None);
    }
}

// ---- Terminal find bar (Python `_build_term_search_bar`) -------------

/// The find bar widgets, kept on the app so one bar serves whichever
/// terminal is in front.
#[derive(Default)]
pub struct FindBar {
    pub case: usize,
    pub word: usize,
    pub highlight: usize,
    pub status: usize,
    /// 1-based index of the current match, 0 when none.
    pub idx: usize,
}

/// Python `_term_count_matches`: plain text, optional case and word
/// boundaries.
pub fn count_matches(hay: &str, needle: &str, match_case: bool, whole_word: bool) -> usize {
    if needle.is_empty() {
        return 0;
    }
    let (h, n) = if match_case { (hay.to_string(), needle.to_string()) } else { (hay.to_lowercase(), needle.to_lowercase()) };
    let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    let mut count = 0;
    let mut from = 0;
    while let Some(at) = h[from..].find(&n) {
        let start = from + at;
        let end = start + n.len();
        let ok = !whole_word || (!word(h[..start].chars().next_back()) && !word(h[end..].chars().next()));
        if ok {
            count += 1;
            from = end;
        } else {
            from = start + h[start..].chars().next().map(char::len_utf8).unwrap_or(1);
        }
    }
    count
}

/// Python `_update_term_search_status`.
pub fn find_status_text(text: &str, current: usize, total: usize) -> String {
    if text.is_empty() {
        String::new()
    } else if total == 0 {
        tr("No matches").into()
    } else if current > 0 {
        format!("{current}/{total}")
    } else {
        trf(format!("{total} matches"))
    }
}

/// Build the find bar: a search entry, up/down, Match Case, Whole Word,
/// Highlight, close and a status label. Returns (bar, entry).
pub fn build_find_bar() -> (*mut c_void, *mut c_void, FindBar) {
    use tabit_vte::gtk::gtk_check_button_new_with_label;
    unsafe {
        let bar = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6);
        add_class(bar, "search-bar");
        add_class(bar, "find-bar");
        for f in [ffi::gtk_widget_set_margin_start, ffi::gtk_widget_set_margin_end, ffi::gtk_widget_set_margin_top, ffi::gtk_widget_set_margin_bottom] {
            f(bar, 4);
        }
        let entry = ffi::gtk_search_entry_new();
        in_lang(entry, move || gtk_entry_set_placeholder_text(entry, cstr(tr("Search terminal...")).as_ptr()));
        ffi::gtk_entry_set_width_chars(entry, 30);
        let icon_btn = |name: &std::ffi::CStr| ffi::gtk_button_new_from_icon_name(name.as_ptr(), ffi::GTK_ICON_SIZE_BUTTON);
        let (prev, next) = (icon_btn(c"go-up-symbolic"), icon_btn(c"go-down-symbolic"));
        let chk = || gtk_check_button_new_with_label(cstr("").as_ptr());
        let (case, word, hl) = (chk(), chk(), chk());
        gtk_toggle_button_set_active(hl, 1);
        let close = icon_btn(c"window-close-symbolic");
        in_lang(bar, move || find_bar_says([prev, next, case, word, hl, close]));
        ffi::gtk_button_set_relief(close, ffi::GTK_RELIEF_NONE);
        let status = gtk_label_new(cstr("").as_ptr());
        add_class(status, "session-sub");
        for w in [entry, prev, next, case, word, hl, close, status] {
            gtk_box_pack_start(bar, w, 0, 0, 0);
        }
        tabit_vte::gtk::gtk_widget_set_no_show_all(bar, 1);
        tabit_vte::gtk::gtk_widget_hide(bar);

        connect_void(entry, "search-changed", || find_step(true, true));
        connect_void(entry, "activate", || find_step(true, false));
        connect_void(next, "clicked", || find_step(true, false));
        connect_void(prev, "clicked", || find_step(false, false));
        connect_void(case, "toggled", || find_step(true, true));
        connect_void(word, "toggled", || find_step(true, true));
        connect_void(hl, "toggled", || find_step(true, true));
        connect_void(close, "clicked", close_find);
        tabit_vte::events::connect_event(entry, "key-press-event", |ev| {
            let (kv, state) = tabit_vte::gtk::event_key(ev);
            match kv {
                0xff1b => {
                    close_find();
                    true
                }
                0xffc0 => {
                    find_step(state & tabit_vte::gtk::GDK_SHIFT_MASK == 0, false);
                    true
                }
                _ => false,
            }
        });
        let fb = FindBar { case: case as usize, word: word as usize, highlight: hl as usize, status: status as usize, idx: 0 };
        (bar, entry, fb)
    }
}

/// The texts of a find bar: its buttons up, down, Match Case, Whole Word,
/// Highlight and close.
pub fn find_bar_says([prev, next, case, word, hl, close]: [*mut c_void; 6]) {
    let tip = |b, s: &'static str| unsafe { gtk_widget_set_tooltip_text(b, cstr(tr(s)).as_ptr()) };
    let text = |b, s: &'static str| unsafe { tabit_vte::gtk::gtk_button_set_label(b, cstr(tr(s)).as_ptr()) };
    tip(prev, "Previous occurrence");
    tip(next, "Next occurrence");
    text(case, "Match Case");
    text(word, "Whole Word");
    text(hl, "Highlight");
    tip(hl, "Highlight all matches");
    tip(close, "Close search");
}

/// Show the find bar over the terminal and put the cursor in it (Python
/// `_term_find_trigger`).
pub fn open_find(app: &TabitApp) {
    unsafe {
        tabit_vte::gtk::gtk_widget_set_no_show_all(app.find_bar, 0);
        gtk_widget_show_all(app.find_bar);
        tabit_vte::gtk::gtk_widget_grab_focus(app.find_entry);
        tabit_vte::gtk::gtk_editable_select_region(app.find_entry, 0, -1);
    }
}

/// Hide the bar, stop painting hits, back to the terminal.
pub fn close_find() {
    let Some(rc) = app_rc() else { return };
    let Ok(mut m) = rc.try_borrow_mut() else { return };
    unsafe {
        tabit_vte::gtk::gtk_widget_set_no_show_all(m.find_bar, 1);
        tabit_vte::gtk::gtk_widget_hide(m.find_bar);
        gtk_label_set_text(m.chrome.find.status as *mut c_void, cstr("").as_ptr());
    }
    m.chrome.find.idx = 0;
    if let Some(v) = m.active_vte() {
        v.search_clear();
    }
    m.focus_active_content();
}

/// One step of the search, forward or back; `reset` starts the count
/// over (typing, or a box ticked).
pub fn find_step(forward: bool, reset: bool) {
    let Some(rc) = app_rc() else { return };
    let Ok(mut m) = rc.try_borrow_mut() else { return };
    m.term_find_step(forward, reset);
}

impl TabitApp {
    pub(crate) fn term_find_step(&mut self, forward: bool, reset: bool) {
        let on = |w: usize| unsafe { gtk_toggle_button_get_active(w as *mut c_void) } != 0;
        let fb = &self.chrome.find;
        let (case, word, hl, status) = (on(fb.case), on(fb.word), on(fb.highlight), fb.status as *mut c_void);
        let text = unsafe { ptr_to_string(gtk_entry_get_text(self.find_entry)) };
        if reset {
            self.chrome.find.idx = 0;
        }
        let Some(vte) = self.active_vte() else { return };
        let set_status = |cur: usize, total: usize| unsafe {
            gtk_label_set_text(status, cstr(&find_status_text(&text, cur, total)).as_ptr());
        };
        if text.is_empty() || !vte.search_set_text(&text, case, word) {
            vte.search_clear();
            set_status(0, 0);
            self.chrome.find.idx = 0;
            return;
        }
        let found = if forward { vte.search_find_next() } else { vte.search_find_previous() };
        if !hl {
            vte.search_clear();
        }
        let total = vte.text_all().map(|t| count_matches(&t, &text, case, word)).unwrap_or(0);
        if !found || total == 0 {
            self.chrome.find.idx = 0;
            set_status(0, total);
            return;
        }
        let idx = self.chrome.find.idx;
        let idx = if forward {
            if idx == 0 || idx >= total { 1 } else { idx + 1 }
        } else if idx <= 1 {
            total
        } else {
            idx - 1
        };
        self.chrome.find.idx = idx;
        set_status(idx, total);
    }
}

#[cfg(test)]
mod find_tests {
    use super::*;

    #[test]
    fn match_count_and_status_follow_python() {
        assert_eq!(count_matches("foo Foo food", "foo", false, false), 3);
        assert_eq!(count_matches("foo Foo food", "foo", true, false), 2);
        assert_eq!(count_matches("foo Foo food", "foo", false, true), 2);
        assert_eq!(find_status_text("x", 0, 0), "No matches");
        assert_eq!(find_status_text("x", 2, 5), "2/5");
        assert_eq!(find_status_text("x", 0, 5), "5 matches");
        assert_eq!(find_status_text("", 0, 5), "");
    }
}

// ---- Row subtitle and the live folder of a shell tab -----------------

/// Set a row's subtitle; an empty one hides (Python `subtitle.set_no_show_all(not sub)`).
pub fn set_row_sub(lbl: *mut c_void, text: &str) {
    unsafe {
        gtk_label_set_text(lbl, cstr(text).as_ptr());
        tabit_vte::gtk::gtk_widget_set_no_show_all(lbl, text.is_empty() as libc::c_int);
        tabit_vte::gtk::gtk_widget_set_visible(lbl, (!text.is_empty()) as libc::c_int);
    }
}

/// Python `_refresh_term_cwd` display: `~` for home, and a long path
/// keeps its first level, "...", and its last.
pub fn short_cwd(cwd: &str) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    let shown = if !home.is_empty() && cwd == home {
        "~".to_string()
    } else if !home.is_empty() && cwd.starts_with(&format!("{home}/")) {
        format!("~{}", &cwd[home.len()..])
    } else {
        cwd.to_string()
    };
    let parts: Vec<&str> = shown.split('/').collect();
    if parts.len() > 3 {
        format!("{}/{}/.../{}", parts[0], parts[1], parts[parts.len() - 1])
    } else {
        shown
    }
}

/// Python `_save_sessions`' folder for a tab: the one its process is in
/// now (`live`), else what is saved. A folder it `wanted` but could not
/// start in (a disk not mounted) is kept while the tab sits in home.
/// Gives (folder to save, whether it still wants that folder).
pub fn cwd_to_save(saved: &str, live: Option<&str>, wanted: Option<&str>, home: &str) -> (String, bool) {
    match (live, wanted) {
        (None, Some(w)) => (w.to_string(), true),
        (Some(l), Some(w)) if l == home => (w.to_string(), true),
        (Some(l), _) => (l.to_string(), false),
        (None, None) => (saved.to_string(), false),
    }
}

fn refresh_tab_cwd(id: &str) {
    let Some(app) = app_rc() else { return };
    let Ok(mut m) = app.try_borrow_mut() else { return };
    let wanted = m.chrome.cwd_wanted.get(id).cloned();
    let Some(t) = m.tabs.iter_mut().find(|t| t.id == id) else { return };
    if t.exited || !t.saved.track_cwd {
        return;
    }
    let Some(crate::app::TabContent::Terminal(p)) = &t.content else { return };
    let Some(live) = live_cwd(p.child_pid.get()) else { return };
    let (cwd, still) = cwd_to_save(&t.saved.cwd, Some(&live), wanted.as_deref(), &crate::session::expand_tilde("~"));
    let same = cwd == t.saved.cwd;
    if !still {
        m.chrome.cwd_wanted.remove(id);
    }
    if same {
        return;
    }
    let Some(t) = m.tabs.iter_mut().find(|t| t.id == id) else { return };
    t.saved.cwd = cwd.clone();
    set_row_sub(t.sub_lbl, &short_cwd(&cwd));
    crate::groups_ui::set_row_tip(t.row, &crate::groups_ui::row_tip(&t.saved));
    m.save_state_soon();
    m.sync_window_title();
}

/// A shell tab's subtitle follows its folder (Python calls
/// `_refresh_term_cwd` on output); the folder is saved for the restart.
/// Uses a 500 ms leading-edge throttle with a single trailing-edge check
/// so quick `cd` + prompt redraw sequences never leave `t.saved.cwd` stale.
pub fn watch_cwd(id: &str, vte: *mut c_void) {
    let id = id.to_string();
    let last = std::rc::Rc::new(std::cell::Cell::new(
        std::time::Instant::now() - std::time::Duration::from_secs(1),
    ));
    let pending = std::rc::Rc::new(std::cell::Cell::new(false));
    connect_void(vte, "contents-changed", move || {
        if last.get().elapsed() < std::time::Duration::from_millis(500) {
            if !pending.get() {
                pending.set(true);
                let id_t = id.clone();
                let last_t = std::rc::Rc::clone(&last);
                let pending_t = std::rc::Rc::clone(&pending);
                timeout_add(500, move || {
                    pending_t.set(false);
                    last_t.set(std::time::Instant::now());
                    refresh_tab_cwd(&id_t);
                    false
                });
            }
            return;
        }
        last.set(std::time::Instant::now());
        refresh_tab_cwd(&id);
    });
}

#[cfg(test)]
mod cwd_tests {
    use super::*;

    #[test]
    fn a_folder_not_mounted_is_kept_while_the_tab_sits_in_home() {
        let h = "/home/u";
        // started in home for a missing folder: that folder is saved
        assert_eq!(cwd_to_save("/mnt/x", Some(h), Some("/mnt/x"), h), ("/mnt/x".into(), true));
        assert_eq!(cwd_to_save("/mnt/x", None, Some("/mnt/x"), h), ("/mnt/x".into(), true));
        // it moved on: that is its folder now
        assert_eq!(cwd_to_save("/mnt/x", Some("/tmp"), Some("/mnt/x"), h), ("/tmp".into(), false));
        // nothing wanted: the live folder, home too; no process: as saved
        assert_eq!(cwd_to_save("/srv", Some(h), None, h), (h.into(), false));
        assert_eq!(cwd_to_save("/srv", None, None, h), ("/srv".into(), false));
    }

    #[test]
    fn sidebar_width_follows_the_list_side() {
        assert_eq!(sidebar_width_of("left", 1100, 260), Some(260));
        assert_eq!(sidebar_width_of("right", 1100, 800), Some(300));
        assert_eq!(sidebar_width_of("left", 1100, 50), Some(140));
        assert_eq!(sidebar_width_of("", 1100, 230), Some(230), "as built: left");
        assert_eq!(sidebar_width_of("left", 0, 200), None);
    }

    #[test]
    fn short_cwd_follows_python() {
        let home = std::env::var("HOME").unwrap_or_default();
        if home.is_empty() {
            return;
        }
        assert_eq!(short_cwd(&home), "~");
        assert_eq!(short_cwd(&format!("{home}/proj")), "~/proj");
        assert_eq!(short_cwd(&format!("{home}/a/b/c")), "~/a/.../c");
        assert_eq!(short_cwd("/etc"), "/etc");
        assert_eq!(short_cwd("/usr/local/share/x"), "/usr/.../x");
    }

    #[test]
    fn new_shell_row_shows_its_short_folder() {
        let home = std::env::var("HOME").unwrap_or_default();
        if home.is_empty() {
            return;
        }
        // "+ Terminal" and the phone API make a shell with no sub
        let mut t = crate::session::SavedTab::from_json_value(&serde_json::json!({
            "label": "shell", "sub": "", "icon": "utilities-terminal-symbolic",
            "argv": ["/bin/bash"], "cwd": format!("{home}/a/b/c"), "track_cwd": true
        }))
        .unwrap();
        assert_eq!(shown_sub(&t), "~/a/.../c");
        t.cwd = "~".into();
        assert_eq!(shown_sub(&t), "~");
        // a shell saved by an older tabit 3 with its first folder as sub
        t.sub = "/old/folder".into();
        assert_eq!(shown_sub(&t), "~");
    }
}

// ---- Terminal button bar ---------------------------------------------

/// Python `_populate_cmd_bar` first button: "Find  (Shift+Ctrl+F)".
pub fn add_cmd_bar_find(app: &TabitApp) {
    let acc = accel_label(app, "term_find", true);
    let (label, tip) = if acc.is_empty() {
        (tr("Find").to_string(), tr("Search the terminal").to_string())
    } else {
        (format!("{}  ({acc})", tr("Find")), format!("{} — {acc}", tr("Search the terminal")))
    };
    let b = unsafe { gtk_button_new_with_label(cstr(&label).as_ptr()) };
    unsafe {
        gtk_widget_set_tooltip_text(b, cstr(&tip).as_ptr());
        gtk_widget_set_can_focus(b, 0);
        gtk_box_pack_start(app.cmd_bar, b, 0, 0, 0);
    }
    connect_void(b, "clicked", || {
        if let Some(rc) = app_rc() {
            if let Ok(m) = rc.try_borrow() {
                open_find(&m);
            }
        }
    });
}

impl TabitApp {
    /// A note page has its own tool bar at the foot (Python puts the
    /// command bar on terminal pages only): hide this one when the shown
    /// tab is not a terminal.
    pub(crate) fn sync_cmd_bar_visible(&self) {
        let is_term = |id: &Option<String>| {
            id.as_deref()
                .and_then(|id| self.tabs.iter().find(|t| t.id == id))
                .is_some_and(|t| !matches!(t.content, Some(crate::app::TabContent::Note(_))))
        };
        let show = is_term(&self.active_tab);
        let scroll = unsafe { gtk_widget_get_parent(gtk_widget_get_parent(self.cmd_bar)) };
        if !scroll.is_null() {
            unsafe {
                tabit_vte::gtk::gtk_widget_set_no_show_all(scroll, (!show) as libc::c_int);
                tabit_vte::gtk::gtk_widget_set_visible(scroll, show as libc::c_int);
            }
        }
        if !show {
            unsafe {
                tabit_vte::gtk::gtk_widget_set_no_show_all(self.find_bar, 1);
                tabit_vte::gtk::gtk_widget_hide(self.find_bar);
            }
        }
    }
}

/// The name a tab shows: a new note has none of its own yet.
pub fn shown_label(saved: &SavedTab) -> &str {
    if saved.is_note() && saved.note_path().is_none() && saved.label == "untitled" { tr("untitled") } else { &saved.label }
}

/// The subtitle a running tab shows: its saved one, or a shell's folder.
pub fn shown_sub(saved: &SavedTab) -> String {
    // a folder-tracking tab always shows its live folder, also when an older
    // tabit 3 saved the folder it was opened in as its sub
    if saved.track_cwd {
        short_cwd(&crate::session::expand_tilde(&saved.cwd))
    } else if saved.is_note() && saved.note_path().is_none() && saved.sub == "note" {
        tr("note").to_string()
    } else {
        saved.sub.clone()
    }
}

// ---- The Rust-only tab filter, always shown above the tab list ------

/// A letter typed while the tab list has the keyboard goes on in the
/// filter; Esc in the filter clears it and gives the keyboard back to the
/// shown tab.
fn install_type_to_filter(listbox: *mut c_void, entry: *mut c_void) {
    use tabit_vte::gtk::{event_key, gtk_widget_grab_focus};
    extern "C" {
        fn gdk_keyval_to_unicode(kv: libc::c_uint) -> u32;
        fn gtk_editable_set_position(e: *mut c_void, pos: libc::c_int);
    }
    tabit_vte::events::connect_event(listbox, "key-press-event", move |ev| {
        let (kv, state) = event_key(ev);
        if state & (tabit_vte::gtk::GDK_CONTROL_MASK | tabit_vte::gtk::GDK_MOD1_MASK) != 0 {
            return false;
        }
        let ch = char::from_u32(unsafe { gdk_keyval_to_unicode(kv) }).filter(|c| !c.is_control() && !c.is_whitespace());
        let Some(ch) = ch else { return false };
        unsafe {
            gtk_widget_grab_focus(entry);
            gtk_entry_set_text(entry, cstr(&ch.to_string()).as_ptr());
            gtk_editable_set_position(entry, -1);
        }
        true
    });
    tabit_vte::events::connect_event(entry, "key-press-event", move |ev| {
        if event_key(ev).0 != 0xff1b {
            return false;
        }
        // the "changed" handler shows every tab again
        unsafe { gtk_entry_set_text(entry, c"".as_ptr()) };
        if let Some(rc) = app_rc() {
            if let Ok(m) = rc.try_borrow() {
                m.focus_active_content();
            }
        }
        true
    });
}

/// The filter shortcut: put the cursor in the filter, its text selected.
pub fn focus_filter(app: &TabitApp) {
    unsafe {
        tabit_vte::gtk::gtk_widget_grab_focus(app.search_entry);
        tabit_vte::gtk::gtk_editable_select_region(app.search_entry, 0, -1);
    }
}

/// Python `_action_accel_label` where the app may be busy (a note page
/// is built while the app is borrowed): the keys file is read instead.
pub fn action_accel_label(action: &str) -> String {
    if let Some(rc) = app_rc() {
        if let Ok(m) = rc.try_borrow() {
            return accel_label(&m, action, true);
        }
    }
    let keys = crate::shortcuts::KeyMap::load(&tabit_core::config::config_dir().join("keys.json"));
    keys_accel_label(&keys, action, true)
}

// ---- Note rows (Python `_add_note_session`, `_refresh_note_title`) ----

/// The note's row: path tooltip, "missing · folder" when not loaded, and
/// the unsaved mark on the name and the window title.
pub fn dress_note_row(id: &str, np: &crate::note::NotePane, row: *mut c_void, title: *mut c_void, sub: *mut c_void, saved: &SavedTab) {
    let path = saved.note_path().unwrap_or_default();
    let tip = if path.is_empty() { tr("untitled note").to_string() } else { path };
    unsafe { gtk_widget_set_tooltip_text(row, cstr(&tip).as_ptr()) };
    if let Some(why) = np.unloaded {
        set_row_sub(sub, &format!("{} · {}", tr(why), saved.sub));
    }
    let id = id.to_string();
    let buffer = np.buffer;
    let title_alive = std::rc::Rc::new(std::cell::Cell::new(true));
    {
        let title_alive = std::rc::Rc::clone(&title_alive);
        connect_void(title, "destroy", move || title_alive.set(false));
    }
    connect_void(buffer, "modified-changed", move || {
        if !title_alive.get() {
            return;
        }
        let dirty = unsafe { tabit_vte::gtk::gtk_text_buffer_get_modified(buffer) } != 0;
        let Some(rc) = app_rc() else { return };
        let Ok(m) = rc.try_borrow() else {
            // the app is busy (a save from a key): only the row
            set_note_title(title, dirty);
            return;
        };
        set_note_title(title, dirty);
        if m.active_tab.as_deref() == Some(id.as_str()) {
            m.sync_window_title();
        }
    });
}

fn set_note_title(title: *mut c_void, dirty: bool) {
    let cur = unsafe { ptr_to_string(tabit_vte::gtk::gtk_label_get_text(title)) };
    let base = cur.strip_suffix(" *").unwrap_or(&cur).to_string();
    let text = if dirty { format!("{base} *") } else { base };
    unsafe { gtk_label_set_text(title, cstr(&text).as_ptr()) };
}
