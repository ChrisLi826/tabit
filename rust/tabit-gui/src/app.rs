//! Main native GTK3 + VTE desktop application (`TabitApp`).

use crate::ai_monitor::{
    agent_hook_bg_stop, bg_env, bg_items, hooks_dir, mem_pressure, tmux_pane_pid, AiTracker,
    PressureGuard,
};
use crate::bridge_impl::{GuiCommand, GtkTabitBridge};
use crate::note::NotePane;
use crate::session::{
    default_shell, expand_tilde, generate_tab_id, has_ssh_tool,
    load_commands, load_saved_tabs, resolve_data_dir,
    resolve_tab_transcript, spawn_argv_for, ssh_tool_dir, ssh_tool_envs,
    should_kill_tmux_on_close,
    tmux_kill_session, write_saved_tabs, QuickCmd, SavedTab, ai_resume_session, argv_with_resume,
    clear_hook_files, ai_account_cli, ai_account_of_in, ai_accounts_in, ai_accounts_root, claude_session_saved, cli_prog,
    parse_ai_cmd,
};
use crate::settings_dialog::{
    check_latest_for_channel, ensure_local_key_file, run_release_upgrade, show_settings_dialog,
    uploads_clean, InstallGuard,
};
use crate::shortcuts::KeyMap;
use crate::ui_util::in_lang;
use crate::theme::{all_group_colors, build_theme_css, get_theme, group_hex_map, group_label};
use libc::{c_int, c_void};
use serde_json::{json, Map, Value};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::ptr;
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};
use tabit_core::agent_detect::ManifestStore;
use tabit_core::config::{config_dir, load_settings, save_settings, share_dir};
use tabit_core::lang::{tr, trf};
use tabit_server::bridge::TabitBridge;
use tabit_server::{AppRouter, ChatService, MirrorPoller, ServerConfig, TabitServer};
use tabit_vte::events::{connect_event, connect_int, connect_ptr, connect_void, idle_add, timeout_add};
use tabit_vte::gtk::{
    add_class, container_clear, cstr, event_button, event_key, g_object_ref_sink,
    gtk_box_new, gtk_box_pack_end, gtk_box_pack_start, gtk_button_new_with_label,
    gtk_combo_box_text_append,
    gtk_combo_box_text_new, gtk_container_add, gtk_dialog_get_content_area,
    gtk_dialog_new, gtk_dialog_run, gtk_entry_get_text, gtk_entry_new,
    gtk_entry_set_activates_default,
    gtk_entry_set_placeholder_text, gtk_entry_set_text, gtk_frame_new, gtk_frame_set_shadow_type,
    gtk_label_new, gtk_label_set_text, gtk_label_set_xalign,
    gtk_list_box_new,
    gtk_list_box_select_row, gtk_main_quit, gtk_menu_item_new_with_label, gtk_menu_new,
    gtk_menu_popup_at_pointer, gtk_menu_shell_append, gtk_paned_new,
    gtk_paned_pack1, gtk_paned_pack2, gtk_paned_set_position, gtk_scrolled_window_new,
    gtk_scrolled_window_set_policy, gtk_widget_destroy,
    gtk_widget_get_parent, gtk_widget_grab_focus, gtk_widget_set_can_focus,
    gtk_widget_set_hexpand, gtk_widget_set_size_request,
    gtk_widget_set_vexpand, gtk_widget_show_all, gtk_window_new, gtk_window_present, gtk_window_set_default_size,
    gtk_window_set_modal, gtk_window_set_position, gtk_window_set_title,
    gtk_window_set_transient_for, ptr_to_string, remove_class, GDK_CONTROL_MASK,
    GTK_ORIENTATION_HORIZONTAL, GTK_ORIENTATION_VERTICAL, GTK_POLICY_AUTOMATIC,
    GTK_POLICY_NEVER, GTK_RESPONSE_CANCEL, GTK_RESPONSE_OK, GTK_SHADOW_NONE,
    GTK_WIN_POS_CENTER_ON_PARENT,
};
use tabit_vte::{scrollback_lines_for_argv, TerminalPane, VteTerminal};

/// Note / terminal-link glue (open paths, note dialogs, note actions).
#[path = "app_glue.rs"]
pub(crate) mod glue;

// GTK calls not wrapped by tabit-vte (the library is linked there).
extern "C" {
    fn gtk_menu_item_set_submenu(item: *mut c_void, submenu: *mut c_void);
    fn gtk_widget_set_sensitive(widget: *mut c_void, sensitive: c_int);
    fn gtk_list_box_unselect_all(listbox: *mut c_void);
    fn gtk_window_get_focus(win: *mut c_void) -> *mut c_void;
    fn gtk_widget_is_ancestor(widget: *mut c_void, ancestor: *mut c_void) -> c_int;
}

/// What a sleeping AI tab shows under its name (Python `_ai_mark_asleep`).
const ASLEEP_SUB: &str = "💤 asleep to free memory · open to wake";

/// A woken tab's screen still shows its old prompt: until its hooks write
/// again (claude, grok) or a few seconds pass, it counts as not up yet
/// (Python `_WAKE_GRACE`, `_WAKE_NO_HOOKS`).
const WAKE_GRACE_SEC: f64 = 30.0;
const WAKE_NO_HOOKS_SEC: f64 = 8.0;

fn wall_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Where `stop` may reach for one AI tab's background tasks.
pub struct BgInfo {
    pub key: String,
    pub tmux: Option<String>,
    pub can_ui: bool,
    /// The process its tasks run below: tabit itself for a plain tab; for a
    /// tmux tab None, looked up (`tmux_pane_pid`) off the GTK thread.
    pub root: Option<i32>,
    pub screen_bg: Vec<String>,
}

impl BgInfo {
    /// The root PID; asks tmux, so call it off the GTK thread.
    pub fn root_pid(&self) -> i32 {
        self.root
            .or_else(|| self.tmux.as_deref().and_then(tmux_pane_pid))
            // pane gone: nothing below tabit is that tab's, so nothing is signalled
            .unwrap_or(std::process::id() as i32)
    }
}

thread_local! {
    static GTK_APP: RefCell<Option<Rc<RefCell<TabitApp>>>> = const { RefCell::new(None) };
    /// The main window, readable while the app itself is borrowed.
    static MAIN_WIN: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The main tabit window, once `TabitApp::launch` made it (GTK thread only).
pub fn main_window() -> Option<*mut c_void> {
    let w = MAIN_WIN.with(|c| c.get());
    (w != 0).then_some(w as *mut c_void)
}

fn manifests() -> &'static ManifestStore {
    static STORE: OnceLock<ManifestStore> = OnceLock::new();
    STORE.get_or_init(|| {
        // newer manifests in the cache dir win (Python keeps them there)
        let dir = resolve_data_dir().join("agent-detection");
        ManifestStore::load(Some(&dir), Some(&config_dir().join("agent-detection")))
    })
}

pub enum TabContent {
    Terminal(TerminalPane),
    Note(Rc<NotePane>),
}

pub struct TabEntry {
    pub id: String,
    pub saved: SavedTab,
    pub row: *mut c_void,
    pub group_bar: *mut c_void,
    pub title_lbl: *mut c_void,
    pub sub_lbl: *mut c_void,
    pub status_lbl: *mut c_void,
    pub close_btn: *mut c_void,
    pub content: Option<TabContent>,
    pub exited: bool,
    pub started: bool,
    pub ai_tracker: AiTracker,
    pub last_status: String,
    pub needs_ack: bool,
    /// When it was last woken (monotonic secs), for the wake grace.
    pub woke_at: Option<f64>,
    /// When it last worked (wall secs): the idle tab used longest ago
    /// sleeps first.
    pub last_busy: f64,
    /// Chat lines that came while it slept or woke: typed once it is up.
    pub held_lines: Vec<String>,
    /// Pending texts waiting behind an in-flight paste+Enter timer, so two
    /// rapid sends never land in the same box before Enter fires.
    pub typing_queue: Option<VecDeque<String>>,
    /// When Esc from the phone or a chat stopped a Claude turn: Claude puts
    /// that message back in its box, so the next send empties it first
    /// (Python `_tg_box_back`).
    pub box_back: Option<std::time::Instant>,
    /// The size a phone gave its pane, and the one to give back.
    pub phone_room: crate::session::PhoneRoom,
    /// Opened from sessions.json at start (Python `_restored`).
    pub restored: bool,
    /// A restored tab whose program failed at once: it stays in
    /// sessions.json to be tried again (Python `_died_young`).
    pub died_young: bool,
    /// Its program runs in its terminal now (false before the spawn and
    /// after child-exited).
    pub child_alive: bool,
    /// An AI switch waits for the old program to end (Python `_respawn`):
    /// (command to start now, command to keep, the `[tabit]` note).
    pub respawn: Option<(Vec<String>, Vec<String>, String)>,
    /// Opened (or a chat line came) while still on its way to sleep: it
    /// wakes once its program has ended (Python `_wake_on_exit`).
    pub wake_on_exit: bool,
    /// Its output is being written to a file (reclog.rs).
    pub rec: Option<crate::reclog::Recorder>,
}

impl TabEntry {
    /// The name its hooks write under: its tmux session, else its tab id
    /// (given to a plain AI tab as `TABIT_AGENT`).
    pub fn hook_key(&self) -> String {
        self.saved.tmux_session().unwrap_or_else(|| self.id.clone())
    }

    fn cli_hint(&self) -> &str {
        // An `ai-{cli}-...` session names its CLI (Python `_tmux_ai_cli`);
        // the argv also holds the folder, which may contain "codex" etc.
        if let Some(sess) = self.saved.tmux_session() {
            if let Some(cli) = sess
                .strip_prefix("ai-")
                .and_then(|r| r.split('-').next())
            {
                for known in ["claude", "codex", "grok", "agy"] {
                    if cli == known {
                        return known;
                    }
                }
            }
        }
        // the program word of the command (Python `_ai_cli_path_of`): a
        // folder named "codex-x" inside `cd ...` is not the program
        if let Some(prog) = crate::ai_launch::ai_cli_path_of(&self.saved.argv)
            .map(|(cli, _)| cli)
            .or_else(|| parse_ai_cmd(&self.saved.argv).map(|i| i.cli))
        {
            for known in ["claude", "codex", "grok", "agy"] {
                if cli_prog(&prog) == known {
                    return known;
                }
            }
        }
        for tok in &self.saved.argv {
            if tok.contains("codex") {
                return "codex";
            }
            if tok.contains("grok") {
                return "grok";
            }
            if tok.contains("agy") {
                return "agy";
            }
        }
        "claude"
    }

    /// Write a dim `[tabit]` note into this tab's terminal (`dim_note`).
    /// VTE draws a feed later and then says contents-changed: the pane
    /// is marked so that signal does not count as output of the AI.
    fn feed_note(&self, text: &str, lead: bool) {
        if let Some(TabContent::Terminal(tp)) = &self.content {
            tp.note_fed.set(true);
            tp.term.feed(&dim_note(&trf(text), lead));
        }
    }

    pub(crate) fn terminal(&self) -> Option<Rc<tabit_vte::VteTerminal>> {
        match &self.content {
            Some(TabContent::Terminal(tp)) => Some(Rc::clone(&tp.term)),
            _ => None,
        }
    }

    fn vte(&self) -> Option<&tabit_vte::VteTerminal> {
        match &self.content {
            Some(TabContent::Terminal(tp)) => Some(&tp.term),
            _ => None,
        }
    }

    fn widget_ptr(&self) -> Option<*mut c_void> {
        match &self.content {
            Some(TabContent::Terminal(tp)) => Some(tp.container),
            Some(TabContent::Note(np)) => Some(np.container),
            None => None,
        }
    }
}

pub struct TabitApp {
    pub win: *mut c_void,
    pub css_provider: *mut c_void,
    pub main_paned: *mut c_void,
    pub content_frame: *mut c_void,
    pub listbox: *mut c_void,
    pub search_entry: *mut c_void,
    pub find_bar: *mut c_void,
    pub find_entry: *mut c_void,
    pub cmd_bar: *mut c_void,
    pub settings: Map<String, Value>,
    pub group_names: Map<String, Value>,
    pub collapsed_groups: HashSet<String>,
    pub keys: KeyMap,
    pub commands: Vec<QuickCmd>,
    pub tabs: Vec<TabEntry>,
    pub active_tab: Option<String>,
    pub sessions_unreadable: bool,
    pub filter_text: String,
    /// A tab selected by a right-click: shown, not woken (it is asleep).
    pub no_wake: Option<String>,
    /// A restart failed: the terminals still show what their logs have.
    pub log_kept: bool,
    pub pressure_guard: PressureGuard,
    pub server: Option<TabitServer>,
    pub mirror_poller: Option<MirrorPoller>,
    pub chat_service: Option<Arc<ChatService>>,
    pub bridge: Option<Arc<dyn TabitBridge>>,
    /// The notes page's own small server, only while Remote is off.
    pub kb_server: Option<TabitServer>,
    /// "Let Claude add notes by itself", and what it was started with.
    pub kb_curator: Option<(tabit_server::kb_curator::Curator, PathBuf, tabit_server::kb_curator::Writer)>,
    pub kb_tidy: Option<(tabit_server::kb_tidy::Tidy, PathBuf, tabit_server::kb_tidy::Who)>,
    /// Remote's Tailscale setup and publish (remote_setup.rs).
    pub remote: crate::remote_setup::RemoteSetup,
    pub update_state: Arc<Mutex<Option<Value>>>,
    pub no_remote: bool,
    pub data_dir: PathBuf,
    pub cfg_dir: PathBuf,
    pub server_owner: String,
    /// Sidebar chrome: last tab, picked tabs, toasts (`chrome.rs`).
    pub chrome: crate::chrome::ChromeState,
}

