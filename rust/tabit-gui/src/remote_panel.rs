//! Settings > Remote: the Tailscale rows (Python's `tsst_*` and `ts_*`
//! parts of the settings dialog), on top of `tabit_server::tailscale`.
//!
//! - status line, Turn on / Turn off, Restart, and check again (↻);
//! - the account in use, Switch account (the others, and "Log in with
//!   another account…", whose login page opens in the browser), Log out;
//! - the Remote link when Serve already maps it, with Copy;
//! - errors as one line under the status.
//!
//! Every tailscale call runs on a worker thread, one at a time; results
//! come back with `idle_add` and are dropped once the dialog has closed.
//! Only here, never on the phone: an "off" from there would cut it off.

use libc::c_void;
use serde_json::json;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tabit_core::lang::{tr, trf};
use tabit_core::config::{config_dir, save_settings};
use tabit_server::tailscale::{self, Panel, SystemRunner};
use tabit_vte::events::{connect_void, idle_add};
use tabit_vte::gtk::{
    cstr, gtk_box_new, gtk_box_pack_start, gtk_button_new_with_label, gtk_button_set_label,
    gtk_label_new, gtk_label_set_text, gtk_label_set_xalign, gtk_menu_item_new_with_label, gtk_menu_new,
    gtk_menu_popup_at_pointer, gtk_menu_shell_append, gtk_separator_menu_item_new, gtk_widget_destroy,
    gtk_widget_set_no_show_all, gtk_widget_set_sensitive, gtk_widget_set_tooltip_text, gtk_widget_set_visible,
    gtk_widget_show_all, GTK_ORIENTATION_HORIZONTAL, GTK_ORIENTATION_VERTICAL,
};

/// Widgets as plain addresses, so worker results can carry them back.
#[derive(Clone, Copy)]
struct W {
    status: usize,
    rem_check: usize,
    send_check: usize,
    /// The note under the Remote rows, live.
    note: usize,
    onoff: usize,
    restart: usize,
    again: usize,
    acct: usize,
    switch: usize,
    logout: usize,
    link: usize,
    copy: usize,
    dlg: usize,
}

fn p(w: usize) -> *mut c_void {
    w as *mut c_void
}

/// What the status row shows for a panel (Python `tsst_show`), testable.
pub struct StatusView {
    pub text: String,
    pub onoff_label: &'static str,
    pub onoff_visible: bool,
    pub restart_visible: bool,
}

pub fn status_view(panel: &Panel, note: &str) -> StatusView {
    let st = &panel.state;
    let mut lines = vec![trf(format!("Tailscale: {}", st.text))];
    lines.extend(st.notes.iter().cloned());
    if let Some(e) = panel.error.as_ref().filter(|e| **e != st.text) {
        lines.push(e.clone());
    }
    if !note.is_empty() {
        lines.push(note.to_string());
    }
    StatusView {
        text: lines.join("\n"),
        onoff_label: if st.state == "off" { tr("Turn on") } else { tr("Turn off") },
        onoff_visible: matches!(st.state.as_str(), "ok" | "offline" | "starting" | "off"),
        restart_visible: st.state != "missing",
    }
}

/// The account line (Python `ts_show`).
pub fn account_text(current: Option<&str>, note: &str) -> String {
    let head = match current {
        Some(c) => trf(format!("Tailscale account: {c}")),
        None => tr("Tailscale: not logged in here").to_string(),
    };
    if note.is_empty() {
        head
    } else {
        format!("{head}\n{note}")
    }
}

struct Shared {
    alive: Arc<AtomicBool>,
    busy: Arc<AtomicBool>,
    /// A look started before an action does not show (Python `tsst_gen`).
    gen: Arc<AtomicU64>,
    /// The state and link last shown (for Turn on/off and Copy).
    now: Arc<Mutex<(String, String)>>,
    w: W,
}

impl Clone for Shared {
    fn clone(&self) -> Self {
        Shared {
            alive: Arc::clone(&self.alive),
            busy: Arc::clone(&self.busy),
            gen: Arc::clone(&self.gen),
            now: Arc::clone(&self.now),
            w: self.w,
        }
    }
}

