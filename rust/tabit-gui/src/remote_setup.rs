//! Remote's Tailscale side (Python `_remote_start`, `_remote_ts`,
//! `_remote_fresh`, `_remote_decline`, `_remote_ask`, `_remote_published`,
//! `_remote_fail`, `_remote_stop`, `_remote_restart`, `_remote_show`).
//!
//! When Remote is on, a worker gets Tailscale ready (`tailscale::prepare`:
//! install, start, operator, login, each asked first) and publishes the
//! socket (`tailscale::publish`, with the one-time password prompt). Its
//! news comes back with `idle_add`; the sidebar label shows how it goes.
//!
//! - One Tailscale job at a time, in order (`ts_lock`), also Settings'.
//! - `gen` goes up at every start and stop: an older job is cancelled (a
//!   login waiting in `tailscale up` ends) and its news is dropped.
//! - The `SetupState` lives for one "on": retries keep it, so no step runs
//!   twice and no dialog nags; Remote off, Save and a restart make a fresh one.
//! - A declined setup turns Remote off (the setting too).
//! - The socket lets in only the login Remote published under.

use crate::app::TabitApp;
use libc::{c_char, c_void};
use serde_json::{json, Map, Value};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use tabit_core::lang::{tr, trf};
use tabit_core::config::{load_settings, save_settings};
use tabit_server::tailscale::{self, Outcome, Runner, SetupState, SetupUi, SystemRunner};
use tabit_vte::events::{idle_add, timeout_add};
use tabit_vte::gtk::{cstr, gtk_widget_hide, gtk_widget_set_tooltip_text, gtk_widget_show};

extern "C" {
    fn gtk_label_set_markup(label: *mut c_void, markup: *const c_char);
}

/// How often a published Remote is looked at: did Tailscale stop?
const WATCH_MS: u32 = 60_000;

static TS_LOCK: Mutex<()> = Mutex::new(());

/// Run Tailscale jobs one at a time, in order (Python `_remote_ts`): an
/// "on" and an "off" in quick succession must not finish the wrong way round.
pub fn ts_lock() -> MutexGuard<'static, ()> {
    TS_LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Run `wait` with `m` unlocked, then lock it again into `guard`: a job
/// that waits for the user must not hold up the other Tailscale jobs.
fn wait_unlocked<'a, T>(m: &'a Mutex<()>, guard: &mut Option<MutexGuard<'a, ()>>, wait: impl FnOnce() -> T) -> T {
    drop(guard.take());
    let v = wait();
    *guard = Some(lock(m));
    v
}

/// Remote's Tailscale state, kept on `TabitApp` (GTK thread).
#[derive(Default)]
pub struct RemoteSetup {
    /// Up at every start and stop; a job only counts while it matches.
    gen: Arc<AtomicU64>,
    /// Remote is wanted now (an unpublish queued behind an "on" checks it).
    want: Arc<AtomicBool>,
    /// The memory of one "on", with its epoch (up at each fresh one): a
    /// job writes its memory back only into the "on" it ran for.
    setup: Arc<Mutex<(u64, SetupState)>>,
    /// What the user must still do and its page (Python `_remote_pending`).
    pending: Arc<Mutex<Option<(String, String)>>>,
    /// A job runs for the current `gen`.
    running: bool,
    /// Remote has an active `:443` Serve mapping (or attempted setup): checked
    /// against `tailscale serve status --json` before turning Serve off.
    tried: bool,
    /// True once `publish` reported `Outcome::Online`.
    published: bool,
    /// Failures in a row: the first retries come soon, then each minute.
    fails: u32,
    /// The published link, "" until online.
    url: String,
    /// The detail last shown on the sidebar label (Python `_remote_detail`).
    detail: Mutex<String>,
    /// The state last shown: online, connecting, failed, off ("" at first).
    shown: Mutex<&'static str>,
    /// It was published, but Tailscale stopped since.
    lost: bool,
    /// What Serve passes the phone on to (`TabitApp::serve_door`).
    door: String,
    /// The sidebar label (Python `_remote_label`).
    pub label: usize,
}

/// Prepare, then publish (Python `_remote_start.publish`). Never `Ready`.
pub fn run_setup(
    r: &dyn Runner,
    door: &str,
    setup: &mut SetupState,
    ui: &mut dyn SetupUi,
    askpass: Option<&Path>,
    cancel: &(dyn Fn() -> bool + Sync),
) -> Outcome {
    match tailscale::prepare(r, setup, ui, askpass, cancel) {
        Outcome::Ready => {}
        other => return other,
    }
    if cancel() {
        return Outcome::Failed { why: "Remote was turned off".into(), retry: false };
    }
    tailscale::publish(r, door, setup, ui, askpass)
}