impl TabitApp {
    pub fn launch(no_remote: bool) {
        let css_provider = tabit_vte::gtk::install_app_css_provider();
        let cfg_dir = config_dir();
        let data_dir = resolve_data_dir();
        let settings = load_settings(&cfg_dir.join("settings.json"));
        let theme_key = settings
            .get("theme")
            .and_then(|v| v.as_str())
            .unwrap_or("tokyo-night");
        let ui_sz = settings
            .get("ui_font_size")
            .and_then(|v| v.as_i64())
            .unwrap_or(10) as i32;
        tabit_vte::gtk::load_css(css_provider, &build_theme_css(theme_key, ui_sz));

        // Python main: the dark variant, so menus and entries draw dark
        crate::chrome::prefer_dark_theme(!get_theme(theme_key).is_light());
        let win = unsafe { gtk_window_new(0) };
        unsafe {
            gtk_window_set_title(win, cstr("tabit").as_ptr());
            gtk_window_set_default_size(win, 1100, 700);
        }
        crate::chrome::set_app_icon(win, &data_dir);

        let sidebar = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, 2) };
        add_class(sidebar, "sidebar");
        unsafe { gtk_widget_set_size_request(sidebar, 175, -1) }; // Python min width

        let hdr = unsafe { gtk_label_new(cstr("").as_ptr()) };
        in_lang(hdr, move || unsafe { gtk_label_set_text(hdr, cstr(tr("SESSIONS")).as_ptr()) });
        add_class(hdr, "section");
        unsafe { gtk_label_set_xalign(hdr, 0.0) };

        // Rust only (Python has no filter): always shown above the list,
        // so it is easy to find; it never takes the keyboard at start
        let search_entry = unsafe { gtk_entry_new() };
        add_class(search_entry, "tab-filter");
        unsafe {
            in_lang(search_entry, move || gtk_entry_set_placeholder_text(search_entry, cstr(tr("Filter tabs...")).as_ptr()));
            gtk_box_pack_start(sidebar, hdr, 0, 0, 0);
            gtk_box_pack_start(sidebar, search_entry, 0, 0, 0);
        }

        let listbox = unsafe { gtk_list_box_new() };
        // what the list shows when the filter finds nothing
        unsafe {
            let none = gtk_label_new(cstr("").as_ptr());
            in_lang(none, move || gtk_label_set_text(none, cstr(tr("No matching tabs")).as_ptr()));
            add_class(none, "session-sub");
            crate::chrome::ffi::gtk_widget_set_margin_top(none, 16);
            tabit_vte::gtk::gtk_widget_show(none);
            crate::chrome::ffi::gtk_list_box_set_placeholder(listbox, none);
        }
        // click selects without grabbing focus (Python: no focus ring flash)
        unsafe { crate::chrome::ffi::gtk_widget_set_focus_on_click(listbox, 0) };
        let sb_scroll = unsafe { gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut()) };
        unsafe {
            gtk_scrolled_window_set_policy(sb_scroll, GTK_POLICY_NEVER, GTK_POLICY_AUTOMATIC);
            gtk_container_add(sb_scroll, listbox);
            gtk_box_pack_start(sidebar, sb_scroll, 1, 1, 0);
        }

        // The "+" buttons, Settings… and the Remote label are built once
        // the app exists (chrome::build_adder), below the list.

        // Right content area: Find bar + content frame (direct child frame, NEVER GtkStack around VTE)
        let right_col = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, 0) };
        // Python `_build_term_search_bar` (chrome.rs)
        let (find_bar, find_entry, find_parts) = crate::chrome::build_find_bar();
        unsafe { gtk_box_pack_start(right_col, find_bar, 0, 0, 0) };

        // One page shown at a time; the frame holds it
        let content_frame = unsafe { gtk_frame_new(ptr::null()) };
        unsafe {
            gtk_frame_set_shadow_type(content_frame, GTK_SHADOW_NONE);
            gtk_widget_set_hexpand(content_frame, 1);
            gtk_widget_set_vexpand(content_frame, 1);
            gtk_box_pack_start(right_col, content_frame, 1, 1, 0);
        }

        // Bottom scrollable quick-command bar (~/.config/tabit/commands.json)
        let cmd_scroll = unsafe { gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut()) };
        add_class(cmd_scroll, "cmd-bar-scroll");
        let cmd_bar = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 4) };
        add_class(cmd_bar, "cmd-bar");
        unsafe {
            gtk_scrolled_window_set_policy(cmd_scroll, GTK_POLICY_AUTOMATIC, GTK_POLICY_NEVER);
            gtk_container_add(cmd_scroll, cmd_bar);
            gtk_box_pack_start(right_col, cmd_scroll, 0, 0, 0);
        }

        let main_paned = unsafe { gtk_paned_new(GTK_ORIENTATION_HORIZONTAL) };
        unsafe {
            gtk_paned_pack1(main_paned, sidebar, 0, 0);
            gtk_paned_pack2(main_paned, right_col, 1, 1);
            gtk_paned_set_position(main_paned, 200); // Python SIDEBAR_WIDTH
            gtk_container_add(win, main_paned);
        }

        let group_names = settings
            .get("group_names")
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default();
        let collapsed_groups: HashSet<String> = settings
            .get("collapsed_groups")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let keys = KeyMap::load(&cfg_dir.join("keys.json"));
        let commands = load_commands(&cfg_dir.join("commands.json"));

        let app = Rc::new(RefCell::new(TabitApp {
            win,
            css_provider,
            main_paned,
            content_frame,
            listbox,
            search_entry,
            find_bar,
            find_entry,
            cmd_bar,
            settings,
            group_names,
            collapsed_groups,
            keys,
            commands,
            tabs: Vec::new(),
            active_tab: None,
            sessions_unreadable: false,
            filter_text: String::new(),
            no_wake: None,
            log_kept: false,
            pressure_guard: PressureGuard::new(),
            server: None,
            mirror_poller: None,
            chat_service: None,
            bridge: None,
            kb_server: None,
            kb_curator: None,
            kb_tidy: None,
            remote: Default::default(),
            update_state: Arc::new(Mutex::new(None)),
            no_remote,
            data_dir,
            cfg_dir,
            server_owner: String::new(),
            chrome: Default::default(),
        }));

        app.borrow_mut().chrome.find = find_parts;
        // Python `adders`: "+" grid, Settings…/Shortcuts…, Remote label
        let (adder, remote_label) = crate::chrome::build_adder(&app);
        app.borrow_mut().chrome.adder = adder as usize;
        unsafe { gtk_box_pack_start(sidebar, adder, 0, 0, 0) };
        app.borrow_mut().remote.label = remote_label as usize;
        GTK_APP.with(|cell| {
            *cell.borrow_mut() = Some(Rc::clone(&app));
        });
        MAIN_WIN.with(|c| c.set(win as usize));

        // Wire signals
        Self::connect_ui_signals(&app);

        // screen.sh for serial tabs, timers (chrome.rs)
        crate::serial::ensure_screen_sh(&crate::serial::screen_sh_path(&app.borrow().cfg_dir));
        crate::chrome::install(&app);

        // Start in-process tabit-server (unless --no-remote)
        if !no_remote {
            app.borrow_mut().sync_server();
        }

        // Restore saved sessions from ~/.config/tabit/sessions.json
        app.borrow_mut().restore_sessions();
        app.borrow().rebuild_cmd_bar();

        // 2-second AI monitor & PSI memory pressure timer (zero RWX leak)
        timeout_add(2000, || {
            GTK_APP.with(|cell| {
                if let Some(ref a) = *cell.borrow() {
                    if let Ok(mut app) = a.try_borrow_mut() {
                        app.tick_ai_monitor();
                    }
                }
            });
            true
        });

        // Python selects the last restored tab, or its header when its
        // group is folded. An AI tab restored as exited waits for Resume:
        // do not open it first.
        let first_row = app.borrow().start_row();
        unsafe {
            gtk_widget_show_all(win);
            if let Some(row) = first_row {
                gtk_list_box_select_row(listbox, row);
            }
            gtk_window_present(win);
            #[cfg(target_os = "macos")]
            crate::mac::menu_bar();
        }
        app.borrow().sync_chat_button();
        // Python checks for updates once a week at startup. Test launches
        // (--no-remote) skip it: no GitHub call, no dialog.
        if !no_remote {
            crate::update_dialog::weekly_check();
            crate::session::prefetch_connect_lists();
        }
    }

    fn connect_ui_signals(app: &Rc<RefCell<TabitApp>>) {
        let win = app.borrow().win;
        let listbox = app.borrow().listbox;
        let search_entry = app.borrow().search_entry;

        let a_del = Rc::clone(app);
        connect_event(win, "delete-event", move |_| {
            if !Self::confirm_all_notes(&a_del) {
                return true; // Cancel: keep tabit open
            }
            if let Ok(mut m) = a_del.try_borrow_mut() {
                m.on_quit();
            }
            // the window is destroyed after this: callbacks stop here
            crate::chrome::begin_quit();
            unsafe { gtk_main_quit() };
            false
        });

        let a_row = Rc::clone(app);
        connect_ptr(listbox, "row-selected", move |row| {
            if !row.is_null() {
                if let Ok(mut app) = a_row.try_borrow_mut() {
                    app.on_row_selected(row);
                }
            }
        });

        let a_flt = Rc::clone(app);
        connect_void(search_entry, "changed", move || {
            let txt = unsafe { ptr_to_string(gtk_entry_get_text(search_entry)) };
            if let Ok(mut m) = a_flt.try_borrow_mut() {
                m.apply_filter(&txt);
            }
        });

        // Enter opens the first tab the filter shows, Esc leaves the box;
        // both empty it, so the whole list is back
        let a_fk = Rc::clone(app);
        connect_event(search_entry, "key-press-event", move |ev| {
            let (kv, _) = event_key(ev);
            let open = matches!(kv, 0xff0d | 0xff8d); // Return, keypad Enter
            if !open && kv != 0xff1b {
                return false;
            }
            // a word an input method still holds (Chinese): the key is its own
            if unsafe { crate::chrome::ffi::gtk_entry_im_context_filter_keypress(search_entry, ev as *mut c_void) } != 0 {
                return true;
            }
            let first = match a_fk.try_borrow() {
                Ok(b) if open => match b.first_filtered() {
                    Some(id) => Some(id),
                    None => return true, // nothing found: stay in the box
                },
                _ => None,
            };
            // its "changed" signal borrows the app
            unsafe { gtk_entry_set_text(search_entry, cstr("").as_ptr()) };
            if let Ok(mut m) = a_fk.try_borrow_mut() {
                match first {
                    Some(id) => m.select_tab(&id),
                    None => m.focus_active_content(),
                }
            }
            true
        });

        // Keyboard shortcuts on main window (drops any RefCell borrow before modal dialogs)
        let a_key = Rc::clone(app);
        connect_event(win, "key-press-event", move |ev| {
            let (kv, state) = event_key(ev);
            #[cfg(target_os = "macos")]
            if let Some(states) = crate::shortcuts::command_as_ctrl(state) {
                return Self::command_key(&a_key, kv, states);
            }
            Self::dispatch_window_key(&a_key, kv, state)
        });
    }

    /// Settings… in the sidebar foot.
    pub(crate) fn settings_clicked(app: &Rc<RefCell<TabitApp>>) {
        let Ok(win_ptr) = app.try_borrow().map(|b| b.win) else { return };
        let a_cb = Rc::clone(app);
        let turned_on = Rc::new(std::cell::Cell::new(false));
        let on_now = Rc::clone(&turned_on);
        let was_chinese = tabit_core::lang::is_chinese();
        show_settings_dialog(win_ptr, move |updated| {
            tabit_core::lang::follow(updated.get("ui_lang").and_then(|v| v.as_str()).unwrap_or(""));
            if let Ok(mut app_m) = a_cb.try_borrow_mut() {
                let was = app_m.setting_on("remote_enabled");
                on_now.set(!was && updated.get("remote_enabled").and_then(|v| v.as_bool()).unwrap_or(false) && !app_m.no_remote);
                // Save is a fresh go for Remote's setup: it may ask again
                app_m.remote_fresh();
                app_m.apply_settings(updated);
                app_m.keys = KeyMap::load(&app_m.cfg_dir.join("keys.json"));
                app_m.refresh_accel_labels();
                app_m.sync_chat_button();
                if tabit_core::lang::is_chinese() != was_chinese {
                    app_m.say_again();
                }
            }
        });
        // Save just turned Remote on: show the rest of the way to the phone
        if turned_on.get() {
            crate::phone_setup::open();
        } else if tabit_core::lang::is_chinese() != was_chinese {
            Self::settings_clicked(app); // once more, in the language just picked
        }
    }

    /// Another language was picked: what the window shows already follows.
    fn say_again(&mut self) {
        crate::ui_util::say_again();
        self.rebuild_cmd_bar();
        for t in &self.tabs {
            if t.saved.asleep {
                crate::chrome::set_row_sub(t.sub_lbl, tr(ASLEEP_SUB));
            } else if t.exited {
                crate::chrome::set_row_sub(t.sub_lbl, tr("exited"));
            }
            if t.saved.is_ai() && t.rec.is_none() {
                set_status_glyph(t.status_lbl, &t.last_status);
            }
        }
        self.rebuild_sidebar();
        self.remote_say_again();
        self.render_toasts();
        #[cfg(target_os = "macos")]
        crate::mac::menu_bar();
    }

    /// Chat… (Rust only): Tabit Chat in the browser.
    pub(crate) fn chat_clicked(app: &Rc<RefCell<TabitApp>>) {
        let Ok((win, up)) = app.try_borrow().map(|b| (b.win, b.server.is_some())) else {
            return;
        };
        if !up {
            // remote off (the default), or its server could not start:
            // the page would not load
            show_message(
                win,
                tr("Tabit Chat is off"),
                &trf(
                    "Tabit Chat runs on tabit's web server, which is off.\n\
                     Turn on \"Show tabit in a browser: this computer and my Tailscale devices\" in Settings > Remote.",
                ),
            );
            return;
        }
        if let Ok(b) = app.try_borrow() {
            b.open_remote_browser();
        }
    }

    /// Knowledge…: the notes page in the browser.
    pub(crate) fn kb_clicked(app: &Rc<RefCell<TabitApp>>) {
        if let Ok(b) = app.try_borrow() {
            b.open_page("kb");
        }
    }

    /// The local port the notes page answers on now.
    pub(crate) fn kb_port(&self) -> Option<u16> {
        let s = self.server.as_ref().or(self.kb_server.as_ref())?;
        s.local_port.filter(|_| self.kb_dir().is_some())
    }

    /// The notes' folder, when the knowledge base is on and it is there.
    fn kb_dir(&self) -> Option<PathBuf> {
        let dir = tabit_server::kb::folder(&self.settings);
        (self.setting_on("kb_on") && !self.no_remote && dir.is_dir() && tabit_server::kb::folder_problem(&dir).is_none()).then_some(dir)
    }

    /// Remote's server as the settings want it, and the notes' beside it.
    pub fn sync_server(&mut self) {
        if self.setting_on("remote_enabled") {
            self.kb_server = None; // the port is Remote's now
        }
        self.sync_remote_server();
        self.sync_kb();
        self.sync_chat_button();
    }

    /// The notes' guide is done: nothing of Remote is touched or asked again.
    pub(crate) fn kb_ready(&mut self) {
        self.sync_kb();
        self.sync_chat_button();
    }

    /// The notes page works without Remote too: then on a door of its own,
    /// open to this computer only. And the note keeper, when it is on.
    fn sync_kb(&mut self) {
        let dir = self.kb_dir();
        if dir.is_none() || self.server.is_some() {
            self.kb_server = None;
        } else if self.kb_server.is_none() {
            let bridge = self.new_bridge();
            let chat = ChatService::new(Arc::clone(&bridge), PathBuf::new(), String::new());
            let router = Arc::new(AppRouter::new(bridge, chat).notes_only());
            let (local_bind, local_key) = self.local_door();
            let cfg = ServerConfig { unix_sock: None, owner: String::new(), local_bind, local_key };
            match TabitServer::start(router, cfg) {
                Ok(s) => self.kb_server = Some(s),
                Err(e) => eprintln!("[kb] the notes page did not start: {e}"),
            }
        }
        let tidy = tabit_server::kb_tidy::Who::of(&self.settings);
        match dir.clone().filter(|d| self.setting_on("kb_tidy") && tabit_server::kb_tidy::has_script(d)) {
            None => self.kb_tidy = None,
            Some(d) if self.kb_tidy.as_ref().is_some_and(|(_, at, w)| *at == d && *w == tidy) => {}
            Some(d) => {
                self.kb_tidy = None;
                let t = tabit_server::kb_tidy::Tidy::start(share_dir(), d.clone(), tidy.clone(), Box::new(crate::accounts::tidy_program_of));
                self.kb_tidy = Some((t, d, tidy));
            }
        }
        let who = tabit_server::kb_curator::Writer::of(&self.settings);
        match dir.filter(|_| self.setting_on("kb_ai")) {
            None => self.kb_curator = None,
            Some(d) if self.kb_curator.as_ref().is_some_and(|(_, at, w)| *at == d && *w == who) => {}
            Some(d) => {
                self.kb_curator = None;
                let c = tabit_server::kb_curator::Curator::start(self.new_bridge(), d.clone(), who.clone(), Box::new(crate::accounts::program_of));
                self.kb_curator = Some((c, d, who));
            }
        }
        // what is said while either switch is off is not read later
        if !(self.setting_on("kb_on") && self.setting_on("kb_ai")) && !self.no_remote {
            tabit_server::kb_curator::forget(&share_dir());
        }
    }

    /// Where this computer's own door listens, and its key.
    fn local_door(&self) -> (Option<String>, String) {
        // no key: the local door is not opened at all
        let key = ensure_local_key_file(&self.cfg_dir.join("remote-local-key"));
        let bind = key.as_ref().map(|_| {
            let port = std::env::var("TABIT_LOCAL_PORT").unwrap_or_else(|_| "47810".to_string());
            format!("127.0.0.1:{port}")
        });
        (bind, key.unwrap_or_default())
    }

    fn sync_remote_server(&mut self) {
        let enabled = self
            .settings
            .get("remote_enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if !enabled {
            if let Some(mut mp) = self.mirror_poller.take() {
                mp.stop();
            }
            if let Some(srv) = self.server.take() {
                srv.stop();
            }
            // Tailscale's side: setup stops; tabit's own Serve mapping goes
            self.remote_off();
            return;
        }
        if self.server.is_some() {
            // on again after a decline, or a failed setup: try again
            self.remote_wanted();
            return;
        }
        let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let sock = runtime_dir.join("tabit-remote.sock");
        // No owner until Remote is published (remote_setup.rs): the socket
        // refuses every request until then, as Python's does.
        let owner = String::new();
        self.server_owner = owner.clone();
        let (local_bind, local_key) = self.local_door();
        let bridge = self.new_bridge();
        let chat = ChatService::new(Arc::clone(&bridge), sock.clone(), owner.clone());
        let router = Arc::new(AppRouter::new(Arc::clone(&bridge), Arc::clone(&chat)));
        let started = TabitServer::start(
            router,
            ServerConfig {
                unix_sock: Some(sock.clone()),
                owner,
                local_bind,
                local_key,
            },
        );
        if let Err(e) = &started {
            // say so: a ticked Remote that does nothing looks like no setup at all
            eprintln!("[remote] server did not start: {e}");
            self.remote_show("failed", &format!("the Remote server did not start: {e}"));
        }
        if let Ok(srv) = started {
            self.remote_clear_failure();
            let mp = MirrorPoller::start(Arc::clone(&bridge), Arc::clone(&chat), Some(hooks_dir()));
            self.mirror_poller = Some(mp);
            let door = self.serve_door(&srv, &sock);
            self.server = Some(srv);
            self.chat_service = Some(chat);
            self.bridge = Some(bridge);
            // get Tailscale ready (asking first) and publish it
            self.remote_on(door);
        }
    }

    /// What Tailscale Serve is told to reach tabit: its socket, which only
    /// this user and root can open. The Tailscale app on a Mac runs in a
    /// sandbox and can open neither the socket nor its folder: 127.0.0.1.
    fn serve_door(&self, srv: &TabitServer, sock: &std::path::Path) -> String {
        let secret = if cfg!(target_os = "macos") { ensure_local_key_file(&self.cfg_dir.join("remote-serve-key")) } else { None };
        secret.and_then(|s| srv.open_serve_door(&s)).unwrap_or_else(|| tabit_server::tailscale::socket_door(sock))
    }

    /// The web server's way to the tabs.
    fn new_bridge(&self) -> Arc<dyn TabitBridge> {
        Arc::new(GtkTabitBridge::new(
            share_dir(),
            self.data_dir.clone(),
            self.cfg_dir.clone(),
            Box::new(|cmd| {
                // asks GitHub here, on the server's worker thread, not on the GTK thread
                if let GuiCommand::Admin { op, body } = &cmd {
                    if op == "update-check" {
                        return Ok(remote_update_check(body));
                    }
                }
                // the update's checks that wait on GitHub and sudo run here too
                if let GuiCommand::Admin { op, body } = &cmd {
                    if op == "update" {
                        if let Some(refused) = remote_update_precheck(body) {
                            return Ok(refused);
                        }
                    }
                }
                GtkTabitBridge::dispatch_on_idle(move || {
                    GTK_APP.with(|cell| {
                        let b = cell.borrow();
                        let Some(ref rc) = *b else {
                            return (503, json!({ "error": "shutting down" }));
                        };
                        let Ok(mut app) = rc.try_borrow_mut() else {
                            return (503, json!({ "error": "tabit busy" }));
                        };
                        app.handle_bridge_cmd(cmd)
                    })
                })
            }),
        ))
    }

    fn open_remote_browser(&self) {
        self.open_page("");
    }

    /// A page of tabit's web server, in the browser: "" or "kb".
    pub(crate) fn open_page(&self, page: &str) {
        let Some(key) = tabit_server::http::ticket() else { return };
        let port = self.server.as_ref().or(self.kb_server.as_ref()).and_then(|s| s.local_port).unwrap_or(47810);
        let url = format!("http://127.0.0.1:{port}/{page}?key={key}");
        let _ = std::process::Command::new(crate::ui_util::OPEN).arg(url).spawn();
    }

    pub fn restore_sessions(&mut self) {
        let (saved, unreadable) = load_saved_tabs(&self.cfg_dir.join("sessions.json"));
        self.sessions_unreadable = unreadable;
        // no tab to restore, also from a sessions.json that cannot be read
        // (it is not saved over then): Python opens a shell
        if saved.is_empty() {
            // Python `_on_add_shell`: "shell", its subtitle the live folder
            let def = SavedTab {
                label: "shell".to_string(),
                sub: String::new(),
                icon: "utilities-terminal-symbolic".to_string(),
                argv: vec![default_shell()],
                cwd: "~".to_string(),
                color: None,
                asleep: false,
                preview: false,
                ai_sessions: None,
                tg: None,
                hunt: false,
                track_cwd: true,
                extra: Map::new(),
            };
            self.add_tab(def, true);
        } else {
            // Python: a one-time move from the old global switch: tabs saved
            // before each tab kept its own choice start fresh once more
            let migrate = self.settings.get("ai_fresh_on_restore").and_then(|v| v.as_bool()).unwrap_or(false)
                && !self.settings.get("ai_resume_per_tab").and_then(|v| v.as_bool()).unwrap_or(false);
            let logins = crate::ai_dialog::Logins::here();
            for mut s in saved {
                crate::tmux_ui::fix_tmux_icon(&mut s);
                if s.is_ai() {
                    // each AI tab runs its own saved choice, rewrapped so an
                    // older wrapper gets exact targets and its own scope
                    s.argv = restore_ai_argv(&s.argv, &s.cwd, migrate);
                    // "@account · " first while there are two logins or more
                    s.sub = logins.account_sub(&s.argv, &s.sub);
                }
                let exited = s.saved_exited();
                let deferred = s.asleep || exited;
                let is_ai = s.is_ai();
                let id = self.add_tab(s, !deferred);
                if let Some(t) = self.tabs.last_mut() {
                    t.restored = true;
                }
                if exited {
                    self.mark_exited(&id);
                }
                if deferred && is_ai {
                    // Python: its terminal is there, with a line saying how
                    // to go on; nothing runs in it until then
                    self.give_idle_pane(&id, if exited { EXITED_NOTE } else { ASLEEP_NOTE });
                }
            }
        }
        self.log_resume_all();
        // Python writes this on every start, so the one-time move runs once
        if !self.settings.get("ai_resume_per_tab").and_then(|v| v.as_bool()).unwrap_or(false) {
            let mut p = Map::new();
            p.insert("ai_resume_per_tab".into(), json!(true));
            let _ = save_settings(&self.cfg_dir.join("settings.json"), &p);
            self.settings.insert("ai_resume_per_tab".into(), json!(true));
        }
        self.rebuild_sidebar();
    }

    pub fn add_tab(&mut self, mut saved: SavedTab, spawn_now: bool) -> String {
        // Python `_add_session`: no " [tmux]" in the sub, and a tmux tab on
        // an ai-*/conn-* session gets the AI / Connect look
        crate::tmux_ui::normalize_hosted(&mut saved);
        let candidate = saved.tg_id().map(str::to_string);
        let id = match candidate {
            Some(c) if !self.tabs.iter().any(|t| t.id == c) => c,
            _ => {
                let mut gen = generate_tab_id();
                while self.tabs.iter().any(|t| t.id == gen) {
                    gen = generate_tab_id();
                }
                gen
            }
        };
        if saved.tg_id() != Some(id.as_str()) {
            saved.tg = Some(json!(id));
        }
        // Python `_make_sidebar_row` (groups_ui.rs)
        let parts = crate::groups_ui::build_tab_row(crate::chrome::shown_label(&saved), &saved.sub, &saved.icon, &crate::groups_ui::row_tip(&saved));
        let (row, group_bar, title_lbl, sub_lbl, status_lbl, close_btn) =
            (parts.row, parts.group_bar, parts.title, parts.sub, parts.glyph, parts.close);
        unsafe { g_object_ref_sink(row) };
        if let Some(ref c) = saved.color {
            add_class(group_bar, &format!("grp-{c}"));
        }
        // a shell's live folder; it follows the shell (chrome.rs)
        crate::chrome::set_row_sub(sub_lbl, &crate::chrome::shown_sub(&saved));
        if saved.asleep && saved.is_ai() && !saved.sub.is_empty() {
            crate::chrome::set_row_sub(sub_lbl, tr(ASLEEP_SUB));
        }
        if saved.asleep {
            set_status_glyph(status_lbl, "asleep");
            // Python `_ai_mark_asleep`: dimmed as an exited tab
            add_class(row, "dead");
        }

        let id_close = id.clone();
        connect_void(close_btn, "clicked", move || {
            GTK_APP.with(|cell| {
                if let Some(ref rc) = *cell.borrow() {
                    Self::close_tab_confirmed(rc, &id_close);
                }
            });
        });

        crate::groups_ui::enable_row_dnd(row, crate::groups_ui::RowKey::Tab(id.clone()));
        let id_ctx = id.clone();
        connect_event(row, "button-press-event", move |ev| {
            let (btn, _st) = event_button(ev);
            if btn == 3 {
                GTK_APP.with(|cell| {
                    if let Some(ref rc) = *cell.borrow() {
                        if let Ok(app) = rc.try_borrow() {
                            app.show_tab_context_menu(&id_ctx, ev);
                        }
                    }
                });
                return true;
            }
            false
        });

        // Python `_cwd_wanted`: a folder that is not there now (a disk not
        // mounted) starts the tab in home, but stays its folder until it
        // moves somewhere else
        if !saved.is_note() && !saved.cwd.is_empty() && !std::path::Path::new(&expand_tilde(&saved.cwd)).is_dir() {
            self.chrome.cwd_wanted.insert(id.clone(), saved.cwd.clone());
        }
        let content = if saved.is_note() {
            let wrap = self
                .settings
                .get("note_wrap")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let path = saved.note_path().map(PathBuf::from);
            let note = NotePane::new(path, wrap, saved.preview);
            // the terminal font, as Python `_apply_editor_font()` means to
            let (font, font_sz) = crate::note::note_font(&self.settings);
            note.set_font(&font, font_sz);
            Some(TabContent::Note(note))
        } else if spawn_now {
            Some(TabContent::Terminal(self.build_and_spawn_terminal(&id, &saved)))
        } else {
            None
        };
        if let Some(TabContent::Note(ref np)) = content {
            // Python: the path as tooltip, why it is not loaded in the
            // subtitle, and " *" on the name while unsaved (chrome.rs)
            crate::chrome::dress_note_row(&id, np, row, title_lbl, sub_lbl, &saved);
        }

        self.tabs.push(TabEntry {
            id: id.clone(),
            saved,
            row,
            group_bar,
            title_lbl,
            sub_lbl,
            status_lbl,
            close_btn,
            content,
            exited: false,
            started: spawn_now,
            ai_tracker: AiTracker::default(),
            last_status: if spawn_now { "unknown" } else { "asleep" }.to_string(),
            needs_ack: false,
            woke_at: None,
            last_busy: 0.0,
            held_lines: Vec::new(),
            typing_queue: None,
            box_back: None,
            phone_room: Default::default(),
            restored: false,
            died_young: false,
            child_alive: spawn_now,
            respawn: None,
            wake_on_exit: false,
            rec: None,
        });
        id
    }

    fn build_and_spawn_terminal(&self, id: &str, saved: &SavedTab) -> TerminalPane {
        let pane = self.build_terminal(id, saved);
        self.spawn_child(id, &pane, saved);
        pane
    }

    /// A tab's terminal with its signals, nothing started in it yet.
    fn build_terminal(&self, id: &str, saved: &SavedTab) -> TerminalPane {
        let theme = get_theme(
            self.settings
                .get("theme")
                .and_then(|v| v.as_str())
                .unwrap_or("tokyo-night"),
        );
        let font = self
            .settings
            .get("term_font")
            .and_then(|v| v.as_str())
            .unwrap_or("Monospace");
        let font_sz = self
            .settings
            .get("term_font_size")
            .and_then(|v| v.as_i64())
            .unwrap_or(12) as i32;
        let line_sp = self
            .settings
            .get("term_line_spacing")
            .and_then(|v| v.as_f64())
            .unwrap_or(1.20);
        let argv_refs: Vec<&str> = saved.argv.iter().map(String::as_str).collect();
        let sb = scrollback_lines_for_argv(&argv_refs);

        let pane = TerminalPane::new(sb, line_sp, font, font_sz);
        pane.term.set_colors(theme.fg, theme.bg, &theme.palette);
        glue::attach_terminal(&pane.term);

        let id_exit = id.to_string();
        let born = Rc::clone(&pane.spawned_at);
        let vte_exit = pane.term.as_ptr() as usize;
        connect_int(pane.term.as_ptr(), "child-exited", move |status| {
            // a terminal freed on quit says its child exited too: skip it
            // then, its row is already destroyed (app_rc gives None)
            let Some(rc) = crate::chrome::app_rc() else { return };
            let age = born.get().map(|b| b.elapsed()).unwrap_or_default();
            let Ok(mut app) = rc.try_borrow_mut() else {
                // the app is borrowed (a dialog of its own runs): try again
                // soon, or the tab stays "running" and waits forever. Only
                // while the tab still has this terminal: a new one has a
                // new program.
                let (id, vte) = (id_exit.clone(), vte_exit);
                crate::remote_setup::on_app(move |app| {
                    if app.tabs.iter().any(|t| t.id == id && t.vte().is_some_and(|v| v.as_ptr() as usize == vte)) {
                        app.on_child_exited(&id, status, age);
                    }
                });
                return;
            };
            app.on_child_exited(&id_exit, status, age);
        });

        if saved.is_ai() {
            // AI status: output time, the OSC title, and Esc / Ctrl+C
            let term_ptr = pane.term.as_ptr();
            let id_out = id.to_string();
            let note_fed = Rc::clone(&pane.note_fed);
            connect_void(term_ptr, "contents-changed", move || {
                // a [tabit] note tabit wrote is not output of the AI
                if !note_fed.replace(false) {
                    crate::ai_monitor::on_ai_output(&id_out);
                }
            });
            let id_title = id.to_string();
            let vte = term_ptr as usize;
            connect_void(term_ptr, "window-title-changed", move || {
                let title = tabit_vte::VteTerminal::window_title_of(vte as *mut c_void);
                crate::ai_monitor::on_ai_title(&id_title, title);
            });
            let id_key = id.to_string();
            connect_event(term_ptr, "key-press-event", move |ev| {
                crate::ai_monitor::on_ai_key(&id_key, ev);
                false
            });
        }
        if saved.track_cwd {
            crate::chrome::watch_cwd(id, pane.term.as_ptr());
        }
        pane
    }

    /// Start the tab's program (`saved.argv`) in `pane`, also again in the
    /// same terminal once the last one ended: its scrollback stays.
    fn spawn_child(&self, id: &str, pane: &TerminalPane, saved: &SavedTab) {
        // Python `_spawned_at`: each start of the program
        pane.spawned_at.set(Some(std::time::Instant::now()));
        let spawn_argv = spawn_argv_for(&saved.argv);
        let cwd_raw = expand_tilde(&saved.cwd);
        let cwd = if std::path::Path::new(&cwd_raw).is_dir() {
            cwd_raw
        } else {
            expand_tilde("~")
        };
        let mut envv = sanitize_child_env(std::env::vars());
        if let Some(ref srv) = self.server {
            if let Some(ref sock) = srv.unix_sock {
                envv.push(format!("TABIT_SOCK={}", sock.display()));
            }
            if !self.server_owner.is_empty() {
                envv.push(format!("TABIT_OWNER={}", self.server_owner));
            }
        }
        if saved.is_ai() {
            // a password a command asks for with no terminal (ssh, sudo -A)
            // comes to Tabit Chat as a card
            let ask = askpass_env(self.server.as_ref().and_then(|s| s.local_port));
            if saved.tmux_session().is_some() {
                // tabit's tmux server outlives tabit: its new sessions take
                // these from its own environment, not from this launch
                set_tmux_env(&ask);
            }
            envv.retain(|e| !ask.iter().any(|(k, _)| e.starts_with(&format!("{k}="))));
            envv.extend(ask.iter().map(|(k, v)| format!("{k}={v}")));
            // Python writes the hook files before each new AI tab
            crate::hooks::ensure_all();
            if saved.tmux_session().is_none() {
                // a plain AI tab: its hooks name their status file after this
                envv.retain(|e| !e.starts_with("TABIT_AGENT="));
                envv.push(format!("TABIT_AGENT={id}"));
            }
        }
        let (id_err, vte_err) = (id.to_string(), pane.term.as_ptr() as usize);
        let prog = spawn_argv.first().cloned().unwrap_or_default();
        let pid_cell = Rc::clone(&pane.child_pid);
        pid_cell.set(0);
        pane.term.spawn_async(Some(&cwd), &spawn_argv, &envv, move |res| match res {
            // kept for the live folder (Python `_term_cwd`)
            Ok(pid) => pid_cell.set(pid),
            Err(e) => {
                eprintln!("[tabit] spawn {prog} failed: {e}");
                crate::remote_setup::on_app(move |app| {
                    if app.tabs.iter().any(|t| t.id == id_err && t.vte().is_some_and(|v| v.as_ptr() as usize == vte_err)) {
                        app.on_spawn_failed(&id_err, &prog, &e);
                    }
                });
            }
        });
    }

    /// The tab's program did not start (it is not installed): the tab says
    /// so and has exited. It stayed empty and "running" before.
    fn on_spawn_failed(&mut self, id: &str, prog: &str, err: &str) {
        let installed = crate::session::which(prog).is_some();
        if let Some(t) = self.tabs.iter().find(|t| t.id == id) {
            t.feed_note(&crate::serial::start_failed_text(prog, installed, err), false);
        }
        // 127 is what a shell gives for a command that is not there
        self.on_child_exited(id, 127 << 8, std::time::Duration::ZERO);
    }

    /// A restored asleep or exited AI tab: its terminal, with `note` in
    /// it and nothing running (Python `_ai_mark_asleep` / `_ai_mark_exited`).
    fn give_idle_pane(&mut self, id: &str, note: &str) {
        let Some(idx) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        let pane = self.build_terminal(id, &self.tabs[idx].saved);
        let t = &mut self.tabs[idx];
        t.content = Some(TabContent::Terminal(pane));
        t.feed_note(note, true);
        t.child_alive = false;
    }

    /// child-exited (Python `_on_child_exited`): an AI switch starts the
    /// new program in the same terminal; a tab put to sleep says so (and
    /// wakes if asked meanwhile); anything else has exited.
    fn on_child_exited(&mut self, id: &str, status: i32, age: std::time::Duration) {
        let Some(idx) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        self.tabs[idx].child_alive = false;
        if let Some((launch, stored, note)) = self.tabs[idx].respawn.take() {
            self.tabs[idx].feed_note(&note, true);
            self.respawn_ai_with(idx, launch, stored);
            self.tabs[idx].last_status = "unknown".to_string();
            set_status_glyph(self.tabs[idx].status_lbl, "unknown");
            self.save_state_soon();
            return;
        }
        if self.tabs[idx].saved.asleep {
            self.tabs[idx].feed_note(ASLEEP_NOTE, true);
            if std::mem::take(&mut self.tabs[idx].wake_on_exit) {
                // a chat line or a click came while it went
                self.ai_wake(idx);
            }
            self.save_state_soon();
            return;
        }
        self.mark_exited(id);
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id && t.exited) {
            t.died_young = died_young(t.restored && !t.saved.is_ai(), status, age);
        }
    }

    pub fn rebuild_sidebar(&mut self) {
        // a group's tabs sit together (groups_ui)
        self.normalize_group_order();
        self.prune_unused_groups();
        // the rows go out and come back: the selection is cleared on the
        // way out (listbox_clear says why) and the same row selected again
        // below. A header is built anew, so it is found by its colour.
        let sel = unsafe { tabit_vte::gtk::gtk_list_box_get_selected_row(self.listbox) };
        let sel_tab = self.tabs.iter().any(|t| t.row == sel).then_some(sel);
        let sel_header = all_group_colors()
            .iter()
            .map(|(c, _)| c.clone())
            .find(|c| !sel.is_null() && crate::groups_ui::header_row_of(c) == Some(sel));
        crate::groups_ui::forget_headers();
        tabit_vte::gtk::listbox_clear(self.listbox);
        let filter = self.filter_text.to_ascii_lowercase();
        let mut counts: HashMap<String, usize> = HashMap::new();
        for t in &self.tabs {
            if let Some(ref c) = t.saved.color {
                *counts.entry(c.clone()).or_insert(0) += 1;
            }
        }

        let mut seen_groups: HashSet<String> = HashSet::new();
        for t in &self.tabs {
            if !matches_filter(&t.saved, &filter) {
                continue;
            }
            if let Some(ref color) = t.saved.color {
                if seen_groups.insert(color.clone()) {
                    let collapsed = self.collapsed_groups.contains(color);
                    let name = crate::theme::group_shown(color, Some(&Value::Object(self.group_names.clone())));
                    let cnt = counts.get(color).copied().unwrap_or(0);
                    // Python `_make_group_header` (groups_ui.rs)
                    let hdr_row = crate::groups_ui::build_group_header(color, &name, collapsed, cnt);
                    unsafe { gtk_container_add(self.listbox, hdr_row) };
                    // clicks, fold, menu and drag of headers: the list
                    // handles them (groups_ui::install_listbox)
                    crate::groups_ui::enable_row_dnd(hdr_row, crate::groups_ui::RowKey::Header(color.clone()));
                }
                if self.collapsed_groups.contains(color) && filter.is_empty() {
                    continue;
                }
            }
            unsafe {
                if gtk_widget_get_parent(t.row) != self.listbox {
                    gtk_container_add(self.listbox, t.row);
                }
            }
        }
        unsafe { gtk_widget_show_all(self.listbox) };
        // the row selected before, else the shown tab's row (it was
        // selected before a filter or a fold hid it); a hidden row stays
        // unselected. No scroll: the list only put back what it had.
        let shown = self.active_tab.as_deref().and_then(|id| self.tabs.iter().find(|t| t.id == id)).map(|t| t.row);
        let in_list = |r: &*mut c_void| unsafe { gtk_widget_get_parent(*r) } == self.listbox;
        let again = [sel_tab, sel_header.and_then(|c| crate::groups_ui::header_row_of(&c)), shown]
            .into_iter()
            .flatten()
            .find(in_list);
        if let Some(row) = again {
            crate::chrome::select_row_quietly(self.listbox, row);
        }
        self.refresh_group_ai_summaries();
    }

    /// Python `_set_group_collapsed`: a fold always lands on the header,
    /// so no hidden tab stays selected; an unfold keeps what was selected
    /// (the list rebuild selects it again).
    pub fn toggle_group_collapse(&mut self, color: &str) {
        let folding = !self.collapsed_groups.remove(color);        if folding {
            self.collapsed_groups.insert(color.to_string());
        }
        self.save_state_soon();
        self.rebuild_sidebar();
        // the rebuilt header is a new row: it takes the keyboard again, so
        // a next Space or Enter folds it back
        if folding || self.sidebar_selection().1.as_deref() == Some(color) {
            self.select_header(color);
        }
    }

    pub fn on_row_selected(&mut self, row: *mut c_void) {
        let Some(idx) = self.tabs.iter().position(|t| t.row == row) else {
            // a group header: Python drops the Ctrl+click marks here too,
            // and gives the list the keyboard for rename / Space / Enter
            if !self.chrome.picked.is_empty() {
                self.clear_marks();
            }
            unsafe { gtk_widget_grab_focus(row) };
            return;
        };
        // a member of a folded group (shown by the filter) opens its group;
        // the list is in its row-selected signal, so rebuild from idle
        if let Some(c) = self.tabs[idx].saved.color.clone().filter(|c| self.collapsed_groups.contains(c)) {
            self.collapsed_groups.remove(&c);
            self.save_state_soon();
            idle_add(|| {
                if let Some(app) = crate::chrome::app_rc() {
                    if let Ok(mut m) = app.try_borrow_mut() {
                        m.rebuild_sidebar();
                    }
                }
            });
        }
        let id = self.tabs[idx].id.clone();
        self.chrome_tab_shown(&id);
        self.mount_tab(&id);
    }

    pub fn mount_tab(&mut self, id: &str) {
        // Wake asleep tab lazily when clicked (exited AI tabs wait for Resume
        // tab); a right-click only shows it
        let no_wake = self.no_wake.as_deref() == Some(id);
        if let Some(idx) = self.tabs.iter().position(|t| t.id == id) {
            let t = &self.tabs[idx];
            let asleep_ai = t.saved.is_ai() && t.saved.asleep && !t.exited;
            if no_wake {
            } else if asleep_ai {
                self.wake_or_later(idx);
            } else if !self.tabs[idx].started && self.tabs[idx].content.is_none() && !self.tabs[idx].exited {
                self.tabs[idx].saved.asleep = false;
                self.tabs[idx].exited = false;
                self.tabs[idx].died_young = false;
                remove_class(self.tabs[idx].row, "dead");
                let tp = self.build_and_spawn_terminal(&self.tabs[idx].id, &self.tabs[idx].saved);
                self.tabs[idx].content = Some(TabContent::Terminal(tp));
                self.tabs[idx].started = true;
                self.tabs[idx].child_alive = true;
                self.tabs[idx].last_status = "idle".to_string();
                set_status_glyph(self.tabs[idx].status_lbl, "");
                crate::chrome::set_row_sub(self.tabs[idx].sub_lbl, &crate::chrome::shown_sub(&self.tabs[idx].saved));
            }
            self.tabs[idx].needs_ack = false;
        }

        self.active_tab = Some(id.to_string());
        let target_frame = self.content_frame;

        // Sync lazy WebKit2 previews across notes (0 MB when not shown)
        for t in &self.tabs {
            if let Some(TabContent::Note(ref np)) = t.content {
                let visible = self.active_tab.as_deref() == Some(t.id.as_str());
                np.sync_visible(visible);
            }
        }

        container_clear(target_frame);
        if let Some(t) = self.tabs.iter().find(|t| t.id == id) {
            if let Some(w) = t.widget_ptr() {
                unsafe {
                    if !gtk_widget_get_parent(w).is_null() {
                        container_clear(gtk_widget_get_parent(w));
                    }
                    gtk_container_add(target_frame, w);
                    gtk_widget_show_all(target_frame);
                }
                self.focus_widget_of(t);
            }
        }
        self.sync_window_title();
        self.sync_cmd_bar_visible();
    }

    fn focus_widget_of(&self, t: &TabEntry) {
        match &t.content {
            Some(TabContent::Terminal(tp)) => unsafe { gtk_widget_grab_focus(tp.term.as_ptr()) },
            Some(TabContent::Note(np)) => unsafe { gtk_widget_grab_focus(np.editor) },
            None => {}
        }
    }

    pub fn focus_active_content(&self) {
        let _ = (
            self.main_paned,
            self.tabs.first().map(|t| (t.group_bar, t.sub_lbl, t.close_btn)),
        );
        if let Some(id) = self.active_tab.as_deref() {
            if let Some(t) = self.tabs.iter().find(|t| t.id == id) {
                self.focus_widget_of(t);
            }
        }
    }

    pub fn mark_exited(&mut self, id: &str) {
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
            if t.saved.asleep {
                // put to sleep for memory: its AI ended on purpose
                return;
            }
            t.exited = true;
            t.typing_queue = None;
            t.last_status = "exited".to_string();
            add_class(t.row, "dead");
            // Python `_on_child_exited`: "exited" below the name; only an
            // AI tab shows the ✕
            crate::chrome::set_row_sub(t.sub_lbl, tr("exited"));
            set_status_glyph(t.status_lbl, if t.saved.is_ai() { "exited" } else { "" });
        }
        self.log_stop(id, "the program ended");
    }

    /// The tab whose terminal this is.
    pub(crate) fn tab_of_terminal(&self, term: &tabit_vte::VteTerminal) -> Option<String> {
        self.tabs.iter().find(|t| t.vte().is_some_and(|v| v.as_ptr() == term.as_ptr())).map(|t| t.id.clone())
    }

    pub fn close_tab(&mut self, id: &str, kill_tmux: bool) {
        self.log_stop(id, "the tab was closed");
        let Some(pos) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        if kill_tmux {
            // closed by hand: Reopen closed tab can bring it back
            let mut saved = self.tabs[pos].saved.clone();
            saved.set_exited_flag(false);
            saved.asleep = false;
            if let Some(argv) = saved.is_ai().then(|| self.resume_argv_of(pos)).flatten() {
                saved.argv = argv;
            }
            self.chrome.closed.push((pos, saved));
            if self.chrome.closed.len() > CLOSED_KEPT {
                self.chrome.closed.remove(0);
            }
        }
        // read before the row goes (Python `was_selected`)
        let (sel_tab, sel_header) = self.sidebar_selection();
        let was_selected = sel_tab.as_deref() == Some(id);
        let was_shown = self.active_tab.as_deref() == Some(id);
        let mut removed = self.tabs.remove(pos);
        if kill_tmux {
            if let Some(sess) = removed.saved.tmux_session() {
                if should_kill_tmux_on_close(&sess, self.tabs.iter().map(|t| &t.saved)) {
                    std::thread::spawn(move || tmux_kill_session(&sess));
                }
            }
        }
        crate::groups_ui::forget_row(removed.row);
        // its in-app card and its desktop popup are about a tab that
        // will not be there to open (Python `_clear_toasts_for` + close)
        self.toasts_tab_closed(id);
        self.chrome.picked.remove(id);
        self.chrome.cwd_wanted.remove(id);
        removed.content = None;
        unsafe {
            gtk_widget_destroy(removed.row);
            tabit_vte::gtk::g_object_unref(removed.row);
        }
        if was_shown {
            self.active_tab = None;
            container_clear(self.content_frame);
        }
        let after = after_close(self.tabs.len(), pos, was_selected, was_shown, sel_header.is_some());
        if after == AfterClose::Quit {
            // Python: no tab left quits tabit, as the window's close does
            self.on_quit();
            crate::chrome::begin_quit();
            unsafe { gtk_main_quit() };
            return;
        }
        self.rebuild_sidebar();
        if let AfterClose::Show(i, select) = after {
            let next_id = self.tabs[i].id.clone();
            if select {
                self.select_tab(&next_id);
            } else {
                // a group header keeps the selection; only the content changes
                self.mount_tab(&next_id);
            }
        }
        self.save_state_soon();
    }

    /// Select tab `id` in the list and show it. A folded group opens first,
    /// so the row is there to select (Python `_on_row_selected` opens the
    /// group of a selected member).
    pub(crate) fn select_tab(&mut self, id: &str) {
        self.select_row_of(id);
        // row-selected cannot borrow the app now: tell chrome here
        self.chrome_tab_shown(id);
        self.mount_tab(id);
    }

    /// Select tab `id`'s row, its folded group opened first.
    pub(crate) fn select_row_of(&mut self, id: &str) {
        let Some((row, color)) = self.tabs.iter().find(|t| t.id == id).map(|t| (t.row, t.saved.color.clone())) else {
            return;
        };
        if let Some(c) = color.filter(|c| self.collapsed_groups.contains(c)) {
            self.collapsed_groups.remove(&c);
            self.save_state_soon();
            self.rebuild_sidebar();
        }
        unsafe { gtk_list_box_select_row(self.listbox, row) };
    }

    /// Select a group header: no tab opens; the list takes the keyboard so
    /// Space or Enter folds it (Python `_on_row_selected` on a header).
    pub(crate) fn select_header(&mut self, color: &str) {
        let Some(h) = crate::groups_ui::header_row_of(color) else { return };
        unsafe {
            gtk_list_box_select_row(self.listbox, h);
            // the row itself: the list takes no focus of its own
            gtk_widget_grab_focus(h);
        }
        if !self.chrome.picked.is_empty() {
            self.clear_marks();
        }
    }

    pub fn apply_filter(&mut self, text: &str) {
        self.filter_text = text.trim().to_string();
        self.rebuild_sidebar();
    }

    /// The first tab the filter shows; none while the box is empty.
    fn first_filtered(&self) -> Option<String> {
        let filter = self.filter_text.to_ascii_lowercase();
        if filter.is_empty() {
            return None;
        }
        self.tabs.iter().find(|t| matches_filter(&t.saved, &filter)).map(|t| t.id.clone())
    }

    pub fn apply_settings(&mut self, updated: &Map<String, Value>) {
        self.settings = updated.clone();
        let theme_key = updated
            .get("theme")
            .and_then(|v| v.as_str())
            .unwrap_or("tokyo-night");
        let ui_sz = updated
            .get("ui_font_size")
            .and_then(|v| v.as_i64())
            .unwrap_or(10) as i32;
        tabit_vte::gtk::load_css(self.css_provider, &build_theme_css(theme_key, ui_sz));
        crate::chrome::prefer_dark_theme(!get_theme(theme_key).is_light());

        let font = updated
            .get("term_font")
            .and_then(|v| v.as_str())
            .unwrap_or("Monospace");
        let font_sz = updated
            .get("term_font_size")
            .and_then(|v| v.as_i64())
            .unwrap_or(12) as i32;
        let line_sp = updated
            .get("term_line_spacing")
            .and_then(|v| v.as_f64())
            .unwrap_or(1.20);

        for t in &self.tabs {
            if let Some(vte) = t.vte() {
                vte.set_font(font, font_sz);
                vte.set_cell_height_scale(line_sp);
            }
        }
        self.recolor_terminals(theme_key);
        // Python Save: `_apply_note_wrap_setting` and `_apply_editor_font`
        let wrap = updated.get("note_wrap").and_then(|v| v.as_bool()).unwrap_or(true);
        for np in self.open_notes() {
            np.set_wrap(wrap);
            np.apply_theme();
        }
        let (note_font, note_sz) = crate::note::note_font(updated);
        self.apply_note_font(&note_font, note_sz);
        if !self.no_remote {
            self.sync_server();
        }
    }

    /// Color every open terminal with theme `theme_key` (Python
    /// `_apply_term_colors`); Save and the theme preview both use it.
    pub fn recolor_terminals(&self, theme_key: &str) {
        let theme = get_theme(theme_key);
        for t in &self.tabs {
            if let Some(vte) = t.vte() {
                vte.set_colors(theme.fg, theme.bg, &theme.palette);
            }
        }
    }

    /// Show every open note in `family` at `size` pt (Python
    /// `_apply_editor_font`).
    pub fn apply_note_font(&self, family: &str, size: i64) {
        for np in self.open_notes() {
            np.set_font(family, size);
        }
    }

    pub fn open_notes(&self) -> impl Iterator<Item = &Rc<NotePane>> {
        self.tabs.iter().filter_map(|t| match &t.content {
            Some(TabContent::Note(np)) => Some(np),
            _ => None,
        })
    }

    pub fn tick_ai_monitor(&mut self) {
        // hook files are checked between ticks (started on the first tick)
        crate::ai_monitor::start_hook_poll();
        let win_active = crate::ai_monitor::window_active(self.win);
        // (tab id, before, now) for the in-app cards (toasts.rs)
        let mut changes: Vec<(String, String, String)> = Vec::new();
        for idx in 0..self.tabs.len() {
            changes.extend(self.tick_ai_tab(idx, win_active));
        }
        self.toasts_status_changes(changes);
        self.refresh_group_ai_summaries();

        self.type_held_lines();
        self.ai_follow_sessions();

        let sleep_on = self
            .settings
            .get("ai_sleep_on_pressure")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let now = PressureGuard::now();
        if let Some(p) = self.pressure_guard.look(sleep_on, now, mem_pressure) {
            let pick = (0..self.tabs.len())
                .filter(|&i| self.can_sleep(i))
                .map(|i| (i, self.last_used(i)))
                .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
            if let Some((i, _)) = pick {
                eprintln!("[tabit] memory pressure {p:.0}%: {} sleeps", self.tabs[i].saved.label);
                if self.ai_sleep(i) {
                    self.pressure_guard.slept(now);
                }
            }
        }
    }

    /// A status look at AI tab `idx`: (tab id, before, now) when it changed.
    fn tick_ai_tab(&mut self, idx: usize, win_active: bool) -> Option<(String, String, String)> {
        let store = manifests();
        let t = &mut self.tabs[idx];
        if !t.saved.is_ai() {
            return None;
        }
        // selected means watched, which a tab in a window behind something
        // else is not: without this it never reaches ready
        let is_sel = win_active && self.active_tab.as_deref() == Some(t.id.as_str());
        let key = t.hook_key();
        let prog = crate::ai_launch::ai_cli_path_of(&t.saved.argv).map(|(cli, _)| cli);
        let kind = tabit_core::agent_detect::agent_kind(prog.as_deref(), &t.saved.argv);
        let tmux = t.saved.tmux_session();
        let look = crate::ai_monitor::AiLook {
            kind,
            argv: &t.saved.argv,
            hook_key: Some(key.as_str()),
            esc_ends_turn: crate::ai_monitor::esc_ends_turn(&t.saved.argv),
            selected: is_sel,
            exited: t.exited,
            asleep: t.saved.asleep,
        };
        let prev_st = t.last_status.clone();
        let prev_unseen = t.ai_tracker.unseen;
        let content = &t.content;
        let st = t.ai_tracker.update(
            store,
            &look,
            &hooks_dir(),
            || match content {
                Some(TabContent::Terminal(tp)) => crate::ai_monitor::ai_tail_text(&tp.term),
                _ => String::new(),
            },
            || tmux.as_deref().is_some_and(crate::ai_monitor::tmux_pane_in_mode),
        );
        if st == "working" {
            t.last_busy = wall_secs();
        }
        if st == prev_st {
            if t.ai_tracker.unseen != prev_unseen {
                // the reply beside background work was seen: only the glyph changes
                set_status_glyph(t.status_lbl, glyph_status(&st, t.ai_tracker.unseen));
            }
            return None;
        }
        if st == "working" {
            t.box_back = None; // a turn began: the box went with it (Python `_tg_box_back`)
        }
        set_status_glyph(t.status_lbl, glyph_status(&st, t.ai_tracker.unseen));
        t.last_status = st.clone();
        Some((t.id.clone(), prev_st, st))
    }

    /// Status looks at these AI tabs now (output, a title, a hook file).
    pub(crate) fn ai_status_now(&mut self, idxs: &[usize]) {
        if idxs.is_empty() {
            return;
        }
        let win_active = crate::ai_monitor::window_active(self.win);
        let changes: Vec<_> = idxs.iter().filter_map(|&i| self.tick_ai_tab(i, win_active)).collect();
        if !changes.is_empty() {
            self.toasts_status_changes(changes);
            self.refresh_group_ai_summaries();
        }
    }

    /// Type the chat lines held while a tab woke, once it is up.
    fn type_held_lines(&mut self) {
        for idx in 0..self.tabs.len() {
            if self.tabs[idx].held_lines.is_empty() {
                continue;
            }
            let t = &self.tabs[idx];
            if t.exited {
                eprintln!("[tabit] {} ended while waking: {} held line(s) dropped", t.saved.label, t.held_lines.len());
                self.tabs[idx].held_lines.clear();
                continue;
            }
            let up = t.started && !t.saved.asleep && t.vte().is_some() && !self.tab_waking(t);
            if !held_lines_may_go(up, &t.last_status) {
                continue;
            }
            let id = t.id.clone();
            for line in std::mem::take(&mut self.tabs[idx].held_lines) {
                let (code, out) = self.handle_bridge_cmd(GuiCommand::Act {
                    id: id.clone(),
                    op: "send".into(),
                    body: json!({ "text": line }),
                });
                if code != 200 {
                    eprintln!("[tabit] held line for {id} not typed: {out}");
                }
            }
        }
    }

    /// When this AI tab last worked, or its conversation last changed.
    fn last_used(&self, idx: usize) -> f64 {
        let t = &self.tabs[idx];
        let tx = resolve_tab_transcript(&hooks_dir(), &t.hook_key(), t.cli_hint(), &t.saved.argv);
        let mtime = tx
            .and_then(|p| fs::metadata(p).ok())
            .and_then(|m| m.modified().ok())
            .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        t.last_busy.max(mtime)
    }

    /// The command that makes this AI tab go on with its conversation, or
    /// None when it has none to go on with (then it must not sleep).
    fn resume_argv_of(&self, idx: usize) -> Option<Vec<String>> {
        let t = &self.tabs[idx];
        let cli = t.cli_hint();
        let tx = resolve_tab_transcript(&hooks_dir(), &t.hook_key(), cli, &t.saved.argv);
        let projects = PathBuf::from(expand_tilde("~/.claude/projects"));
        let sid = ai_resume_session(tx.as_deref(), &t.saved.argv, cli, &expand_tilde(&t.saved.cwd), &projects)?;
        // Python's command form is rebuilt whole (`_ai_argv_with_session`):
        // that session and nothing else
        if crate::ai_launch::ai_cli_path_of(&t.saved.argv).is_some() {
            return Some(crate::ai_launch::ai_argv_with_session(&t.saved.argv, &sid));
        }
        argv_with_resume(&t.saved.argv, cli, &sid)
    }

    /// Whether this AI tab can stop now and later go on with the same
    /// conversation (Python `_ai_can_sleep`): it runs, waits for you (idle
    /// or ready, never working, asking or with background work), is not on
    /// screen, and has a conversation to resume.
    fn can_sleep(&self, idx: usize) -> bool {
        self.can_sleep_as(idx, false)
    }

    /// `can_sleep`, or for the menu's "Put to sleep" (`asked`): asked for
    /// by hand, a tab on screen may sleep too (a right-click shows it).
    fn can_sleep_as(&self, idx: usize, asked: bool) -> bool {
        let t = &self.tabs[idx];
        let shown = !asked && self.active_tab.as_deref() == Some(t.id.as_str());
        let facts = SleepFacts {
            is_ai: t.saved.is_ai(),
            running: !t.exited && !t.saved.asleep && t.started && matches!(t.content, Some(TabContent::Terminal(_))),
            status: &t.last_status,
            shown,
        };
        // the costly checks (a /proc scan, transcript lookup) only when needed;
        // a dev server it keeps up is running work too
        may_sleep(&facts)
            && t.ai_tracker.screen_bg.is_empty()
            && bg_items(&hooks_dir(), &t.hook_key(), &bg_env()).is_empty()
            && self.resume_argv_of(idx).is_some()
    }

    /// Stop this AI tab's agent to free memory (Python `_ai_sleep` +
    /// `_ai_mark_asleep`): its command now resumes its conversation, its
    /// tmux session (exact name) ends, and it is saved as `"asleep": true`.
    /// The terminal and its scrollback stay; child-exited writes the
    /// asleep line in it. Opening it, or a chat line, wakes it.
    fn ai_sleep(&mut self, idx: usize) -> bool {
        let Some(argv) = self.resume_argv_of(idx) else {
            return false;
        };
        let t = &mut self.tabs[idx];
        let sess = t.saved.tmux_session();
        t.saved.argv = argv;
        t.saved.asleep = true;
        t.wake_on_exit = false;
        if let Some(sess) = sess {
            // its attach ends: child-exited
            std::thread::spawn(move || tmux_kill_session(&sess));
        } else if !stop_child(t) {
            // no process to signal: dropping the terminal ends it
            t.content = None;
            t.child_alive = false;
        }
        t.started = false;
        t.typing_queue = None;
        t.last_status = "asleep".to_string();
        add_class(t.row, "dead");
        set_status_glyph(t.status_lbl, "asleep");
        crate::chrome::set_row_sub(t.sub_lbl, tr(ASLEEP_SUB));
        self.save_state_soon();
        true
    }

    /// Wake AI tab `idx` now, or once its program has ended when it is
    /// still on its way to sleep (Python `_wake_on_exit`).
    fn wake_or_later(&mut self, idx: usize) {
        if wake_waits(self.tabs[idx].saved.asleep, self.tabs[idx].child_alive) {
            self.tabs[idx].wake_on_exit = true;
        } else {
            self.ai_wake(idx);
        }
    }

    /// A click on tab `id`'s row. The shown tab asleep (a right-click
    /// showed it, or it was put to sleep on screen) gets no row-selected,
    /// as its row is selected already: the click wakes it here.
    pub(crate) fn tab_row_clicked(&mut self, id: &str) {
        if self.active_tab.as_deref() != Some(id) {
            return;
        }
        if let Some(i) = self.tabs.iter().position(|t| t.id == id) {
            let t = &self.tabs[i];
            if t.saved.is_ai() && t.saved.asleep && !t.exited && !t.wake_on_exit {
                self.wake_or_later(i);
            }
        }
    }

    /// Start a sleeping or exited AI tab again; its command resumes the
    /// conversation (Python `_ai_wake`).
    fn ai_wake(&mut self, idx: usize) {
        self.tabs[idx].wake_on_exit = false;
        if !self.tabs[idx].saved.asleep {
            // an exited tab: go on with the conversation it had (read before
            // its hook files are cleared below)
            if let Some(argv) = self.resume_argv_of(idx) {
                self.tabs[idx].saved.argv = argv;
            }
        }
        let t = &mut self.tabs[idx];
        if matches!(t.cli_hint(), "claude" | "grok") {
            clear_hook_files(&hooks_dir(), &t.hook_key());
        }
        t.ai_tracker = AiTracker::default();
        t.woke_at = Some(PressureGuard::now());
        // not the first to sleep again before it is used
        t.last_busy = wall_secs();
        crate::chrome::set_row_sub(t.sub_lbl, &t.saved.sub);
        t.feed_note("waking up", false);
        let id = t.id.clone();
        self.respawn_tab_terminal(&id);
        self.tabs[idx].last_status = "unknown".to_string();
        set_status_glyph(self.tabs[idx].status_lbl, "unknown");
        self.save_state_soon();
    }

    /// True while a tab woken a moment ago may not be up yet.
    fn tab_waking(&self, t: &TabEntry) -> bool {
        let Some(at) = t.woke_at else {
            return false;
        };
        let since = PressureGuard::now() - at;
        if since >= WAKE_GRACE_SEC {
            return false;
        }
        if matches!(t.cli_hint(), "claude" | "grok") {
            return !hooks_dir().join(t.hook_key()).exists();
        }
        since < WAKE_NO_HOOKS_SEC
    }

    /// For a background-task stop of AI tab `id`: its hook key, its tmux
    /// session, whether Claude's own panel may be used (Python: a tmux tab
    /// that runs and is not working or asking), and the process the task
    /// must run below (the tmux pane's AI, else tabit itself).
    pub fn bg_info(&self, id: &str) -> Option<BgInfo> {
        let t = self.tabs.iter().find(|t| t.id == id && t.saved.is_ai())?;
        let tmux = t.saved.tmux_session();
        let can_ui = tmux.is_some()
            && !t.exited
            && !t.saved.asleep
            && !matches!(t.last_status.as_str(), "working" | "blocked");
        let root = tmux.is_none().then_some(std::process::id() as i32);
        Some(BgInfo {
            key: t.hook_key(),
            tmux,
            can_ui,
            root,
            screen_bg: t.ai_tracker.screen_bg.clone(),
        })
    }

    /// Collect lightweight in-memory hook metadata on the GTK thread; transcript
    /// resolution and `/proc` background task checks run off-thread in `bridge_impl.rs`.
    fn tab_hook_facts(&self, t: &TabEntry) -> Value {
        let cli = t.cli_hint();
        let key = t.hook_key();
        let waking = self.tab_waking(t);
        let status = hook_status(t.exited, t.saved.asleep, waking, &t.last_status);
        // agy's tasks when idle; Claude's agents and shells while it works,
        // read off its screen (the hook's `.bg` list is gone during a turn)
        let bg = if matches!(status, "background" | "working") && !t.ai_tracker.screen_bg.is_empty() {
            json!(t.ai_tracker.screen_bg)
        } else {
            json!([])
        };
        let mut info = json!({
            "id": t.id,
            "title": t.saved.label,
            "cli": cli,
            "status": status,
            "asleep": t.saved.asleep,
            "exited": t.exited,
            "bg": bg,
            "unseen": status == "background" && t.ai_tracker.unseen,
            "_hook_key": key,
            "_argv": t.saved.argv,
        });
        if waking {
            info["waking"] = json!(true);
        }
        info
    }

    pub(crate) fn show_tab_context_menu(&self, id: &str, ev: *const c_void) {
        // Python `_on_tab_button` right-click: Rename…, Resume /
        // Background tasks for an AI tab, Group color ▸ (no split view here)
        let menu = unsafe { gtk_menu_new() };
        let idx = self.tabs.iter().position(|t| t.id == id);
        let is_ai = idx.is_some_and(|i| self.tabs[i].saved.is_ai());
        if idx.is_some() {
            // Python selects the row (and shows the tab); an asleep tab is
            // not woken by it. Looked up by id inside idle_add so a remote
            // close in between never dereferences a freed row.
            let id_sel = id.to_string();
            idle_add(move || {
                GTK_APP.with(|cell| {
                    let Some(rc) = cell.borrow().clone() else { return };
                    let Some((listbox, row)) = rc.try_borrow_mut().ok().and_then(|mut app| {
                        let row = app.tabs.iter().find(|t| t.id == id_sel)?.row;
                        app.no_wake = Some(id_sel.clone());
                        Some((app.listbox, row))
                    }) else {
                        return;
                    };
                    // row-selected comes in here and borrows the app itself
                    unsafe { gtk_list_box_select_row(listbox, row) };
                    if let Ok(mut app) = rc.try_borrow_mut() {
                        app.no_wake = None;
                    };
                });
            });
        }
        let mut items: Vec<(&str, &str)> = vec![(tr("Rename…"), "rename")];
        if let Some(i) = idx.filter(|_| is_ai) {
            // Python: an exited or asleep tab (`dead`) offers Resume tab
            if self.tabs[i].exited || self.tabs[i].saved.asleep {
                items.push((tr("Resume tab"), "resume"));
            } else if self.can_sleep_as(i, true) {
                // Rust only: Python sleeps tabs on memory pressure alone
                items.push((tr("Put to sleep (frees memory)"), "sleep"));
            }
        }
        for (lbl, op) in items {
            let mi = unsafe { gtk_menu_item_new_with_label(cstr(lbl).as_ptr()) };
            unsafe { gtk_menu_shell_append(menu, mi) };
            let id_c = id.to_string();
            let op_s = op.to_string();
            connect_void(mi, "activate", move || {
                GTK_APP.with(|cell| {
                    if let Some(ref rc) = *cell.borrow() {
                        match op_s.as_str() {
                            "rename" => Self::run_prompt_rename_tab(rc, &id_c),
                            _ => {
                                if let Ok(mut app) = rc.try_borrow_mut() {
                                    let pos = app.tabs.iter().position(|x| x.id == id_c);
                                    match op_s.as_str() {
                                        "sleep" => {
                                            if let Some(i) = pos.filter(|&i| app.can_sleep_as(i, true)) {
                                                app.ai_sleep(i);
                                            }
                                        }
                                        "resume" => {
                                            if let Some(i) = pos {
                                                app.wake_or_later(i);
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                    }
                });
            });
        }
        if is_ai {
            self.append_bg_submenu(menu, id);
        }
        if let Some(i) = idx {
            let used = crate::groups_ui::used_colors(&self.tabs.iter().map(|t| (t.id.clone(), t.saved.color.clone())).collect::<Vec<_>>());
            crate::groups_ui::append_group_color_menu(menu, id, self.tabs[i].saved.color.as_deref(), &used, &self.group_names);
            crate::reclog::append_menu(self, menu, id);
        }
        // Free the menu once it closes. "deactivate" comes before the chosen
        // item's "activate", so destroy it from idle, after that handler.
        let menu_addr = menu as usize;
        let mut freed = false;
        connect_void(menu, "deactivate", move || {
            if !std::mem::replace(&mut freed, true) {
                idle_add(move || unsafe { gtk_widget_destroy(menu_addr as *mut c_void) });
            }
        });
        unsafe {
            gtk_widget_show_all(menu);
            gtk_menu_popup_at_pointer(menu, ev);
        }
    }

    /// Python v2.4.3 "Background tasks (N)" submenu: one Stop item per
    /// stoppable task (a server shows its ports), the rest greyed out.
    fn append_bg_submenu(&self, menu: *mut c_void, id: &str) {
        let Some(t) = self.tabs.iter().find(|t| t.id == id) else {
            return;
        };
        let items = bg_items(&hooks_dir(), &t.hook_key(), &bg_env());
        if items.is_empty() {
            return;
        }
        let sub = unsafe { gtk_menu_new() };
        let root = unsafe { gtk_menu_item_new_with_label(cstr(&trf(format!("Background tasks ({})", items.len()))).as_ptr()) };
        unsafe { gtk_menu_item_set_submenu(root, sub) };
        for it in &items {
            let label = trf(bg_menu_label(it));
            let mi = unsafe { gtk_menu_item_new_with_label(cstr(&label).as_ptr()) };
            if it.get("stoppable").and_then(|v| v.as_bool()) == Some(true) {
                let id_c = id.to_string();
                let task_id = it.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                connect_void(mi, "activate", move || {
                    let info = GTK_APP.with(|cell| {
                        let b = cell.borrow();
                        let rc = b.as_ref()?;
                        let app = rc.try_borrow().ok()?;
                        app.bg_info(&id_c)
                    });
                    let Some(info) = info else {
                        return;
                    };
                    let tid = task_id.clone();
                    // the panel path waits for Claude's screen: off the GTK thread
                    std::thread::spawn(move || {
                        let (code, out) = agent_hook_bg_stop(
                            &bg_env(),
                            &hooks_dir(),
                            &info.key,
                            &tid,
                            info.tmux.as_deref(),
                            info.can_ui,
                            info.root_pid(),
                        );
                        if code != 200 {
                            eprintln!("[tabit] stop background task {tid}: {out}");
                        }
                    });
                });
            } else {
                unsafe { gtk_widget_set_sensitive(mi, 0) };
            }
            unsafe { gtk_menu_shell_append(sub, mi) };
        }
        unsafe { gtk_menu_shell_append(menu, root) };
    }

    fn focused_tab_id(&self) -> Option<String> {
        self.active_tab.clone()
    }

    /// Python `_navigate_session` (Ctrl+PageUp/Down): walk the rows the
    /// list shows, group headers too. A header is only selected; a hidden
    /// or filtered tab is never a stop.
    fn step_tab(&mut self, delta: isize) {
        use crate::groups_ui::{shown_items, step_item, NavItem};
        let filter = self.filter_text.to_ascii_lowercase();
        let rows: Vec<(&str, Option<&str>, bool)> = self
            .tabs
            .iter()
            .map(|t| (t.id.as_str(), t.saved.color.as_deref(), matches_filter(&t.saved, &filter)))
            .collect();
        // from a selected header, else from the tab shown now
        let current = match self.sidebar_selection() {
            (_, Some(c)) => Some(NavItem::Header(c)),
            _ => self.active_tab.clone().map(NavItem::Tab),
        };
        let keep = match &current {
            Some(NavItem::Tab(id)) => Some(id.as_str()),
            _ => None,
        };
        let items = shown_items(&rows, &self.collapsed_groups, !filter.is_empty(), keep);
        match step_item(&items, current.as_ref(), delta) {
            Some(NavItem::Header(c)) => self.select_header(&c),
            Some(NavItem::Tab(id)) => self.select_tab(&id),
            None => {}
        }
    }

    fn move_tab(&mut self, id: &str, delta: isize) {
        let Some(idx) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        // Python `_move_session`: groups stay whole (groups_ui)
        let row = self.tabs[idx].row;
        let mut st = self.group_state();
        if let Some(c) = st.slots[idx].1.clone() {
            st.collapsed.remove(&c); // a move inside a folded group unfolds it
        }
        let mut moved = false;
        for _ in 0..delta.unsigned_abs() {
            let Some(i) = st.slots.iter().position(|s| s.0 == id) else { break };
            match crate::groups_ui::move_session(&st.slots, &st.collapsed, i, delta.signum()) {
                Some(next) => {
                    st.slots = next;
                    moved = true;
                }
                None => break,
            }
        }
        if !moved {
            return;
        }
        self.apply_group_state(st);
        unsafe { gtk_list_box_select_row(self.listbox, row) };
    }

    pub(crate) fn set_tab_group_color(&mut self, id: &str, color: Option<String>, group_name: Option<String>) {
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
            if let Some(ref prev) = t.saved.color {
                remove_class(t.group_bar, &format!("grp-{prev}"));
            }
            if let Some(ref c) = color {
                add_class(t.group_bar, &format!("grp-{c}"));
                if let Some(gn) = group_name {
                    if !gn.trim().is_empty() {
                        self.group_names.insert(c.clone(), json!(gn.trim()));
                        let mut p = Map::new();
                        p.insert("group_names".into(), Value::Object(self.group_names.clone()));
                        let _ = save_settings(&self.cfg_dir.join("settings.json"), &p);
                    }
                }
            }
            t.saved.color = color;
            self.rebuild_sidebar();
            self.save_state_soon();
        }
    }

    pub fn rebuild_cmd_bar(&self) {
        container_clear(self.cmd_bar);
        // Python `_populate_cmd_bar`: Find first, the commands, then the
        // edit icon at the end
        crate::chrome::add_cmd_bar_find(self);
        for qc in &self.commands {
            // its key beside it, as on Find
            let key = if qc.key.is_empty() { String::new() } else { crate::shortcuts::accel_text(&qc.key) };
            let label = if key.is_empty() { qc.short() } else { format!("{}  ({key})", qc.short()) };
            let btn = unsafe { gtk_button_new_with_label(cstr(&label).as_ptr()) };
            let tip = trf(format!("{} “{}”", if qc.enter { "runs" } else { "types" }, qc.cmd)) + &if key.is_empty() { key } else { format!(" — {key}") };
            unsafe {
                tabit_vte::gtk::gtk_widget_set_tooltip_text(btn, cstr(&tip).as_ptr());
                gtk_widget_set_can_focus(btn, 0);
                gtk_box_pack_start(self.cmd_bar, btn, 0, 0, 0);
            }
            let qc = qc.clone();
            connect_void(btn, "clicked", move || {
                GTK_APP.with(|cell| {
                    if let Some(ref rc) = *cell.borrow() {
                        if let Ok(app) = rc.try_borrow() {
                            app.type_quick(&qc);
                        }
                    }
                });
            });
        }
        // Python: one edit icon opens the list (add / edit / delete)
        let add_btn = unsafe {
            crate::chrome::ffi::gtk_button_new_from_icon_name(c"document-edit-symbolic".as_ptr(), crate::chrome::ffi::GTK_ICON_SIZE_MENU)
        };
        unsafe {
            crate::chrome::ffi::gtk_button_set_relief(add_btn, crate::chrome::ffi::GTK_RELIEF_NONE);
            gtk_widget_set_can_focus(add_btn, 0);
            tabit_vte::gtk::gtk_widget_set_tooltip_text(add_btn, cstr(tr("Edit quick commands…")).as_ptr());
            gtk_box_pack_end(self.cmd_bar, add_btn, 0, 0, 0);
        }
        connect_void(add_btn, "clicked", || {
            let app = GTK_APP.with(|cell| cell.borrow().clone());
            if let Some(rc) = app {
                crate::chrome::run_edit_commands(&rc);
            }
        });
        unsafe { gtk_widget_show_all(self.cmd_bar) };
    }

    /// Type a quick command into the terminal shown, if one is.
    fn type_quick(&self, qc: &QuickCmd) {
        if let Some(vte) = self.active_vte() {
            vte.feed_child(qc.typed().as_bytes());
            self.focus_active_content();
        }
    }

    /// A key with the Mac's Command key. A text box keeps the ones it knows;
    /// in a terminal none is left over to type its letter there.
    #[cfg(target_os = "macos")]
    fn command_key(app: &Rc<RefCell<TabitApp>>, kv: u32, states: [u32; 2]) -> bool {
        let Ok((win, term)) = app.try_borrow().map(|b| (b.win, b.active_vte().map(|v| v.as_ptr()))) else { return false };
        let key = char::from_u32(crate::shortcuts::normalize_event_key(kv, 0).0);
        // the Mac's own three; with Shift too they are tabit's
        if states[0] & tabit_vte::gtk::GDK_SHIFT_MASK == 0 {
            match key {
                Some('q') => unsafe { crate::ui_util::gtk_window_close(win) }, // asks about unsaved notes
                Some('h') => crate::mac::hide(),
                Some('m') => unsafe { crate::ui_util::gtk_window_iconify(win) },
                _ => {}
            }
            if matches!(key, Some('q' | 'h' | 'm')) {
                return true;
            }
        }
        let focus = unsafe { gtk_window_get_focus(win) };
        if crate::ui_util::is_entry(focus) && matches!(key, Some('a' | 'c' | 'v' | 'x' | 'z')) {
            return false;
        }
        states.iter().any(|&s| Self::dispatch_window_key(app, kv, s)) || term.is_some_and(|t| t == focus)
    }

    fn dispatch_window_key(app: &Rc<RefCell<TabitApp>>, kv: u32, state: u32) -> bool {
        let act = {
            let Ok(b) = app.try_borrow() else {
                return false;
            };
            let on_list = b.list_key(kv, state);
            // before tabit's own: the user chose this key, and an update can
            // bring a new default that uses it too
            let quick = if on_list.is_none() { crate::shortcuts::command_for(&b.commands, kv, state) } else { None };
            if let Some(qc) = quick.filter(|_| b.active_vte().is_some()) {
                if !crate::chrome::QUICK_HELD.with(|h| h.borrow_mut().repeats(kv, std::time::Instant::now())) {
                    b.type_quick(qc);
                }
                return true;
            }
            b.keys.match_action(kv, state).or(on_list).map(str::to_string)
        };
        // a selected group header takes some keys for its group
        if let Some(done) = Self::header_key(app, act.as_deref(), kv, state) {
            return done;
        }
        if let Some(ref a) = act {
            // serial / command / tmux / group / pin / last-tab keys (chrome.rs)
            if let Some(done) = crate::chrome::dispatch_action(app, a) {
                return done;
            }
            match a.as_str() {
                "new_shell" => {
                    Self::run_prompt_new_shell(app);
                    return true;
                }
                "new_ai" => {
                    Self::run_prompt_new_ai(app);
                    return true;
                }
                "new_note" => {
                    Self::run_prompt_new_note(app);
                    return true;
                }
                "new_connect" | "new_serial" => {
                    Self::run_prompt_new_connect(app);
                    return true;
                }
                "close_session" => {
                    let fid = app.try_borrow().ok().and_then(|b| b.focused_tab_id());                    if let Some(id) = fid {
                        Self::close_tab_confirmed(app, &id);
                        return true;
                    }
                    return false;
                }
                "reopen_tab" => {
                    if let Ok(mut m) = app.try_borrow_mut() {
                        m.reopen_closed_tab();
                    }
                    return true;
                }
                "open_settings" => {
                    Self::settings_clicked(app);
                    return true;
                }
                "rename_session" => {
                    let fid = app.try_borrow().ok().and_then(|b| b.focused_tab_id());
                    if let Some(id) = fid {
                        Self::run_prompt_rename_tab(app, &id);
                        return true;
                    }
                    return false;
                }
                _ => {}
            }
        }
        let Ok(mut m) = app.try_borrow_mut() else {
            return false;
        };
        m.handle_non_dialog_key(act.as_deref(), kv, state)
    }

    /// F2 while the tab list has the keyboard (on a group's header): rename,
    /// as in a file manager. In a terminal it goes to the program there.
    fn list_key(&self, kv: u32, state: u32) -> Option<&'static str> {
        let focus = unsafe { gtk_window_get_focus(self.win) };
        let on_list = !focus.is_null() && (focus == self.listbox || unsafe { gtk_widget_is_ancestor(focus, self.listbox) } != 0);
        (on_list && crate::shortcuts::normalize_event_key(kv, state) == (GDK_KEY_F2, 0)).then_some("rename_session")
    }

    /// Open the tab closed last again, in its old place: an AI goes on with
    /// its conversation, anything else starts its command again.
    fn reopen_closed_tab(&mut self) {
        let Some((at, saved)) = self.chrome.closed.pop() else { return };
        if let Some(c) = &saved.color {
            self.collapsed_groups.remove(c);
        }
        let id = self.add_tab(saved, true);
        if let Some(t) = self.tabs.pop() {
            self.tabs.insert(at.min(self.tabs.len()), t);
        }
        self.rebuild_sidebar();
        self.show_new_tab(&id);
        self.save_state_soon();
    }

    /// Python `_handle_shortcut` / `_run_action` with a group header
    /// selected. None: the key is not the header's.
    fn header_key(app: &Rc<RefCell<TabitApp>>, act: Option<&str>, kv: u32, state: u32) -> Option<bool> {
        let (color, list_keys) = {
            let b = app.try_borrow().ok()?;
            let color = b.sidebar_selection().1?;
            let focus = unsafe { gtk_window_get_focus(b.win) };
            let list_keys = !focus.is_null() && (focus == b.listbox || unsafe { gtk_widget_is_ancestor(focus, b.listbox) } != 0);            (color, list_keys)
        };
        match header_action(act, kv, state, list_keys)? {
            HeaderAct::Fold => app.try_borrow_mut().ok()?.toggle_group_collapse(&color),
            HeaderAct::Rename => crate::groups_ui::rename_group(app, &color),
            HeaderAct::Move(d) => {
                let mut m = app.try_borrow_mut().ok()?;
                m.move_group_by(&color, d);
                m.select_header(&color);
            }
            HeaderAct::Nothing => {}
            HeaderAct::Pass => return Some(false),
        }
        Some(true)
    }

    pub(crate) fn handle_non_dialog_key(&mut self, act: Option<&str>, kv: u32, state: u32) -> bool {
        if let Some(act) = act {
            if glue::run_note_action(self, act) {
                return true;
            }
            match act {
                "copy" => {
                    // a note copies its selection (Python `copy-clipboard`)
                    if let Some(np) = glue::focused_note(self) {
                        np.copy_clipboard();
                        return true;
                    }
                    if let Some(vte) = self.active_vte() {
                        vte.copy_clipboard();
                        return true;
                    }
                }
                "paste" => {
                    if let Some(np) = glue::focused_note(self) {
                        np.paste_clipboard();
                        return true;
                    }
                    if let Some(vte) = self.active_vte() {
                        vte.paste_clipboard();
                        return true;
                    }
                }
                "term_find" => {
                    crate::chrome::open_find(self);
                    return true;
                }
                "note_find" => {
                    if let Some(id) = self.focused_tab_id() {
                        if let Some(t) = self.tabs.iter().find(|t| t.id == id) {
                            if let Some(TabContent::Note(ref np)) = t.content {
                                np.show_find();
                                return true;
                            }
                        }
                    }
                }
                "note_find_next" => {
                    if let Some(id) = self.focused_tab_id() {
                        if let Some(t) = self.tabs.iter().find(|t| t.id == id) {
                            if let Some(TabContent::Note(ref np)) = t.content {
                                np.find_next();
                                return true;
                            }
                        }
                    }
                    if self.term_find_open() {
                        self.term_find_step(true, false);
                        return true;
                    }
                }
                // a note's Shift+F3 ran in `glue::run_note_action` above
                "note_find_prev" if self.term_find_open() => {
                    self.term_find_step(false, false);
                    return true;
                }
                "save_note" => {
                    if let Some(id) = self.focused_tab_id() {
                        if let Some(t) = self.tabs.iter().find(|t| t.id == id) {
                            if let Some(TabContent::Note(ref np)) = t.content {
                                np.save();
                                return true;
                            }
                        }
                    }
                }
                "note_preview" => {
                    if let Some(id) = self.focused_tab_id() {
                        if let Some(t) = self.tabs.iter().find(|t| t.id == id) {
                            if let Some(TabContent::Note(ref np)) = t.content {
                                np.toggle_preview();
                                return true;
                            }
                        }
                    }
                }
                "prev_session" => {
                    self.step_tab(-1);
                    return true;
                }
                "next_session" => {
                    self.step_tab(1);
                    return true;
                }
                "move_tab_up" => {
                    if let Some(id) = self.focused_tab_id() {
                        self.move_tab(&id, -1);
                        return true;
                    }
                }
                "move_tab_down" => {
                    if let Some(id) = self.focused_tab_id() {
                        self.move_tab(&id, 1);
                        return true;
                    }
                }
                "toggle_group_collapse" => {
                    if let Some(id) = self.focused_tab_id() {
                        if let Some(c) = self.tabs.iter().find(|t| t.id == id).and_then(|t| t.saved.color.clone()) {
                            self.toggle_group_collapse(&c);
                            return true;
                        }
                    }
                }
                _ => {}
            }
        }

        let ctrl = (state & GDK_CONTROL_MASK) != 0;
        if !ctrl {
            return false;
        }
        if kv == 0x2b || kv == 0x3d {
            if let Some(vte) = self.active_vte() {
                let cur = vte.font_scale();
                vte.set_font_scale((cur + 0.1).min(2.5));
                return true;
            }
        }
        if kv == 0x2d {
            if let Some(vte) = self.active_vte() {
                let cur = vte.font_scale();
                vte.set_font_scale((cur - 0.1).max(0.5));
                return true;
            }
        }
        if kv == 0x30 {
            if let Some(vte) = self.active_vte() {
                vte.set_font_scale(1.0);
                return true;
            }
        }
        false
    }

    /// The find bar is open over the shown terminal (Python
    /// `term_search_box.get_visible()`): F3 steps through its hits.
    fn term_find_open(&self) -> bool {
        self.active_vte().is_some() && unsafe { tabit_vte::gtk::gtk_widget_get_visible(self.find_bar) } != 0
    }

    pub(crate) fn active_vte(&self) -> Option<&tabit_vte::VteTerminal> {
        let id = self.active_tab.as_deref()?;
        self.tabs.iter().find(|t| t.id == id)?.vte()
    }


    /// Python `_on_add_shell`: no dialog, a shell tab named "shell" opens at
    /// once (in the focused tab's folder when that setting is on).
    pub(crate) fn run_prompt_new_shell(app: &Rc<RefCell<TabitApp>>) {
        let cwd = app.borrow().new_tab_folder();
        let saved = SavedTab {
            label: "shell".into(),
            // Python `_on_add_shell`: no sub; the row shows the live folder
            sub: String::new(),
            icon: "utilities-terminal-symbolic".into(),
            argv: vec![default_shell()],
            cwd,
            color: None,
            asleep: false,
            preview: false,
            ai_sessions: None,
            tg: None,
            hunt: false,
            track_cwd: true,
            extra: Map::new(),
        };
        app.borrow_mut().create_and_focus_tab(saved);
    }

    /// The +AI dialog (Python `_on_add_ai`): CLI from ai_clis.json, account,
    /// folder, Resume session (an id or a pick of the folder's sessions),
    /// "Resume when tabit reopens", tmux, bypass, and the agents still
    /// running in tmux to attach.
    pub(crate) fn run_prompt_new_ai(app: &Rc<RefCell<TabitApp>>) {
        let (win, settings, used, focused_cwd) = {
            let b = app.borrow();
            (b.win, b.settings.clone(), b.ai_session_ids_held(), b.focused_cwd())
        };
        let held = crate::tmux_ui::held_now(app).unwrap_or_default();
        crate::ai_launch::warm_new_ids();
        let Some(picked) = crate::ai_dialog::run_new_ai_dialog(win, &settings, focused_cwd, used, held) else {
            return;
        };
        crate::hooks::ensure_all();
        match picked {
            crate::ai_dialog::NewAi::Attach(saved) => {
                app.borrow_mut().create_and_focus_tab(saved);
            }
            crate::ai_dialog::NewAi::Tab(saved, launch) => {
                let cli = crate::ai_launch::ai_cli_path_of(&saved.argv).map(|(c, _)| c).unwrap_or_default();
                if !cli.is_empty() && !on_path(&cli) {
                    show_message(
                        win,
                        tr("AI not found"),
                        &trf(format!(
                            "\"{cli}\" was not found on PATH, so this tab may stop at once.\n\
                             Install it, or start tabit from a shell where `{cli}` works."
                        )),
                    );
                }
                app.borrow_mut().create_ai_tab(saved, launch, true);
            }
        }
    }

    /// The session ids AI tabs hold, for the +AI pick list (Python
    /// `_ai_tab_session_ids`): their commands, and what their hooks and the
    /// agents left running in tmux name.
    fn ai_session_ids_held(&self) -> HashSet<String> {
        let mut ids = HashSet::new();
        let mut keys: Vec<String> = crate::ai_sessions::tmux_ai_sessions().into_iter().map(|r| r.0).collect();
        for t in self.tabs.iter().filter(|t| t.saved.is_ai()) {
            ids.extend(crate::session::uuids_in(&t.saved.argv.join(" ")));
            keys.push(t.hook_key());
        }
        ids.extend(crate::ai_sessions::hook_session_ids(&hooks_dir(), &keys));
        ids
    }

    /// Who uses the account whose program is `run` and whose name in the
    /// settings is `id`: the names of its AI tabs, and whether the notes do.
    fn account_users(&self, run: &str, id: &str) -> (Vec<String>, bool) {
        let tabs = self.tabs.iter().filter(|t| parse_ai_cmd(&t.saved.argv).is_some_and(|i| i.cli == run)).map(|t| t.saved.label.clone()).collect();
        let on = |job: &str, who: &str| {
            self.settings.get(job).and_then(|v| v.as_bool()) == Some(true) && self.settings.get(who).and_then(|v| v.as_str()) == Some(id)
        };
        (tabs, on("kb_ai", "kb_ai_account") || on("kb_tidy", "kb_tidy_account"))
    }

    /// `account_users` for the Settings window; None: not to be told now.
    /// GTK thread.
    pub(crate) fn account_users_now(run: &str, id: &str) -> Option<(Vec<String>, bool)> {
        GTK_APP.with(|cell| Some(cell.borrow().as_ref()?.try_borrow().ok()?.account_users(run, id)))
    }

    /// A tab that runs a program's own login, then a shell (Python
    /// Settings `acct_login`). GTK thread.
    pub(crate) fn open_login_tab(run: &str, name: &str) {
        let prog = crate::ai_launch::prog_of(run);
        let label = format!("{}{} login · {name}", prog[..1].to_uppercase(), &prog[1..]);
        let saved = SavedTab {
            label,
            sub: String::new(),
            icon: "system-run-symbolic".into(),
            argv: crate::accounts::login_tab_argv(run),
            cwd: "~".into(),
            color: None,
            asleep: false,
            preview: false,
            ai_sessions: None,
            tg: None,
            hunt: false,
            track_cwd: false,
            extra: Map::new(),
        };
        GTK_APP.with(|cell| {
            if let Some(ref rc) = *cell.borrow() {
                if let Ok(mut app) = rc.try_borrow_mut() {
                    app.create_and_focus_tab(saved);
                }
            }
        });
    }

    /// Python `_on_add_note`: a blank note, or a file chosen to open.
    pub(crate) fn run_prompt_new_note(_app: &Rc<RefCell<TabitApp>>) {
        glue::run_open_note_dialog();
    }

    pub(crate) fn create_and_focus_tab(&mut self, saved: SavedTab) -> String {
        self.create_tab_placed(saved, true)
    }

    /// Python `_place_tab_row`: a new tab goes right under the focused one,
    /// and (`join_group`, a tab opened here, not from the phone) into its
    /// group too, which opens if it was folded, and is shown. From the
    /// phone it is neither selected nor shown.
    fn create_tab_placed(&mut self, mut saved: SavedTab, join_group: bool) -> String {
        let anchor = self.active_tab.as_deref().and_then(|a| self.tabs.iter().position(|t| t.id == a));
        if join_group && saved.color.is_none() {
            if let Some(c) = anchor.and_then(|i| self.tabs[i].saved.color.clone()) {
                self.collapsed_groups.remove(&c);
                saved.color = Some(c);
            }
        }
        let id = self.add_tab(saved, true);
        move_last_after(&mut self.tabs, anchor);
        self.rebuild_sidebar();
        // opened from the phone or a chat: the desk keeps the tab it shows
        // (Python `_remote_placing`)
        if join_group {
            self.show_new_tab(&id);
        }
        self.save_state_soon();
        id
    }

    fn show_new_tab(&mut self, id: &str) {
        if let Some(row) = self.tabs.iter().find(|t| t.id == id).map(|t| t.row) {
            unsafe { gtk_list_box_select_row(self.listbox, row) };
        }
        self.chrome_tab_shown(id);
        self.mount_tab(id);
    }

    /// Python `_on_add_connect`: the "New Cloud Connect tab" form of
    /// ssh_tool (one grid, labels on the left), remembered between uses.
    /// Without ssh_tool there is nothing to open (Python hides the button).
    pub(crate) fn run_prompt_new_connect(app: &Rc<RefCell<TabitApp>>) {
        use crate::serial::{connect_launch, connect_remember, load_connect_last, save_connect_last, ConnectFields};
        use crate::ui_util::ffi as uf;
        mod cf {
            extern "C" {
                pub fn gtk_combo_box_set_active(cb: *mut libc::c_void, i: libc::c_int);
                pub fn gtk_combo_box_get_active(cb: *mut libc::c_void) -> libc::c_int;
                pub fn gtk_entry_set_visibility(e: *mut libc::c_void, on: libc::c_int);
            }
        }
        if !has_ssh_tool() {
            return;
        }
        let (win, cfg_dir) = {
            let b = app.borrow();
            (b.win, b.cfg_dir.clone())
        };
        let last_path = cfg_dir.join("connect_last.json");
        let last = load_connect_last(&last_path);
        let s = |k: &str| last.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        let b = |k: &str, d: bool| last.get(k).and_then(|v| v.as_bool()).unwrap_or(d);
        let dlg = unsafe { gtk_dialog_new() };
        unsafe {
            gtk_window_set_title(dlg, cstr(tr("New Cloud Connect tab")).as_ptr());
            gtk_window_set_transient_for(dlg, win);
            gtk_window_set_modal(dlg, 1);
            gtk_window_set_position(dlg, GTK_WIN_POS_CENTER_ON_PARENT);
        }
        let grid = unsafe { uf::gtk_grid_new() };
        unsafe {
            uf::gtk_grid_set_row_spacing(grid, 8);
            uf::gtk_grid_set_column_spacing(grid, 10);
        }
        crate::ui_util::set_margin(grid, 12);
        let entry = |text: &str, hint: &str, secret: bool| -> *mut c_void {
            let e = unsafe { gtk_entry_new() };
            unsafe {
                gtk_entry_set_text(e, cstr(text).as_ptr());
                gtk_entry_set_placeholder_text(e, cstr(hint).as_ptr());
                uf::gtk_entry_set_width_chars(e, 24);
                gtk_widget_set_hexpand(e, 1);
                gtk_entry_set_activates_default(e, 1);
                if secret {
                    cf::gtk_entry_set_visibility(e, 0);
                }
            }
            e
        };
        let choice = |items: &[String], cur: &str| -> *mut c_void {
            let cb = unsafe { gtk_combo_box_text_new() };
            for it in items {
                unsafe { gtk_combo_box_text_append(cb, cstr(it).as_ptr(), cstr(it).as_ptr()) };
            }
            let i = items.iter().position(|x| x == cur).unwrap_or(0);
            unsafe {
                cf::gtk_combo_box_set_active(cb, i as libc::c_int);
                gtk_widget_set_hexpand(cb, 1);
            }
            cb
        };
        let envs = ssh_tool_envs();
        let types = crate::serial::ssh_tool_device_types();
        let env_cur = if s("env").is_empty() { "prod".to_string() } else { s("env") };
        let dt_cur = if s("device_type").is_empty() { "auto".to_string() } else { s("device_type") };
        let sn_e = entry(&s("sn"), tr("e.g. 2340X421DCGQ"), false);
        let env_cb = choice(&envs, &env_cur);
        let email_e = entry(&s("email"), &trf("Email (e.g. user@senao.com)"), false);
        let pwd_e = entry(&s("password"), tr("Password"), true);
        let ticket_e = entry(&s("ticket"), tr("Passcode (optional)"), false);
        let org_e = entry(&s("org"), tr("Org name or ID (optional)"), false);
        let net_e = entry(&s("network"), tr("Network name or ID (optional)"), false);
        let dt_cb = choice(&types, &dt_cur);
        let gw_e = entry(&s("gateway_pass"), tr("Gateway root password (optional)"), true);
        let magic_e = entry(&s("magic_words"), tr("e.g. word1,word2 (comma-separated)"), false);
        let agent_e = entry("", tr("EHR agent SN/MAC/IP or auto (optional)"), false);
        unsafe {
            tabit_vte::gtk::gtk_widget_set_tooltip_text(
                agent_e,
                cstr(tr("EHR mesh only: Serial Number is the controller; after connecting, hop into this agent (--agent)")).as_ptr(),
            )
        };
        let nocache = unsafe { tabit_vte::gtk::gtk_check_button_new_with_label(cstr(tr("Bypass device cache (--no-cache)")).as_ptr()) };
        let use_tmux = unsafe { tabit_vte::gtk::gtk_check_button_new_with_label(cstr(tr("Run inside tmux session (AI collaboration)")).as_ptr()) };
        let reconnect = unsafe { tabit_vte::gtk::gtk_check_button_new_with_label(cstr(tr("Force reconnect (kills existing tmux session)")).as_ptr()) };
        unsafe {
            tabit_vte::gtk::gtk_toggle_button_set_active(nocache, i32::from(b("no_cache", false)));
            tabit_vte::gtk::gtk_widget_set_tooltip_text(nocache, cstr(tr("Bypass local device_cache.json and do a full cloud org scan")).as_ptr());
            tabit_vte::gtk::gtk_toggle_button_set_active(use_tmux, i32::from(b("use_tmux", true)));
            tabit_vte::gtk::gtk_toggle_button_set_active(reconnect, i32::from(b("reconnect", false)));
        }
        let rows: [(&str, *mut c_void); 11] = [
            (tr("Serial Number"), sn_e),
            (tr("Environment"), env_cb),
            (tr("Email"), email_e),
            (tr("Password"), pwd_e),
            (tr("Passcode"), ticket_e),
            (tr("Organization"), org_e),
            (tr("Network"), net_e),
            (tr("Device Type"), dt_cb),
            (tr("Gateway Pass"), gw_e),
            ("Magic Words", magic_e),
            ("EHR Agent", agent_e),
        ];
        for (i, (name, w)) in rows.iter().enumerate() {
            unsafe {
                uf::gtk_grid_attach(grid, crate::ui_util::label_left(name), 0, i as libc::c_int, 1, 1);
                uf::gtk_grid_attach(grid, *w, 1, i as libc::c_int, 1, 1);
            }
        }
        // buttons right under the fields, Connect in the accent colour
        let btns = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6) };
        let cancel_b = unsafe { gtk_button_new_with_label(cstr(tr("Cancel")).as_ptr()) };
        let connect_b = unsafe { gtk_button_new_with_label(cstr(tr("Connect")).as_ptr()) };
        add_class(connect_b, "suggested-action");
        unsafe {
            uf::gtk_grid_attach(grid, nocache, 1, 11, 1, 1);
            uf::gtk_grid_attach(grid, use_tmux, 1, 12, 1, 1);
            uf::gtk_grid_attach(grid, reconnect, 1, 13, 1, 1);
            tabit_vte::gtk::gtk_widget_set_halign(btns, 2); // GTK_ALIGN_END
            uf::gtk_widget_set_margin_top(btns, 6);
            gtk_box_pack_start(btns, cancel_b, 0, 0, 0);
            gtk_box_pack_start(btns, connect_b, 0, 0, 0);
            uf::gtk_grid_attach(grid, btns, 0, 14, 2, 1);
            gtk_container_add(gtk_dialog_get_content_area(dlg), grid);
        }
        connect_void(cancel_b, "clicked", move || unsafe { tabit_vte::gtk::gtk_dialog_response(dlg, GTK_RESPONSE_CANCEL) });
        connect_void(connect_b, "clicked", move || unsafe { tabit_vte::gtk::gtk_dialog_response(dlg, GTK_RESPONSE_OK) });
        crate::ui_util::make_default(dlg, connect_b);
        crate::ui_util::enter_is_ok(dlg);
        unsafe { gtk_widget_show_all(dlg) };
        let text = |e: *mut c_void| unsafe { ptr_to_string(gtk_entry_get_text(e)) }.trim().to_string();
        let on = |c: *mut c_void| unsafe { tabit_vte::gtk::gtk_toggle_button_get_active(c) != 0 };
        let pick = |cb: *mut c_void, items: &[String], d: &str| {
            let i = unsafe { cf::gtk_combo_box_get_active(cb) };
            usize::try_from(i).ok().and_then(|i| items.get(i).cloned()).unwrap_or_else(|| d.to_string())
        };
        let fields = loop {
            if unsafe { gtk_dialog_run(dlg) } != GTK_RESPONSE_OK {
                break None;
            }
            let sn = text(sn_e);
            if sn.is_empty() {
                crate::ui_util::message(dlg, tr("Please enter a serial number"), tr("Device SN is required to open a Connect session."));
                continue;
            }
            if !crate::serial::ssh_tool_has_pexpect() {
                crate::ui_util::message(dlg, tr("Connect needs pexpect"), &trf(format!("Install it with:  {}", crate::serial::PEXPECT_HOW)));
                continue;
            }
            break Some(ConnectFields {
                sn,
                env: pick(env_cb, &envs, "prod"),
                email: text(email_e),
                password: text(pwd_e),
                ticket: text(ticket_e),
                org: text(org_e),
                network: text(net_e),
                device_type: pick(dt_cb, &types, "auto"),
                no_cache: on(nocache),
                use_tmux: on(use_tmux),
                reconnect: on(reconnect),
                gateway_pass: text(gw_e),
                magic_words: text(magic_e),
                agent: text(agent_e),
            });
        };
        unsafe { gtk_widget_destroy(dlg) };
        let Some(f) = fields else { return };
        // Python `_start_connect`: remember the form, then open the tab
        save_connect_last(&last_path, &connect_remember(&f));
        let spec = connect_launch(&f, &ssh_tool_dir().join("connect.py").to_string_lossy());
        if f.use_tmux {
            crate::serial::tmux_apply_user_conf();
            if let Some(session) = spec.session.as_deref().filter(|_| f.reconnect) {
                crate::session::tmux_kill_session(session);
            }
        }
        let saved = SavedTab {
            label: spec.label,
            sub: spec.sub,
            icon: spec.icon,
            argv: spec.argv,
            cwd: ssh_tool_dir().to_string_lossy().into(),
            color: None,
            asleep: false,
            preview: false,
            ai_sessions: None,
            tg: None,
            hunt: false,
            track_cwd: false,
            extra: Map::new(),
        };
        app.borrow_mut().create_and_focus_tab(saved);
    }

    /// Close a tab from the GUI. A note with unsaved changes asks first:
    /// Save / Discard / Cancel (Python `_confirm_close_row`). So do an AI in
    /// the middle of its work, and the last tab (tabit quits with it).
    fn close_tab_confirmed(app: &Rc<RefCell<TabitApp>>, id: &str) {
        let (win, note, ask) = {
            let Ok(b) = app.try_borrow() else {
                return;
            };
            let note = b.tabs.iter().find(|t| t.id == id).and_then(|t| match &t.content {
                Some(TabContent::Note(np)) => Some((Rc::clone(np), t.saved.label.clone())),
                _ => None,
            });
            let ask = b.tabs.iter().find(|t| t.id == id).and_then(|t| {
                close_question(&t.saved.label, t.saved.is_ai() && !t.exited, &t.last_status, b.tabs.len() == 1, b.server.is_some())
            });
            (b.win, note, ask)
        };
        if let Some((text, ok)) = ask {
            if !crate::ui_util::confirm(win, tr("Close tab"), &text, ok) {
                return;
            }
        }
        if let Some((np, name)) = note {
            if np.is_modified() && !confirm_note_close(win, &np, &name) {
                return;
            }
        }
        if let Ok(mut m) = app.try_borrow_mut() {
            m.close_tab(id, true);
        }
    }

    /// Before quitting: ask about every note with unsaved changes. False
    /// when the user cancels (tabit stays open).
    fn confirm_all_notes(app: &Rc<RefCell<TabitApp>>) -> bool {
        let (win, notes) = {
            let Ok(b) = app.try_borrow() else {
                return true;
            };
            let notes: Vec<(Rc<NotePane>, String)> = b
                .tabs
                .iter()
                .filter_map(|t| match &t.content {
                    Some(TabContent::Note(np)) if np.is_modified() => Some((Rc::clone(np), t.saved.label.clone())),
                    _ => None,
                })
                .collect();
            (b.win, notes)
        };
        notes.iter().all(|(np, name)| confirm_note_close(win, np, name))
    }

    /// Rename a tab (Python `_rename_session`): a popover to the right of
    /// its row with the name, the group colour swatches and, for an AI tab,
    /// "Resume when tabit reopens", tmux and its account (a switch goes on
    /// with the same conversation under another login, now).
    pub(crate) fn run_prompt_rename_tab(app: &Rc<RefCell<TabitApp>>, id: &str) {
        use crate::ai_launch::{ai_cli_path_of, ai_tmux_unwrap, prog_of};
        let (row, title, argv, hunt, color, used, names, ai) = {
            let b = app.borrow();
            let Some(idx) = b.tabs.iter().position(|t| t.id == id) else {
                return;
            };
            let t = &b.tabs[idx];
            let mut title = t.saved.label.clone();
            if t.saved.is_note() {
                title = title.trim_end_matches(" *").to_string();
            }
            let used = crate::groups_ui::used_colors(&b.tabs.iter().map(|t| (t.id.clone(), t.saved.color.clone())).collect::<Vec<_>>());
            let ai = t.saved.is_ai().then(|| {
                let cli = ai_cli_path_of(&t.saved.argv).map(|(c, _)| c).or_else(|| parse_ai_cmd(&t.saved.argv).map(|i| i.cli)).unwrap_or_default();
                let prog = prog_of(&cli).to_string();
                let accounts = if matches!(prog.as_str(), "claude" | "codex") {
                    ai_accounts_root(&prog).map(|r| ai_accounts_in(&r, &prog)).unwrap_or_default()
                } else {
                    Vec::new()
                };
                crate::ai_dialog::AiBoxes {
                    has_resume: crate::ai_dialog::rename_has_resume(&t.saved.argv, t.saved.hunt),
                    in_tmux: ai_tmux_unwrap(&t.saved.argv).1.is_some(),
                    prog,
                    accounts,
                    cur_account: b.tab_account(idx),
                }
            });
            (t.row, title, t.saved.argv.clone(), t.saved.hunt, t.saved.color.clone(), used, b.group_names.clone(), ai)
        };
        let cur_acct = ai.as_ref().map(|a| a.cur_account.clone()).unwrap_or_default();
        let (app_c, id_c) = (Rc::clone(app), id.to_string());
        let pop = crate::ai_dialog::show_rename_popover(row, &title, ai, color.as_deref(), &used, &names, move |r| {
            let Ok(mut m) = app_c.try_borrow_mut() else { return };
            let win = m.win;
            let Some(idx) = m.tabs.iter().position(|t| t.id == id_c) else {
                return;
            };
            if m.tabs[idx].saved.color != r.color {
                if let Some(c) = &r.color {
                    m.collapsed_groups.remove(c);
                }
                m.set_tab_group_color(&id_c, r.color.clone(), None);
            }
            // a new group may have moved the tab in the list
            let Some(idx) = m.tabs.iter().position(|t| t.id == id_c) else {
                return;
            };
            let mut why = None;
            if let Some((want_resume, want_tmux, account)) = r.ai {
                // only touch the command when a box moved: rebuilding from
                // the CLI list would throw away a session id chosen in +AI
                let entries = crate::ai_launch::load_ai_clis();
                if let Some((new, icon, hunt)) =
                    crate::ai_dialog::rename_new_argv(&argv, hunt, want_resume, want_tmux, &entries, &crate::ai_launch::AiTokens::real())
                {
                    let t = &mut m.tabs[idx];
                    // Python: the sub is the AI's folder again (no [tmux])
                    let (cli, path) = ai_cli_path_of(&ai_tmux_unwrap(&new).0).unwrap_or_default();
                    if !path.is_empty() {
                        t.saved.sub = crate::ai_dialog::ai_sub(&path, &cli);
                        crate::chrome::set_row_sub(t.sub_lbl, &crate::chrome::shown_sub(&t.saved));
                    }
                    t.saved.argv = new;
                    t.saved.icon = icon.into();
                    t.saved.hunt = hunt;
                }
                why = account.filter(|w| *w != cur_acct).and_then(|want| m.ai_switch_account(idx, &want, None, None).err());
            }
            if !r.name.is_empty() {
                m.set_tab_name(idx, r.name);
            }
            m.save_state_soon();
            drop(m);
            if let Some(why) = why {
                crate::ui_util::message(win, tr("Account not switched"), &trf(&why));
            }
        });
        // Python `on_closed`: the keyboard goes back to the tab's terminal
        // or note while its row is still selected. The popover is destroyed
        // once it closes; from idle, as it may close before the name is
        // applied.
        let id_f = id.to_string();
        connect_void(pop, "destroy", move || {
            let id_f = id_f.clone();
            idle_add(move || {
                let Some(app) = crate::chrome::app_rc() else { return };
                let Ok(m) = app.try_borrow() else { return };
                if m.sidebar_selection().0.as_deref() == Some(id_f.as_str()) {
                    if let Some(t) = m.tabs.iter().find(|t| t.id == id_f) {
                        m.focus_widget_of(t);
                    }
                }
            });
        });
    }

    /// Python `_set_tab_name`: the tab's title; a note with unsaved
    /// changes keeps its " *", and the window title follows.
    fn set_tab_name(&mut self, idx: usize, name: String) {
        let t = &mut self.tabs[idx];
        let dirty = matches!(&t.content, Some(TabContent::Note(np)) if np.is_modified());
        let shown = shown_tab_name(&name, dirty);
        t.saved.label = name;
        unsafe { gtk_label_set_text(t.title_lbl, cstr(&shown).as_ptr()) };
        if t.saved.note_path().is_none() {
            crate::groups_ui::set_row_tip(t.row, &crate::groups_ui::row_tip(&t.saved));
        }
        self.sync_window_title();
    }

    pub fn save_state_soon(&mut self) {
        self.log_paths_now();
        if !self.sessions_unreadable {
            let live = self.live_saved_tabs();
            let tabs = tabs_to_save(live.iter().map(|(s, exited)| (s, *exited)));
            write_saved_tabs(&self.cfg_dir.join("sessions.json"), &tabs);
        }
        // the split_* keys stay as they are in settings.json (Python v2
        // reads them; this app has no split view)
        let mut patch = Map::new();
        let collapsed: Vec<Value> = self.collapsed_groups.iter().map(|s| json!(s)).collect();
        patch.insert("collapsed_groups".into(), Value::Array(collapsed));
        let _ = save_settings(&self.cfg_dir.join("settings.json"), &patch);
    }

    /// The titles of note tabs with unsaved changes.
    pub fn unsaved_notes(&self) -> Vec<String> {
        self.tabs
            .iter()
            .filter_map(|t| match &t.content {
                Some(TabContent::Note(np)) if np.is_modified() => Some(t.saved.label.clone()),
                _ => None,
            })
            .collect()
    }

    /// Each tab as Python `_save_sessions` writes it: a note's Preview
    /// state, and the folder its process is in now (any terminal tab, not
    /// only a shell), but a folder it could not start in (`cwd_wanted`)
    /// kept while it sits in home. Paired with whether it exited.
    fn live_saved_tabs(&mut self) -> Vec<(SavedTab, bool)> {
        let home = expand_tilde("~");
        let mut out = Vec::with_capacity(self.tabs.len());
        for t in &mut self.tabs {
            let (preview, live) = match &t.content {
                Some(TabContent::Note(np)) => (Some(np.preview_on.get()), None),
                Some(TabContent::Terminal(p)) if !t.exited => (None, crate::chrome::live_cwd(p.child_pid.get())),
                _ => (None, None),
            };
            let wanted = self.chrome.cwd_wanted.get(&t.id).map(String::as_str);
            let (s, still) = saved_with_live(&t.saved, preview, live.as_deref(), wanted, &home);
            if !still {
                self.chrome.cwd_wanted.remove(&t.id);
            }
            t.saved.preview = s.preview;
            // a tab that died young is saved as if it ran, to try again
            out.push((s, t.exited && !t.died_young));
        }
        out
    }

    pub fn on_quit(&mut self) {
        self.log_quit();
        self.save_state_soon();
        crate::chrome::save_sidebar_width(self);
        if let Some(mut mp) = self.mirror_poller.take() {
            mp.stop();
        }
        if let Some(srv) = self.server.take() {
            srv.stop();
        }
        (self.kb_server, self.kb_curator, self.kb_tidy) = (None, None, None);
        // Keep the Tailscale mapping for the next start, like Python: a
        // newer Tailscale refuses to set it up again for a non-root user.
    }

    /// Start the tab's program again: in its own terminal when the last
    /// one has ended (the scrollback stays, as Python), else in a new one.
    fn respawn_tab_terminal(&mut self, id: &str) {
        let Some(idx) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        let saved = self.tabs[idx].saved.clone();
        let mut new_w = None;
        match &self.tabs[idx].content {
            Some(TabContent::Terminal(tp)) if !self.tabs[idx].child_alive => self.spawn_child(id, tp, &saved),
            _ => {
                let tp = self.build_and_spawn_terminal(id, &saved);
                new_w = Some(tp.container);
                self.tabs[idx].content = Some(TabContent::Terminal(tp));
            }
        }
        self.tabs[idx].child_alive = true;
        self.tabs[idx].saved.asleep = false;
        self.tabs[idx].exited = false;
        self.tabs[idx].died_young = false;
        remove_class(self.tabs[idx].row, "dead");
        self.tabs[idx].started = true;
        self.tabs[idx].last_status = "idle".to_string();
        self.tabs[idx].needs_ack = false;
        set_status_glyph(self.tabs[idx].status_lbl, "");
        crate::chrome::set_row_sub(self.tabs[idx].sub_lbl, &crate::chrome::shown_sub(&self.tabs[idx].saved));

        let mounted_frame = (self.active_tab.as_deref() == Some(id)).then_some(self.content_frame);
        if let (Some(frame), Some(w)) = (mounted_frame, new_w) {
            container_clear(frame);
            unsafe {
                gtk_container_add(frame, w);
                gtk_widget_show_all(frame);
            }
        }
    }

    /// Python `_remote_new`: check the request, then open the tab.
    /// `from_chat`: a chat's "bypass" is honoured.
    fn new_tab_from_api(&mut self, body: &Value, from_chat: bool) -> (u16, Value) {
        let used: HashSet<String> = self.tabs.iter().filter_map(|t| t.saved.color.clone()).collect();
        let known: HashSet<String> = all_group_colors().iter().map(|(c, _)| c.clone()).collect();
        let opts = match check_new_body(body, &used, &|c| known.contains(c)) {
            Ok(o) => o,
            Err(e) => return e,
        };
        // "command" is still taken, so a page cached before it went works
        let kind = match body.get("kind").and_then(|v| v.as_str()) {
            Some(k @ ("shell" | "command" | "ai" | "serial" | "connect")) => k,
            _ => return (400, json!({ "error": "kind must be shell, ai, serial or connect" })),
        };
        if matches!(kind, "shell" | "command" | "ai") {
            let raw = body.get("cwd").and_then(|v| v.as_str()).unwrap_or("").trim();
            let cwd = expand_tilde(if raw.is_empty() { "~" } else { raw });
            if !std::path::Path::new(&cwd).is_dir() {
                return (400, json!({ "error": format!("no such folder: {cwd}") }));
            }
        }
        if kind == "command" {
            let cmd = body.get("command").and_then(|v| v.as_str()).unwrap_or("").trim();
            if cmd.is_empty() || cmd.chars().count() > 2000 {
                return (400, json!({ "error": "give a command (up to 2000 characters)" }));
            }
        }
        if kind == "serial" {
            if let Err(why) = self.serial_spec_from_api(body) {
                return (400, json!({ "error": why }));
            }
        }
        let mut connect = None;
        if kind == "connect" {
            match self.connect_from_api(body) {
                Ok(spec) => connect = Some(spec),
                Err(why) => return (400, json!({ "error": why })),
            }
        }
        let mut account_cli = None;
        if kind == "ai" {
            let cli = body.get("cli").and_then(|v| v.as_str()).unwrap_or("");
            if !crate::ai_launch::load_ai_clis().iter().any(|e| e.cli == cli) {
                return (400, json!({ "error": "pick an AI from tabit's list" }));
            }
            if !opts.account.is_empty() {
                let root = ai_accounts_root(cli).unwrap_or_default();
                match ai_account_cli(&root, cli, &opts.account) {
                    Ok(path) => account_cli = Some(path),
                    Err(why) => return (400, json!({ "error": why })),
                }
            }
            if !opts.resume.is_empty() && self.session_in_use(&opts.resume) {
                return (409, json!({ "error": "that conversation is open in another tab" }));
            }
            // Python `_ai_session_open_elsewhere`: two Claudes writing one
            // session fork its history (`claude agents`, asked on the
            // server's thread; one in the background may be attached)
            if !opts.resume.is_empty() && crate::bridge_impl::claude_running(body, "open").contains(&opts.resume) {
                return (409, json!({ "error": "that conversation is open in another Claude" }));
            }
        }
        let bypass = from_chat && body.get("bypass").and_then(|v| v.as_bool()) == Some(true);
        let mut saved = self.build_saved_tab_from_api(body, &opts, account_cli.as_deref(), bypass, connect);
        let launch = saved.extra.remove("launch_argv").and_then(|v| serde_json::from_value::<Vec<String>>(v).ok());
        let id = match launch {
            // opened from the phone: the page picks the group (Python)
            Some(launch) => self.create_ai_tab(saved, launch, false),
            None => self.create_tab_placed(saved, false),
        };
        (200, json!({ "ok": true, "id": id }))
    }

    /// Python `_remote_new` "connect" + `_start_connect`: check the phone's
    /// Connect form, remember it (secrets too, in a 0600 file), and get the
    /// tab's command. Err is the phone's error text. Never logs a field.
    fn connect_from_api(&self, body: &Value) -> Result<crate::serial::ConnectSpec, String> {
        use crate::serial::{connect_launch, connect_phone_error, connect_phone_values, connect_remember};
        if !has_ssh_tool() {
            return Err("connect is not on this machine".into());
        }
        let last_path = self.cfg_dir.join("connect_last.json");
        let last = crate::serial::load_connect_last(&last_path);
        let fields = connect_phone_values(body, &last, &crate::serial::ssh_tool_device_types())
            .map_err(|k| connect_phone_error(k).to_string())?;
        if !crate::serial::ssh_tool_has_pexpect() {
            return Err(format!("connect needs pexpect: {}", crate::serial::PEXPECT_HOW));
        }
        crate::serial::save_connect_last(&last_path, &connect_remember(&fields));
        let spec = connect_launch(&fields, &ssh_tool_dir().join("connect.py").to_string_lossy());
        if fields.use_tmux {
            crate::serial::tmux_apply_user_conf();
            if let Some(session) = spec.session.as_deref().filter(|_| fields.reconnect) {
                // one-off: drop the stale session now; not stored in argv
                crate::session::tmux_kill_session(session);
            }
        }
        Ok(spec)
    }

    /// Whether some AI tab holds conversation `sid` (in its command, or as
    /// the transcript its hooks name).
    fn session_in_use(&self, sid: &str) -> bool {
        self.tabs.iter().filter(|t| t.saved.is_ai()).any(|t| {
            t.saved.argv.iter().any(|a| a.contains(sid))
                || resolve_tab_transcript(&hooks_dir(), &t.hook_key(), t.cli_hint(), &t.saved.argv)
                    .is_some_and(|p| p.contains(sid))
        })
    }

    /// The login an AI tab runs ("" = Default).
    fn tab_account(&self, idx: usize) -> String {
        parse_ai_cmd(&self.tabs[idx].saved.argv)
            .and_then(|i| ai_account_of_in(&ai_accounts_root(cli_prog(&i.cli))?, &i.cli))
            .unwrap_or_default()
    }

    /// Python `_ai_switch_account`: go on with this Claude, Codex or
    /// Antigravity tab's conversation under account `name` ("" = Default),
    /// `model` and thinking `effort` (None keeps what it has, "" is the
    /// program's default), restarting its AI in place. Err says why not.
    fn ai_switch_account(&mut self, idx: usize, name: &str, model: Option<&str>, effort: Option<&str>) -> Result<(), String> {
        let t = &self.tabs[idx];
        let info = parse_ai_cmd(&t.saved.argv).filter(|_| t.saved.is_ai());
        let prog = info.as_ref().map(|i| cli_prog(&i.cli).to_string()).unwrap_or_default();
        let Some(info) = info.filter(|_| matches!(prog.as_str(), "claude" | "codex" | "agy")) else {
            return Err("only a Claude or Codex tab has an account".into());
        };
        if prog == "agy" && !name.is_empty() {
            return Err("an Antigravity tab's login is set in the tab".into());
        }
        let who = match prog.as_str() {
            "agy" => "Antigravity",
            "codex" => "Codex",
            _ => "Claude",
        };
        if t.exited {
            return Err("that tab has exited".into());
        }
        if t.saved.asleep {
            return Err("that tab is asleep: open it first".into());
        }
        let root = ai_accounts_root(&prog);
        let old = root.as_deref().and_then(|r| ai_account_of_in(r, &info.cli)).unwrap_or_default();
        let new_model = model.unwrap_or(&info.model).to_string();
        let new_effort = effort.unwrap_or(&info.effort).to_string();
        if name == old && new_model == info.model && new_effort == info.effort {
            return Err(if model.is_none() && effort.is_none() {
                format!("it is on {} already", if old.is_empty() { "Default" } else { &old })
            } else if model.is_none() {
                format!("it thinks at {} already", if info.effort.is_empty() { "the default effort" } else { &info.effort })
            } else {
                format!("it uses {} already", if info.model.is_empty() { "the default model" } else { &info.model })
            });
        }
        let new_cli = if name.is_empty() {
            prog.clone()
        } else {
            match root.as_deref() {
                Some(r) => ai_account_cli(r, &prog, name)?,
                None => return Err(format!("no {who} account “{name}”")),
            }
        };
        if t.respawn.is_some() {
            return Err("it is switching already: wait a moment".into());
        }
        match t.last_status.as_str() {
            "working" => return Err(format!("{who} is working: switch when it stops")),
            "blocked" => return Err(format!("{who} is asking something: answer it first")),
            "background" => return Err("background work still runs: switch when it is done".into()),
            _ => {}
        }
        let path = self.ai_tab_path(idx);
        let Some(sid) = self.ai_current_sid(idx) else {
            return Err("no conversation yet: send one message first".into());
        };
        let t = &self.tabs[idx];
        let sess = t.saved.tmux_session();
        // A tab that never spoke has no transcript: --resume would fail. It
        // starts that same session afresh instead, and resumes it later.
        let projects = tabit_server::usage::fetch::claude_default_dir().join("projects");
        let spoke = matches!(prog.as_str(), "codex" | "agy") || claude_session_saved(&projects, &path, &sid);
        let opts = crate::ai_launch::AiOpts { bypass: info.bypass, model: new_model, effort: new_effort };
        let (launch, stored, _icon) =
            crate::ai_launch::ai_launch_pair_here(&account_switch_req(new_cli.clone(), path.clone(), opts, sess.is_some(), spoke, sid, name));
        // a title tabit gave ("claude · work") follows the login
        let title_of = |acct: &str| if acct.is_empty() { prog.clone() } else { format!("{prog} · {acct}") };
        let retitle = t.saved.label == title_of(&old);
        let in_tmux = sess.is_some();
        if let Some(s) = sess {
            tmux_kill_session(&s); // the old AI stops
        }
        let t = &mut self.tabs[idx];
        t.saved.hunt = false;
        t.saved.argv = stored.clone();
        if prog == "claude" {
            clear_hook_files(&hooks_dir(), &t.hook_key());
        }
        if retitle {
            t.saved.label = title_of(name);
            unsafe { gtk_label_set_text(t.title_lbl, cstr(&t.saved.label).as_ptr()) };
            crate::groups_ui::set_row_tip(t.row, &crate::groups_ui::row_tip(&t.saved));
        }
        // Python `_ai_respawn`: the folder with the new login first
        t.saved.sub = crate::ai_dialog::ai_sub(&path, &new_cli);
        crate::chrome::set_row_sub(t.sub_lbl, &t.saved.sub);
        t.ai_tracker = AiTracker::default();
        t.woke_at = Some(PressureGuard::now());
        self.respawn_after_exit(idx, launch, stored, "switching account".into(), !in_tmux);
        self.tabs[idx].last_status = "unknown".to_string();
        set_status_glyph(self.tabs[idx].status_lbl, "unknown");
        self.save_state_soon();
        Ok(())
    }

    /// Python `_respawn` + `_ai_respawn`: once AI tab `idx`'s old program
    /// has ended, start `launch` in the same terminal under a `[tabit]
    /// note`, so its scrollback stays (now when none runs). `stop`: send
    /// the old one SIGHUP (one in tmux ends with its session, killed by
    /// the caller).
    fn respawn_after_exit(&mut self, idx: usize, launch: Vec<String>, stored: Vec<String>, note: String, stop: bool) {
        if self.tabs[idx].child_alive && (!stop || stop_child(&self.tabs[idx])) {
            self.tabs[idx].respawn = Some((launch, stored, note));
            return;
        }
        self.tabs[idx].feed_note(&note, true);
        self.respawn_ai_with(idx, launch, stored);
    }

    /// Start AI tab `idx` from `launch` now and keep `stored` as its saved
    /// command (Python `_respawn`): a new Claude runs `--session-id X` but
    /// saves `--resume X`, so a restart goes on with its own conversation.
    fn respawn_ai_with(&mut self, idx: usize, launch: Vec<String>, stored: Vec<String>) {
        let id = self.tabs[idx].id.clone();
        self.tabs[idx].saved.argv = launch;
        self.respawn_tab_terminal(&id);
        self.tabs[idx].saved.argv = stored;
    }

    /// Open a new AI tab that runs `launch` now; `saved.argv` is what it
    /// keeps for the next time tabit opens it (Python `launch_argv`).
    pub(crate) fn create_ai_tab(&mut self, mut saved: SavedTab, launch: Vec<String>, join_group: bool) -> String {
        let stored = std::mem::replace(&mut saved.argv, launch);
        let id = self.create_tab_placed(saved, join_group);
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
            t.saved.argv = stored;
        }
        self.save_state_soon();
        id
    }

    /// The folder an AI tab works in: its command's `cd`, else its cwd.
    fn ai_tab_path(&self, idx: usize) -> String {
        let t = &self.tabs[idx];
        crate::ai_launch::ai_cli_path_of(&t.saved.argv).map(|(_, p)| p).unwrap_or_else(|| expand_tilde(&t.saved.cwd))
    }

    /// The conversation AI tab `idx` is in now, or None before its first
    /// message (Python `_ai_current_sid`): its transcript (hooks, Codex
    /// rollout, agy log), a Codex notify, else for claude and grok the id
    /// its command holds.
    fn ai_current_sid(&self, idx: usize) -> Option<String> {
        let t = &self.tabs[idx];
        let (cli, key) = (t.cli_hint(), t.hook_key());
        resolve_tab_transcript(&hooks_dir(), &key, cli, &t.saved.argv)
            .and_then(|p| crate::session::uuids_in(&p).pop())
            .or_else(|| crate::ai_sessions::tab_session_hint(&hooks_dir(), &key, cli))
            .or_else(|| matches!(cli, "claude" | "grok").then(|| crate::session::uuids_in(&t.saved.argv.join(" ")).pop()).flatten())
    }

    /// Python `_ai_session_saved`: only a conversation that got a message
    /// can be resumed. Codex's and agy's id is only known with a file.
    fn ai_session_saved(prog: &str, cwd: &str, sid: &str) -> bool {
        match prog {
            "claude" => claude_session_saved(&tabit_server::usage::fetch::claude_default_dir().join("projects"), cwd, sid),
            "grok" => {
                let root = PathBuf::from(expand_tilde("~/.grok/sessions"));
                let real = fs::canonicalize(cwd).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| cwd.to_string());
                [cwd.to_string(), real].iter().any(|p| root.join(crate::ai_sessions::url_quote(p, "")).join(sid).join("updates.jsonl").is_file())
            }
            _ => true,
        }
    }

    /// Python `_ai_switch_cli`: run another AI in this tab, in the same
    /// folder. The new one goes on with its own earlier conversation of
    /// this tab (kept per AI in `ai_sessions`), or starts a new one.
    /// `running`: the sessions `claude agents` lists now. Ok(resumed), or
    /// Err(why not).
    fn ai_switch_cli(&mut self, idx: usize, tool: &str, running: &HashSet<String>) -> Result<bool, String> {
        use crate::ai_launch::{ai_launch_pair_here, ai_takes_new_id, is_claude, load_ai_clis, prog_of, uuid4, AiOpts, LaunchReq};
        let t = &self.tabs[idx];
        if !t.saved.is_ai() || parse_ai_cmd(&t.saved.argv).is_none() {
            return Err("that is not an AI tab".into());
        }
        let old = t.cli_hint().to_string();
        let entry = load_ai_clis().into_iter().find(|e| prog_of(&e.cli) == tool);
        let Some(entry) = entry.filter(|_| matches!(tool, "claude" | "codex" | "grok" | "agy")) else {
            return Err("pick an AI from tabit's list".into());
        };
        let names = |c: &str| match c {
            "codex" => "Codex",
            "grok" => "Grok",
            "agy" => "Antigravity",
            _ => "Claude",
        };
        if tool == old {
            return Err(format!("it runs {} already", names(tool)));
        }
        if t.respawn.is_some() {
            return Err("it is switching already: wait a moment".into());
        }
        let gone = t.exited || t.saved.asleep || t.content.is_none();
        if !gone {
            match t.last_status.as_str() {
                "working" => return Err(format!("{} is working: switch when it stops", names(&old))),
                "blocked" => return Err(format!("{} is asking something: answer it first", names(&old))),
                "background" => return Err("background work still runs: switch when it is done".into()),
                _ => {}
            }
        }
        let path = self.ai_tab_path(idx);
        let sessions: Map<String, Value> = t.saved.ai_sessions.as_ref().and_then(|v| v.as_object()).cloned().unwrap_or_default();
        let old_sid = self.ai_current_sid(idx).filter(|sid| Self::ai_session_saved(&old, &path, sid));
        // open in another tab (or its hooks, or an agent left in tmux), or
        // running anywhere else: a new one here
        let mut used = self.ai_session_ids_held();
        used.extend(running.iter().cloned());
        let (sessions, resume) = crate::ai_launch::switch_sessions(&sessions, &old, old_sid.as_deref(), tool, &used);
        let t = &self.tabs[idx];
        let run = entry.cli.clone();
        let bypass = self.settings.get("ai_claude_bypass").and_then(|v| v.as_bool()).unwrap_or(false) && is_claude(&run);
        let had_tmux = t.saved.tmux_session();
        let in_tmux = had_tmux.is_some();
        let (launch, stored, _icon) = ai_launch_pair_here(&LaunchReq {
            cli: run.clone(),
            cwd: path.clone(),
            tries: entry.tries.clone(),
            opts: AiOpts { bypass, ..Default::default() },
            tmux: had_tmux.is_some(),
            continue_now: resume.is_some(),
            resume_later: true,
            resume_id: resume.clone(),
            new_sid: (resume.is_none() && ai_takes_new_id(&run)).then(uuid4),
            account: None,
        });
        if let (Some(s), false) = (had_tmux, gone) {
            tmux_kill_session(&s); // the old AI stops
        }
        let t = &mut self.tabs[idx];
        t.saved.argv = stored.clone();
        t.saved.hunt = true; // a new codex or agy names its id with the first message
        t.saved.ai_sessions = Some(Value::Object(sessions));
        t.saved.asleep = false;
        if matches!(tool, "claude" | "grok") {
            // what an earlier run under the same name wrote says "idle"
            clear_hook_files(&hooks_dir(), &t.hook_key());
        }
        t.ai_tracker = AiTracker::default();
        t.woke_at = Some(PressureGuard::now());
        t.last_busy = wall_secs();
        // Python `_ai_respawn`: the folder, the login first while there are two
        t.saved.sub = crate::ai_dialog::ai_sub(&path, &run);
        crate::chrome::set_row_sub(t.sub_lbl, &t.saved.sub);
        let note = format!("switching to {}", names(tool));
        self.respawn_after_exit(idx, launch, stored, note, !in_tmux);
        self.tabs[idx].last_status = "unknown".to_string();
        set_status_glyph(self.tabs[idx].status_lbl, "unknown");
        self.save_state_soon();
        Ok(resume.is_some())
    }

    /// Keep each AI tab's saved command on the conversation its AI is in
    /// now (Python `_ai_follow_session` and the hunt): /clear or /resume
    /// gives claude another id, and a new Codex names its id only with the
    /// first message. Every 10 s at most; it reads small hook files only.
    fn ai_follow_sessions(&mut self) {
        static LAST: Mutex<f64> = Mutex::new(0.0);
        let now = PressureGuard::now();
        {
            let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
            if now - *last < 10.0 {
                return;
            }
            *last = now;
        }
        let mut changed = false;
        for t in &mut self.tabs {
            if !t.saved.is_ai() || t.exited || t.saved.asleep || !t.started {
                continue;
            }
            let Some(sid) = crate::ai_sessions::tab_session_hint(&hooks_dir(), &t.hook_key(), t.cli_hint()) else {
                continue;
            };
            if let Some(new) = crate::ai_launch::follow_session_argv(&t.saved.argv, &sid, t.saved.hunt, crate::ai_launch::ai_argv_with_session) {
                t.saved.argv = new;
                changed = true;
            }
        }
        if changed {
            self.save_state_soon();
        }
    }

    fn build_saved_tab_from_api(
        &mut self,
        body: &Value,
        opts: &NewAiOpts,
        account_cli: Option<&str>,
        chat_bypass: bool,
        connect: Option<crate::serial::ConnectSpec>,
    ) -> SavedTab {
        let kind = body.get("kind").and_then(|v| v.as_str()).unwrap_or("shell");
        let name = body.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
        let cwd_raw = body.get("cwd").and_then(|v| v.as_str()).unwrap_or("~").trim();
        let cwd = if cwd_raw.is_empty() { "~" } else { cwd_raw };
        let grp_raw = body.get("group").and_then(|v| v.as_str()).unwrap_or("").trim();
        // a colour tabit does not have puts it in no group (Python)
        let color = all_group_colors().iter().any(|(c, _)| c == grp_raw).then(|| grp_raw.to_string());
        if let (Some(c), Some(gn)) = (
            color.as_ref(),
            body.get("group_name").and_then(|v| v.as_str()).map(str::trim),
        ) {
            if !gn.is_empty() {
                self.group_names.insert(c.clone(), json!(gn));
                let mut p = Map::new();
                p.insert("group_names".into(), Value::Object(self.group_names.clone()));
                let _ = save_settings(&self.cfg_dir.join("settings.json"), &p);
            }
        }
        match kind {
            "ai" => {
                let cli = body.get("cli").and_then(|v| v.as_str()).unwrap_or("claude");
                let cli = if matches!(cli, "claude" | "codex" | "grok" | "agy") {
                    cli
                } else {
                    "claude"
                };
                // Python `_remote_new`: what "+ AI" does with its defaults: a
                // fresh session (or the one asked for), resumed after a
                // restart, inside tmux; bypass as Settings says, or when a
                // chat asks for it
                let bypass = (self.settings.get("ai_claude_bypass").and_then(|v| v.as_bool()).unwrap_or(false) || chat_bypass)
                    && cli == "claude";
                let use_tmux = on_path("tmux");
                crate::hooks::ensure_all();
                let run = account_cli.unwrap_or(cli).to_string();
                let tries = crate::ai_launch::load_ai_clis().into_iter().find(|e| e.cli == cli).map(|e| e.tries).unwrap_or_default();
                let resume = (!opts.resume.is_empty()).then(|| opts.resume.clone());
                let full_cwd = expand_tilde(cwd);
                let (launch, stored, icon) = crate::ai_launch::ai_launch_pair_here(&crate::ai_launch::LaunchReq {
                    cli: run.clone(),
                    cwd: full_cwd,
                    tries,
                    opts: crate::ai_launch::AiOpts { bypass, model: opts.model.clone(), effort: opts.effort.clone() },
                    tmux: use_tmux,
                    continue_now: resume.is_some(),
                    resume_later: true,
                    new_sid: (resume.is_none() && crate::ai_launch::ai_takes_new_id(&run)).then(crate::ai_launch::uuid4),
                    resume_id: resume,
                    account: (!opts.account.is_empty()).then(|| opts.account.clone()),
                });
                let default_label = if opts.account.is_empty() {
                    cli.to_string()
                } else {
                    format!("{cli} · {}", opts.account)
                };
                // the command that runs now; new_tab_from_api takes it out
                // again, so it is never saved
                let mut extra = Map::new();
                extra.insert("launch_argv".into(), json!(launch));
                SavedTab {
                    label: if name.is_empty() { default_label } else { name.into() },
                    sub: crate::ai_dialog::ai_sub(cwd, &run),
                    icon: icon.into(),
                    argv: stored,
                    cwd: cwd.into(),
                    color,
                    asleep: false,
                    preview: false,
                    ai_sessions: None,
                    tg: None,
                    hunt: true,
                    track_cwd: false,
                    extra,
                }
            }
            "command" => {
                // checked in new_tab_from_api (Python `_remote_new`)
                let cmd = body.get("command").and_then(|v| v.as_str()).unwrap_or("").trim();
                let (prog, rest) = cmd.split_once(char::is_whitespace).map_or((cmd, ""), |(p, r)| (p, r.trim_start()));
                SavedTab {
                    label: if name.is_empty() { prog.into() } else { name.into() },
                    sub: rest.into(),
                    icon: "system-run-symbolic".into(),
                    argv: vec!["/bin/sh".into(), "-c".into(), cmd.into()],
                    cwd: cwd.into(),
                    color,
                    asleep: false,
                    preview: false,
                    ai_sessions: None,
                    tg: None,
                    hunt: false,
                    track_cwd: false,
                    extra: Map::new(),
                }
            }
            "serial" => {
                // checked in new_tab_from_api (Python `_serial_spec`)
                let mut saved = self
                    .serial_spec_from_api(body)
                    .unwrap_or_else(|why| crate::serial::SerialSpec {
                        label: "serial".into(),
                        argv: vec!["echo".into(), why],
                        icon: "network-wired-symbolic".into(),
                        sub: String::new(),
                    })
                    .into_saved();
                if !name.is_empty() {
                    saved.label = name.into();
                }
                saved.color = color;
                saved
            }
            "connect" => {
                // checked and built in new_tab_from_api (connect_from_api)
                let spec = connect.unwrap_or_default();
                SavedTab {
                    label: if name.is_empty() { spec.label } else { name.into() },
                    sub: spec.sub,
                    icon: spec.icon,
                    argv: spec.argv,
                    cwd: ssh_tool_dir().to_string_lossy().into(),
                    color,
                    asleep: false,
                    preview: false,
                    ai_sessions: None,
                    tg: None,
                    hunt: false,
                    track_cwd: false,
                    extra: Map::new(),
                }
            }
            _ => SavedTab {
                label: if name.is_empty() { "bash".into() } else { name.into() },
                // a shell's row shows its live folder (chrome::shown_sub)
                sub: String::new(),
                icon: "utilities-terminal-symbolic".into(),
                argv: vec![default_shell()],
                cwd: cwd.into(),
                color,
                asleep: false,
                preview: false,
                ai_sessions: None,
                tg: None,
                hunt: false,
                track_cwd: true,
                extra: Map::new(),
            },
        }
    }

    pub fn handle_bridge_cmd(&mut self, cmd: GuiCommand) -> (u16, Value) {
        match cmd {
            GuiCommand::Snapshot => {
                let mut tabs = Vec::new();
                let mut groups_order: Vec<String> = Vec::new();
                let mut groups_map: HashMap<String, Vec<String>> = HashMap::new();
                let files_on = self.settings.get("remote_files").and_then(|v| v.as_bool()).unwrap_or(false);
                for t in &self.tabs {
                    let color = t.saved.color.clone().unwrap_or_default();
                    let kind = remote_tab_type(&t.saved);
                    let mut obj = json!({
                        "id": t.id,
                        "title": t.saved.label,
                        "sub": crate::chrome::shown_sub(&t.saved),
                        "type": kind,
                        "group": color,
                        "exited": t.exited,
                    });
                    if kind == "ai" {
                        obj["ai_status"] = json!(if t.exited {
                            "exited"
                        } else if t.last_status.is_empty() {
                            "unknown"
                        } else {
                            t.last_status.as_str()
                        });
                        // a Claude tab's login, for the page's account menu
                        if let Some((cli, _)) = crate::ai_launch::ai_cli_path_of(&t.saved.argv).filter(|(c, _)| crate::ai_launch::is_claude(c)) {
                            let acct = ai_accounts_root("claude").and_then(|r| ai_account_of_in(&r, &cli));
                            obj["account"] = json!(acct.unwrap_or_default());
                        }
                    }
                    // a note takes no typing: Python gives it no can_send
                    if !t.saved.is_note() {
                        obj["can_send"] = json!(remote_tab_trouble(false, t.saved.asleep, t.exited, t.vte().is_some()).is_none());
                    }
                    if kind == "note" && files_on {
                        let live = match &t.content {
                            Some(TabContent::Note(np)) => np.file_path.borrow().as_ref().map(|p| p.to_string_lossy().into_owned()),
                            _ => None,
                        };
                        if let Some(p) = live.or_else(|| t.saved.note_path()) {
                            obj["path"] = json!(p);
                        }
                    }
                    tabs.push(obj);
                    if !color.is_empty() {
                        if !groups_map.contains_key(&color) {
                            groups_order.push(color.clone());
                        }
                        groups_map.entry(color).or_default().push(t.id.clone());
                    }
                }
                let groups: Vec<Value> = groups_order
                    .into_iter()
                    .map(|c| {
                        json!({
                            "color": c,
                            "name": group_label(&c, Some(&Value::Object(self.group_names.clone()))),
                            "collapsed": self.collapsed_groups.contains(&c),
                            "tabs": groups_map.remove(&c).unwrap_or_default(),
                        })
                    })
                    .collect();
                let colors: Vec<String> = all_group_colors().iter().map(|(k, _)| k.clone()).collect();
                let color_hex = group_hex_map();
                let remote_send = self.settings.get("remote_send").and_then(|v| v.as_bool()).unwrap_or(false);
                (
                    200,
                    json!({
                        "time": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
                        "version": format!("v{}", tabit_core::version::APP_VERSION),
                        "send": self.settings.get("remote_send").and_then(|v| v.as_bool()).unwrap_or(false),
                        "files": self.settings.get("remote_files").and_then(|v| v.as_bool()).unwrap_or(false),
                        "connect": has_ssh_tool(),
                        "colors": colors,
                        "color_hex": color_hex,
                        // Python: the +AI list and the Claude logins, for a page that may open tabs
                        "clis": if remote_send { crate::ai_launch::load_ai_clis().into_iter().map(|e| e.cli).collect::<Vec<_>>() } else { Vec::new() },
                        "accounts": if remote_send {
                            ai_accounts_root("claude").map(|r| ai_accounts_in(&r, "claude")).unwrap_or_default().into_iter().map(|(n, _)| n).collect::<Vec<_>>()
                        } else {
                            Vec::new()
                        },
                        "groups": groups,
                        "tabs": tabs,
                    }),
                )
            }
            // bridge_impl.rs (Python `_remote_screen`)
            GuiCommand::Screen { id, color, back, want } => self.remote_screen(&id, color, back, want),
            GuiCommand::Act { id, op, body } => {
                let Some(idx) = self.tabs.iter().position(|t| t.id == id) else {
                    return (404, json!({ "error": "no such tab" }));
                };
                if op == "ack" {
                    // the route checks the typing switch (Python `_remote_ack_id`)
                    self.remote_ack(idx);
                    return (200, json!({ "ok": true }));
                }
                let remote_send = self
                    .settings
                    .get("remote_send")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if !remote_send {
                    return (
                        403,
                        json!({ "error": "typing from the phone is off (Settings > Remote)" }),
                    );
                }
                let t = &self.tabs[idx];
                if let Some(why) = remote_tab_trouble(t.saved.is_note(), t.saved.asleep, t.exited, t.vte().is_some()) {
                    return (409, json!({ "error": why }));
                }
                match op.as_str() {
                    "send" => {
                        let raw = body.get("text").and_then(|v| v.as_str()).unwrap_or("");
                        let Some(clean) = sanitize_remote_text(raw) else {
                            return (400, json!({ "error": "text must be 1..20000 characters" }));
                        };
                        if let Some(q) = self.tabs[idx].typing_queue.as_mut() {
                            q.push_back(clean);
                        } else {
                            self.tabs[idx].typing_queue = Some(VecDeque::new());
                            if self.box_back_needs_clear(idx) {
                                // Python `_tg_paste`: one Ctrl+C empties the
                                // message Claude put back after an Esc; the
                                // paste comes a moment later, so Claude reads
                                // the Ctrl+C on its own
                                self.tabs[idx].vte().unwrap().feed_child(b"\x03");
                                Self::paste_after_clear(id.clone(), clean);
                            } else {
                                let cli = self.tabs[idx].cli_hint().to_string();
                                Self::paste_and_schedule_enter(&id, &cli, self.tabs[idx].vte().unwrap(), &clean);
                            }
                        }
                    }
                    "type" => {
                        // keyboard mode: what was typed, as typed, no Enter;
                        // control characters only ever come as named keys
                        let raw = body.get("text").and_then(|v| v.as_str()).unwrap_or("");
                        let clean: String = raw
                            .chars()
                            .filter(|&c| c >= ' ' && c != '\x7f' && !is_c1(c))
                            .collect();
                        if clean.is_empty() || clean.chars().count() > 2000 {
                            return (400, json!({ "error": "text must be 1..2000 characters" }));
                        }
                        // the box holds what was typed here: keep it
                        self.tabs[idx].box_back = None;
                        self.tabs[idx].vte().unwrap().feed_child(clean.as_bytes());
                    }
                    "key" => {
                        let k = body.get("key").and_then(|v| v.as_str()).unwrap_or("");
                        let Some(bytes) = remote_key_bytes(k) else {
                            return (400, json!({ "error": "unknown key" }));
                        };
                        if crate::ai_monitor::is_interrupt_remote_key(k) {
                            self.ai_note_interrupt(&id);
                        }
                        let t = &mut self.tabs[idx];
                        if k == "esc" && t.saved.is_ai() && t.cli_hint() == "claude" && t.last_status == "working" {
                            t.box_back = Some(std::time::Instant::now());
                        } else if k != "esc" {
                            // Ctrl+C emptied the box (a second one soon would
                            // quit); other keys: the user works in the box now
                            t.box_back = None;
                        }
                        // arrows, Home and End follow the program's mode
                        // (a pager asks for ESC O A): a tab shown here gets a
                        // real key press, one not shown the bytes (Python)
                        let vte = t.vte().unwrap();
                        if !remote_arrow_keyval(k).is_some_and(|kv| vte.press_key(kv)) {
                            vte.feed_child(bytes);
                        }
                    }
                    _ => return (404, json!({ "error": "unknown action" })),
                }
                // answering it is reading it
                self.remote_ack(idx);
                (200, json!({ "ok": true }))
            }
            GuiCommand::Manage { op, target, body } => {
                let remote_send = self
                    .settings
                    .get("remote_send")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if !remote_send {
                    return (
                        403,
                        json!({ "error": "managing tabs from the phone is off (Settings > Remote)" }),
                    );
                }
                // the desk keeps showing what it showed: opening a tab from
                // the phone selects it here, which nobody asked for
                // (Python `_remote_manage`)
                let keep = self.sidebar_selection();
                let shown = self.active_tab.clone();
                let recolor = (op == "groupop")
                    .then(|| target.clone().zip(body.get("color").and_then(|v| v.as_str()).map(str::to_string)))
                    .flatten();
                let out = match op.as_str() {
                "new" => self.new_tab_from_api(&body, false),
                "account" => {
                    let Some(id) = target else {
                        return (404, json!({ "error": "that tab is gone" }));
                    };
                    let Some(idx) = self.tabs.iter().position(|t| t.id == id) else {
                        return (404, json!({ "error": "that tab is gone" }));
                    };
                    let Some(name) = body.get("account").and_then(|v| v.as_str()) else {
                        return (400, json!({ "error": "account must be a name, or \"\" for Default" }));
                    };
                    match self.ai_switch_account(idx, name, None, None) {
                        Ok(()) => (200, json!({ "ok": true })),
                        Err(why) => (409, json!({ "error": why })),
                    }
                }
                "close" => {
                    if let Some(id) = target {
                        let Some(t) = self.tabs.iter().find(|t| t.id == id) else {
                            return (404, json!({ "error": "no such tab" }));
                        };
                        // the save question is a dialog nobody at the phone can
                        // answer: the page asks, then sends discard (Python)
                        if self.tabs.len() == 1 {
                            // the last tab closes tabit, and the phone cannot start it again
                            return (409, json!({ "error": "that is the last tab; closing it quits tabit, do it in tabit" }));
                        }
                        let mut kept = None;
                        if let Some(TabContent::Note(np)) = &t.content {
                            if np.is_modified() && body.get("discard").and_then(|v| v.as_bool()) != Some(true) {
                                return (409, json!({ "error": "that note has unsaved changes", "unsaved": true }));
                            }
                            if np.is_modified() {
                                // discard from the phone keeps a copy (Python `_keep_closed_note`)
                                let fp = np.file_path.borrow().clone();
                                match crate::note_tools::keep_closed_note(&share_dir().join("closed-notes"), fp.as_deref(), &np.text()) {
                                    Ok(p) => kept = Some(p.to_string_lossy().into_owned()),
                                    Err(e) => {
                                        return (500, json!({ "error": format!("could not keep a copy, so it stays open: {e}") }));
                                    }
                                }
                                np.set_modified(false);
                            }
                        }
                        self.close_tab(&id, true);
                        match kept {
                            Some(k) => (200, json!({ "ok": true, "kept": k })),
                            None => (200, json!({ "ok": true })),
                        }
                    } else {
                        (404, json!({ "error": "no such tab" }))
                    }
                }
                "rename" => {
                    let Some(idx) = target.as_deref().and_then(|id| self.tabs.iter().position(|t| t.id == id)) else {
                        return (404, json!({ "error": "that tab is gone" }));
                    };
                    let Some(name) = clean_tab_name(body.get("name"), self.tabs[idx].saved.is_note()) else {
                        return (400, json!({ "error": "name of 1 to 80 characters" }));
                    };
                    self.set_tab_name(idx, name);
                    self.save_state_soon();
                    (200, json!({ "ok": true }))
                }
                "group" => {
                    let Some(id) = target else {
                        return (404, json!({ "error": "no such tab" }));
                    };
                    if !self.tabs.iter().any(|t| t.id == id) {
                        return (404, json!({ "error": "no such tab" }));
                    }
                    // null (remote.html) or "" (chat.html) takes it out of
                    // its group; any other colour must be one tabit has
                    let color = match body.get("color") {
                        None | Some(Value::Null) => None,
                        Some(Value::String(c)) if c.trim().is_empty() => None,
                        Some(Value::String(c)) if all_group_colors().iter().any(|(k, _)| k == c) => Some(c.clone()),
                        Some(_) => return (400, json!({ "error": "unknown group colour" })),
                    };
                    let gname = body
                        .get("group_name")
                        .and_then(|v| v.as_str())
                        .map(str::to_string);
                    self.set_tab_group_color(&id, color, gname);
                    (200, json!({ "ok": true }))
                }
                "move" => {
                    let Some(id) = target else {
                        return (404, json!({ "error": "no such tab" }));
                    };
                    if !self.tabs.iter().any(|t| t.id == id) {
                        return (404, json!({ "error": "no such tab" }));
                    }
                    let delta = match body.get("delta").and_then(|v| v.as_i64()) {
                        Some(d @ (-1 | 1)) => d as isize,
                        _ => return (400, json!({ "error": "delta must be -1 or 1" })),
                    };
                    // as Ctrl+Shift+PageUp/Down, but a group the desk folded
                    // stays folded (Python `_remote_manage_op`)
                    let g = self.tabs.iter().find(|t| t.id == id).and_then(|t| t.saved.color.clone());
                    let folded = g.as_ref().is_some_and(|c| self.collapsed_groups.contains(c));
                    self.move_tab(&id, delta);
                    if let Some(c) = g.filter(|c| folded && !self.collapsed_groups.contains(c)) {
                        if self.tabs.iter().any(|t| t.saved.color.as_ref() == Some(&c)) {
                            self.collapsed_groups.insert(c);
                            self.rebuild_sidebar();
                        }
                    }
                    self.save_state_soon();
                    (200, json!({ "ok": true }))
                }
                "groupop" => {
                    let Some(color) = target else {
                        return (404, json!({ "error": "no such group" }));
                    };
                    // Python `_remote_group_op`: name / color / collapsed /
                    // delta / ungroup / loose, several in one body
                    let mut st = self.group_state();
                    match crate::groups_ui::remote_group_op(&mut st, &color, &body) {
                        Ok(()) => {
                            self.apply_group_state(st);
                            (200, json!({ "ok": true }))
                        }
                        Err(e) => e,
                    }
                }
                _ => (404, json!({ "error": "unknown action" })),
                };
                self.keep_sidebar_selection(keep, recolor);
                self.keep_shown_tab(shown);
                out
            }
            GuiCommand::TabOps { op, target, body } => match op.as_str() {
                "list_ai" => {
                    // A tab list read from a broken sessions.json is not the
                    // real one: an empty answer would make the chat service
                    // retire every mirrored chat as "tab gone"
                    if self.sessions_unreadable {
                        return (
                            503,
                            json!({ "error": "sessions.json could not be read; the tab list is not known" }),
                        );
                    }
                    let gnames = Value::Object(self.group_names.clone());
                    let rows: Vec<Value> = self
                        .tabs
                        .iter()
                        .enumerate()
                        .filter(|(_, t)| t.saved.is_ai())
                        .map(|(i, t)| {
                            let color = t.saved.color.clone().unwrap_or_default();
                            let sess = t.saved.tmux_session();
                            let key = sess.as_deref().unwrap_or(&t.id);
                            json!({
                                "id": t.id,
                                "title": t.saved.label,
                                "key": key,
                                "cli": t.cli_hint(),
                                "color": color,
                                "group": group_label(&color, Some(&gnames)),
                                // its login, as Python's tabs hook: the chat
                                // and its usage row go by it
                                "account": self.tab_account(i),
                                "effort": Some(crate::ai_launch::ai_effort_of(&t.saved.argv))
                                    .filter(|e| !e.is_empty())
                                    .or_else(|| parse_ai_cmd(&t.saved.argv).map(|i| i.effort))
                                    .unwrap_or_default(),
                            })
                        })
                        .collect();
                    (200, json!({ "tabs": rows }))
                }
                "groups" => {
                    let gnames = Value::Object(self.group_names.clone());
                    let mut used_order: Vec<String> = Vec::new();
                    let mut seen = HashSet::new();
                    for t in &self.tabs {
                        if let Some(ref c) = t.saved.color {
                            if seen.insert(c.clone()) {
                                used_order.push(c.clone());
                            }
                        }
                    }
                    let used: Vec<Value> = used_order
                        .iter()
                        .map(|c| {
                            json!({
                                "color": c,
                                "name": group_label(c, Some(&gnames)),
                            })
                        })
                        .collect();
                    let free: Vec<Value> = all_group_colors()
                        .iter()
                        .filter(|(c, _)| !seen.contains(c))
                        .map(|(c, hx)| json!({ "color": c, "hex": hx }))
                        .collect();
                    (200, json!({ "groups": used, "free": free }))
                }
                // a chat may open a tab that skips permission questions
                // (its "bypass"); the phone page may not (Python `_from_chat`)
                "new" if self.settings.get("remote_send").and_then(|v| v.as_bool()).unwrap_or(false) => {
                    let keep = self.sidebar_selection();
                    let shown = self.active_tab.clone();
                    let out = self.new_tab_from_api(&body, true);
                    self.keep_sidebar_selection(keep, None);
                    self.keep_shown_tab(shown);
                    out
                }
                "model" => {
                    let Some(idx) = target.as_deref().and_then(|id| self.tabs.iter().position(|t| t.id == id)) else {
                        return (404, json!({ "error": "that is not an AI tab" }));
                    };
                    if !self.tabs[idx].saved.is_ai() || parse_ai_cmd(&self.tabs[idx].saved.argv).is_none() {
                        return (404, json!({ "error": "that is not an AI tab" }));
                    }
                    let opt = |k: &str| body.get(k).and_then(|v| v.as_str());
                    if [opt("model"), opt("effort")].into_iter().flatten().any(|v| !is_model_name(v)) {
                        return (400, json!({ "error": "model and effort are names" }));
                    }
                    // no account given: it keeps the login it has (Python `_chat_model`)
                    let name = match opt("account") {
                        Some(a) => a.to_string(),
                        None => self.tab_account(idx),
                    };
                    match self.ai_switch_account(idx, &name, opt("model"), opt("effort")) {
                        Ok(()) => (200, json!({ "ok": true })),
                        Err(why) => (409, json!({ "error": why })),
                    }
                }
                "new" | "close" | "rename" | "account" => {
                    self.handle_bridge_cmd(GuiCommand::Manage { op, target, body })
                }
                // the notes page (the server checked the path): the note as a tab
                "open_note" => {
                    let Some(path) = body.get("path").and_then(|v| v.as_str()) else {
                        return (400, json!({ "error": "which note?" }));
                    };
                    let open = self.tabs.iter().find(|t| t.saved.note_path().as_deref() == Some(path)).map(|t| t.id.clone());
                    match open {
                        Some(id) => self.select_tab(&id),
                        None => glue::open_note_file(path.to_string()),
                    }
                    crate::present_main_window();
                    (200, json!({ "ok": true }))
                }
                "tmux_session" => {
                    let Some(id) = target else {
                        return (404, json!({ "error": "no such tab" }));
                    };
                    let Some(t) = self.tabs.iter().find(|t| t.id == id) else {
                        return (404, json!({ "error": "no such tab" }));
                    };
                    (200, json!({ "tmux": t.saved.tmux_session() }))
                }
                // the askpass helper names its tab as the hooks do: the tab id,
                // or the tmux session it runs in
                "tab_of_key" => {
                    let key = target.unwrap_or_default();
                    let found = self.tabs.iter().find(|t| {
                        t.saved.is_ai() && !key.is_empty() && (t.id == key || t.saved.tmux_session().as_deref() == Some(key.as_str()))
                    });
                    match found {
                        Some(t) => (200, json!({ "tab": t.id })),
                        None => (404, json!({ "error": "no such tab" })),
                    }
                }
                "hook" => {
                    let Some(id) = target else {
                        return (404, json!({ "error": "no such tab" }));
                    };
                    let Some(t) = self.tabs.iter().find(|t| t.id == id) else {
                        return (404, json!({ "error": "no such tab" }));
                    };
                    (200, self.tab_hook_facts(t))
                }
                "hooks_all" => {
                    let wanted: Option<std::collections::HashSet<&str>> = body
                        .get("ids")
                        .and_then(|v| v.as_array())
                        .map(|arr| arr.iter().filter_map(|v| v.as_str()).collect())
                        .filter(|set: &std::collections::HashSet<&str>| !set.is_empty());
                    let mut hooks = serde_json::Map::new();
                    for t in self.tabs.iter().filter(|t| t.saved.is_ai()) {
                        if wanted.as_ref().is_some_and(|w| !w.contains(t.id.as_str())) {
                            continue;
                        }
                        hooks.insert(t.id.clone(), self.tab_hook_facts(t));
                    }
                    (200, json!({ "hooks": hooks }))
                }
                "switch" => {
                    // Python `_chat_tab_ops` switch: another AI in the same tab
                    let Some(idx) = target.as_deref().and_then(|id| self.tabs.iter().position(|t| t.id == id)) else {
                        return (404, json!({ "error": "that is not an AI tab" }));
                    };
                    if !self.tabs[idx].saved.is_ai() {
                        return (404, json!({ "error": "that is not an AI tab" }));
                    }
                    let cli = body.get("cli").and_then(|v| v.as_str()).unwrap_or("");
                    // what `claude agents` says runs now, asked on the server's thread
                    let running = crate::bridge_impl::claude_running(&body, "ids");
                    match self.ai_switch_cli(idx, cli, &running) {
                        Ok(resumed) => (200, json!({ "ok": true, "resumed": resumed })),
                        Err(why) => (409, json!({ "error": why })),
                    }
                }
                "wake" => {
                    let Some(id) = target else {
                        return (404, json!({ "error": "no such tab" }));
                    };
                    let Some(idx) = self.tabs.iter().position(|t| t.id == id) else {
                        return (404, json!({ "error": "no such tab" }));
                    };
                    if self.tabs[idx].saved.asleep
                        || self.tabs[idx].exited
                        || self.tabs[idx].content.is_none()
                    {
                        if self.tabs[idx].saved.is_ai() {
                            self.wake_or_later(idx);
                        } else {
                            self.respawn_tab_terminal(&id);
                            self.save_state_soon();
                        }
                    }
                    (200, json!({ "ok": true }))
                }
                "sessions" => (200, json!({ "sessions": [] })),
                // what GtkTabitBridge needs for bg_list / bg_stop; the /proc
                // scan and the stop itself run on the server's thread
                "bg_info" => {
                    let Some(info) = target.as_deref().and_then(|id| self.bg_info(id)) else {
                        return (404, json!({ "error": "that is not an AI tab" }));
                    };
                    (
                        200,
                        json!({ "key": info.key, "tmux": info.tmux, "can_ui": info.can_ui, "root": info.root, "screen_bg": info.screen_bg }),
                    ) // root null: a tmux tab, the bridge asks tmux on its own thread
                }
                "send" => {
                    let id = target.unwrap_or_default();
                    if let Some(idx) = self.tabs.iter().position(|t| t.id == id && t.saved.is_ai()) {
                        let asleep = self.tabs[idx].saved.asleep;
                        if asleep || self.tab_waking(&self.tabs[idx]) {
                            // asleep to free memory: a chat line wakes it; the
                            // line waits here and is typed once the AI is up
                            // (Python's chat holds it the same way)
                            let raw = body.get("text").and_then(|v| v.as_str()).unwrap_or("");
                            if sanitize_remote_text(raw).is_none() {
                                return (400, json!({ "error": "text must be 1..20000 characters" }));
                            }
                            if asleep {
                                self.wake_or_later(idx);
                            }
                            self.tabs[idx].held_lines.push(raw.to_string());
                            return (200, json!({ "ok": true, "held": true }));
                        }
                    }
                    self.handle_bridge_cmd(GuiCommand::Act { id, op: "send".into(), body })
                }
                _ => (404, json!({ "error": "unknown action" })),
            },
            GuiCommand::Admin { op, body } => {
                let remote_send = self
                    .settings
                    .get("remote_send")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if !remote_send {
                    return (
                        403,
                        json!({ "error": "typing from the phone is off (Settings > Remote)" }),
                    );
                }
                match op.as_str() {
                "state" => {
                    let up_dir = share_dir().join("uploads");
                    let (files, bytes) = upload_stats(&up_dir);
                    let keep_days = self
                        .settings
                        .get("uploads_keep_days")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(30);
                    let auto_clean = self
                        .settings
                        .get("uploads_auto_clean")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let update_val = self.update_state.lock().unwrap().clone();
                    (
                        200,
                        json!({
                            "version": tabit_core::version::version_label(tabit_core::version::APP_VERSION),
                            "update_channel": self.settings.get("update_channel").and_then(|v| v.as_str()).unwrap_or("stable"),
                            "settings": {
                                "ai_use_tmux": self.settings.get("ai_use_tmux").and_then(|v| v.as_bool()).unwrap_or(true),
                                "ai_claude_bypass": self.settings.get("ai_claude_bypass").and_then(|v| v.as_bool()).unwrap_or(false),
                                "ai_fresh_on_restore": self.settings.get("ai_fresh_on_restore").and_then(|v| v.as_bool()).unwrap_or(false),
                                "ai_notify": self.settings.get("ai_notify").and_then(|v| v.as_bool()).unwrap_or(true),
                                "ai_notify_urgency": crate::settings_extra::urgency_name(self.settings.get("ai_notify_urgency")),
                                "ai_sleep_on_pressure": self.settings.get("ai_sleep_on_pressure").and_then(|v| v.as_bool()).unwrap_or(true),
                                "update_check": self.settings.get("update_check").and_then(|v| v.as_bool()).unwrap_or(true),
                                "chat_computers": self.settings.get("chat_computers").and_then(|v| v.as_bool()).unwrap_or(true),
                                "remote_files": self.setting_on("remote_files"),
                                "remote_desk": self.setting_on("remote_desk"),
                            },
                            "uploads": {
                                "files": files,
                                "bytes": bytes,
                                "auto": auto_clean,
                                "keep_days": keep_days,
                            },
                            "accounts": [],
                            "login": null,
                            "update": update_val,
                        }),
                    )
                }
                "set" => {
                    let Some(m) = body.as_object() else {
                        return (400, json!({ "error": "invalid body" }));
                    };
                    if m.is_empty() || !validate_remote_settings_patch(m) {
                        return (
                            400,
                            json!({
                                "error": "this setting cannot be changed from here, or not to that"
                            }),
                        );
                    }
                    let _ = save_settings(&self.cfg_dir.join("settings.json"), m);
                    let updated = load_settings(&self.cfg_dir.join("settings.json"));
                    self.apply_settings(&updated);
                    // cleaning on now: the old uploads go at once (Python)
                    if m.get("uploads_auto_clean").and_then(|v| v.as_bool()) == Some(true) || m.contains_key("uploads_keep_days") {
                        crate::settings_extra::uploads_tick();
                    }
                    (200, json!({ "ok": true }))
                }
                // who uses an account (`account-remove` asks, on the server's thread)
                "account-users" => {
                    let s = |k: &str| body.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
                    let (tabs, notes) = self.account_users(&s("run"), &s("id"));
                    (200, json!({ "tabs": tabs, "notes": notes }))
                }
                "uploads-clean" => {
                    let Some(days) = clean_days_of(&body) else {
                        return (400, json!({ "error": "days must be 1..3650" }));
                    };
                    (200, uploads_clean_reply(&share_dir().join("uploads"), days))
                }
                // The real check runs on the server thread (`remote_update_check`).
                // Here, on the GTK thread, only the last result is given: no network.
                "update-check" => match LAST_UPDATE_CHECK.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                    Some(v) => (200, v),
                    None => (503, json!({ "error": "no update check has run yet" })),
                },
                "update" => {
                    let ch = body
                        .get("channel")
                        .and_then(|v| v.as_str())
                        .or_else(|| {
                            self.settings
                                .get("update_channel")
                                .and_then(|v| v.as_str())
                        })
                        .unwrap_or("stable")
                        .to_string();
                    // the restart after it would drop an unsaved note, and the
                    // question is a dialog nobody at the phone can answer
                    let unsaved = self.unsaved_notes();
                    if !unsaved.is_empty() {
                        return (409, json!({ "error": format!(
                            "save your notes first: {} has unsaved changes", unsaved.join(", ")) }));
                    }
                    // one install at a time, shared with the Settings dialog
                    let Some(guard) = InstallGuard::try_start() else {
                        return (409, json!({ "error": "an update is running already" }));
                    };
                    // Python's update job, which settings.js draws: {state:
                    // running|done|failed, latest, log, error}
                    let st = Arc::clone(&self.update_state);
                    *st.lock().unwrap() =
                        Some(json!({ "state": "running", "latest": "", "log": [], "error": "" }));
                    std::thread::spawn(move || {
                        let _guard = guard;
                        let set = |k: &str, v: Value| {
                            if let Some(Value::Object(m)) = st.lock().unwrap().as_mut() {
                                m.insert(k.to_string(), v);
                            }
                        };
                        let res = check_latest_for_channel(&ch).and_then(|opt| {
                            let Some((rel, url)) = opt else {
                                return Err("no release found for channel".into());
                            };
                            let label = if rel.name.is_empty() { rel.tag_name.clone() } else { rel.name.clone() };
                            set("latest", json!(label));
                            let log = |line: &str| {
                                if let Some(Value::Object(m)) = st.lock().unwrap().as_mut() {
                                    if let Some(a) = m.get_mut("log").and_then(|v| v.as_array_mut()) {
                                        a.push(json!(line));
                                    }
                                }
                            };
                            let channel = tabit_core::version::normalize_update_channel(&ch);
                            run_release_upgrade(&rel, url.as_deref(), channel, &log)
                        });
                        match res {
                            Ok(_) => {
                                set("state", json!("done"));
                                // as Python: tabit restarts by itself on the new version
                                let st2 = Arc::clone(&st);
                                idle_add(move || {
                                    timeout_add(1500, move || {
                                        restart_when_safe(&st2);
                                        false
                                    });
                                });
                            }
                            Err(e) => {
                                set("state", json!("failed"));
                                set("error", json!(e));
                            }
                        }
                    });
                    (200, json!({ "ok": true }))
                }
                "restart" => {
                    let unsaved = self.unsaved_notes();
                    if !unsaved.is_empty() && body.get("discard").and_then(|v| v.as_bool()) != Some(true) {
                        return (409, json!({ "error": format!(
                            "save your notes first: {} has unsaved changes", unsaved.join(", ")), "unsaved": true }));
                    }
                    self.save_state_soon();
                    timeout_add(300, || {
                        if let Some(Ok(mut app)) = crate::chrome::app_rc().as_ref().map(|rc| rc.try_borrow_mut()) {
                            // the logs being recorded end at a known place
                            app.log_quit();
                            app.save_state_soon();
                        }
                        restart_failed(restart_self());
                        false
                    });
                    (200, json!({ "ok": true }))
                }
                _ => (404, json!({ "error": "not found" })),
                }
            }
        }
    }
}

