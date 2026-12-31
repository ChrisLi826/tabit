//! Python's update dialogs: "Update Available" (or "Switch Version") after
//! a check finds another release, "Updating tabit..." with a log while it
//! installs, and the weekly check at startup.

use crate::remote_setup::markup_escape;
use crate::settings_dialog::{check_latest_for_channel, install_with_status, InstallGuard};
use crate::ui_util::ffi as uf;
use libc::{c_char, c_double, c_int, c_void};
use serde_json::{json, Map};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tabit_core::lang::{tr, trf};
use tabit_core::config::{config_dir, load_settings, save_settings};
use tabit_core::version::{
    normalize_update_channel, parse_release_version, version_label, ReleaseInfo, UpdateChannel,
};
use tabit_vte::events::{connect_int, idle_add};
use tabit_vte::gtk::{
    add_class, cstr, gtk_box_pack_start, gtk_button_new_with_label, gtk_container_add, gtk_dialog_add_button,
    gtk_dialog_get_content_area, gtk_dialog_new, gtk_frame_new, gtk_scrolled_window_new,
    gtk_scrolled_window_set_policy, gtk_text_buffer_get_insert, gtk_text_buffer_insert,
    gtk_text_buffer_place_cursor, gtk_text_view_get_buffer, gtk_text_view_new, gtk_text_view_set_editable,
    gtk_text_view_set_monospace, gtk_text_view_set_wrap_mode, gtk_widget_destroy, gtk_widget_set_no_show_all,
    gtk_widget_set_sensitive, gtk_widget_show, gtk_widget_show_all, gtk_window_set_default_size,
    gtk_window_set_modal, gtk_window_set_title, gtk_window_set_transient_for, show_message, GtkTextIter,
    GTK_MESSAGE_ERROR, GTK_MESSAGE_INFO, GTK_POLICY_AUTOMATIC, GTK_POLICY_NEVER, GTK_RESPONSE_CANCEL,
    GTK_RESPONSE_OK, GTK_WRAP_WORD_CHAR,
};

/// Python `_check_weekly_auto_update`: 604800 seconds.
pub const WEEK_SECS: f64 = 604_800.0;
const GTK_RESPONSE_CLOSE: c_int = -7;

/// What a check found, against the running version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// a newer release
    Newer,
    /// an older one (another channel): a switch or downgrade
    Switch,
    /// the same version
    Latest,
    /// no release on the channel
    NoRelease,
}

/// Compare the running `current` version with the release `tag`.
pub fn decide(current: &str, tag: &str) -> Outcome {
    if tag.trim().is_empty() {
        return Outcome::NoRelease;
    }
    match parse_release_version(tag).cmp(&parse_release_version(current)) {
        std::cmp::Ordering::Greater => Outcome::Newer,
        std::cmp::Ordering::Less => Outcome::Switch,
        std::cmp::Ordering::Equal => Outcome::Latest,
    }
}

/// What the check opens after it ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Show {
    UpdateDialog,
    SwitchDialog,
    /// "Already Up to Date"
    UpToDate,
    Nothing,
}

/// Python `_trigger_update_check`: a newer release always opens the update
/// dialog; the switch form and "Already Up to Date" come only from a click.
pub fn what_to_show(o: Outcome, manual: bool) -> Show {
    match o {
        Outcome::Newer => Show::UpdateDialog,
        Outcome::Switch if manual => Show::SwitchDialog,
        Outcome::Latest if manual => Show::UpToDate,
        _ => Show::Nothing,
    }
}

/// Python `ch.title()`.
pub fn channel_title(ch: UpdateChannel) -> &'static str {
    match ch {
        UpdateChannel::Stable => "Stable",
        UpdateChannel::Develop => "Develop",
        UpdateChannel::Python => "Python",
    }
}

/// The name of a release as the phone page shows it: its title, else its tag.
pub fn release_label(rel: &ReleaseInfo) -> String {
    let name = rel.name.trim();
    if name.is_empty() { rel.tag_name.clone() } else { name.to_string() }
}

