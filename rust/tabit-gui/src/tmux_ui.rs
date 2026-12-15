//! "+tmux": attach, create, rename and kill tmux sessions (Python
//! `_on_add_tmux`, `_tmux_sessions`, `_tmux_session_category`).
//!
//! A session that a live tab holds is never renamed or killed from
//! here: its row shows which tab has it, and those buttons are off.
//! Every `-t` target is the exact `=name:` form.

use crate::app::TabitApp;
use crate::serial::{held_by, open_tag, tab_title};
use crate::session::{expand_tilde, tmux_exact, SavedTab};
use serde_json::{Map, Value};
use std::cell::RefCell;
use std::process::Command;
use std::rc::Rc;
use tabit_vte::events::connect_void;
use tabit_vte::gtk::{
    add_class, container_clear, cstr, gtk_box_new, gtk_box_pack_start, gtk_button_new_with_label,
    gtk_dialog_add_button, gtk_dialog_get_content_area, gtk_dialog_new, gtk_dialog_response, gtk_dialog_run,
    gtk_entry_get_text, gtk_entry_new, gtk_entry_set_placeholder_text, gtk_label_new, gtk_label_set_ellipsize,
    gtk_label_set_xalign, gtk_scrolled_window_new, gtk_scrolled_window_set_policy, gtk_widget_destroy,
    gtk_widget_set_sensitive, gtk_widget_set_tooltip_text, gtk_widget_show_all,
    gtk_window_set_default_size, gtk_window_set_modal, gtk_window_set_position, gtk_window_set_title,
    gtk_window_set_transient_for, ptr_to_string, GTK_ORIENTATION_HORIZONTAL, GTK_ORIENTATION_VERTICAL,
    GTK_POLICY_AUTOMATIC, GTK_POLICY_NEVER, GTK_RESPONSE_CANCEL, GTK_RESPONSE_OK, GTK_WIN_POS_CENTER_ON_PARENT,
};

/// Python `_tmux_session_category`.
pub fn category(name: &str) -> &'static str {
    if name.starts_with("ai-") {
        "ai"
    } else if name.starts_with("conn-") {
        "connect"
    } else {
        "other"
    }
}

/// Python `_tmux_ai_cli`: the CLI in `ai-{cli}-{folder}-{digest}`.
pub fn ai_cli(name: &str) -> String {
    let rest = name.strip_prefix("ai-").unwrap_or(name);
    match rest.split('-').next() {
        Some(b) if !b.is_empty() => b.to_string(),
        _ => "ai".into(),
    }
}

/// Python `_tmux_connect_sn`: the SN in `conn-{sn}`.
pub fn connect_sn(name: &str) -> String {
    match name.strip_prefix("conn-") {
        Some(sn) if !sn.is_empty() => sn.to_string(),
        _ => name.to_string(),
    }
}

/// Python `_short_path`: the home folder as `~`.
fn short_path(path: &str) -> String {
    let home = expand_tilde("~");
    if !home.is_empty() && home != "~" {
        if path == home {
            return "~".into();
        }
        if let Some(rest) = path.strip_prefix(&format!("{home}/")) {
            return format!("~/{rest}");
        }
    }
    path.to_string()
}

/// One live session, as the picker lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TmuxRow {
    pub name: String,
    pub category: &'static str,
    pub path: String,
    pub attached: bool,
    pub label: String,
    pub tab_label: String,
    pub tab_sub: String,
}

/// Python `_tmux_sessions`, from `tmux list-sessions -F
/// '#{session_name}\t#{pane_current_path}\t#{session_attached}'`.
pub fn parse_sessions(out: &str) -> Vec<TmuxRow> {
    let mut rows = Vec::new();
    for line in out.lines() {
        let parts: Vec<&str> = line.split('\t').collect();
        let Some(name) = parts.first().filter(|n| !n.is_empty()) else {
            continue;
        };
        let path = parts.get(1).copied().unwrap_or("").to_string();
        let attached = parts.get(2).is_some_and(|a| !a.is_empty() && *a != "0");
        let cat = category(name);
        let short = if path.is_empty() { String::new() } else { short_path(&path) };
        let with_short = |base: &str| if short.is_empty() { base.to_string() } else { format!("{base} · {short}") };
        let or_tmux = || if short.is_empty() { "tmux".to_string() } else { short.clone() };
        let (label, tab_label, tab_sub) = match cat {
            "ai" => {
                let cli = ai_cli(name);
                (with_short(&cli), cli, or_tmux())
            }
            "connect" => {
                let sn = connect_sn(name);
                let lab = if sn.chars().any(char::is_uppercase) { sn } else { sn.to_uppercase() };
                (lab.clone(), format!("{lab} (connect)"), "tmux".into())
            }
            _ => (with_short(name), name.to_string(), or_tmux()),
        };
        rows.push(TmuxRow { name: name.to_string(), category: cat, path, attached, label, tab_label, tab_sub });
    }
    rows
}