/// The last good `update-check` reply, for the GTK-thread fallback.
static LAST_UPDATE_CHECK: Mutex<Option<Value>> = Mutex::new(None);

/// Server thread: the remote `update-check`. Only the settings are read on
/// the GTK thread (a short hop); GitHub is asked here, so curl's wait (up to
/// 15 s) never freezes the window. Same gate and channel choice as the other
/// admin ops; the reply is `update_check_reply`.
fn remote_update_check(body: &Value) -> (u16, Value) {
    let ch = match remote_update_channel(body) {
        Ok(ch) => ch,
        Err(e) => return e,
    };
    let reply = update_check_reply(tabit_core::version::APP_VERSION, &ch, check_latest_for_channel(&ch));
    if reply.0 == 200 {
        *LAST_UPDATE_CHECK.lock().unwrap_or_else(|e| e.into_inner()) = Some(reply.1.clone());
    }
    reply
}

/// Server thread: the channel an update from the page is for (the body's,
/// else Settings'), or the refusal when typing from the phone is off.
/// Only the settings are read on the GTK thread.
fn remote_update_channel(body: &Value) -> Result<String, (u16, Value)> {
    let body_ch = body.get("channel").and_then(|v| v.as_str()).map(str::to_string);
    let read = GtkTabitBridge::dispatch_on_idle(|| {
        GTK_APP.with(|cell| {
            let b = cell.borrow();
            let app = b.as_ref()?.try_borrow().ok()?;
            let send = app.settings.get("remote_send").and_then(|v| v.as_bool()).unwrap_or(false);
            let ch = app
                .settings
                .get("update_channel")
                .and_then(|v| v.as_str())
                .unwrap_or("stable")
                .to_string();
            Some((send, ch))
        })
    });
    let (send, ch) = match read {
        Ok(Some(v)) => v,
        Ok(None) => return Err((503, json!({ "error": "tabit busy" }))),
        Err(e) => return Err((503, json!({ "error": e }))),
    };
    if !send {
        return Err((403, json!({ "error": "typing from the phone is off (Settings > Remote)" })));
    }
    Ok(body_ch.unwrap_or(ch))
}

