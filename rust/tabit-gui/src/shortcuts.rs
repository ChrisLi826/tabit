//! Custom keyboard shortcuts (`~/.config/tabit/keys.json`) + modal editor dialog.

use libc::c_void;
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use tabit_core::config::{config_dir, write_json_atomic};
use tabit_vte::events::connect_void;
use tabit_vte::gtk::{
    cstr, gtk_box_new, gtk_box_pack_start, gtk_button_new_with_label, gtk_container_add,
    gtk_dialog_add_button, gtk_dialog_get_content_area, gtk_dialog_new, gtk_dialog_run,
    gtk_entry_get_text, gtk_entry_new, gtk_entry_set_text, gtk_label_new, gtk_label_set_xalign,
    gtk_scrolled_window_new, gtk_scrolled_window_set_policy, gtk_widget_destroy,
    gtk_widget_show_all, gtk_window_set_default_size, gtk_window_set_modal,
    gtk_window_set_position, gtk_window_set_title, gtk_window_set_transient_for, ptr_to_string,
    GDK_CONTROL_MASK, GDK_MOD1_MASK, GDK_SHIFT_MASK, GTK_ORIENTATION_HORIZONTAL,
    GTK_ORIENTATION_VERTICAL, GTK_POLICY_AUTOMATIC, GTK_POLICY_NEVER, GTK_RESPONSE_CANCEL,
    GTK_RESPONSE_OK, GTK_WIN_POS_CENTER_ON_PARENT,
};

