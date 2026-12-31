//! "Connect your phone" (Rust only): one window for the whole way from
//! nothing to tabit open on the phone.
//!
//! - Five steps, each with its state: Tailscale here, logged in, tabit's
//!   address, the app on the phone, tabit open on the phone.
//! - A QR code for the phone's camera: first where to get Tailscale, then
//!   (by itself, once a phone is there) tabit's address.
//! - The setup's question ("tabit will: install...") is asked in it, and a
//!   step that stopped says why, with "Try again".
//!
//! It only shows and asks: the work is `remote_setup.rs`'s. It looks at
//! Tailscale every 3 seconds while it is open, and never otherwise.

use crate::remote_setup::markup_escape as esc;
use libc::{c_int, c_void};
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use tabit_server::tailscale::{self, Look, SystemRunner};
use tabit_vte::events::{connect_event, connect_void, idle_add, timeout_add};
use tabit_core::lang::{tr, trf};
use tabit_vte::gtk::{
    gtk_widget_grab_focus,
    add_class, cstr, gtk_box_new, gtk_box_pack_end, gtk_box_pack_start, gtk_button_new_with_label,
    gtk_check_button_new_with_label, gtk_container_add, gtk_label_new, gtk_label_set_xalign, gtk_toggle_button_get_active,
    gtk_toggle_button_new_with_label, gtk_toggle_button_set_active, gtk_widget_destroy, gtk_widget_set_no_show_all,
    gtk_widget_set_tooltip_text, gtk_widget_set_visible, gtk_widget_show_all, gtk_window_new, gtk_window_present,
    gtk_window_set_position, gtk_window_set_title, gtk_window_set_transient_for, pixbuf_from_svg,
    GTK_ORIENTATION_HORIZONTAL, GTK_ORIENTATION_VERTICAL, GTK_WIN_POS_CENTER_ON_PARENT,
};

/// Where the phone gets the Tailscale app: the page fits the phone's kind.
pub const APP_URL: &str = "https://tailscale.com/download";
const LOOK_EVERY_MS: u32 = 3000;
const QR_SIZE: i32 = 240;