/// Server thread: Python `_remote_admin_update`'s checks before the
/// install, the slow ones (GitHub, `sudo -n`) off the GTK thread. Some is
/// the answer that refuses it; None lets the GTK side go on (unsaved
/// notes, then the install).
fn remote_update_precheck(body: &Value) -> Option<(u16, Value)> {
    let ch = match remote_update_channel(body) {
        Ok(ch) => ch,
        Err(e) => return Some(e),
    };
    if crate::settings_dialog::install_running() {
        return Some((409, json!({ "error": "an update is running already" })));
    }
    let check = update_check_reply(tabit_core::version::APP_VERSION, &ch, check_latest_for_channel(&ch));
    // on a Mac all goes into the home folder
    update_refusal(&check, || cfg!(target_os = "macos") || sudo_without_password())
}

/// Why an update from the phone may not start, from its update check: the
/// check failed, this is the latest already, or installing would ask for
/// a password nobody at the phone can type. `sudo_ok` is asked last.
fn update_refusal(check: &(u16, Value), sudo_ok: impl FnOnce() -> bool) -> Option<(u16, Value)> {
    if check.0 != 200 {
        return Some(check.clone());
    }
    if check.1.get("can_switch").and_then(|v| v.as_bool()) != Some(true) {
        let cur = check.1.get("current").and_then(|v| v.as_str()).unwrap_or("this version");
        return Some((409, json!({ "error": format!("{cur} matches the latest in this channel") })));
    }
    if !sudo_ok() {
        return Some((409, json!({ "error": "installing needs your password: update at the computer" })));
    }
    None
}