pub(crate) fn user_name() -> String {
    for k in ["USER", "LOGNAME"] {
        if let Ok(v) = std::env::var(k) {
            if !v.trim().is_empty() {
                return v;
            }
        }
    }
    unsafe {
        let pw = libc::getpwuid(libc::geteuid());
        if !pw.is_null() && !(*pw).pw_name.is_null() {
            if let Ok(s) = std::ffi::CStr::from_ptr((*pw).pw_name).to_str() {
                if !s.is_empty() {
                    return s.to_string();
                }
            }
        }
    }
    String::new()
}

fn open_url(url: &str) {
    let _ = std::process::Command::new(crate::ui_util::OPEN).arg(url).spawn();
}

impl Shared {
    fn show_panel(&self, panel: Panel, note: String, gen: u64) {
        let (alive, cur_gen, w) = (Arc::clone(&self.alive), Arc::clone(&self.gen), self.w);
        let now = Arc::clone(&self.now);
        idle_add(move || {
            if !alive.load(Ordering::Acquire) || cur_gen.load(Ordering::Acquire) != gen {
                return;
            }
            *now.lock().unwrap_or_else(PoisonError::into_inner) = (panel.state.state.clone(), panel.url.clone());
            if panel.state.state == "ok" {
                // on again some other way: Remote may turn it on again
                let mut m = serde_json::Map::new();
                m.insert("tailscale_off".into(), json!(false));
                let _ = save_settings(&config_dir().join("settings.json"), &m);
            }
            let v = status_view(&panel, &note);
            unsafe {
                gtk_label_set_text(p(w.status), cstr(&v.text).as_ptr());
                gtk_button_set_label(p(w.onoff), cstr(v.onoff_label).as_ptr());
                gtk_widget_set_visible(p(w.onoff), i32::from(v.onoff_visible));
                gtk_widget_set_visible(p(w.restart), i32::from(v.restart_visible));
                for b in [w.onoff, w.restart, w.again] {
                    gtk_widget_set_sensitive(p(b), 1);
                }
                let has_url = !panel.url.is_empty();
                let link = link_markup(&panel.url, panel.needs_login);
                crate::ui_util::ffi::gtk_label_set_markup(p(w.link), cstr(&link).as_ptr());
                gtk_widget_set_visible(p(w.link), i32::from(!link.is_empty()));
                gtk_widget_set_visible(p(w.copy), i32::from(has_url));
            }
        });
    }

    /// Look at Tailscale after each delay (it takes a few seconds to settle).
    fn check(&self, delays: &'static [u64], note: String) {
        let me = self.clone();
        let gen = self.gen.load(Ordering::Acquire);
        std::thread::spawn(move || {
            for d in delays {
                std::thread::sleep(Duration::from_secs(*d));
                if !me.alive.load(Ordering::Acquire) || me.gen.load(Ordering::Acquire) != gen {
                    return;
                }
                // the door of now: the server may have started after Settings opened
                let door = crate::remote_setup::door_now();
                me.show_panel(tailscale::panel(&SystemRunner, &door), note.clone(), gen);
            }
        });
    }

    fn refresh_accounts(&self, note: String) {
        let me = self.clone();
        std::thread::spawn(move || {
            let (current, others) = tailscale::accounts(&SystemRunner);
            let installed = tailscale::installed(&SystemRunner);
            let (alive, w) = (Arc::clone(&me.alive), me.w);
            let me2 = me.clone();
            idle_add(move || {
                if !alive.load(Ordering::Acquire) {
                    return;
                }
                unsafe {
                    // no Tailscale here: no account to speak of
                    gtk_widget_set_visible(tabit_vte::gtk::gtk_widget_get_parent(p(w.acct)), i32::from(installed));
                    gtk_label_set_text(p(w.acct), cstr(&account_text(current.as_deref(), &note)).as_ptr());
                    gtk_widget_set_sensitive(p(w.switch), i32::from(installed));
                    gtk_widget_set_sensitive(p(w.logout), i32::from(current.is_some()));
                }
                ACCOUNTS.with(|a| *a.borrow_mut() = Some((others, me2)));
            });
        });
    }

