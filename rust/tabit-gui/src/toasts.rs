//! In-app notifications (Python `_show_toast`, `_toast_tick`,
//! `_render_toasts`, `_make_ai_status_bar`, `_make_ai_peek_bar`):
//!
//! - toast cards at the foot of the tab list, one per tab, three shown,
//!   the rest behind "N more"; a 5 s wait before a status change is
//!   believed; "normal" urgency cards go after 6 s in view, "low" ones
//!   are never drawn; the opened list scrolls once it outgrows the window;
//! - the desktop popup, with "Switch to it";
//! - the count row: every AI tab by status, click to jump and cycle,
//!   with a clock;
//! - the peeks: AI tabs scrolled out of view above or below the list;
//! - the `↻` background-work tooltip on an AI tab's status glyph, and the
//!   servers an idle one still runs.

use crate::app::TabitApp;
use libc::{c_int, c_void};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use serde_json::Value;
use tabit_core::lang::{tr, trf};
use tabit_vte::events::{connect_void, idle_add, timeout_add};
use tabit_vte::gtk::{
    add_class, container_clear, cstr, gtk_box_new, gtk_box_pack_end, gtk_box_pack_start, gtk_button_new_with_label,
    gtk_label_new, gtk_label_set_ellipsize, gtk_label_set_text, gtk_label_set_xalign, gtk_list_box_select_row,
    gtk_scrolled_window_get_vadjustment, gtk_widget_get_parent, gtk_widget_set_can_focus, gtk_widget_set_no_show_all,
    gtk_widget_set_tooltip_text, gtk_widget_set_visible, gtk_widget_show_all,
    GTK_ORIENTATION_HORIZONTAL, GTK_ORIENTATION_VERTICAL,
};

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Alloc {
    x: c_int,
    y: c_int,
    w: c_int,
    h: c_int,
}

extern "C" {
    fn gtk_overlay_new() -> *mut c_void;
    fn gtk_overlay_add_overlay(o: *mut c_void, w: *mut c_void);
    fn g_object_ref(o: *mut c_void) -> *mut c_void;
    fn g_object_unref(o: *mut c_void);
    fn gtk_label_set_max_width_chars(l: *mut c_void, n: c_int);
    fn gtk_box_reorder_child(b: *mut c_void, child: *mut c_void, pos: c_int);
    fn gtk_widget_get_allocation(w: *mut c_void, a: *mut Alloc);
    fn gtk_widget_get_mapped(w: *mut c_void) -> c_int;
    fn gtk_adjustment_get_value(a: *mut c_void) -> f64;
    fn gtk_adjustment_get_page_size(a: *mut c_void) -> f64;
    fn gtk_window_is_active(w: *mut c_void) -> c_int;
    fn gtk_widget_is_visible(w: *mut c_void) -> c_int;
    fn gtk_window_present_with_time(w: *mut c_void, t: u32);
    fn gtk_widget_translate_coordinates(w: *mut c_void, to: *mut c_void, x: c_int, y: c_int, ox: *mut c_int, oy: *mut c_int) -> c_int;
    fn gdk_display_get_default() -> *mut c_void;
    fn gdk_display_get_default_seat(d: *mut c_void) -> *mut c_void;
    fn gdk_seat_get_pointer(s: *mut c_void) -> *mut c_void;
    fn gdk_window_get_device_position(w: *mut c_void, dev: *mut c_void, x: *mut c_int, y: *mut c_int, mask: *mut u32) -> *mut c_void;
}

#[cfg(not(target_os = "macos"))]
extern "C" {
    fn gdk_x11_window_get_type() -> usize;
    fn gdk_x11_get_server_time(w: *mut c_void) -> u32;
    fn g_type_check_instance_is_a(inst: *mut c_void, t: usize) -> c_int;
}

/// A status change worth a card, and what it says (Python `_AGENT_NOTIFY`).
pub fn notify_text(status: &str) -> Option<&'static str> {
    match status {
        "ready" => Some(tr("Finished \u{2014} open the tab to review.")),
        "blocked" => Some(tr("Waiting for input or approval.")),
        "background" => Some(tr("Replied \u{2014} background work still running.")),
        _ => None,
    }
}

/// The two that wait on you.
fn waiting(status: &str) -> bool {
    matches!(status, "ready" | "blocked")
}

/// Python `_should_arm_notify`: on the way in only; a change between the
/// two ways of waiting counts only while the first is still pending.
pub fn should_arm(prev: &str, status: &str, pending: bool) -> bool {
    if notify_text(status).is_none() {
        return false;
    }
    !((prev == status || waiting(prev)) && !pending)
}

/// Python `_toast_more_label`.
pub fn more_label(hidden: usize, blocked: usize, expanded: bool) -> String {
    if expanded {
        return tr("Collapse \u{25be}").into();
    }
    if hidden == 0 {
        return String::new();
    }
    let mut t = format!("{hidden} more");
    if blocked > 0 {
        t.push_str(&format!(" \u{b7} {blocked} need input"));
    }
    trf(t + " \u{25b4}")
}

pub const DELAY_S: f64 = 5.0;

/// Python `_agent_notify_fire`: the desktop popup goes up once the delay is
/// over and the status still holds, only while tabit is not in front (in
/// front, the card is the whole notification).
pub fn desktop_due(notify_on: bool, still: bool, window_active: bool) -> bool {
    notify_on && still && !window_active
}

/// libnotify urgency for a settings level (Python `_notify_urgency`).
pub fn desktop_urgency(level: &str) -> c_int {
    match level {
        "low" => 0,
        "normal" => 1,
        _ => 2,
    }
}
/// Python `_agent_notify_fire`: the in-app card for a settings level.
/// None for "low" (the sidebar is enough), else Some(sticky): "critical"
/// waits to be dismissed, and so does any card that goes up while tabit
/// is behind, since a timer would run out while nobody was looking.
pub fn card_for(level: &str, window_active: bool) -> Option<bool> {
    match level {
        "low" => None,
        "critical" => Some(true),
        _ => Some(!window_active),
    }
}

/// Python `_toast_tick`: cards count down only with tabit in front, the
/// pointer off the stack, and the list folded.
pub fn counts_down(window_active: bool, hovered: bool, expanded: bool) -> bool {
    window_active && !hovered && !expanded
}

/// Python `_TOAST_GAP`, `_TOAST_CARD_H`, `_TOAST_CTRL_H`,
/// `_TOAST_EXPANDED_MAX` (measured at the default UI font).
pub const GAP: i32 = 4;
pub const CARD_H: i32 = 44;
pub const CTRL_H: i32 = 17;
pub const EXPANDED_MAX: i32 = 334;