/// Python `_sudo_ok`: sudo without a password (install.sh needs it).
fn sudo_without_password() -> bool {
    crate::ai_launch::run_timeout(std::process::Command::new("sudo").args(["-n", "true"]), std::time::Duration::from_secs(10))
        .is_some_and(|(ok, _)| ok)
}

/// The `update-check` answer in Python `_remote_admin`'s shape, which
/// settings.js reads: 200 `{current, latest, tag, channel, newer,
/// downgrade, can_switch}`, or 502 `{"error"}` when GitHub cannot be asked.
fn update_check_reply(
    version: &str,
    channel: &str,
    found: Result<Option<(tabit_core::version::ReleaseInfo, Option<String>)>, String>,
) -> (u16, Value) {
    use tabit_core::version::{normalize_update_channel, UpdateChannel};
    let rel = match found {
        Ok(r) => r.map(|(rel, _)| rel),
        Err(e) => return (502, json!({ "error": format!("could not ask GitHub: {e}") })),
    };
    let ch = match normalize_update_channel(channel) {
        UpdateChannel::Develop => "develop",
        UpdateChannel::Stable => "stable",
        UpdateChannel::Python => "python",
    };
    let (tag, latest) = match &rel {
        Some(r) => {
            let name = r.name.trim();
            (r.tag_name.clone(), if name.is_empty() { r.tag_name.clone() } else { name.to_string() })
        }
        None => (String::new(), String::new()),
    };
    let outcome = crate::update_dialog::decide(version, &tag);
    let newer = outcome == crate::update_dialog::Outcome::Newer;
    let downgrade = outcome == crate::update_dialog::Outcome::Switch;
    (
        200,
        json!({
            "current": tabit_core::version::version_label(version),
            "latest": latest,
            "tag": tag,
            "channel": ch,
            "newer": newer,
            "downgrade": downgrade,
            "can_switch": newer || downgrade,
        }),
    )
}