    /// One action at a time on a worker; then look again a few times.
    fn run(&self, doing: &str, with_lock: bool, act: impl FnOnce() -> Result<(), String> + Send + 'static, after: fn(bool)) {
        if self.busy.swap(true, Ordering::AcqRel) {
            return;
        }
        self.gen.fetch_add(1, Ordering::AcqRel);
        if self.alive.load(Ordering::Acquire) {
            let w = self.w;
            unsafe {
                gtk_label_set_text(p(w.status), cstr(&trf(format!("Tailscale: {doing}"))).as_ptr());
                for b in [w.onoff, w.restart, w.again] {
                    gtk_widget_set_sensitive(p(b), 0);
                }
            }
        }
        let me = self.clone();
        std::thread::spawn(move || {
            // Short Tailscale ops serialize behind TS_LOCK; interactive browser
            // login runs without holding TS_LOCK across the 10-minute wait.
            let res = if with_lock {
                let _g = crate::remote_setup::ts_lock();
                act()
            } else {
                act()
            };
            let ok = res.is_ok();
            let note = res.err().map(|e| trf(format!("failed: {e}"))).unwrap_or_default();
            me.busy.store(false, Ordering::Release);
            idle_add(move || after(ok));
            me.check(&[0, 3, 6], note);
            me.refresh_accounts(String::new());
        });
    }
}

thread_local! {
    /// Other accounts and the panel, for the Switch menu.
    static ACCOUNTS: std::cell::RefCell<Option<(Vec<String>, Shared)>> = const { std::cell::RefCell::new(None) };
    /// The open Settings dialog's rows, for news from Remote's setup.
    static OPEN: std::cell::RefCell<Option<Shared>> = const { std::cell::RefCell::new(None) };
}

fn save_off(off: bool) {
    let mut m = serde_json::Map::new();
    m.insert("tailscale_off".into(), json!(off));
    let _ = save_settings(&config_dir().join("settings.json"), &m);
}

fn account_cmd(args: &[&str]) -> Result<(), String> {
    let argv: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let askpass = tailscale::askpass_path();
    tailscale::account_cmd(&SystemRunner, &argv, Duration::from_secs(60), askpass.as_deref()).map(|_| ())
}

fn show_switch_menu(sh: &Shared, others: &[String]) {
    let menu = unsafe { gtk_menu_new() };
    for acct in others {
        let mi = unsafe { gtk_menu_item_new_with_label(cstr(acct).as_ptr()) };
        unsafe { gtk_menu_shell_append(menu, mi) };
        let (s, a) = (sh.clone(), acct.clone());
        connect_void(mi, "activate", move || {
            let a2 = a.clone();
            // Remote lets in the new account once it starts again
            s.run(&trf(format!("switching to {a}\u{2026}")), true, move || account_cmd(&["tailscale", "switch", &a2]), |_| {
                crate::remote_setup::restart_remote()
            });
        });
    }
    if !others.is_empty() {
        unsafe { gtk_menu_shell_append(menu, gtk_separator_menu_item_new()) };
    }
    let more = unsafe { gtk_menu_item_new_with_label(cstr(tr("Log in with another account\u{2026}")).as_ptr()) };
    unsafe { gtk_menu_shell_append(menu, more) };
    let s = sh.clone();
    connect_void(more, "activate", move || {
        if s.alive.load(Ordering::Acquire) {
            unsafe {
                gtk_label_set_text(
                    p(s.w.acct),
                    cstr(tr("Tailscale: log in with the other account in the browser page that opens\u{2026}")).as_ptr(),
                );
            }
        }
        s.run(
            tr("logging in\u{2026}"),
            false,
            move || {
                let askpass = tailscale::askpass_path();
                tailscale::login(
                    &SystemRunner,
                    askpass.as_deref(),
                    &user_name(),
                    Duration::from_secs(600),
                    &mut |url| {
                        let u = url.to_string();
                        idle_add(move || open_url(&u));
                    },
                    &|| false,
                )
            },
            |ok| {
                if ok {
                    crate::remote_setup::restart_remote();
                }
            },
        );
    });
    let addr = menu as usize;
    let mut freed = false;
    connect_void(menu, "deactivate", move || {
        if !std::mem::replace(&mut freed, true) {
            idle_add(move || unsafe { gtk_widget_destroy(addr as *mut c_void) });
        }
    });
    unsafe {
        gtk_widget_show_all(menu);
        gtk_menu_popup_at_pointer(menu, std::ptr::null());
    }
}

