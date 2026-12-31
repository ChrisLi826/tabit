//! "Your knowledge base": the guide that makes the notes' folder. Three
//! ways: the notes that are here already, a private GitHub repository (log
//! in, make a new one or pick one), or this computer only. Also the state
//! lines and the buttons of Settings > Knowledge.

use libc::{c_int, c_void};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use crate::accounts::AccountDirs;
use crate::remote_setup::markup_escape as esc;
use crate::session::expand_tilde;
use tabit_core::lang::{tr, trf};
use tabit_core::config::{config_dir, load_settings, save_settings, share_dir};
use tabit_server::kb_curator::Writer;
use tabit_server::kb_tidy::Who;
use tabit_server::tailscale::SystemRunner;
use tabit_server::{kb, kb_git, kb_github};
use tabit_vte::events::{connect_event, connect_int, connect_void, idle_add};
use tabit_vte::gtk::{
    add_class, cstr, file_chooser_filename, gtk_box_new, gtk_box_pack_end, gtk_box_pack_start, gtk_button_new_with_label,
    gtk_check_button_new_with_label, gtk_combo_box_get_active_id, gtk_combo_box_set_active_id, gtk_combo_box_text_append, gtk_container_add, gtk_entry_get_text, gtk_entry_new,
    gtk_entry_set_placeholder_text, gtk_entry_set_text, gtk_file_chooser_set_current_folder, gtk_label_new, gtk_label_set_text, gtk_label_set_xalign,
    gtk_toggle_button_get_active, gtk_toggle_button_set_active, gtk_widget_destroy, gtk_widget_set_no_show_all,
    gtk_widget_set_sensitive, gtk_widget_set_tooltip_text, gtk_widget_set_visible, gtk_widget_show_all, gtk_window_new,
    gtk_window_present, gtk_window_set_modal, gtk_window_set_position, gtk_window_set_title, gtk_window_set_transient_for, new_file_chooser,
    ptr_to_string, GTK_ORIENTATION_HORIZONTAL, GTK_ORIENTATION_VERTICAL, GTK_RESPONSE_OK, GTK_WIN_POS_CENTER_ON_PARENT,
};

extern "C" {
    fn gtk_window_set_resizable(w: *mut c_void, on: c_int);
    fn gtk_window_set_type_hint(w: *mut c_void, hint: c_int);
    fn gtk_window_group_new() -> *mut c_void;
    fn gtk_window_group_add_window(group: *mut c_void, w: *mut c_void);
    fn g_object_unref(o: *mut c_void);
    fn gtk_combo_box_text_new_with_entry() -> *mut c_void;
    fn gtk_combo_box_text_remove_all(c: *mut c_void);
    fn gtk_bin_get_child(bin: *mut c_void) -> *mut c_void;
    fn gtk_label_set_selectable(l: *mut c_void, on: c_int);
}

const SELECT_FOLDER: c_int = 2; // GTK_FILE_CHOOSER_ACTION_SELECT_FOLDER
const PUBLIC: &str = " (public)";

#[derive(Clone, Copy)]
struct Ui {
    win: *mut c_void,
    have: *mut c_void,
    hub: *mut c_void,
    local: *mut c_void,
    hub_box: *mut c_void,
    who: *mut c_void,
    login: *mut c_void,
    code_row: *mut c_void,
    code: *mut c_void,
    name: *mut c_void,
    pick: *mut c_void,
    combo: *mut c_void,
    dir_row: *mut c_void,
    dir: *mut c_void,
    ai: *mut c_void,
    writer: WriterRow,
    status: *mut c_void,
    go: *mut c_void,
}

#[derive(Default)]
struct State {
    /// Notes that are here already.
    found: Option<PathBuf>,
    gh: Option<String>,
    /// None: not asked yet, or being asked.
    asked: bool,
    login: Option<String>,
    /// The line beside the login button, when there is something to say.
    news: String,
    code: String,
    logging_in: bool,
    busy: bool,
    done: bool,
    status: String,
    bad: bool,
}

thread_local! {
    static OPEN: RefCell<Option<(Ui, State)>> = const { RefCell::new(None) };
    static STOP: RefCell<Arc<AtomicBool>> = RefCell::new(Arc::new(AtomicBool::new(false)));
    static PANEL: Cell<Option<Panel>> = const { Cell::new(None) };
}

/// What "Set up" does.
#[derive(Debug, Clone, PartialEq)]
enum Plan {
    Have(PathBuf),
    Local(PathBuf),
    New { dir: PathBuf, name: String, owner: String },
    Pick { dir: PathBuf, repo: String },
}

enum Out {
    Done(String),
    Failed(String),
    /// Ask first: (title, text, the button that says yes, what it allows).
    Ask(&'static str, String, &'static str, u8),
}

/// What the person said yes to already.
const PUBLIC_OK: u8 = 1;
const ALL_FILES_OK: u8 = 2;

fn short(p: &Path) -> String {
    let home = expand_tilde("~");
    match p.strip_prefix(&home) {
        Ok(r) if !home.is_empty() => format!("~/{}", r.display()),
        _ => p.display().to_string(),
    }
}

fn full(typed: &str) -> PathBuf {
    PathBuf::from(expand_tilde(typed.trim()))
}

fn holds_notes(d: &Path) -> bool {
    d.is_dir() && kb::folder_problem(d).is_none() && std::fs::read_dir(d).is_ok_and(|mut l| l.next().is_some())
}

/// "818 notes · GitHub: me/notes", for a folder of notes.
pub fn describe(dir: &Path) -> String {
    let n = kb::files(dir).len();
    let from = kb_git::origin(&SystemRunner, dir);
    let place = if from.is_empty() {
        tr("this computer only").to_string()
    } else {
        let name = from.trim_end_matches(".git").rsplit(['/', ':']).take(2).collect::<Vec<_>>();
        let hub = if from.contains("github.com") { "GitHub" } else { "git" };
        format!("{hub}: {}", name.into_iter().rev().collect::<Vec<_>>().join("/"))
    };
    trf(format!("{n} note{} \u{b7} {place}", if n == 1 { "" } else { "s" }))
}

