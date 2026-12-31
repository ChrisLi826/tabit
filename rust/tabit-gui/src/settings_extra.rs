//! Settings that `settings_dialog.rs` adds to its pages (Python's
//! settings dialog): tab list position, theme preview, notification
//! urgency, +AI defaults, "open in the current tab's folder", the local
//! link, the uploads section and Release Notes. Also the hourly uploads
//! clean (Python `_uploads_tick`).

use libc::c_void;
use serde_json::{json, Map, Value};
use std::path::Path;
#[cfg(not(target_os = "macos"))]
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use tabit_core::lang::{tr, trf};
use tabit_core::config::{config_dir, load_settings, share_dir};
use tabit_vte::events::{connect_void, idle_add, timeout_add};
use tabit_vte::gtk::{
    add_class, cstr, gtk_box_new, gtk_box_pack_start, gtk_button_new_with_label, gtk_check_button_new_with_label,
    gtk_combo_box_set_active_id, gtk_combo_box_text_append, gtk_combo_box_text_new,
    gtk_dialog_add_button, gtk_dialog_get_content_area, gtk_dialog_new, gtk_dialog_run, gtk_label_new,
    gtk_label_set_text, gtk_scrolled_window_new, gtk_scrolled_window_set_policy,
    gtk_toggle_button_get_active, gtk_toggle_button_set_active, gtk_widget_destroy, gtk_widget_set_sensitive,
    gtk_widget_set_tooltip_text, gtk_widget_show_all, gtk_window_set_default_size,
    gtk_window_set_modal, gtk_window_set_title, gtk_window_set_transient_for, GTK_ORIENTATION_HORIZONTAL,
    GTK_POLICY_AUTOMATIC, GTK_POLICY_NEVER, GTK_RESPONSE_CANCEL,
};

extern "C" {
    fn gtk_label_set_line_wrap(label: *mut c_void, wrap: libc::c_int);
    fn gtk_label_set_selectable(label: *mut c_void, on: libc::c_int);
    fn gtk_clipboard_get(selection: *mut c_void) -> *mut c_void;
    fn gtk_clipboard_set_text(cb: *mut c_void, text: *const libc::c_char, len: libc::c_int);
    fn gdk_atom_intern(name: *const libc::c_char, only_if_exists: libc::c_int) -> *mut c_void;
}

static CLEANING: AtomicBool = AtomicBool::new(false);

/// Python `_keep_days`: a whole number 1..3650, else 30.
pub fn keep_days(s: &serde_json::Map<String, serde_json::Value>) -> u64 {
    match s.get("uploads_keep_days").and_then(|v| v.as_u64()) {
        Some(d) if (1..=3650).contains(&d) && s["uploads_keep_days"].is_u64() => d,
        _ => 30,
    }
}

/// Python `_uploads_tick`: when Settings > Remote says so, delete
/// uploads older than the days kept, on a thread of its own.
pub fn uploads_tick() {
    let s = load_settings(&config_dir().join("settings.json"));
    if s.get("uploads_auto_clean").and_then(|v| v.as_bool()) != Some(true) {
        return;
    }
    if CLEANING.swap(true, Ordering::SeqCst) {
        return;
    }
    let days = keep_days(&s);
    std::thread::spawn(move || {
        let (files, _, _) = crate::settings_dialog::uploads_clean(&share_dir().join("uploads"), days);
        if files > 0 {
            eprintln!("[uploads] deleted {files} files older than {days} days");
        }
        CLEANING.store(false, Ordering::SeqCst);
    });
}

/// 20 seconds after start, then hourly (Python).
pub fn start_uploads_timer() {
    timeout_add(20_000, || {
        uploads_tick();
        false
    });
    timeout_add(3_600_000, || {
        uploads_tick();
        true
    });
}