/// What a settings sync does while the server runs: (a fresh "on", a new
/// job). Turned on again (after a decline) is a fresh "on"; a job starts
/// unless one runs or Remote is online (Python `_remote_sync`).
pub fn sync_plan(was_wanted: bool, running: bool, online: bool) -> (bool, bool) {
    (!was_wanted, !running && !online)
}

/// Seconds before the next try: soon at first (Tailscale just restarted,
/// a boot), then each minute (Python `_remote_fail`).
pub fn retry_delay(fails: u32) -> u32 {
    if fails <= 3 {
        10
    } else {
        60
    }
}

/// The setup question's title and text (Python `_tailscale_prepare.consent`).
pub fn consent_text(steps: &[String]) -> (&'static str, String) {
    let list: Vec<String> = steps.iter().map(|s| format!("  \u{2022} {}", trf(s))).collect();
    (
        tr("Set up Tailscale for tabit Remote?"),
        trf(format!(
            "Remote needs Tailscale ready on this computer. tabit will:\n\n{}\n\n\
             Steps that change the system ask for your password (sudo).",
            list.join("\n")
        )),
    )
}

/// Pango markup escape (GLib `g_markup_escape_text`).
pub fn markup_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\'' => out.push_str("&#39;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
    out
}

/// The sidebar label's markup and tooltip (Python `_remote_show`).
/// `state`: online, connecting, off, or anything else for failed.
pub fn label_markup(state: &str, detail: &str, url: &str, pending: Option<&(String, String)>) -> (String, String) {
    let color = crate::theme::ink(match state {
        "online" => "#9ece6a",
        "connecting" => "#e0af68",
        "off" => "#565f89",
        _ => "#f7768e",
    });
    let mut text = match state {
        "online" => "Remote on".to_string(),
        "off" => "Remote off".to_string(),
        "connecting" if !detail.is_empty() && detail.chars().count() < 60 => format!("Remote: {detail}"),
        "connecting" => "Remote starting".to_string(),
        // why, not only that: the line is cut to fit, the tooltip has it all
        _ => match detail.strip_prefix("Tailscale setup: ").unwrap_or(detail) {
            "" => "Remote failed".to_string(),
            why => format!("Remote: {why}"),
        },
    };
    let pending = pending.filter(|_| state != "online");
    if let Some((what, _)) = pending {
        // the setup waits for the user: say for what, with the page
        text = format!("Remote: {what}");
    }
    let text = trf(text);
    let host = url.rsplit("//").next().unwrap_or("").split('.').next().unwrap_or("");
    let mut markup = format!("<span foreground=\"{color}\">\u{25cf}</span> {}", markup_escape(&text));
    if !host.is_empty() && state == "online" {
        markup.push_str(&format!(" \u{b7} {}", markup_escape(host)));
    }
    let mut tip = trf(detail);
    if let Some((_, page)) = pending {
        markup.push_str(&format!(" \u{b7} <a href=\"{}\">{}</a>", markup_escape(page), tr("open")));
        tip.push('\n');
        tip.push_str(page);
    }
    (markup, tip)
}

/// The Settings note under the Remote rows (Python `remote_note`). Not
/// online yet: first the last detail, or how turning Remote on sets
/// Tailscale up when it is not installed.
pub fn settings_note(detail: &str, installed: bool, online: bool) -> String {
    let first = if online {
        String::new()
    } else if !detail.is_empty() {
        format!("{detail}\n")
    } else if !installed {
        "Turning this on sets Tailscale up here (it asks first: install, start, log in) if it is not ready.\n".to_string()
    } else {
        String::new()
    };
    format!(
        "{first}The phone needs the Tailscale app, logged in to the same account. Only your own login can open the page. \
         tabit takes over Tailscale Serve on port 443 of this host. The link for this computer works without Tailscale."
    )
}

/// What Serve passes the phone on to; empty until the server ran.
pub fn door_now() -> String {
    lock(&DOOR).clone()
}

static DOOR: Mutex<String> = Mutex::new(String::new());

/// Run `f` with the app on the GTK thread; while the app is borrowed (a
/// dialog of its own runs), try again a little later instead of dropping it.
pub(crate) fn on_app<F: FnOnce(&mut TabitApp) + Send + 'static>(f: F) {
    idle_add(move || {
        let mut f = Some(f);
        let mut once = move || {
            let Some(rc) = crate::chrome::app_rc() else {
                return false; // shutting down
            };
            let Ok(mut app) = rc.try_borrow_mut() else {
                return true;
            };
            if let Some(f) = f.take() {
                f(&mut app);
            }
            false
        };
        if once() {
            timeout_add(100, once);
        }
    });
}

