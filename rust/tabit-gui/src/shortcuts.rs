//! Custom keyboard shortcuts (`~/.config/tabit/keys.json`) + modal editor dialog.

use libc::c_void;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};
use crate::session::{load_commands, QuickCmd};
use tabit_core::config::{config_dir, write_json_atomic};
use tabit_core::lang::{tr, trf};
use tabit_vte::events::connect_void;
use tabit_vte::gtk::{
    add_class, cstr, gtk_button_new_with_label, gtk_container_add, gtk_dialog_add_button, gtk_dialog_get_content_area,
    gtk_dialog_new, gtk_dialog_run, gtk_widget_destroy, gtk_widget_show_all, gtk_window_set_modal,
    gtk_window_set_position, gtk_window_set_title, gtk_window_set_transient_for, ptr_to_string, GDK_CONTROL_MASK,
    GDK_MOD1_MASK, GDK_SHIFT_MASK, GTK_RESPONSE_CANCEL, GTK_RESPONSE_OK, GTK_WIN_POS_CENTER_ON_PARENT,
};

pub const DEFAULT_KEY_ACTIONS: &[(&str, &str, &str)] = &[
    ("new_shell", "New terminal", "<Primary><Shift>t"),
    ("new_serial", "New serial", "<Primary><Shift>s"),
    ("new_ai", "New AI tab", "<Primary><Shift>a"),
    ("new_note", "New note", "<Primary><Shift>n"),
    ("new_connect", "New connect", "<Primary><Shift>e"),
    ("new_command", "New command", "<Primary><Shift>d"),
    ("new_tmux", "New tmux", "<Primary><Shift>m"),
    ("close_session", "Close tab", "<Primary><Shift>w"),
    // Rust only (as the two below): the tab with its command and place
    ("reopen_tab", "Reopen closed tab", "<Primary><Shift>o"),
    // was F2, which programs in a terminal use (BIOS setup over a serial
    // line, mc, htop): F2 still renames when the tab list has the focus
    ("rename_session", "Rename tab", "<Primary><Shift>r"),
    ("prev_session", "Previous tab", "<Primary>Page_Up"),
    ("next_session", "Next tab", "<Primary>Page_Down"),
    ("move_tab_up", "Move tab up", "<Primary><Shift>Page_Up"),
    ("move_tab_down", "Move tab down", "<Primary><Shift>Page_Down"),
    ("move_group_up", "Move group up", "<Primary><Shift><Alt>Page_Up"),
    ("move_group_down", "Move group down", "<Primary><Shift><Alt>Page_Down"),
    ("toggle_group_collapse", "Toggle group collapse", "<Primary><Alt>g"),
    // was Ctrl+G, which nano, less, Claude and others use in a terminal: a
    // slip moved the tab
    ("group_session", "Group tab", "<Primary><Shift><Alt>g"),
    ("ungroup_session", "Ungroup tab", "<Primary><Shift>g"),
    // Python's name; with no split view it only goes back to the last tab
    ("focus_other_pane", "Last tab (back and forth)", "<Primary>Tab"),
    // Rust only (Python ignores the key): Ctrl+F stays Find in a note and
    // the shell's forward-char in a terminal
    ("focus_filter", "Filter tabs", "<Primary><Alt>f"),
    ("next_waiting", "Tab that needs you", "<Primary><Shift>j"),
    ("open_settings", "Settings", "<Primary>comma"),
    ("save_note", "Save note", "<Primary>s"),
    ("note_b64_enc", "Note: Base64 encode", "<Primary><Alt>b"),
    ("note_b64_dec", "Note: Base64 decode", "<Primary><Shift><Alt>b"),
    ("note_json_fmt", "Note: JSON format", "<Primary><Alt>j"),
    ("note_preview", "Note: Markdown preview", "<Primary><Alt>m"),
    ("note_yaml_browser", "Note: YAML browser", "<Primary><Alt>y"),
    ("term_find", "Terminal: Find text", "<Primary><Shift>f"),
    ("note_find", "Note: Find text", "<Primary>f"),
    ("note_find_next", "Note: Find next", "F3"),
    ("note_find_prev", "Note: Find previous", "<Shift>F3"),
    ("copy", "Copy", "<Primary><Shift>c"),
    ("paste", "Paste", "<Primary><Shift>v"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Accel {
    pub keyval: u32,
    pub mods: u32,
}

/// The two keys that moved in v3.1.1.1: a keys.json without this mark was saved
/// by an older tabit, which wrote every key, so the old default in it is
/// not a choice. A tabit that wrote the mark means what it says.
const MOVED: &[(&str, &str)] = &[("rename_session", "F2"), ("group_session", "<Primary>g")];
const MARK: &str = "_keys";
const MARK_NOW: &str = "2";

/// Whether a combo may be a shortcut: a plain letter would take it from
/// everything you type. Ctrl, Alt or Super, a function key, or Shift with a
/// key like Insert or Page Up.
pub fn usable(a: Accel) -> bool {
    a.mods & (GDK_CONTROL_MASK | GDK_MOD1_MASK | SUPER_MASK) != 0
        || (0xffbe..=0xffe0).contains(&a.keyval) // F1..F35
        || (a.mods & GDK_SHIFT_MASK != 0 && (0xff50..=0xff6b).contains(&a.keyval)) // Home..Insert
}

/// Normalize GTK event `(keyval, state)` so `<Primary><Shift>c` matches both `'C'` and `'c'`.
pub fn normalize_event_key(keyval: u32, state: u32) -> (u32, u32) {
    let mods = event_mods(state);
    let kv = match keyval {
        0x41..=0x5a => keyval + 0x20, // ASCII 'A'..'Z' -> lowercase 'a'..'z'
        0xfe20 => 0xff09,             // ISO_Left_Tab -> Tab
        other => other,
    };
    (kv, mods)
}

/// GDK's Super bit; on X11 the Super key arrives as Mod4.
const SUPER_MASK: u32 = 1 << 26;
const MOD4_MASK: u32 = 1 << 6;

/// The Mac's Command key: GDK's Mod2 (NumLock elsewhere) and Meta.
const COMMAND: u32 = 1 << 4 | 1 << 28;

/// GTK's label for a key, in the Mac's way there: Command, as it does what
/// Ctrl does.
pub fn key_label(keyval: u32, mods: u32) -> String {
    let s = unsafe {
        let p = gtk_accelerator_get_label(keyval, mods);
        let s = ptr_to_string(p);
        g_free(p as *mut c_void);
        s
    };
    if cfg!(target_os = "macos") && mods & GDK_CONTROL_MASK != 0 {
        return s.replacen(['\u{2303}', '^'], "\u{2318}", 1);
    }
    s
}

/// The modifiers a shortcut can use from an event's state: Ctrl, Shift,
/// Alt and Super (Python's capture keeps Super too).
fn event_mods(state: u32) -> u32 {
    let mut mods = state & (GDK_CONTROL_MASK | GDK_SHIFT_MASK | GDK_MOD1_MASK);
    if state & (SUPER_MASK | MOD4_MASK) != 0 {
        mods |= SUPER_MASK;
    }
    if cfg!(target_os = "macos") && state & COMMAND != 0 {
        mods |= GDK_CONTROL_MASK;
    }
    mods
}

/// On a Mac the Command key does what Ctrl, and Ctrl with Shift, do here:
/// Cmd+T, Cmd+C. The two states to try in turn; None: it is not held.
#[cfg(any(target_os = "macos", test))]
pub fn command_as_ctrl(state: u32) -> Option<[u32; 2]> {
    let ctrl = state & !COMMAND | GDK_CONTROL_MASK;
    (state & COMMAND != 0).then_some([ctrl, ctrl | GDK_SHIFT_MASK])
}

/// Parse a GTK accelerator string like `"<Primary><Shift>t"` or `"<Primary>Page_Up"`.
pub fn parse_accel(raw: &str) -> Option<Accel> {
    let mut s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let mut mods = 0u32;
    loop {
        if let Some(rest) = s.strip_prefix("<Primary>").or_else(|| s.strip_prefix("<Control>")) {
            mods |= GDK_CONTROL_MASK;
            s = rest;
        } else if let Some(rest) = s.strip_prefix("<Shift>") {
            mods |= GDK_SHIFT_MASK;
            s = rest;
        } else if let Some(rest) = s.strip_prefix("<Alt>") {
            mods |= GDK_MOD1_MASK;
            s = rest;
        } else if let Some(rest) = s.strip_prefix("<Super>").or_else(|| s.strip_prefix("<Mod4>")) {
            mods |= SUPER_MASK;
            s = rest;
        } else {
            break;
        }
    }
    let keyval = match s {
        "Page_Up" => 0xff55,
        "Page_Down" => 0xff56,
        "Tab" => 0xff09,
        "ISO_Left_Tab" => 0xff09,
        "Return" => 0xff0d,
        "Escape" => 0xff1b,
        "F1" => 0xffbe,
        "F2" => 0xffbf,
        "F3" => 0xffc0,
        "F4" => 0xffc1,
        "F5" => 0xffc2,
        "plus" => 0x002b,
        "equal" => 0x003d,
        "minus" => 0x002d,
        other if other.chars().count() == 1 => {
            let c = other.chars().next().unwrap().to_ascii_lowercase();
            c as u32
        }
        // any other key a capture can give (F6, Left, comma, ...): GTK's
        // own parser, as Python uses
        other => key_from_name(other)?,
    };
    Some(Accel { keyval, mods })
}

/// GDK's keyval for a key name the table above does not know (0 = none).
fn key_from_name(name: &str) -> Option<u32> {
    extern "C" {
        fn gdk_keyval_from_name(name: *const libc::c_char) -> libc::c_uint;
    }
    let kv = unsafe { gdk_keyval_from_name(cstr(name).as_ptr()) };
    // GDK_KEY_VoidSymbol (0xffffff) is what an unknown name gives
    (kv != 0 && kv != 0x00ff_ffff).then(|| normalize_event_key(kv, 0).0)
}

#[derive(Debug, Clone)]
pub struct KeyMap {
    pub raw: HashMap<String, String>,
    pub parsed: HashMap<String, Accel>,
}

/// A default that came with an update never takes a key the user gave to
/// something else: that action keeps its old key if it had one, else none.
fn yield_to(raw: &mut HashMap<String, String>, chosen: &HashSet<String>) {
    let taken: Vec<Accel> = chosen.iter().filter_map(|a| parse_accel(raw.get(a)?)).collect();
    let free = |k: &str| !parse_accel(k).is_some_and(|a| taken.contains(&a));
    for (act, _, def) in DEFAULT_KEY_ACTIONS {
        if !chosen.contains(*act) && !free(def) {
            let before = MOVED.iter().find(|(a, k)| a == act && free(k)).map_or("", |(_, k)| k);
            raw.insert((*act).to_string(), before.to_string());
        }
    }
}

impl KeyMap {
    pub fn load(path: &Path) -> Self {
        let mut raw: HashMap<String, String> = DEFAULT_KEY_ACTIONS
            .iter()
            .map(|(a, _, d)| ((*a).to_string(), (*d).to_string()))
            .collect();
        if let Ok(content) = fs::read_to_string(path) {
            if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&content) {
                // keys this app does not know (Python's split view ones)
                // are kept, so a save writes them back for Python
                let old = !obj.contains_key(MARK);
                let mut chosen = HashSet::new();
                for (k, v) in obj {
                    if let Some(s) = v.as_str() {
                        if old && MOVED.contains(&(k.as_str(), s)) {
                            continue;
                        }
                        let ours = DEFAULT_KEY_ACTIONS.iter().any(|(a, _, _)| *a == k);
                        if ours && !s.is_empty() && !parse_accel(s).is_some_and(usable) {
                            continue; // cannot work: the default, and the window shows that
                        }
                        if ours {
                            chosen.insert(k.clone());
                        }
                        raw.insert(k, s.to_string());
                    }
                }
                yield_to(&mut raw, &chosen);
            }
        }
        Self::from_raw(raw)
    }

    pub fn from_raw(raw: HashMap<String, String>) -> Self {
        let mut parsed = HashMap::new();
        for (act, _, def) in DEFAULT_KEY_ACTIONS {
            let val = raw.get(*act).map(String::as_str).unwrap_or(*def);
            if val.is_empty() {
                continue; // turned off
            }
            if let Some(ac) = parse_accel(val).filter(|a| usable(*a)).or_else(|| parse_accel(def)) {
                parsed.insert((*act).to_string(), ac);
            }
        }
        Self { raw, parsed }
    }

    pub fn save(&self, path: &Path) {
        let mut map = Map::new();
        for (act, _, _) in DEFAULT_KEY_ACTIONS {
            if let Some(v) = self.raw.get(*act) {
                map.insert((*act).to_string(), Value::String(v.clone()));
            }
        }
        map.insert(MARK.into(), Value::String(MARK_NOW.into()));
        // then the ones only Python knows, unchanged
        let mut extra: Vec<_> = self.raw.iter().filter(|(k, _)| !map.contains_key(*k)).collect();
        extra.sort();
        for (k, v) in extra {
            map.insert(k.clone(), Value::String(v.clone()));
        }
        let _ = write_json_atomic(path, &Value::Object(map), Some(0o600));
    }

    pub fn match_action(&self, keyval: u32, state: u32) -> Option<&str> {
        let (kv, mods) = normalize_event_key(keyval, state);
        for (act, _, _) in DEFAULT_KEY_ACTIONS {
            if let Some(ac) = self.parsed.get(*act) {
                if ac.keyval == kv && ac.mods == mods {
                    return Some(*act);
                }
            }
        }
        None
    }
}

/// Text size, always there (`handle_non_dialog_key`): Ctrl, whatever is
/// held with it, and plus, equal, minus or 0.
fn is_text_size(a: Accel) -> bool {
    a.mods & GDK_CONTROL_MASK != 0 && matches!(a.keyval, 0x2b | 0x3d | 0x2d | 0x30)
}

/// A key of the terminal itself, which a quick command must not take from
/// it: Ctrl with a letter (Ctrl+C stops a program), and the keys that scroll,
/// copy and paste there.
fn is_terminals(a: Accel) -> bool {
    let ctrl_shift = GDK_CONTROL_MASK | GDK_SHIFT_MASK;
    match a.keyval {
        0x61..=0x7a | 0x20 | 0x40 | 0x5b..=0x5f => a.mods == GDK_CONTROL_MASK, // a..z, space, @ [ \ ] ^ _
        0xff63 => a.mods & !ctrl_shift == 0,                                   // Insert
        0xff50 | 0xff55..=0xff57 => a.mods == GDK_SHIFT_MASK,                  // Home, Page Up, Page Down, End
        0xff52 | 0xff54 => a.mods == ctrl_shift,                               // Up, Down
        _ => false,
    }
}

fn accel_of(c: &QuickCmd) -> Option<Accel> {
    parse_accel(&c.key).filter(|a| usable(*a))
}

/// Who has the key `a` already, for quick command `me` that wants it. None:
/// it is free.
pub fn key_holder(keys: &KeyMap, cmds: &[QuickCmd], me: usize, a: Accel) -> Option<String> {
    if is_terminals(a) {
        return Some(tr("the terminal and the programs in it").into());
    }
    if is_text_size(a) {
        return Some(tr("the text size").into());
    }
    let act = DEFAULT_KEY_ACTIONS.iter().find(|(act, _, _)| keys.parsed.get(*act) == Some(&a));
    act.map(|(_, label, _)| if tabit_core::lang::is_chinese() { format!("\u{300c}{}\u{300d}", tr(label)) } else { format!("\u{201c}{label}\u{201d}") }).or_else(|| {
        let other = cmds.iter().enumerate().find(|(i, c)| *i != me && accel_of(c) == Some(a));
        other.map(|(_, c)| trf(format!("the command \u{201c}{}\u{201d}", c.short())))
    })
}

/// The quick command this key press is for.
pub fn command_for(cmds: &[QuickCmd], keyval: u32, state: u32) -> Option<&QuickCmd> {
    let (keyval, mods) = normalize_event_key(keyval, state);
    let a = Accel { keyval, mods };
    // most presses are plain letters: no need to look further
    usable(a).then(|| cmds.iter().find(|c| accel_of(c) == Some(a))).flatten()
}

/// A key held down comes again and again: a quick command runs once for it.
/// Longer than any usual wait before the first repeat.
const REPEAT: Duration = Duration::from_millis(800);

#[derive(Default)]
pub struct Held(Option<(u32, Instant)>);

impl Held {
    /// The key `kv` came: is it one that was never let go? A Mac does not
    /// tell when a key pressed with Command is let go, so the time counts too.
    pub fn repeats(&mut self, kv: u32, now: Instant) -> bool {
        let again = self.0.is_some_and(|(k, at)| k == kv && now.duration_since(at) < REPEAT);
        self.0 = Some((kv, now));
        again
    }

    pub fn let_go(&mut self) {
        self.0 = None;
    }
}

/// The keys that more than one action or quick command has, a line for each.
fn shared_keys(km: &KeyMap, cmds: &[QuickCmd]) -> Vec<String> {
    let acts = DEFAULT_KEY_ACTIONS.iter().filter_map(|(act, label, _)| Some((*km.parsed.get(*act)?, tr(label).to_string())));
    let cmds = cmds.iter().filter_map(|c| Some((accel_of(c)?, trf(format!("Quick command \u{201c}{}\u{201d}", c.short())))));
    let mut seen: Vec<(Accel, Vec<String>)> = Vec::new();
    for (a, label) in acts.chain(cmds) {
        match seen.iter_mut().find(|(x, _)| *x == a) {
            Some((_, v)) => v.push(label),
            None => seen.push((a, vec![label])),
        }
    }
    let twice = seen.iter().filter(|(_, v)| v.len() > 1);
    twice.map(|(a, v)| format!("{}  \u{2014}  {}", key_label(a.keyval, a.mods), v.join(" / "))).collect()
}

/// What a key press says while a shortcut is being chosen.
#[derive(Debug, PartialEq, Eq)]
pub enum Pick {
    /// Esc: leave it as it is.
    Cancel,
    /// Backspace: no key.
    Off,
    /// Delete: the key it came with.
    Default,
    /// Only Ctrl, Shift, ... so far.
    Wait,
    /// A key that is needed for typing.
    Bare,
    /// The accelerator's name.
    Key(String),
}

pub fn pick(kv: u32, state: u32) -> Pick {
    let name = unsafe { ptr_to_string(gdk_keyval_name(kv)) }.to_lowercase();
    // Super+K must not end up as a bare K
    let mods = event_mods(state);
    if name == "escape" {
        Pick::Cancel
    } else if mods == 0 && name == "backspace" {
        Pick::Off
    } else if mods == 0 && name == "delete" {
        Pick::Default
    } else if ["control_", "shift_", "alt_", "super_", "meta_"].iter().any(|m| name.starts_with(m)) {
        Pick::Wait
    } else if !usable(Accel { keyval: normalize_event_key(kv, 0).0, mods }) {
        Pick::Bare
    } else {
        Pick::Key(unsafe {
            let p = gtk_accelerator_name(kv, mods);
            let s = ptr_to_string(p);
            g_free(p as *mut c_void);
            s
        })
    }
}

/// Python `KEY_ACTIONS`' groups: (group name, the actions in it), in order.
pub const KEY_GROUPS: &[(&str, &[&str])] = &[
    ("New tab", &["new_shell", "new_serial", "new_ai", "new_note", "new_connect", "new_command", "new_tmux"]),
    ("Tab", &["close_session", "reopen_tab", "rename_session", "prev_session", "next_session"]),
    (
        "Order & groups",
        &["move_tab_up", "move_tab_down", "move_group_up", "move_group_down", "toggle_group_collapse", "group_session", "ungroup_session"],
    ),
    // where Python has "Split panes"; keeps the two columns as even
    ("Go to", &["focus_other_pane", "next_waiting", "focus_filter", "open_settings"]),
    ("Note", &["save_note", "note_b64_enc", "note_b64_dec", "note_json_fmt", "note_preview", "note_yaml_browser"]),
    ("Find", &["term_find", "note_find", "note_find_next", "note_find_prev"]),
    ("Clipboard", &["copy", "paste"]),
];

/// Python `_split_key_groups`: the groups in two columns with the evenest
/// row counts (a group costs a header row and never straddles columns).
pub fn split_key_groups() -> (usize, usize) {
    let rows: Vec<usize> = KEY_GROUPS.iter().map(|(_, a)| 1 + a.len()).collect();
    let total: usize = rows.iter().sum();
    let mut best = (1, usize::MAX);
    for i in 1..rows.len() {
        let left: usize = rows[..i].iter().sum();
        let diff = left.abs_diff(total - left);
        if diff < best.1 {
            best = (i, diff);
        }
    }
    (best.0, KEY_GROUPS.len())
}

/// GTK's label for an accelerator name ("Shift+Ctrl+T"), as Python's
/// `_accel_label_from_name`.
pub fn accel_text(name: &str) -> String {
    if name.is_empty() {
        return tr("Off").into();
    }
    let Some(a) = parse_accel(name) else {
        return name.to_string();
    };
    key_label(a.keyval, a.mods)
}

/// Python `_on_edit_keys`: the shortcuts in two columns of groups; click a
/// shortcut, then press the new combo (Esc cancels). Save refuses a combo
/// that two actions share.
pub fn show_shortcuts_dialog<F>(parent_win: *mut c_void, on_save: F)
where
    F: FnOnce(KeyMap),
{
    use crate::ui_util::ffi as uf;
    use std::cell::RefCell;
    use std::rc::Rc;
    let path = config_dir().join("keys.json");
    let cur = KeyMap::load(&path);

    let dlg = unsafe { gtk_dialog_new() };
    unsafe {
        gtk_window_set_title(dlg, cstr(tr("Keyboard shortcuts")).as_ptr());
        gtk_window_set_transient_for(dlg, parent_win);
        gtk_window_set_modal(dlg, 1);
        gtk_window_set_position(dlg, GTK_WIN_POS_CENTER_ON_PARENT);
        gtk_dialog_add_button(dlg, cstr(tr("Reset defaults")).as_ptr(), GTK_RESPONSE_APPLY);
        gtk_dialog_add_button(dlg, cstr(tr("Cancel")).as_ptr(), GTK_RESPONSE_CANCEL);
        gtk_dialog_add_button(dlg, cstr(tr("Save")).as_ptr(), GTK_RESPONSE_OK);
        gtk_dialog_set_default_response(dlg, GTK_RESPONSE_OK);
    }
    let grid = unsafe { uf::gtk_grid_new() };
    unsafe {
        uf::gtk_grid_set_row_spacing(grid, 8);
        uf::gtk_grid_set_column_spacing(grid, 12);
    }
    crate::ui_util::set_margin(grid, 12);
    // the accelerator name of each action, as the buttons change it
    // (it starts from every saved key, so Python-only ones survive a save)
    let accels: Rc<RefCell<HashMap<String, String>>> = Rc::new(RefCell::new(
        cur.raw.clone(),
    ));
    let buttons: Rc<RefCell<Vec<(String, *mut c_void)>>> = Rc::new(RefCell::new(Vec::new()));
    // the key handler of a capture in progress
    let capture: Rc<std::cell::Cell<libc::c_ulong>> = Rc::new(std::cell::Cell::new(0));
    let label_of = |a: &'static str| -> &'static str { DEFAULT_KEY_ACTIONS.iter().find(|(x, _, _)| *x == a).map(|(_, l, _)| *l).unwrap_or(a) };
    let (split, n) = split_key_groups();
    for (ci, range) in [(0..split), (split..n)].into_iter().enumerate() {
        let col = (ci * 2) as libc::c_int;
        let mut r: libc::c_int = 0;
        for (name, acts) in &KEY_GROUPS[range] {
            let header = crate::ui_util::label_left(match *name {
                // "Tab" is a key too, and that keeps its name
                "Tab" if tabit_core::lang::is_chinese() => tr("Tab (shortcuts)"),
                n => tr(n),
            });
            add_class(header, "section");
            unsafe {
                if col > 0 {
                    uf::gtk_widget_set_margin_start(header, 24); // gap between the two columns
                }
                if r > 0 {
                    uf::gtk_widget_set_margin_top(header, 10); // air above the next group
                }
                uf::gtk_grid_attach(grid, header, col, r, 2, 1);
            }
            r += 1;
            for act in *acts {
                let lbl = crate::ui_util::label_left(tr(label_of(act)));
                let btn = unsafe { gtk_button_new_with_label(cstr(&accel_text(&accels.borrow()[*act])).as_ptr()) };
                unsafe {
                    uf::gtk_widget_set_margin_start(lbl, if col > 0 { 36 } else { 12 }); // under the group header
                    tabit_vte::gtk::gtk_widget_set_hexpand(btn, 1);
                    uf::gtk_grid_attach(grid, lbl, col, r, 1, 1);
                    uf::gtk_grid_attach(grid, btn, col + 1, r, 1, 1);
                }
                buttons.borrow_mut().push(((*act).to_string(), btn));
                let (accels, capture, act) = (Rc::clone(&accels), Rc::clone(&capture), (*act).to_string());
                connect_void(btn, "clicked", move || {
                    if capture.get() != 0 {
                        return; // one capture at a time
                    }
                    unsafe { gtk_button_set_label(btn, cstr(tr("Press a key\u{2026}")).as_ptr()) };
                    let def = DEFAULT_KEY_ACTIONS.iter().find(|(a, _, _)| *a == act).map(|(_, _, d)| *d).unwrap_or("");
                    let (accels, cap2, act) = (Rc::clone(&accels), Rc::clone(&capture), act.clone());
                    let id = tabit_vte::events::connect_event(dlg, "key-press-event", move |ev| {
                        if cap2.get() == 0 {
                            return false; // this capture is over
                        }
                        let (kv, state) = tabit_vte::gtk::event_key(ev);
                        let new = match pick(kv, state) {
                            Pick::Wait => return true, // wait for the real key
                            Pick::Bare => {
                                unsafe { gtk_button_set_label(btn, cstr(tr("Add Ctrl, Alt or an F key\u{2026}")).as_ptr()) };
                                return true; // go on waiting
                            }
                            Pick::Cancel => accels.borrow()[&act].clone(),
                            Pick::Off => String::new(),
                            Pick::Default => def.to_string(),
                            Pick::Key(accel) => accel,
                        };
                        unsafe { gtk_button_set_label(btn, cstr(&accel_text(&new)).as_ptr()) };
                        accels.borrow_mut().insert(act.clone(), new);
                        let id = cap2.replace(0);
                        // disconnect once this handler has returned
                        let d = dlg as usize;
                        tabit_vte::events::idle_add(move || unsafe { g_signal_handler_disconnect(d as *mut c_void, id) });
                        true
                    });
                    capture.set(id);
                });
                r += 1;
            }
        }
    }
    let hint = crate::ui_util::label_left(&trf(
        "Click a shortcut, then press the new keys. Backspace turns it off, Delete brings its default back, Esc cancels.\n\
         Always there: Ctrl+plus, Ctrl+minus and Ctrl+0 for the text size. On a group\u{2019}s header F2 renames the group.\n\
         A quick command gets its key in its own window: the pencil at the end of the bar under the terminal.\n\
         Stored in ~/.config/tabit/keys.json",
    ));
    unsafe {
        uf::gtk_widget_set_margin_top(hint, 8);
        let area = gtk_dialog_get_content_area(dlg);
        gtk_container_add(area, crate::ui_util::scrolled(grid, (crate::settings_extra::screen_room(parent_win) - 220).max(240)));
        gtk_container_add(area, hint);
        gtk_widget_show_all(dlg);
    }
    let saved = loop {
        let resp = unsafe { gtk_dialog_run(dlg) };
        if resp == GTK_RESPONSE_APPLY {
            for (act, btn) in buttons.borrow().iter() {
                if let Some((_, _, d)) = DEFAULT_KEY_ACTIONS.iter().find(|(a, _, _)| a == act) {
                    accels.borrow_mut().insert(act.clone(), (*d).to_string());
                    unsafe { gtk_button_set_label(*btn, cstr(&accel_text(d)).as_ptr()) };
                }
            }
            continue; // keep the dialog open for more edits
        }
        if resp != GTK_RESPONSE_OK {
            break None;
        }
        let km = KeyMap::from_raw(accels.borrow().clone());
        // combos bound more than once: only one would ever fire
        let dups = shared_keys(&km, &load_commands(&config_dir().join("commands.json")));
        if !dups.is_empty() {
            crate::ui_util::message(
                dlg,
                tr("Two things share one shortcut"),
                &format!("{}\n\n{}", tr("Only one of them would ever run. Change one of these, then save again:"), dups.join("\n")),
            );
            continue;
        }
        break Some(km);
    };
    unsafe { gtk_widget_destroy(dlg) };
    if let Some(km) = saved {
        km.save(&path);
        on_save(km);
    }
}

const GTK_RESPONSE_APPLY: libc::c_int = -10;

extern "C" {
    fn gtk_accelerator_get_label(key: libc::c_uint, mods: libc::c_uint) -> *mut libc::c_char;
    fn gtk_accelerator_name(key: libc::c_uint, mods: libc::c_uint) -> *mut libc::c_char;
    fn gdk_keyval_name(key: libc::c_uint) -> *const libc::c_char;
    fn g_free(p: *mut c_void);
    fn g_signal_handler_disconnect(obj: *mut c_void, id: libc::c_ulong);
    fn gtk_button_set_label(b: *mut c_void, label: *const libc::c_char);
    fn gtk_dialog_set_default_response(d: *mut c_void, r: libc::c_int);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_finds_the_keys_of_ctrl() {
        let keys = KeyMap::from_raw(HashMap::new());
        let find = |c: char, state: u32| {
            command_as_ctrl(state)?.iter().find_map(|&s| keys.match_action(c as u32, s)).map(str::to_string)
        };
        for (c, act) in [('t', "new_shell"), ('c', "copy"), ('v', "paste"), ('w', "close_session"), ('f', "note_find"), (',', "open_settings")] {
            assert_eq!(find(c, 1 << 4).as_deref(), Some(act), "{c}");
        }
        assert_eq!(find('F', 1 << 4 | 1 << 28 | GDK_SHIFT_MASK).as_deref(), Some("term_find"));
        assert_eq!((find('k', 1 << 4), find('t', GDK_SHIFT_MASK)), (None, None));
    }
    fn quick(cmd: &str, key: &str) -> QuickCmd {
        QuickCmd { cmd: cmd.into(), enter: true, key: key.into() }
    }

    #[test]
    fn a_quick_command_gets_only_a_free_key() {
        let mut raw = HashMap::new();
        raw.insert("new_tmux".to_string(), String::new()); // turned off
        raw.insert("new_note".to_string(), "<Primary><Alt>9".to_string()); // moved
        let keys = KeyMap::from_raw(raw);
        let cmds = [quick("reset", "<Primary><Alt>1"), quick("a command that is much longer than its button", "F5"), quick("ls", "")];
        let who = |me: usize, k: &str| key_holder(&keys, &cmds, me, parse_accel(k).unwrap());
        // tabit's own, as they are set now
        assert_eq!(who(2, "<Primary><Shift>t").as_deref(), Some("\u{201c}New terminal\u{201d}"));
        assert_eq!(who(2, "<Primary><Alt>9").as_deref(), Some("\u{201c}New note\u{201d}"));
        assert_eq!(who(2, "F3").as_deref(), Some("\u{201c}Note: Find next\u{201d}"));
        assert_eq!((who(2, "<Primary><Shift>n"), who(2, "<Primary><Shift>m")), (None, None), "moved away, turned off");
        // another command's; its own is no clash
        assert_eq!(who(2, "<Primary><Alt>1").as_deref(), Some("the command \u{201c}reset\u{201d}"));
        assert_eq!(who(2, "F5").as_deref(), Some("the command \u{201c}a command that is much longe\u{201d}"));
        assert_eq!((who(0, "<Primary><Alt>1"), who(0, "<Alt>1")), (None, None));
        // the ones that are in no list
        for k in ["<Primary>plus", "<Primary>minus", "<Primary>0", "<Primary><Shift>equal"] {
            assert_eq!(who(2, k).as_deref(), Some("the text size"), "{k}");
        }
        for k in ["<Primary>c", "<Primary>d", "<Primary>backslash", "<Primary>space", "<Shift>Insert", "<Primary>Insert", "<Shift>Page_Up", "<Shift>End", "<Primary><Shift>Up"] {
            assert_eq!(who(2, k).as_deref(), Some("the terminal and the programs in it"), "{k}");
        }
        for k in ["<Primary><Shift>k", "<Primary>1", "<Alt>c", "<Super>c", "F2", "F12", "<Primary>Home"] {
            assert_eq!(who(2, k), None, "{k}");
        }
        // tabit's Shortcuts window looks at the commands too
        assert_eq!(shared_keys(&KeyMap::from_raw(HashMap::new()), &cmds), Vec::<String>::new());
        let mut raw = HashMap::new();
        raw.insert("copy".to_string(), "F5".to_string());
        let lines = shared_keys(&KeyMap::from_raw(raw), &cmds);
        assert_eq!(lines, ["F5  \u{2014}  Copy / Quick command \u{201c}a command that is much longe\u{201d}"]);
    }

    #[test]
    fn a_press_finds_its_quick_command() {
        let ctrl_alt = GDK_CONTROL_MASK | GDK_MOD1_MASK;
        let cmds = [quick("none", ""), quick("bare", "k"), quick("bad", "<Primary>NoSuchKey"), quick("reset", "<Primary><Alt>r"), quick("make", "F5")];
        let hit = |kv: u32, st: u32| command_for(&cmds, kv, st).map(|c| c.cmd.as_str());
        assert_eq!((hit('r' as u32, ctrl_alt), hit(0xffc2, 0)), (Some("reset"), Some("make")));
        assert_eq!(hit('R' as u32, ctrl_alt | 1 << 1), Some("reset"), "with Caps Lock on");
        assert_eq!((hit('r' as u32, 0), hit('k' as u32, 0), hit('r' as u32, GDK_CONTROL_MASK), hit(0xffc2, GDK_SHIFT_MASK)), (None, None, None, None));
        let mut c = quick("reset", "");
        assert_eq!(c.typed(), "reset\r");
        c.enter = false;
        assert_eq!(c.typed(), "reset");
    }

    #[test]
    fn a_key_held_down_runs_its_command_once() {
        let t = Instant::now();
        let at = |ms: u64| t + Duration::from_millis(ms);
        let mut h = Held::default();
        // down, and the repeats of X11: the first after half a second
        let ran = [0, 500, 533, 566, 1300].map(|ms| !h.repeats(0xffc2, at(ms)));
        assert_eq!(ran, [true, false, false, false, false]);
        h.let_go();
        assert!(!h.repeats(0xffc2, at(1350)), "pressed again at once");
        assert!(!h.repeats(0xffc3, at(1400)), "another key");
        assert!(!h.repeats(0xffc3, at(2300)), "a Mac never said that it was let go");
    }

    #[test]
    fn what_a_press_says_while_a_key_is_chosen() {
        assert_eq!((pick(0xff1b, 0), pick(0xff08, 0), pick(0xffff, 0)), (Pick::Cancel, Pick::Off, Pick::Default));
        assert_eq!((pick(0xffe3, 0), pick('k' as u32, 0), pick('K' as u32, GDK_SHIFT_MASK)), (Pick::Wait, Pick::Bare, Pick::Bare));
        // what is written down is the same key when it is read again
        for (kv, st) in [('K' as u32, GDK_CONTROL_MASK | GDK_SHIFT_MASK), (0xff08, GDK_CONTROL_MASK), (0xffc2, 0), ('1' as u32, GDK_MOD1_MASK)] {
            let Pick::Key(name) = pick(kv, st) else { panic!("{kv:x}") };
            assert_eq!(parse_accel(&name), Some(Accel { keyval: normalize_event_key(kv, 0).0, mods: st }), "{name}");
        }
    }
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn accel_parsing_and_keymap_matching() {
        assert_eq!(
            parse_accel("<Primary><Shift>t"),
            Some(Accel {
                keyval: 't' as u32,
                mods: GDK_CONTROL_MASK | GDK_SHIFT_MASK
            })
        );
        assert_eq!(
            parse_accel("<Primary>Page_Up"),
            Some(Accel {
                keyval: 0xff55,
                mods: GDK_CONTROL_MASK
            })
        );
        assert_eq!(
            parse_accel("<Primary><Alt>r"),
            Some(Accel {
                keyval: 'r' as u32,
                mods: GDK_CONTROL_MASK | GDK_MOD1_MASK
            })
        );

        // keys a capture can give that the short table does not name
        assert_eq!(parse_accel("<Primary>F6"), Some(Accel { keyval: 0xffc3, mods: GDK_CONTROL_MASK }));
        assert_eq!(parse_accel("<Primary>comma"), Some(Accel { keyval: 0x2c, mods: GDK_CONTROL_MASK }));
        assert_eq!(parse_accel("<Control>Left"), Some(Accel { keyval: 0xff51, mods: GDK_CONTROL_MASK }));
        assert_eq!(parse_accel("<Primary>NoSuchKey"), None);
        // Super: GTK names it <Super>; X11 events carry it as Mod4
        assert_eq!(parse_accel("<Super>k"), Some(Accel { keyval: 'k' as u32, mods: SUPER_MASK }));
        assert_eq!(normalize_event_key('k' as u32, MOD4_MASK), ('k' as u32, SUPER_MASK));

        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let tmp = std::env::temp_dir().join(format!("tabit-keys-test-{nanos}.json"));
        let mut km = KeyMap::load(&tmp);
        assert_eq!(
            km.match_action('T' as u32, GDK_CONTROL_MASK | GDK_SHIFT_MASK),
            Some("new_shell")
        );
        km.raw.insert("new_shell".into(), "<Primary><Alt>k".into());
        km = KeyMap::from_raw(km.raw);
        km.save(&tmp);

        let reloaded = KeyMap::load(&tmp);
        assert_eq!(
            reloaded.match_action('k' as u32, GDK_CONTROL_MASK | GDK_MOD1_MASK),
            Some("new_shell")
        );
        let _ = fs::remove_file(&tmp);

        // off stays off, over a save too; and it shares nothing
        let mut raw = KeyMap::load(&tmp).raw;
        raw.insert("ungroup_session".into(), String::new());
        KeyMap::from_raw(raw).save(&tmp);
        let km = KeyMap::load(&tmp);
        assert!(!km.parsed.contains_key("ungroup_session"));
        assert_eq!(km.match_action('g' as u32, GDK_CONTROL_MASK | GDK_SHIFT_MASK), None);

        // a bare letter in the file does not take that letter from typing
        fs::write(&tmp, r#"{"new_shell": "k", "_keys": "2"}"#).unwrap();
        let km = KeyMap::load(&tmp);
        assert_eq!(km.match_action('k' as u32, 0), None);
        assert_eq!(km.match_action('t' as u32, GDK_CONTROL_MASK | GDK_SHIFT_MASK), Some("new_shell"));
        let f = |s: &str| usable(parse_accel(s).unwrap());
        assert!(f("F2") && f("<Shift>F3") && f("<Shift>Insert") && f("<Alt>1") && f("<Super>k"));
        assert!(!f("k") && !f("<Shift>k") && !f("Return") && !f("<Shift>Return") && !f("Insert"));

        // an old file wrote every key: its F2 and Ctrl+G are only the old
        // defaults, and go to the terminal now
        fs::write(&tmp, r#"{"rename_session": "F2", "group_session": "<Primary>g", "close_session": "<Primary><Alt>q"}"#).unwrap();
        let km = KeyMap::load(&tmp);
        assert_eq!((km.match_action(0xffbf, 0), km.match_action('g' as u32, GDK_CONTROL_MASK)), (None, None));
        assert_eq!(km.match_action('r' as u32, GDK_CONTROL_MASK | GDK_SHIFT_MASK), Some("rename_session"));
        assert_eq!(km.match_action('q' as u32, GDK_CONTROL_MASK | GDK_MOD1_MASK), Some("close_session"));
        // chosen again in this tabit: kept
        let mut raw = km.raw;
        raw.insert("rename_session".into(), "F2".into());
        KeyMap::from_raw(raw).save(&tmp);
        assert_eq!(KeyMap::load(&tmp).match_action(0xffbf, 0), Some("rename_session"));
        let _ = fs::remove_file(&tmp);

        // a key the user gave away earlier is not taken by a new default
        fs::write(&tmp, r#"{"rename_session": "F2", "note_preview": "<Primary><Shift>o", "copy": "<Primary><Shift>r", "new_shell": "k"}"#).unwrap();
        let km = KeyMap::load(&tmp);
        let cs = GDK_CONTROL_MASK | GDK_SHIFT_MASK;
        assert_eq!((km.match_action('o' as u32, cs), km.raw["reopen_tab"].as_str()), (Some("note_preview"), ""));
        assert_eq!((km.match_action('r' as u32, cs), km.match_action(0xffbf, 0)), (Some("copy"), Some("rename_session")));
        assert_eq!(km.raw["new_shell"], "<Primary><Shift>t", "the window shows what works");

        // Python's split keys: kept and written back, never matched
        fs::write(&tmp, r#"{"toggle_split": "<Primary><Alt>r", "new_shell": "<Primary><Alt>k"}"#).unwrap();
        let km = KeyMap::load(&tmp);
        assert_eq!(km.match_action('r' as u32, GDK_CONTROL_MASK | GDK_MOD1_MASK), None);
        km.save(&tmp);
        let back: Value = serde_json::from_str(&fs::read_to_string(&tmp).unwrap()).unwrap();
        assert_eq!(back["toggle_split"], "<Primary><Alt>r");
        assert_eq!(back["new_shell"], "<Primary><Alt>k");
        let _ = fs::remove_file(&tmp);
    }
}