/// Python `_size_label`: 1536 -> "1.5 KB".
pub fn size_label(b: u64) -> String {
    for (unit, n) in [("GB", 1u64 << 30), ("MB", 1 << 20), ("KB", 1 << 10)] {
        if b >= n {
            return format!("{:.1} {unit}", b as f64 / n as f64);
        }
    }
    format!("{b} B")
}

/// Python `uploads_usage`: (bytes, files, day folders).
pub fn uploads_usage(root: &Path) -> (u64, u64, u64) {
    fn walk(p: &Path, files: &mut u64, bytes: &mut u64) {
        let Ok(rd) = std::fs::read_dir(p) else { return };
        for e in rd.flatten() {
            let Ok(md) = e.metadata() else { continue };
            if md.is_dir() {
                walk(&e.path(), files, bytes);
            } else {
                *files += 1;
                *bytes += md.len();
            }
        }
    }
    let (mut files, mut bytes, mut days) = (0, 0, 0);
    if let Ok(rd) = std::fs::read_dir(root) {
        for e in rd.flatten() {
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                days += 1;
                walk(&e.path(), &mut files, &mut bytes);
            }
        }
    }
    (bytes, files, days)
}

fn uploads_text(root: &Path) -> String {
    let (b, f, d) = uploads_usage(root);
    trf(format!(
        "Uploads from the pages and Nearby: {} in {f} files, {d} days (~/.local/share/tabit/uploads)",
        size_label(b)
    ))
}

/// Put text on the clipboard.
pub fn copy_text(text: &str) {
    unsafe {
        let cb = gtk_clipboard_get(gdk_atom_intern(c"CLIPBOARD".as_ptr(), 0));
        if !cb.is_null() {
            gtk_clipboard_set_text(cb, cstr(text).as_ptr(), -1);
        }
    }
}

/// This computer's own link with its key (Python `_local_url`), when the
/// web server runs.
pub fn local_url() -> Option<String> {
    let app = crate::chrome::app_rc()?;
    let b = app.try_borrow().ok()?;
    let port = b.server.as_ref()?.local_port?;
    let key = crate::settings_dialog::ensure_local_key_file(&b.cfg_dir.join("remote-local-key"))?;
    Some(format!("http://127.0.0.1:{port}/?key={key}"))
}

/// Python `_notify_urgency_name`: critical | normal | low.
pub fn urgency_name(v: Option<&Value>) -> &'static str {
    match v.and_then(|v| v.as_str()).map(str::to_ascii_lowercase).as_deref() {
        Some("normal") => "normal",
        Some("low") => "low",
        _ => "critical",
    }
}

/// Python: left | right | center, anything else is left.
pub fn sidebar_position(v: Option<&Value>) -> &'static str {
    match v.and_then(|v| v.as_str()) {
        Some("right") => "right",
        Some("center") => "center",
        _ => "left",
    }
}

/// A check button with a tooltip (Python `Gtk.CheckButton` + tip).
pub fn check(label: &str, tip: &str, on: bool) -> *mut c_void {
    let c = unsafe { gtk_check_button_new_with_label(cstr(label).as_ptr()) };
    unsafe {
        gtk_toggle_button_set_active(c, i32::from(on));
        gtk_widget_set_tooltip_text(c, cstr(tip).as_ptr());
    }
    c
}

/// A choice list with ids (Python `ComboBoxText.append(id, text)`).
pub fn combo(opts: &[(&str, &str)], cur: &str, tip: &str) -> *mut c_void {
    let cb = unsafe { gtk_combo_box_text_new() };
    for (id, text) in opts {
        unsafe { gtk_combo_box_text_append(cb, cstr(id).as_ptr(), cstr(text).as_ptr()) };
    }
    unsafe {
        if gtk_combo_box_set_active_id(cb, cstr(cur).as_ptr()) == 0 {
            gtk_combo_box_set_active(cb, 0);
        }
        if !tip.is_empty() {
            gtk_widget_set_tooltip_text(cb, cstr(tip).as_ptr());
        }
    }
    cb
}