const GTK_RESPONSE_REJECT: i32 = -2;
const GTK_RESPONSE_ACCEPT: i32 = -3;

/// Ask what to do with a note's unsaved changes. True when it may close:
/// it was saved, or the user chose Discard. Esc and the window X keep it.
fn confirm_note_close(win: *mut c_void, np: &NotePane, name: &str) -> bool {
    // Python `_confirm_close_row`: a question dialog, Save is the default;
    // only Discard throws the text away (Esc and the window X keep it)
    let resp = crate::ui_util::question(
        win,
        &trf(format!("\"{}\" has unsaved changes.", name.trim_end_matches(" *"))),
        tr("Save before closing?"),
        &[(tr("Cancel"), GTK_RESPONSE_CANCEL), (tr("Discard"), GTK_RESPONSE_REJECT), (tr("Save"), GTK_RESPONSE_ACCEPT)],
        GTK_RESPONSE_ACCEPT,
    );
    match resp {
        GTK_RESPONSE_ACCEPT => np.save(),
        GTK_RESPONSE_REJECT => true,
        _ => false,
    }
}

/// A warning like Python's `_note_msg`: the title in bold, the text under it.
fn show_message(win: *mut c_void, title: &str, text: &str) {
    crate::ui_util::message(win, title, text);
}

/// Show an AI status on a tab's glyph label (Python `_AGENT_STATUS_GLYPHS`,
/// with background work shown in the "subagents" style).
/// Python `_set_agent_status` look (groups_ui.rs).
fn set_status_glyph(lbl: *mut c_void, st: &str) {
    crate::groups_ui::set_agent_status(lbl, st);
}

/// The glyph a status shows: background with its reply unseen gets the ✔
/// beside the ↻. Only the glyph: `last_status` keeps "background".
fn glyph_status(st: &str, unseen: bool) -> &str {
    if st == "background" && unseen {
        "background-unseen"
    } else {
        st
    }
}

/// Python's restore of one AI tab's command: stripped of its tries by the
/// one-time move (`migrate`), and a tmux wrapper built again as this
/// tabit builds it (exact targets, a scope of its own). A command saved
/// before Grok's minimal mode or Codex's notify gets them too.
fn restore_ai_argv(argv: &[String], cwd: &str, migrate: bool) -> Vec<String> {
    let argv = crate::ai_launch::bare_to_python_form(argv, &expand_tilde(cwd));
    let argv = if migrate { crate::ai_launch::ai_argv_plain(&argv) } else { argv };
    match crate::ai_launch::ai_tmux_unwrap(&argv) {
        (inner, Some(sess)) => crate::ai_launch::ai_tmux_wrap(&crate::ai_launch::ai_migrate_saved(&inner), &sess),
        _ => crate::ai_launch::ai_migrate_saved(&argv),
    }
}

/// Whether an executable `name` is on PATH (a name with a "/" is checked
/// as a path).
fn on_path(name: &str) -> bool {
    on_path_in(name, &std::env::var_os("PATH").unwrap_or_default())
}

fn on_path_in(name: &str, path: &std::ffi::OsStr) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let exec = |p: &std::path::Path| fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    if name.is_empty() {
        return false;
    }
    if name.contains('/') {
        return exec(std::path::Path::new(&expand_tilde(name)));
    }
    std::env::split_paths(path).any(|d| exec(&d.join(name)))
}

/// A model or effort name as the chat sends it (Python `[\w.-]{0,80}`).
fn is_model_name(s: &str) -> bool {
    s.chars().count() <= 80 && s.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// A session id as Python's new op takes it (`[0-9a-f-]{36}`).
fn is_session_id(s: &str) -> bool {
    s.len() == 36 && s.chars().all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c) || c == '-')
}

/// The extra fields of a new AI tab from the chat's New form.
#[derive(Debug, Default, PartialEq, Eq)]
struct NewAiOpts {
    account: String,
    resume: String,
    model: String,
    effort: String,
}

/// Python `_remote_new`'s checks that need no tab state. `used` holds the
/// group colours tabs use now.
/// What `ai_switch_account` asks of the launch pair: go on with conversation
/// `sid` in `path` under `cli` (an account's `.../bin/claude`, or the
/// program for Default). `spoke`: the conversation has a transcript, so it
/// is resumed; else it starts afresh with that same id. `account` names the
/// login in the tmux name ("" = Default).
fn account_switch_req(
    cli: String,
    path: String,
    opts: crate::ai_launch::AiOpts,
    tmux: bool,
    spoke: bool,
    sid: String,
    account: &str,
) -> crate::ai_launch::LaunchReq {
    crate::ai_launch::LaunchReq {
        cli,
        cwd: path,
        opts,
        tmux,
        continue_now: spoke,
        resume_later: true,
        resume_id: spoke.then(|| sid.clone()),
        new_sid: (!spoke).then_some(sid),
        account: (!account.is_empty()).then(|| account.to_string()),
        ..Default::default()
    }
}

fn check_new_body(body: &Value, used: &HashSet<String>, known: &dyn Fn(&str) -> bool) -> Result<NewAiOpts, (u16, Value)> {
    let bad = |code: u16, msg: &str| Err((code, json!({ "error": msg })));
    if let Some(n) = body.get("name").and_then(|v| v.as_str()) {
        if n.trim().chars().count() > 80 {
            return bad(400, "name of 1 to 80 characters");
        }
    }
    let color = match body.get("group") {
        None | Some(Value::Null) => "",
        Some(Value::String(c)) => c.as_str(),
        Some(_) => return bad(400, "unknown group colour"),
    };
    match body.get("group_name") {
        None | Some(Value::Null) => {}
        Some(Value::String(g)) => {
            if g.trim().chars().count() > 40 {
                return bad(400, "group name up to 40 characters");
            }
            if !g.trim().is_empty() {
                if !known(color) {
                    return bad(400, "unknown group colour");
                }
                if used.contains(color) {
                    return bad(409, "that colour already has a group");
                }
            }
        }
        Some(_) => return bad(400, "group name up to 40 characters"),
    }
    if body.get("kind").and_then(|v| v.as_str()) != Some("ai") {
        return Ok(NewAiOpts::default());
    }
    let cli = body.get("cli").and_then(|v| v.as_str()).unwrap_or("");
    if !matches!(cli, "claude" | "codex" | "grok" | "agy") {
        return bad(400, "pick an AI from tabit's list");
    }
    let text = |k: &str| body.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let account = if matches!(cli, "claude" | "codex") { text("account") } else { String::new() };
    let resume = match body.get("resume") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(r)) if r.is_empty() || is_session_id(r) => r.clone(),
        Some(_) => return bad(400, "resume is a session id"),
    };
    let (model, effort) = (text("model"), text("effort"));
    let names_ok = |k: &str| body.get(k).is_none_or(|v| v.is_null() || v.as_str().is_some_and(is_model_name));
    if !names_ok("model") || !names_ok("effort") {
        return bad(400, "model and effort are names");
    }
    if (!model.is_empty() || !effort.is_empty()) && !matches!(cli, "claude" | "codex" | "agy") {
        return Err((400, json!({ "error": format!("a {cli} tab's model is set in the tab") })));
    }
    Ok(NewAiOpts { account, resume, model, effort })
}

/// What decides whether an AI tab may sleep, before the costly checks.
struct SleepFacts<'a> {
    is_ai: bool,
    /// its AI runs in a live terminal (not exited, not asleep)
    running: bool,
    status: &'a str,
    /// shown on screen
    shown: bool,
}

/// Never sleep a tab on screen, or one working, asking, with background
/// work, waking (unknown) or not running (Python `_ai_can_sleep`).
fn may_sleep(f: &SleepFacts) -> bool {
    f.is_ai && f.running && !f.shown && matches!(f.status, "idle" | "ready")
}

/// The status a chat sees for a tab (Python `_chat_tab_hook`): asleep, or
/// woken a moment ago and not up yet, reads "unknown".
fn hook_status(exited: bool, asleep: bool, waking: bool, last: &str) -> &str {
    if exited {
        "exited"
    } else if asleep || last.is_empty() || (waking && matches!(last, "idle" | "ready" | "unknown")) {
        "unknown"
    } else {
        last
    }
}