pub const DEFAULT_KEY_ACTIONS: &[(&str, &str, &str)] = &[
    ("new_shell", "New Shell", "<Primary><Shift>t"),
    ("new_serial", "New Serial Console", "<Primary><Shift>s"),
    ("new_ai", "New AI Session", "<Primary><Shift>a"),
    ("new_note", "New Note", "<Primary><Shift>n"),
    ("new_connect", "New Connect / SSH", "<Primary><Shift>e"),
    ("new_command", "New Command", "<Primary><Shift>d"),
    ("new_tmux", "New tmux Session", "<Primary><Shift>m"),
    ("close_session", "Close Current Tab", "<Primary><Shift>w"),
    ("rename_session", "Rename Current Tab", "F2"),
    ("prev_session", "Previous Tab", "<Primary>Page_Up"),
    ("next_session", "Next Tab", "<Primary>Page_Down"),
    ("move_tab_up", "Move Tab Up", "<Primary><Shift>Page_Up"),
    ("move_tab_down", "Move Tab Down", "<Primary><Shift>Page_Down"),
    ("move_group_up", "Move Group Up", "<Primary><Shift><Alt>Page_Up"),
    ("move_group_down", "Move Group Down", "<Primary><Shift><Alt>Page_Down"),
    ("toggle_group_collapse", "Toggle Group Collapse", "<Primary><Alt>g"),
    ("group_session", "Group Tab", "<Primary>g"),
    ("ungroup_session", "Ungroup Tab", "<Primary><Shift>g"),
    ("toggle_split", "Toggle Split View", "<Primary><Alt>r"),
    ("focus_other_pane", "Switch Split Pane Focus", "<Primary>Tab"),
    ("swap_panes", "Swap Split Panes", "<Primary><Alt>w"),
    ("pin_right_pane", "Pin Active Tab to Right Pane", "<Primary><Alt>p"),
    ("save_note", "Save Active Note", "<Primary>s"),
    ("note_b64_enc", "Base64 Encode Note Selection", "<Primary><Alt>b"),
    ("note_b64_dec", "Base64 Decode Note Selection", "<Primary><Shift><Alt>b"),
    ("note_json_fmt", "Format Note JSON", "<Primary><Alt>j"),
    ("note_preview", "Toggle Note Preview", "<Primary><Alt>m"),
    ("note_yaml_browser", "Toggle YAML Browser", "<Primary><Alt>y"),
    ("term_find", "Find in Terminal", "<Primary><Shift>f"),
    ("note_find", "Find in Note", "<Primary>f"),
    ("note_find_next", "Find Next in Note", "F3"),
    ("note_find_prev", "Find Previous in Note", "<Shift>F3"),
    ("copy", "Copy Terminal Selection", "<Primary><Shift>c"),
    ("paste", "Paste into Terminal", "<Primary><Shift>v"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Accel {
    pub keyval: u32,
    pub mods: u32,
}

/// Normalize GTK event `(keyval, state)` so `<Primary><Shift>c` matches both `'C'` and `'c'`.
pub fn normalize_event_key(keyval: u32, state: u32) -> (u32, u32) {
    let mods = state & (GDK_CONTROL_MASK | GDK_SHIFT_MASK | GDK_MOD1_MASK);
    let kv = match keyval {
        0x41..=0x5a => keyval + 0x20, // ASCII 'A'..'Z' -> lowercase 'a'..'z'
        0xfe20 => 0xff09,             // ISO_Left_Tab -> Tab
        other => other,
    };
    (kv, mods)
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
        _ => return None,
    };
    Some(Accel { keyval, mods })
}

#[derive(Debug, Clone)]
pub struct KeyMap {
    pub raw: HashMap<String, String>,
    pub parsed: HashMap<String, Accel>,
}

impl KeyMap {
    pub fn load(path: &Path) -> Self {
        let mut raw: HashMap<String, String> = DEFAULT_KEY_ACTIONS
            .iter()
            .map(|(a, _, d)| ((*a).to_string(), (*d).to_string()))
            .collect();
        if let Ok(content) = fs::read_to_string(path) {
            if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&content) {
                for (k, v) in obj {
                    if raw.contains_key(&k) {
                        if let Some(s) = v.as_str() {
                            raw.insert(k, s.to_string());
                        }
                    }
                }
            }
        }
        Self::from_raw(raw)
    }

    pub fn from_raw(raw: HashMap<String, String>) -> Self {
        let mut parsed = HashMap::new();
        for (act, _, def) in DEFAULT_KEY_ACTIONS {
            let val = raw.get(*act).map(String::as_str).unwrap_or(*def);
            if let Some(ac) = parse_accel(val).or_else(|| parse_accel(def)) {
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

pub fn show_shortcuts_dialog<F>(parent_win: *mut c_void, on_save: F)
where
    F: FnOnce(KeyMap),
{
    let path = config_dir().join("keys.json");
    let cur = KeyMap::load(&path);

    let dlg = unsafe { gtk_dialog_new() };
    unsafe {
        gtk_window_set_title(dlg, cstr("Keyboard Shortcuts").as_ptr());
        gtk_window_set_transient_for(dlg, parent_win);
        gtk_window_set_modal(dlg, 1);
        gtk_window_set_position(dlg, GTK_WIN_POS_CENTER_ON_PARENT);
        gtk_window_set_default_size(dlg, 520, 480);
        gtk_dialog_add_button(dlg, cstr("Cancel").as_ptr(), GTK_RESPONSE_CANCEL);
        gtk_dialog_add_button(dlg, cstr("Save").as_ptr(), GTK_RESPONSE_OK);
    }

    let area = unsafe { gtk_dialog_get_content_area(dlg) };
    let sw = unsafe { gtk_scrolled_window_new(std::ptr::null_mut(), std::ptr::null_mut()) };
    let list = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, 4) };
    let mut entries: Vec<(String, *mut c_void)> = Vec::new();

    for (act, label, def) in DEFAULT_KEY_ACTIONS {
        let row = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 8) };
        let lbl = unsafe { gtk_label_new(cstr(label).as_ptr()) };
        unsafe { gtk_label_set_xalign(lbl, 0.0) };
        let ent = unsafe { gtk_entry_new() };
        let v = cur.raw.get(*act).map(String::as_str).unwrap_or(*def);
        unsafe {
            gtk_entry_set_text(ent, cstr(v).as_ptr());
            gtk_box_pack_start(row, lbl, 1, 1, 4);
            gtk_box_pack_start(row, ent, 0, 0, 4);
            gtk_box_pack_start(list, row, 0, 0, 1);
        }
        entries.push(((*act).to_string(), ent));
    }

    let reset_btn = unsafe { gtk_button_new_with_label(cstr("Reset Defaults").as_ptr()) };
    let entries_reset = entries.clone();
    connect_void(reset_btn, "clicked", move || {
        for (act, ent) in &entries_reset {
            if let Some((_, _, def)) = DEFAULT_KEY_ACTIONS.iter().find(|(a, _, _)| a == act) {
                unsafe { gtk_entry_set_text(*ent, cstr(def).as_ptr()) };
            }
        }
    });

    unsafe {
        gtk_scrolled_window_set_policy(sw, GTK_POLICY_NEVER, GTK_POLICY_AUTOMATIC);
        gtk_container_add(sw, list);
        gtk_box_pack_start(area, sw, 1, 1, 4);
        gtk_box_pack_start(area, reset_btn, 0, 0, 4);
        gtk_widget_show_all(dlg);
    }

    if unsafe { gtk_dialog_run(dlg) } == GTK_RESPONSE_OK {
        let mut new_raw = HashMap::new();
        for (act, ent) in entries {
            let txt = unsafe { ptr_to_string(gtk_entry_get_text(ent)) };
            new_raw.insert(act, txt.trim().to_string());
        }
        let km = KeyMap::from_raw(new_raw);
        km.save(&path);
        on_save(km);
    }
    unsafe { gtk_widget_destroy(dlg) };
}

#[cfg(test)]
mod tests {
    use super::*;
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
    }
}