/// Build the Tailscale rows into `page`. Returns the flag to clear when
/// the dialog closes. `rem_check`, `send_check`: the switches above, kept in
/// step with the phone window; `note`: the line below, kept up to date.
pub fn build(page: *mut c_void, dlg: *mut c_void, rem_check: *mut c_void, send_check: *mut c_void, note: *mut c_void) -> Arc<AtomicBool> {
    // Python: the status row, the account row and the link row, each
    // indented 22 px under the Remote switches
    let col = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, 8) };
    let row1 = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6) };
    let status = unsafe { gtk_label_new(cstr("Tailscale: \u{2026}").as_ptr()) };
    let onoff = unsafe { gtk_button_new_with_label(cstr(tr("Turn off")).as_ptr()) };
    let restart = unsafe { gtk_button_new_with_label(cstr(tr("Restart")).as_ptr()) };
    let again = unsafe { gtk_button_new_with_label(cstr("\u{21bb}").as_ptr()) };
    let row0 = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6) };
    let phone = unsafe { gtk_button_new_with_label(cstr(tr("Connect a phone\u{2026}")).as_ptr()) };
    let row2 = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6) };
    let acct = unsafe { gtk_label_new(cstr(tr("Tailscale account: \u{2026}")).as_ptr()) };
    let switch = unsafe { gtk_button_new_with_label(cstr(tr("Switch account")).as_ptr()) };
    let logout = unsafe { gtk_button_new_with_label(cstr(tr("Log out")).as_ptr()) };
    let row3 = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6) };
    let link = unsafe { gtk_label_new(cstr("").as_ptr()) };
    let copy = crate::ui_util::flat_icon_button("edit-copy-symbolic", tr("Copy the link"));
    unsafe {
        use crate::ui_util::ffi as uf;
        for l in [status, acct, link] {
            gtk_label_set_xalign(l, 0.0);
            uf::gtk_label_set_line_wrap(l, 1);
        }
        uf::gtk_label_set_max_width_chars(status, 40);
        uf::gtk_label_set_max_width_chars(acct, 40);
        uf::gtk_label_set_max_width_chars(link, 52);
        for r in [row0, row1, row2, row3] {
            uf::gtk_widget_set_margin_start(r, 22);
        }
        for b in [phone, onoff, restart, again] {
            tabit_vte::gtk::gtk_widget_set_valign(b, 3); // GTK_ALIGN_CENTER
        }
        tabit_vte::gtk::add_class(phone, "suggested-action");
        gtk_widget_set_tooltip_text(
            phone,
            cstr(tr("Every step from here to tabit on your phone, with a code to scan: Tailscale here, the login, the app on the phone. Works at once, without Save.")).as_ptr(),
        );
        gtk_box_pack_start(row0, phone, 0, 0, 0);
        gtk_widget_set_tooltip_text(restart, cstr(tr("Restart the Tailscale service on this computer. Asks for your password.")).as_ptr());
        gtk_widget_set_tooltip_text(again, cstr(tr("Check again")).as_ptr());
        gtk_widget_set_tooltip_text(switch, cstr(tr("Use another Tailscale account on this computer. Remote then lets in that one.")).as_ptr());
        gtk_widget_set_tooltip_text(logout, cstr(tr("Log this computer out of Tailscale.")).as_ptr());
        gtk_box_pack_start(row1, status, 1, 1, 0);
        for b in [onoff, restart, again] {
            gtk_box_pack_start(row1, b, 0, 0, 0);
        }
        gtk_box_pack_start(row2, acct, 1, 1, 0);
        gtk_box_pack_start(row2, switch, 0, 0, 0);
        gtk_box_pack_start(row2, logout, 0, 0, 0);
        gtk_box_pack_start(row3, link, 0, 0, 0);
        gtk_box_pack_start(row3, copy, 0, 0, 0);
        for r in [row0, row1, row2, row3] {
            gtk_box_pack_start(col, r, 0, 0, 0);
        }
        gtk_box_pack_start(page, col, 0, 0, 0);
        for w in [onoff, restart, link, copy] {
            gtk_widget_set_no_show_all(w, 1);
            gtk_widget_set_visible(w, 0);
        }
        for w in [switch, logout] {
            gtk_widget_set_sensitive(w, 0); // until the account is known
        }
    }
    let w = W {
        status: status as usize,
        rem_check: rem_check as usize,
        send_check: send_check as usize,
        note: note as usize,
        onoff: onoff as usize,
        restart: restart as usize,
        again: again as usize,
        acct: acct as usize,
        switch: switch as usize,
        logout: logout as usize,
        link: link as usize,
        copy: copy as usize,
        dlg: dlg as usize,
    };
    let sh = Shared {
        alive: Arc::new(AtomicBool::new(true)),
        busy: Arc::new(AtomicBool::new(false)),
        gen: Arc::new(AtomicU64::new(0)),
        now: Arc::new(Mutex::new((String::new(), String::new()))),
        w,
    };
    let s1 = sh.clone();
    connect_void(again, "clicked", move || s1.check(&[0], String::new()));
    let s2 = sh.clone();
    connect_void(restart, "clicked", move || {
        s2.run(
            tr("restarting\u{2026} (it may ask for your password)"),
            true,
            || tailscale::restart(&SystemRunner, tailscale::askpass_path().as_deref()),
            |ok| {
                if ok {
                    crate::remote_setup::restart_remote();
                }
            },
        );
    });
    let s3 = sh.clone();
    connect_void(onoff, "clicked", move || {
        let state = s3.now.lock().unwrap_or_else(PoisonError::into_inner).0.clone();
        if state == "off" {
            s3.run(
                tr("turning on\u{2026}"),
                true,
                || tailscale::up(&SystemRunner, tailscale::askpass_path().as_deref()),
                |ok| {
                    if ok {
                        save_off(false); // only once it is on
                        crate::remote_setup::restart_remote();
                    }
                },
            );
            return;
        }
        if !crate::ui_util::settings_confirm(
            p(s3.w.dlg),
            tr("Turn Tailscale off"),
            "Turn Tailscale off on this computer?\nRemote stops working, and so does anything that reaches this computer \
             through Tailscale (an exit node too), until you turn it on here again.",
            tr("Turn off"),
        ) {
            return;
        }
        s3.run(
            tr("turning off\u{2026}"),
            true,
            || account_cmd(&["tailscale", "down"]),
            |ok| {
                if ok {
                    save_off(true); // only once it is off
                    // Remote starts again too: it then says Tailscale is off
                    crate::remote_setup::restart_remote();
                }
            },
        );
    });
    let s4 = sh.clone();
    connect_void(logout, "clicked", move || {
        if crate::ui_util::settings_confirm(
            p(s4.w.dlg),
            tr("Log out"),
            "Log this computer out of Tailscale?\nRemote stops working until it logs in again. With Remote on, tabit then asks to log in, with any account.",
            tr("Log out"),
        ) {
            s4.run(tr("logging out\u{2026}"), true, || account_cmd(&["tailscale", "logout"]), |_| crate::remote_setup::restart_remote());
        }
    });
    connect_void(switch, "clicked", move || {
        let found = ACCOUNTS.with(|a| a.borrow().clone());
        if let Some((others, s)) = found {
            show_switch_menu(&s, &others);
        }
    });
    let s6 = sh.clone();
    connect_void(phone, "clicked", move || {
        // "Allow typing" ticked here but not saved yet: it works at once
        // too, as that window's own box shows it
        let typing = unsafe { tabit_vte::gtk::gtk_toggle_button_get_active(p(s6.w.send_check)) } != 0;
        crate::remote_setup::on_app(move |app| {
            if app.setting_on("remote_send") != typing {
                app.remote_save_setting("remote_send", typing);
            }
        });
        crate::phone_setup::open();
    });
    let s5 = sh.clone();
    connect_void(copy, "clicked", move || {
        let url = s5.now.lock().unwrap_or_else(PoisonError::into_inner).1.clone();
        crate::settings_extra::copy_text(&url);
    });
    sh.check(&[0], String::new());
    sh.refresh_accounts(String::new());
    OPEN.with(|o| *o.borrow_mut() = Some(sh.clone()));
    refresh_note();
    Arc::clone(&sh.alive)
}