/// The question before notes go to a place that others can read.
fn public_question(url: &str, ok: u8) -> Option<Out> {
    if url.is_empty() || ok & PUBLIC_OK != 0 {
        return None;
    }
    let name = url.trim_end_matches(".git");
    Some(match kb_git::is_public(&SystemRunner, url) {
        Some(false) => return None,
        Some(true) => Out::Ask(
            tr("That repository is public"),
            trf(format!("Everybody on the internet can read {name}.\nNotes about your work belong in a private one.")),
            tr("Use it anyway"),
            PUBLIC_OK,
        ),
        None => Out::Ask(
            tr("Is that repository private?"),
            trf(format!("tabit could not find out who can read {name}: the server did not answer.\nNotes about your work belong in a private one.")),
            tr("Use it"),
            PUBLIC_OK,
        ),
    })
}

/// The question before a folder that is in use goes to GitHub as a whole.
fn all_files_question(dir: &Path, ok: u8) -> Result<Option<Out>, String> {
    let n = kb_git::can_take(&SystemRunner, dir)?;
    Ok((n > 0 && ok & ALL_FILES_OK == 0).then(|| {
        Out::Ask(
            tr("Send the whole folder?"),
            trf(format!("Send all of {} to GitHub?\nIt holds {n} file{} already. Everything in it goes there, not only the notes.", short(dir), if n == 1 { "" } else { "s" })),
            tr("Send all of it"),
            ALL_FILES_OK,
        )
    }))
}

fn work(plan: &Plan, gh: Option<&str>, ok: u8) -> Out {
    let r = SystemRunner;
    let helper = gh.map(kb_github::helper);
    let done = match plan {
        Plan::Have(dir) => match public_question(&kb_git::origin(&r, dir), ok) {
            Some(q) => Ok(q),
            None => Ok(Out::Done(tr("Your notes are ready.").into())),
        },
        Plan::Local(dir) => kb_git::set_up(&r, dir, "", None).map(Out::Done),
        Plan::New { dir, name, owner } => (|| {
            let gh = gh.ok_or(tr("Log in to GitHub first."))?;
            if let Some(q) = all_files_question(dir, ok)? {
                return Ok(q);
            }
            let repo = kb_github::create(&r, gh, owner, name)?;
            kb_git::set_up(&r, dir, &repo, helper.as_deref())
                .map_err(|e| trf(format!("{repo} is made on GitHub, but the folder is not ready: {e} Pick it under \u{201c}Use one I have\u{201d} to go on.")))?;
            Ok(Out::Done(match kb_git::sync(&r, dir, "Start the notes", None, false) {
                Ok(_) => trf(format!("Your notes are ready, here and in {repo} (private).")),
                Err(e @ kb_git::Stop::Held(_)) => trf(format!("Your notes are ready here. Not sent to GitHub yet: {e} Look at it, then press Sync on the notes page.")),
                Err(e) => trf(format!("Your notes are ready here. Sending them to GitHub did not work yet: {e}")),
            }))
        })(),
        Plan::Pick { dir, repo } => (|| {
            let url = kb_git::address(repo)?;
            if url.is_empty() {
                return Err(tr("Pick a repository, or type its address.").into());
            }
            if let Some(q) = public_question(&url, ok) {
                return Ok(q);
            }
            // the same repository again needs no question
            if kb_git::origin(&r, dir).is_empty() {
                if let Some(q) = all_files_question(dir, ok)? {
                    return Ok(q);
                }
            }
            kb_git::set_up(&r, dir, &url, helper.as_deref()).map(Out::Done)
        })(),
    };
    done.unwrap_or_else(Out::Failed)
}

/// A dim explanation that breaks its lines, so it never widens the window.
fn hint(text: &str, chars: c_int) -> *mut c_void {
    let l = crate::ui_util::hint_label(text);
    unsafe {
        crate::ui_util::ffi::gtk_label_set_line_wrap(l, 1);
        crate::ui_util::ffi::gtk_label_set_max_width_chars(l, chars);
    }
    l
}

fn on(w: *mut c_void) -> bool {
    unsafe { gtk_toggle_button_get_active(w) != 0 }
}

fn entry(w: *mut c_void) -> String {
    unsafe { ptr_to_string(gtk_entry_get_text(w)) }.trim().to_string()
}

/// Change the state, then draw. Nothing once the window is gone.
fn set(f: impl FnOnce(&mut State)) {
    let ui = OPEN.with(|o| {
        o.borrow_mut().as_mut().map(|(ui, st)| {
            f(st);
            *ui
        })
    });
    if ui.is_some() {
        draw();
    }
}

/// From a worker thread.
fn later(f: impl FnOnce(&mut State) + Send + 'static) {
    idle_add(move || set(f));
}

pub fn open() {
    if let Some(w) = OPEN.with(|o| o.borrow().as_ref().map(|(u, _)| u.win)) {
        unsafe { gtk_window_present(w) };
        return;
    }
    let Some(parent) = crate::remote_panel::open_dialog().or_else(crate::app::main_window) else { return };
    let s = load_settings(&config_dir().join("settings.json"));
    let found = Some(kb::folder(&s)).filter(|d| holds_notes(d));
    STOP.with(|x| *x.borrow_mut() = Arc::new(AtomicBool::new(false)));
    let ui = build(parent, found.as_deref(), &s);
    OPEN.with(|o| *o.borrow_mut() = Some((ui, State { found, ..State::default() })));
    draw();
    unsafe {
        gtk_widget_show_all(ui.win);
        gtk_window_present(ui.win);
    }
    if on(ui.hub) {
        ask_github();
    }
}