/// The About status line after a check (Python's texts, without colors).
pub fn status_text(o: Outcome, ch: UpdateChannel, label: &str) -> String {
    let ch = channel_title(ch);
    match o {
        Outcome::Newer => trf(format!("New {ch} version {label} available!")),
        Outcome::Switch => trf(format!("{ch} version {label} available (switch/downgrade).")),
        Outcome::Latest => trf(format!("\u{2713} You are using the latest {ch} version.")),
        Outcome::NoRelease => trf(format!("No {ch} release found.")),
    }
}

/// The update dialog's title, heading (Pango markup) and OK button.
#[derive(Debug, PartialEq, Eq)]
pub struct DialogText {
    pub title: String,
    pub heading: String,
    pub button: String,
}

/// Python `_show_update_dialog`'s texts for `new_label` over `cur_label`.
pub fn dialog_text(ch: UpdateChannel, new_label: &str, cur_label: &str, switch: bool) -> DialogText {
    let (new_e, cur_e, ch) = (markup_escape(new_label), markup_escape(cur_label), channel_title(ch));
    if switch {
        DialogText {
            title: trf(format!("Switch Version \u{2014} {new_label}")),
            heading: format!(
                "<big><b>{}</b></big>\n{}",
                trf(format!("Switch tabit to the {ch} channel?")),
                trf(format!("Target version: <b>{new_e}</b> (Current: {cur_e})"))
            ),
            button: format!("\u{1f504} {}", tr("Switch Now")),
        }
    } else {
        DialogText {
            title: trf(format!("Update Available \u{2014} {new_label}")),
            heading: format!(
                "<big><b>{}</b></big>\n{}",
                trf(format!("A new {ch} version of tabit is available!")),
                trf(format!("New version: <b>{new_e}</b> (Current: {cur_e})"))
            ),
            button: format!("\u{1f680} {}", tr("Update Now")),
        }
    }
}

/// Python `_check_weekly_auto_update`: due when a week has passed since
/// `last` (seconds since 1970; 0 = never).
pub fn weekly_due(last: f64, now: f64) -> bool {
    now - last >= WEEK_SECS
}

/// One install progress line as the dialog shows it: bar fraction, bar
/// text and status markup. Python has two steps: get the release, then
/// install.sh.
pub fn progress_view(line: &str) -> (f64, String, String) {
    if line.starts_with("Running install.sh") {
        return (
            0.75,
            "75% - ./install.sh".to_string(),
            tr("<b>Step 2/2:</b> Installing\u{2026} (a password dialog may appear for apt)").to_string(),
        );
    }
    let (frac, short): (f64, &str) = if line.starts_with("Checking") {
        (0.5, tr("Checking"))
    } else if line.starts_with("Unpacking") {
        (0.6, tr("Unpacking"))
    } else {
        (0.35, tr("Downloading"))
    };
    let pct = (frac * 100.0).round() as i32;
    (frac, trf(format!("{pct}% - {short}")), trf(format!("<b>Step 1/2:</b> {}", markup_escape(line))))
}

/// What the dialogs tell the window that started them (GTK thread).
pub enum Event<'a> {
    /// a check ended: the status line and the release found, if any
    Checked { status: &'a str, found: Option<&'a (ReleaseInfo, Option<String>)> },
    /// an install ended with this line
    Installed(&'a str),
    /// "Restart tabit Now" was pressed while the owner is open
    Restart,
}