/// Remote's setup ended (GTK thread): with Settings open, show it now. A
/// "no" turned Remote off, so its box is unticked too.
pub fn after_setup(declined: bool, why: &str) {
    let Some(s) = OPEN.with(|o| o.borrow().clone()) else { return };
    if !s.alive.load(Ordering::Acquire) {
        return;
    }
    if declined {
        tick_remote(false);
    }
    let note = if declined {
        tr("Setup declined: Remote is off. Connect a phone\u{2026} asks again.").to_string()
    } else if !why.is_empty() {
        trf(format!("Setup stopped: {why}"))
    } else {
        String::new()
    };
    s.check(&[0], note);
}

fn open_rows() -> Option<Shared> {
    OPEN.with(|o| o.borrow().clone()).filter(|s| s.alive.load(Ordering::Acquire))
}

/// The open Settings dialog: a window over it needs it as its parent.
pub fn open_dialog() -> Option<*mut c_void> {
    open_rows().map(|s| p(s.w.dlg))
}

/// The phone window turned Remote on (or its question was declined): the
/// box in an open Settings follows, so its Save does not undo it.
pub fn tick_remote(on: bool) {
    if let Some(s) = open_rows() {
        unsafe { tabit_vte::gtk::gtk_toggle_button_set_active(p(s.w.rem_check), i32::from(on)) };
    }
}