fn build(parent: *mut c_void, found: Option<&Path>, settings: &serde_json::Map<String, serde_json::Value>) -> Ui {
    use crate::ui_util::{ffi as uf, label_left, set_margin};
    unsafe {
        let win = gtk_window_new(0);
        gtk_window_set_title(win, cstr(tr("Your knowledge base")).as_ptr());
        gtk_window_set_transient_for(win, parent);
        let group = gtk_window_group_new(); // usable over a modal Settings, as the phone window
        gtk_window_group_add_window(group, win);
        g_object_unref(group);
        gtk_window_set_type_hint(win, 1);
        gtk_window_set_position(win, GTK_WIN_POS_CENTER_ON_PARENT);
        gtk_window_set_resizable(win, 0);
        let all = gtk_box_new(GTK_ORIENTATION_VERTICAL, 8);
        set_margin(all, 18);
        tabit_vte::gtk::gtk_widget_set_size_request(all, 520, -1);
        let pack = |b: *mut c_void, w: *mut c_void| gtk_box_pack_start(b, w, 0, 0, 0);
        let radio = |group: *mut c_void, text: &str| uf::gtk_radio_button_new_with_label_from_widget(group, cstr(text).as_ptr());
        let under = |text: &str| {
            let l = hint(text, 66);
            uf::gtk_widget_set_margin_start(l, 26);
            l
        };
        let head = label_left(tr("Where do your notes live?"));
        add_class(head, "section");
        pack(all, head);

        let have = radio(std::ptr::null_mut(), tr("Use the notes I have"));
        let have_sub = under(&found.map(|d| format!("{} \u{b7} {}", short(d), describe(d))).unwrap_or_default());
        pack(all, have);
        pack(all, have_sub);

        let hub = radio(have, tr("On this computer and on GitHub"));
        pack(all, hub);
        pack(all, under(tr("In a private repository of yours. The Sync button sends your notes there: safe if this disk dies, and on your other computers too.")));
        let hub_box = gtk_box_new(GTK_ORIENTATION_VERTICAL, 8);
        uf::gtk_widget_set_margin_start(hub_box, 26);
        let row = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 8);
        let who = label_left("");
        uf::gtk_label_set_line_wrap(who, 1);
        uf::gtk_label_set_max_width_chars(who, 48);
        let login = gtk_button_new_with_label(cstr(tr("Log in to GitHub")).as_ptr());
        gtk_widget_set_tooltip_text(
            login,
            cstr(tr("Opens GitHub's own page in the browser; tabit never sees your password. If this computer has no GitHub tool (gh), tabit fetches it first, about 13 MB.")).as_ptr(),
        );
        gtk_box_pack_start(row, who, 1, 1, 0);
        gtk_box_pack_end(row, login, 0, 0, 0);
        pack(hub_box, row);
        let code_row = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 8);
        let code = gtk_label_new(cstr("").as_ptr());
        gtk_label_set_selectable(code, 1);
        let copy = crate::ui_util::flat_icon_button("edit-copy-symbolic", tr("Copy the code"));
        let page = gtk_button_new_with_label(cstr(tr("Open the page")).as_ptr());
        pack(code_row, label_left(tr("Type this code there:")));
        pack(code_row, code);
        pack(code_row, copy);
        gtk_box_pack_end(code_row, page, 0, 0, 0);
        pack(hub_box, code_row);
        let new_row = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 8);
        let new = radio(std::ptr::null_mut(), tr("Make a new private one:"));
        let name = gtk_entry_new();
        gtk_entry_set_text(name, cstr("knowledge-base").as_ptr());
        pack(new_row, new);
        gtk_box_pack_start(new_row, name, 1, 1, 0);
        pack(hub_box, new_row);
        let pick_row = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 8);
        let pick = radio(new, tr("Use one I have:"));
        let combo = gtk_combo_box_text_new_with_entry();
        gtk_entry_set_placeholder_text(gtk_bin_get_child(combo), cstr(tr("you/notes, or git@\u{2026}")).as_ptr());
        pack(pick_row, pick);
        gtk_box_pack_start(pick_row, combo, 1, 1, 0);
        pack(hub_box, pick_row);
        pack(all, hub_box);

        let local = radio(have, tr("On this computer only"));
        pack(all, local);
        pack(all, under(tr("Nothing leaves this computer. GitHub can be added later.")));

        let dir_row = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 8);
        uf::gtk_widget_set_margin_top(dir_row, 8);
        let dir = gtk_entry_new();
        // notes that are on this computer only can go to GitHub from where they are
        let alone = found.filter(|d| kb_git::origin(&SystemRunner, d).is_empty()).map(Path::to_path_buf);
        gtk_entry_set_text(dir, cstr(&short(&alone.unwrap_or_else(fresh_dir))).as_ptr());
        let browse = gtk_button_new_with_label(cstr(tr("Choose\u{2026}")).as_ptr());
        pack(dir_row, label_left(tr("Folder:")));
        gtk_box_pack_start(dir_row, dir, 1, 1, 0);
        pack(dir_row, browse);
        pack(all, dir_row);

        let ai = gtk_check_button_new_with_label(cstr(tr(AI_LABEL)).as_ptr());
        gtk_widget_set_tooltip_text(ai, cstr(tr(AI_TIP)).as_ptr());
        let ai_on = settings.get("kb_ai").and_then(|v| v.as_bool()).unwrap_or(false);
        gtk_toggle_button_set_active(ai, c_int::from(ai_on));
        uf::gtk_widget_set_margin_top(ai, 8);
        pack(all, ai);
        let writer = WriterRow::new(settings, false);
        pack(all, writer.row);
        connect_void(ai, "toggled", draw);
        if let Some(h) = hook_note() {
            pack(all, under(&h));
        }

        let status = gtk_label_new(cstr("").as_ptr());
        gtk_label_set_xalign(status, 0.0);
        uf::gtk_label_set_line_wrap(status, 1);
        uf::gtk_label_set_max_width_chars(status, 62);
        uf::gtk_widget_set_margin_top(status, 6);
        pack(all, status);
        let foot = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 8);
        let go = gtk_button_new_with_label(cstr(tr("Set up")).as_ptr());
        add_class(go, "suggested-action");
        let close = gtk_button_new_with_label(cstr(tr("Close")).as_ptr());
        gtk_box_pack_end(foot, go, 0, 0, 0);
        gtk_box_pack_end(foot, close, 0, 0, 0);
        pack(all, foot);
        gtk_container_add(win, all);

        let ui = Ui { win, have, hub, local, hub_box, who, login, code_row, code, name, pick, combo, dir_row, dir, ai, writer, status, go };
        for w in [have, have_sub] {
            gtk_widget_set_no_show_all(w, 1);
            gtk_widget_set_visible(w, c_int::from(found.is_some()));
        }
        for w in [hub_box, login, code_row, dir_row, writer.row, status] {
            gtk_widget_show_all(w);
            gtk_widget_set_no_show_all(w, 1);
        }
        gtk_toggle_button_set_active(if found.is_some() { have } else { hub }, 1);
        for w in [have, hub, local] {
            connect_void(w, "toggled", move || {
                if !on(w) {
                    return;
                }
                set(|s| s.status.clear());
                if w == ui.hub && OPEN.with(|o| o.borrow().as_ref().is_some_and(|(_, s)| !s.asked)) {
                    ask_github();
                }
            });
        }
        // typing in a field means its choice
        for (field, choice) in [(name, new), (gtk_bin_get_child(combo), pick)] {
            connect_void(field, "changed", move || {
                if !entry(field).is_empty() && !on(choice) {
                    gtk_toggle_button_set_active(choice, 1);
                }
            });
        }
        connect_void(login, "clicked", log_in);
        connect_void(copy, "clicked", || {
            if let Some(c) = OPEN.with(|o| o.borrow().as_ref().map(|(_, s)| s.code.clone())) {
                crate::settings_extra::copy_text(&c);
            }
        });
        connect_void(page, "clicked", || {
            let _ = std::process::Command::new(crate::ui_util::OPEN).arg(kb_github::DEVICE_URL).spawn();
        });
        connect_void(browse, "clicked", move || {
            let ch = new_file_chooser(ui.win, tr("Folder for the notes"), SELECT_FOLDER, tr("Use this folder"));
            if ch.is_null() {
                return;
            }
            // it opens where the field says, else at home; never at "Recent",
            // where no folder can be picked
            let at = full(&entry(ui.dir));
            let at = at.ancestors().find(|p| p.is_dir()).map(Path::to_path_buf).unwrap_or_else(kb::home);
            gtk_file_chooser_set_current_folder(ch, cstr(&at.to_string_lossy()).as_ptr());
            gtk_window_set_modal(ch, 1);
            connect_int(ch, "response", move |resp| {
                let d = if resp == GTK_RESPONSE_OK { file_chooser_filename(ch) } else { None };
                gtk_widget_destroy(ch);
                if let Some(d) = d.filter(|_| OPEN.with(|o| o.borrow().is_some())) {
                    gtk_entry_set_text(ui.dir, cstr(&short(Path::new(&d))).as_ptr());
                }
            });
            gtk_widget_show_all(ch);
        });
        connect_void(go, "clicked", || go_clicked(0));
        connect_void(close, "clicked", close_window);
        connect_event(win, "key-press-event", |ev| {
            let esc = tabit_vte::gtk::event_key(ev).0 == 0xff1b;
            if esc {
                idle_add(close_window);
            }
            esc
        });
        connect_void(win, "destroy", || {
            STOP.with(|s| s.borrow().store(true, Ordering::Release));
            OPEN.with(|o| o.borrow_mut().take());
        });
        ui
    }
}