/// Python `_toast_list_height`: how tall that many cards stack up.
pub fn list_height(cards: usize) -> i32 {
    if cards == 0 {
        return 0;
    }
    cards as i32 * CARD_H + (cards as i32 - 1) * GAP
}

/// Python `_toast_expanded_height`: how tall the opened list may be, the
/// control row taken off; at least one card.
pub fn expanded_height(room: i32) -> i32 {
    CARD_H.max(EXPANDED_MAX.min(room) - CTRL_H - GAP)
}

/// Is the opened list too long for its room, so it scrolls?
pub fn list_scrolls(expanded: bool, cards: usize, room: i32) -> bool {
    expanded && list_height(cards) > expanded_height(room)
}

/// Python `_toast_hovered`: is the pointer at (`px`, `py`) inside the box
/// at (`x`, `y`), `w` x `h`?
pub fn inside(px: c_int, py: c_int, x: c_int, y: c_int, w: c_int, h: c_int) -> bool {
    x <= px && px < x + w && y <= py && py < y + h
}

/// Python `_set_agent_status`: the servers an idle tab's background
/// items still run, as "server :3000, :3001: npm run dev".
pub fn server_lines(items: &[Value]) -> Vec<String> {
    items
        .iter()
        .filter(|it| it.get("server").and_then(|v| v.as_bool()).unwrap_or(false))
        .map(|it| {
            let ports: Vec<String> = it
                .get("ports")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|p| p.as_u64()).map(|p| format!(":{p}")).collect())
                .unwrap_or_default();
            trf(format!("server {}: {}", ports.join(", "), it.get("label").and_then(|v| v.as_str()).unwrap_or("")))
        })
        .collect()
}

/// Python `tip` in `_set_agent_status`: background lists its work, idle
/// the servers it keeps up, one bullet each.
pub fn agent_tip(status: &str, bg: &[String]) -> String {
    let head = crate::groups_ui::status_tip(status);
    if !matches!(status, "background" | "idle") || bg.is_empty() {
        return head.to_string();
    }
    std::iter::once(head.to_string()).chain(bg.iter().map(|l| format!("\u{2022} {l}"))).collect::<Vec<_>>().join("\n")
}

/// Where a row sits against the tab list's view (Python
/// `_ai_viewport_band`): -1 above, 1 below, 0 in view or not measured.
pub fn band(y: c_int, h: c_int, top: f64, page: f64) -> i8 {
    if page <= 1.0 || h <= 1 {
        return 0;
    }
    let mid = y as f64 + h as f64 / 2.0;
    if mid < top {
        -1
    } else if mid > top + page {
        1
    } else {
        0
    }
}

pub const SHOWN: usize = 3;
pub const SECONDS: u32 = 6;
/// Slot order of the count row and the peeks (Python `_AI_ATTENTION_ORDER`).
pub const ORDER: [&str; 5] = ["blocked", "ready", "background", "working", "idle"];

pub fn slot_glyph(st: &str) -> &'static str {
    match st {
        "blocked" => "?",
        "ready" => "\u{2714}",                // the rows' check mark
        "background" => "\u{21bb}",
        "working" => "\u{25b6}",
        _ => "\u{23f8}",
    }
}

pub fn slot_tip(st: &str) -> &'static str {
    match st {
        "blocked" => tr("Needs input"),
        "ready" => tr("Done \u{2014} review"),
        "background" => tr("Replied \u{2014} background work still running"),
        "working" => tr("Working"),
        _ => tr("Idle"),
    }
}

/// One card's facts.
#[derive(Debug, Clone, PartialEq)]
pub struct Note {
    pub id: String,
    pub status: String,
    /// Seconds left in view; `None` waits to be dismissed (critical).
    pub left: Option<u32>,
    /// When it came, "HH:MM" (Python `note["at"]`).
    pub at: String,
}

/// The card list, kept apart from GTK so it can be tested.
#[derive(Debug, Default)]
pub struct NoteList {
    pub notes: Vec<Note>,
    pub expanded: bool,
}

impl NoteList {
    /// Python `_show_toast`: one per tab, newest last.
    pub fn show(&mut self, id: &str, status: &str, sticky: bool) {
        self.notes.retain(|n| n.id != id);
        self.notes.push(Note { id: id.into(), status: status.into(), left: (!sticky).then_some(SECONDS), at: local_hhmm() });
    }

    /// Python `_follow_toast_status`: keep saying what the tab says, or go.
    pub fn follow(&mut self, id: &str, status: &str) -> bool {
        let Some(i) = self.notes.iter().position(|n| n.id == id) else {
            return false;
        };
        if self.notes[i].status == status {
            return false;
        }
        if notify_text(status).is_some() {
            self.notes[i].status = status.into();
        } else {
            self.notes.remove(i);
        }
        true
    }

    /// Opening the tab answers its card.
    pub fn clear_for(&mut self, id: &str) -> bool {
        let n = self.notes.len();
        self.notes.retain(|x| x.id != id);
        n != self.notes.len()
    }

    /// The cards shown now, oldest first.
    pub fn shown(&self) -> &[Note] {
        if self.expanded {
            &self.notes
        } else {
            &self.notes[self.notes.len().saturating_sub(SHOWN)..]
        }
    }

    /// Python `_toast_tick` body: count down shown, non-sticky cards.
    pub fn tick(&mut self) -> bool {
        let start = if self.expanded { 0 } else { self.notes.len().saturating_sub(SHOWN) };
        let mut gone = false;
        for n in &mut self.notes[start..] {
            if let Some(l) = n.left.as_mut() {
                *l = l.saturating_sub(1);
                gone |= *l == 0;
            }
        }
        self.notes.retain(|n| n.left != Some(0));
        gone
    }
}

/// GTK side, kept on `ChromeState`.
#[derive(Default)]
pub struct Toasts {
    pub list: NoteList,
    /// Tab id -> (status, fire time): changes waiting out `DELAY_S`.
    armed: HashMap<String, (String, f64)>,
    stack: usize,
    /// The box the cards go in, under the control row. Only it is
    /// rebuilt: the control row is built once, so a redraw never takes a
    /// button away between its press and its release.
    cards: usize,
    more: usize,
    clear: usize,
    bar: usize,
    clock: usize,
    peek_top: usize,
    peek_bottom: usize,
    scroll: usize,
    /// Status -> the next index a count click jumps to.
    cycle: HashMap<String, usize>,
    dirty: bool,
    /// What the count row shows now; redrawn only when it changes, so a
    /// click on a count is never lost to a redraw.
    last_counts: String,
    /// Tab id -> its desktop popup, kept so its buttons work and it can be
    /// closed (Python `row._agent_note`).
    desktop: HashMap<String, tabit_vte::optional::DesktopNote>,
    /// The room the opened list was drawn for (Python `_toast_room_seen`).
    room_seen: c_int,
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn local_hhmm() -> String {
    let t = unsafe { libc::time(std::ptr::null_mut()) };
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&t, &mut tm) };
    format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
}