/// After a Tailscale on / off / restart / account switch in Settings:
/// Remote reads the login it lets in when it starts, so start it again
/// (Python `_remote_restart`).
pub fn restart_remote() {
    on_app(|app| app.remote_restart());
}

/// How setup talks to the GUI, from its worker thread.
struct GtkUi {
    gen: Arc<AtomicU64>,
    my: u64,
    pending: Arc<Mutex<Option<(String, String)>>>,
    /// This job said itself what is pending (or that nothing is).
    said: bool,
    /// This job's hold on `TS_LOCK`, let go while the consent dialog waits.
    ts: Option<MutexGuard<'static, ()>>,
}

impl GtkUi {
    fn stale(&self) -> bool {
        self.gen.load(Ordering::Acquire) != self.my
    }
}

impl SetupUi for GtkUi {
    fn consent(&mut self, steps: &[String]) -> bool {
        if self.stale() {
            return false; // turned off meanwhile; this job's news is dropped anyway
        }
        let (tx, rx) = std::sync::mpsc::channel::<bool>();
        let (job, list) = (self.my, steps.to_vec());
        // Python `_remote_ask`: the question on the GTK thread, here in the
        // "Connect your phone" window; the worker waits for the answer
        idle_add(move || crate::phone_setup::ask(job, list, tx));
        // Settings' Tailscale buttons and an unpublish run while the
        // question waits; a job that went stale meanwhile takes it back
        let gen = Arc::clone(&self.gen);
        let yes = wait_unlocked(&TS_LOCK, &mut self.ts, || loop {
            match rx.recv_timeout(std::time::Duration::from_millis(250)) {
                Ok(v) => break v,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break false,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) if gen.load(Ordering::Acquire) != job => {
                    // queued after the question's own idle, so it runs after it
                    idle_add(move || crate::phone_setup::drop_ask(job));
                    break false;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            }
        });
        // turned off or restarted while it asked: this job's answer is void
        yes && !self.stale()
    }

    fn progress(&mut self, text: &str) {
        let (my, text) = (self.my, text.to_string());
        on_app(move |app| app.remote_progress(my, &text));
    }

    fn pending(&mut self, what: Option<(&str, &str)>) {
        self.said = true;
        *lock(&self.pending) = what.map(|(a, b)| (a.to_string(), b.to_string()));
    }

    fn open_url(&mut self, url: &str) {
        let _ = std::process::Command::new(crate::ui_util::OPEN).arg(url).spawn();
    }

    fn tailscale_back_on(&mut self) {
        on_app(|app| app.remote_save_setting("tailscale_off", false));
    }
}

impl TabitApp {
    /// `--no-remote` and `TABIT_NO_TAILSCALE` keep Tailscale out of it.
    fn remote_publish_allowed(&self) -> bool {
        !self.no_remote && std::env::var_os("TABIT_NO_TAILSCALE").is_none()
    }

    pub(crate) fn setting_on(&self, key: &str) -> bool {
        self.settings.get(key).and_then(|v| v.as_bool()).unwrap_or(false)
    }

    /// What the "Connect your phone" window shows of Remote.
    pub(crate) fn phone_view(&self) -> crate::phone_setup::View {
        crate::phone_setup::View {
            look: None,
            state: lock(&self.remote.shown).to_string(),
            detail: lock(&self.remote.detail).clone(),
            url: if self.remote.lost { String::new() } else { self.remote.url.clone() },
            pending: lock(&self.remote.pending).clone(),
            on: self.setting_on("remote_enabled"),
            blocked: !self.remote_publish_allowed(),
            openers: tabit_server::http::openers(),
        }
    }

    /// That window's "Turn on" / "Try again": Remote on now, saved, with a
    /// fresh setup. Pressed by hand, so a Tailscale turned off in Settings
    /// is turned on again too.
    pub(crate) fn remote_try_again(&mut self) {
        if !self.remote_publish_allowed() {
            return;
        }
        self.remote_save_setting("tailscale_off", false);
        self.remote_save_setting("remote_enabled", true);
        crate::remote_panel::tick_remote(true);
        self.remote.lost = false;
        if self.server.is_some() && self.remote.want.load(Ordering::Acquire) {
            self.remote_restart();
        } else {
            self.sync_server();
        }
    }

    pub(crate) fn remote_save_setting(&mut self, key: &str, v: bool) {
        self.settings.insert(key.into(), json!(v));
        let mut m = Map::new();
        m.insert(key.into(), Value::Bool(v));
        let _ = save_settings(&self.cfg_dir.join("settings.json"), &m);
    }