/// Python's settings rows: a box (spacing 8) with the label on the left
/// and `w` after it, stretched when `expand`.
pub fn hrow(label: &str, w: *mut c_void, expand: bool) -> *mut c_void {
    let row = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 8) };
    unsafe {
        gtk_box_pack_start(row, crate::ui_util::label_left(label), 0, 0, 0);
        gtk_box_pack_start(row, w, i32::from(expand), i32::from(expand), 0);
    }
    row
}

/// Python `make_custom_spin`: a linked [− n +]. Typing keeps digits only;
/// the range is settled on leaving the field, Enter, or a −/+ press.
/// `changed` runs after each change. Returns (the box, its entry).
pub fn custom_spin(initial: i64, min: i64, max: i64, width: i32, changed: std::rc::Rc<dyn Fn()>) -> (*mut c_void, *mut c_void) {
    let b = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 0) };
    add_class(b, "linked");
    let dec = unsafe { gtk_button_new_with_label(cstr("\u{2212}").as_ptr()) };
    let inc = unsafe { gtk_button_new_with_label(cstr("+").as_ptr()) };
    let e = unsafe { tabit_vte::gtk::gtk_entry_new() };
    unsafe {
        tabit_vte::gtk::gtk_entry_set_text(e, cstr(&initial.to_string()).as_ptr());
        crate::ui_util::ffi::gtk_entry_set_width_chars(e, width);
        gtk_entry_set_alignment(e, 0.5);
        gtk_box_pack_start(b, dec, 0, 0, 0);
        gtk_box_pack_start(b, e, 0, 0, 0);
        gtk_box_pack_start(b, inc, 0, 0, 0);
    }
    {
        let c = std::rc::Rc::clone(&changed);
        connect_void(e, "changed", move || {
            let t = unsafe { tabit_vte::gtk::ptr_to_string(tabit_vte::gtk::gtk_entry_get_text(e)) };
            let clean: String = t.trim().chars().filter(|ch| ch.is_ascii_digit()).collect();
            if clean != t {
                unsafe { tabit_vte::gtk::gtk_entry_set_text(e, cstr(&clean).as_ptr()) };
                return; // the set fires "changed" again
            }
            c();
        });
    }
    let commit = move || {
        let v = spin_value(e, initial, min, max);
        unsafe { tabit_vte::gtk::gtk_entry_set_text(e, cstr(&v.to_string()).as_ptr()) };
    };
    connect_void(e, "activate", commit);
    tabit_vte::events::connect_event(e, "focus-out-event", move |_| {
        commit();
        false
    });
    for (btn, step) in [(dec, -1i64), (inc, 1)] {
        connect_void(btn, "clicked", move || {
            let v = (spin_value(e, initial, min, max) + step).clamp(min, max);
            unsafe { tabit_vte::gtk::gtk_entry_set_text(e, cstr(&v.to_string()).as_ptr()) };
        });
    }
    (b, e)
}

/// The value of a `custom_spin` entry, in range (`initial` when empty).
pub fn spin_value(e: *mut c_void, initial: i64, min: i64, max: i64) -> i64 {
    let t = unsafe { tabit_vte::gtk::ptr_to_string(tabit_vte::gtk::gtk_entry_get_text(e)) };
    t.trim().parse::<i64>().unwrap_or(initial).clamp(min, max)
}

/// The monospace font families on this system, sorted (Python lists
/// them from the window's Pango context).
pub fn mono_fonts(widget: *mut c_void) -> Vec<String> {
    let mut out = Vec::new();
    unsafe {
        let ctx = gtk_widget_get_pango_context(widget);
        if !ctx.is_null() {
            let mut fams: *mut *mut c_void = std::ptr::null_mut();
            let mut n: libc::c_int = 0;
            pango_context_list_families(ctx, &mut fams, &mut n);
            for i in 0..n.max(0) as usize {
                let f = *fams.add(i);
                if pango_font_family_is_monospace(f) != 0 {
                    out.push(tabit_vte::gtk::ptr_to_string(pango_font_family_get_name(f)));
                }
            }
            if !fams.is_null() {
                g_free(fams as *mut c_void);
            }
        }
    }
    if out.is_empty() {
        out = ["Monospace", "Courier New", "DejaVu Sans Mono", "Liberation Mono"].iter().map(|s| s.to_string()).collect();
    }
    out.sort();
    out
}