/// Build the stack, the peeks and the count row in the sidebar; start
/// the 1 s tick. Called once from `chrome::install`.
pub fn install(app: &Rc<RefCell<TabitApp>>) {
    let Ok(mut m) = app.try_borrow_mut() else {
        return;
    };
    let sidebar = m.chrome.sidebar as *mut c_void;
    let scroll = unsafe { gtk_widget_get_parent(gtk_widget_get_parent(m.listbox)) };
    if sidebar.is_null() || scroll.is_null() {
        return;
    }
    // Python `_make_ai_peek_bar`: a right-aligned box over the list's top
    // or bottom edge, so showing one never moves the list
    let mk_peek = |cls: &str, top: bool| unsafe {
        let b = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 4);
        add_class(b, "ai-peek");
        add_class(b, cls);
        tabit_vte::gtk::gtk_widget_set_halign(b, 2); // END
        tabit_vte::gtk::gtk_widget_set_valign(b, if top { 1 } else { 2 }); // START / END
        gtk_widget_set_no_show_all(b, 1);
        gtk_widget_set_visible(b, 0);
        b
    };
    let peek_top = mk_peek("ai-peek-top", true);
    let peek_bottom = mk_peek("ai-peek-bottom", false);
    // Python `_toast_stack`: over the whole window, parked at the foot of
    // the tab list (see `place_toasts`)
    let stack = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, 4) };
    add_class(stack, "ai-toast-stack");
    unsafe {
        crate::chrome::ffi::gtk_widget_set_margin_start(stack, 10);
        crate::chrome::ffi::gtk_widget_set_margin_end(stack, 10);
        crate::chrome::ffi::gtk_widget_set_margin_top(stack, 10);
        crate::chrome::ffi::gtk_widget_set_margin_bottom(stack, 10);
        tabit_vte::gtk::gtk_widget_set_valign(stack, 2); // END
        tabit_vte::gtk::gtk_widget_set_halign(stack, 1); // START
        gtk_widget_set_no_show_all(stack, 1);
    }
    // Python: the control row sits over the cards, at the right; two
    // buttons, each shown only when it has something to do
    let ctrl = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6) };
    let flat = |label: &str| unsafe {
        let b = gtk_button_new_with_label(cstr(label).as_ptr());
        crate::chrome::ffi::gtk_button_set_relief(b, crate::chrome::ffi::GTK_RELIEF_NONE);
        add_class(b, "ai-toast-clear");
        gtk_widget_set_can_focus(b, 0);
        gtk_widget_set_no_show_all(b, 1);
        gtk_box_pack_start(ctrl, b, 0, 0, 0);
        b
    };
    let more = flat("");
    let clear = flat("");
    crate::ui_util::in_lang(clear, move || unsafe { tabit_vte::gtk::gtk_button_set_label(clear, cstr(tr("Clear all")).as_ptr()) });
    connect_void(more, "clicked", || {
        if let Some(app) = crate::chrome::app_rc() {
            if let Ok(mut m) = app.try_borrow_mut() {
                m.chrome.notes.list.expanded = !m.chrome.notes.list.expanded;
                m.render_toasts();
            }
        }
    });
    connect_void(clear, "clicked", || {
        if let Some(app) = crate::chrome::app_rc() {
            if let Ok(mut m) = app.try_borrow_mut() {
                m.chrome.notes.list = NoteList::default();
                m.render_toasts();
            }
        }
    });
    let cards = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, 0) };
    unsafe {
        tabit_vte::gtk::gtk_widget_set_halign(ctrl, 2); // GTK_ALIGN_END
        gtk_widget_set_no_show_all(ctrl, 1);
        gtk_box_pack_start(stack, ctrl, 0, 0, 0);
        gtk_box_pack_start(stack, cards, 0, 0, 0);
    }
    let bar = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 4) };
    add_class(bar, "ai-statusbar");
    let slots = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 4) };
    add_class(slots, "ai-peek"); // status colours, as in Python
    unsafe { gtk_widget_set_no_show_all(slots, 1) };
    let clock = unsafe { gtk_label_new(cstr(&local_hhmm()).as_ptr()) };
    add_class(clock, "ai-statusbar-clock");
    unsafe {
        gtk_label_set_xalign(clock, 1.0);
        gtk_box_pack_start(bar, slots, 0, 0, 0);
        gtk_box_pack_end(bar, clock, 1, 1, 0);
        gtk_box_pack_start(sidebar, bar, 0, 0, 0);
        // the list scroller goes into an overlay that carries the peeks
        let pos = index_in_box(sidebar, scroll);
        if pos >= 0 {
            let ov = gtk_overlay_new();
            g_object_ref(scroll);
            tabit_vte::gtk::gtk_container_remove(sidebar, scroll);
            tabit_vte::gtk::gtk_container_add(ov, scroll);
            g_object_unref(scroll);
            gtk_overlay_add_overlay(ov, peek_top);
            gtk_overlay_add_overlay(ov, peek_bottom);
            gtk_box_pack_start(sidebar, ov, 1, 1, 0);
            gtk_box_reorder_child(sidebar, ov, pos);
        }
        // the whole window's content goes into an overlay for the cards
        let win = m.win;
        let paned = m.main_paned;
        let ov = gtk_overlay_new();
        g_object_ref(paned);
        tabit_vte::gtk::gtk_container_remove(win, paned);
        tabit_vte::gtk::gtk_container_add(ov, paned);
        g_object_unref(paned);
        gtk_overlay_add_overlay(ov, stack);
        tabit_vte::gtk::gtk_container_add(win, ov);
        gtk_widget_show_all(bar);
    }
    let t = &mut m.chrome.notes;
    t.stack = stack as usize;
    t.cards = cards as usize;
    t.more = more as usize;
    t.clear = clear as usize;
    t.bar = slots as usize;
    t.clock = clock as usize;
    t.peek_top = peek_top as usize;
    t.peek_bottom = peek_bottom as usize;
    t.scroll = scroll as usize;
    t.dirty = true;
    let win = m.win;
    drop(m);
    // Python `_on_toast_resize`: redraw the opened list when the window
    // changes what it may use, from idle (not inside the allocation)
    tabit_vte::events::connect_size_allocate(win, |_| {
        let Some(app) = crate::chrome::app_rc() else { return };
        let Ok(mut m) = app.try_borrow_mut() else { return };
        if !m.chrome.notes.list.expanded {
            return;
        }
        let room = m.toasts_room();
        if room != m.chrome.notes.room_seen {
            m.chrome.notes.room_seen = room;
            idle_add(|| {
                if let Some(app) = crate::chrome::app_rc() {
                    if let Ok(mut m) = app.try_borrow_mut() {
                        m.render_toasts();
                    }
                }
            });
        }
    });
    let mut ticks = 0u32;
    timeout_add(1000, move || {
        ticks += 1;
        if let Some(app) = crate::chrome::app_rc() {
            if let Ok(mut m) = app.try_borrow_mut() {
                m.toasts_tick(ticks);
            }
        }
        true
    });
}