    /// Python `_remote_fresh` (Remote off, Settings' Save): a fresh "on"
    /// may ask again, run each step again and open the Serve page once more.
    pub(crate) fn remote_fresh(&mut self) {
        // Settings' Tailscale buttons write the file, not `self.settings`
        let off = load_settings(&self.cfg_dir.join("settings.json"))
            .get("tailscale_off")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let mut s = lock(&self.remote.setup);
        *s = (s.0 + 1, SetupState::new(&crate::remote_panel::user_name(), off));
        drop(s);
        // a setup that runs still waits for its page: Save must not hide it
        if !self.remote.running {
            *lock(&self.remote.pending) = None;
        }
    }

    /// The server is up and Serve gets in at `door`: get Tailscale ready and
    /// publish it (Python `_remote_sync` -> `_remote_start`).
    pub(crate) fn remote_on(&mut self, door: String) {
        *lock(&DOOR) = door.clone();
        self.remote.door = door;
        self.remote.want.store(true, Ordering::Release);
        self.remote_fresh();
        self.remote_start();
    }

    /// Remote is on in the settings and the server runs (Python
    /// `_remote_sync` with want true).
    pub(crate) fn remote_wanted(&mut self) {
        let was = self.remote.want.swap(true, Ordering::AcqRel);
        let (fresh, start) = sync_plan(was, self.remote.running, !self.remote.url.is_empty());
        if fresh {
            self.remote_fresh();
        }
        if start {
            self.remote_start();
        }
    }

    /// The server started after an earlier failure: drop that failure from
    /// the sidebar and Settings (`remote_start` may show nothing new).
    pub(crate) fn remote_clear_failure(&mut self) {
        lock(&self.remote.detail).clear();
        if self.remote.label != 0 {
            unsafe { gtk_widget_hide(self.remote.label as *mut c_void) };
        }
    }

    /// Remote is off now (Python `_remote_sync` with want false).
    pub(crate) fn remote_off(&mut self) {
        self.remote.want.store(false, Ordering::Release);
        self.remote_fresh();
        *lock(&self.remote.pending) = None;
        lock(&self.remote.detail).clear(); // no stale "asking Tailscale..." in Settings
        *lock(&self.remote.shown) = "off";
        let should_unpublish = std::mem::take(&mut self.remote.published)
            || std::mem::take(&mut self.remote.tried);
        self.remote.tried = false;
        self.remote_stop(should_unpublish);
        if self.remote.label != 0 {
            unsafe { gtk_widget_hide(self.remote.label as *mut c_void) };
        }
    }

    /// Python `_remote_restart`: start again with a fresh memory; nobody
    /// gets in until it is published again.
    pub(crate) fn remote_restart(&mut self) {
        if self.server.is_none() || !self.remote.want.load(Ordering::Acquire) || !self.remote_publish_allowed() {
            return;
        }
        self.remote_stop(false);
        self.remote_set_owner("");
        self.remote_fresh();
        self.remote_start();
    }

    /// Python `_remote_stop`: older jobs stop counting (and a login waiting
    /// in `tailscale up` ends); `unpublish` also undoes the Serve mapping if
    /// Serve still points at tabit.
    fn remote_stop(&mut self, unpublish: bool) {
        self.remote.gen.fetch_add(1, Ordering::AcqRel);
        self.remote.running = false;
        self.remote.url.clear();
        self.remote.lost = false;
        if unpublish {
            let want = Arc::clone(&self.remote.want);
            let door = self.remote.door.clone();
            std::thread::spawn(move || {
                let _g = ts_lock();
                if !want.load(Ordering::Acquire) {
                    tailscale::unpublish_if_ours(&SystemRunner, &door);
                }
            });
        }
    }

    fn remote_set_owner(&mut self, owner: &str) {
        if let Some(s) = self.server.as_ref() {
            s.set_owner(owner);
        }
        if let Some(c) = self.chat_service.as_ref() {
            c.set_owner(owner);
        }
        self.server_owner = owner.to_string();
    }