/// Held chat lines go in once the tab is up and neither working nor asking.
fn held_lines_may_go(up: bool, status: &str) -> bool {
    up && !matches!(status, "working" | "blocked")
}

/// One Background tasks menu line (Python's context menu): "Stop · shell ·
/// <what>", a server as "Stop · server :8080 · <what>", else its label.
fn bg_menu_label(it: &Value) -> String {
    let get = |k: &str| it.get(k).and_then(|v| v.as_str()).unwrap_or("");
    let mut desc = [get("description"), get("command"), get("label"), get("id")]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or("")
        .to_string();
    if desc.chars().count() > 55 {
        desc = desc.chars().take(54).collect::<String>() + "…";
    }
    if it.get("stoppable").and_then(|v| v.as_bool()) != Some(true) {
        let l = get("label");
        return if l.is_empty() { desc } else { l.to_string() };
    }
    let tag = if it.get("server").and_then(|v| v.as_bool()) == Some(true) {
        let ports: Vec<String> = it
            .get("ports")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|p| p.as_u64()).map(|p| format!(":{p}")).collect())
            .unwrap_or_default();
        format!("server {}", ports.join(","))
    } else {
        let ty = get("type");
        if ty.is_empty() { "shell".to_string() } else { ty.to_string() }
    };
    format!("Stop · {tag} · {desc}")
}

/// C1 controls (U+0080..U+009F): a terminal obeys them like ESC sequences.
fn is_c1(c: char) -> bool {
    ('\u{80}'..='\u{9f}').contains(&c)
}

/// Text with anything the terminal would obey taken out (Python
/// `_tg_safe_text`): CR becomes LF; tabs and line breaks stay.
fn sanitize_remote_text(raw: &str) -> Option<String> {
    let clean: String = raw
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        .filter(|&c| c == '\n' || c == '\t' || (c >= ' ' && c != '\x7f' && !is_c1(c)))
        .collect();
    if clean.trim().is_empty() || clean.chars().count() > 20_000 {
        None
    } else {
        Some(clean)
    }
}

/// Delay between pasting text and pressing Enter (matches Python `_TG_ENTER_MS`):
/// clears Codex paste-burst detection, tmux forwarding, and Claude/agy attachments.
const SEND_ENTER_MS: u32 = 300;
const AGY_MEDIA_CAPTION: &str = "See attached.";

fn is_agy_media_token(tok: &str) -> bool {
    const EXTS: &[&str] = &[
        "jpg", "jpeg", "png", "gif", "webp", "heic", "heif", "bmp", "avif",
        "tif", "tiff", "mp3", "wav", "m4a", "ogg", "flac", "mp4", "mov", "webm", "mkv",
    ];
    let after_prefix = if let Some(r) = tok.strip_prefix("~/") {
        r
    } else if let Some(r) = tok.strip_prefix('/') {
        r
    } else {
        return false;
    };
    let Some((stem, ext)) = tok.rsplit_once('.') else {
        return false;
    };
    let prefix_len = if tok.starts_with("~/") { 2 } else { 1 };
    !after_prefix.is_empty()
        && stem.len() > prefix_len
        && EXTS.iter().any(|e| ext.eq_ignore_ascii_case(e))
}

fn agy_media_paths_only(text: &str) -> bool {
    let mut saw = false;
    for tok in text.split_whitespace() {
        saw = true;
        if !is_agy_media_token(tok) {
            return false;
        }
    }
    saw
}

fn ends_with_at_token(s: &str) -> bool {
    let trimmed = s.trim_end_matches(|c: char| !c.is_whitespace());
    if trimmed.len() == s.len() {
        return false;
    }
    s[trimmed.len()..].starts_with('@')
}

fn is_bare_slash_path(s: &str) -> bool {
    let Some(rest) = s.strip_prefix('/') else {
        return false;
    };
    !rest.chars().any(char::is_whitespace)
        && rest.find('/').is_some_and(|i| i > 0 && i + 1 < rest.len())
}

/// Python `_TG_CLEAR_MS`: the paste waits this long after the Ctrl+C.
const BOX_CLEAR_MS: u32 = 150;
/// Python `_TG_BOX_STALE`: a tab still working this long after the Esc was
/// not stopped by it.
const BOX_STALE_S: f64 = 8.0;

/// What Claude's message box holds on this screen (Python
/// `_claude_box_text`): the text after the last ❯ that has a rule right
/// above it (a menu's ❯ 1. Yes has none), up to the next rule.
fn claude_box_text(tail: &str) -> String {
    let lines: Vec<&str> = tail.trim_end().lines().collect();
    let top = |i: usize| lines[i].contains("──") || tabit_core::agent_status::is_box_top(&lines, i);
    let Some(at) = (1..lines.len()).rev().find(|&i| lines[i].starts_with('❯') && top(i - 1)) else {
        return String::new();
    };
    let mut got = Vec::new();
    for (n, line) in lines[at..].iter().enumerate() {
        if n > 0 && line.contains("──") {
            break;
        }
        let text = if n == 0 { &line['❯'.len_utf8()..] } else { line };
        got.push(text.replace('\u{a0}', " ").trim().to_string());
    }
    got.retain(|x| !x.is_empty());
    got.join("\n")
}

/// Python `_tg_paste`: empty Claude's box before a send when it holds the
/// message an Esc put back. Not while a turn still runs (a Ctrl+C would
/// stop it), and not for a tab that went on working long after the Esc.
fn box_needs_clear(busy: bool, box_text: &str, status: &str, since_esc_s: f64) -> bool {
    !busy && !box_text.is_empty() && (status != "working" || since_esc_s < BOX_STALE_S)
}

/// The GDK key of a phone key that depends on the terminal's mode
/// (Python `_REMOTE_ARROWS`).
fn remote_arrow_keyval(name: &str) -> Option<u32> {
    Some(match name {
        "up" => 0xff52,
        "down" => 0xff54,
        "left" => 0xff51,
        "right" => 0xff53,
        "pgup" => 0xff55,
        "pgdn" => 0xff56,
        "home" => 0xff50,
        "end" => 0xff57,
        _ => return None,
    })
}

/// The keys a phone can press (Python `_REMOTE_KEYS`): enough to answer a
/// prompt or drive a shell.
fn remote_key_bytes(name: &str) -> Option<&'static [u8]> {
    // Ctrl with a letter, as in any terminal: ctrl-a is 1 ... ctrl-z is 26
    const CTRL: &[u8; 26] = b"\x01\x02\x03\x04\x05\x06\x07\x08\x09\x0a\x0b\x0c\x0d\x0e\x0f\x10\x11\x12\x13\x14\x15\x16\x17\x18\x19\x1a";
    if let Some([c @ b'a'..=b'z']) = name.strip_prefix("ctrl-").map(str::as_bytes) {
        let i = usize::from(c - b'a');
        return Some(&CTRL[i..=i]);
    }
    Some(match name {
        "enter" => b"\r",
        "esc" => b"\x1b",
        "up" => b"\x1bOA",
        "down" => b"\x1bOB",
        "right" => b"\x1bOC",
        "left" => b"\x1bOD",
        "pgup" => b"\x1b[5~",
        "pgdn" => b"\x1b[6~",
        "home" => b"\x1bOH",
        "end" => b"\x1bOF",
        "tab" => b"\t",
        "backspace" => b"\x7f",
        "space" => b" ",
        "backtab" => b"\x1b[Z",
        "1" => b"1",
        "2" => b"2",
        "3" => b"3",
        "4" => b"4",
        "5" => b"5",
        "6" => b"6",
        "7" => b"7",
        "8" => b"8",
        "9" => b"9",
        "y" => b"y",
        "n" => b"n",
        _ => return None,
    })
}

/// Why the phone may not type into a tab, or None (Python
/// `_remote_tab_trouble`). `has_term`: its terminal runs here.
fn remote_tab_trouble(is_note: bool, asleep: bool, exited: bool, has_term: bool) -> Option<&'static str> {
    if is_note {
        Some("that is not a terminal tab")
    } else if asleep {
        Some("that tab is asleep to free memory: open it in tabit to wake it")
    } else if exited {
        Some("that tab has exited")
    } else if !has_term {
        Some("that is not a terminal tab")
    } else {
        None
    }
}

/// A tab name from the phone (Python `_remote_manage_op` rename): 1 to 80
/// characters once trimmed; a note loses the unsaved mark " *", as the
/// desk drops it.
fn clean_tab_name(name: Option<&Value>, is_note: bool) -> Option<String> {
    let name = name?.as_str()?.trim();
    if name.is_empty() || name.chars().count() > 80 {
        return None;
    }
    let name = if is_note { name.strip_suffix(" *").map_or(name, str::trim_end) } else { name };
    (!name.is_empty()).then(|| name.to_string())
}

/// A tab's type for the phone, from its icon (Python `_REMOTE_TAB_TYPES`).
fn remote_tab_type(t: &SavedTab) -> &'static str {
    if t.is_ai() {
        return "ai";
    }
    match t.icon.as_str() {
        "utilities-terminal-symbolic" => "shell",
        "network-wired-symbolic" => "serial",
        "text-x-generic-symbolic" => "note",
        "system-run-symbolic" => "command",
        crate::tmux_ui::ICON_TMUX => "tmux",
        "network-transmit-receive-symbolic" | "tabit-connect-tmux" => "connect",
        _ if t.is_note() => "note",
        _ => "other",
    }
}

fn prepare_paste_text(cli: &str, clean: &str) -> (String, bool) {
    let stripped = clean.trim_end_matches('\n');
    let needs_caption = cli == "agy" && agy_media_paths_only(stripped);
    let to_paste = if (matches!(cli, "grok" | "agy" | "codex") && ends_with_at_token(stripped))
        || (cli == "agy" && is_bare_slash_path(stripped))
    {
        format!("{stripped} ")
    } else {
        clean.to_string()
    };
    (to_paste, needs_caption)
}

impl TabitApp {
    /// The sidebar row selected now: (a tab's id, a group header's colour).
    pub(crate) fn sidebar_selection(&self) -> (Option<String>, Option<String>) {
        let sel = unsafe { tabit_vte::gtk::gtk_list_box_get_selected_row(self.listbox) };
        let is_sel = |row: *mut c_void| !row.is_null() && row == sel;
        if let Some(t) = self.tabs.iter().find(|t| is_sel(t.row)) {
            return (Some(t.id.clone()), None);
        }
        let header = all_group_colors()
            .iter()
            .map(|(c, _)| c.clone())
            .find(|c| crate::groups_ui::header_row_of(c).is_some_and(is_sel));
        (None, header)
    }

    /// Select again what `sidebar_selection` saw, when a phone change took
    /// it away (a rebuilt list, a moved row); only a row still shown.
    /// `recolor`: a group the phone gave another colour (old, new). The
    /// list cannot borrow the app now, so the content is not touched.
    fn keep_sidebar_selection(&self, keep: (Option<String>, Option<String>), recolor: Option<(String, String)>) {
        let row = match keep {
            (Some(id), _) => self.tabs.iter().find(|t| t.id == id).map(|t| t.row),
            (None, Some(c)) => crate::groups_ui::header_row_of(&c).or_else(|| {
                recolor.filter(|(old, _)| *old == c).and_then(|(_, new)| crate::groups_ui::header_row_of(&new))
            }),
            // nothing was selected: nor is the row a phone move selected
            (None, None) => {
                unsafe { gtk_list_box_unselect_all(self.listbox) };
                return;
            }
        };
        let Some(row) = row else { return };
        unsafe {
            if gtk_widget_get_parent(row) == self.listbox
                && tabit_vte::gtk::gtk_widget_get_visible(row) != 0
                && tabit_vte::gtk::gtk_list_box_get_selected_row(self.listbox) != row
            {
                gtk_list_box_select_row(self.listbox, row);
            }
        }
    }

    /// Show again the tab the desk showed before a phone change, when that
    /// change showed another (closing a tab opens its neighbour) and the
    /// tab is still there.
    fn keep_shown_tab(&mut self, shown: Option<String>) {
        if let Some(id) = shown {
            if self.active_tab.as_deref() != Some(id.as_str()) && self.tabs.iter().any(|t| t.id == id) {
                self.mount_tab(&id);
            }
        }
    }

    /// Python `_tg_paste`'s look before a send: true when the message an
    /// Esc put back still sits in Claude's box and should be emptied. Takes
    /// the mark either way.
    fn box_back_needs_clear(&mut self, idx: usize) -> bool {
        let Some(at) = self.tabs[idx].box_back.take() else { return false };
        let Some(vte) = self.tabs[idx].vte() else { return false };
        let tail = crate::ai_monitor::ai_tail_text(vte);
        let busy = tabit_core::agent_status::bottom_live_busy(&tail, crate::ai_monitor::default_pack());
        box_needs_clear(busy, &claude_box_text(&tail), &self.tabs[idx].last_status, at.elapsed().as_secs_f64())
    }

    /// The paste after the Ctrl+C that emptied Claude's box (Python
    /// `_tg_paste_late`). Never a second Ctrl+C: two close together quit
    /// Claude. A tab gone or stopped meanwhile ends the wait, so the next
    /// text is not stuck behind it.
    fn paste_after_clear(tid: String, text: String) {
        let mut tries = 0u32;
        timeout_add(BOX_CLEAR_MS, move || {
            let busy = GTK_APP.with(|cell| {
                let Some(ref rc) = *cell.borrow() else {
                    return false;
                };
                let Ok(mut b) = rc.try_borrow_mut() else {
                    return true;
                };
                if let Some(t) = b.tabs.iter_mut().find(|t| t.id == tid) {
                    match t.vte() {
                        Some(v) if !t.exited && !t.saved.asleep => {
                            let cli = t.cli_hint().to_string();
                            Self::paste_and_schedule_enter(&tid, &cli, v, &text);
                        }
                        _ => t.typing_queue = None,
                    }
                }
                false
            });
            tries += 1;
            busy && tries < 50
        });
    }

    fn paste_and_schedule_enter(tid: &str, cli: &str, vte: &VteTerminal, clean: &str) {
        let (to_paste, needs_caption) = prepare_paste_text(cli, clean);
        vte.paste_text(&to_paste);
        if needs_caption {
            let tid_cap = tid.to_string();
            let mut tries = 0u32;
            timeout_add(SEND_ENTER_MS, move || {
                let busy = GTK_APP.with(|cell| {
                    let Some(ref rc) = *cell.borrow() else {
                        return false;
                    };
                    let Ok(mut b) = rc.try_borrow_mut() else {
                        return true;
                    };
                    if let Some(t) = b.tabs.iter_mut().find(|t| t.id == tid_cap) {
                        if t.exited || t.saved.asleep {
                            t.typing_queue = None;
                            return false;
                        }
                        if let Some(v) = t.vte() {
                            v.paste_text(&format!(" {AGY_MEDIA_CAPTION}"));
                            Self::schedule_tab_enter(tid_cap.clone());
                        } else {
                            t.typing_queue = None;
                        }
                    }
                    false
                });
                tries += 1;
                busy && tries < 50
            });
        } else {
            Self::schedule_tab_enter(tid.to_string());
        }
    }

    fn schedule_tab_enter(tid: String) {
        let mut tries = 0u32;
        timeout_add(SEND_ENTER_MS, move || {
            let busy = GTK_APP.with(|cell| {
                let Some(ref rc) = *cell.borrow() else {
                    return false;
                };
                let Ok(mut b) = rc.try_borrow_mut() else {
                    return true;
                };
                if let Some(t) = b.tabs.iter_mut().find(|t| t.id == tid) {
                    if t.exited || t.saved.asleep || t.vte().is_none() {
                        t.typing_queue = None;
                        return false;
                    }
                    t.vte().unwrap().feed_child(b"\r");
                    if let Some(next) = t.typing_queue.as_mut().and_then(|q| q.pop_front()) {
                        let cli = t.cli_hint().to_string();
                        Self::paste_and_schedule_enter(&tid, &cli, t.vte().unwrap(), &next);
                    } else {
                        t.typing_queue = None;
                    }
                }
                false
            });
            tries += 1;
            busy && tries < 50
        });
    }
}

/// The name of an account or a model: nothing a command line could trip over.
fn plain_name(s: &str) -> bool {
    s.len() <= 80 && !s.starts_with('-') && s.chars().all(|c| c.is_alphanumeric() || " ._-()[]/".contains(c))
}

fn validate_remote_settings_patch(m: &Map<String, Value>) -> bool {
    m.iter().all(|(k, v)| match k.as_str() {
        "ai_use_tmux" | "ai_claude_bypass" | "ai_fresh_on_restore" | "uploads_auto_clean" | "ai_notify" | "ai_sleep_on_pressure" | "update_check" | "chat_computers"
        | "kb_on" | "kb_ai" | "kb_tidy" => v.is_boolean(),
        // the server lets these two in only from this computer (`HERE_ONLY`)
        "remote_files" | "remote_desk" => v.is_boolean(),
        "ai_notify_urgency" => v.as_str().is_some_and(|s| ["low", "normal", "critical"].contains(&s)),
        "kb_ai_account" | "kb_tidy_account" => v.as_str().is_some_and(|s| {
            let (cli, name) = s.split_once(':').unwrap_or((s, ""));
            ["claude", "codex", "agy"].contains(&cli) && plain_name(name) && s.contains(':') != name.is_empty()
        }),
        "kb_ai_model" | "kb_tidy_model" | "kb_tidy_big" => v.as_str().is_some_and(|s| !s.is_empty() && plain_name(s)),
        "update_channel" => v
            .as_str()
            .is_some_and(|s| s == "stable" || s == "develop" || s == "python"),
        "uploads_keep_days" => v
            .as_u64()
            .is_some_and(|n| (1..=3650).contains(&n)),
        _ => false,
    })
}

/// The `days` of an uploads-clean request: a whole number, 1..3650
/// (Python `_keep_days_ok`). The page sends `{"days": n}`.
fn clean_days_of(body: &Value) -> Option<u64> {
    body.get("days")
        .and_then(|v| v.as_u64())
        .filter(|n| (1..=3650).contains(n))
}

/// Clean the uploads folder and answer like Python's `_remote_admin`:
/// `{"deleted": {files, bytes, days}, "uploads": {bytes, files, days}}`.
fn uploads_clean_reply(dir: &std::path::Path, days: u64) -> Value {
    let (files, bytes, gone_days) = uploads_clean(dir, days);
    let (left_files, left_bytes) = upload_stats(dir);
    let left_days = fs::read_dir(dir)
        .map(|rd| rd.flatten().filter(|e| e.path().is_dir()).count())
        .unwrap_or(0);
    json!({
        "deleted": { "files": files, "bytes": bytes, "days": gone_days },
        "uploads": { "bytes": left_bytes, "files": left_files, "days": left_days },
    })
}

fn upload_stats(dir: &std::path::Path) -> (u64, u64) {
    fn walk(p: &std::path::Path, files: &mut u64, bytes: &mut u64) {
        let Ok(rd) = fs::read_dir(p) else {
            return;
        };
        for entry in rd.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, files, bytes);
            } else if let Ok(meta) = entry.metadata() {
                *files += 1;
                *bytes += meta.len();
            }
        }
    }
    let mut files = 0u64;
    let mut bytes = 0u64;
    walk(dir, &mut files, &mut bytes);
    (files, bytes)
}

/// After the main loop: free the app now, while thread-locals still work.
/// Left to exit, it is freed while they are torn down, and each terminal
/// it frees calls back into them.
pub fn release_app() {
    crate::chrome::begin_quit();
    let app = GTK_APP.with(|c| c.borrow_mut().take());
    drop(app);
}

pub fn touch_hooks_dir() {
    let dir = hooks_dir();
    let _ = fs::create_dir_all(&dir);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    }
}

/// Strip parent tmux socket vars from child tabs so launching Tabit from
/// inside tmux never causes nested-tmux refusal on attach or hook lookups.
/// What an AI tab needs for passwords to come to Tabit Chat: the helper as
/// `SSH_ASKPASS` and `SUDO_ASKPASS`, and the 127.0.0.1 port it asks on.
/// Nothing forces it: a command with a terminal still asks there.
fn askpass_env(port: Option<u16>) -> Vec<(String, String)> {
    let helper = share_dir().join("sudo_askpass");
    let Some(port) = port.filter(|_| helper.is_file()) else {
        return Vec::new();
    };
    let h = helper.display().to_string();
    vec![
        ("SSH_ASKPASS".into(), h.clone()),
        ("SUDO_ASKPASS".into(), h),
        ("TABIT_ASKPASS_PORT".into(), port.to_string()),
    ]
}

/// The same in tabit's tmux server, when it runs (else the first session
/// starts it with this launch's environment).
/// With none (Remote off): the old ones are taken away, so no tab asks a
/// port tabit no longer listens on.
fn set_tmux_env(vars: &[(String, String)]) {
    // said once: a start with 30 AI tabs would run tmux 30 times for the
    // same words. A tmux server started again later gets them from the
    // launch that starts it.
    static LAST: Mutex<Option<Vec<(String, String)>>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.as_deref() == Some(vars) {
        return;
    }
    *last = Some(vars.to_vec());
    let mut cmd = std::process::Command::new("tmux");
    cmd.args(crate::session::TMUX_AI_SOCKET);
    if vars.is_empty() {
        for (i, k) in ["SSH_ASKPASS", "SUDO_ASKPASS", "TABIT_ASKPASS_PORT"].iter().enumerate() {
            if i > 0 {
                cmd.arg(";");
            }
            cmd.args(["set-environment", "-gu", k]);
        }
    }
    for (i, (k, v)) in vars.iter().enumerate() {
        if i > 0 {
            cmd.arg(";");
        }
        cmd.args(["set-environment", "-g", k, v]);
    }
    let _ = cmd.env_remove("TMUX").stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
}

fn sanitize_child_env(vars: impl IntoIterator<Item = (String, String)>) -> Vec<String> {
    vars.into_iter()
        .filter(|(k, _)| k != "TMUX" && k != "TMUX_PANE")
        .map(|(k, v)| format!("{k}={v}"))
        .collect()
}

/// Start tabit again in place. After an update the running file is gone
/// ("/proc/self/exe" ends in " (deleted)"), so the installed
/// ~/.local/bin/tabit comes first. The instance lock is closed on exec.
/// It keeps this launch's arguments, as Python's `os.execv` does. Returns
/// only when it did not restart, with the reason.
pub fn restart_self() -> std::io::Error {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let installed = home.join(".local/bin/tabit");
    let exe = if installed.is_file() {
        installed
    } else {
        match std::env::current_exe() {
            Ok(p) => p,
            Err(e) => return e,
        }
    };
    // on a Mac ~/.local/bin/tabit is a link into tabit.app: only by its real
    // path does the program keep the app's name and picture
    #[cfg(target_os = "macos")]
    let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    std::process::Command::new(&exe)
        .args(std::env::args_os().skip(1))
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .exec()
}

/// Python `_restart_self` when exec fails: still running, so undo the
/// half quit (start Remote again, which `on_quit` stopped) and say why.
fn restart_failed(err: std::io::Error) {
    eprintln!("[tabit] restart failed: {err}");
    if let Some(rc) = crate::chrome::app_rc() {
        if let Ok(mut app) = rc.try_borrow_mut() {
            if !app.no_remote && app.server.is_none() {
                app.sync_server();
            }
            app.log_kept = true;
            app.log_resume_all();
        }
    }
    tabit_vte::gtk::show_message(
        main_window().unwrap_or(ptr::null_mut()),
        tabit_vte::gtk::GTK_MESSAGE_ERROR,
        tr("Could not restart tabit"),
        Some(&err.to_string()),
    );
}

/// Prompt for unsaved notes, flush state, and re-exec the updated binary.
pub(crate) fn confirm_and_restart() {
    if let Some(rc) = crate::chrome::app_rc() {
        if !TabitApp::confirm_all_notes(&rc) {
            return;
        }
        if let Ok(mut app) = rc.try_borrow_mut() {
            app.on_quit();
        }
    }
    restart_failed(restart_self());
}


/// Enter in any of these boxes presses the dialog's OK, as in Python's dialogs.
/// After an update: save the tabs and start again, unless a note was
/// changed meanwhile; then say so and leave the restart to the user.
fn restart_when_safe(state: &Arc<Mutex<Option<Value>>>) {
    let unsaved = GTK_APP.with(|cell| {
        let b = cell.borrow();
        let Some(rc) = b.as_ref() else {
            return Vec::new();
        };
        let Ok(mut app) = rc.try_borrow_mut() else {
            return vec!["(tabit is busy)".to_string()];
        };
        let unsaved = app.unsaved_notes();
        if unsaved.is_empty() {
            app.on_quit();
        }
        unsaved
    });
    if !unsaved.is_empty() {
        if let Some(Value::Object(m)) = state.lock().unwrap().as_mut() {
            if let Some(a) = m.get_mut("log").and_then(|v| v.as_array_mut()) {
                a.push(json!(format!(
                    "Installed. Not restarted: {} has unsaved changes. Save it, then restart tabit.",
                    unsaved.join(", ")
                )));
            }
        }
        return;
    }
    restart_failed(restart_self());
}


/// One tab as it is saved: a note's Preview state (`preview`, when it
/// is a loaded note pane), and the folder from `chrome::cwd_to_save`.
/// Gives it with whether the tab still wants its folder.
fn saved_with_live(saved: &SavedTab, preview: Option<bool>, live: Option<&str>, wanted: Option<&str>, home: &str) -> (SavedTab, bool) {
    let mut s = saved.clone();
    if let Some(on) = preview {
        s.preview = on;
    }
    if s.is_note() {
        return (s, false);
    }
    let (cwd, still) = crate::chrome::cwd_to_save(&s.cwd, live, wanted, home);
    s.cwd = cwd;
    (s, still)
}

pub(crate) fn tabs_to_save<'a>(tabs: impl Iterator<Item = (&'a SavedTab, bool)>) -> Vec<SavedTab> {
    tabs.filter_map(|(saved, exited)| {
        if exited && !saved.asleep && !saved.is_ai() {
            return None;
        }
        let mut s = saved.clone();
        s.set_exited_flag(exited);
        Some(s)
    })
    .collect()
}

/// Whether a tab shows under the filter (`filter` in lower case).
fn matches_filter(saved: &SavedTab, filter: &str) -> bool {
    filter.is_empty()
        || saved.label.to_ascii_lowercase().contains(filter)
        || crate::chrome::shown_sub(saved).to_ascii_lowercase().contains(filter)
}

/// The name a row shows: a note with unsaved changes keeps its " *".
fn shown_tab_name(name: &str, dirty: bool) -> String {
    if dirty {
        format!("{name} *")
    } else {
        name.to_string()
    }
}

/// How many closed tabs Reopen closed tab can go back.
const CLOSED_KEPT: usize = 10;

const GDK_KEY_F2: u32 = 0xffbf;

/// What to ask before a tab closes, and the button that does it. None:
/// nothing would be lost.
fn close_question(name: &str, live_ai: bool, status: &str, last: bool, served: bool) -> Option<(String, &'static str)> {
    let busy = match status {
        "working" if live_ai => Some("is still working"),
        "blocked" if live_ai => Some("waits for your answer"),
        "background" if live_ai => Some("still has work in the background"),
        _ => None,
    };
    let quits = if served { "This is the last tab: tabit quits too, and the phone loses its page." } else { "This is the last tab: tabit quits too." };
    match (busy, last) {
        (Some(b), false) => Some((format!("\u{201c}{name}\u{201d} {b}. Close it?\nIt stops in the middle. The conversation is kept."), tr("Close tab"))),
        (Some(b), true) => Some((format!("\u{201c}{name}\u{201d} {b}. Close it?\nIt stops in the middle. The conversation is kept.\n\n{quits}"), tr("Close and quit"))),
        (None, true) => Some((format!("Close \u{201c}{name}\u{201d} and quit tabit?\n{quits}"), tr("Close and quit"))),
        (None, false) => None,
    }
}

/// What a key does to a selected group header.
#[derive(Debug, PartialEq, Eq)]
enum HeaderAct {
    Fold,
    Rename,
    Move(isize),
    /// taken, and nothing done (a header is no tab to close)
    Nothing,
    /// not taken: the key goes on to the widget
    Pass,
}

/// Python, with a header selected: Space or Enter folds it while the list
/// has the keyboard (not in the rename box, the filter or a terminal);
/// F2 renames the group; the fold key folds it; the move keys move the
/// whole group; Close does nothing; Ungroup is not for a header.
fn header_action(act: Option<&str>, kv: u32, state: u32, list_keys: bool) -> Option<HeaderAct> {
    const SPACE: u32 = 0x20;
    const RETURN: u32 = 0xff0d;
    const KP_ENTER: u32 = 0xff8d;
    let plain = state & (GDK_CONTROL_MASK | tabit_vte::gtk::GDK_MOD1_MASK) == 0;
    if list_keys && plain && matches!(kv, SPACE | RETURN | KP_ENTER) {
        return Some(HeaderAct::Fold);
    }
    Some(match act? {
        "rename_session" => HeaderAct::Rename,
        "toggle_group_collapse" => HeaderAct::Fold,
        "move_tab_up" | "move_group_up" => HeaderAct::Move(-1),
        "move_tab_down" | "move_group_down" => HeaderAct::Move(1),
        "close_session" => HeaderAct::Nothing,
        "ungroup_session" => HeaderAct::Pass,
        _ => return None,
    })
}

/// What follows a tab's close (Python `_close_session`).
#[derive(Debug, PartialEq, Eq)]
enum AfterClose {
    /// no tab left: tabit quits
    Quit,
    /// show the tab now at this place; true: select its row too
    Show(usize, bool),
    /// another tab was selected: it stays
    Keep,
}

/// `left`: tabs after the close; `pos`: where the closed one was. The
/// next tab takes its place, the last one when it was last. A selected
/// group header stays selected.
fn after_close(left: usize, pos: usize, was_selected: bool, was_shown: bool, header_selected: bool) -> AfterClose {
    if left == 0 {
        AfterClose::Quit
    } else if was_selected || was_shown {
        AfterClose::Show(pos.min(left - 1), !header_selected)
    } else {
        AfterClose::Keep
    }
}

/// Python `_died_young`: a restored tab whose program ended with an error
/// within 5 s (its folder or program gone, a device unplugged) never ran,
/// so it stays in sessions.json. A new tab that ends at once is not this:
/// it would run again at every start.
/// A restored exited AI tab's line (Python `_ai_mark_exited`).
const EXITED_NOTE: &str = "exited: right-click -> Resume tab (or Resume tab in Chat) to continue";
/// An asleep AI tab's line (Python `_ai_mark_asleep`).
const ASLEEP_NOTE: &str = "asleep to free memory: open this tab to wake it";

/// A dim `[tabit] …` line fed into a tab's terminal (never typed to its
/// program); `lead` starts it on a line of its own.
fn dim_note(text: &str, lead: bool) -> Vec<u8> {
    let mut out = Vec::new();
    if lead {
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"\x1b[2m[tabit] ");
    out.extend_from_slice(text.as_bytes());
    out.extend_from_slice(b"\x1b[0m\r\n");
    out
}

/// A wake of a tab asleep whose program still runs (it was just put to
/// sleep) waits for child-exited: a second program would start beside it.
fn wake_waits(asleep: bool, child_alive: bool) -> bool {
    asleep && child_alive
}

/// SIGHUP to a tab's program and its process group (the shell and the
/// AI both; Python `os.killpg(row.pid, SIGHUP)`). False when it has no
/// known process.
fn stop_child(t: &TabEntry) -> bool {
    let pid = match &t.content {
        Some(TabContent::Terminal(tp)) => tp.child_pid.get(),
        _ => 0,
    };
    if pid <= 0 || !t.child_alive {
        return false;
    }
    unsafe {
        if libc::killpg(pid, libc::SIGHUP) != 0 {
            libc::kill(pid, libc::SIGHUP);
        }
    }
    true
}

fn died_young(restored: bool, status: i32, age: std::time::Duration) -> bool {
    restored && status != 0 && age < std::time::Duration::from_secs(5)
}

