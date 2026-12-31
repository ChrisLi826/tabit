//! "+tmux": attach, create, rename and kill tmux sessions (Python
//! `_on_add_tmux`, `_tmux_sessions`, `_tmux_session_category`).
//!
//! A session that a live tab holds shows which tab has it. Renaming it
//! points those tabs at the new name (Python `_retarget_tmux_rows`);
//! killing it ends them. Every `-t` target is the exact `=name:` form.

use crate::app::TabitApp;
use crate::serial::{held_by, open_tag, tab_title};
use crate::ai_launch::run_timeout;
use crate::session::{expand_tilde, tmux_exact, tmux_sock, SavedTab, TMUX_GTK_LIMIT};
use serde_json::{Map, Value};
use std::cell::RefCell;
use std::process::Command;
use std::rc::Rc;
use tabit_core::lang::{tr, trf};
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

/// Python `_short_path`: the home folder as `~`, and a path longer than
/// 34 characters cut to "…" and its last 33.
pub fn short_path(path: &str) -> String {
    short_path_in(path, &expand_tilde("~"))
}

pub fn short_path_in(path: &str, home: &str) -> String {
    let mut path = path.to_string();
    if !home.is_empty() && home != "~" {
        if path == home {
            return "~".into();
        }
        if let Some(rest) = path.strip_prefix(&format!("{home}/")) {
            path = format!("~/{rest}");
        }
    }
    let n = path.chars().count();
    if n <= 34 {
        return path;
    }
    format!("\u{2026}{}", path.chars().skip(n - 33).collect::<String>())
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
/// A name seen twice (both servers have it) keeps its first row.
pub fn parse_sessions(out: &str) -> Vec<TmuxRow> {
    let mut rows = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for line in out.lines() {
        let parts: Vec<&str> = line.split('\t').collect();
        let Some(name) = parts.first().filter(|n| !n.is_empty() && seen.insert(**n)) else {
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

/// Why renaming tmux session `old` to `new` is refused, or None. tabit
/// picks a session's tmux server by its "ai-" prefix (`tmux_sock`): a
/// name that gains or loses it would be looked for on the wrong server,
/// and a tab on it could no longer sleep, wake or switch.
pub fn rename_refusal(old: &str, new: &str) -> Option<&'static str> {
    match (old.starts_with("ai-"), new.starts_with("ai-")) {
        (true, false) => Some(tr("an AI session keeps the ai- prefix: tabit finds it by that name")),
        (false, true) => Some(tr("the ai- prefix is kept for AI sessions: tabit would take this one for an AI tab's")),
        _ => None,
    }
}

pub fn rename_args(old: &str, new: &str) -> Vec<String> {
    vec!["rename-session".into(), "-t".into(), tmux_exact(old), new.into()]
}

pub fn kill_args(name: &str) -> Vec<String> {
    vec!["kill-session".into(), "-t".into(), tmux_exact(name)]
}

/// Python `_retarget_tmux_rows` for one tab: its argv pointed at tmux
/// session `new` when it holds `old`, else None. A wrapped AI tab is
/// wrapped again; a plain tmux argv changes only the name after -s / -t;
/// an `sh -c` command changes the name after its -s / -t.
pub fn retarget_argv(t: &SavedTab, old: &str, new: &str) -> Option<Vec<String>> {
    if old.is_empty() || new.is_empty() || old == new || t.tmux_session().as_deref() != Some(old) {
        return None;
    }
    let argv = &t.argv;
    let (inner, sess) = crate::ai_launch::ai_tmux_unwrap(argv);
    let out = if sess.is_some() {
        crate::ai_launch::ai_tmux_wrap(&inner, new)
    } else if argv.first().map(String::as_str) == Some("tmux") {
        // only the name after -s / -t: never the program or a flag
        argv.iter()
            .enumerate()
            .map(|(i, a)| if a == old && i > 0 && matches!(argv[i - 1].as_str(), "-s" | "-t") { new.to_string() } else { a.clone() })
            .collect()
    } else if argv.len() >= 3 && argv[1] == "-c" {
        let mut v = argv.clone();
        v[2] = swap_tmux_target(&argv[2], old, new);
        v
    } else {
        return None;
    };
    (out != *argv).then_some(out)
}

/// Python's `re.sub(r"(-[st]\s+)(['\"]?)(=?)OLD(?=[:'\"\s;]|$)", ...)`:
/// each `-s` / `-t` target named `old` in a shell command becomes `new`,
/// quoted for the shell unless it sits in quotes already.
fn swap_tmux_target(cmd: &str, old: &str, new: &str) -> String {
    let b = cmd.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'-' && matches!(b.get(i + 1), Some(b's' | b't')) {
            let mut k = i + 2;
            while k < b.len() && b[k].is_ascii_whitespace() {
                k += 1;
            }
            if k > i + 2 {
                let quoted = matches!(b.get(k), Some(b'\'' | b'"'));
                if quoted {
                    k += 1;
                }
                if b.get(k) == Some(&b'=') {
                    k += 1;
                }
                let end = k + old.len();
                if cmd[k..].starts_with(old) && b.get(end).is_none_or(|c| matches!(c, b':' | b'\'' | b'"' | b';') || c.is_ascii_whitespace()) {
                    out.push_str(&cmd[i..k]);
                    out.push_str(&if quoted { new.to_string() } else { crate::session::sh_quote(new) });
                    i = end;
                    continue;
                }
            }
        }
        let ch = cmd[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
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
/// stay off, as a rename could not point the tabs at the new name.
pub fn held_or_all(held: Option<Vec<(String, String)>>, names: &[String]) -> Vec<(String, String)> {
    held.unwrap_or_else(|| names.iter().map(|n| (n.clone(), "a tab".to_string())).collect())
}

/// The `list-sessions` lines + tmux shows: ai-* from the tabit socket,
/// then all of the user's default one (no server: no lines).
pub fn plus_tmux_lines(tabit: &[String], default: &[String]) -> String {
    let ai = tabit.iter().filter(|l| l.starts_with("ai-"));
    ai.chain(default).cloned().collect::<Vec<_>>().join("\n")
}

fn list_sessions() -> Vec<TmuxRow> {
    use crate::session::{tmux_lines, TMUX_AI_SOCKET};
    let fmt = ["list-sessions", "-F", "#{session_name}\t#{pane_current_path}\t#{session_attached}"];
    let tabit = tmux_lines(&[&TMUX_AI_SOCKET[..], &fmt[..]].concat());
    parse_sessions(&plus_tmux_lines(&tabit, &tmux_lines(&fmt)))
}

/// None when the app is borrowed right now (its tabs cannot be read).
/// An asleep tab holds nothing, as an exited one (Python `dead`).
pub(crate) fn held_now(app: &Rc<RefCell<TabitApp>>) -> Option<Vec<(String, String)>> {
    let b = app.try_borrow().ok()?;
    let names = Value::Object(b.group_names.clone());
    let facts: Vec<(&SavedTab, bool, String)> = b
        .tabs
        .iter()
        .map(|t| {
            let g = t.saved.color.as_deref().map(|c| crate::theme::group_label(c, Some(&names))).unwrap_or_default();
            (&t.saved, t.exited || t.saved.asleep, tab_title(&g, &t.saved.label))
        })
        .collect();
    Some(held_sessions(&facts))
}

/// Python `_session_open_tag`: "● <tab>" for a session a tab holds, "●
/// open" for one attached from outside tabit, else None.
pub(crate) fn open_tag_label(holder: Option<String>, attached: bool) -> Option<*mut libc::c_void> {
    let is_held = holder.is_some();
    let tag = open_tag(holder, attached)?;
    let t = unsafe { gtk_label_new(cstr(&tag).as_ptr()) };
    add_class(t, "session-sub");
    unsafe {
        gtk_label_set_xalign(t, 1.0);
        gtk_label_set_ellipsize(t, 3); // end
        // the tab name is the half that gets read: a floor and a cap
        tabit_vte::gtk::gtk_label_set_width_chars(t, 20);
        tabit_vte::gtk::gtk_label_set_max_width_chars(t, 38);
        gtk_widget_set_tooltip_text(t, cstr(if is_held { tr("Open in this tab") } else { tr("Attached from outside tabit") }).as_ptr());
    }
    Some(t)
}

/// Python `_retarget_tmux_rows`: every tab on tmux session `old` now
/// names `new`. False when the tabs cannot be changed right now.
fn retarget_tabs(app: &Rc<RefCell<TabitApp>>, old: &str, new: &str) -> bool {
    let Ok(mut m) = app.try_borrow_mut() else {
        return false;
    };
    let mut changed = false;
    for t in m.tabs.iter_mut() {
        if let Some(argv) = retarget_argv(&t.saved, old, new) {
            t.saved.argv = argv;
            changed = true;
        }
    }
    if changed {
        m.save_state_soon();
    }
    true
}

/// A plain tmux tab's icon (Python `ICON_TMUX`).
pub const ICON_TMUX: &str = "view-grid-symbolic";

/// Tabs saved by tabit 3.0.3 and older got the shell icon from "+tmux": give
/// them the tmux icon back (a tmux argv with the "tmux" sub, nothing else).
pub fn fix_tmux_icon(t: &mut SavedTab) {
    if t.icon == "utilities-terminal-symbolic" && t.sub == "tmux" && t.argv.first().map(String::as_str) == Some("tmux") {
        t.icon = ICON_TMUX.into();
    }
}

/// Python `_add_session` before the row is made: drop a " [tmux]" sub
/// tag, then `_normalize_tmux_hosted_tab`: a generic tmux tab on an `ai-*`
/// or `conn-*` session gets the AI / Connect tmux icon and a readable name.
pub fn normalize_hosted(t: &mut SavedTab) {
    use crate::ai_launch::{ICON_AI, ICON_AI_TMUX};
    use crate::serial::{ICON_CONNECT, ICON_CONNECT_TMUX};
    let ai_icon = |i: &str| i == ICON_AI || i == ICON_AI_TMUX;
    if let Some(s) = t.sub.strip_suffix(" [tmux]") {
        t.sub = s.trim_end().to_string();
        if ai_icon(&t.icon) {
            t.icon = ICON_AI_TMUX.into();
        }
    }
    let Some(name) = crate::ai_launch::ai_tmux_unwrap(&t.argv).1.or_else(|| t.tmux_session()) else {
        return;
    };
    match category(&name) {
        "ai" if !ai_icon(&t.icon) => {
            t.icon = ICON_AI_TMUX.into();
            if t.label.is_empty() || t.label == name || t.label.starts_with("ai-") {
                t.label = ai_cli(&name);
            }
            if t.sub.is_empty() {
                t.sub = "tmux".into();
            }
        }
        // conn-* only runs under tmux; ICON_CONNECT covers tabs restored
        // after the " [tmux]" sub is gone
        "connect" if [ICON_TMUX, ICON_CONNECT, ""].contains(&t.icon.as_str()) => {
            t.icon = ICON_CONNECT_TMUX.into();
            let sn = connect_sn(&name);
            let pretty = if sn.chars().any(char::is_uppercase) { sn } else { sn.to_uppercase() };
            if t.label.is_empty() || t.label == name || t.label.starts_with("conn-") {
                t.label = format!("{pretty} (connect)");
            }
            if t.sub.is_empty() {
                t.sub = "tmux".into();
            }
        }
        _ => {}
    }
}

/// Python `_add_tmux_tab` for an `ai-*` session: the agent's own wrapped
/// command, its folder as cwd and sub (home when the folder is gone), as
/// the +AI dialog attaches it.
fn ai_attach_tab(label: &str, name: &str, path: &str, bypass: bool) -> SavedTab {
    use crate::ai_launch::{ai_argv, ai_tmux_wrap, AiOpts, AiTokens, ICON_AI_TMUX};
    let cli = ai_cli(name);
    let spath = if !path.is_empty() && std::path::Path::new(path).is_dir() { path.to_string() } else { expand_tilde("~") };
    let inner = ai_argv(&cli, &spath, &[], &AiOpts { bypass, ..Default::default() }, &AiTokens::real());
    let argv = ai_tmux_wrap(&inner, name);
    crate::ai_dialog::ai_tab(if label.is_empty() { &cli } else { label }, argv, ICON_AI_TMUX, &spath, false)
}

fn tab_for(label: &str, argv: Vec<String>, sub: &str, cat: &str, path: &str) -> SavedTab {
    let icon = match cat {
        "ai" => "tabit-ai-tmux",
        "connect" => "tabit-connect-tmux",
        _ => ICON_TMUX,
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
    let Ok((win, bypass)) =
        app.try_borrow().map(|b| (b.win, b.settings.get("ai_claude_bypass").and_then(|v| v.as_bool()).unwrap_or(false)))
    else {
        return;
    };
    let dlg = unsafe { gtk_dialog_new() };
    unsafe {
        gtk_window_set_title(dlg, cstr(tr("tmux sessions")).as_ptr());
        gtk_window_set_transient_for(dlg, win);
        gtk_window_set_modal(dlg, 1);
        gtk_window_set_position(dlg, GTK_WIN_POS_CENTER_ON_PARENT);
        gtk_window_set_default_size(dlg, 520, 420);
        gtk_dialog_add_button(dlg, cstr(tr("Close")).as_ptr(), GTK_RESPONSE_CANCEL);
    }
    use crate::ui_util::ffi as uf;
    // Python: a box with margin 12, spacing 8
    let col = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, 8) };
    crate::ui_util::set_margin(col, 12);
    let new_row = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6) };
    let entry = unsafe { gtk_entry_new() };
    let create = unsafe { gtk_button_new_with_label(cstr(tr("Create")).as_ptr()) };
    // the category filter: radio buttons All / AI / Connect / Other
    let filter: Rc<RefCell<&'static str>> = Rc::new(RefCell::new("all"));
    let mut radios: Vec<(&'static str, *mut libc::c_void)> = Vec::new();
    let mut group: *mut libc::c_void = std::ptr::null_mut();
    for (k, t) in [("all", tr("All")), ("ai", "AI"), ("connect", tr("Connect")), ("other", tr("Other"))] {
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
        gtk_entry_set_placeholder_text(entry, cstr(tr("new session name")).as_ptr());
        uf::gtk_entry_set_width_chars(entry, 22);
        gtk_box_pack_start(new_row, entry, 1, 1, 0);
        gtk_box_pack_start(new_row, create, 0, 0, 0);
        gtk_box_pack_start(col, new_row, 0, 0, 0);
        gtk_box_pack_start(col, uf::gtk_separator_new(GTK_ORIENTATION_HORIZONTAL), 0, 0, 0);
        let fr = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 8);
        gtk_box_pack_start(fr, crate::ui_util::hint_label(tr("Show:")), 0, 0, 0);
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
        let now = held_now(&app_r);
        let readable = now.is_some();
        let held = held_or_all(now, &names);
        if rows.is_empty() {
            let t = match want.as_str() {
                "all" | "" => "No running tmux sessions.",
                "ai" => "No AI tmux sessions.",
                "connect" => "No Connect tmux sessions.",
                _ => "No Other tmux sessions.",
            };
            let l = unsafe { gtk_label_new(cstr(&trf(t)).as_ptr()) };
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
                        "connect" => tr("Connect"),
                        _ => tr("Other"),
                    };
                    gtk_box_pack_start(text_col, crate::ui_util::hint_label(cat), 0, 0, 0);
                }
                gtk_box_pack_start(row, text_col, 1, 1, 0);
            }
            if let Some(t) = open_tag_label(held_by(&held, &r.name), r.attached) {
                unsafe { gtk_box_pack_start(row, t, 0, 0, 0) };
            }
            // Python: Attach, a copy-name icon, then rename / kill icons
            let att = unsafe { gtk_button_new_with_label(cstr(tr("Attach")).as_ptr()) };
            let copy = crate::ui_util::copy_name_button(&r.name);
            let ren = crate::ui_util::flat_icon_button("document-edit-symbolic", tr("Rename"));
            let kill = crate::ui_util::flat_icon_button("user-trash-symbolic", tr("Kill session"));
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
            if !readable {
                // the tabs cannot be read now: a rename could not follow them
                for b in [ren, kill] {
                    unsafe {
                        gtk_widget_set_sensitive(b, 0);
                        gtk_widget_set_tooltip_text(b, cstr(tr("tabit is busy: reopen this list")).as_ptr());
                    }
                }
            }
            let ch = Rc::clone(&ch_r);
            let r_att = r.clone();
            connect_void(att, "clicked", move || {
                crate::serial::tmux_apply_user_conf();
                *ch.borrow_mut() = Some(if r_att.category == "ai" {
                    ai_attach_tab(&r_att.tab_label, &r_att.name, &r_att.path, bypass)
                } else {
                    tab_for(&r_att.tab_label, attach_argv(&r_att.name), &r_att.tab_sub, r_att.category, &r_att.path)
                });
                unsafe { gtk_dialog_response(dlg, GTK_RESPONSE_OK) };
            });
            let w1 = weak.clone();
            let name1 = r.name.clone();
            let app_ren = Rc::clone(&app_r);
            connect_void(ren, "clicked", move || {
                let Some(new) = crate::ui_util::prompt_text(dlg, tr("Rename session"), "", &name1, tr("Rename")) else {
                    return;
                };
                let new = clean_name(&new);
                if new.is_empty() || new == name1 {
                    return;
                }
                if let Some(why) = rename_refusal(&name1, &new) {
                    crate::ui_util::message(dlg, tr("Could not rename"), why);
                    return;
                }
                // the tabs on it are pointed at the new name below
                if app_ren.try_borrow_mut().is_err() {
                    crate::ui_util::message(dlg, tr("Could not rename"), tr("tabit is busy: try again"));
                    return;
                }
                // GTK thread: a hung tmux server must not freeze the window
                let out = run_timeout(Command::new("tmux").args(tmux_sock(&name1)).args(rename_args(&name1, &new)), TMUX_GTK_LIMIT);
                let err = match out {
                    Some((true, _)) => None,
                    Some((false, e)) => Some(e.trim().to_string()),
                    None => Some(tr("tmux did not answer in time").to_string()),
                };
                if let Some(e) = err {
                    // tabs keep the old name: it is still the session's name
                    crate::ui_util::message(dlg, tr("Could not rename"), &e);
                    return;
                }
                retarget_tabs(&app_ren, &name1, &new);
                if let Some(f) = w1.upgrade().and_then(|c| c.borrow().clone()) {
                    f();
                }
            });
            let w2 = weak.clone();
            let name2 = r.name.clone();
            connect_void(kill, "clicked", move || {
                let q = format!("Kill tmux session '{name2}'?");
                if !crate::ui_util::confirm(dlg, tr("Kill session"), &format!("{q}\nIts running programs will be terminated."), tr("Kill")) {
                    return;
                }
                let _ = run_timeout(Command::new("tmux").args(tmux_sock(&name2)).args(kill_args(&name2)), TMUX_GTK_LIMIT);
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
        crate::serial::tmux_apply_user_conf();
        let raw = unsafe { ptr_to_string(gtk_entry_get_text(entry)) };
        let name = clean_name(&raw);
        let label = if name.is_empty() { "tmux".to_string() } else { name.clone() };
        // unnamed: still give it a name, or each restart leaves one more behind
        let name = if name.is_empty() { format!("tabit-{}", rand_hex6()) } else { name };
        // Python: the category comes from the name, so a typed ai-* name
        // runs the agent too
        *ch_c.borrow_mut() = Some(if category(&name) == "ai" {
            ai_attach_tab(&label, &name, "", bypass)
        } else {
            tab_for(&label, attach_argv(&name), "tmux", "other", "")
        });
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
    fn plain_tmux_tabs_get_the_tmux_icon() {
        assert_eq!(tab_for("w", attach_argv("w"), "tmux", "other", "").icon, "view-grid-symbolic");
        let mut old = tab_for("w", attach_argv("w"), "tmux", "other", "");
        old.icon = "utilities-terminal-symbolic".into();
        fix_tmux_icon(&mut old);
        assert_eq!(old.icon, "view-grid-symbolic");
        // a shell tab, or a tmux started some other way, keeps its icon
        let mut sh = tab_for("s", vec!["/bin/bash".into()], "tmux", "other", "");
        sh.icon = "utilities-terminal-symbolic".into();
        fix_tmux_icon(&mut sh);
        assert_eq!(sh.icon, "utilities-terminal-symbolic");
        let mut other = tab_for("t", attach_argv("t"), "~/x", "other", "");
        other.icon = "utilities-terminal-symbolic".into();
        fix_tmux_icon(&mut other);
        assert_eq!(other.icon, "utilities-terminal-symbolic");
    }

    #[test]
    fn hosted_tmux_tabs_get_ai_and_connect_chrome() {
        let shown = |t: &SavedTab| (t.icon.clone(), t.label.clone(), t.sub.clone());
        let s = |a: &str, b: &str, c: &str| (a.to_string(), b.to_string(), c.to_string());
        // a generic tmux tab on an ai-* session: AI tmux icon, the CLI as name
        let mut a = tab_for("ai-claude-proj-1", attach_argv("ai-claude-proj-1"), "", "other", "");
        normalize_hosted(&mut a);
        assert_eq!(shown(&a), s("tabit-ai-tmux", "claude", "tmux"));
        // a name and sub of its own stay
        let mut a2 = tab_for("mine", attach_argv("ai-claude-proj-1"), "~/p", "other", "");
        normalize_hosted(&mut a2);
        assert_eq!(shown(&a2), s("tabit-ai-tmux", "mine", "~/p"));
        // conn-*: Connect tmux icon, the SN upper case
        let mut c = tab_for("conn-ab12", attach_argv("conn-ab12"), "", "other", "");
        normalize_hosted(&mut c);
        assert_eq!(shown(&c), s("tabit-connect-tmux", "AB12 (connect)", "tmux"));
        // restored with the plain Connect icon
        let mut c2 = tab_for("AB12 (connect)", attach_argv("conn-ab12"), "cloud (prod)", "other", "");
        c2.icon = crate::serial::ICON_CONNECT.into();
        normalize_hosted(&mut c2);
        assert_eq!(shown(&c2), s("tabit-connect-tmux", "AB12 (connect)", "cloud (prod)"));
        // Connect in tmux: the " [tmux]" tag goes
        let mut c3 = tab_for("AB12 (connect)", attach_argv("conn-ab12"), "cloud (prod) [tmux]", "connect", "");
        normalize_hosted(&mut c3);
        assert_eq!(shown(&c3), s("tabit-connect-tmux", "AB12 (connect)", "cloud (prod)"));
        // an AI tab with the tag gets the AI tmux icon
        let mut ai = tab_for("claude", vec!["claude".into()], "~/p [tmux]", "other", "");
        ai.icon = "tabit-ai".into();
        normalize_hosted(&mut ai);
        assert_eq!(shown(&ai), s("tabit-ai-tmux", "claude", "~/p"));
        // other sessions and plain tabs keep what they have
        let mut w = tab_for("work", attach_argv("work"), "tmux", "other", "");
        normalize_hosted(&mut w);
        assert_eq!(shown(&w), s(ICON_TMUX, "work", "tmux"));
        let mut sh = tab_for("shell", vec!["/bin/bash".into()], "", "other", "");
        sh.icon = "utilities-terminal-symbolic".into();
        normalize_hosted(&mut sh);
        assert_eq!(shown(&sh), s("utilities-terminal-symbolic", "shell", ""));
    }

    #[test]
    fn attaching_an_ai_session_runs_the_agent_in_its_folder() {
        let dir = std::env::temp_dir().to_string_lossy().into_owned();
        let t = ai_attach_tab("claude", "ai-claude-tmp-1", &dir, false);
        assert_eq!((t.icon.as_str(), t.label.as_str(), t.cwd.as_str()), ("tabit-ai-tmux", "claude", dir.as_str()));
        let (inner, sess) = crate::ai_launch::ai_tmux_unwrap(&t.argv);
        assert_eq!(sess.as_deref(), Some("ai-claude-tmp-1"));
        assert!(inner[2].contains("claude"), "{inner:?}");
        assert_eq!(t.sub, crate::ai_dialog::ai_sub(&dir, "claude"));
        // the folder is gone: home, as Python
        let home = expand_tilde("~");
        let g = ai_attach_tab("", "ai-codex-x-1", "/no/such/dir", false);
        assert_eq!((g.label.as_str(), g.cwd.as_str()), ("codex", home.as_str()));
        // Create with a typed ai-* name: that name as label, in home
        let c = ai_attach_tab("ai-claude-new", "ai-claude-new", "", false);
        assert_eq!((c.label.as_str(), c.cwd.as_str(), c.icon.as_str()), ("ai-claude-new", home.as_str(), "tabit-ai-tmux"));
        // and add_tab leaves it as it is
        let mut n = t.clone();
        normalize_hosted(&mut n);
        assert_eq!(n.to_json_value(), t.to_json_value());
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
    fn plus_tmux_lists_ai_from_both_servers_and_the_users_own() {
        let l = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let tabit = l(&["ai-new\t/p/tabit\t0", "ai-both\t/p/tabit\t0", "stray\t/p/tabit\t0"]);
        let default = l(&["ai-old\t/p/default\t0", "ai-both\t/p/default\t1", "work\t/p/default\t0", "conn-sn1\t/p/default\t0"]);
        let rows = parse_sessions(&plus_tmux_lines(&tabit, &default));
        let got: Vec<(&str, &str)> = rows.iter().map(|r| (r.name.as_str(), r.path.as_str())).collect();
        assert_eq!(got, [("ai-new", "/p/tabit"), ("ai-both", "/p/tabit"), ("ai-old", "/p/default"), ("work", "/p/default"), ("conn-sn1", "/p/default")]);
        // one server down still lists the other
        assert_eq!(parse_sessions(&plus_tmux_lines(&[], &default[..1])).len(), 1);
        assert_eq!(parse_sessions(&plus_tmux_lines(&tabit, &[])).len(), 2);
    }

    #[test]
    fn tmux_commands_use_exact_targets() {
        assert_eq!(attach_argv("w"), ["tmux", "new-session", "-A", "-s", "w"]);
        assert_eq!(rename_args("work", "w2"), ["rename-session", "-t", "=work:", "w2"]);
        assert_eq!(kill_args("work"), ["kill-session", "-t", "=work:"]);
        assert_eq!(clean_name(" a.b:c "), "a_b_c");
    }

    #[test]
    fn a_rename_keeps_the_ai_prefix_as_it_was() {
        // the prefix picks the tmux server: losing or gaining it is refused
        assert!(rename_refusal("ai-claude-x-1", "work").unwrap().contains("keeps the ai- prefix"));
        assert!(rename_refusal("work", "ai-work").unwrap().contains("kept for AI sessions"));
        assert_eq!(rename_refusal("ai-claude-x-1", "ai-claude-y-1"), None);
        assert_eq!(rename_refusal("work", "work2"), None);
        // "ai" alone or "AI-" is no prefix, as tmux_sock sees it
        assert_eq!(rename_refusal("ai", "work"), None);
        assert!(rename_refusal("ai-x", "AI-x").is_some());
    }

    #[test]
    fn short_paths_follow_python() {
        let h = "/home/u";
        assert_eq!(short_path_in("/home/u", h), "~");
        assert_eq!(short_path_in("/home/u/src/p", h), "~/src/p");
        assert_eq!(short_path_in("/home/user2", h), "/home/user2");
        let long = "/home/u/a/very/long/folder/name/that/goes/on";
        let got = short_path_in(long, h);
        assert_eq!(got.chars().count(), 34);
        assert!(got.starts_with('\u{2026}') && got.ends_with("/that/goes/on"), "{got}");
        // 34 is kept whole; characters, not bytes, are counted
        let p34 = format!("/{}", "x".repeat(33));
        assert_eq!(short_path_in(&p34, h), p34);
        let cjk = format!("/{}", "台".repeat(40));
        assert_eq!(short_path_in(&cjk, h), format!("\u{2026}{}", "台".repeat(33)));
    }

    #[test]
    fn a_rename_points_the_tabs_at_the_new_name() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        // plain tmux: only the name after -s / -t
        let t = tab(&["tmux", "new-session", "-A", "-s", "work"]);
        assert_eq!(retarget_argv(&t, "work", "w2"), Some(s(&["tmux", "new-session", "-A", "-s", "w2"])));
        // another session, no name, or the same name: nothing
        assert_eq!(retarget_argv(&t, "other", "w2"), None);
        assert_eq!(retarget_argv(&t, "work", "work"), None);
        assert_eq!(retarget_argv(&t, "work", ""), None);
        // a wrapped AI tab is wrapped again on the new name
        let inner = s(&["/bin/sh", "-c", "cd /p || exit 1; exec claude"]);
        let ai = tab(&[]);
        let ai = SavedTab { argv: crate::ai_launch::ai_tmux_wrap(&inner, "ai-claude-p-1"), ..ai };
        let got = retarget_argv(&ai, "ai-claude-p-1", "mine").unwrap();
        assert_eq!(crate::ai_launch::ai_tmux_unwrap(&got), (inner.clone(), Some("mine".to_string())));
        // sh -c: each -s / -t target, quoted unless in quotes already
        let c = tab(&["/bin/sh", "-c", "tmux has-session -t =conn-ab: 2>/dev/null && exec tmux attach-session -t 'conn-ab' || exec tmux new -s conn-ab x"]);
        let got = retarget_argv(&c, "conn-ab", "my box").unwrap();
        assert_eq!(
            got[2],
            "tmux has-session -t ='my box': 2>/dev/null && exec tmux attach-session -t 'my box' || exec tmux new -s 'my box' x"
        );
        // a longer name that starts with the old one stays
        assert_eq!(swap_tmux_target("tmux attach -t work2", "work", "w"), "tmux attach -t work2");
        assert_eq!(swap_tmux_target("tmux attach -t work", "work", "w"), "tmux attach -t w");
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