    /// One setup + publish job on a worker (Python `_remote_start`).
    fn remote_start(&mut self) {
        if !self.remote_publish_allowed() {
            return;
        }
        self.remote.tried = true;
        let my = self.remote.gen.fetch_add(1, Ordering::AcqRel) + 1;
        self.remote.running = true;
        self.remote_show("connecting", "asking Tailscale to publish it");
        let (gen, setup, pending) =
            (Arc::clone(&self.remote.gen), Arc::clone(&self.remote.setup), Arc::clone(&self.remote.pending));
        let door = self.remote.door.clone();
        std::thread::spawn(move || {
            let g = ts_lock();
            if gen.load(Ordering::Acquire) != my {
                return; // turned off while queued
            }
            // what the user must still do is found again on each try; the
            // Serve page stays to be clicked while this one runs
            let before = lock(&pending).take_if(|p| !p.0.starts_with("turn on Serve"));
            drop(before);
            let (epoch, mut st) = lock(&setup).clone();
            // `ui` holds the Tailscale lock until the memory is written back
            let mut ui = GtkUi { gen: Arc::clone(&gen), my, pending, said: false, ts: Some(g) };
            let g2 = Arc::clone(&gen);
            let cancel = move || g2.load(Ordering::Acquire) != my;
            let askpass = tailscale::askpass_path();
            let out = run_setup(&SystemRunner, &door, &mut st, &mut ui, askpass.as_deref(), &cancel);
            let declined = st.agreed == Some(false);
            if !ui.said && !cancel() {
                *lock(&ui.pending) = None;
            }
            {
                let mut s = lock(&setup);
                if s.0 == epoch {
                    s.1 = st;
                }
            }
            drop(ui);
            on_app(move |app| app.remote_result(my, out, declined));
        });
    }

    fn remote_progress(&mut self, my: u64, text: &str) {
        if self.remote.gen.load(Ordering::Acquire) == my {
            self.remote_show("connecting", text);
        }
    }

    /// A job's news (Python `_remote_published` / `_remote_fail`).
    fn remote_result(&mut self, my: u64, out: Outcome, declined: bool) {
        if self.remote.gen.load(Ordering::Acquire) != my {
            return; // stopped or started again meanwhile
        }
        self.remote.running = false;
        // Settings, if open, shows the outcome now (and unticks Remote on a "no")
        let why = match &out {
            Outcome::Failed { why, .. } => why.clone(),
            _ => String::new(),
        };
        crate::remote_panel::after_setup(declined, &why);
        if declined {
            // Python `_remote_decline`: off for good, the setting too,
            // instead of asking at every start; nothing was published
            self.remote.want.store(false, Ordering::Release);
            self.remote.tried = false;
            self.remote_save_setting("remote_enabled", false);
            // and Remote really stops: the local door and the socket close,
            // as Python's decline turns Remote off
            self.sync_server();
            // Settings then says why (Python `_remote_fail` keeps it)
            if let Outcome::Failed { why, .. } = out {
                *lock(&self.remote.detail) = why;
            }
            idle_add(crate::phone_setup::refresh);
            idle_add(crate::remote_panel::refresh_note);
            return;
        }
        match out {
            Outcome::Online { url, owner } => {
                self.remote.fails = 0;
                self.remote.published = true;
                *lock(&self.remote.pending) = None;
                self.remote.url = url.clone();
                self.remote_set_owner(&owner);
                self.remote_show("online", &format!("{url}\nonly {owner}"));
                self.remote_watch(my);
            }
            Outcome::Failed { why, retry } => {
                // not published: nobody gets in (Python closes the socket)
                self.remote_set_owner("");
                self.remote_fail(&why, retry && !declined);
            }
            Outcome::Ready => {
                self.remote_set_owner("");
                self.remote_fail("Tailscale setup did not finish", true);
            }
        }
    }

    /// Published: look once a minute whether Tailscale still runs here, and
    /// say so when it does not. It only asks: someone who turned Tailscale
    /// off does not get it turned on again behind their back.
    fn remote_watch(&self, my: u64) {
        timeout_add(WATCH_MS, move || {
            let Some(rc) = crate::chrome::app_rc() else { return false };
            let Ok(app) = rc.try_borrow() else { return true };
            if app.remote.gen.load(Ordering::Acquire) != my || app.remote.url.is_empty() {
                return false; // off, or started again: that one has its own watch
            }
            std::thread::spawn(move || {
                if let Some(news) = tailscale::still_up(&SystemRunner) {
                    on_app(move |app| app.remote_watched(my, news));
                }
            });
            true
        });
    }

    fn remote_watched(&mut self, my: u64, news: Result<String, String>) {
        if self.remote.gen.load(Ordering::Acquire) != my || self.remote.url.is_empty() {
            return;
        }
        match news {
            Err(why) if !self.remote.lost => {
                eprintln!("[remote] lost: {why}");
                self.remote.lost = true;
                self.remote_show("failed", &why);
            }
            // another account now: the door must follow it
            Ok(login) if login != self.server_owner => self.remote_restart(),
            Ok(login) if self.remote.lost => {
                self.remote.lost = false;
                let url = self.remote.url.clone();
                self.remote_show("online", &format!("{url}\nonly {login}"));
            }
            _ => {}
        }
    }