fn index_in_box(bx: *mut c_void, child: *mut c_void) -> c_int {
    let list = unsafe { tabit_vte::gtk::gtk_container_get_children(bx) };
    let (mut cur, mut i, mut found) = (list, 0, -1);
    while !cur.is_null() {
        if unsafe { (*cur).data } == child {
            found = i;
            break;
        }
        i += 1;
        cur = unsafe { (*cur).next };
    }
    if !list.is_null() {
        unsafe { tabit_vte::gtk::g_list_free(list) };
    }
    found
}

impl TabitApp {
    /// Status changes from the AI monitor: arm cards, follow shown ones,
    /// and set the `↻` tooltip (Python `_set_agent_status`).
    pub(crate) fn toasts_status_changes(&mut self, changes: Vec<(String, String, String)>) {
        if changes.is_empty() {
            return;
        }
        for (id, prev, st) in changes {
            let pending = self.chrome.notes.armed.contains_key(&id);
            if should_arm(&prev, &st, pending) {
                self.chrome.notes.armed.insert(id.clone(), (st.clone(), now() + DELAY_S));
            } else if notify_text(&st).is_none() {
                // back at work, or gone: what was queued is not true now
                self.chrome.notes.armed.remove(&id);
            }
            if self.chrome.notes.list.follow(&id, &st) {
                self.chrome.notes.dirty = true;
            }
            self.refresh_agent_tip(&id, &st);
        }
        self.chrome.notes.dirty = true;
    }

    /// The status glyph's tip, with the background work or the servers
    /// running now (Python `_set_agent_status`, which also redoes it when
    /// only that list changed).
    fn refresh_agent_tip(&self, id: &str, st: &str) {
        let Some(t) = self.tabs.iter().find(|t| t.id == id) else { return };
        let (dir, env) = (crate::ai_monitor::hooks_dir(), crate::ai_monitor::bg_env());
        // the worker's cached /proc scan: this runs every 3 s on the GTK thread
        let bg = match st {
            "background" => {
                let lines = crate::ai_monitor::bg_tip_cached(&dir, &t.hook_key(), &env).0;
                if lines.is_empty() { t.ai_tracker.screen_bg.clone() } else { lines }
            }
            "idle" => server_lines(&crate::ai_monitor::bg_tip_cached(&dir, &t.hook_key(), &env).1),
            _ => Vec::new(),
        };
        crate::groups_ui::set_agent_tip(t.status_lbl, &agent_tip(st, &bg));
    }

    /// A tab is closing: its card, its queued card and its desktop popup
    /// go now (Python `_close_session`: `_clear_toasts_for` + close).
    pub(crate) fn toasts_tab_closed(&mut self, id: &str) {
        self.chrome.notes.armed.remove(id);
        if let Some(n) = self.chrome.notes.desktop.remove(id) {
            n.close();
        }
        if self.chrome.notes.list.clear_for(id) {
            self.render_toasts();
        }
    }

    /// Python `_toast_room`: pixels the stack may use, the AI status row
    /// and margins taken off.
    fn toasts_room(&self) -> c_int {
        unsafe { (tabit_vte::gtk::gtk_widget_get_allocated_height(self.win) - self.toasts_floor() - 20).max(0) }
    }

    /// What the stack stays above: the AI status row and the "+" grid (a
    /// click on Settings must not land on a card).
    fn toasts_floor(&self) -> c_int {
        use tabit_vte::gtk::gtk_widget_get_allocated_height as height;
        unsafe {
            let bar = gtk_widget_get_parent(self.chrome.notes.bar as *mut c_void);
            let adder = self.chrome.adder as *mut c_void;
            (if bar.is_null() { 0 } else { height(bar) }) + if adder.is_null() { 0 } else { height(adder) + 4 }
        }
    }

    /// Python `_toast_hovered`: asked of the pointer rather than tracked
    /// with enter and leave, since a redraw destroys the cards.
    fn toasts_hovered(&self) -> bool {
        let stack = self.chrome.notes.stack as *mut c_void;
        if stack.is_null() || unsafe { gtk_widget_get_mapped(stack) } == 0 {
            return false;
        }
        unsafe {
            let d = gdk_display_get_default();
            let seat = if d.is_null() { std::ptr::null_mut() } else { gdk_display_get_default_seat(d) };
            let dev = if seat.is_null() { std::ptr::null_mut() } else { gdk_seat_get_pointer(seat) };
            let gw = tabit_vte::gtk::gtk_widget_get_window(self.win);
            if dev.is_null() || gw.is_null() {
                return false;
            }
            let (mut px, mut py, mut mask, mut ax, mut ay) = (0, 0, 0u32, 0, 0);
            gdk_window_get_device_position(gw, dev, &mut px, &mut py, &mut mask);
            if gtk_widget_translate_coordinates(stack, self.win, 0, 0, &mut ax, &mut ay) == 0 {
                return false;
            }
            let mut a = Alloc::default();
            gtk_widget_get_allocation(stack, &mut a);
            inside(px, py, ax, ay, a.w, a.h)
        }
    }

    /// The desktop popup, with "Switch to it" on the popup and as a
    /// button; the tab's previous one goes first (Python
    /// `_agent_notify_fire`).
    fn desktop_notify(&mut self, id: &str, st: &str, urgency: c_int) {
        let Some(body) = notify_text(st) else { return };
        let title = self.tab_title_of(id);
        let id_c = id.to_string();
        let note = tabit_vte::optional::DesktopNote::new(&title, body, urgency, tr("Switch to it"), move || {
            let id = id_c.clone();
            // libnotify may call from its own context: go through the main loop
            idle_add(move || notify_switch_to(&id));
        });
        if let Some(old) = self.chrome.notes.desktop.remove(id) {
            old.close();
        }
        if let Some(n) = note {
            n.show();
            self.chrome.notes.desktop.insert(id.to_string(), n);
        }
    }