/// Show `w` in font `family` at `size` pt (Python `override_font`).
pub fn set_widget_font(w: *mut c_void, family: &str, size: i64) {
    unsafe {
        let d = pango_font_description_from_string(cstr(&format!("{family} {size}")).as_ptr());
        gtk_widget_override_font(w, d);
        pango_font_description_free(d);
    }
}

extern "C" {
    fn gtk_label_set_yalign(l: *mut c_void, y: libc::c_float);
    fn gtk_scrolled_window_set_min_content_width(sw: *mut c_void, w: libc::c_int);
    fn gtk_combo_box_set_active(cb: *mut c_void, i: libc::c_int);
    fn gtk_entry_set_alignment(e: *mut c_void, x: libc::c_float);
    fn gtk_widget_get_pango_context(w: *mut c_void) -> *mut c_void;
    fn pango_context_list_families(ctx: *mut c_void, fams: *mut *mut *mut c_void, n: *mut libc::c_int);
    fn pango_font_family_is_monospace(f: *mut c_void) -> libc::c_int;
    fn pango_font_family_get_name(f: *mut c_void) -> *const libc::c_char;
    fn pango_font_description_from_string(s: *const libc::c_char) -> *mut c_void;
    fn pango_font_description_free(d: *mut c_void);
    fn gtk_widget_override_font(w: *mut c_void, d: *mut c_void);
    fn g_free(p: *mut c_void);
}

/// Preview a theme on the open window (Python "Preview Theme" through
/// `_apply_theme` and `_apply_editor_font`): the CSS, the terminal colors,
/// and the note font. Cancel calls it again with the saved values.
pub fn preview_theme(key: &str, ui_sz: i32, note_font: &str, note_sz: i64) {
    if key.is_empty() {
        return;
    }
    if let Some(app) = crate::chrome::app_rc() {
        if let Ok(b) = app.try_borrow() {
            tabit_vte::gtk::load_css(b.css_provider, &crate::theme::build_theme_css(key, ui_sz));
            crate::chrome::prefer_dark_theme(!crate::theme::get_theme(key).is_light());
            b.recolor_terminals(key);
            for np in b.open_notes() {
                np.apply_theme();
            }
            b.apply_note_font(note_font, note_sz);
        }
    }
}

/// This computer's own link (Python `local_link`): "On this computer:" and
/// the address without its key, with a copy button that copies the key too.
pub fn local_link_row() -> Option<*mut c_void> {
    let url = local_url()?;
    let row = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 4) };
    crate::ui_util::set_margin(row, 0);
    unsafe { crate::ui_util::ffi::gtk_widget_set_margin_start(row, 22) };
    let shown = url.split('?').next().unwrap_or(&url).to_string();
    let l = crate::ui_util::label_left("");
    let esc = |t: &str| t.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
    unsafe {
        crate::ui_util::ffi::gtk_label_set_markup(l, cstr(&trf(format!("On this computer: <a href=\"{}\">{}</a>", esc(&url), esc(&shown)))).as_ptr());
        gtk_label_set_line_wrap(l, 1);
        crate::ui_util::ffi::gtk_label_set_max_width_chars(l, 52);
        gtk_widget_set_tooltip_text(l, cstr(tr("Works without Tailscale. The link carries a key; the browser keeps it after the first open.")).as_ptr());
        gtk_box_pack_start(row, l, 0, 0, 0);
    }
    // the browser gets a key for one use: its command line is no secret
    tabit_vte::events::connect_event(l, "activate-link", |_| {
        crate::remote_setup::on_app(|app| app.open_page(""));
        true
    });
    let copy = crate::ui_util::copy_name_button(&url);
    unsafe { gtk_box_pack_start(row, copy, 0, 0, 0) };
    Some(row)
}