    /// Show why, and try again later when a minute may fix it.
    fn remote_fail(&mut self, why: &str, retry: bool) {
        let wanted = self.remote.want.load(Ordering::Acquire);
        // declined: the setting is off now, so this is not a failure
        self.remote_show(if wanted { "failed" } else { "off" }, why);
        eprintln!("[remote] failed: {why}");
        if !retry {
            return;
        }
        self.remote.fails += 1;
        let at = self.remote.gen.load(Ordering::Acquire);
        timeout_add(retry_delay(self.remote.fails) * 1000, move || {
            let Some(rc) = crate::chrome::app_rc() else {
                return false;
            };
            let Ok(mut app) = rc.try_borrow_mut() else {
                return true; // busy: look again a little later
            };
            let r = &app.remote;
            if r.gen.load(Ordering::Acquire) == at && r.want.load(Ordering::Acquire) && !r.running && app.server.is_some() {
                app.remote_start();
            }
            false
        });
    }

    /// The sidebar's line about Remote, in the language picked just now.
    pub(crate) fn remote_say_again(&self) {
        let label = self.remote.label as *mut c_void;
        if !label.is_null() && unsafe { crate::chrome::ffi::gtk_widget_get_visible(label) } != 0 {
            let (state, detail) = (*lock(&self.remote.shown), lock(&self.remote.detail).clone());
            self.remote_show(state, &detail);
        }
    }