/// What the window draws from.
#[derive(Default, Clone)]
pub struct View {
    /// None until the first look came back.
    pub look: Option<Look>,
    /// Remote's own state: online, connecting, failed, off.
    pub state: String,
    pub detail: String,
    pub url: String,
    /// What the user must do and its page.
    pub pending: Option<(String, String)>,
    /// Remote is switched on.
    pub on: bool,
    /// Started with --no-remote: this window cannot turn it on.
    pub blocked: bool,
    /// The address (IP) that opened tabit through Tailscale last.
    pub openers: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Mark {
    Done,
    /// Runs, or waits for the user, right now.
    Now,
    /// Stopped: the text says why.
    Stop,
    Todo,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub mark: Mark,
    pub title: &'static str,
    pub text: String,
    /// A page to open for this step.
    pub page: Option<String>,
}

/// The five steps, from what is known now.
pub fn steps(v: &View) -> [Step; 5] {
    let st = v.look.as_ref().map(|l| l.state.state.as_str()).unwrap_or("");
    let owner = v.look.as_ref().and_then(|l| l.owner.clone());
    let online = v.state == "online" && !v.url.is_empty();
    let there = online || !matches!(st, "" | "missing" | "daemon");
    let logged = online || (owner.is_some() && matches!(st, "ok" | "offline"));
    let who = owner.unwrap_or_default();
    let step = |done: bool, title, yes: String, no: String| Step {
        mark: if done { Mark::Done } else { Mark::Todo },
        title,
        text: if done { yes } else { no },
        page: None,
    };
    let mut out = [
        step(
            there,
            tr("Tailscale on this computer"),
            tr("Installed and running.").into(),
            match st {
                "" => tr("Looking\u{2026}").into(),
                "missing" => tr("Not installed yet. tabit installs it for you, and asks for your password.").into(),
                _ => tr("Installed, but not running. tabit starts it for you.").into(),
            },
        ),
        step(
            logged,
            tr("Log in to Tailscale"),
            if who.is_empty() { tr("Logged in.").into() } else { trf(format!("Logged in as {who}.")) },
            match st {
                "off" => tr("Tailscale is turned off here. tabit turns it on.").into(),
                "approve" => tr("This computer waits for approval in the Tailscale admin console.").into(),
                _ => tr("tabit opens the login page for you. A free account is enough.").into(),
            },
        ),
        step(online, tr("tabit's own address"), v.url.clone(), tr("tabit gets one for you. Only your own login can open it.").into()),
        phone_step(v, &who),
        opened_step(v, online),
    ];
    // the setup's own news belongs to the first step that is not done
    if let Some(s) = out[..3].iter_mut().find(|s| s.mark != Mark::Done) {
        let news = v.detail.strip_prefix("Tailscale setup: ").unwrap_or(&v.detail);
        match v.state.as_str() {
            _ if v.blocked => {
                s.mark = Mark::Stop;
                s.text = tr("tabit was started with --no-remote. Start it without that to use this.").into();
            }
            "connecting" => {
                s.mark = Mark::Now;
                if !news.is_empty() {
                    s.text = capital(&trf(news));
                }
            }
            "failed" if v.on => {
                s.mark = if v.pending.is_some() { Mark::Now } else { Mark::Stop };
                s.text = capital(&trf(news));
            }
            _ => {}
        }
        if let Some((what, page)) = v.pending.as_ref().filter(|_| v.on && !v.blocked) {
            s.text = trf(format!("Your turn: {what}."));
            s.page = Some(page.clone());
        }
    }
    out
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

fn phone_step(v: &View, who: &str) -> Step {
    let phones = v.look.as_ref().map(|l| l.phones.as_slice()).unwrap_or_default();
    let on: Vec<&str> = phones.iter().filter(|p| p.online).map(|p| p.name.as_str()).collect();
    let account = if who.is_empty() { "the same account as here".to_string() } else { format!("the same account: {who}") };
    let (mark, text) = if !on.is_empty() {
        (Mark::Done, trf(format!("Connected: {}.", on.join(", "))))
    } else if let Some(p) = phones.first() {
        (Mark::Todo, trf(format!("{} is not connected now. Open the Tailscale app there and turn it on, or scan the code to get the app on another phone.", p.name)))
    } else {
        (Mark::Todo, trf(format!("Scan the code to get the app. Then log in there with {account}.")))
    };
    Step { mark, title: tr("Tailscale app on the phone"), text, page: None }
}

fn opened_step(v: &View, online: bool) -> Step {
    let phones = v.look.as_ref().map(|l| l.phones.as_slice()).unwrap_or_default();
    let by = phones.iter().find(|p| p.ips.iter().any(|ip| v.openers.contains(ip)));
    let (mark, text) = match by {
        Some(p) => (Mark::Done, trf(format!("Opened on {}. To keep it as an app there: Share, then Add to Home Screen.", p.name))),
        None if online => (Mark::Todo, tr("Scan the code with the phone's camera.").to_string()),
        None => (Mark::Todo, tr("Comes when the steps above are done.").to_string()),
    };
    Step { mark, title: tr("Open tabit on the phone"), text, page: None }
}

/// Which code to show: tabit's address once it exists and a phone could
/// use it, else the app's page. `pick`: the user's own choice wins.
pub fn shows_address(v: &View, pick: Option<bool>) -> bool {
    let has = v.state == "online" && !v.url.is_empty();
    has && pick.unwrap_or_else(|| v.look.as_ref().is_some_and(|l| l.phones.iter().any(|p| p.online)))
}

/// The button under the steps; None: nothing to press now.
pub fn main_button(v: &View) -> Option<&'static str> {
    if v.blocked {
        return None;
    }
    match v.state.as_str() {
        _ if !v.on => Some(tr("Turn on")),
        "online" | "connecting" => None,
        _ => Some(tr("Try again")),
    }
}

/// `text` as a QR code: SVG, black on white with the quiet edge a camera
/// needs, whatever the theme.
pub fn qr_svg(text: &str) -> Option<String> {
    let qr = qrcodegen::QrCode::encode_text(text, qrcodegen::QrCodeEcc::Medium).ok()?;
    let n = qr.size();
    let mut path = String::new();
    for y in 0..n {
        for x in 0..n {
            if qr.get_module(x, y) {
                path.push_str(&format!("M{},{}h1v1h-1z", x + 4, y + 4));
            }
        }
    }
    let side = n + 8;
    Some(format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {side} {side}\" shape-rendering=\"crispEdges\">\
         <rect width=\"{side}\" height=\"{side}\" fill=\"#fff\"/><path d=\"{path}\" fill=\"#000\"/></svg>"
    ))
}