/// Whether `now` (what the dialog says) changes anything in `saved`.
/// 12 and 12.0 are the same number.
pub fn settings_differ(saved: &Map<String, Value>, now: &Map<String, Value>) -> bool {
    now.iter().any(|(k, v)| match (saved.get(k), v) {
        (Some(a), b) if a.is_number() && b.is_number() => a.as_f64() != b.as_f64(),
        (Some(a), b) => a != b,
        // no such key and no default: "off" is no change
        (None, b) => *b != Value::Bool(false),
    })
}

/// Before a Save that turns the hourly clean on, or makes it keep less: it
/// starts at once, so say what goes. True: go on.
pub fn ok_to_clean(dlg: *mut c_void, saved: &Map<String, Value>, now: &Map<String, Value>) -> bool {
    let on = |m: &Map<String, Value>| m.get("uploads_auto_clean").and_then(|v| v.as_bool()) == Some(true);
    let days = keep_days(now);
    if !on(now) || (on(saved) && days >= keep_days(saved)) {
        return true;
    }
    let (files, bytes) = crate::settings_dialog::uploads_old(&share_dir().join("uploads"), days);
    files == 0
        || crate::ui_util::settings_confirm(
            dlg,
            tr("Delete uploads"),
            &trf(format!(
                "Delete {files} files ({}) now?\nThey are older than {days} days. From then on tabit deletes such files every hour. \
                 Chats that show them can no longer open them.",
                size_label(bytes)
            )),
            tr("Delete them"),
        )
}

/// "Start tabit when I log in": a desktop entry of its own name, as
/// install.sh deletes `autostart/tabit.desktop` (left by tabit 1). The file
/// is the setting: the desktop's own tool can switch it off too.
#[cfg(not(target_os = "macos"))]
fn autostart_file() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute());
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    base.unwrap_or_else(|| home.join(".config")).join("autostart/tabit-login.desktop")
}

pub fn autostart_on() -> bool {
    #[cfg(target_os = "macos")]
    return crate::mac::starts_at_login();
    #[cfg(not(target_os = "macos"))]
    std::fs::read_to_string(autostart_file()).is_ok_and(|s| autostart_says_on(&s))
}

#[cfg(any(not(target_os = "macos"), test))]
fn autostart_says_on(entry: &str) -> bool {
    !entry.lines().any(|l| matches!(l.trim(), "Hidden=true" | "X-GNOME-Autostart-enabled=false"))
}

#[cfg(target_os = "macos")]
pub fn set_autostart(on: bool) -> Result<(), String> {
    crate::mac::set_start_at_login(on)
}

#[cfg(not(target_os = "macos"))]
pub fn set_autostart(on: bool) -> Result<(), String> {
    let file = autostart_file();
    if !on {
        return match std::fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        };
    }
    // the installed tabit; else the one that runs (its name ends in
    // " (deleted)" after an update)
    let installed = std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/bin/tabit")).filter(|p| p.is_file());
    let exe = match installed {
        Some(p) => p,
        None => std::env::current_exe().map_err(|e| e.to_string())?,
    };
    let entry = autostart_entry(exe.to_string_lossy().trim_end_matches(" (deleted)"));
    if let Some(d) = file.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    std::fs::write(&file, entry).map_err(|e| e.to_string())
}

#[cfg(any(not(target_os = "macos"), test))]
fn autostart_entry(exe: &str) -> String {
    // the entry's own quoting: a path with a space or a sign stays one word
    let mut quoted = String::new();
    for c in exe.chars() {
        match c {
            // the quoting's backslash, itself escaped for the key file
            '"' | '`' | '$' => quoted.extend(['\\', '\\', c]),
            '\\' => quoted.push_str("\\\\\\\\"),
            '%' => quoted.push_str("%%"),
            _ => quoted.push(c),
        }
    }
    format!(
        "[Desktop Entry]\nType=Application\nName=tabit\nComment=Start tabit at login (tabit Settings > Remote)\n\
         Exec=\"{quoted}\"\nIcon=tabit\nX-GNOME-Autostart-enabled=true\n"
    )
}