    pub(crate) fn remote_show(&self, state: &'static str, detail: &str) {
        *lock(&self.remote.detail) = detail.to_string();
        *lock(&self.remote.shown) = state;
        // the phone window and Settings, when open (later: the app is in use here)
        idle_add(crate::phone_setup::refresh);
        idle_add(crate::remote_panel::refresh_note);
        let label = self.remote.label as *mut c_void;
        if label.is_null() {
            return;
        }
        let pending = lock(&self.remote.pending).clone();
        let (markup, tip) = label_markup(state, detail, &self.remote.url, pending.as_ref());
        unsafe {
            gtk_label_set_markup(label, cstr(&markup).as_ptr());
            gtk_widget_set_tooltip_text(label, cstr(&tip).as_ptr());
            gtk_widget_show(label);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::time::Duration;
    use tabit_server::tailscale::RunOut;

    /// Answers by command line; records what ran. Never runs a program.
    struct Fake {
        installed: bool,
        answers: HashMap<String, RunOut>,
        ran: Mutex<Vec<String>>,
        /// This command line installs tailscale (then `which` finds it).
        installs: Option<String>,
        became: Mutex<bool>,
    }

    fn ok(stdout: &str) -> RunOut {
        RunOut { code: Some(0), stdout: stdout.into(), stderr: String::new() }
    }

    impl Fake {
        fn ready(door: &str) -> Self {
            let status = json!({
                "BackendState": "Running",
                "Self": {"UserID": 7, "DNSName": "box.tail1.ts.net."},
                "User": {"7": {"LoginName": "me@x"}},
            });
            let serve = json!({"Web": {"box.tail1.ts.net:443": {"Handlers": {"/": {"Proxy": door}}}}});
            let mut answers = HashMap::new();
            answers.insert("tailscale status --json".into(), ok(&status.to_string()));
            answers.insert("tailscale debug prefs".into(), ok(r#"{"OperatorUser":"me"}"#));
            answers.insert("tailscale serve status --json".into(), ok(&serve.to_string()));
            Fake { installed: true, answers, ran: Mutex::new(Vec::new()), installs: None, became: Mutex::new(false) }
        }
        fn ran(&self) -> Vec<String> {
            lock(&self.ran).clone()
        }
    }

    impl Runner for Fake {
        fn run(&self, argv: &[String], _env: &[(String, String)], _t: Duration) -> Result<RunOut, String> {
            let key = argv.join(" ");
            lock(&self.ran).push(key.clone());
            if self.installs.as_deref() == Some(key.as_str()) {
                *lock(&self.became) = true;
            }
            self.answers.get(&key).cloned().ok_or_else(|| format!("unexpected: {key}"))
        }
        fn stream(
            &self,
            argv: &[String],
            _env: &[(String, String)],
            _t: Duration,
            _on_line: &mut dyn FnMut(&str),
            _cancel: &(dyn Fn() -> bool + Sync),
        ) -> Result<Option<i32>, String> {
            Err(format!("unexpected: {}", argv.join(" ")))
        }
        fn which(&self, prog: &str) -> bool {
            prog != "tailscale" || self.installed || *lock(&self.became)
        }
        fn sleep(&self, _d: Duration) {}
    }

    #[derive(Default)]
    struct Ui {
        answer: bool,
        asked: Vec<Vec<String>>,
    }

    impl SetupUi for Ui {
        fn consent(&mut self, steps: &[String]) -> bool {
            self.asked.push(steps.to_vec());
            self.answer
        }
        fn progress(&mut self, _text: &str) {}
        fn pending(&mut self, _what: Option<(&str, &str)>) {}
        fn open_url(&mut self, _url: &str) {}
        fn tailscale_back_on(&mut self) {}
    }

    #[test]
    fn ready_tailscale_publishes_and_names_the_owner() {
        let sock = "unix:/run/u/tabit-remote.sock";
        let r = Fake::ready(sock);
        let mut st = SetupState::new("me", false);
        let mut ui = Ui::default();
        let out = run_setup(&r, sock, &mut st, &mut ui, None, &|| false);
        assert_eq!(out, Outcome::Online { url: "https://box.tail1.ts.net/".into(), owner: "me@x".into() });
        assert!(ui.asked.is_empty(), "nothing to set up: no question");
        // mapped already: no new `serve` from us
        assert!(!r.ran().iter().any(|c| c.starts_with("tailscale serve --bg")));
    }

    fn script() -> String {
        format!("sudo -A sh -c {}", tailscale::INSTALL_SH)
    }
    const APT: &str = "sudo -A apt-get install -y tailscale";

    fn failed(stderr: &str) -> RunOut {
        RunOut { code: Some(100), stdout: String::new(), stderr: stderr.into() }
    }

    #[test]
    fn a_broken_apt_source_does_not_stop_the_install() {
        // the script stops at `apt-get update` (another source is broken);
        // apt then installs from the Tailscale source the script added
        let sock = "unix:/s";
        let mut r = Fake::ready(sock);
        r.installed = false;
        r.answers.insert(script(), failed("E: The repository 'https://ppa.x/y jammy Release' does not have a Release file."));
        r.answers.insert(APT.into(), ok(""));
        r.installs = Some(APT.into());
        let mut st = SetupState::new("me", false);
        let mut ui = Ui { answer: true, ..Ui::default() };
        let out = run_setup(&r, sock, &mut st, &mut ui, None, &|| false);
        assert_eq!(out, Outcome::Online { url: "https://box.tail1.ts.net/".into(), owner: "me@x".into() });
        let ran = r.ran();
        let at = |c: &str| ran.iter().position(|x| x == c);
        assert!(at(&script()) < at(APT) && at(APT).is_some(), "the script first, then apt: {ran:?}");
    }

    #[test]
    fn a_failed_install_says_how_to_find_the_broken_source() {
        let sock = "unix:/s";
        let mut r = Fake::ready(sock);
        r.installed = false;
        let e = "E: The repository 'http://deb.x all InRelease' is not signed.";
        r.answers.insert(script(), failed(e));
        r.answers.insert(APT.into(), failed("E: Unable to locate package tailscale"));
        let mut st = SetupState::new("me", false);
        let mut ui = Ui { answer: true, ..Ui::default() };
        let Outcome::Failed { why, retry } = run_setup(&r, sock, &mut st, &mut ui, None, &|| false) else {
            panic!("should fail")
        };
        assert!(!retry);
        assert!(why.contains(e) && why.contains("Unable to locate package tailscale"), "{why}");
        assert!(why.contains("sudo apt-get update"), "{why}");
    }

    #[test]
    fn declined_setup_stops_before_any_change() {
        let sock = "unix:/s";
        let mut r = Fake::ready(sock);
        r.installed = false;
        let mut st = SetupState::new("me", false);
        let mut ui = Ui::default();
        let out = run_setup(&r, sock, &mut st, &mut ui, None, &|| false);
        assert_eq!(out, Outcome::Failed { why: "Tailscale is not installed (setup declined)".into(), retry: false });
        assert_eq!(st.agreed, Some(false));
        assert_eq!(ui.asked.len(), 1);
        assert!(ui.asked[0][0].starts_with("install Tailscale"));
        assert!(r.ran().is_empty(), "declined: nothing ran");
        // the same "on" does not ask again
        let out2 = run_setup(&r, sock, &mut st, &mut ui, None, &|| false);
        assert!(matches!(out2, Outcome::Failed { retry: false, .. }));
        assert_eq!(ui.asked.len(), 1);
    }

    #[test]
    fn turned_off_after_prepare_publishes_nothing() {
        let sock = "unix:/s";
        let r = Fake::ready(sock);
        let mut st = SetupState::new("me", false);
        // nothing to set up, so prepare never looks; publish must not run
        let out = run_setup(&r, sock, &mut st, &mut Ui::default(), None, &|| true);
        assert_eq!(out, Outcome::Failed { why: "Remote was turned off".into(), retry: false });
        assert!(!r.ran().iter().any(|c| c.starts_with("tailscale serve")));
    }

    #[test]
    fn settings_sync_starts_again_after_a_decline() {
        // declined (want off), then switched on: fresh memory and a new job
        assert_eq!(sync_plan(false, false, false), (true, true));
        // still on: a failed setup tries again with its memory; a running
        // or published one is left alone
        assert_eq!(sync_plan(true, false, false), (false, true));
        assert_eq!(sync_plan(true, true, false), (false, false));
        assert_eq!(sync_plan(true, false, true), (false, false));
    }

    #[test]
    fn retries_come_soon_then_each_minute() {
        assert_eq!((1..=5).map(retry_delay).collect::<Vec<_>>(), [10, 10, 10, 60, 60]);
    }

    #[test]
    fn consent_lists_the_steps_like_python() {
        let (title, body) = consent_text(&["start the Tailscale service".into(), "log in".into()]);
        assert_eq!(title, "Set up Tailscale for tabit Remote?");
        assert_eq!(
            body,
            "Remote needs Tailscale ready on this computer. tabit will:\n\n  \u{2022} start the Tailscale service\n  \u{2022} log in\n\n\
             Steps that change the system ask for your password (sudo)."
        );
    }

    #[test]
    fn the_lock_is_free_while_the_question_waits() {
        let m = Mutex::new(());
        let mut g = Some(lock(&m));
        let got = wait_unlocked(&m, &mut g, || {
            // another Tailscale job gets in meanwhile
            let other = m.try_lock();
            assert!(other.is_ok(), "the lock is still held while waiting");
            7
        });
        assert_eq!(got, 7);
        assert!(g.is_some() && m.try_lock().is_err(), "held again after the answer");
    }

    #[test]
    fn label_follows_python_remote_show() {
        let (m, tip) = label_markup("online", "https://box.t.ts.net/\nonly me@x", "https://box.t.ts.net/", None);
        assert_eq!(m, "<span foreground=\"#9ece6a\">\u{25cf}</span> Remote on \u{b7} box");
        assert_eq!(tip, "https://box.t.ts.net/\nonly me@x");
        let (m, _) = label_markup("connecting", "installing <Tailscale>\u{2026}", "", None);
        assert!(m.ends_with("Remote: installing &lt;Tailscale&gt;\u{2026}") && m.contains("#e0af68"));
        let (m, _) = label_markup("connecting", &"x".repeat(60), "", None);
        assert!(m.ends_with("Remote starting"));
        let p = ("turn on Serve for your tailnet".to_string(), "https://login.tailscale.com/f?a=1&b=2".to_string());
        let (m, tip) = label_markup("failed", "Enable Serve", "", Some(&p));
        assert_eq!(
            m,
            "<span foreground=\"#f7768e\">\u{25cf}</span> Remote: turn on Serve for your tailnet \u{b7} \
             <a href=\"https://login.tailscale.com/f?a=1&amp;b=2\">open</a>"
        );
        assert_eq!(tip, "Enable Serve\nhttps://login.tailscale.com/f?a=1&b=2");
        // stopped: the line says why, not only "failed"
        let (m, tip) = label_markup("failed", "Tailscale setup: sudo: no password was provided", "", None);
        assert!(m.ends_with("Remote: sudo: no password was provided") && tip.starts_with("Tailscale setup: "));
        assert!(label_markup("failed", "", "", None).0.ends_with("Remote failed"));
        // online: a stale page is not shown
        let (m, _) = label_markup("online", "", "", Some(&p));
        assert!(!m.contains("open"));
        let (m, _) = label_markup("off", "declined", "", None);
        assert!(m.ends_with("Remote off") && m.contains("#565f89"));
    }

    #[test]
    fn settings_note_follows_python_remote_note() {
        // the phone's app is named in every state, also once it works
        let tail = "The phone needs the Tailscale app, logged in to the same account. Only your own login can open the page. \
                    tabit takes over Tailscale Serve on port 443 of this host. \
                    The link for this computer works without Tailscale.";
        // not installed: says that turning Remote on sets it up
        let n = settings_note("", false, false);
        assert!(n.starts_with("Turning this on sets Tailscale up here (it asks first: install, start, log in)"));
        assert!(n.ends_with(tail));
        assert_eq!(settings_note("", true, false), tail);
        // the last detail wins over both; online leaves only the tail
        assert_eq!(settings_note("Tailscale is not installed (setup declined)", false, false),
                   format!("Tailscale is not installed (setup declined)\n{tail}"));
        assert_eq!(settings_note("anything", false, true), tail);
    }
}