type Notify = Arc<dyn Fn(Event<'_>) + Send + Sync>;

/// The window the dialogs open on: the Settings dialog while `alive`, else
/// the main window. Plain data, so it can ride a worker thread.
#[derive(Clone)]
pub struct Owner {
    win: usize,
    alive: Arc<AtomicBool>,
    notify: Notify,
}

impl Owner {
    pub fn new(win: *mut c_void, alive: Arc<AtomicBool>, notify: Notify) -> Self {
        Owner { win: win as usize, alive, notify }
    }

    /// The weekly check: the main window, nothing to tell.
    fn main_window() -> Self {
        Owner { win: 0, alive: Arc::new(AtomicBool::new(false)), notify: Arc::new(|_| {}) }
    }

    fn open(&self) -> bool {
        self.win != 0 && self.alive.load(Ordering::Acquire)
    }

    /// GTK thread only.
    fn parent(&self) -> *mut c_void {
        if self.open() {
            self.win as *mut c_void
        } else {
            crate::app::main_window().unwrap_or(std::ptr::null_mut())
        }
    }

    /// GTK thread only. From Settings, its own restart (which keeps the
    /// chosen channel); else the main window's.
    fn restart(&self) {
        if self.open() {
            (self.notify)(Event::Restart);
        } else {
            crate::app::confirm_and_restart();
        }
    }
}

/// Python `_trigger_update_check`: ask GitHub on a worker thread, then
/// report to `owner` and open the dialog `what_to_show` picks.
pub fn check(owner: Owner, channel: String, manual: bool) {
    std::thread::spawn(move || {
        let res = check_latest_for_channel(&channel);
        idle_add(move || {
            let ch = normalize_update_channel(&channel);
            let found = match res {
                Ok(f) => f,
                Err(e) => {
                    (owner.notify)(Event::Checked { status: tr("Check failed (network error)."), found: None });
                    if manual {
                        show_message(owner.parent(), GTK_MESSAGE_ERROR, tr("Update Check Failed"), Some(&trf(&e)));
                    }
                    return;
                }
            };
            let current = tabit_core::version::APP_VERSION;
            let tag = found.as_ref().map(|(r, _)| r.tag_name.as_str()).unwrap_or("");
            let o = decide(current, tag);
            let label = found.as_ref().map(|(r, _)| release_label(r)).unwrap_or_default();
            (owner.notify)(Event::Checked { status: &status_text(o, ch, &label), found: found.as_ref() });
            let cur_label = version_label(current);
            match (what_to_show(o, manual), found) {
                (Show::UpdateDialog, Some((rel, asset))) => show_update_dialog(owner, rel, asset, ch, false),
                (Show::SwitchDialog, Some((rel, asset))) => show_update_dialog(owner, rel, asset, ch, true),
                (Show::UpToDate, _) => show_message(
                    owner.parent(),
                    GTK_MESSAGE_INFO,
                    tr("Already Up to Date"),
                    Some(&trf(format!(
                        "You are currently using {cur_label}, which matches the latest {} release.",
                        channel_title(ch)
                    ))),
                ),
                _ => {}
            }
        });
    });
}

/// Python `_check_weekly_auto_update`, at startup: at most once a week,
/// check without a click; only a newer release opens a dialog.
pub fn weekly_check() {
    let path = config_dir().join("settings.json");
    let s = load_settings(&path);
    if s.get("update_check").and_then(|v| v.as_bool()) == Some(false) {
        return; // turned off in Settings > About
    }
    let last = s.get("last_update_check_time").and_then(|v| v.as_f64()).unwrap_or(0.0);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
    if !weekly_due(last, now) {
        return;
    }
    // saved first, as Python does, so a failed check waits a week too
    let mut patch = Map::new();
    patch.insert("last_update_check_time".into(), json!(now));
    let _ = save_settings(&path, &patch);
    let ch = s.get("update_channel").and_then(|v| v.as_str()).unwrap_or("stable").to_string();
    check(Owner::main_window(), ch, false);
}

/// A release-notes box: a frame named `label` around a scrolled, wrapped,
/// selectable label.
unsafe fn notes_frame(label: &str, body: &str, min_h: c_int) -> *mut c_void {
    let frame = gtk_frame_new(cstr(label).as_ptr());
    let sc = gtk_scrolled_window_new(std::ptr::null_mut(), std::ptr::null_mut());
    gtk_scrolled_window_set_policy(sc, GTK_POLICY_NEVER, GTK_POLICY_AUTOMATIC);
    uf::gtk_scrolled_window_set_min_content_height(sc, min_h);
    gtk_scrolled_window_set_min_content_width(sc, 580);
    let lbl = crate::ui_util::label_left(body);
    gtk_label_set_yalign(lbl, 0.0);
    uf::gtk_label_set_line_wrap(lbl, 1);
    gtk_label_set_selectable(lbl, 1);
    uf::gtk_widget_set_margin_top(lbl, 10);
    uf::gtk_widget_set_margin_bottom(lbl, 10);
    uf::gtk_widget_set_margin_start(lbl, 12);
    uf::gtk_widget_set_margin_end(lbl, 12);
    gtk_container_add(sc, lbl);
    gtk_container_add(frame, sc);
    frame
}

/// A dialog in Python's style: title, size, content spacing 10 and margin
/// 14; modal over Settings only (Python `modal=bool(parent)`).
unsafe fn new_dialog(owner: &Owner, title: &str, w: c_int, h: c_int) -> (*mut c_void, *mut c_void) {
    let dlg = gtk_dialog_new();
    gtk_window_set_title(dlg, cstr(title).as_ptr());
    gtk_window_set_transient_for(dlg, owner.parent());
    gtk_window_set_modal(dlg, i32::from(owner.open()));
    gtk_window_set_default_size(dlg, w, h);
    let area = gtk_dialog_get_content_area(dlg);
    uf::gtk_box_set_spacing(area, 10);
    crate::ui_util::set_margin(area, 14);
    (dlg, area)
}

/// Python `_show_update_dialog`. Does not block: the install starts from
/// its response.
fn show_update_dialog(owner: Owner, rel: ReleaseInfo, asset: Option<String>, ch: UpdateChannel, switch: bool) {
    let text = dialog_text(ch, &release_label(&rel), &version_label(tabit_core::version::APP_VERSION), switch);
    unsafe {
        let (dlg, area) = new_dialog(&owner, &text.title, 620, 450);
        gtk_dialog_add_button(dlg, cstr(tr("Later")).as_ptr(), GTK_RESPONSE_CANCEL);
        gtk_dialog_add_button(dlg, cstr(&text.button).as_ptr(), GTK_RESPONSE_OK);
        gtk_dialog_set_default_response(dlg, GTK_RESPONSE_OK);
        let head = crate::ui_util::label_left("");
        uf::gtk_label_set_markup(head, cstr(&text.heading).as_ptr());
        gtk_box_pack_start(area, head, 0, 0, 0);
        if !rel.body.trim().is_empty() {
            gtk_box_pack_start(area, notes_frame(tr("Release Notes"), &rel.body, 260), 1, 1, 0);
        }
        let mut job = Some((owner, rel, asset));
        connect_int(dlg, "response", move |r| {
            gtk_widget_destroy(dlg);
            if r == GTK_RESPONSE_OK {
                if let Some((owner, rel, asset)) = job.take() {
                    perform_update(owner, rel, asset, ch);
                }
            }
        });
        gtk_widget_show_all(dlg);
    }
}

/// The progress dialog's widgets as plain addresses for the worker's
/// `idle_add` callbacks. Touch them only on the GTK thread and only while
/// `alive`: it turns false when the dialog is destroyed (Esc or the
/// window X close it even while the install runs).
#[derive(Clone)]
struct ProgressUi {
    alive: Arc<AtomicBool>,
    status: usize,
    bar: usize,
    view: usize,
    close: usize,
    restart: usize,
}

impl ProgressUi {
    fn live(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    /// GTK thread only.
    fn log(&self, msg: &str) {
        if !self.live() {
            return;
        }
        unsafe {
            let buf = gtk_text_view_get_buffer(self.view as *mut c_void);
            let mut end = GtkTextIter::default();
            gtk_text_buffer_get_end_iter(buf, &mut end);
            let line = format!("{msg}\n");
            gtk_text_buffer_insert(buf, &mut end, cstr(&line).as_ptr(), -1);
            gtk_text_buffer_get_end_iter(buf, &mut end);
            gtk_text_buffer_place_cursor(buf, &end);
            gtk_text_view_scroll_to_mark(self.view as *mut c_void, gtk_text_buffer_get_insert(buf), 0.0, 1, 0.0, 1.0);
        }
    }

    /// GTK thread only.
    fn show(&self, frac: f64, bar_text: &str, status_markup: &str) {
        if !self.live() {
            return;
        }
        unsafe {
            uf::gtk_label_set_markup(self.status as *mut c_void, cstr(status_markup).as_ptr());
            gtk_progress_bar_set_fraction(self.bar as *mut c_void, frac);
            gtk_progress_bar_set_text(self.bar as *mut c_void, cstr(bar_text).as_ptr());
        }
    }

    /// GTK thread only: the install ended.
    fn finish(&self, res: &Result<String, String>) {
        if !self.live() {
            return;
        }
        match res {
            Ok(msg) => {
                self.show(1.0, &trf("100% - Done"), &format!("<span color='{}'><b>{}</b></span>", crate::theme::ink("#9ece6a"), tr("\u{2713} Update Completed Successfully!")));
                self.log(msg);
                self.log(&format!("\n>>> {}", tr("Success! tabit has been updated to the latest version.")));
            }
            Err(e) => {
                let markup = format!("<span color='{}'><b>\u{274c} {}</b> {}</span>", crate::theme::ink("#f7768e"), tr("Update Failed:"), markup_escape(&trf(e)));
                unsafe { uf::gtk_label_set_markup(self.status as *mut c_void, cstr(&markup).as_ptr()) };
                self.log(&format!("\n[ERROR] {}", trf(e)));
            }
        }
        unsafe {
            gtk_widget_set_sensitive(self.close as *mut c_void, 1);
            if res.is_ok() {
                gtk_widget_show(self.restart as *mut c_void);
            }
        }
    }
}

/// Python `_perform_update`: the "Updating tabit..." dialog while the one
/// install path (`install_with_status`) runs on a worker thread.
fn perform_update(owner: Owner, rel: ReleaseInfo, asset: Option<String>, ch: UpdateChannel) {
    let Some(guard) = InstallGuard::try_start() else {
        show_message(owner.parent(), GTK_MESSAGE_INFO, tr("An update is already running."), None);
        return;
    };
    let ui = unsafe {
        let (dlg, area) = new_dialog(&owner, tr("Updating tabit..."), 540, 340);
        let head = crate::ui_util::label_left("");
        uf::gtk_label_set_markup(head, cstr(&format!("<big><b>{}</b></big>", tr("Updating tabit..."))).as_ptr());
        gtk_box_pack_start(area, head, 0, 0, 0);
        let status = crate::ui_util::label_left(tr("Initializing update..."));
        uf::gtk_label_set_line_wrap(status, 1);
        gtk_label_set_line_wrap_mode(status, PANGO_WRAP_WORD_CHAR);
        gtk_box_pack_start(area, status, 0, 0, 0);
        let bar = gtk_progress_bar_new();
        gtk_progress_bar_set_fraction(bar, 0.1);
        gtk_progress_bar_set_show_text(bar, 1);
        gtk_progress_bar_set_text(bar, cstr(&trf("10% - Initializing")).as_ptr());
        gtk_box_pack_start(area, bar, 0, 0, 0);
        let frame = gtk_frame_new(cstr(tr("Output Log")).as_ptr());
        let sc = gtk_scrolled_window_new(std::ptr::null_mut(), std::ptr::null_mut());
        gtk_scrolled_window_set_policy(sc, GTK_POLICY_AUTOMATIC, GTK_POLICY_AUTOMATIC);
        uf::gtk_scrolled_window_set_min_content_height(sc, 150);
        let view = gtk_text_view_new();
        gtk_text_view_set_editable(view, 0);
        gtk_text_view_set_cursor_visible(view, 0);
        gtk_text_view_set_monospace(view, 1);
        gtk_text_view_set_wrap_mode(view, GTK_WRAP_WORD_CHAR);
        gtk_container_add(sc, view);
        gtk_container_add(frame, sc);
        gtk_box_pack_start(area, frame, 1, 1, 0);
        let restart = gtk_button_new_with_label(cstr(&format!("\u{1f680} {}", tr("Restart tabit Now"))).as_ptr());
        add_class(restart, "suggested-action");
        gtk_widget_set_no_show_all(restart, 1);
        let close = gtk_button_new_with_label(cstr(tr("Close")).as_ptr());
        gtk_widget_set_sensitive(close, 0);
        gtk_dialog_add_action_widget(dlg, restart, GTK_RESPONSE_OK);
        gtk_dialog_add_action_widget(dlg, close, GTK_RESPONSE_CLOSE);
        let ui = ProgressUi {
            alive: Arc::new(AtomicBool::new(true)),
            status: status as usize,
            bar: bar as usize,
            view: view as usize,
            close: close as usize,
            restart: restart as usize,
        };
        let (alive, owner_r) = (Arc::clone(&ui.alive), owner.clone());
        connect_int(dlg, "response", move |r| {
            alive.store(false, Ordering::Release);
            gtk_widget_destroy(dlg);
            if r == GTK_RESPONSE_OK {
                owner_r.restart();
            }
        });
        gtk_widget_show_all(dlg);
        ui
    };
    std::thread::spawn(move || {
        let res = {
            // held until the install ends, then freed before the owner hears
            let _guard = guard;
            // after "Running install.sh..." the lines are the script's own
            // output: log only, the bar stays at step 2
            let in_script = std::cell::Cell::new(false);
            let log = |m: &str| {
                let step = (!in_script.get()).then(|| progress_view(m));
                in_script.set(in_script.get() || m.starts_with("Running install.sh"));
                let (ui, m) = (ui.clone(), m.to_string());
                idle_add(move || {
                    if let Some((frac, bar, status)) = step {
                        ui.show(frac, &bar, &status);
                    }
                    ui.log(&m);
                });
            };
            install_with_status(&rel, asset.as_deref(), ch, &log)
        };
        idle_add(move || {
            ui.finish(&res);
            let line = match &res {
                Ok(m) => m.clone(),
                Err(e) => trf(format!("Install failed: {e}")),
            };
            (owner.notify)(Event::Installed(&line));
        });
    });
}

const PANGO_WRAP_WORD_CHAR: c_int = 2;

extern "C" {
    fn gtk_dialog_set_default_response(d: *mut c_void, r: c_int);
    fn gtk_dialog_add_action_widget(d: *mut c_void, w: *mut c_void, r: c_int);
    fn gtk_label_set_yalign(l: *mut c_void, y: libc::c_float);
    fn gtk_label_set_selectable(l: *mut c_void, on: c_int);
    fn gtk_label_set_line_wrap_mode(l: *mut c_void, mode: c_int);
    fn gtk_scrolled_window_set_min_content_width(sw: *mut c_void, w: c_int);
    fn gtk_progress_bar_new() -> *mut c_void;
    fn gtk_progress_bar_set_fraction(b: *mut c_void, f: c_double);
    fn gtk_progress_bar_set_text(b: *mut c_void, t: *const c_char);
    fn gtk_progress_bar_set_show_text(b: *mut c_void, on: c_int);
    fn gtk_text_view_set_cursor_visible(tv: *mut c_void, on: c_int);
    fn gtk_text_view_scroll_to_mark(
        tv: *mut c_void,
        mark: *mut c_void,
        within_margin: c_double,
        use_align: c_int,
        xalign: c_double,
        yalign: c_double,
    );
    fn gtk_text_buffer_get_end_iter(buf: *mut c_void, iter: *mut GtkTextIter);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newer_switch_latest_and_none() {
        assert_eq!(decide("3.0.6", "v3.0.7"), Outcome::Newer);
        assert_eq!(decide("3.0.6", "v3.1.0-dev.1"), Outcome::Newer);
        assert_eq!(decide("3.0.6", "v2.5.0.2"), Outcome::Switch);
        assert_eq!(decide("3.0.6", "v3.0.6"), Outcome::Latest);
        assert_eq!(decide("3.0.6", ""), Outcome::NoRelease);
        // a click shows every answer; the weekly check only a newer release
        assert_eq!(what_to_show(Outcome::Newer, false), Show::UpdateDialog);
        assert_eq!(what_to_show(Outcome::Newer, true), Show::UpdateDialog);
        assert_eq!(what_to_show(Outcome::Switch, true), Show::SwitchDialog);
        assert_eq!(what_to_show(Outcome::Switch, false), Show::Nothing);
        assert_eq!(what_to_show(Outcome::Latest, true), Show::UpToDate);
        assert_eq!(what_to_show(Outcome::Latest, false), Show::Nothing);
        assert_eq!(what_to_show(Outcome::NoRelease, true), Show::Nothing);
    }

    #[test]
    fn dialog_and_status_texts_follow_python() {
        let t = dialog_text(UpdateChannel::Stable, "v3.0.7 · Beef Noodles", "v3.0.6 · Turkey Rice", false);
        assert_eq!(t.title, "Update Available \u{2014} v3.0.7 · Beef Noodles");
        assert_eq!(
            t.heading,
            "<big><b>A new Stable version of tabit is available!</b></big>\n\
             New version: <b>v3.0.7 · Beef Noodles</b> (Current: v3.0.6 · Turkey Rice)"
        );
        assert_eq!(t.button, "\u{1f680} Update Now");
        let s = dialog_text(UpdateChannel::Python, "v2.5.0.2 · Tofu & Cake", "v3.0.6", true);
        assert_eq!(s.title, "Switch Version \u{2014} v2.5.0.2 · Tofu & Cake");
        assert_eq!(
            s.heading,
            "<big><b>Switch tabit to the Python channel?</b></big>\n\
             Target version: <b>v2.5.0.2 · Tofu &amp; Cake</b> (Current: v3.0.6)"
        );
        assert_eq!(s.button, "\u{1f504} Switch Now");
        assert_eq!(status_text(Outcome::Newer, UpdateChannel::Develop, "v3.1.0"), "New Develop version v3.1.0 available!");
        assert_eq!(
            status_text(Outcome::Switch, UpdateChannel::Python, "v2.5"),
            "Python version v2.5 available (switch/downgrade)."
        );
        assert_eq!(status_text(Outcome::Latest, UpdateChannel::Stable, "x"), "\u{2713} You are using the latest Stable version.");
        assert_eq!(status_text(Outcome::NoRelease, UpdateChannel::Stable, ""), "No Stable release found.");
        let mut rel: ReleaseInfo = serde_json::from_str(r#"{"tag_name":"v3.0.7"}"#).unwrap();
        assert_eq!(release_label(&rel), "v3.0.7");
        rel.name = "v3.0.7 · Beef Noodles".into();
        assert_eq!(release_label(&rel), "v3.0.7 · Beef Noodles");
    }

    #[test]
    fn weekly_check_waits_seven_days() {
        // never checked (0): due at once
        assert!(weekly_due(0.0, 1_765_000_000.0));
        assert!(!weekly_due(1_000.0, 1_000.0 + WEEK_SECS - 1.0));
        assert!(weekly_due(1_000.0, 1_000.0 + WEEK_SECS));
    }

    #[test]
    fn progress_lines_map_to_two_steps() {
        assert_eq!(progress_view("Downloading tabit-x86_64.tar.gz...").0, 0.35);
        assert_eq!(progress_view("Checking SHA256SUMS...").1, "50% - Checking");
        assert_eq!(progress_view("Unpacking...").1, "60% - Unpacking");
        let (f, bar, st) = progress_view("Running install.sh...");
        assert_eq!((f, bar.as_str()), (0.75, "75% - ./install.sh"));
        assert!(st.starts_with("<b>Step 2/2:</b>"));
        assert_eq!(progress_view("Downloading a<b>...").2, "<b>Step 1/2:</b> Downloading a&lt;b&gt;...");
    }
}