/// The setup's question while it waits in the window.
struct Ask {
    job: u64,
    steps: Vec<String>,
    tx: Sender<bool>,
}

struct Win {
    win: *mut c_void,
    marks: [*mut c_void; 5],
    texts: [*mut c_void; 5],
    copy: *mut c_void,
    go: *mut c_void,
    /// The question's box, its text and its Go on.
    ask_box: *mut c_void,
    ask_text: *mut c_void,
    ask_yes: *mut c_void,
    qr_img: *mut c_void,
    qr_text: *mut c_void,
    tabs: [*mut c_void; 2],
    send: *mut c_void,
    /// The code drawn now.
    qr_of: String,
    pick: Option<bool>,
    look: Option<Look>,
    ask: Option<Ask>,
}

thread_local! {
    static OPEN: RefCell<Option<Win>> = const { RefCell::new(None) };
    /// `draw` sets the buttons itself: their handlers must not answer.
    static DRAWING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
static LOOKING: AtomicBool = AtomicBool::new(false);

extern "C" {
    fn gtk_image_new() -> *mut c_void;
    fn gtk_image_set_from_pixbuf(img: *mut c_void, pb: *mut c_void);
    fn gtk_window_set_resizable(w: *mut c_void, on: c_int);
    fn gtk_window_set_type_hint(w: *mut c_void, hint: c_int);
    fn g_object_unref(o: *mut c_void);
    fn gtk_window_group_new() -> *mut c_void;
    fn gtk_window_group_add_window(group: *mut c_void, w: *mut c_void);
}

pub fn is_open() -> bool {
    OPEN.with(|o| o.borrow().is_some())
}

/// Open the window (or bring it forward). GTK thread.
pub fn open() {
    if let Some(w) = OPEN.with(|o| o.borrow().as_ref().map(|w| w.win)) {
        unsafe { gtk_window_present(w) };
        return;
    }
    let settings = crate::remote_panel::open_dialog();
    let Some(parent) = settings.or_else(crate::app::main_window) else { return };
    build(parent);
    look_again();
    timeout_add(LOOK_EVERY_MS, || {
        look_again();
        is_open()
    });
    refresh();
}

fn build(parent: *mut c_void) {
    use crate::ui_util::{ffi as uf, hint_label, label_left, set_margin};
    unsafe {
        let win = gtk_window_new(0);
        gtk_window_set_title(win, cstr(tr("Connect your phone")).as_ptr());
        gtk_window_set_transient_for(win, parent);
        // a group of its own: Settings, +AI or a question that is open (or
        // opens later) blocks the windows of its own group only, never this
        // one. The group lives as long as its window
        let group = gtk_window_group_new();
        gtk_window_group_add_window(group, win);
        g_object_unref(group);
        gtk_window_set_type_hint(win, 1); // GDK_WINDOW_TYPE_HINT_DIALOG
        gtk_window_set_position(win, GTK_WIN_POS_CENTER_ON_PARENT);
        gtk_window_set_resizable(win, 0);
        let all = gtk_box_new(GTK_ORIENTATION_VERTICAL, 14);
        set_margin(all, 18);
        let cols = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 26);

        // left: the steps
        let left = gtk_box_new(GTK_ORIENTATION_VERTICAL, 12);
        // as wide with the copy button as without: the window keeps its size
        tabit_vte::gtk::gtk_widget_set_size_request(left, 350, -1);
        let (mut marks, mut texts) = ([std::ptr::null_mut(); 5], [std::ptr::null_mut(); 5]);
        let copy = crate::ui_util::flat_icon_button("edit-copy-symbolic", tr("Copy the address"));
        for (i, s) in steps(&View::default()).iter().enumerate() {
            let row = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 10);
            marks[i] = gtk_label_new(cstr("").as_ptr());
            tabit_vte::gtk::gtk_widget_set_valign(marks[i], 1); // GTK_ALIGN_START
            tabit_vte::gtk::gtk_widget_set_size_request(marks[i], 20, -1);
            let col = gtk_box_new(GTK_ORIENTATION_VERTICAL, 2);
            let title = label_left("");
            uf::gtk_label_set_markup(title, cstr(&format!("<b>{}</b>", esc(s.title))).as_ptr());
            texts[i] = hint_label("");
            uf::gtk_label_set_line_wrap(texts[i], 1);
            tabit_vte::gtk::gtk_label_set_width_chars(texts[i], 44);
            uf::gtk_label_set_max_width_chars(texts[i], 44);
            gtk_box_pack_start(col, title, 0, 0, 0);
            gtk_box_pack_start(col, texts[i], 0, 0, 0);
            gtk_box_pack_start(row, marks[i], 0, 0, 0);
            gtk_box_pack_start(row, col, 1, 1, 0);
            if i == 2 {
                gtk_box_pack_start(row, copy, 0, 0, 0);
                gtk_widget_set_no_show_all(copy, 1);
            }
            gtk_box_pack_start(left, row, 0, 0, 0);
        }
        connect_void(copy, "clicked", || {
            crate::remote_setup::on_app(|app| crate::settings_extra::copy_text(&app.phone_view().url));
        });

        // the setup's question, when it has one
        let ask_box = gtk_box_new(GTK_ORIENTATION_VERTICAL, 8);
        let ask_text = label_left("");
        uf::gtk_label_set_line_wrap(ask_text, 1);
        uf::gtk_label_set_max_width_chars(ask_text, 48);
        let ask_row = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 8);
        let yes = gtk_button_new_with_label(cstr(tr("Go on")).as_ptr());
        add_class(yes, "suggested-action");
        let no = gtk_button_new_with_label(cstr(tr("Not now")).as_ptr());
        gtk_box_pack_start(ask_row, yes, 0, 0, 0);
        gtk_box_pack_start(ask_row, no, 0, 0, 0);
        gtk_box_pack_start(ask_box, ask_text, 0, 0, 0);
        gtk_box_pack_start(ask_box, ask_row, 0, 0, 0);
        gtk_widget_show_all(ask_box);
        gtk_widget_set_no_show_all(ask_box, 1);
        gtk_widget_set_visible(ask_box, 0);
        connect_void(yes, "clicked", || answer(true));
        connect_void(no, "clicked", || answer(false));
        gtk_box_pack_start(left, ask_box, 0, 0, 0);

        let go_row = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 0);
        let go = gtk_button_new_with_label(cstr(tr("Turn on")).as_ptr());
        add_class(go, "suggested-action");
        gtk_widget_set_no_show_all(go, 1);
        connect_void(go, "clicked", || crate::remote_setup::on_app(|app| app.remote_try_again()));
        gtk_box_pack_start(go_row, go, 0, 0, 0);
        gtk_box_pack_start(left, go_row, 0, 0, 0);

        // right: the code, and which one
        let right = gtk_box_new(GTK_ORIENTATION_VERTICAL, 8);
        let tab_row = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 0);
        add_class(tab_row, "linked");
        let tabs = [
            gtk_toggle_button_new_with_label(cstr(tr("1. Get Tailscale")).as_ptr()),
            gtk_toggle_button_new_with_label(cstr(tr("2. Open tabit")).as_ptr()),
        ];
        for (i, t) in tabs.into_iter().enumerate() {
            gtk_box_pack_start(tab_row, t, 1, 1, 0);
            connect_void(t, "clicked", move || pick(i == 1));
        }
        let qr_img = gtk_image_new();
        tabit_vte::gtk::gtk_widget_set_size_request(qr_img, QR_SIZE, QR_SIZE);
        let qr_text = hint_label("");
        gtk_label_set_xalign(qr_text, 0.5);
        uf::gtk_label_set_line_wrap(qr_text, 1);
        uf::gtk_label_set_max_width_chars(qr_text, 34);
        gtk_box_pack_start(right, tab_row, 0, 0, 0);
        gtk_box_pack_start(right, qr_img, 0, 0, 0);
        gtk_box_pack_start(right, qr_text, 0, 0, 0);

        gtk_box_pack_start(cols, left, 1, 1, 0);
        gtk_box_pack_start(cols, right, 0, 0, 0);
        gtk_box_pack_start(all, cols, 1, 1, 0);

        let send = gtk_check_button_new_with_label(cstr(tr("Let the phone type into tabs (Tabit Chat needs this)")).as_ptr());
        gtk_widget_set_tooltip_text(
            send,
            cstr(tr("Without it the phone only shows your tabs. With it the phone can chat with the AI tabs and type into any terminal: \
                  that is a remote shell on this computer, for your own Tailscale login only."))
            .as_ptr(),
        );
        connect_void(send, "toggled", move || {
            if DRAWING.with(|d| d.get()) {
                return;
            }
            let on = gtk_toggle_button_get_active(send) != 0;
            crate::remote_setup::on_app(move |app| app.remote_save_setting("remote_send", on));
            crate::remote_panel::tick_send(on);
        });
        let foot = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 8);
        let close = gtk_button_new_with_label(cstr(tr("Close")).as_ptr());
        connect_void(close, "clicked", close_window);
        gtk_box_pack_start(foot, send, 1, 1, 0);
        gtk_box_pack_end(foot, close, 0, 0, 0);
        gtk_box_pack_start(all, foot, 0, 0, 0);
        gtk_container_add(win, all);

        connect_event(win, "key-press-event", |ev| {
            let esc = tabit_vte::gtk::event_key(ev).0 == 0xff1b;
            if esc {
                idle_add(close_window);
            }
            esc
        });
        // however it goes away: an unanswered question is a "not now"
        connect_void(win, "destroy", || {
            let ask = OPEN.with(|o| o.borrow_mut().take()).and_then(|w| w.ask);
            if let Some(a) = ask {
                let _ = a.tx.send(false);
            }
        });
        OPEN.with(|o| {
            *o.borrow_mut() = Some(Win {
                win,
                marks,
                texts,
                copy,
                go,
                ask_box,
                ask_text,
                ask_yes: yes,
                qr_img,
                qr_text,
                tabs,
                send,
                qr_of: String::new(),
                pick: None,
                look: None,
                ask: None,
            })
        });
        gtk_widget_show_all(win);
    }
}