    /// The tab is in view now: its card and its blue dot go.
    pub(crate) fn toasts_tab_shown(&mut self, id: &str) {
        if self.chrome.notes.list.clear_for(id) {
            self.chrome.notes.dirty = true;
        }
        self.chrome.notes.armed.remove(id);
    }

    fn tab_visible(&self, id: &str) -> bool {
        self.active_tab.as_deref() == Some(id) && unsafe { gtk_window_is_active(self.win) } != 0
    }

    /// Once a second: fire armed cards, count down, redraw; the status
    /// tips every 3 s (Python's status poll), the clock every 30 s.
    pub(crate) fn toasts_tick(&mut self, ticks: u32) {
        let t = now();
        let notify_on = self.settings.get("ai_notify").and_then(|v| v.as_bool()).unwrap_or(true);
        let due: Vec<(String, String)> = self
            .chrome
            .notes
            .armed
            .iter()
            .filter(|(_, (_, at))| *at <= t)
            .map(|(id, (st, _))| (id.clone(), st.clone()))
            .collect();
        let level = crate::settings_extra::urgency_name(self.settings.get("ai_notify_urgency"));
        let active = unsafe { gtk_window_is_active(self.win) } != 0;
        for (id, st) in due {
            self.chrome.notes.armed.remove(&id);
            let still = self.tabs.iter().any(|x| x.id == id && x.last_status == st);
            // nothing pops for the tab you are looking at
            if let Some(sticky) = card_for(level, active).filter(|_| notify_on && still && !self.tab_visible(&id)) {
                self.chrome.notes.list.show(&id, &st, sticky);
                self.chrome.notes.dirty = true;
            }
            if desktop_due(notify_on, still, active) {
                self.desktop_notify(&id, &st, desktop_urgency(level));
            }
        }
        // a card that runs out unseen, or under the pointer, was never read
        let expanded = self.chrome.notes.list.expanded;
        if counts_down(active, !expanded && self.toasts_hovered(), expanded) && self.chrome.notes.list.tick() {
            self.chrome.notes.dirty = true;
        }
        if ticks.is_multiple_of(3) {
            let idle: Vec<(String, String)> = self
                .tabs
                .iter()
                .filter(|x| x.saved.is_ai() && matches!(x.last_status.as_str(), "idle" | "background"))
                .map(|x| (x.id.clone(), x.last_status.clone()))
                .collect();
            for (id, st) in idle {
                self.refresh_agent_tip(&id, &st);
            }
        }
        if ticks.is_multiple_of(30) && self.chrome.notes.clock != 0 {
            unsafe { gtk_label_set_text(self.chrome.notes.clock as *mut c_void, cstr(&local_hhmm()).as_ptr()) };
        }
        self.refresh_counts();
        if std::mem::take(&mut self.chrome.notes.dirty) {
            self.render_toasts();
        }
    }

    fn tab_title_of(&self, id: &str) -> String {
        let names = serde_json::Value::Object(self.group_names.clone());
        self.tabs
            .iter()
            .find(|t| t.id == id)
            .map(|t| {
                let g = t
                    .saved
                    .color
                    .as_deref()
                    .map(|c| crate::theme::group_shown(c, Some(&names)).to_uppercase())
                    .unwrap_or_default();
                crate::serial::tab_title(&g, &t.saved.label)
            })
            .unwrap_or_default()
    }