/// The height of the screen `win` is on, without the panels.
pub fn screen_room(win: *mut c_void) -> i32 {
    #[repr(C)]
    #[derive(Default)]
    struct Rect {
        x: i32,
        y: i32,
        w: i32,
        h: i32,
    }
    extern "C" {
        fn gdk_display_get_default() -> *mut c_void;
        fn gdk_display_get_monitor_at_window(d: *mut c_void, w: *mut c_void) -> *mut c_void;
        fn gdk_monitor_get_workarea(m: *mut c_void, r: *mut Rect);
        fn gtk_widget_get_window(w: *mut c_void) -> *mut c_void;
    }
    let mut r = Rect::default();
    unsafe {
        let gw = if win.is_null() { win } else { gtk_widget_get_window(win) };
        if !gw.is_null() {
            let m = gdk_display_get_monitor_at_window(gdk_display_get_default(), gw);
            if !m.is_null() {
                gdk_monitor_get_workarea(m, &mut r);
            }
        }
    }
    if r.h > 0 {
        r.h
    } else {
        768
    }
}

/// The uploads part of the Remote page (Python `up_lbl` / `up_row`): the
/// folder's size, the hourly clean with its days, and "Delete them now".
pub struct Uploads {
    pub lbl: *mut c_void,
    pub row: *mut c_void,
    up_auto: *mut c_void,
    up_days: *mut c_void,
    keep: i64,
}

impl Uploads {
    pub fn build(cur: &Map<String, Value>, dlg: *mut c_void) -> Self {
        let root = share_dir().join("uploads");
        let up_lbl = crate::ui_util::label_left(&uploads_text(&root));
        unsafe {
            gtk_label_set_line_wrap(up_lbl, 1);
            crate::ui_util::ffi::gtk_label_set_max_width_chars(up_lbl, 60);
        }
        let up_row = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6) };
        let up_auto = check(
            tr("Every hour, delete files older than"),
            tr("Chats that show a deleted file can no longer open it. Applies after Save."),
            cur.get("uploads_auto_clean").and_then(|v| v.as_bool()).unwrap_or(false),
        );
        let keep = keep_days(cur) as i64;
        let (up_spin, up_days) = custom_spin(keep, 1, 3650, 5, std::rc::Rc::new(|| {}));
        let up_now = unsafe { gtk_button_new_with_label(cstr(tr("Delete them now")).as_ptr()) };
        unsafe {
            gtk_widget_set_tooltip_text(up_now, cstr(tr("Delete the files older than these days now")).as_ptr());
            gtk_box_pack_start(up_row, up_auto, 0, 0, 0);
            gtk_box_pack_start(up_row, up_spin, 0, 0, 0);
            gtk_box_pack_start(up_row, gtk_label_new(cstr(tr("days")).as_ptr()), 0, 0, 0);
            gtk_box_pack_start(up_row, up_now, 0, 0, 12);
        }
        let (lbl_a, now_a) = (up_lbl as usize, up_now as usize);
        set_dialog_alive(lbl_a, true);
        connect_void(up_now, "clicked", move || {
            let days = spin_value(up_days, keep, 1, 3650) as u64;
            unsafe { tabit_vte::gtk::gtk_entry_set_text(up_days, cstr(&days.to_string()).as_ptr()) };
            if !crate::ui_util::settings_confirm(
                dlg,
                tr("Delete uploads"),
                &trf(format!("Delete uploads older than {days} days now?\nChats that show them can no longer open them.")),
                tr("OK"),
            ) {
                return;
            }
            unsafe { gtk_widget_set_sensitive(now_a as *mut c_void, 0) };
            std::thread::spawn(move || {
                let root = share_dir().join("uploads");
                let (files, bytes, _) = crate::settings_dialog::uploads_clean(&root, days);
                let text = uploads_text(&root)
                    + &if files > 0 {
                        trf(format!("\nDeleted {files} files ({}).", size_label(bytes)))
                    } else {
                        trf(format!("\nNothing older than {days} days."))
                    };
                idle_add(move || {
                    // the dialog may be gone: only touch it while it lives
                    if crate::settings_extra::dialog_alive(lbl_a) {
                        unsafe {
                            gtk_label_set_text(lbl_a as *mut c_void, cstr(&text).as_ptr());
                            gtk_widget_set_sensitive(now_a as *mut c_void, 1);
                        }
                    }
                });
            });
        });
        Uploads { lbl: up_lbl, row: up_row, up_auto, up_days, keep }
    }

    /// The dialog is closing: late worker results must not draw on it.
    pub fn close(&self) {
        set_dialog_alive(self.lbl as usize, false);
    }

    pub fn collect(&self, patch: &mut Map<String, Value>) {
        patch.insert("uploads_auto_clean".into(), json!(unsafe { gtk_toggle_button_get_active(self.up_auto) } != 0));
        patch.insert("uploads_keep_days".into(), json!(spin_value(self.up_days, self.keep, 1, 3650)));
    }
}