fn close_window() {
    if let Some(w) = OPEN.with(|o| o.borrow().as_ref().map(|w| w.win)) {
        unsafe { gtk_widget_destroy(w) };
    }
}

fn pick(address: bool) {
    if DRAWING.with(|d| d.get()) {
        return;
    }
    OPEN.with(|o| {
        if let Some(w) = o.borrow_mut().as_mut() {
            w.pick = Some(address);
        }
    });
    refresh();
}

/// The setup asks (GTK thread): the window shows it, opened when needed.
pub fn ask(job: u64, steps: Vec<String>, tx: Sender<bool>) {
    open();
    let left = OPEN.with(|o| match o.borrow_mut().as_mut() {
        Some(w) => {
            // an older job's question is void
            if let Some(old) = w.ask.replace(Ask { job, steps, tx }) {
                let _ = old.tx.send(false);
            }
            None
        }
        None => Some(tx),
    });
    if let Some(tx) = left {
        let _ = tx.send(false); // no window to ask in
    }
    refresh();
    // Enter says yes, Esc says not now
    OPEN.with(|o| {
        if let Some(w) = o.borrow().as_ref() {
            unsafe { gtk_widget_grab_focus(w.ask_yes) };
        }
    });
}

/// Job `job` no longer waits for its answer.
pub fn drop_ask(job: u64) {
    OPEN.with(|o| {
        if let Some(w) = o.borrow_mut().as_mut() {
            if w.ask.as_ref().is_some_and(|a| a.job == job) {
                w.ask = None;
            }
        }
    });
    refresh();
}