    /// Python `_render_toasts`: the cards shown, then the control row.
    pub(crate) fn render_toasts(&mut self) {
        let stack = self.chrome.notes.stack as *mut c_void;
        if stack.is_null() {
            return;
        }
        // tabs closed since: their cards go
        let ids: std::collections::HashSet<String> = self.tabs.iter().map(|t| t.id.clone()).collect();
        self.chrome.notes.list.notes.retain(|n| ids.contains(&n.id));
        let cards = self.chrome.notes.cards as *mut c_void;
        container_clear(cards);
        if self.chrome.notes.list.notes.is_empty() {
            self.chrome.notes.list.expanded = false;
            unsafe {
                gtk_widget_set_no_show_all(stack, 1);
                gtk_widget_set_visible(stack, 0);
            }
            return;
        }
        // Python `_place_toast_box`: at the foot of the tab list, just
        // above the AI status row
        unsafe {
            crate::chrome::ffi::gtk_widget_set_margin_bottom(stack, 10 + self.toasts_floor());
            tabit_vte::gtk::gtk_widget_set_halign(stack, if self.chrome.layout == "right" { 2 } else { 1 });
            gtk_widget_set_no_show_all(stack, 0);
        }
        if self.chrome.notes.list.notes.len() <= SHOWN {
            // they all have cards, so there is no list to be open
            self.chrome.notes.list.expanded = false;
        }
        let room = self.toasts_room();
        self.chrome.notes.room_seen = room;
        let shown: Vec<Note> = self.chrome.notes.list.shown().to_vec();
        // Python `_render_toasts`: the opened list scrolls once it outgrows
        // its ceiling, and only then (a scroller asked to hold a shorter
        // list keeps the box open at the ceiling anyway)
        let inner = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, GAP) };
        if list_scrolls(self.chrome.notes.list.expanded, shown.len(), room) {
            unsafe {
                let sw = tabit_vte::gtk::gtk_scrolled_window_new(std::ptr::null_mut(), std::ptr::null_mut());
                tabit_vte::gtk::gtk_scrolled_window_set_policy(sw, 2, 1); // NEVER, AUTOMATIC
                tabit_vte::gtk::gtk_widget_set_size_request(sw, -1, expanded_height(room));
                tabit_vte::gtk::gtk_container_add(sw, inner);
                gtk_box_pack_start(cards, sw, 0, 0, 0);
            }
        } else {
            unsafe { gtk_box_pack_start(cards, inner, 0, 0, 0) };
        }
        for n in &shown {
            let (card, open, close) = self.toast_card(n);
            unsafe { gtk_box_pack_start(inner, card, 0, 0, 0) };
            let id_o = n.id.clone();
            connect_void(open, "clicked", move || {
                if let Some(app) = crate::chrome::app_rc() {
                    if let Ok(mut m) = app.try_borrow_mut() {
                        m.jump_to_tab(&id_o);
                    }
                }
            });
            let id_c = n.id.clone();
            connect_void(close, "clicked", move || {
                if let Some(app) = crate::chrome::app_rc() {
                    if let Ok(mut m) = app.try_borrow_mut() {
                        m.chrome.notes.list.clear_for(&id_c);
                        m.render_toasts();
                    }
                }
            });
        }
        let l = &self.chrome.notes.list;
        let hidden = l.notes.len() - l.shown().len();
        let blocked = l.notes[..hidden].iter().filter(|n| n.status == "blocked").count();
        let more = more_label(hidden, blocked, l.expanded);
        let (show_more, show_clear) = (!more.is_empty(), l.notes.len() > 1);
        let (more_btn, clear_btn) = (self.chrome.notes.more as *mut c_void, self.chrome.notes.clear as *mut c_void);
        unsafe {
            if show_more {
                tabit_vte::gtk::gtk_button_set_label(more_btn, cstr(&more).as_ptr());
            }
            gtk_widget_set_visible(more_btn, show_more as c_int);
            gtk_widget_set_visible(clear_btn, show_clear as c_int);
            gtk_widget_set_visible(gtk_widget_get_parent(more_btn), (show_more || show_clear) as c_int);
        }
        unsafe { gtk_widget_show_all(stack) };
    }

    /// Python `_toast_card`: shaped like the tab row it is about -- the
    /// group bar, the status glyph, group over tab name, the state and
    /// the time, and a close icon. Returns (card, open button, close).
    fn toast_card(&self, n: &Note) -> (*mut c_void, *mut c_void, *mut c_void) {
        use crate::chrome::ffi;
        let t = self.tabs.iter().find(|t| t.id == n.id);
        let names = serde_json::Value::Object(self.group_names.clone());
        let color = t.and_then(|t| t.saved.color.clone());
        let group = color.as_deref().map(|c| crate::theme::group_shown(c, Some(&names)).to_uppercase()).unwrap_or_default();
        let title = t.map(|t| t.saved.label.clone()).filter(|l| !l.is_empty()).unwrap_or_else(|| tr("AI session").into());
        let css = if n.status == "background" { "subagents" } else { n.status.as_str() };
        unsafe {
            let card = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 4);
            add_class(card, "ai-toast");
            add_class(card, &format!("ai-toast-{}", n.status));
            let open = ffi::gtk_button_new();
            ffi::gtk_button_set_relief(open, ffi::GTK_RELIEF_NONE);
            add_class(open, "ai-toast-open");
            gtk_widget_set_can_focus(open, 0);
            gtk_widget_set_tooltip_text(open, cstr(notify_text(&n.status).unwrap_or("")).as_ptr());
            gtk_box_pack_start(card, open, 1, 1, 0);
            let body = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 8);
            tabit_vte::gtk::gtk_container_add(open, body);
            let bar = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 0);
            tabit_vte::gtk::gtk_widget_set_size_request(bar, 4, -1);
            add_class(bar, "group-bar");
            if let Some(c) = &color {
                add_class(bar, &format!("grp-{c}"));
            }
            gtk_box_pack_start(body, bar, 0, 0, 0);
            let glyph = gtk_label_new(cstr(crate::groups_ui::status_glyph(&n.status).unwrap_or("\u{b7}")).as_ptr());
            add_class(glyph, "agent-status-glyph");
            add_class(glyph, css);
            tabit_vte::gtk::gtk_widget_set_size_request(glyph, 16, -1);
            gtk_label_set_xalign(glyph, 0.5);
            gtk_box_pack_start(body, glyph, 0, 0, 0);
            let text = gtk_box_new(GTK_ORIENTATION_VERTICAL, 0);
            gtk_box_pack_start(body, text, 1, 1, 0);
            let head = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 8);
            gtk_box_pack_start(text, head, 0, 0, 0);
            if !group.is_empty() {
                let g = gtk_label_new(cstr(&group).as_ptr());
                gtk_label_set_xalign(g, 0.0);
                add_class(g, "ai-toast-group");
                gtk_box_pack_start(head, g, 0, 0, 0);
            }
            let state = gtk_label_new(cstr(slot_tip(&n.status)).as_ptr());
            gtk_label_set_xalign(state, 1.0);
            add_class(state, "ai-toast-state");
            gtk_box_pack_start(head, state, 1, 1, 0);
            let line = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 8);
            let tl = gtk_label_new(cstr(&title).as_ptr());
            gtk_label_set_xalign(tl, 0.0);
            add_class(tl, "ai-toast-title");
            gtk_label_set_ellipsize(tl, 3);
            gtk_label_set_max_width_chars(tl, 30);
            gtk_box_pack_start(line, tl, 1, 1, 0);
            let when = gtk_label_new(cstr(&n.at).as_ptr());
            gtk_label_set_xalign(when, 1.0);
            add_class(when, "ai-toast-time");
            gtk_box_pack_start(line, when, 0, 0, 0);
            gtk_box_pack_start(text, line, 0, 0, 0);
            let shut = ffi::gtk_button_new_from_icon_name(c"window-close-symbolic".as_ptr(), ffi::GTK_ICON_SIZE_MENU);
            ffi::gtk_button_set_relief(shut, ffi::GTK_RELIEF_NONE);
            tabit_vte::gtk::gtk_widget_set_valign(shut, 3); // GTK_ALIGN_CENTER
            add_class(shut, "ai-toast-close");
            gtk_widget_set_can_focus(shut, 0);
            gtk_widget_set_tooltip_text(shut, cstr(tr("Dismiss")).as_ptr());
            gtk_box_pack_start(card, shut, 0, 0, 0);
            (card, open, shut)
        }
    }

    /// Select a tab and show it (a card or a count was clicked).
    pub(crate) fn jump_to_tab(&mut self, id: &str) {
        let Some(t) = self.tabs.iter().find(|t| t.id == id) else {
            return;
        };
        let (row, color) = (t.row, t.saved.color.clone());
        if let Some(c) = color.filter(|c| self.collapsed_groups.contains(c)) {
            self.toggle_group_collapse(&c); // unfold so the row can be selected
        }
        unsafe { gtk_list_box_select_row(self.listbox, row) };
        // selected already (a tab behind the window), no row-selected comes
        crate::chrome::scroll_to_row_soon(self.listbox, row);
        // row-selected cannot borrow the app now: show the tab here
        self.chrome_tab_shown(id);
        self.mount_tab(id);
        self.render_toasts();
    }

    /// Python `_refresh_ai_summaries`: the count row and the two peeks.
    fn refresh_counts(&mut self) {
        let bar = self.chrome.notes.bar as *mut c_void;
        if bar.is_null() {
            return;
        }
        let adj = unsafe { gtk_scrolled_window_get_vadjustment(self.chrome.notes.scroll as *mut c_void) };
        let (top, page) = if adj.is_null() {
            (0.0, 0.0)
        } else {
            unsafe { (gtk_adjustment_get_value(adj), gtk_adjustment_get_page_size(adj)) }
        };
        let mut all: HashMap<&str, Vec<String>> = HashMap::new();
        let mut above: HashMap<&str, Vec<String>> = HashMap::new();
        let mut below: HashMap<&str, Vec<String>> = HashMap::new();
        // Python `_ai_viewport_band`: a row not shown is in neither peek
        let band_of = |row: *mut c_void| -> i8 {
            if row.is_null() || unsafe { gtk_widget_get_mapped(row) } == 0 || unsafe { gtk_widget_is_visible(row) } == 0 {
                return 0;
            }
            let mut a = Alloc::default();
            unsafe { gtk_widget_get_allocation(row, &mut a) };
            band(a.y, a.h, top, page)
        };
        let mut header_band: HashMap<String, i8> = HashMap::new();
        for t in self.tabs.iter().filter(|t| t.saved.is_ai()) {
            let Some(st) = ORDER.iter().find(|s| **s == t.last_status) else { continue };
            all.entry(st).or_default().push(t.id.clone());
            // a folded group's tabs go where its header is (Python: "collapsed
            // header scrolled away -> roll group into that edge peek")
            let b = match t.saved.color.as_deref().filter(|c| self.collapsed_groups.contains(*c)) {
                Some(c) => *header_band
                    .entry(c.to_string())
                    .or_insert_with(|| crate::groups_ui::header_row_of(c).map(band_of).unwrap_or(0)),
                None => band_of(t.row),
            };
            match b {
                -1 => above.entry(st).or_default().push(t.id.clone()),
                1 => below.entry(st).or_default().push(t.id.clone()),
                _ => {}
            }
        }
        let sig = format!(
            "{:?}|{:?}|{:?}",
            ORDER.iter().map(|s| all.get(s).cloned().unwrap_or_default()).collect::<Vec<_>>(),
            ORDER.iter().map(|s| above.get(s).cloned().unwrap_or_default()).collect::<Vec<_>>(),
            ORDER.iter().map(|s| below.get(s).cloned().unwrap_or_default()).collect::<Vec<_>>(),
        );
        if sig == self.chrome.notes.last_counts {
            return;
        }
        self.chrome.notes.last_counts = sig;
        // Python `_refresh_ai_summaries`: the peeks (arrow + slots) and
        // the status row, one slot per status that has tabs
        for (w, arrow, ids_of) in [
            (self.chrome.notes.peek_top, "\u{25b2}", &above),
            (self.chrome.notes.peek_bottom, "\u{25bc}", &below),
            (self.chrome.notes.bar, "", &all),
        ] {
            let bx = w as *mut c_void;
            container_clear(bx);
            if !arrow.is_empty() {
                let a = unsafe { gtk_label_new(cstr(arrow).as_ptr()) };
                add_class(a, "ai-peek-arrow");
                unsafe { gtk_box_pack_start(bx, a, 0, 0, 0) };
            }
            let mut any = false;
            for st in ORDER {
                let Some(ids) = ids_of.get(st).filter(|v| !v.is_empty()) else { continue };
                any = true;
                let names: Vec<String> = ids.iter().take(12).map(|id| self.tab_title_of(id)).collect();
                let more = if ids.len() > 12 { format!(" {}", trf(format!("(+{} more)", ids.len() - 12))) } else { String::new() };
                let tip = trf(format!("{} ({}): {}{more}\nClick to jump (repeat to cycle)", slot_tip(st), ids.len(), names.join(", ")));
                let hit = slot_widget(st, ids.len(), &tip);
                unsafe { gtk_box_pack_start(bx, hit, 0, 0, 0) };
                let ids_c = ids.clone();
                let key = format!("{arrow}{st}");
                tabit_vte::events::connect_event(hit, "button-press-event", move |_ev| {
                    if let Some(app) = crate::chrome::app_rc() {
                        if let Ok(mut m) = app.try_borrow_mut() {
                            let k = m.chrome.notes.cycle.entry(key.clone()).or_insert(0);
                            let id = ids_c[*k % ids_c.len()].clone();
                            *k = (*k + 1) % ids_c.len();
                            m.jump_to_tab(&id);
                        }
                    }
                    true
                });
            }
            unsafe {
                gtk_widget_set_no_show_all(bx, (!any) as c_int);
                gtk_widget_set_visible(bx, any as c_int);
                if any {
                    gtk_widget_show_all(bx);
                }
            }
        }
    }
}