/// Move the last item to just after `anchor` (a new tab under the focused
/// one); with no anchor, or the anchor already last, it stays at the end.
fn move_last_after<T>(v: &mut Vec<T>, anchor: Option<usize>) {
    if let Some(i) = anchor {
        if i + 1 < v.len().saturating_sub(1) {
            let last = v.pop().expect("not empty");
            v.insert(i + 1, last);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Both ways of an account switch (`ai_switch_account`): the command it
    /// starts runs the login's own program (or plain `claude` for Default),
    /// the tmux name carries the login, and the saved command still tells
    /// which login the tab is on, so the next switch starts from it.
    #[test]
    fn an_account_switch_runs_the_logins_program_under_its_own_tmux_name() {
        use crate::ai_launch::{ai_launch_pair, ai_tmux_session, ai_tmux_unwrap, AiOpts, AiTokens, LaunchEnv};
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("tabit-switch-{}-{}", std::process::id(), generate_tab_id())).join("claude-accounts");
        let bin = root.join("work").join("bin");
        fs::create_dir_all(&bin).unwrap();
        fs::write(bin.join("claude"), "#!/bin/sh\n").unwrap();
        fs::set_permissions(bin.join("claude"), fs::Permissions::from_mode(0o755)).unwrap();
        let tokens = AiTokens { hooks_file: "/h/claude-hooks.json".into(), notify_file: "/h/n.sh".into() };
        let env = LaunchEnv { entries: &[], tokens: &tokens, scopes: false, conf: None };
        let (path, sid) = ("/home/u/execc100", "4ecb7095-b9f2-4c3a-8086-d2d81f5c2acf");
        let opts = AiOpts { bypass: true, model: "fable".into(), effort: "high".into() };
        // every program word of the command that runs in tmux
        let progs = |argv: &[String]| -> Vec<String> {
            let (inner, _) = ai_tmux_unwrap(argv);
            crate::session::shlex_split(&inner[2]).unwrap().into_iter().filter(|w| w.ends_with("claude")).collect()
        };
        let switch = |cli: &str, acct: &str| {
            let req = account_switch_req(cli.to_string(), path.into(), opts.clone(), true, true, sid.into(), acct);
            ai_launch_pair(&req, &env)
        };

        // Default -> work
        let wrapper = ai_account_cli(&root, "claude", "work").unwrap();
        let (launch, stored, _) = switch(&wrapper, "work");
        let name = ai_tmux_unwrap(&launch).1.unwrap();
        assert_eq!(name, format!("{}-4ecb7095", ai_tmux_session(&wrapper, path, false, Some("work"))));
        assert!(name.starts_with("ai-claude-work-execc100-"), "{name}");
        assert_eq!(ai_tmux_unwrap(&stored).1.as_deref(), Some(name.as_str()));
        assert!(!progs(&launch).is_empty() && progs(&launch).iter().all(|p| *p == wrapper), "{:?}", progs(&launch));
        assert!(ai_tmux_unwrap(&launch).0[2].contains(&format!("{wrapper} --resume {sid}")));
        let info = parse_ai_cmd(&stored).unwrap();
        assert_eq!(ai_account_of_in(&root, &info.cli).as_deref(), Some("work"));
        assert_eq!((info.model.as_str(), info.effort.as_str(), info.bypass), ("fable", "high", true));

        // work -> Default
        let (launch2, stored2, _) = switch("claude", "");
        let name2 = ai_tmux_unwrap(&launch2).1.unwrap();
        assert_eq!(name2, format!("{}-4ecb7095", ai_tmux_session("claude", path, false, None)));
        assert!(name2.starts_with("ai-claude-execc100-") && name2 != name, "{name2}");
        assert!(progs(&launch2).iter().all(|p| p == "claude"), "{:?}", progs(&launch2));
        assert_eq!(ai_account_of_in(&root, &parse_ai_cmd(&stored2).unwrap().cli), None);

        // a conversation that never spoke starts afresh with its own id
        let req = account_switch_req(wrapper.clone(), path.into(), opts.clone(), true, false, sid.into(), "work");
        let (launch3, _, _) = ai_launch_pair(&req, &env);
        assert!(ai_tmux_unwrap(&launch3).0[2].contains(&format!("{wrapper} --session-id {sid}")));
        assert!(ai_tmux_unwrap(&launch3).1.unwrap().starts_with("ai-claude-work-execc100-"));
        let _ = fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn ai_icons_and_path_lookup() {
        let plain = SavedTab::from_json_value(&json!({ "icon": crate::ai_launch::ICON_AI, "argv": ["claude"] })).unwrap();
        assert!(plain.is_ai());
        let d = std::env::temp_dir().join(format!("tabit-path-{}-{}", std::process::id(), generate_tab_id()));
        fs::create_dir_all(&d).unwrap();
        let exe = d.join("fakecli");
        fs::write(&exe, "#!/bin/sh\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o644)).unwrap();
        let path = std::ffi::OsString::from(format!("/nonexistent:{}", d.display()));
        assert!(!on_path_in("fakecli", &path), "not executable");
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(on_path_in("fakecli", &path));
        assert!(!on_path_in("othercli", &path));
        assert!(on_path_in(&exe.to_string_lossy(), std::ffi::OsStr::new("")));
        assert!(!on_path_in("", &path));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn saved_ai_commands_read_back_and_restore() {
        use crate::ai_launch::{ai_argv, ai_tmux_unwrap, ai_tmux_wrap_with, AiOpts, AiTokens};
        const SID: &str = "0f0e0d0c-1111-2222-3333-444455556666";
        let t = AiTokens { hooks_file: "/h/claude-hooks.json".into(), notify_file: "/h/n.sh".into() };
        let o = AiOpts { bypass: true, model: "opus".into(), effort: "high".into() };
        let cli = "/s/claude-accounts/work/bin/claude";
        let tries = vec![format!("--resume {SID}")];
        let inner = ai_argv(cli, "/w", &tries, &o, &t);
        let wrapped = ai_tmux_wrap_with(&inner, "ai-claude-work-w-abc123", false, None);
        // what it writes reads back the same, wrapped or not
        for argv in [&inner, &wrapped] {
            let info = parse_ai_cmd(argv).unwrap();
            assert_eq!((info.cli.as_str(), info.model.as_str(), info.effort.as_str(), info.bypass), (cli, "opus", "high", true));
        }
        // a restore builds the wrapper again around the same command
        let (back, sess) = ai_tmux_unwrap(&restore_ai_argv(&wrapped, "/w", false));
        assert_eq!((back, sess.as_deref()), (inner.clone(), Some("ai-claude-work-w-abc123")));
        // the one-time move from the global switch strips the tries
        let (fresh, _) = ai_tmux_unwrap(&restore_ai_argv(&wrapped, "/w", true));
        assert!(!fresh[2].contains(SID), "{}", fresh[2]);
        assert!(fresh[2].starts_with("cd /w || exit 1; exec /s/claude-accounts/work/bin/claude"));
        // a plain command is run as saved
        assert_eq!(restore_ai_argv(&inner, "/w", false), inner);
        // an older Rust tab saved as a bare command gets Python's form
        let bare: Vec<String> = vec!["claude".into(), "--resume".into(), SID.into()];
        let py = restore_ai_argv(&bare, "/my w", false);
        assert_eq!(py[2], format!("cd '/my w' || exit 1; exec claude --resume {SID}"));
        assert_eq!(crate::ai_launch::ai_cli_path_of(&py), Some(("claude".into(), "/my w".into())));
    }

    #[test]
    fn new_tab_request_is_checked_like_python() {
        let used: HashSet<String> = ["teal".to_string()].into();
        let known = |c: &str| matches!(c, "teal" | "red");
        let chk = |b: Value| check_new_body(&b, &used, &known);
        let ok = chk(json!({"kind": "ai", "cli": "claude", "account": "work", "resume": "0f0e0d0c-1111-2222-3333-444455556666", "model": "opus", "effort": "high"})).unwrap();
        assert_eq!(ok.account, "work");
        assert_eq!(ok.model, "opus");
        assert_eq!(chk(json!({"kind": "ai", "cli": "agy", "account": "x"})).unwrap().account, "");
        let err = |b: Value| chk(b).unwrap_err();
        assert_eq!(err(json!({"kind": "ai", "cli": "vim"})).1["error"], "pick an AI from tabit's list");
        assert_eq!(err(json!({"kind": "ai", "cli": "claude", "resume": "nope"})).1["error"], "resume is a session id");
        assert_eq!(err(json!({"kind": "ai", "cli": "claude", "model": "a b"})).1["error"], "model and effort are names");
        assert_eq!(err(json!({"kind": "ai", "cli": "grok", "model": "m"})).1["error"], "a grok tab's model is set in the tab");
        assert_eq!(err(json!({"kind": "shell", "group": "teal", "group_name": "Ops"})).0, 409);
        assert_eq!(err(json!({"kind": "shell", "group": "blue", "group_name": "Ops"})).1["error"], "unknown group colour");
        assert_eq!(err(json!({"kind": "shell", "group": 3})).1["error"], "unknown group colour");
        assert_eq!(err(json!({"kind": "shell", "group_name": "x".repeat(41)})).0, 400);
        assert_eq!(err(json!({"kind": "shell", "name": "n".repeat(81)})).0, 400);
        assert!(chk(json!({"kind": "shell", "group": "red", "group_name": "Ops"})).is_ok());
        assert!(chk(json!({"kind": "shell", "group": "teal"})).is_ok());
    }

    #[test]
    fn sleep_rule_never_takes_shown_busy_or_stopped_tabs() {
        let ok = SleepFacts { is_ai: true, running: true, status: "idle", shown: false };
        assert!(may_sleep(&ok));
        assert!(may_sleep(&SleepFacts { status: "ready", ..ok }));
        for st in ["working", "blocked", "background", "unknown", "asleep", "exited", ""] {
            assert!(!may_sleep(&SleepFacts { status: st, ..ok }), "{st}");
        }
        assert!(!may_sleep(&SleepFacts { shown: true, ..ok }));
        assert!(!may_sleep(&SleepFacts { running: false, ..ok }));
        assert!(!may_sleep(&SleepFacts { is_ai: false, ..ok }));
    }

    #[test]
    fn chat_sees_asleep_and_waking_tabs_as_unknown() {
        assert_eq!(hook_status(true, false, false, "idle"), "exited");
        assert_eq!(hook_status(false, true, false, "asleep"), "unknown");
        assert_eq!(hook_status(false, false, true, "idle"), "unknown");
        assert_eq!(hook_status(false, false, true, "working"), "working");
        assert_eq!(hook_status(false, false, false, "background"), "background");
        assert_eq!(hook_status(false, false, false, ""), "unknown");
        assert!(held_lines_may_go(true, "idle"));
        assert!(held_lines_may_go(true, "unknown"));
        assert!(!held_lines_may_go(true, "working"));
        assert!(!held_lines_may_go(true, "blocked"));
        assert!(!held_lines_may_go(false, "idle"));
    }

    #[test]
    fn bg_menu_labels_follow_python() {
        let srv = json!({"id": "b1", "type": "shell", "description": "npm run dev", "stoppable": true, "server": true, "ports": [3000, 8080], "label": "shell: npm run dev (b1)"});
        assert_eq!(bg_menu_label(&srv), "Stop · server :3000,:8080 · npm run dev");
        let sh = json!({"id": "b2", "type": "shell", "command": "x".repeat(60), "stoppable": true});
        assert_eq!(bg_menu_label(&sh), format!("Stop · shell · {}…", "x".repeat(54)));
        let agent = json!({"id": "a1", "type": "agent", "description": "explore", "stoppable": false, "label": "agent: explore (a1)"});
        assert_eq!(bg_menu_label(&agent), "agent: explore (a1)");
    }

    #[test]
    fn uploads_clean_reads_days_and_answers_like_python() {
        assert_eq!(clean_days_of(&json!({ "days": 7 })), Some(7));
        assert_eq!(clean_days_of(&json!({ "keep_days": 7 })), None);
        assert_eq!(clean_days_of(&json!({ "days": 0 })), None);
        assert_eq!(clean_days_of(&json!({ "days": 3651 })), None);
        assert_eq!(clean_days_of(&json!({ "days": 2.5 })), None);
        assert_eq!(clean_days_of(&json!({ "days": "7" })), None);
        assert_eq!(clean_days_of(&json!({ "days": true })), None);

        let dir = std::env::temp_dir().join(format!("tabit-up-{}-{}", std::process::id(), generate_tab_id()));
        fs::create_dir_all(dir.join("2026-12-13")).unwrap();
        fs::write(dir.join("2026-12-13/a.txt"), "hello").unwrap();
        let r = uploads_clean_reply(&dir, 30);
        assert_eq!(r["deleted"], json!({ "files": 0, "bytes": 0, "days": 0 }));
        assert_eq!(r["uploads"], json!({ "bytes": 5, "files": 1, "days": 1 }));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn remote_text_drops_c0_and_c1_controls() {
        assert_eq!(sanitize_remote_text("a\u{9b}31mb\x1bc\r\nd\re\tf").as_deref(), Some("a31mbc\nd\ne\tf"));
        assert_eq!(sanitize_remote_text("\u{85}\u{9f}"), None);
    }

    #[test]
    fn remote_settings_accept_the_three_channels() {
        let one = |v: Value| {
            let mut m = Map::new();
            m.insert("update_channel".into(), v);
            validate_remote_settings_patch(&m)
        };
        for ch in ["stable", "develop", "python"] {
            assert!(one(json!(ch)), "{ch}");
        }
        assert!(!one(json!("nightly")));
        assert!(!one(json!(true)));
    }

    #[test]
    fn remote_settings_cannot_lock_chat_out() {
        let patch = |pairs: &[(&str, Value)]| {
            let mut m = Map::new();
            for (k, v) in pairs {
                m.insert((*k).into(), v.clone());
            }
            validate_remote_settings_patch(&m)
        };
        assert!(patch(&[("ai_use_tmux", json!(true))]));
        for v in [json!(true), json!(false), json!("true"), json!(1)] {
            assert!(!patch(&[("remote_send", v.clone())]), "{v}");
            assert!(!patch(&[("ai_use_tmux", json!(true)), ("remote_enabled", v)]));
        }
        assert!(patch(&[("kb_on", json!(true)), ("kb_tidy", json!(false)), ("ai_notify_urgency", json!("low"))]));
        for who in ["claude", "claude:work", "codex:my account", "agy"] {
            assert!(patch(&[("kb_ai_account", json!(who)), ("kb_tidy_account", json!(who))]), "{who}");
        }
        for bad in ["", "sh", "claude:", "claude:a;b", "codex:$(x)", "claude:-x", "claude:a\nb"] {
            assert!(!patch(&[("kb_ai_account", json!(bad))]), "{bad}");
        }
        assert!(patch(&[("kb_tidy_big", json!("opus")), ("kb_tidy_model", json!("gpt-6-luna"))]));
        for bad in ["", "-c x", "a'b", "a\"b"] {
            assert!(!patch(&[("kb_tidy_big", json!(bad))]), "{bad}");
        }
        assert!(!patch(&[("kb_dir", json!("/etc"))]));
    }

    #[test]
    fn a_new_tab_goes_under_the_focused_one() {
        let mut v = vec!["a", "b", "c", "new"];
        move_last_after(&mut v, Some(0));
        assert_eq!(v, ["a", "new", "b", "c"]);
        let mut v = vec!["a", "b", "c", "new"];
        move_last_after(&mut v, Some(2));
        assert_eq!(v, ["a", "b", "c", "new"], "under the last one: stays last");
        let mut v = vec!["a", "new"];
        move_last_after(&mut v, None);
        assert_eq!(v, ["a", "new"], "nothing focused: at the end");
        let mut v = vec!["new"];
        move_last_after(&mut v, Some(0));
        assert_eq!(v, ["new"]);
    }

    #[test]
    fn update_check_reply_has_the_python_shape() {
        let rel = |tag: &str, name: &str| tabit_core::version::ReleaseInfo {
            tag_name: tag.into(),
            name: name.into(),
            draft: false,
            prerelease: false,
            tarball_url: String::new(),
            body: String::new(),
            assets: vec![],
        };
        let (code, v) = update_check_reply("2.5.0", "develop", Ok(Some((rel("v3.0.0-dev.1", "v3.0.0-dev.1 · Tofu"), None))));
        assert_eq!(code, 200);
        assert_eq!(v["current"], format!("v2.5.0 · {}", tabit_core::version::APP_CODENAME));
        assert_eq!(v["latest"], "v3.0.0-dev.1 · Tofu");
        assert_eq!(v["tag"], "v3.0.0-dev.1");
        assert_eq!(v["channel"], "develop");
        assert_eq!((v["newer"].as_bool(), v["downgrade"].as_bool(), v["can_switch"].as_bool()), (Some(true), Some(false), Some(true)));
        // the same version: nothing to switch to
        let (_, v) = update_check_reply("2.5.0", "stable", Ok(Some((rel("v2.5.0", ""), None))));
        assert_eq!(v["latest"], "v2.5.0");
        assert_eq!((v["newer"].as_bool(), v["downgrade"].as_bool(), v["can_switch"].as_bool()), (Some(false), Some(false), Some(false)));
        // an older release on the other channel is a switch (downgrade)
        let (_, v) = update_check_reply("3.0.0-dev.1", "Stable", Ok(Some((rel("v2.5.0", ""), None))));
        assert_eq!(v["channel"], "stable");
        assert_eq!((v["newer"].as_bool(), v["downgrade"].as_bool(), v["can_switch"].as_bool()), (Some(false), Some(true), Some(true)));
        // the Python channel (tabit 2) is a switch back
        let (_, v) = update_check_reply("3.0.3", "python", Ok(Some((rel("v2.5.0.2", ""), None))));
        assert_eq!(v["channel"], "python");
        assert_eq!((v["newer"].as_bool(), v["downgrade"].as_bool(), v["can_switch"].as_bool()), (Some(false), Some(true), Some(true)));
        // no release at all
        let (code, v) = update_check_reply("2.5.0", "develop", Ok(None));
        assert_eq!(code, 200);
        assert_eq!((v["tag"].as_str(), v["can_switch"].as_bool()), (Some(""), Some(false)));
        // GitHub not reachable
        let (code, v) = update_check_reply("2.5.0", "develop", Err("timeout".into()));
        assert_eq!(code, 502);
        assert_eq!(v["error"], "could not ask GitHub: timeout");
    }

    #[test]
    fn a_tab_is_saved_with_its_preview_and_live_folder() {
        let h = "/home/u";
        let note = SavedTab::from_json_value(&json!({ "argv": ["__tabit_note__", "/n/a.md"], "icon": "text-x-generic-symbolic", "cwd": "~" })).unwrap();
        let (s, _) = saved_with_live(&note, Some(true), None, None, h);
        assert!(s.preview && s.to_json_value()["preview"] == json!(true));
        let (s, _) = saved_with_live(&s, Some(false), None, None, h);
        assert!(!s.preview && s.to_json_value().get("preview").is_none());
        // a note pane not built yet keeps what was saved; a note has no folder
        let (s, _) = saved_with_live(&SavedTab { preview: true, ..note.clone() }, None, Some("/tmp"), None, h);
        assert!(s.preview);
        assert_eq!(s.cwd, "~");
        // a command tab (not a shell) saves the folder its process is in
        let cmd = SavedTab::from_json_value(&json!({ "argv": ["/bin/sh", "-c", "make watch"], "cwd": "~" })).unwrap();
        let (s, still) = saved_with_live(&cmd, None, Some("/w/proj"), None, h);
        assert_eq!((s.cwd.as_str(), still), ("/w/proj", false));
        // a folder not mounted stays while the tab sits in home
        let away = SavedTab { cwd: "/mnt/x".into(), ..cmd.clone() };
        let (s, still) = saved_with_live(&away, None, Some(h), Some("/mnt/x"), h);
        assert_eq!((s.cwd.as_str(), still), ("/mnt/x", true));
    }

    #[test]
    fn tabs_to_save_skips_exited_non_ai_tabs() {
        let mk = |label: &str, icon: &str, argv: &[&str], asleep: bool| {
            SavedTab::from_json_value(&json!({
                "label": label,
                "sub": "~",
                "icon": icon,
                "argv": argv,
                "cwd": "~",
                "asleep": asleep,
            }))
            .unwrap()
        };
        let sh_live = mk("sh1", "utilities-terminal-symbolic", &["/bin/bash"], false);
        let sh_dead = mk("sh2", "utilities-terminal-symbolic", &["/bin/bash"], false);
        let ai_dead = mk("claude", "tabit-ai", &["claude"], false);
        let ai_asleep = mk("claude", "tabit-ai", &["claude"], true);
        let mut sh_live = sh_live;
        sh_live.tg = Some("t1".into());
        let saved = tabs_to_save(
            [(&sh_live, false), (&sh_dead, true), (&ai_dead, true), (&ai_asleep, true)].into_iter(),
        );
        assert_eq!(saved.len(), 3);
        assert_eq!(saved[0].label, "sh1");
        assert!(saved[1].saved_exited());
        assert!(!saved[2].saved_exited());
    }

    #[test]
    fn a_restored_tab_that_fails_at_once_is_kept_to_try_again() {
        use std::time::Duration;
        assert!(died_young(true, 256, Duration::from_millis(300)));
        // a clean exit, an old tab, or a tab opened this run is not
        assert!(!died_young(true, 0, Duration::from_millis(300)));
        assert!(!died_young(true, 256, Duration::from_secs(6)));
        assert!(!died_young(false, 256, Duration::from_millis(300)));
        // saved as if it ran: live_saved_tabs passes `exited && !died_young`
        let sh = SavedTab::from_json_value(&json!({"label": "ssh", "sub": "", "icon": "network-server-symbolic", "argv": ["ssh", "lab"], "cwd": "~"})).unwrap();
        let (exited, young) = (true, true);
        assert_eq!(tabs_to_save([(&sh, exited && !young)].into_iter()).len(), 1);
        assert!(tabs_to_save([(&sh, exited)].into_iter()).is_empty());
    }

    #[test]
    fn a_renamed_dirty_note_keeps_its_mark() {
        assert_eq!(shown_tab_name("todo.md", true), "todo.md *");
        assert_eq!(shown_tab_name("todo.md", false), "todo.md");
    }

    #[test]
    fn closing_the_last_tab_quits_and_an_unselected_close_keeps_the_selection() {
        assert_eq!(after_close(0, 0, true, true, false), AfterClose::Quit);
        // the selected tab: the next one takes its place, the last when it was last
        assert_eq!(after_close(3, 1, true, true, false), AfterClose::Show(1, true));
        assert_eq!(after_close(3, 3, true, true, false), AfterClose::Show(2, true));
        // another tab: nothing moves
        assert_eq!(after_close(3, 0, false, false, false), AfterClose::Keep);
        // the shown tab under a selected header: the header stays selected
        assert_eq!(after_close(2, 0, false, true, true), AfterClose::Show(0, false));
    }

    #[test]
    fn closing_asks_only_when_something_would_be_lost() {
        assert_eq!(close_question("sh", false, "", false, true), None);
        assert_eq!(close_question("ai", true, "idle", false, true), None);
        // an exited AI tab's old status does not ask
        assert_eq!(close_question("ai", false, "working", false, true), None);
        for (st, say) in [("working", "is still working"), ("blocked", "waits for your answer"), ("background", "in the background")] {
            let (t, ok) = close_question("ai", true, st, false, true).unwrap();
            assert!(t.contains(say) && t.contains("conversation is kept") && !t.contains("last tab") && ok == "Close tab", "{t}");
        }
        let (t, ok) = close_question("sh", false, "", true, true).unwrap();
        assert!(t.contains("phone loses its page") && ok == "Close and quit");
        assert!(!close_question("sh", false, "", true, false).unwrap().0.contains("phone"));
    }

    #[test]
    fn a_selected_header_takes_its_keys_like_python() {
        use tabit_vte::gtk::GDK_MOD1_MASK;
        let a = |act, kv, state, list| header_action(act, kv, state, list);
        assert_eq!(a(None, 0x20, 0, true), Some(HeaderAct::Fold));
        assert_eq!(a(None, 0xff0d, 0, true), Some(HeaderAct::Fold));
        // Enter in the rename box or the filter, or Ctrl+Enter: not a fold
        assert_eq!(a(None, 0xff0d, 0, false), None);
        assert_eq!(a(None, 0xff0d, GDK_CONTROL_MASK, true), None);
        assert_eq!(a(Some("rename_session"), 0xffbf, 0, false), Some(HeaderAct::Rename));
        assert_eq!(a(Some("toggle_group_collapse"), 0x67, GDK_CONTROL_MASK | GDK_MOD1_MASK, false), Some(HeaderAct::Fold));
        assert_eq!(a(Some("move_tab_up"), 0, 0, false), Some(HeaderAct::Move(-1)));
        assert_eq!(a(Some("move_group_down"), 0, 0, false), Some(HeaderAct::Move(1)));
        assert_eq!(a(Some("close_session"), 0, 0, false), Some(HeaderAct::Nothing));
        assert_eq!(a(Some("ungroup_session"), 0, 0, false), Some(HeaderAct::Pass));
        assert_eq!(a(Some("new_shell"), 0, 0, true), None);
    }

    #[test]
    fn paste_guards_match_cli_quirks() {
        assert_eq!(prepare_paste_text("codex", "ask @beta"), ("ask @beta ".into(), false));
        assert_eq!(prepare_paste_text("grok", "ask @beta\n"), ("ask @beta ".into(), false));
        assert_eq!(prepare_paste_text("agy", "do not start a line with @."), ("do not start a line with @. ".into(), false));
        assert_eq!(prepare_paste_text("claude", "ask @beta"), ("ask @beta".into(), false));
        assert_eq!(prepare_paste_text("codex", "hello"), ("hello".into(), false));

        assert_eq!(prepare_paste_text("agy", "/home/u/doc.pdf"), ("/home/u/doc.pdf ".into(), false));
        assert_eq!(prepare_paste_text("claude", "/home/u/doc.pdf"), ("/home/u/doc.pdf".into(), false));
        assert_eq!(prepare_paste_text("agy", "/home/u/a.jpg"), ("/home/u/a.jpg ".into(), true));
        assert_eq!(prepare_paste_text("agy", "/home/u/a.jpg /home/u/b.png"), ("/home/u/a.jpg /home/u/b.png".into(), true));
        assert_eq!(prepare_paste_text("codex", "/home/u/a.jpg"), ("/home/u/a.jpg".into(), false));
        assert!(!agy_media_paths_only("/home/u/a.jpg check this"));
        assert!(!agy_media_paths_only("   "));
    }

    #[test]
    fn sanitize_child_env_strips_tmux_vars_for_all_tabs() {
        let envv = sanitize_child_env([
            ("PATH".into(), "/usr/bin".into()),
            ("TMUX".into(), "/tmp/tmux-1000/default,123,0".into()),
            ("TMUX_PANE".into(), "%42".into()),
            ("DISPLAY".into(), ":1".into()),
        ]);
        assert!(envv.contains(&"PATH=/usr/bin".to_string()));
        assert!(envv.contains(&"DISPLAY=:1".to_string()));
        assert!(!envv.iter().any(|e| e.starts_with("TMUX=") || e.starts_with("TMUX_PANE=")));
    }
}

#[cfg(test)]
mod phone_tests {
    use super::*;

    #[test]
    fn the_phone_presses_only_the_named_keys_digits_y_and_n() {
        // the [tabit] lines go into the terminal dim, each on its own line
        assert_eq!(dim_note("waking up", false), b"\x1b[2m[tabit] waking up\x1b[0m\r\n".to_vec());
        assert_eq!(dim_note(ASLEEP_NOTE, true), b"\r\n\x1b[2m[tabit] asleep to free memory: open this tab to wake it\x1b[0m\r\n".to_vec());
        assert!(EXITED_NOTE.starts_with("exited: right-click -> Resume tab"));
        // still on its way to sleep: the wake waits; ended or exited: now
        assert!(wake_waits(true, true));
        assert!(!wake_waits(true, false));
        assert!(!wake_waits(false, false));
        assert_eq!(remote_key_bytes("esc"), Some(&b"\x1b"[..]));
        // the mode-dependent ones have a real key too; the rest only bytes
        assert_eq!(remote_arrow_keyval("up"), Some(0xff52));
        assert_eq!(remote_arrow_keyval("end"), Some(0xff57));
        for k in ["enter", "esc", "tab", "ctrl-c", "1", "y"] {
            assert_eq!(remote_arrow_keyval(k), None, "{k}");
        }
        for k in ["up", "down", "left", "right", "pgup", "pgdn", "home", "end"] {
            assert!(remote_arrow_keyval(k).is_some() && remote_key_bytes(k).is_some(), "{k}");
        }
        assert_eq!(remote_key_bytes("pgdn"), Some(&b"\x1b[6~"[..]));
        for k in ["1", "5", "9", "y", "n"] {
            assert_eq!(remote_key_bytes(k), Some(k.as_bytes()));
        }
        for (k, b) in [("ctrl-a", 1), ("ctrl-c", 3), ("ctrl-d", 4), ("ctrl-l", 12), ("ctrl-r", 18), ("ctrl-u", 21), ("ctrl-z", 26)] {
            assert_eq!(remote_key_bytes(k), Some(&[b][..]), "{k}");
        }
        assert_eq!(remote_key_bytes("backtab"), Some(&b"\x1b[Z"[..]));
        for k in ["0", "x", "Y", "", "q", "\x1b", "ctrl-", "ctrl-1", "ctrl-X", "ctrl-ab"] {
            assert_eq!(remote_key_bytes(k), None, "{k:?}");
        }
    }

    #[test]
    fn typing_is_refused_into_notes_asleep_exited_and_unstarted_tabs() {
        assert_eq!(remote_tab_trouble(false, false, false, true), None);
        assert_eq!(remote_tab_trouble(true, false, false, false), Some("that is not a terminal tab"));
        assert!(remote_tab_trouble(false, true, false, false).unwrap().contains("asleep"));
        assert_eq!(remote_tab_trouble(false, false, true, true), Some("that tab has exited"));
        assert_eq!(remote_tab_trouble(false, false, false, false), Some("that is not a terminal tab"));
    }

    #[test]
    fn a_phone_rename_is_1_to_80_characters_and_a_note_drops_its_mark() {
        assert_eq!(clean_tab_name(Some(&json!("  work  ")), false).as_deref(), Some("work"));
        assert_eq!(clean_tab_name(Some(&json!("todo.md *")), true).as_deref(), Some("todo.md"));
        assert_eq!(clean_tab_name(Some(&json!("todo.md *")), false).as_deref(), Some("todo.md *"));
        // trimmed first, as Python: " *" is the name "*"
        assert_eq!(clean_tab_name(Some(&json!(" *")), true).as_deref(), Some("*"));
        assert_eq!(clean_tab_name(Some(&json!("   ")), false), None);
        assert_eq!(clean_tab_name(Some(&json!("é".repeat(80))), false).map(|s| s.chars().count()), Some(80));
        assert_eq!(clean_tab_name(Some(&json!("a".repeat(81))), false), None);
        assert_eq!(clean_tab_name(Some(&json!(5)), false), None);
        assert_eq!(clean_tab_name(None, false), None);
    }

    #[test]
    fn tab_types_for_the_phone_follow_the_icon() {
        let tab = |icon: &str, argv: Value| {
            SavedTab::from_json_value(&json!({ "label": "t", "icon": icon, "argv": argv })).unwrap()
        };
        assert_eq!(remote_tab_type(&tab("tabit-ai-tmux", json!(["claude"]))), "ai");
        assert_eq!(remote_tab_type(&tab("utilities-terminal-symbolic", json!(["bash"]))), "shell");
        assert_eq!(remote_tab_type(&tab("view-grid-symbolic", json!(["tmux", "attach", "-t", "w"]))), "tmux");
        assert_eq!(remote_tab_type(&tab("system-run-symbolic", json!(["/bin/sh", "-c", "top"]))), "command");
        assert_eq!(remote_tab_type(&tab("network-wired-symbolic", json!(["screen"]))), "serial");
        assert_eq!(remote_tab_type(&tab("network-transmit-receive-symbolic", json!(["ssh"]))), "connect");
        assert_eq!(remote_tab_type(&tab("tabit-connect-tmux", json!(["tmux"]))), "connect");
        assert_eq!(remote_tab_type(&tab("text-x-generic-symbolic", json!(["__tabit_note__", "/x"]))), "note");
        assert_eq!(remote_tab_type(&tab("weird-icon", json!(["x"]))), "other");
    }

    #[test]
    fn claude_box_text_is_what_follows_the_prompt_under_a_rule() {
        let screen = "● Done.\n────────\n❯ fix the bug\n  in main\n────────\n  ? for shortcuts\n\n";
        assert_eq!(claude_box_text(screen), "fix the bug\nin main");
        assert_eq!(claude_box_text("────\n❯ \n────\n"), "");
        // a menu's ❯ has no rule right above it
        assert_eq!(claude_box_text("Do it?\n❯ 1. Yes\n  2. No\n"), "");
        assert_eq!(claude_box_text(""), "");
        // a long name leaves one ─ at each end of the rule
        assert_eq!(claude_box_text("● Done.\n─ a long name … ─\n❯ fix the bug\n────────────\n  Opus\n"), "fix the bug");
    }

    #[test]
    fn the_box_is_emptied_only_when_idle_text_waits_in_it() {
        assert!(box_needs_clear(false, "old", "idle", 1.0));
        // a turn still running would be stopped by the Ctrl+C
        assert!(!box_needs_clear(true, "old", "idle", 1.0));
        assert!(!box_needs_clear(false, "", "idle", 1.0));
        // working soon after the Esc: a queued line was sent; long after:
        // the Esc did not stop it
        assert!(box_needs_clear(false, "old", "working", 2.0));
        assert!(!box_needs_clear(false, "old", "working", 9.0));
    }

    #[test]
    fn a_phone_update_is_refused_like_python() {
        let check = |can: bool| (200, json!({ "current": "v3.0.6", "can_switch": can }));
        let r = update_refusal(&check(false), || true).unwrap();
        assert_eq!(r.0, 409);
        assert_eq!(r.1["error"], "v3.0.6 matches the latest in this channel");
        let r = update_refusal(&check(true), || false).unwrap();
        assert_eq!((r.0, r.1["error"].as_str()), (409, Some("installing needs your password: update at the computer")));
        assert_eq!(update_refusal(&check(true), || true), None);
        // GitHub could not be asked: that answer, and no sudo asked
        let down = (502, json!({ "error": "could not ask GitHub: x" }));
        assert_eq!(update_refusal(&down, || panic!("sudo asked")), Some(down.clone()));
        // the latest already: sudo is not asked either
        assert!(update_refusal(&check(false), || panic!("sudo asked")).is_some());
    }
}