/// tmux turns "." and ":" into "_" and still says it worked.
pub fn clean_name(raw: &str) -> String {
    raw.trim().replace(['.', ':'], "_")
}

pub fn attach_argv(name: &str) -> Vec<String> {
    ["tmux", "new-session", "-A", "-s", name].iter().map(|s| s.to_string()).collect()
}

pub fn rename_args(old: &str, new: &str) -> Vec<String> {
    vec!["rename-session".into(), "-t".into(), tmux_exact(old), new.into()]
}

pub fn kill_args(name: &str) -> Vec<String> {
    vec!["kill-session".into(), "-t".into(), tmux_exact(name)]
}

/// Sessions live tabs hold, with each tab's title (Python
/// `_session_tab_map` for kind "tmux"). Exited tabs hold nothing.
pub fn held_sessions(tabs: &[(&SavedTab, bool, String)]) -> Vec<(String, String)> {
    tabs.iter()
        .filter(|(_, exited, _)| !exited)
        .filter_map(|(s, _, title)| s.tmux_session().map(|n| (n, title.clone())))
        .collect()
}

/// `held`, or, when the tabs could not be read (None: the app is busy),
/// every one of `names` as held by an unknown tab: Kill and Rename then
/// stay off instead of acting on a session a tab may use.
pub fn held_or_all(held: Option<Vec<(String, String)>>, names: &[String]) -> Vec<(String, String)> {
    held.unwrap_or_else(|| names.iter().map(|n| (n.clone(), "a tab".to_string())).collect())
}

fn list_sessions() -> Vec<TmuxRow> {
    let out = Command::new("tmux")
        .args(["list-sessions", "-F", "#{session_name}\t#{pane_current_path}\t#{session_attached}"])
        .output();
    match out {
        Ok(o) if o.status.success() => parse_sessions(&String::from_utf8_lossy(&o.stdout)),
        _ => Vec::new(), // no server running / no sessions
    }
}

/// None when the app is borrowed right now (its tabs cannot be read).
fn held_now(app: &Rc<RefCell<TabitApp>>) -> Option<Vec<(String, String)>> {
    let b = app.try_borrow().ok()?;
    let names = Value::Object(b.group_names.clone());
    let facts: Vec<(&SavedTab, bool, String)> = b
        .tabs
        .iter()
        .map(|t| {
            let g = t.saved.color.as_deref().map(|c| crate::theme::group_label(c, Some(&names))).unwrap_or_default();
            (&t.saved, t.exited, tab_title(&g, &t.saved.label))
        })
        .collect();
    Some(held_sessions(&facts))
}

fn tab_for(label: &str, argv: Vec<String>, sub: &str, cat: &str, path: &str) -> SavedTab {
    let icon = match cat {
        "ai" => "tabit-ai-tmux",
        "connect" => "tabit-connect-tmux",
        _ => "utilities-terminal-symbolic",
    };
    SavedTab {
        label: label.into(),
        sub: sub.into(),
        icon: icon.into(),
        argv,
        cwd: if path.is_empty() { "~".into() } else { path.into() },
        color: None,
        asleep: false,
        preview: false,
        ai_sessions: None,
        tg: None,
        hunt: false,
        track_cwd: false,
        extra: Map::new(),
    }
}