fn close_window() {
    if let Some(w) = OPEN.with(|o| o.borrow().as_ref().map(|(u, _)| u.win)) {
        unsafe { gtk_widget_destroy(w) };
    }
}

/// `~/tabit-kb`, or the next free name: a new home for notes.
fn fresh_dir() -> PathBuf {
    let base = PathBuf::from(expand_tilde("~/tabit-kb"));
    (1..50)
        .map(|n| if n == 1 { base.clone() } else { base.with_file_name(format!("tabit-kb-{n}")) })
        .find(|d| std::fs::read_dir(d).map_or(true, |mut l| l.next().is_none()))
        .unwrap_or(base)
}

fn draw() {
    OPEN.with(|o| {
        let Ok(b) = o.try_borrow() else { return };
        let Some((u, s)) = b.as_ref() else { return };
        let show = |w: *mut c_void, yes: bool| unsafe { gtk_widget_set_visible(w, c_int::from(yes)) };
        let live = |w: *mut c_void, yes: bool| unsafe { gtk_widget_set_sensitive(w, c_int::from(yes)) };
        let free = !s.busy && !s.done;
        show(u.hub_box, on(u.hub));
        show(u.dir_row, !on(u.have));
        show(u.writer.row, on(u.ai));
        for w in [u.have, u.hub, u.local, u.hub_box, u.dir_row, u.ai, u.writer.row] {
            live(w, free);
        }
        let who = match (&s.login, s.news.is_empty()) {
            (Some(n), _) => trf(format!("Logged in as {n}.")),
            (None, false) => trf(&s.news),
            (None, true) if !s.asked => tr("Looking for your GitHub login\u{2026}").into(),
            (None, true) => tr("Not logged in to GitHub yet.").into(),
        };
        unsafe { gtk_label_set_text(u.who, cstr(&who).as_ptr()) };
        show(u.login, s.asked && s.login.is_none());
        live(u.login, !s.logging_in);
        show(u.code_row, !s.code.is_empty() && s.login.is_none());
        let big = format!("<span size=\"x-large\" weight=\"bold\" font_family=\"monospace\">{}</span>", s.code);
        unsafe { crate::ui_util::ffi::gtk_label_set_markup(u.code, cstr(&big).as_ptr()) };
        let color = crate::theme::ink(if s.bad { "#f7768e" } else { "#9ece6a" });
        let said = esc(&trf(&s.status)); // it may come from git or GitHub
        let text = if s.busy { said } else { format!("<span foreground=\"{color}\">{said}</span>") };
        unsafe { crate::ui_util::ffi::gtk_label_set_markup(u.status, cstr(&text).as_ptr()) };
        show(u.status, !s.status.is_empty());
        unsafe { crate::ui_util::ffi::gtk_button_set_label(u.go, cstr(if s.done { tr("Open my notes") } else { tr("Set up") }).as_ptr()) };
        live(u.go, !s.busy);
    });
}