thread_local! {
    /// Labels of the settings dialog now open (worker results check it).
    static LIVE: std::cell::RefCell<std::collections::HashSet<usize>> = std::cell::RefCell::new(Default::default());
}

/// Mark a widget as part of the open dialog (`true`) or gone (`false`).
pub fn set_dialog_alive(w: usize, alive: bool) {
    LIVE.with(|l| {
        if alive {
            l.borrow_mut().insert(w);
        } else {
            l.borrow_mut().remove(&w);
        }
    });
}

pub fn dialog_alive(w: usize) -> bool {
    LIVE.with(|l| l.borrow().contains(&w))
}

/// Python `_show_release_notes_dialog`: a big bold head, then the notes in
/// a framed scroll area, selectable, from the top.
pub fn show_release_notes(parent: *mut c_void, title: &str, body: &str) {
    use crate::ui_util::ffi as uf;
    let dlg = unsafe { gtk_dialog_new() };
    unsafe {
        gtk_window_set_title(dlg, cstr(&trf(format!("Release Notes \u{2014} {title}"))).as_ptr());
        gtk_window_set_transient_for(dlg, parent);
        gtk_window_set_modal(dlg, 1);
        gtk_window_set_default_size(dlg, 620, 440);
        gtk_dialog_add_button(dlg, cstr(tr("Close")).as_ptr(), GTK_RESPONSE_CANCEL);
        let area = gtk_dialog_get_content_area(dlg);
        uf::gtk_box_set_spacing(area, 10);
        crate::ui_util::set_margin(area, 14);
        let esc = |t: &str| t.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
        let head = crate::ui_util::label_left("");
        uf::gtk_label_set_markup(head, cstr(&format!("<big><b>{}</b></big>", trf(format!("Release Notes for {}", esc(title))))).as_ptr());
        gtk_box_pack_start(area, head, 0, 0, 0);
        let frame = tabit_vte::gtk::gtk_frame_new(std::ptr::null());
        let sc = gtk_scrolled_window_new(std::ptr::null_mut(), std::ptr::null_mut());
        gtk_scrolled_window_set_policy(sc, GTK_POLICY_NEVER, GTK_POLICY_AUTOMATIC);
        uf::gtk_scrolled_window_set_min_content_height(sc, 320);
        gtk_scrolled_window_set_min_content_width(sc, 580);
        let text = if body.trim().is_empty() { tr("No release notes provided.") } else { body };
        let lbl = crate::ui_util::label_left(text);
        gtk_label_set_yalign(lbl, 0.0);
        gtk_label_set_line_wrap(lbl, 1);
        gtk_label_set_selectable(lbl, 1);
        uf::gtk_widget_set_margin_top(lbl, 10);
        uf::gtk_widget_set_margin_bottom(lbl, 10);
        uf::gtk_widget_set_margin_start(lbl, 12);
        uf::gtk_widget_set_margin_end(lbl, 12);
        tabit_vte::gtk::gtk_container_add(sc, lbl);
        tabit_vte::gtk::gtk_container_add(frame, sc);
        gtk_box_pack_start(area, frame, 1, 1, 0);
        gtk_widget_show_all(dlg);
        gtk_dialog_run(dlg);
        gtk_widget_destroy(dlg);
    }
}