/// The "+tmux" dialog.
pub fn run_prompt_tmux(app: &Rc<RefCell<TabitApp>>) {
    let Ok(win) = app.try_borrow().map(|b| b.win) else {
        return;
    };
    let dlg = unsafe { gtk_dialog_new() };
    unsafe {
        gtk_window_set_title(dlg, cstr("tmux sessions").as_ptr());
        gtk_window_set_transient_for(dlg, win);
        gtk_window_set_modal(dlg, 1);
        gtk_window_set_position(dlg, GTK_WIN_POS_CENTER_ON_PARENT);
        gtk_window_set_default_size(dlg, 520, 420);
        gtk_dialog_add_button(dlg, cstr("Close").as_ptr(), GTK_RESPONSE_CANCEL);
    }
    use crate::ui_util::ffi as uf;
    // Python: a box with margin 12, spacing 8
    let col = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, 8) };
    crate::ui_util::set_margin(col, 12);
    let new_row = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6) };
    let entry = unsafe { gtk_entry_new() };
    let create = unsafe { gtk_button_new_with_label(cstr("Create").as_ptr()) };
    // the category filter: radio buttons All / AI / Connect / Other
    let filter: Rc<RefCell<&'static str>> = Rc::new(RefCell::new("all"));
    let mut radios: Vec<(&'static str, *mut libc::c_void)> = Vec::new();
    let mut group: *mut libc::c_void = std::ptr::null_mut();
    for (k, t) in [("all", "All"), ("ai", "AI"), ("connect", "Connect"), ("other", "Other")] {
        let rb = unsafe { uf::gtk_radio_button_new_with_label_from_widget(group, cstr(t).as_ptr()) };
        if group.is_null() {
            group = rb;
        }
        unsafe { tabit_vte::gtk::gtk_widget_set_can_focus(rb, 0) };
        radios.push((k, rb));
    }
    let list = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, 4) };
    let scroll = unsafe { gtk_scrolled_window_new(std::ptr::null_mut(), std::ptr::null_mut()) };
    unsafe {
        gtk_entry_set_placeholder_text(entry, cstr("new session name").as_ptr());
        uf::gtk_entry_set_width_chars(entry, 22);
        gtk_box_pack_start(new_row, entry, 1, 1, 0);
        gtk_box_pack_start(new_row, create, 0, 0, 0);
        gtk_box_pack_start(col, new_row, 0, 0, 0);
        gtk_box_pack_start(col, uf::gtk_separator_new(GTK_ORIENTATION_HORIZONTAL), 0, 0, 0);
        let fr = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 8);
        gtk_box_pack_start(fr, crate::ui_util::hint_label("Show:"), 0, 0, 0);
        for (_, rb) in &radios {
            gtk_box_pack_start(fr, *rb, 0, 0, 0);
        }
        gtk_box_pack_start(col, fr, 0, 0, 0);
        gtk_scrolled_window_set_policy(scroll, GTK_POLICY_NEVER, GTK_POLICY_AUTOMATIC);
        uf::gtk_scrolled_window_set_min_content_height(scroll, 180);
        uf::gtk_scrolled_window_set_max_content_height(scroll, 320);
        uf::gtk_scrolled_window_set_propagate_natural_height(scroll, 1);
        tabit_vte::gtk::gtk_container_add(scroll, list);
        gtk_box_pack_start(col, scroll, 1, 1, 0);
        tabit_vte::gtk::gtk_container_add(gtk_dialog_get_content_area(dlg), col);
    }

    let chosen: Rc<RefCell<Option<SavedTab>>> = Rc::new(RefCell::new(None));
    let refresh: crate::ui_util::Refresh = Rc::new(RefCell::new(None));
    let weak = Rc::downgrade(&refresh);
    let app_r = Rc::clone(app);
    let ch_r = Rc::clone(&chosen);
    let filt_r = Rc::clone(&filter);
    let refresh_fn: Rc<dyn Fn()> = Rc::new(move || {
        container_clear(list);
        let want = filt_r.borrow().to_string();
        let rows: Vec<TmuxRow> = list_sessions().into_iter().filter(|r| want == "all" || r.category == want).collect();
        let names: Vec<String> = rows.iter().map(|r| r.name.clone()).collect();
        let held = held_or_all(held_now(&app_r), &names);
        if rows.is_empty() {
            let t = match want.as_str() {
                "all" | "" => "No running tmux sessions.".to_string(),
                "ai" => "No AI tmux sessions.".into(),
                "connect" => "No Connect tmux sessions.".into(),
                _ => "No Other tmux sessions.".into(),
            };
            let l = unsafe { gtk_label_new(cstr(&t).as_ptr()) };
            unsafe { gtk_label_set_xalign(l, 0.0) };
            add_class(l, "session-sub");
            unsafe { gtk_box_pack_start(list, l, 0, 0, 0) };
        }
        for r in rows {
            let row = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6) };
            // the readable label; the category under it when all show
            let text_col = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, 0) };
            let nl = unsafe { gtk_label_new(cstr(&r.label).as_ptr()) };
            let tip = if r.path.is_empty() { r.name.clone() } else { format!("{}\n{}", r.name, r.path) };
            unsafe {
                gtk_label_set_xalign(nl, 0.0);
                gtk_label_set_ellipsize(nl, 2); // middle
                tabit_vte::gtk::gtk_label_set_max_width_chars(nl, 26);
                tabit_vte::gtk::gtk_widget_set_hexpand(nl, 1);
                gtk_widget_set_tooltip_text(nl, cstr(&tip).as_ptr());
                gtk_box_pack_start(text_col, nl, 1, 1, 0);
                if want == "all" {
                    let cat = match r.category {
                        "ai" => "AI",
                        "connect" => "Connect",
                        _ => "Other",
                    };
                    gtk_box_pack_start(text_col, crate::ui_util::hint_label(cat), 0, 0, 0);
                }
                gtk_box_pack_start(row, text_col, 1, 1, 0);
            }
            let holder = held_by(&held, &r.name);
            let is_held = holder.is_some();
            if let Some(tag) = open_tag(holder, r.attached) {
                let t = unsafe { gtk_label_new(cstr(&tag).as_ptr()) };
                add_class(t, "session-sub");
                unsafe {
                    gtk_widget_set_tooltip_text(
                        t,
                        cstr(if is_held { "Open in this tab" } else { "Attached from outside tabit" }).as_ptr(),
                    );
                    gtk_box_pack_start(row, t, 0, 0, 0);
                }
            }
            // Python: Attach, a copy-name icon, then rename / kill icons
            let att = unsafe { gtk_button_new_with_label(cstr("Attach").as_ptr()) };
            let copy = crate::ui_util::copy_name_button(&r.name);
            let ren = crate::ui_util::flat_icon_button("document-edit-symbolic", "Rename");
            let kill = crate::ui_util::flat_icon_button("user-trash-symbolic", "Kill session");
            unsafe {
                tabit_vte::gtk::gtk_widget_set_can_focus(att, 0);
                uf::gtk_widget_set_focus_on_click(att, 0);
                // Python keeps the normal relief on these two
                uf::gtk_button_set_relief(ren, 0);
                uf::gtk_button_set_relief(kill, 0);
            }
            for b in [att, copy, ren, kill] {
                unsafe { gtk_box_pack_start(row, b, 0, 0, 0) };
            }
            if is_held {
                // another tab holds it: leave it alone
                for b in [ren, kill] {
                    unsafe {
                        gtk_widget_set_sensitive(b, 0);
                        gtk_widget_set_tooltip_text(b, cstr("A tab holds this session").as_ptr());
                    }
                }
            }
            let ch = Rc::clone(&ch_r);
            let r_att = r.clone();
            connect_void(att, "clicked", move || {
                *ch.borrow_mut() = Some(tab_for(
                    &r_att.tab_label,
                    attach_argv(&r_att.name),
                    &r_att.tab_sub,
                    r_att.category,
                    &r_att.path,
                ));
                unsafe { gtk_dialog_response(dlg, GTK_RESPONSE_OK) };
            });
            let w1 = weak.clone();
            let name1 = r.name.clone();
            connect_void(ren, "clicked", move || {
                let Some(new) = crate::ui_util::prompt_text(dlg, "Rename session", "", &name1, "Rename") else {
                    return;
                };
                let new = clean_name(&new);
                if new.is_empty() || new == name1 {
                    return;
                }
                let out = Command::new("tmux").args(rename_args(&name1, &new)).output();
                let err = match out {
                    Ok(o) if o.status.success() => None,
                    Ok(o) => Some(String::from_utf8_lossy(&o.stderr).trim().to_string()),
                    Err(e) => Some(e.to_string()),
                };
                if let Some(e) = err {
                    crate::ui_util::message(dlg, "Could not rename", &e);
                    return;
                }
                if let Some(f) = w1.upgrade().and_then(|c| c.borrow().clone()) {
                    f();
                }
            });
            let w2 = weak.clone();
            let name2 = r.name.clone();
            connect_void(kill, "clicked", move || {
                let q = format!("Kill tmux session '{name2}'?");
                if !crate::ui_util::confirm(dlg, "Kill session", &format!("{q}\nIts running programs will be terminated."), "Kill") {
                    return;
                }
                let _ = Command::new("tmux").args(kill_args(&name2)).output();
                if let Some(f) = w2.upgrade().and_then(|c| c.borrow().clone()) {
                    f();
                }
            });
            unsafe { gtk_box_pack_start(list, row, 0, 0, 0) };
        }
        unsafe { gtk_widget_show_all(list) };
    });
    *refresh.borrow_mut() = Some(Rc::clone(&refresh_fn));

    let ch_c = Rc::clone(&chosen);
    let create_new = move || {
        let raw = unsafe { ptr_to_string(gtk_entry_get_text(entry)) };
        let name = clean_name(&raw);
        let label = if name.is_empty() { "tmux".to_string() } else { name.clone() };
        // unnamed: still give it a name, or each restart leaves one more behind
        let name = if name.is_empty() { format!("tabit-{}", rand_hex6()) } else { name };
        *ch_c.borrow_mut() = Some(tab_for(&label, attach_argv(&name), "tmux", "other", ""));
        unsafe { gtk_dialog_response(dlg, GTK_RESPONSE_OK) };
    };
    let create_new = Rc::new(create_new);
    let c1 = Rc::clone(&create_new);
    connect_void(create, "clicked", move || c1());
    let c2 = Rc::clone(&create_new);
    connect_void(entry, "activate", move || c2());
    for (k, rb) in radios {
        let (rf, fs) = (Rc::clone(&refresh_fn), Rc::clone(&filter));
        connect_void(rb, "toggled", move || {
            if unsafe { tabit_vte::gtk::gtk_toggle_button_get_active(rb) } != 0 {
                *fs.borrow_mut() = k;
                rf();
            }
        });
    }
    refresh_fn();
    unsafe { gtk_widget_show_all(dlg) };
    let resp = unsafe { gtk_dialog_run(dlg) };
    *refresh.borrow_mut() = None;
    unsafe { gtk_widget_destroy(dlg) };
    let picked = chosen.borrow_mut().take();
    if let (GTK_RESPONSE_OK, Some(saved)) = (resp, picked) {
        if let Ok(mut m) = app.try_borrow_mut() {
            m.create_and_focus_tab(saved);
        }
    }
}