fn answer(yes: bool) {
    let a = OPEN.with(|o| o.borrow_mut().as_mut().and_then(|w| w.ask.take()));
    if let Some(a) = a {
        let _ = a.tx.send(yes);
    }
    refresh();
}

fn look_again() {
    if !is_open() || LOOKING.swap(true, Ordering::AcqRel) {
        return;
    }
    std::thread::spawn(|| {
        let look = tailscale::look(&SystemRunner);
        LOOKING.store(false, Ordering::Release);
        idle_add(move || {
            OPEN.with(|o| {
                if let Some(w) = o.borrow_mut().as_mut() {
                    w.look = Some(look);
                }
            });
            refresh();
        });
    });
}

/// Draw again with what is known now. Does nothing while the window is shut.
pub fn refresh() {
    if is_open() {
        crate::remote_setup::on_app(|app| draw(app.phone_view(), app.setting_on("remote_send")));
    }
}

fn draw(mut v: View, send: bool) {
    OPEN.with(|o| {
        let mut o = o.borrow_mut();
        let Some(w) = o.as_mut() else { return };
        v.look = w.look.clone();
        DRAWING.with(|d| d.set(true));
        unsafe { w.draw(&v, send) };
        DRAWING.with(|d| d.set(false));
    });
}

impl Win {
    unsafe fn draw(&mut self, v: &View, send: bool) {
        use crate::ui_util::ffi as uf;
        let mut all = steps(v);
        if self.ask.is_some() {
            if let Some(s) = all.iter_mut().find(|s| s.mark != Mark::Done) {
                s.text = tr("Your turn: answer the question below.").into();
            }
        }
        for (i, s) in all.iter().enumerate() {
            let (sign, color) = match s.mark {
                Mark::Done => ("\u{2713}", "#9ece6a"),
                Mark::Now => ("\u{25cf}", "#e0af68"),
                Mark::Stop => ("\u{2715}", "#f7768e"),
                Mark::Todo => ("\u{25cb}", "#565f89"),
            };
            let mark = format!("<span foreground=\"{}\" weight=\"bold\">{sign}</span>", crate::theme::ink(color));
            uf::gtk_label_set_markup(self.marks[i], cstr(&mark).as_ptr());
            let mut text = esc(&s.text);
            if i == 2 && s.mark == Mark::Done {
                text = format!("<a href=\"{0}\">{0}</a>", esc(&s.text));
            }
            if let Some(p) = &s.page {
                text.push_str(&format!(" <a href=\"{}\">{}</a>", esc(p), tr("Open the page")));
            }
            uf::gtk_label_set_markup(self.texts[i], cstr(&text).as_ptr());
        }
        gtk_widget_set_visible(self.copy, i32::from(all[2].mark == Mark::Done));
        gtk_widget_set_visible(self.ask_box, i32::from(self.ask.is_some()));
        if let Some(a) = &self.ask {
            let (head, body) = crate::remote_setup::consent_text(&a.steps);
            uf::gtk_label_set_markup(self.ask_text, cstr(&format!("<b>{}</b>\n{}", esc(head), esc(&body))).as_ptr());
        }
        let btn = main_button(v).filter(|_| self.ask.is_none());
        gtk_widget_set_visible(self.go, i32::from(btn.is_some()));
        if let Some(b) = btn {
            uf::gtk_button_set_label(self.go, cstr(b).as_ptr());
        }
        gtk_toggle_button_set_active(self.send, i32::from(send));

        let address = shows_address(v, self.pick);
        gtk_toggle_button_set_active(self.tabs[0], i32::from(!address));
        gtk_toggle_button_set_active(self.tabs[1], i32::from(address));
        let has = v.state == "online" && !v.url.is_empty();
        tabit_vte::gtk::gtk_widget_set_sensitive(self.tabs[1], i32::from(has));
        let (code, say) = if address {
            (v.url.as_str(), tr("Point the phone's camera here to open tabit. Tailscale must be on there."))
        } else {
            (APP_URL, tr("Point the phone's camera here to get the free Tailscale app. This changes by itself when the phone is in."))
        };
        if self.qr_of != code {
            self.qr_of = code.to_string();
            let pb = qr_svg(code).map(|s| pixbuf_from_svg(s.as_bytes(), QR_SIZE)).unwrap_or(std::ptr::null_mut());
            gtk_image_set_from_pixbuf(self.qr_img, pb); // NULL: an empty picture
            if !pb.is_null() {
                g_object_unref(pb);
            }
            gtk_widget_set_tooltip_text(self.qr_img, cstr(code).as_ptr());
        }
        uf::gtk_label_set_markup(self.qr_text, cstr(&esc(say)).as_ptr());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tabit_server::tailscale::{Phone, TsState};

    fn look(state: &str, owner: Option<&str>, phones: &[(&str, bool)]) -> Option<Look> {
        Some(Look {
            state: TsState { state: state.into(), text: String::new(), notes: Vec::new() },
            owner: owner.map(str::to_string),
            phones: phones.iter().map(|(n, on)| Phone { name: n.to_string(), online: *on, ips: vec![format!("ip-{n}")] }).collect(),
        })
    }
    fn marks(v: &View) -> Vec<Mark> {
        steps(v).iter().map(|s| s.mark).collect()
    }

    #[test]
    fn the_steps_follow_the_way_from_nothing_to_the_phone() {
        use Mark::*;
        let mut v = View { look: look("missing", None, &[]), state: "off".into(), ..View::default() };
        assert_eq!(marks(&v), [Todo; 5]);
        assert_eq!(main_button(&v), Some("Turn on"));
        assert!(steps(&v)[0].text.contains("Not installed"));
        // installing
        v = View { on: true, state: "connecting".into(), detail: "installing Tailscale\u{2026}".into(), ..v };
        assert_eq!(marks(&v), [Now, Todo, Todo, Todo, Todo]);
        assert_eq!((steps(&v)[0].text.as_str(), main_button(&v)), ("Installing Tailscale\u{2026}", None));
        // the login page waits
        v.look = look("login", None, &[]);
        v.pending = Some(("log in to Tailscale".into(), "https://login.tailscale.com/a/x".into()));
        let s = steps(&v);
        assert_eq!((s[0].mark, s[1].mark, s[1].page.as_deref()), (Done, Now, Some("https://login.tailscale.com/a/x")));
        // published, no phone yet: the app's code
        v = View { look: look("ok", Some("me@x"), &[]), state: "online".into(), url: "https://box.t.ts.net/".into(), on: true, ..View::default() };
        assert_eq!(marks(&v), [Done, Done, Done, Todo, Todo]);
        assert!(!shows_address(&v, None) && steps(&v)[3].text.contains("me@x"));
        // the phone is in: the address' code comes by itself, the user's choice wins
        v.look = look("ok", Some("me@x"), &[("iphone", true)]);
        assert!(shows_address(&v, None) && !shows_address(&v, Some(false)));
        assert_eq!(marks(&v), [Done, Done, Done, Done, Todo]);
        // opened by something else than an own phone (this computer): not done
        v.openers = vec!["ip-other".into()];
        assert_eq!(steps(&v)[4].mark, Todo);
        v.openers = vec!["ip-iphone".into(), "ip-laptop".into()];
        assert_eq!(marks(&v), [Done; 5]);
    }

    #[test]
    fn a_stopped_step_says_why_and_offers_another_try() {
        let mut v = View {
            look: look("missing", None, &[]),
            state: "failed".into(),
            detail: "Tailscale setup: sudo: no password was provided".into(),
            on: true,
            ..View::default()
        };
        let s = steps(&v);
        assert_eq!((s[0].mark, s[0].text.as_str()), (Mark::Stop, "Sudo: no password was provided"));
        assert_eq!(main_button(&v), Some("Try again"));
        // Tailscale stopped after it worked: the address is not "done" any more
        v = View { look: look("off", Some("me@x"), &[("iphone", false)]), detail: "Tailscale was turned off on this computer".into(), url: "https://b/".into(), ..v };
        let s = steps(&v);
        assert_eq!((s[1].mark, s[2].mark), (Mark::Stop, Mark::Todo));
        assert!(s[3].text.contains("iphone is not connected") && !shows_address(&v, Some(true)));
        v.blocked = true;
        assert_eq!(main_button(&v), None);
    }

    #[test]
    fn the_code_is_black_on_white_with_a_quiet_edge() {
        let s = qr_svg("https://box.tail1.ts.net/").unwrap();
        assert!(s.contains("fill=\"#fff\"") && s.contains("fill=\"#000\""));
        // the top left finder pattern starts after the 4 quiet modules
        assert!(s.contains("M4,4h1v1h-1z") && !s.contains("M3,") && !s.contains(",3h1"));
    }
}