/// After Save (the app is free again): lay out the tab list and clean
/// uploads at once when that just turned on (Python).
pub fn after_save() {
    if let Some(app) = crate::chrome::app_rc() {
        if let Ok(mut m) = app.try_borrow_mut() {
            crate::chrome::apply_sidebar_layout(&mut m);
        }
    }
    uploads_tick();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_real_change_is_a_change() {
        let m = |v: Value| v.as_object().unwrap().clone();
        let saved = m(json!({"term_font_size": 12.0, "theme": "nord", "remote_send": true}));
        let same = m(json!({"term_font_size": 12, "theme": "nord", "remote_send": true, "never_saved": false}));
        assert!(!settings_differ(&saved, &same));
        for v in [json!({"term_font_size": 13}), json!({"theme": "x"}), json!({"remote_send": false}), json!({"never_saved": true})] {
            assert!(settings_differ(&saved, &m(v.clone())), "{v}");
        }
    }

    #[test]
    fn the_login_entry_quotes_its_path_and_can_be_switched_off() {
        let e = autostart_entry("/home/a b/50%/$x/tabit");
        assert!(e.contains("Exec=\"/home/a b/50%%/\\\\$x/tabit\"\n"), "{e}");
        // read back by GLib: \\\\ in the file is one backslash of the path
        assert!(autostart_entry("/a\\b").contains("Exec=\"/a\\\\\\\\b\"\n"));
        assert!(autostart_says_on(&e));
        // GNOME Tweaks and others switch an entry off in the file
        assert!(!autostart_says_on(&e.replace("enabled=true", "enabled=false")));
        assert!(!autostart_says_on(&format!("{e}Hidden=true\n")));
    }


    #[test]
    fn labels_and_choices_follow_python() {
        assert_eq!(size_label(1536), "1.5 KB");
        assert_eq!(size_label(10), "10 B");
        assert_eq!(size_label(3 << 30), "3.0 GB");
        assert_eq!(urgency_name(Some(&json!("LOW"))), "low");
        assert_eq!(urgency_name(Some(&json!("loud"))), "critical");
        assert_eq!(urgency_name(None), "critical");
        assert_eq!(sidebar_position(Some(&json!("center"))), "center");
        assert_eq!(sidebar_position(Some(&json!("top"))), "left");
    }

    #[test]
    fn uploads_usage_counts_day_folders() {
        let d = std::env::temp_dir().join(format!("tabit-up-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("2026-12-01")).unwrap();
        std::fs::write(d.join("2026-12-01").join("a"), b"12345").unwrap();
        std::fs::write(d.join("stray"), b"x").unwrap();
        assert_eq!(uploads_usage(&d), (5, 1, 1));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn keep_days_is_a_whole_number_in_range() {
        let m = |v: serde_json::Value| json!({ "uploads_keep_days": v }).as_object().unwrap().clone();
        assert_eq!(keep_days(&m(json!(7))), 7);
        assert_eq!(keep_days(&m(json!(0))), 30);
        assert_eq!(keep_days(&m(json!(4000))), 30);
        assert_eq!(keep_days(&m(json!(7.5))), 30);
        assert_eq!(keep_days(&m(json!("7"))), 30);
        assert_eq!(keep_days(&serde_json::Map::new()), 30);
    }
}