/// Python `_raise_time`: the X server's own clock, which a window manager
/// accepts as a timestamp; 0 ("none") would be refused by focus-stealing
/// prevention, and GNOME would put up "tabit is ready" instead.
#[cfg(not(target_os = "macos"))]
fn raise_time(win: *mut c_void) -> u32 {
    unsafe {
        let gw = tabit_vte::gtk::gtk_widget_get_window(win);
        if !gw.is_null() && g_type_check_instance_is_a(gw, gdk_x11_window_get_type()) != 0 {
            return gdk_x11_get_server_time(gw);
        }
    }
    0
}

/// A Mac asks for no timestamp.
#[cfg(target_os = "macos")]
fn raise_time(_win: *mut c_void) -> u32 {
    0
}

/// Python `_notify_switch_to`: bring tabit forward on that tab, from a
/// desktop popup.
fn notify_switch_to(id: &str) {
    let Some(app) = crate::chrome::app_rc() else { return };
    let Ok(mut m) = app.try_borrow_mut() else { return };
    if !m.tabs.iter().any(|t| t.id == id) {
        return;
    }
    unsafe { gtk_window_present_with_time(m.win, raise_time(m.win)) };
    m.jump_to_tab(id);
}

/// Python `_ai_agg_slot_widgets` + `_ai_agg_set_slot`: play/pause as a
/// 14 px image, the others as a bold glyph, then the bold count.
pub(crate) fn slot_widget(st: &str, n: usize, tip: &str) -> *mut c_void {
    use crate::chrome::ffi;
    let css = if st == "background" { "subagents" } else { st };
    unsafe {
        let hit = tabit_vte::gtk::gtk_event_box_new();
        ffi::gtk_event_box_set_visible_window(hit, 0);
        let inner = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 0);
        tabit_vte::gtk::gtk_container_add(hit, inner);
        if matches!(st, "working" | "idle") {
            let name = if st == "working" { c"media-playback-start-symbolic" } else { c"media-playback-pause-symbolic" };
            let img = tabit_vte::gtk::gtk_image_new_from_icon_name(name.as_ptr(), ffi::GTK_ICON_SIZE_MENU);
            ffi::gtk_image_set_pixel_size(img, 14);
            add_class(img, "agent-status");
            add_class(img, css);
            gtk_box_pack_start(inner, img, 0, 0, 0);
        } else {
            let g = gtk_label_new(std::ptr::null());
            ffi::gtk_label_set_markup(g, cstr(&format!("<span font_weight=\"ultrabold\">{}</span>", slot_glyph(st))).as_ptr());
            for c in ["agent-status-glyph", "ai-peek-slot", css] {
                add_class(g, c);
            }
            gtk_box_pack_start(inner, g, 0, 0, 0);
        }
        let count = gtk_label_new(std::ptr::null());
        ffi::gtk_label_set_markup(count, cstr(&format!("<span font_weight=\"ultrabold\">{n}</span>")).as_ptr());
        gtk_label_set_xalign(count, 0.0);
        for c in ["agent-status-glyph", "ai-peek-slot", css] {
            add_class(count, c);
        }
        gtk_box_pack_start(inner, count, 0, 0, 0);
        gtk_widget_set_tooltip_text(hit, cstr(tip).as_ptr());
        hit
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_popup_waits_and_stays_quiet_in_front() {
        // armed 5 s ago and still true, tabit behind: it pops
        assert!(desktop_due(true, true, false));
        // the status moved on meanwhile, notifications off, or tabit in front
        assert!(!desktop_due(true, false, false));
        assert!(!desktop_due(false, true, false));
        assert!(!desktop_due(true, true, true));
        assert_eq!((desktop_urgency("low"), desktop_urgency("normal"), desktop_urgency("critical")), (0, 1, 2));
    }

    #[test]
    fn urgency_decides_the_card() {
        // low: the sidebar is enough
        assert_eq!(card_for("low", true), None);
        assert_eq!(card_for("low", false), None);
        // critical always waits; normal waits only while tabit is behind
        assert_eq!(card_for("critical", true), Some(true));
        assert_eq!(card_for("normal", true), Some(false));
        assert_eq!(card_for("normal", false), Some(true));
        // the clock stops behind, under the pointer, and with the list open
        assert!(counts_down(true, false, false));
        assert!(!counts_down(false, false, false));
        assert!(!counts_down(true, true, false));
        assert!(!counts_down(true, false, true));
        assert!(inside(10, 10, 0, 0, 20, 20));
        assert!(!inside(20, 10, 0, 0, 20, 20));
    }

    #[test]
    fn opened_list_scrolls_only_past_its_room() {
        assert_eq!((list_height(0), list_height(1), list_height(3)), (0, 44, 140));
        // capped at 334 less the control row, floored at one card
        assert_eq!(expanded_height(1000), 334 - 17 - 4);
        assert_eq!(expanded_height(200), 200 - 17 - 4);
        assert_eq!(expanded_height(30), 44);
        assert!(!list_scrolls(false, 20, 200), "folded never scrolls");
        assert!(!list_scrolls(true, 4, 1000));
        assert!(list_scrolls(true, 7, 1000));
        assert!(list_scrolls(true, 4, 200));
    }

    #[test]
    fn idle_tip_lists_servers() {
        let items = vec![
            serde_json::json!({"label": "npm run dev", "server": true, "ports": [3000, 3001]}),
            serde_json::json!({"label": "sleep 99", "server": false, "ports": []}),
        ];
        let servers = server_lines(&items);
        assert_eq!(servers, ["server :3000, :3001: npm run dev"]);
        assert_eq!(agent_tip("idle", &servers), "\u{23f8} Idle \u{2014} waiting for prompt\n\u{2022} server :3000, :3001: npm run dev");
        assert_eq!(agent_tip("idle", &[]), "\u{23f8} Idle \u{2014} waiting for prompt");
        assert_eq!(agent_tip("background", &["build".into()]), "\u{21bb} Replied \u{2014} background work still running\n\u{2022} build");
        assert_eq!(agent_tip("working", &servers), "\u{25b6} Working");
    }

    #[test]
    fn rows_fall_above_or_below_the_view() {
        // view 100..300
        assert_eq!(band(40, 30, 100.0, 200.0), -1);
        assert_eq!(band(150, 30, 100.0, 200.0), 0);
        assert_eq!(band(320, 30, 100.0, 200.0), 1);
        // not laid out yet, or no view
        assert_eq!(band(320, 1, 100.0, 200.0), 0);
        assert_eq!(band(320, 30, 100.0, 0.0), 0);
    }

    #[test]
    fn arming_follows_python() {
        assert!(should_arm("working", "ready", false));
        assert!(should_arm("working", "blocked", false));
        assert!(should_arm("working", "background", false));
        assert!(!should_arm("working", "idle", false));
        assert!(!should_arm("ready", "ready", false));
        assert!(!should_arm("ready", "blocked", false));
        assert!(should_arm("ready", "blocked", true), "a change inside the delay still counts");
    }

    #[test]
    fn more_label_reads_like_python() {
        assert_eq!(more_label(0, 0, false), "");
        assert_eq!(more_label(2, 1, false), "2 more \u{b7} 1 need input \u{25b4}");
        assert_eq!(more_label(2, 0, false), "2 more \u{25b4}");
        assert_eq!(more_label(2, 0, true), "Collapse \u{25be}");
    }

    #[test]
    fn note_list_keeps_one_card_per_tab_and_counts_down() {
        let mut l = NoteList::default();
        l.show("a", "ready", true);
        l.show("b", "blocked", false);
        l.show("a", "blocked", true);
        assert_eq!(l.notes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(), ["b", "a"]);
        for _ in 0..SECONDS - 1 {
            assert!(!l.tick());
        }
        assert!(l.tick());
        assert_eq!(l.notes.len(), 1, "the sticky one waits");
        assert!(l.follow("a", "ready"));
        assert_eq!(l.notes[0].status, "ready");
        assert!(l.follow("a", "working"));
        assert!(l.notes.is_empty());
    }

    #[test]
    fn only_three_cards_count_down_unless_opened() {
        let mut l = NoteList::default();
        for id in ["a", "b", "c", "d"] {
            l.show(id, "ready", false);
        }
        assert_eq!(l.shown().len(), 3);
        for _ in 0..SECONDS {
            l.tick();
        }
        assert_eq!(l.notes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(), ["a"]);
        l.expanded = true;
        assert_eq!(l.shown().len(), 1);
        assert!(l.clear_for("a"));
        assert!(!l.clear_for("a"));
    }
}