fn rand_hex6() -> String {
    let mut b = [0u8; 3];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        use std::io::Read;
        let _ = f.read_exact(&mut b);
    }
    format!("{:02x}{:02x}{:02x}", b[0], b[1], b[2])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(argv: &[&str]) -> SavedTab {
        let mut t = tab_for("x", argv.iter().map(|s| s.to_string()).collect(), "", "other", "");
        t.label = "x".into();
        t
    }

    #[test]
    fn categories_and_labels_follow_python() {
        assert_eq!(category("ai-claude-proj-ab12"), "ai");
        assert_eq!(category("conn-ab12"), "connect");
        assert_eq!(category("work"), "other");
        assert_eq!(ai_cli("ai-codex-proj-1"), "codex");
        assert_eq!(ai_cli("ai-"), "ai");
        assert_eq!(connect_sn("conn-ab12"), "ab12");
        assert_eq!(connect_sn("conn-"), "conn-");
        let rows = parse_sessions("ai-claude-p-1\t/srv/p\t1\nconn-ab12\t\t0\nwork\t/srv\t0\n\t\t\n");
        assert_eq!(rows.len(), 3);
        assert_eq!((rows[0].label.as_str(), rows[0].tab_label.as_str(), rows[0].attached), ("claude · /srv/p", "claude", true));
        assert_eq!((rows[1].label.as_str(), rows[1].tab_label.as_str()), ("AB12", "AB12 (connect)"));
        assert_eq!((rows[2].label.as_str(), rows[2].tab_sub.as_str(), rows[2].attached), ("work · /srv", "/srv", false));
    }

    #[test]
    fn tmux_commands_use_exact_targets() {
        assert_eq!(attach_argv("w"), ["tmux", "new-session", "-A", "-s", "w"]);
        assert_eq!(rename_args("work", "w2"), ["rename-session", "-t", "=work:", "w2"]);
        assert_eq!(kill_args("work"), ["kill-session", "-t", "=work:"]);
        assert_eq!(clean_name(" a.b:c "), "a_b_c");
    }

    #[test]
    fn held_sessions_skip_exited_tabs() {
        let a = tab(&["tmux", "new-session", "-A", "-s", "work"]);
        let b = tab(&["tmux", "new-session", "-A", "-s", "old"]);
        let c = tab(&["bash"]);
        let held = held_sessions(&[(&a, false, "G · a".into()), (&b, true, "b".into()), (&c, false, "c".into())]);
        assert_eq!(held, vec![("work".to_string(), "G · a".to_string())]);
        assert_eq!(held_by(&held, "work").as_deref(), Some("G · a"));
        assert_eq!(held_by(&held, "old"), None);
        // tabs not readable now: fail closed, every session counts as held
        let names = vec!["work".to_string(), "old".to_string()];
        let all = held_or_all(None, &names);
        assert!(held_by(&all, "work").is_some() && held_by(&all, "old").is_some());
        assert_eq!(held_or_all(Some(held.clone()), &names), held);
    }
}