/// Is somebody logged in, and what repositories are there? (worker)
fn ask_github() {
    set(|s| {
        s.asked = false;
        s.news.clear();
    });
    std::thread::spawn(|| {
        let r = SystemRunner;
        let gh = kb_github::tool(&r, &share_dir());
        let who = gh.as_deref().map(|g| kb_github::who(&r, g)).unwrap_or(Ok(None));
        let list = match (&gh, &who) {
            (Some(g), Ok(Some(_))) => kb_github::repos(&r, g).unwrap_or_default(),
            _ => Vec::new(),
        };
        idle_add(move || {
            if let Some(u) = OPEN.with(|o| o.borrow().as_ref().map(|(u, _)| *u)) {
                unsafe {
                    gtk_combo_box_text_remove_all(u.combo);
                    for x in &list {
                        let t = format!("{}{}", x.name, if x.private { "" } else { tr(PUBLIC) });
                        gtk_combo_box_text_append(u.combo, std::ptr::null(), cstr(&t).as_ptr());
                    }
                }
            }
            set(move |s| {
                s.asked = true;
                s.logging_in = false;
                s.gh = gh;
                match who {
                    Ok(n) => s.login = n,
                    Err(e) => s.news = e,
                }
                if s.login.is_some() {
                    s.code.clear();
                }
            });
        });
    });
}

fn log_in() {
    set(|s| {
        s.logging_in = true;
        s.status.clear(); // "log in first"
        s.code.clear();
        s.news = tr("Asking GitHub for a code\u{2026}").into();
    });
    let stop = STOP.with(|s| Arc::clone(&s.borrow()));
    std::thread::spawn(move || {
        let r = SystemRunner;
        let share = share_dir();
        let failed = |e: String| {
            later(move |s| {
                s.logging_in = false;
                s.code.clear();
                s.news = e;
            })
        };
        let gh = match kb_github::tool(&r, &share) {
            Some(g) => g,
            None => {
                later(|s| s.news = tr("Getting GitHub's own tool (13 MB)\u{2026}").into());
                match kb_github::get_tool(&r, &share) {
                    Ok(g) => g,
                    Err(e) => return failed(e),
                }
            }
        };
        let mut on_code = |c: &str, open: bool| {
            let c = c.to_string();
            later(move |s| {
                s.code = c;
                s.news = tr("GitHub's page opens in the browser. Log in there and type the code.").into();
            });
            if open {
                let _ = std::process::Command::new(crate::ui_util::OPEN).arg(kb_github::DEVICE_URL).spawn();
            }
        };
        match kb_github::login(&r, &gh, &mut on_code, &|| stop.load(Ordering::Acquire)) {
            Ok(()) => {
                idle_add(ask_github);
            }
            Err(e) => failed(e),
        }
    });
}

/// What the window asks for now, or what is missing.
fn plan() -> Result<Plan, String> {
    let Some((u, found, login)) = OPEN.with(|o| o.borrow().as_ref().map(|(u, s)| (*u, s.found.clone(), s.login.clone()))) else {
        return Err(String::new());
    };
    if on(u.have) {
        return found.map(Plan::Have).ok_or_else(String::new);
    }
    let dir = full(&entry(u.dir));
    if let Some(why) = kb::folder_problem(&dir) {
        return Err(format!("{}: {why}", short(&dir)));
    }
    if on(u.local) {
        return Ok(Plan::Local(dir));
    }
    if on(u.pick) {
        let repo = entry(unsafe { gtk_bin_get_child(u.combo) });
        let repo = repo.strip_suffix(tr(PUBLIC)).unwrap_or(&repo).to_string();
        return if repo.is_empty() { Err(tr("Pick a repository, or type its address.").into()) } else { Ok(Plan::Pick { dir, repo }) };
    }
    let owner = login.ok_or(tr("Log in to GitHub first, or pick \u{201c}On this computer only\u{201d}."))?;
    Ok(Plan::New { dir, name: kb_github::repo_name(&entry(u.name))?, owner })
}

fn go_clicked(ok: u8) {
    let Some((done, gh, login)) = OPEN.with(|o| o.borrow().as_ref().map(|(_, s)| (s.done, s.gh.clone(), s.login.is_some()))) else { return };
    if done {
        close_window();
        crate::remote_setup::on_app(|app| app.open_page("kb"));
        return;
    }
    let plan = match plan() {
        Ok(p) => p,
        Err(e) => {
            return set(|s| {
                s.bad = true;
                s.status = e;
            })
        }
    };
    set(|s| {
        s.busy = true;
        s.bad = false;
        s.status = tr("Working on it\u{2026}").into();
    });
    std::thread::spawn(move || {
        let out = work(&plan, gh.as_deref().filter(|_| login), ok);
        idle_add(move || finished(&plan, out, ok));
    });
}

fn finished(plan: &Plan, out: Out, ok: u8) {
    let Some(u) = OPEN.with(|o| o.borrow().as_ref().map(|(u, _)| *u)) else {
        // closed meanwhile: what was made is used all the same
        if matches!(out, Out::Done(_)) {
            keep(plan, None);
        }
        return;
    };
    match out {
        Out::Done(text) => {
            keep(plan, Some((on(u.ai), u.writer.picked())));
            set(|s| {
                (s.busy, s.done, s.bad) = (false, true, false);
                s.status = text;
            });
        }
        Out::Failed(e) => set(|s| {
            (s.busy, s.bad) = (false, true);
            s.status = e;
        }),
        Out::Ask(title, text, yes, more) => {
            set(|s| {
                s.busy = false;
                s.status.clear();
            });
            if crate::ui_util::settings_confirm(u.win, title, &text, yes) {
                go_clicked(ok | more);
            }
        }
    }
}