/// The same for "Allow typing".
pub fn tick_send(on: bool) {
    if let Some(s) = open_rows() {
        unsafe { tabit_vte::gtk::gtk_toggle_button_set_active(p(s.w.send_check), i32::from(on)) };
    }
}

/// Remote's news under its rows, while Settings is open.
pub fn refresh_note() {
    if open_rows().is_none() {
        return;
    }
    crate::remote_setup::on_app(|app| {
        let v = app.phone_view();
        let online = v.state == "online";
        let detail = match &v.pending {
            Some((what, _)) if !online => trf(format!("Setup waits for you: {what} (Connect a phone\u{2026} has the page)")),
            _ => v.detail,
        };
        let text = trf(crate::remote_setup::settings_note(&detail, tailscale::installed(&SystemRunner), online));
        if let Some(s) = open_rows() {
            unsafe { gtk_label_set_text(p(s.w.note), cstr(&text).as_ptr()) };
        }
    });
}

/// The dialog closed: drop late results and the menu's state.
pub fn close(alive: &Arc<AtomicBool>) {
    alive.store(false, Ordering::Release);
    ACCOUNTS.with(|a| *a.borrow_mut() = None);
    OPEN.with(|o| *o.borrow_mut() = None);
}

/// The link row (Python `remote_link`): "Open it at" and the address as a
/// link to click, or what is missing; markup for a GtkLabel.
fn link_markup(url: &str, needs_login: bool) -> String {
    use crate::remote_setup::markup_escape as esc;
    if !url.is_empty() {
        trf(format!("Open it at <a href=\"{}\">{}</a>", esc(url), esc(url)))
    } else if needs_login {
        esc(tr("Not logged in: use Switch account \u{2192} Log in with another account\u{2026}"))
    } else {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tabit_server::tailscale::TsState;

    #[test]
    fn the_remote_address_is_a_link() {
        assert_eq!(
            link_markup("https://box.ts.net/?k=a&b", false),
            "Open it at <a href=\"https://box.ts.net/?k=a&amp;b\">https://box.ts.net/?k=a&amp;b</a>"
        );
        assert_eq!(link_markup("", true), "Not logged in: use Switch account \u{2192} Log in with another account\u{2026}");
        assert_eq!(link_markup("", false), "");
    }

    fn panel(state: &str, text: &str) -> Panel {
        Panel {
            state: TsState { state: state.into(), text: text.into(), notes: vec!["note 1".into()] },
            url: String::new(),
            online: state == "ok",
            needs_login: state == "login",
            error: matches!(state, "missing" | "daemon" | "other").then(|| text.to_string()),
        }
    }

    #[test]
    fn status_row_follows_python() {
        let v = status_view(&panel("off", "off"), "");
        assert_eq!((v.onoff_label, v.onoff_visible, v.restart_visible), ("Turn on", true, true));
        assert_eq!(v.text, "Tailscale: off\nnote 1");
        let v = status_view(&panel("ok", "on · host"), "failed: x");
        assert_eq!((v.onoff_label, v.onoff_visible), ("Turn off", true));
        assert!(v.text.ends_with("failed: x"));
        let v = status_view(&panel("missing", "not installed"), "");
        assert!(!v.onoff_visible && !v.restart_visible);
        assert_eq!(v.text, "Tailscale: not installed\nnote 1", "the error is not said twice");
        let v = status_view(&panel("login", "not logged in"), "");
        assert!(!v.onoff_visible && v.restart_visible);
    }

    #[test]
    fn account_line_follows_python() {
        assert_eq!(account_text(Some("me@x"), ""), "Tailscale account: me@x");
        assert_eq!(account_text(None, "failed: y"), "Tailscale: not logged in here\nfailed: y");
    }
}