/// The knowledge base is on now, saved and shown.
fn keep(plan: &Plan, ai: Option<(bool, (String, String))>) {
    let dir = match plan {
        Plan::Have(d) | Plan::Local(d) | Plan::New { dir: d, .. } | Plan::Pick { dir: d, .. } => short(d),
    };
    let mut m = serde_json::Map::new();
    m.insert("kb_on".into(), true.into());
    m.insert("kb_dir".into(), dir.into());
    if let Some((ai, (who, model))) = ai {
        m.insert("kb_ai".into(), ai.into());
        m.insert("kb_ai_account".into(), who.into());
        m.insert("kb_ai_model".into(), model.into());
    }
    crate::remote_setup::on_app(move |app| {
        for (k, v) in &m {
            app.settings.insert(k.clone(), v.clone());
        }
        let _ = save_settings(&app.cfg_dir.join("settings.json"), &m);
        app.kb_ready();
        idle_add(refresh_panel);
    });
}

const AI_LABEL: &str = "Let an AI add notes by itself when a conversation rests (uses tokens)";
const AI_TIP: &str = "When an AI tab is closed, starts a new conversation or rests for 30 minutes, a short run of the AI below reads what was \
said since the last time and writes down what is worth keeping, often nothing. At most 12 runs a day, only after enough new text. It sees a \
copy of your notes and nothing else of this computer. Off by default.";
const WHO_TIP: &str = "The account whose tokens are used: one of the logins in Settings > AI. It reads the talk of all your AI tabs, also of \
those that run on another account.";

const TIDY_LABEL: &str = "Tidy my notes every day at 06:00 with their own setup/kb_organize.sh (uses tokens)";
const TIDY_TIP: &str = "For notes that bring this script. It starts the AI below with everything you can do on this computer: it is not shut in. \
A short one every day, a long one on Sunday. When tabit is closed at 06:00 it is made up for later. Off by default.";
const TIDY_WHO_TIP: &str = "The account whose tokens are used: one of the logins in Settings > AI.";

thread_local! {
    /// The "Written by" rows on the screen (Settings, the guide).
    static ROWS: RefCell<Vec<WriterRow>> = const { RefCell::new(Vec::new()) };
}
/// Antigravity's models, once it was asked for them.
static AGY_MODELS: std::sync::Mutex<Option<Vec<(String, String)>>> = std::sync::Mutex::new(None);

/// "Written by": which account, and which of its models. The daily tidy-up
/// has one more: the model for Sunday (null for the note keeper).
#[derive(Clone, Copy)]
pub struct WriterRow {
    row: *mut c_void,
    who: *mut c_void,
    model: *mut c_void,
    big: *mut c_void,
}

fn combo_id(c: *mut c_void) -> String {
    unsafe { ptr_to_string(gtk_combo_box_get_active_id(c)) }
}

impl WriterRow {
    fn new(settings: &serde_json::Map<String, serde_json::Value>, tidy: bool) -> Self {
        use tabit_vte::gtk::gtk_combo_box_text_new;
        unsafe {
            let row = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 8);
            crate::ui_util::ffi::gtk_widget_set_margin_start(row, 26);
            let (who, model) = (gtk_combo_box_text_new(), gtk_combo_box_text_new());
            gtk_widget_set_tooltip_text(who, cstr(tr(if tidy { TIDY_WHO_TIP } else { WHO_TIP })).as_ptr());
            for w in [crate::ui_util::label_left(if tidy { tr("Tidied by:") } else { tr("Written by:") }), who, model] {
                gtk_box_pack_start(row, w, 0, 0, 0);
            }
            let big = if tidy { gtk_combo_box_text_new() } else { std::ptr::null_mut() };
            if tidy {
                gtk_box_pack_start(row, crate::ui_util::label_left(tr("on Sunday:")), 0, 0, 0);
                gtk_box_pack_start(row, big, 0, 0, 0);
            }
            let me = Self { row, who, model, big };
            ROWS.with(|r| r.borrow_mut().push(me));
            connect_void(row, "destroy", move || ROWS.with(|r| r.borrow_mut().retain(|x| x.row != row)));
            me.show(settings);
            // the models are the program's own
            connect_void(who, "changed", move || {
                let (w, big) = me.of(serde_json::json!({ "kb_ai_account": combo_id(who), "kb_tidy_account": combo_id(who) }).as_object().unwrap());
                me.models(&w, &big);
            });
            me
        }
    }

    /// What the settings say for this row: the AI, and its Sunday model.
    fn of(&self, settings: &serde_json::Map<String, serde_json::Value>) -> (Writer, String) {
        if self.big.is_null() {
            return (Writer::of(settings), String::new());
        }
        let w = Who::of(settings);
        (w.day, w.sunday)
    }

    fn show(&self, settings: &serde_json::Map<String, serde_json::Value>) {
        let (now, big) = self.of(settings);
        let mut all: Vec<(String, String)> = writers().iter().map(|w| (w.id(), w.label())).collect();
        if !all.iter().any(|(id, _)| *id == now.id()) {
            // removed since: said, not changed behind the user's back
            all.push((now.id(), trf(format!("{}: not there any more", now.label()))));
        }
        unsafe {
            gtk_combo_box_text_remove_all(self.who);
            for (id, text) in &all {
                gtk_combo_box_text_append(self.who, cstr(id).as_ptr(), cstr(text).as_ptr());
            }
            gtk_combo_box_set_active_id(self.who, cstr(&now.id()).as_ptr());
        }
        self.models(&now, &big);
    }

    /// Fill in Antigravity's models once they are known.
    fn agy_models_came() {
        for r in ROWS.with(|r| r.borrow().clone()) {
            let (who, model) = r.picked();
            if who == "agy" {
                let now = serde_json::json!({ "kb_ai_account": who, "kb_ai_model": model, "kb_tidy_account": who, "kb_tidy_model": model, "kb_tidy_big": r.picked_big() });
                let (w, big) = r.of(now.as_object().unwrap());
                r.models(&w, &big);
            }
        }
    }

    fn models(&self, w: &Writer, big: &str) {
        let tidy = !self.big.is_null();
        Self::fill(self.model, models_of(w, tidy), &w.model);
        if tidy {
            Self::fill(self.big, models_of(w, tidy), big);
        }
    }

    fn fill(combo: *mut c_void, mut list: Vec<(String, String)>, now: &str) {
        let now = if now.is_empty() { "auto" } else { now };
        if !list.iter().any(|(id, _)| id == now) {
            list.push((now.into(), now.into())); // not listed now: a Save must not change it
        }
        unsafe {
            gtk_combo_box_text_remove_all(combo);
            for (id, text) in &list {
                gtk_combo_box_text_append(combo, cstr(id).as_ptr(), cstr(&trf(text)).as_ptr());
            }
            gtk_combo_box_set_active_id(combo, cstr(now).as_ptr());
        }
    }

    /// (`kb_ai_account`, `kb_ai_model`), or the same two of the tidy-up
    pub fn picked(&self) -> (String, String) {
        (combo_id(self.who), combo_id(self.model))
    }

    /// `kb_tidy_big`
    pub fn picked_big(&self) -> String {
        combo_id(self.big)
    }
}

/// Every login of Settings > AI, Claude first, then Antigravity's one.
fn writers() -> Vec<Writer> {
    let d = AccountDirs::real();
    let of = |id: String| Writer::of(serde_json::json!({ "kb_ai_account": id }).as_object().unwrap());
    let all = |c: &str| {
        let named = if c == "agy" { Vec::new() } else { d.accounts(c) };
        let own = named.into_iter().map(|(n, _)| format!("{c}:{n}")).collect::<Vec<_>>();
        std::iter::once(c.to_string()).chain(own).map(of).collect::<Vec<_>>()
    };
    ["claude", "codex", "agy"].into_iter().filter(|c| crate::session::which(c).is_some()).flat_map(all).collect()
}

/// (id, words) of the models this writer can use, the usual one first.
fn models_of(w: &Writer, tidy: bool) -> Vec<(String, String)> {
    if w.cli == "claude" && tidy {
        return [("sonnet", "Sonnet"), ("haiku", "Haiku: costs least"), ("opus", "Opus: finds most")].map(|(a, b)| (a.into(), b.into())).into();
    }
    if w.cli == "claude" {
        return vec![("sonnet".into(), "Sonnet: finds more".into()), ("haiku".into(), "Haiku: costs least".into())];
    }
    fn names(rows: Vec<serde_json::Value>) -> Vec<(String, String)> {
        let get = |r: &serde_json::Value, k: &str| r.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        rows.iter().map(|r| (get(r, "name"), get(r, "label"))).filter(|(n, _)| !n.is_empty()).collect()
    }
    if w.cli == "agy" {
        let mut kept = AGY_MODELS.lock().unwrap_or_else(|e| e.into_inner());
        if kept.is_none() {
            // it asks Google: takes seconds, so the list fills in later
            *kept = Some(Vec::new());
            std::thread::spawn(|| {
                let got = names(tabit_server::usage::fetch::agy_models("agy").unwrap_or_default());
                let some = !got.is_empty();
                // none: asked again the next time this is on the screen
                *AGY_MODELS.lock().unwrap_or_else(|e| e.into_inner()) = some.then_some(got);
                if some {
                    idle_add(WriterRow::agy_models_came);
                }
            });
        }
        let own = ("auto".to_string(), tr("Antigravity's own choice").to_string());
        return std::iter::once(own).chain(kept.clone().unwrap_or_default()).collect();
    }
    let d = AccountDirs::real();
    let home = if w.account.is_empty() { d.codex_default_dir.clone() } else { d.codex_accounts.join(&w.account).join("home") };
    let rows = tabit_server::usage::codex_models_in(&home);
    std::iter::once(("auto".to_string(), tr("Codex's own choice").to_string())).chain(names(rows)).collect()
}

/// The notes' switches for the settings sheet in Chat: what is set, and what
/// can be picked.
pub fn for_chat(s: &serde_json::Map<String, serde_json::Value>, share: &Path) -> serde_json::Value {
    use serde_json::json;
    let flag = |k: &str| s.get(k).and_then(|v| v.as_bool()).unwrap_or(false);
    let (dir, write, tidy) = (kb::folder(s), Writer::of(s), Who::of(s));
    let or_auto = |m: &str| if m.is_empty() { "auto".to_string() } else { m.to_string() };
    let mut all = writers();
    for w in [&write, &tidy.day] {
        if !all.iter().any(|x| x.id() == w.id()) {
            all.push(w.clone()); // removed since: said, not changed behind the user's back
        }
    }
    let who: Vec<_> = all.iter().map(|w| json!({ "id": w.id(), "name": w.label(), "write": models_of(w, false), "tidy": models_of(w, true) })).collect();
    json!({
        "ready": s.get("kb_dir").and_then(|v| v.as_str()).is_some_and(|d| !d.trim().is_empty()) && dir.is_dir(),
        "dir": short(&dir),
        "kb_on": flag("kb_on"), "kb_ai": flag("kb_ai"), "kb_tidy": flag("kb_tidy"),
        "who": who,
        "kb_ai_account": write.id(), "kb_ai_model": or_auto(&write.model),
        "kb_tidy_account": tidy.day.id(), "kb_tidy_model": or_auto(&tidy.day.model), "kb_tidy_big": or_auto(&tidy.sunday),
        "wrote": tabit_server::kb_curator::last(share).map(|(at, said, by)| json!({ "at": at, "said": said, "by": by })),
        "tidy": tabit_server::kb_tidy::state(share, &dir),
    })
}

/// The user's own Claude hook that does the same job, if there is one:
/// both at once would write everything twice.
fn hook_note() -> Option<String> {
    let text = std::fs::read_to_string(expand_tilde("~/.claude/settings.json")).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    let cmds = v.get("hooks")?.get("SessionEnd")?.to_string().to_lowercase();
    ["kb_", "knowledge"].iter().any(|w| cmds.contains(w)).then(|| {
        tr("Your Claude has a hook of your own that writes notes when a session ends (SessionEnd in ~/.claude/settings.json). Use one of the two, or notes come twice.").to_string()
    })
}

// ---- Settings > Knowledge

#[derive(Clone, Copy)]
pub struct Panel {
    state: *mut c_void,
    setup: *mut c_void,
    open: *mut c_void,
    pub show: *mut c_void,
    pub ai: *mut c_void,
    pub writer: WriterRow,
    pub tidy: *mut c_void,
    pub tidier: WriterRow,
}

/// The page's widgets, in order, and the ones Save reads.
pub fn panel(settings: &serde_json::Map<String, serde_json::Value>) -> (Vec<*mut c_void>, Panel) {
    use crate::ui_util::{ffi as uf, label_left};
    let flag = |k: &str| settings.get(k).and_then(|v| v.as_bool()).unwrap_or(false);
    unsafe {
        let intro = hint(
            tr("A folder of small notes that you and your AI tabs keep: causes found, decisions, how things are set up. tabit shows it like a \
             small wiki of your own, with links, search and a map. The notes are plain Markdown files; Obsidian opens them too."),
            64,
        );
        let state = label_left("");
        uf::gtk_label_set_line_wrap(state, 1);
        uf::gtk_label_set_max_width_chars(state, 60);
        let row = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 8);
        let setup = gtk_button_new_with_label(cstr(tr("Set up\u{2026}")).as_ptr());
        let open_b = gtk_button_new_with_label(cstr(tr("Open my notes")).as_ptr());
        gtk_box_pack_start(row, setup, 0, 0, 0);
        gtk_box_pack_start(row, open_b, 0, 0, 0);
        connect_void(setup, "clicked", open);
        connect_void(open_b, "clicked", || crate::remote_setup::on_app(|app| app.open_page("kb")));
        let tick = |text: &str, tip: &str, v: bool| {
            let c = gtk_check_button_new_with_label(cstr(text).as_ptr());
            gtk_widget_set_tooltip_text(c, cstr(tip).as_ptr());
            gtk_toggle_button_set_active(c, c_int::from(v));
            c
        };
        let show = tick(
            tr("Show my notes in tabit"),
            tr("A Knowledge\u{2026} button under the tab list opens them in the browser on this computer. On the phone they show too, when Remote is on and \
             \u{201c}Allow opening files\u{201d} is ticked there."),
            flag("kb_on"),
        );
        let ai = tick(tr(AI_LABEL), tr(AI_TIP), flag("kb_ai"));
        // the note keeper works for notes that are shown
        connect_void(show, "toggled", move || gtk_widget_set_sensitive(ai, gtk_toggle_button_get_active(show)));
        let writer = WriterRow::new(settings, false);
        let tidy = tick(tr(TIDY_LABEL), tr(TIDY_TIP), flag("kb_tidy"));
        let tidier = WriterRow::new(settings, true);
        let mut list = vec![intro, state, row, show, ai, writer.row, tidy, tidier.row];
        if let Some(h) = hook_note() {
            let l = hint(&h, 60);
            uf::gtk_widget_set_margin_start(l, 26);
            list.push(l);
        }
        let p = Panel { state, setup, open: open_b, show, ai, writer, tidy, tidier };
        PANEL.with(|x| x.set(Some(p)));
        refresh_panel();
        (list, p)
    }
}

pub fn close_panel() {
    PANEL.with(|x| x.set(None));
}

/// Settings, if open, shows what the guide just did.
fn refresh_panel() {
    let Some(p) = PANEL.with(|x| x.get()) else { return };
    let s = load_settings(&config_dir().join("settings.json"));
    let ready = s.get("kb_dir").and_then(|v| v.as_str()).is_some_and(|d| !d.trim().is_empty());
    let dir = kb::folder(&s);
    let flag = |k: &str| c_int::from(s.get(k).and_then(|v| v.as_bool()).unwrap_or(false));
    let text = if !ready {
        tr("Not set up yet.").to_string()
    } else if !dir.is_dir() {
        trf(format!("The folder {} is not there any more.", short(&dir)))
    } else {
        format!("{} \u{b7} {}", short(&dir), describe(&dir))
    };
    unsafe {
        gtk_label_set_text(p.state, cstr(&text).as_ptr());
        crate::ui_util::ffi::gtk_button_set_label(p.setup, cstr(if ready { tr("Change\u{2026}") } else { tr("Set up\u{2026}") }).as_ptr());
        gtk_widget_set_visible(p.open, 1);
        gtk_widget_set_sensitive(p.open, c_int::from(flag("kb_on") != 0 && dir.is_dir()));
        for w in [p.show, p.writer.row] {
            gtk_widget_set_sensitive(w, c_int::from(ready));
        }
        gtk_widget_set_sensitive(p.ai, c_int::from(ready && flag("kb_on") != 0));
        gtk_toggle_button_set_active(p.show, flag("kb_on"));
        gtk_toggle_button_set_active(p.ai, flag("kb_ai"));
        p.writer.show(&s);
        let tidy = ready && tabit_server::kb_tidy::has_script(&dir);
        gtk_widget_set_sensitive(p.tidy, c_int::from(tidy && flag("kb_on") != 0));
        gtk_widget_set_sensitive(p.tidier.row, c_int::from(tidy));
        gtk_toggle_button_set_active(p.tidy, flag("kb_tidy"));
        p.tidier.show(&s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_is_told_in_one_line() {
        let d = std::env::temp_dir().join(format!("tabit-kbset-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("a.md"), "x").unwrap();
        assert_eq!(describe(&d), "1 note \u{b7} this computer only");
        std::process::Command::new("git").args(["init", "-q"]).current_dir(&d).status().unwrap();
        std::process::Command::new("git").args(["remote", "add", "origin", "git@github.com:me/kb.git"]).current_dir(&d).status().unwrap();
        assert_eq!(describe(&d), "1 note \u{b7} GitHub: me/kb");
        std::fs::remove_dir_all(&d).unwrap();
        assert_eq!(short(&full("~/x/y")), "~/x/y");
        assert_eq!(short(Path::new("/tmp/x")), "/tmp/x");
    }
}
