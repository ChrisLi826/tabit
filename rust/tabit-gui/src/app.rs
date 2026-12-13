//! Main native GTK3 + VTE desktop application (`TabitApp`).

use crate::ai_monitor::{hooks_dir, AiTracker, PressureGuard};
use crate::bridge_impl::{GuiCommand, GtkTabitBridge};
use crate::note::NotePane;
use crate::session::{
    default_shell, detect_serial_ports, expand_tilde, generate_tab_id, has_ssh_tool,
    load_commands, load_saved_tabs, load_telegram_secrets, resolve_data_dir,
    resolve_tab_transcript, save_commands, spawn_argv_for, ssh_tool_dir, ssh_tool_envs,
    tmux_capture_pane, tmux_kill_session, write_saved_tabs, QuickCmd, SavedTab,
};
use crate::settings_dialog::{
    check_latest_for_channel, ensure_local_key_file, run_release_upgrade, show_settings_dialog,
    uploads_clean,
};
use crate::shortcuts::KeyMap;
use crate::theme::{all_group_colors, build_theme_css, get_theme, group_hex_map, group_label};
use libc::c_void;
use serde_json::{json, Map, Value};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::ptr;
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};
use tabit_core::agent_detect::ManifestStore;
use tabit_core::config::{config_dir, load_settings, save_settings, share_dir};
use tabit_server::bridge::TabitBridge;
use tabit_server::tailscale;
use tabit_server::telegram::TelegramClient;
use tabit_server::{AppRouter, ChatService, MirrorPoller, ServerConfig, TabitServer};
use tabit_vte::events::{connect_event, connect_int, connect_ptr, connect_void, timeout_add};
use tabit_vte::gtk::{
    add_class, container_clear, cstr, event_button, event_key, g_object_ref_sink,
    gtk_box_new, gtk_box_pack_end, gtk_box_pack_start, gtk_button_new_with_label,
    gtk_combo_box_get_active_id, gtk_combo_box_set_active_id, gtk_combo_box_text_append,
    gtk_combo_box_text_new, gtk_container_add, gtk_dialog_add_button, gtk_dialog_get_content_area,
    gtk_dialog_new, gtk_dialog_run, gtk_entry_get_text, gtk_entry_new,
    gtk_entry_set_placeholder_text, gtk_entry_set_text, gtk_frame_new, gtk_frame_set_shadow_type,
    gtk_label_new, gtk_label_set_ellipsize, gtk_label_set_text, gtk_label_set_xalign,
    gtk_list_box_new, gtk_list_box_row_new, gtk_list_box_row_set_selectable,
    gtk_list_box_select_row, gtk_main_quit, gtk_menu_item_new_with_label, gtk_menu_new,
    gtk_menu_popup_at_pointer, gtk_menu_shell_append, gtk_notebook_append_page,
    gtk_notebook_get_current_page, gtk_notebook_new, gtk_paned_get_position, gtk_paned_new,
    gtk_paned_pack1, gtk_paned_pack2, gtk_paned_set_position, gtk_scrolled_window_new,
    gtk_scrolled_window_set_policy, gtk_separator_menu_item_new, gtk_widget_destroy,
    gtk_widget_get_parent, gtk_widget_grab_focus, gtk_widget_hide, gtk_widget_set_can_focus,
    gtk_widget_set_hexpand, gtk_widget_set_no_show_all, gtk_widget_set_size_request,
    gtk_widget_set_vexpand, gtk_widget_show, gtk_widget_show_all, gtk_window_new, gtk_window_present, gtk_window_set_default_size, gtk_window_set_icon,
    gtk_window_set_modal, gtk_window_set_position, gtk_window_set_title,
    gtk_window_set_transient_for, pixbuf_from_svg, ptr_to_string, remove_class, GDK_CONTROL_MASK,
    GTK_ORIENTATION_HORIZONTAL, GTK_ORIENTATION_VERTICAL, GTK_POLICY_AUTOMATIC,
    GTK_POLICY_NEVER, GTK_RESPONSE_CANCEL, GTK_RESPONSE_OK, GTK_SHADOW_NONE,
    GTK_WIN_POS_CENTER_ON_PARENT,
};
use tabit_vte::{scrollback_lines_for_argv, TerminalPane};

thread_local! {
    static GTK_APP: RefCell<Option<Rc<RefCell<TabitApp>>>> = const { RefCell::new(None) };
}

fn manifests() -> &'static ManifestStore {
    static STORE: OnceLock<ManifestStore> = OnceLock::new();
    STORE.get_or_init(|| {
        let dir = resolve_data_dir().join("agent-detection");
        ManifestStore::load(Some(&dir), None)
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
}

impl TabEntry {
    fn cli_hint(&self) -> &str {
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
    pub content_paned: *mut c_void,
    pub left_frame: *mut c_void,
    pub right_frame: *mut c_void,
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
    pub active_left: Option<String>,
    pub active_right: Option<String>,
    pub split_on: bool,
    pub focus_pane: &'static str,
    pub sessions_unreadable: bool,
    pub filter_text: String,
    pub pressure_guard: PressureGuard,
    pub server: Option<TabitServer>,
    pub mirror_poller: Option<MirrorPoller>,
    pub chat_service: Option<Arc<ChatService>>,
    pub bridge: Option<Arc<dyn TabitBridge>>,
    pub tailscale_published: bool,
    pub update_state: Arc<Mutex<Option<Value>>>,
    pub no_remote: bool,
    pub data_dir: PathBuf,
    pub cfg_dir: PathBuf,
    pub server_owner: String,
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

        let win = unsafe { gtk_window_new(0) };
        unsafe {
            gtk_window_set_title(win, cstr("tabit").as_ptr());
            gtk_window_set_default_size(win, 1100, 700);
            if let Ok(svg) = fs::read(data_dir.join("tabit.svg")) {
                let pb = pixbuf_from_svg(&svg, 64);
                if !pb.is_null() {
                    gtk_window_set_icon(win, pb);
                    tabit_vte::gtk::g_object_unref(pb);
                }
            }
        }

        let sidebar = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, 2) };
        add_class(sidebar, "sidebar");
        unsafe { gtk_widget_set_size_request(sidebar, 195, -1) };

        let hdr = unsafe { gtk_label_new(cstr("SESSIONS").as_ptr()) };
        add_class(hdr, "section");
        unsafe { gtk_label_set_xalign(hdr, 0.0) };

        let search_entry = unsafe { gtk_entry_new() };
        unsafe {
            gtk_entry_set_placeholder_text(search_entry, cstr("Filter tabs...").as_ptr());
            gtk_box_pack_start(sidebar, hdr, 0, 0, 0);
            gtk_box_pack_start(sidebar, search_entry, 0, 0, 2);
        }

        let listbox = unsafe { gtk_list_box_new() };
        let sb_scroll = unsafe { gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut()) };
        unsafe {
            gtk_scrolled_window_set_policy(sb_scroll, GTK_POLICY_NEVER, GTK_POLICY_AUTOMATIC);
            gtk_container_add(sb_scroll, listbox);
            gtk_box_pack_start(sidebar, sb_scroll, 1, 1, 0);
        }

        // Scrollable bottom button bar so narrow sidebar never squeezes VTE
        let adder_scroll = unsafe { gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut()) };
        let adder = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 3) };
        add_class(adder, "adder");
        let btn_shell = unsafe { gtk_button_new_with_label(cstr("+Shell").as_ptr()) };
        let btn_ai = unsafe { gtk_button_new_with_label(cstr("+AI").as_ptr()) };
        let btn_note = unsafe { gtk_button_new_with_label(cstr("+Note").as_ptr()) };
        let btn_connect = unsafe { gtk_button_new_with_label(cstr("+Conn").as_ptr()) };
        let btn_split = unsafe { gtk_button_new_with_label(cstr("Split").as_ptr()) };
        let btn_settings = unsafe { gtk_button_new_with_label(cstr("Settings").as_ptr()) };
        let btn_chat = unsafe { gtk_button_new_with_label(cstr("Chat").as_ptr()) };
        for b in [
            btn_shell,
            btn_ai,
            btn_note,
            btn_connect,
            btn_split,
            btn_settings,
            btn_chat,
        ] {
            unsafe {
                gtk_widget_set_can_focus(b, 0);
                gtk_box_pack_start(adder, b, 0, 0, 0);
            }
        }
        unsafe {
            gtk_scrolled_window_set_policy(adder_scroll, GTK_POLICY_AUTOMATIC, GTK_POLICY_NEVER);
            gtk_container_add(adder_scroll, adder);
            gtk_box_pack_start(sidebar, adder_scroll, 0, 0, 0);
        }

        // Right content area: Find bar + split frames (direct child frames, NEVER GtkStack around VTE)
        let right_col = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, 0) };
        let find_bar = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 4) };
        add_class(find_bar, "find-bar");
        let find_entry = unsafe { gtk_entry_new() };
        unsafe {
            gtk_entry_set_placeholder_text(find_entry, cstr("Search terminal output...").as_ptr());
        }
        let find_prev_btn = unsafe { gtk_button_new_with_label(cstr("Prev").as_ptr()) };
        let find_next_btn = unsafe { gtk_button_new_with_label(cstr("Next").as_ptr()) };
        let find_close_btn = unsafe { gtk_button_new_with_label(cstr("x").as_ptr()) };
        unsafe {
            gtk_box_pack_start(find_bar, find_entry, 1, 1, 0);
            gtk_box_pack_start(find_bar, find_prev_btn, 0, 0, 0);
            gtk_box_pack_start(find_bar, find_next_btn, 0, 0, 0);
            gtk_box_pack_start(find_bar, find_close_btn, 0, 0, 0);
            gtk_widget_set_no_show_all(find_bar, 1);
            gtk_widget_hide(find_bar);
            gtk_box_pack_start(right_col, find_bar, 0, 0, 0);
        }

        let left_frame = unsafe { gtk_frame_new(ptr::null()) };
        let right_frame = unsafe { gtk_frame_new(ptr::null()) };
        unsafe {
            gtk_frame_set_shadow_type(left_frame, GTK_SHADOW_NONE);
            gtk_frame_set_shadow_type(right_frame, GTK_SHADOW_NONE);
            gtk_widget_set_hexpand(left_frame, 1);
            gtk_widget_set_vexpand(left_frame, 1);
            gtk_widget_set_hexpand(right_frame, 1);
            gtk_widget_set_vexpand(right_frame, 1);
            gtk_widget_set_no_show_all(right_frame, 1);
            gtk_widget_hide(right_frame);
        }
        add_class(left_frame, "pane-frame");
        add_class(right_frame, "pane-frame");

        let content_paned = unsafe { gtk_paned_new(GTK_ORIENTATION_HORIZONTAL) };
        add_class(content_paned, "content-split");
        unsafe {
            gtk_paned_pack1(content_paned, left_frame, 1, 1);
            gtk_paned_pack2(content_paned, right_frame, 1, 1);
            gtk_box_pack_start(right_col, content_paned, 1, 1, 0);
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
            gtk_paned_set_position(main_paned, 250);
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
        let split_on = settings
            .get("split_enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let keys = KeyMap::load(&cfg_dir.join("keys.json"));
        let commands = load_commands(&cfg_dir.join("commands.json"));

        let app = Rc::new(RefCell::new(TabitApp {
            win,
            css_provider,
            main_paned,
            content_paned,
            left_frame,
            right_frame,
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
            active_left: None,
            active_right: None,
            split_on,
            focus_pane: "left",
            sessions_unreadable: false,
            filter_text: String::new(),
            pressure_guard: PressureGuard::new(),
            server: None,
            mirror_poller: None,
            chat_service: None,
            bridge: None,
            tailscale_published: false,
            update_state: Arc::new(Mutex::new(None)),
            no_remote,
            data_dir,
            cfg_dir,
            server_owner: String::new(),
        }));

        GTK_APP.with(|cell| {
            *cell.borrow_mut() = Some(Rc::clone(&app));
        });

        // Wire signals
        Self::connect_ui_signals(
            &app,
            btn_shell,
            btn_ai,
            btn_note,
            btn_connect,
            btn_split,
            btn_settings,
            btn_chat,
            find_prev_btn,
            find_next_btn,
            find_close_btn,
        );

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

        let show_split = app.borrow().split_on;
        let first_row = app.borrow().tabs.first().map(|t| t.row);
        unsafe {
            gtk_widget_show_all(win);
            if show_split {
                gtk_widget_show(right_frame);
            }
            if let Some(row) = first_row {
                gtk_list_box_select_row(listbox, row);
            }
            gtk_window_present(win);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn connect_ui_signals(
        app: &Rc<RefCell<TabitApp>>,
        btn_shell: *mut c_void,
        btn_ai: *mut c_void,
        btn_note: *mut c_void,
        btn_connect: *mut c_void,
        btn_split: *mut c_void,
        btn_settings: *mut c_void,
        btn_chat: *mut c_void,
        find_prev_btn: *mut c_void,
        find_next_btn: *mut c_void,
        find_close_btn: *mut c_void,
    ) {
        let win = app.borrow().win;
        let listbox = app.borrow().listbox;
        let search_entry = app.borrow().search_entry;
        let find_entry = app.borrow().find_entry;

        let a_del = Rc::clone(app);
        connect_event(win, "delete-event", move |_| {
            a_del.borrow_mut().on_quit();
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

        let a_sh = Rc::clone(app);
        connect_void(btn_shell, "clicked", move || {
            Self::run_prompt_new_shell(&a_sh);
        });
        let a_ai = Rc::clone(app);
        connect_void(btn_ai, "clicked", move || {
            Self::run_prompt_new_ai(&a_ai);
        });
        let a_nt = Rc::clone(app);
        connect_void(btn_note, "clicked", move || {
            Self::run_prompt_new_note(&a_nt);
        });
        let a_cn = Rc::clone(app);
        connect_void(btn_connect, "clicked", move || {
            Self::run_prompt_new_connect(&a_cn);
        });
        let a_sp = Rc::clone(app);
        connect_void(btn_split, "clicked", move || {
            if let Ok(mut m) = a_sp.try_borrow_mut() {
                m.toggle_split();
            }
        });
        let settings_ui = Rc::clone(app);
        let a_keys = Rc::clone(app);
        connect_void(btn_settings, "clicked", move || {
            let win_ptr = settings_ui.borrow().win;
            let a_cb = Rc::clone(&a_keys);
            show_settings_dialog(win_ptr, move |updated| {
                if let Ok(mut app_m) = a_cb.try_borrow_mut() {
                    app_m.apply_settings(updated);
                    app_m.keys = KeyMap::load(&app_m.cfg_dir.join("keys.json"));
                }
            });
        });
        let a_ch = Rc::clone(app);
        connect_void(btn_chat, "clicked", move || {
            if let Ok(b) = a_ch.try_borrow() {
                b.open_remote_browser();
            }
        });

        let a_fp = Rc::clone(app);
        connect_void(find_prev_btn, "clicked", move || {
            if let Ok(b) = a_fp.try_borrow() {
                b.terminal_find(false);
            }
        });
        let a_fn = Rc::clone(app);
        connect_void(find_next_btn, "clicked", move || {
            if let Ok(b) = a_fn.try_borrow() {
                b.terminal_find(true);
            }
        });
        let a_fa = Rc::clone(app);
        connect_void(find_entry, "activate", move || {
            if let Ok(b) = a_fa.try_borrow() {
                b.terminal_find(true);
            }
        });
        let a_fc = Rc::clone(app);
        connect_void(find_close_btn, "clicked", move || {
            if let Ok(b) = a_fc.try_borrow() {
                unsafe { gtk_widget_hide(b.find_bar) };
                b.focus_active_content();
            }
        });

        // Keyboard shortcuts on main window (drops any RefCell borrow before modal dialogs)
        let a_key = Rc::clone(app);
        connect_event(win, "key-press-event", move |ev| {
            let (kv, state) = event_key(ev);
            Self::dispatch_window_key(&a_key, kv, state)
        });
    }

    pub fn sync_server(&mut self) {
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
            if self.tailscale_published {
                self.tailscale_published = false;
                std::thread::spawn(|| {
                    let _ = tailscale::serve_unpublish();
                });
            }
            return;
        }
        if self.server.is_some() {
            return;
        }
        let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let sock = runtime_dir.join("tabit-remote.sock");
        let owner = tailscale::query_status()
            .map(|s| s.login_name)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| std::env::var("USER").unwrap_or_else(|_| "chris".to_string()));
        self.server_owner = owner.clone();
        let key_path = self.cfg_dir.join("remote-local-key");
        let local_key = ensure_local_key_file(&key_path);
        let local_port = std::env::var("TABIT_LOCAL_PORT").unwrap_or_else(|_| "47810".to_string());

        let bridge: Arc<dyn TabitBridge> = Arc::new(GtkTabitBridge::new(
            share_dir(),
            self.data_dir.clone(),
            self.cfg_dir.clone(),
            Box::new(|cmd| {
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
        ));
        let chat = ChatService::new(Arc::clone(&bridge), sock.clone(), owner.clone());
        let router = Arc::new(AppRouter::new(Arc::clone(&bridge), Arc::clone(&chat)));
        if let Ok(srv) = TabitServer::start(
            router,
            ServerConfig {
                unix_sock: Some(sock.clone()),
                owner,
                local_bind: Some(format!("127.0.0.1:{local_port}")),
                local_key,
            },
        ) {
            let mp = MirrorPoller::start(Arc::clone(&bridge), Arc::clone(&chat), Some(hooks_dir()));
            self.mirror_poller = Some(mp);
            self.server = Some(srv);
            self.chat_service = Some(chat);
            self.bridge = Some(bridge);
            if !self.no_remote && std::env::var_os("TABIT_NO_TAILSCALE").is_none() {
                self.tailscale_published = true;
                std::thread::spawn(move || {
                    let _ = tailscale::serve_publish(&sock);
                });
            }
        }
    }

    fn open_remote_browser(&self) {
        let key_path = self.cfg_dir.join("remote-local-key");
        let key = ensure_local_key_file(&key_path);
        let port = self
            .server
            .as_ref()
            .and_then(|s| s.local_port)
            .unwrap_or(47810);
        let url = format!("http://127.0.0.1:{port}/?key={key}");
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }

    pub fn restore_sessions(&mut self) {
        let (saved, unreadable) = load_saved_tabs(&self.cfg_dir.join("sessions.json"));
        self.sessions_unreadable = unreadable;
        if saved.is_empty() && !unreadable {
            let def = SavedTab {
                label: "bash".to_string(),
                sub: "~".to_string(),
                icon: "utilities-terminal-symbolic".to_string(),
                argv: vec![default_shell()],
                cwd: "~".to_string(),
                color: None,
                asleep: false,
                preview: false,
                ai_sessions: None,
                tg: None,
                hunt: false,
                track_cwd: false,
                extra: Map::new(),
            };
            self.add_tab(def, true);
        } else {
            for s in saved {
                let deferred = s.asleep;
                self.add_tab(s, !deferred);
            }
        }
        self.rebuild_sidebar();
    }

    pub fn add_tab(&mut self, mut saved: SavedTab, spawn_now: bool) -> String {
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
        let row = unsafe { gtk_list_box_row_new() };
        unsafe { g_object_ref_sink(row) };

        let hbox = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 5) };
        let group_bar = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, 0) };
        add_class(group_bar, "group-bar");
        if let Some(ref c) = saved.color {
            add_class(group_bar, &format!("grp-{c}"));
        }
        unsafe { gtk_widget_set_size_request(group_bar, 4, -1) };

        let text_col = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, 1) };
        let title_lbl = unsafe { gtk_label_new(cstr(&saved.label).as_ptr()) };
        let sub_lbl = unsafe { gtk_label_new(cstr(&saved.sub).as_ptr()) };
        add_class(sub_lbl, "session-sub");
        unsafe {
            gtk_label_set_xalign(title_lbl, 0.0);
            gtk_label_set_xalign(sub_lbl, 0.0);
            gtk_label_set_ellipsize(title_lbl, 3); // PANGO_ELLIPSIZE_END
            gtk_label_set_ellipsize(sub_lbl, 3);
            gtk_box_pack_start(text_col, title_lbl, 0, 0, 0);
            if !saved.sub.is_empty() {
                gtk_box_pack_start(text_col, sub_lbl, 0, 0, 0);
            } else {
                gtk_widget_set_no_show_all(sub_lbl, 1);
                gtk_widget_hide(sub_lbl);
            }
        }

        let status_lbl = unsafe { gtk_label_new(cstr(if saved.asleep { "zz" } else { "" }).as_ptr()) };
        add_class(status_lbl, "agent-status-glyph");
        let close_btn = unsafe { gtk_button_new_with_label(cstr("×").as_ptr()) };
        add_class(close_btn, "close");
        unsafe {
            gtk_widget_set_can_focus(close_btn, 0);
            gtk_box_pack_start(hbox, group_bar, 0, 0, 0);
            gtk_box_pack_start(hbox, text_col, 1, 1, 0);
            gtk_box_pack_start(hbox, status_lbl, 0, 0, 0);
            gtk_box_pack_end(hbox, close_btn, 0, 0, 0);
            gtk_container_add(row, hbox);
        }

        let id_close = id.clone();
        connect_void(close_btn, "clicked", move || {
            GTK_APP.with(|cell| {
                if let Some(ref rc) = *cell.borrow() {
                    if let Ok(mut app) = rc.try_borrow_mut() {
                        app.close_tab(&id_close, true);
                    }
                }
            });
        });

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

        let content = if saved.is_note() {
            let wrap = self
                .settings
                .get("note_wrap")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let path = saved.note_path().map(PathBuf::from);
            Some(TabContent::Note(NotePane::new(path, wrap, saved.preview)))
        } else if spawn_now {
            Some(TabContent::Terminal(self.build_and_spawn_terminal(&id, &saved)))
        } else {
            None
        };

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
            last_status: if spawn_now { "idle" } else { "asleep" }.to_string(),
            needs_ack: false,
        });
        id
    }

    fn build_and_spawn_terminal(&self, id: &str, saved: &SavedTab) -> TerminalPane {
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

        let id_exit = id.to_string();
        connect_int(pane.term.as_ptr(), "child-exited", move |_status| {
            GTK_APP.with(|cell| {
                if let Some(ref rc) = *cell.borrow() {
                    if let Ok(mut app) = rc.try_borrow_mut() {
                        app.mark_exited(&id_exit);
                    }
                }
            });
        });

        let spawn_argv = spawn_argv_for(&saved.argv);
        let cwd = expand_tilde(&saved.cwd);
        let mut envv = std::env::vars()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<String>>();
        if let Some(ref srv) = self.server {
            if let Some(ref sock) = srv.unix_sock {
                envv.push(format!("TABIT_SOCK={}", sock.display()));
            }
            if !self.server_owner.is_empty() {
                envv.push(format!("TABIT_OWNER={}", self.server_owner));
            }
        }
        let title_for_err = saved.label.clone();
        pane.term.spawn_async(Some(&cwd), &spawn_argv, &envv, move |res| {
            if let Err(e) = res {
                eprintln!("[tabit] spawn {title_for_err} failed: {e}");
            }
        });
        pane
    }

    pub fn rebuild_sidebar(&mut self) {
        container_clear(self.listbox);
        let filter = self.filter_text.to_ascii_lowercase();
        let mut counts: HashMap<String, usize> = HashMap::new();
        for t in &self.tabs {
            if let Some(ref c) = t.saved.color {
                *counts.entry(c.clone()).or_insert(0) += 1;
            }
        }

        let mut seen_groups: HashSet<String> = HashSet::new();
        for t in &self.tabs {
            let matches_filter = filter.is_empty()
                || t.saved.label.to_ascii_lowercase().contains(&filter)
                || t.saved.sub.to_ascii_lowercase().contains(&filter);
            if !matches_filter {
                continue;
            }
            if let Some(ref color) = t.saved.color {
                if seen_groups.insert(color.clone()) {
                    let collapsed = self.collapsed_groups.contains(color);
                    let hdr_row = unsafe { gtk_list_box_row_new() };
                    unsafe { gtk_list_box_row_set_selectable(hdr_row, 0) };
                    add_class(hdr_row, "group-header");
                    add_class(hdr_row, &format!("grp-{color}"));
                    let box_h = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 4) };
                    let chev = unsafe { gtk_label_new(cstr(if collapsed { "▸" } else { "▾" }).as_ptr()) };
                    add_class(chev, "group-chevron");
                    let lbl = unsafe {
                        gtk_label_new(cstr(&group_label(color, Some(&Value::Object(self.group_names.clone())))).as_ptr())
                    };
                    add_class(lbl, "group-name");
                    let cnt = counts.get(color).copied().unwrap_or(0);
                    let cnt_lbl = unsafe { gtk_label_new(cstr(&format!("({cnt})")).as_ptr()) };
                    add_class(cnt_lbl, "group-count");
                    unsafe {
                        gtk_label_set_xalign(lbl, 0.0);
                        gtk_box_pack_start(box_h, chev, 0, 0, 0);
                        gtk_box_pack_start(box_h, lbl, 1, 1, 0);
                        gtk_box_pack_end(box_h, cnt_lbl, 0, 0, 0);
                        gtk_container_add(hdr_row, box_h);
                        gtk_container_add(self.listbox, hdr_row);
                    }
                    let c_click = color.clone();
                    connect_event(hdr_row, "button-press-event", move |ev| {
                        let (btn, _) = event_button(ev);
                        if btn == 1 {
                            GTK_APP.with(|cell| {
                                if let Some(ref rc) = *cell.borrow() {
                                    if let Ok(mut app) = rc.try_borrow_mut() {
                                        app.toggle_group_collapse(&c_click);
                                    }
                                }
                            });
                            return true;
                        }
                        false
                    });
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
    }

    pub fn toggle_group_collapse(&mut self, color: &str) {
        if !self.collapsed_groups.remove(color) {
            self.collapsed_groups.insert(color.to_string());
        }
        self.save_state_soon();
        self.rebuild_sidebar();
    }

    pub fn on_row_selected(&mut self, row: *mut c_void) {
        let Some(idx) = self.tabs.iter().position(|t| t.row == row) else {
            return;
        };
        let id = self.tabs[idx].id.clone();
        self.mount_tab_in_focused_pane(&id);
    }

    pub fn mount_tab_in_focused_pane(&mut self, id: &str) {
        // Wake asleep tab lazily when clicked
        if let Some(idx) = self.tabs.iter().position(|t| t.id == id) {
            if !self.tabs[idx].started && self.tabs[idx].content.is_none() {
                self.tabs[idx].saved.asleep = false;
                let tp = self.build_and_spawn_terminal(&self.tabs[idx].id, &self.tabs[idx].saved);
                self.tabs[idx].content = Some(TabContent::Terminal(tp));
                self.tabs[idx].started = true;
                self.tabs[idx].last_status = "idle".to_string();
                unsafe { gtk_label_set_text(self.tabs[idx].status_lbl, cstr("").as_ptr()) };
            }
            self.tabs[idx].needs_ack = false;
        }

        let target_frame = if self.split_on && self.focus_pane == "right" {
            self.active_right = Some(id.to_string());
            self.right_frame
        } else {
            self.active_left = Some(id.to_string());
            self.left_frame
        };

        // Sync lazy WebKit2 previews across notes (0 MB when not visible in either pane)
        for t in &self.tabs {
            if let Some(TabContent::Note(ref np)) = t.content {
                let visible = self.active_left.as_deref() == Some(t.id.as_str())
                    || (self.split_on && self.active_right.as_deref() == Some(t.id.as_str()));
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
        let aid = if self.split_on && self.focus_pane == "right" {
            self.active_right.as_deref().or(self.active_left.as_deref())
        } else {
            self.active_left.as_deref()
        };
        if let Some(id) = aid {
            if let Some(t) = self.tabs.iter().find(|t| t.id == id) {
                self.focus_widget_of(t);
            }
        }
    }

    pub fn mark_exited(&mut self, id: &str) {
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
            t.exited = true;
            t.last_status = "exited".to_string();
            add_class(t.row, "dead");
            unsafe { gtk_label_set_text(t.status_lbl, cstr("×").as_ptr()) };
        }
    }

    pub fn close_tab(&mut self, id: &str, kill_tmux: bool) {
        let Some(pos) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        let removed = self.tabs.remove(pos);
        if kill_tmux {
            if let Some(ref sess) = removed.saved.tmux_session() {
                tmux_kill_session(sess);
            }
        }
        unsafe {
            gtk_widget_destroy(removed.row);
            tabit_vte::gtk::g_object_unref(removed.row);
        }
        if self.active_left.as_deref() == Some(id) {
            self.active_left = None;
            container_clear(self.left_frame);
        }
        if self.active_right.as_deref() == Some(id) {
            self.active_right = None;
            container_clear(self.right_frame);
        }
        self.rebuild_sidebar();
        if let Some((next_id, next_row)) = self
            .tabs
            .get(pos.min(self.tabs.len().saturating_sub(1)))
            .map(|t| (t.id.clone(), t.row))
        {
            unsafe { gtk_list_box_select_row(self.listbox, next_row) };
            self.mount_tab_in_focused_pane(&next_id);
        }
        self.save_state_soon();
    }

    pub fn toggle_split(&mut self) {
        self.split_on = !self.split_on;
        unsafe {
            if self.split_on {
                gtk_widget_show(self.right_frame);
                add_class(self.left_frame, "pane-split");
                add_class(self.right_frame, "pane-split");
                if self.active_right.is_none() {
                    if let Some(other) = self
                        .tabs
                        .iter()
                        .find(|t| Some(t.id.as_str()) != self.active_left.as_deref())
                        .or_else(|| self.tabs.first())
                    {
                        self.active_right = Some(other.id.clone());
                    }
                }
                if let Some(rid) = self.active_right.clone() {
                    let prev_focus = self.focus_pane;
                    self.focus_pane = "right";
                    self.mount_tab_in_focused_pane(&rid);
                    self.focus_pane = prev_focus;
                }
            } else {
                container_clear(self.right_frame);
                gtk_widget_hide(self.right_frame);
                remove_class(self.left_frame, "pane-split");
                remove_class(self.right_frame, "pane-split");
                self.focus_pane = "left";
            }
        }
        self.save_state_soon();
    }

    pub fn apply_filter(&mut self, text: &str) {
        self.filter_text = text.trim().to_string();
        self.rebuild_sidebar();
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

        let theme = get_theme(theme_key);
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
                vte.set_colors(theme.fg, theme.bg, &theme.palette);
            }
        }
        if !self.no_remote {
            self.sync_server();
        }
    }

    pub fn tick_ai_monitor(&mut self) {
        let store = manifests();
        let notify_on = self
            .settings
            .get("ai_notify")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let crit = self
            .settings
            .get("ai_notify_urgency")
            .and_then(|v| v.as_str())
            .unwrap_or("critical")
            == "critical";
        let selected_id = self.active_left.clone();

        let tg_enabled = self
            .settings
            .get("telegram_enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let mut tg_alerts: Vec<(String, String)> = Vec::new();

        for t in &mut self.tabs {
            if !t.saved.is_ai() {
                continue;
            }
            let is_sel = selected_id.as_deref() == Some(t.id.as_str());
            let sess = t.saved.tmux_session();
            let lines = t
                .vte()
                .map(|v| v.bottom_lines(18))
                .unwrap_or_default();
            let cli = t.cli_hint().to_string();
            let title = t.saved.label.clone();
            let asleep = t.saved.asleep;
            let exited = t.exited;
            let prev_st = t.last_status.clone();
            let st = t.ai_tracker.update(
                store,
                &cli,
                sess.as_deref(),
                &lines,
                is_sel,
                exited,
                asleep,
                notify_on,
                &title,
                crit,
            );
            if st != prev_st {
                if tg_enabled && !is_sel && prev_st == "working" && (st == "ready" || st == "blocked") {
                    let msg = if st == "blocked" {
                        format!("[tabit] {title}: waiting for approval")
                    } else {
                        format!("[tabit] {title}: finished turn")
                    };
                    tg_alerts.push((title.clone(), msg));
                }
                for cls in ["working", "blocked", "idle", "ready", "subagents", "exited", "unknown"] {
                    remove_class(t.status_lbl, cls);
                }
                add_class(t.status_lbl, &st);
                let glyph = match st.as_str() {
                    "working" => "▶",
                    "blocked" => "?",
                    "ready" => "✓",
                    "asleep" => "zz",
                    "exited" => "×",
                    _ => "",
                };
                unsafe { gtk_label_set_text(t.status_lbl, cstr(glyph).as_ptr()) };
                t.last_status = st;
            }
        }

        if !tg_alerts.is_empty() {
            let sec = load_telegram_secrets();
            let client = TelegramClient::new(sec.bot_token, sec.chat_id);
            if client.configured() {
                std::thread::spawn(move || {
                    for (_title, msg) in tg_alerts {
                        let _ = client.send_message(&msg, None);
                    }
                });
            }
        }

        let sleep_on = self
            .settings
            .get("ai_sleep_on_pressure")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        if self.pressure_guard.should_sleep_idle_ai(sleep_on) {
            if let Some(cand) = self.tabs.iter_mut().find(|t| {
                t.saved.is_ai()
                    && !t.saved.asleep
                    && Some(t.id.as_str()) != selected_id.as_deref()
                    && matches!(t.last_status.as_str(), "idle" | "ready")
            }) {
                cand.saved.asleep = true;
                cand.content = None;
                cand.started = false;
                cand.last_status = "asleep".to_string();
                unsafe { gtk_label_set_text(cand.status_lbl, cstr("zz").as_ptr()) };
            }
        }
    }

    fn show_tab_context_menu(&self, id: &str, ev: *const c_void) {
        let menu = unsafe { gtk_menu_new() };
        let items = [
            ("Rename tab", "rename"),
            ("Move tab up", "up"),
            ("Move tab down", "down"),
            ("Set group color...", "color"),
            ("Split right / focus left", "split"),
            ("Put to sleep", "sleep"),
            ("Close tab", "close"),
        ];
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
                            "color" => Self::run_prompt_set_group_color(rc, &id_c),
                            _ => {
                                if let Ok(mut app) = rc.try_borrow_mut() {
                                    match op_s.as_str() {
                                        "up" => app.move_tab(&id_c, -1),
                                        "down" => app.move_tab(&id_c, 1),
                                        "close" => app.close_tab(&id_c, true),
                                        "sleep" => {
                                            if let Some(t) = app.tabs.iter_mut().find(|x| x.id == id_c) {
                                                t.saved.asleep = true;
                                                t.content = None;
                                                t.started = false;
                                                t.last_status = "asleep".to_string();
                                                unsafe { gtk_label_set_text(t.status_lbl, cstr("zz").as_ptr()) };
                                            }
                                        }
                                        "split" => {
                                            app.active_right = Some(id_c.clone());
                                            if !app.split_on {
                                                app.toggle_split();
                                            } else {
                                                let prev = app.focus_pane;
                                                app.focus_pane = "right";
                                                app.mount_tab_in_focused_pane(&id_c);
                                                app.focus_pane = prev;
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
        let sep = unsafe { gtk_separator_menu_item_new() };
        unsafe {
            gtk_menu_shell_append(menu, sep);
            gtk_widget_show_all(menu);
            gtk_menu_popup_at_pointer(menu, ev);
        }
    }

    fn focused_tab_id(&self) -> Option<String> {
        if self.split_on && self.focus_pane == "right" {
            self.active_right.clone().or_else(|| self.active_left.clone())
        } else {
            self.active_left.clone()
        }
    }

    fn step_tab(&mut self, delta: isize) {
        if self.tabs.is_empty() {
            return;
        }
        let cur_idx = self
            .focused_tab_id()
            .and_then(|id| self.tabs.iter().position(|t| t.id == id))
            .unwrap_or(0) as isize;
        let n = self.tabs.len() as isize;
        let next = (cur_idx + delta).rem_euclid(n) as usize;
        let (next_id, row) = (self.tabs[next].id.clone(), self.tabs[next].row);
        unsafe { gtk_list_box_select_row(self.listbox, row) };
        self.mount_tab_in_focused_pane(&next_id);
    }

    fn move_tab(&mut self, id: &str, delta: isize) {
        let Some(idx) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        let target = (idx as isize + delta).clamp(0, self.tabs.len().saturating_sub(1) as isize) as usize;
        if target == idx {
            return;
        }
        let entry = self.tabs.remove(idx);
        self.tabs.insert(target, entry);
        let row = self.tabs[target].row;
        self.rebuild_sidebar();
        unsafe { gtk_list_box_select_row(self.listbox, row) };
        self.save_state_soon();
    }

    fn set_tab_group_color(&mut self, id: &str, color: Option<String>, group_name: Option<String>) {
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

    fn run_prompt_set_group_color(app: &Rc<RefCell<TabitApp>>, id: &str) {
        let (win, gnames, cur) = {
            let b = app.borrow();
            let cur = b
                .tabs
                .iter()
                .find(|t| t.id == id)
                .and_then(|t| t.saved.color.clone())
                .unwrap_or_default();
            (b.win, b.group_names.clone(), cur)
        };
        let dlg = unsafe { gtk_dialog_new() };
        unsafe {
            gtk_window_set_title(dlg, cstr("Set Group Color").as_ptr());
            gtk_window_set_transient_for(dlg, win);
            gtk_window_set_modal(dlg, 1);
            gtk_window_set_position(dlg, GTK_WIN_POS_CENTER_ON_PARENT);
            gtk_dialog_add_button(dlg, cstr("Cancel").as_ptr(), GTK_RESPONSE_CANCEL);
            gtk_dialog_add_button(dlg, cstr("Apply").as_ptr(), GTK_RESPONSE_OK);
        }
        let area = unsafe { gtk_dialog_get_content_area(dlg) };
        let cb = unsafe { gtk_combo_box_text_new() };
        unsafe { gtk_combo_box_text_append(cb, cstr("").as_ptr(), cstr("(ungrouped)").as_ptr()) };
        let gn_val = Value::Object(gnames);
        for (c, hx) in all_group_colors() {
            let lbl = format!("{} ({hx})", group_label(c, Some(&gn_val)));
            unsafe { gtk_combo_box_text_append(cb, cstr(c).as_ptr(), cstr(&lbl).as_ptr()) };
        }
        unsafe { gtk_combo_box_set_active_id(cb, cstr(&cur).as_ptr()) };
        let name_e = unsafe { gtk_entry_new() };
        unsafe {
            gtk_entry_set_placeholder_text(name_e, cstr("Optional custom group label").as_ptr());
            gtk_box_pack_start(area, gtk_label_new(cstr("Group color (77 choices):").as_ptr()), 0, 0, 2);
            gtk_box_pack_start(area, cb, 0, 0, 2);
            gtk_box_pack_start(area, name_e, 0, 0, 2);
            gtk_widget_show_all(dlg);
        }
        let apply = if unsafe { gtk_dialog_run(dlg) } == GTK_RESPONSE_OK {
            let col = unsafe { ptr_to_string(gtk_combo_box_get_active_id(cb)) };
            let gn = unsafe { ptr_to_string(gtk_entry_get_text(name_e)) };
            Some((col, gn))
        } else {
            None
        };
        unsafe { gtk_widget_destroy(dlg) };
        if let Some((col, gn)) = apply {
            app.borrow_mut().set_tab_group_color(
                id,
                (!col.is_empty()).then_some(col),
                (!gn.trim().is_empty()).then_some(gn),
            );
        }
    }

    pub fn rebuild_cmd_bar(&self) {
        container_clear(self.cmd_bar);
        for qc in &self.commands {
            let label: String = qc.cmd.chars().take(28).collect();
            let btn = unsafe { gtk_button_new_with_label(cstr(&label).as_ptr()) };
            unsafe {
                gtk_widget_set_can_focus(btn, 0);
                gtk_box_pack_start(self.cmd_bar, btn, 0, 0, 0);
            }
            let cmd = qc.cmd.clone();
            let enter = qc.enter;
            connect_void(btn, "clicked", move || {
                GTK_APP.with(|cell| {
                    if let Some(ref rc) = *cell.borrow() {
                        if let Ok(app) = rc.try_borrow() {
                            if let Some(vte) = app.active_vte() {
                                let bytes = if enter {
                                    format!("{cmd}\r")
                                } else {
                                    cmd.clone()
                                };
                                vte.feed_child(bytes.as_bytes());
                                app.focus_active_content();
                            }
                        }
                    }
                });
            });
        }
        let add_btn = unsafe { gtk_button_new_with_label(cstr("+Cmd").as_ptr()) };
        unsafe {
            gtk_widget_set_can_focus(add_btn, 0);
            gtk_box_pack_end(self.cmd_bar, add_btn, 0, 0, 0);
        }
        connect_void(add_btn, "clicked", || {
            GTK_APP.with(|cell| {
                if let Some(ref rc) = *cell.borrow() {
                    Self::run_prompt_add_quick_cmd(rc);
                }
            });
        });
        unsafe { gtk_widget_show_all(self.cmd_bar) };
    }

    fn run_prompt_add_quick_cmd(app: &Rc<RefCell<TabitApp>>) {
        let win = app.borrow().win;
        if let Some((cmd, send_enter)) = prompt_two_fields_win(
            win,
            "Add Quick Command",
            "Command text:",
            "",
            "Press Enter automatically? (yes/no):",
            "yes",
        ) {
            let trimmed = cmd.trim();
            if !trimmed.is_empty() {
                let enter = !matches!(send_enter.trim().to_ascii_lowercase().as_str(), "no" | "n" | "false" | "0");
                let mut m = app.borrow_mut();
                m.commands.push(QuickCmd {
                    cmd: trimmed.to_string(),
                    enter,
                });
                save_commands(&m.cfg_dir.join("commands.json"), &m.commands);
                m.rebuild_cmd_bar();
            }
        }
    }

    fn dispatch_window_key(app: &Rc<RefCell<TabitApp>>, kv: u32, state: u32) -> bool {
        let act = {
            let Ok(b) = app.try_borrow() else {
                return false;
            };
            b.keys.match_action(kv, state).map(str::to_string)
        };
        if let Some(ref a) = act {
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

    fn handle_non_dialog_key(&mut self, act: Option<&str>, kv: u32, state: u32) -> bool {
        if let Some(act) = act {
            match act {
                "copy" => {
                    if let Some(vte) = self.active_vte() {
                        vte.copy_clipboard();
                        return true;
                    }
                }
                "paste" => {
                    if let Some(vte) = self.active_vte() {
                        vte.paste_clipboard();
                        return true;
                    }
                }
                "term_find" => {
                    unsafe {
                        gtk_widget_show_all(self.find_bar);
                        gtk_widget_grab_focus(self.find_entry);
                    }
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
                "close_session" => {
                    if let Some(id) = self.focused_tab_id() {
                        self.close_tab(&id, true);
                        return true;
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
                "toggle_split" => {
                    self.toggle_split();
                    return true;
                }
                "focus_other_pane" => {
                    if self.split_on {
                        self.focus_pane = if self.focus_pane == "left" { "right" } else { "left" };
                        self.focus_active_content();
                        return true;
                    }
                }
                "swap_panes" => {
                    if self.split_on {
                        std::mem::swap(&mut self.active_left, &mut self.active_right);
                        let l = self.active_left.clone();
                        let r = self.active_right.clone();
                        if let Some(id) = l {
                            self.focus_pane = "left";
                            self.mount_tab_in_focused_pane(&id);
                        }
                        if let Some(id) = r {
                            self.focus_pane = "right";
                            self.mount_tab_in_focused_pane(&id);
                        }
                        return true;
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

    fn active_vte(&self) -> Option<&tabit_vte::VteTerminal> {
        let id = if self.split_on && self.focus_pane == "right" {
            self.active_right.as_deref().or(self.active_left.as_deref())
        } else {
            self.active_left.as_deref()
        }?;
        self.tabs.iter().find(|t| t.id == id)?.vte()
    }

    fn terminal_find(&self, forward: bool) {
        let Some(vte) = self.active_vte() else {
            return;
        };
        let pat = unsafe { ptr_to_string(gtk_entry_get_text(self.find_entry)) };
        if vte.search_set_pattern(&pat, true) && !pat.is_empty() {
            if forward {
                vte.search_find_next();
            } else {
                vte.search_find_previous();
            }
        }
    }

    fn run_prompt_new_shell(app: &Rc<RefCell<TabitApp>>) {
        let win = app.borrow().win;
        if let Some((name, cwd)) = prompt_two_fields_win(win, "New Shell", "Title:", "bash", "Folder:", "~") {
            let saved = SavedTab {
                label: if name.trim().is_empty() { "bash".into() } else { name.trim().into() },
                sub: cwd.trim().into(),
                icon: "utilities-terminal-symbolic".into(),
                argv: vec![default_shell()],
                cwd: if cwd.trim().is_empty() { "~".into() } else { cwd.trim().into() },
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
    }

    fn run_prompt_new_ai(app: &Rc<RefCell<TabitApp>>) {
        let (win, gnames, use_tmux, bypass) = {
            let b = app.borrow();
            (
                b.win,
                b.group_names.clone(),
                b.settings.get("ai_use_tmux").and_then(|v| v.as_bool()).unwrap_or(true),
                b.settings.get("ai_claude_bypass").and_then(|v| v.as_bool()).unwrap_or(false),
            )
        };
        let dlg = unsafe { gtk_dialog_new() };
        unsafe {
            gtk_window_set_title(dlg, cstr("New AI Session").as_ptr());
            gtk_window_set_transient_for(dlg, win);
            gtk_window_set_modal(dlg, 1);
            gtk_window_set_position(dlg, GTK_WIN_POS_CENTER_ON_PARENT);
            gtk_dialog_add_button(dlg, cstr("Cancel").as_ptr(), GTK_RESPONSE_CANCEL);
            gtk_dialog_add_button(dlg, cstr("Start").as_ptr(), GTK_RESPONSE_OK);
        }
        let area = unsafe { gtk_dialog_get_content_area(dlg) };
        let cli_cb = unsafe { gtk_combo_box_text_new() };
        for c in ["claude", "codex", "grok", "agy"] {
            unsafe { gtk_combo_box_text_append(cli_cb, cstr(c).as_ptr(), cstr(c).as_ptr()) };
        }
        unsafe { gtk_combo_box_set_active_id(cli_cb, cstr("claude").as_ptr()) };
        let name_e = unsafe { gtk_entry_new() };
        let cwd_e = unsafe { gtk_entry_new() };
        unsafe { gtk_entry_set_text(cwd_e, cstr("~").as_ptr()) };
        let grp_cb = unsafe { gtk_combo_box_text_new() };
        unsafe { gtk_combo_box_text_append(grp_cb, cstr("").as_ptr(), cstr("(none)").as_ptr()) };
        let gn_val = Value::Object(gnames);
        for (c, _) in all_group_colors().iter().take(20) {
            let lbl = group_label(c, Some(&gn_val));
            unsafe { gtk_combo_box_text_append(grp_cb, cstr(c).as_ptr(), cstr(&lbl).as_ptr()) };
        }
        unsafe {
            gtk_combo_box_set_active_id(grp_cb, cstr("").as_ptr());
            gtk_box_pack_start(area, gtk_label_new(cstr("AI CLI:").as_ptr()), 0, 0, 2);
            gtk_box_pack_start(area, cli_cb, 0, 0, 2);
            gtk_box_pack_start(area, gtk_label_new(cstr("Title:").as_ptr()), 0, 0, 2);
            gtk_box_pack_start(area, name_e, 0, 0, 2);
            gtk_box_pack_start(area, gtk_label_new(cstr("Folder:").as_ptr()), 0, 0, 2);
            gtk_box_pack_start(area, cwd_e, 0, 0, 2);
            gtk_box_pack_start(area, gtk_label_new(cstr("Group:").as_ptr()), 0, 0, 2);
            gtk_box_pack_start(area, grp_cb, 0, 0, 2);
            gtk_widget_show_all(dlg);
        }
        let picked = if unsafe { gtk_dialog_run(dlg) } == GTK_RESPONSE_OK {
            let cli = unsafe { ptr_to_string(gtk_combo_box_get_active_id(cli_cb)) };
            let title = unsafe { ptr_to_string(gtk_entry_get_text(name_e)) };
            let cwd = unsafe { ptr_to_string(gtk_entry_get_text(cwd_e)) };
            let grp = unsafe { ptr_to_string(gtk_combo_box_get_active_id(grp_cb)) };
            Some((cli, title, cwd, grp))
        } else {
            None
        };
        unsafe { gtk_widget_destroy(dlg) };
        if let Some((cli, title, cwd, grp)) = picked {
            let sess_name = format!(
                "ai-{}-{}",
                cli,
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0)
            );
            let argv = build_ai_argv(&cli, &sess_name, use_tmux, bypass);
            let saved = SavedTab {
                label: if title.trim().is_empty() { cli } else { title.trim().into() },
                sub: cwd.trim().into(),
                icon: if use_tmux {
                    "tabit-ai-tmux".into()
                } else {
                    "utilities-terminal-symbolic".into()
                },
                argv,
                cwd: if cwd.trim().is_empty() { "~".into() } else { cwd.trim().into() },
                color: (!grp.is_empty()).then_some(grp),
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
    }

    fn run_prompt_new_note(app: &Rc<RefCell<TabitApp>>) {
        let win = app.borrow().win;
        if let Some((title, path)) = prompt_two_fields_win(win, "New Note", "Title:", "note", "File path:", "~/note.md") {
            let fp = path.trim();
            let resolved = expand_tilde(if fp.is_empty() { "~/note.md" } else { fp });
            let saved = SavedTab {
                label: if title.trim().is_empty() { "note".into() } else { title.trim().into() },
                sub: fp.into(),
                icon: "text-x-generic-symbolic".into(),
                argv: vec!["__tabit_note__".into(), resolved],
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
            app.borrow_mut().create_and_focus_tab(saved);
        }
    }

    fn create_and_focus_tab(&mut self, saved: SavedTab) -> String {
        let id = self.add_tab(saved, true);
        self.rebuild_sidebar();
        if let Some(row) = self.tabs.iter().find(|t| t.id == id).map(|t| t.row) {
            unsafe { gtk_list_box_select_row(self.listbox, row) };
        }
        self.mount_tab_in_focused_pane(&id);
        self.save_state_soon();
        id
    }

    fn run_prompt_new_connect(app: &Rc<RefCell<TabitApp>>) {
        let (win, cfg_dir) = {
            let b = app.borrow();
            (b.win, b.cfg_dir.clone())
        };
        let dlg = unsafe { gtk_dialog_new() };
        unsafe {
            gtk_window_set_title(dlg, cstr("New Connection").as_ptr());
            gtk_window_set_transient_for(dlg, win);
            gtk_window_set_modal(dlg, 1);
            gtk_window_set_position(dlg, GTK_WIN_POS_CENTER_ON_PARENT);
            gtk_window_set_default_size(dlg, 400, -1);
            gtk_dialog_add_button(dlg, cstr("Cancel").as_ptr(), GTK_RESPONSE_CANCEL);
            gtk_dialog_add_button(dlg, cstr("Connect").as_ptr(), GTK_RESPONSE_OK);
        }
        let area = unsafe { gtk_dialog_get_content_area(dlg) };
        let nb = unsafe { gtk_notebook_new() };

        // Page 0: Serial
        let ser_box = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, 4) };
        let ports = detect_serial_ports();
        let port_cb = unsafe { gtk_combo_box_text_new() };
        for p in &ports {
            unsafe { gtk_combo_box_text_append(port_cb, cstr(p).as_ptr(), cstr(p).as_ptr()) };
        }
        if let Some(first) = ports.first() {
            unsafe { gtk_combo_box_set_active_id(port_cb, cstr(first).as_ptr()) };
        }
        let port_custom_e = unsafe { gtk_entry_new() };
        unsafe {
            gtk_entry_set_placeholder_text(port_custom_e, cstr("/dev/ttyUSB0 (override)").as_ptr());
        }
        let baud_e = unsafe { gtk_entry_new() };
        let ser_title_e = unsafe { gtk_entry_new() };
        unsafe {
            gtk_entry_set_text(baud_e, cstr("115200").as_ptr());
            gtk_entry_set_placeholder_text(ser_title_e, cstr("Optional title").as_ptr());
            gtk_box_pack_start(ser_box, gtk_label_new(cstr("Detected Port:").as_ptr()), 0, 0, 2);
            gtk_box_pack_start(ser_box, port_cb, 0, 0, 2);
            gtk_box_pack_start(ser_box, gtk_label_new(cstr("Or Custom Device:").as_ptr()), 0, 0, 2);
            gtk_box_pack_start(ser_box, port_custom_e, 0, 0, 2);
            gtk_box_pack_start(ser_box, gtk_label_new(cstr("Baud Rate:").as_ptr()), 0, 0, 2);
            gtk_box_pack_start(ser_box, baud_e, 0, 0, 2);
            gtk_box_pack_start(ser_box, gtk_label_new(cstr("Title:").as_ptr()), 0, 0, 2);
            gtk_box_pack_start(ser_box, ser_title_e, 0, 0, 2);
            gtk_notebook_append_page(nb, ser_box, gtk_label_new(cstr("Serial").as_ptr()));
        }

        // Optional SSH Tool page
        let ssh_available = has_ssh_tool();
        let sn_e = unsafe { gtk_entry_new() };
        let env_cb = unsafe { gtk_combo_box_text_new() };
        let ssh_title_e = unsafe { gtk_entry_new() };
        let ssh_page = if ssh_available {
            let ssh_box = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, 4) };
            let envs = ssh_tool_envs();
            for e in &envs {
                unsafe { gtk_combo_box_text_append(env_cb, cstr(e).as_ptr(), cstr(e).as_ptr()) };
            }
            if let Some(first) = envs.first() {
                unsafe { gtk_combo_box_set_active_id(env_cb, cstr(first).as_ptr()) };
            }
            unsafe {
                gtk_entry_set_placeholder_text(sn_e, cstr("Device Serial Number").as_ptr());
                gtk_entry_set_placeholder_text(ssh_title_e, cstr("Optional title").as_ptr());
                gtk_box_pack_start(ssh_box, gtk_label_new(cstr("Serial Number (SN):").as_ptr()), 0, 0, 2);
                gtk_box_pack_start(ssh_box, sn_e, 0, 0, 2);
                gtk_box_pack_start(ssh_box, gtk_label_new(cstr("Environment:").as_ptr()), 0, 0, 2);
                gtk_box_pack_start(ssh_box, env_cb, 0, 0, 2);
                gtk_box_pack_start(ssh_box, gtk_label_new(cstr("Title:").as_ptr()), 0, 0, 2);
                gtk_box_pack_start(ssh_box, ssh_title_e, 0, 0, 2);
                Some(gtk_notebook_append_page(nb, ssh_box, gtk_label_new(cstr("SSH Tool").as_ptr())))
            }
        } else {
            None
        };

        // Custom Command page
        let cmd_box = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, 4) };
        let cmd_title_e = unsafe { gtk_entry_new() };
        let cmd_entry = unsafe { gtk_entry_new() };
        unsafe {
            gtk_entry_set_text(cmd_title_e, cstr("custom").as_ptr());
            gtk_entry_set_text(cmd_entry, cstr("picocom -b 115200 /dev/ttyUSB0").as_ptr());
            gtk_box_pack_start(cmd_box, gtk_label_new(cstr("Title:").as_ptr()), 0, 0, 2);
            gtk_box_pack_start(cmd_box, cmd_title_e, 0, 0, 2);
            gtk_box_pack_start(cmd_box, gtk_label_new(cstr("Command:").as_ptr()), 0, 0, 2);
            gtk_box_pack_start(cmd_box, cmd_entry, 0, 0, 2);
            gtk_notebook_append_page(nb, cmd_box, gtk_label_new(cstr("Custom").as_ptr()));
            gtk_box_pack_start(area, nb, 1, 1, 4);
            gtk_widget_show_all(dlg);
        }

        let resp = unsafe { gtk_dialog_run(dlg) };
        let page = unsafe { gtk_notebook_get_current_page(nb) };
        let maybe_saved = if resp == GTK_RESPONSE_OK {
            if page == 0 {
                let custom = unsafe { ptr_to_string(gtk_entry_get_text(port_custom_e)) };
                let sel = unsafe { ptr_to_string(gtk_combo_box_get_active_id(port_cb)) };
                let dev = if !custom.trim().is_empty() {
                    custom.trim().to_string()
                } else if !sel.trim().is_empty() {
                    sel.trim().to_string()
                } else {
                    "/dev/ttyUSB0".to_string()
                };
                let baud_raw = unsafe { ptr_to_string(gtk_entry_get_text(baud_e)) };
                let baud = if baud_raw.trim().is_empty() { "115200" } else { baud_raw.trim() };
                let title = unsafe { ptr_to_string(gtk_entry_get_text(ser_title_e)) };
                let screen_sh = cfg_dir.join("screen.sh");
                let argv = if screen_sh.is_file() {
                    vec!["bash".into(), screen_sh.to_string_lossy().into(), dev.clone(), baud.into()]
                } else {
                    vec!["picocom".into(), "-b".into(), baud.into(), dev.clone()]
                };
                let short = std::path::Path::new(&dev)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("serial");
                Some(SavedTab {
                    label: if title.trim().is_empty() { short.into() } else { title.trim().into() },
                    sub: format!("{dev} @ {baud}"),
                    icon: "network-wired-symbolic".into(),
                    argv,
                    cwd: "~".into(),
                    color: None,
                    asleep: false,
                    preview: false,
                    ai_sessions: None,
                    tg: None,
                    hunt: false,
                    track_cwd: false,
                    extra: Map::new(),
                })
            } else if Some(page) == ssh_page {
                let sn = unsafe { ptr_to_string(gtk_entry_get_text(sn_e)) };
                let env_s = unsafe { ptr_to_string(gtk_combo_box_get_active_id(env_cb)) };
                let title = unsafe { ptr_to_string(gtk_entry_get_text(ssh_title_e)) };
                let sn_t = sn.trim();
                let env_t = env_s.trim();
                if sn_t.is_empty() {
                    None
                } else {
                    let conn_py = ssh_tool_dir().join("connect.py");
                    let mut argv = vec!["python3".into(), conn_py.to_string_lossy().into(), "--sn".into(), sn_t.into()];
                    if !env_t.is_empty() {
                        argv.push("--env".into());
                        argv.push(env_t.into());
                    }
                    Some(SavedTab {
                        label: if title.trim().is_empty() { sn_t.into() } else { title.trim().into() },
                        sub: if env_t.is_empty() { sn_t.into() } else { format!("{sn_t} ({env_t})") },
                        icon: "network-server-symbolic".into(),
                        argv,
                        cwd: ssh_tool_dir().to_string_lossy().into(),
                        color: None,
                        asleep: false,
                        preview: false,
                        ai_sessions: None,
                        tg: None,
                        hunt: false,
                        track_cwd: false,
                        extra: Map::new(),
                    })
                }
            } else {
                let title = unsafe { ptr_to_string(gtk_entry_get_text(cmd_title_e)) };
                let cmd = unsafe { ptr_to_string(gtk_entry_get_text(cmd_entry)) };
                let argv: Vec<String> = cmd.split_whitespace().map(str::to_string).collect();
                if argv.is_empty() {
                    None
                } else {
                    Some(SavedTab {
                        label: if title.trim().is_empty() { "connect".into() } else { title.trim().into() },
                        sub: cmd.trim().into(),
                        icon: "network-wired-symbolic".into(),
                        argv,
                        cwd: "~".into(),
                        color: None,
                        asleep: false,
                        preview: false,
                        ai_sessions: None,
                        tg: None,
                        hunt: false,
                        track_cwd: false,
                        extra: Map::new(),
                    })
                }
            }
        } else {
            None
        };
        unsafe { gtk_widget_destroy(dlg) };
        if let Some(saved) = maybe_saved {
            app.borrow_mut().create_and_focus_tab(saved);
        }
    }

    fn run_prompt_rename_tab(app: &Rc<RefCell<TabitApp>>, id: &str) {
        let (win, cur) = {
            let b = app.borrow();
            let Some(cur) = b.tabs.iter().find(|t| t.id == id).map(|t| t.saved.label.clone()) else {
                return;
            };
            (b.win, cur)
        };
        if let Some((new_name, _)) = prompt_two_fields_win(win, "Rename Tab", "Name:", &cur, "Subtitle (optional):", "") {
            if !new_name.trim().is_empty() {
                let mut m = app.borrow_mut();
                if let Some(t) = m.tabs.iter_mut().find(|t| t.id == id) {
                    t.saved.label = new_name.trim().to_string();
                    unsafe { gtk_label_set_text(t.title_lbl, cstr(&t.saved.label).as_ptr()) };
                }
                m.save_state_soon();
            }
        }
    }

    pub fn save_state_soon(&mut self) {
        if !self.sessions_unreadable {
            let tabs: Vec<SavedTab> = self.tabs.iter().map(|t| t.saved.clone()).collect();
            write_saved_tabs(&self.cfg_dir.join("sessions.json"), &tabs);
        }
        let mut patch = Map::new();
        patch.insert("split_enabled".into(), json!(self.split_on));
        let pos = unsafe { gtk_paned_get_position(self.content_paned) };
        if pos > 0 {
            patch.insert("split_pos".into(), json!(pos));
        }
        let collapsed: Vec<Value> = self.collapsed_groups.iter().map(|s| json!(s)).collect();
        patch.insert("collapsed_groups".into(), Value::Array(collapsed));
        let _ = save_settings(&self.cfg_dir.join("settings.json"), &patch);
    }

    pub fn on_quit(&mut self) {
        self.save_state_soon();
        if let Some(mut mp) = self.mirror_poller.take() {
            mp.stop();
        }
        if let Some(srv) = self.server.take() {
            srv.stop();
        }
        if self.tailscale_published {
            self.tailscale_published = false;
            let _ = tailscale::serve_unpublish();
        }
    }

    fn respawn_tab_terminal(&mut self, id: &str) {
        let Some(idx) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        let saved = self.tabs[idx].saved.clone();
        let tp = self.build_and_spawn_terminal(id, &saved);
        let new_w = tp.container;
        self.tabs[idx].saved.asleep = false;
        self.tabs[idx].exited = false;
        self.tabs[idx].started = true;
        self.tabs[idx].last_status = "idle".to_string();
        self.tabs[idx].needs_ack = false;
        self.tabs[idx].content = Some(TabContent::Terminal(tp));
        unsafe { gtk_label_set_text(self.tabs[idx].status_lbl, cstr("").as_ptr()) };

        let mounted_frame = if self.active_left.as_deref() == Some(id) {
            Some(self.left_frame)
        } else if self.split_on && self.active_right.as_deref() == Some(id) {
            Some(self.right_frame)
        } else {
            None
        };
        if let Some(frame) = mounted_frame {
            container_clear(frame);
            unsafe {
                gtk_container_add(frame, new_w);
                gtk_widget_show_all(frame);
            }
        }
    }

    fn build_saved_tab_from_api(&mut self, body: &Value) -> SavedTab {
        let kind = body.get("kind").and_then(|v| v.as_str()).unwrap_or("shell");
        let name = body.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
        let cwd_raw = body.get("cwd").and_then(|v| v.as_str()).unwrap_or("~").trim();
        let cwd = if cwd_raw.is_empty() { "~" } else { cwd_raw };
        let grp_raw = body.get("group").and_then(|v| v.as_str()).unwrap_or("").trim();
        let color = (!grp_raw.is_empty()).then(|| grp_raw.to_string());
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
                let use_tmux = self
                    .settings
                    .get("ai_use_tmux")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                let bypass = self
                    .settings
                    .get("ai_claude_bypass")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let ts = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let sess_name = format!("ai-{cli}-{ts}");
                let argv = build_ai_argv(cli, &sess_name, use_tmux, bypass);
                SavedTab {
                    label: if name.is_empty() { cli.into() } else { name.into() },
                    sub: cwd.into(),
                    icon: if use_tmux {
                        "tabit-ai-tmux".into()
                    } else {
                        "utilities-terminal-symbolic".into()
                    },
                    argv,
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
            "note" => {
                let fp = body
                    .get("file_path")
                    .and_then(|v| v.as_str())
                    .unwrap_or("~/note.md")
                    .trim();
                let resolved = expand_tilde(if fp.is_empty() { "~/note.md" } else { fp });
                SavedTab {
                    label: if name.is_empty() { "note".into() } else { name.into() },
                    sub: fp.into(),
                    icon: "text-x-generic-symbolic".into(),
                    argv: vec!["__tabit_note__".into(), resolved],
                    cwd: "~".into(),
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
                let port = body
                    .get("port")
                    .and_then(|v| v.as_str())
                    .unwrap_or("/dev/ttyUSB0")
                    .trim();
                let baud = body
                    .get("baud")
                    .and_then(|v| v.as_str())
                    .unwrap_or("115200")
                    .trim();
                let screen_sh = self.cfg_dir.join("screen.sh");
                let argv = if screen_sh.is_file() {
                    vec![
                        "bash".into(),
                        screen_sh.to_string_lossy().into(),
                        port.into(),
                        baud.into(),
                    ]
                } else {
                    vec!["picocom".into(), "-b".into(), baud.into(), port.into()]
                };
                SavedTab {
                    label: if name.is_empty() { port.into() } else { name.into() },
                    sub: format!("{port} @ {baud}"),
                    icon: "network-wired-symbolic".into(),
                    argv,
                    cwd: "~".into(),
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
            "connect" => {
                let sn = body.get("sn").and_then(|v| v.as_str()).unwrap_or("").trim();
                let env_s = body.get("env").and_then(|v| v.as_str()).unwrap_or("").trim();
                let conn_py = ssh_tool_dir().join("connect.py");
                let mut argv = vec![
                    "python3".into(),
                    conn_py.to_string_lossy().into(),
                    "--sn".into(),
                    sn.into(),
                ];
                if !env_s.is_empty() {
                    argv.push("--env".into());
                    argv.push(env_s.into());
                }
                SavedTab {
                    label: if name.is_empty() { sn.into() } else { name.into() },
                    sub: if env_s.is_empty() {
                        sn.into()
                    } else {
                        format!("{sn} ({env_s})")
                    },
                    icon: "network-server-symbolic".into(),
                    argv,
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
                sub: cwd.into(),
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
                for t in &self.tabs {
                    let color = t.saved.color.clone().unwrap_or_default();
                    let kind = if t.saved.is_ai() {
                        "ai"
                    } else if t.saved.is_note() {
                        "note"
                    } else if t.saved.is_connect() {
                        "connect"
                    } else if t.saved.icon == "network-wired-symbolic" {
                        "serial"
                    } else {
                        "shell"
                    };
                    let mut obj = json!({
                        "id": t.id,
                        "title": t.saved.label,
                        "sub": t.saved.sub,
                        "type": kind,
                        "group": color,
                        "exited": t.exited,
                        "can_send": !t.saved.is_note() && !t.exited,
                    });
                    if kind == "ai" {
                        obj["ai_status"] = json!(t.last_status);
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
                (
                    200,
                    json!({
                        "time": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
                        "version": format!("v{}", env!("CARGO_PKG_VERSION")),
                        "send": self.settings.get("remote_send").and_then(|v| v.as_bool()).unwrap_or(false),
                        "files": self.settings.get("remote_files").and_then(|v| v.as_bool()).unwrap_or(false),
                        "connect": has_ssh_tool(),
                        "colors": colors,
                        "color_hex": color_hex,
                        "clis": ["claude", "codex", "grok", "agy"],
                        "accounts": [],
                        "groups": groups,
                        "tabs": tabs,
                    }),
                )
            }
            GuiCommand::Screen {
                id,
                color,
                back,
                cols: _cols,
                rows: _rows,
            } => {
                let Some(t) = self.tabs.iter().find(|t| t.id == id) else {
                    return (404, json!({ "error": "no such tab" }));
                };
                if let Some(ref sess) = t.saved.tmux_session() {
                    if let Some(lines) = tmux_capture_pane(sess, color, back) {
                        return (
                            200,
                            json!({
                                "id": t.id,
                                "title": t.saved.label,
                                "sub": t.saved.sub,
                                "ai_status": t.last_status,
                                "lines": lines,
                            }),
                        );
                    }
                }
                if let Some(vte) = t.vte() {
                    let txt = vte.text_all().unwrap_or_default();
                    let lines: Vec<&str> = txt.lines().collect();
                    return (
                        200,
                        json!({
                            "id": t.id,
                            "title": t.saved.label,
                            "sub": t.saved.sub,
                            "ai_status": t.last_status,
                            "lines": lines,
                        }),
                    );
                }
                (409, json!({ "error": "not a terminal tab" }))
            }
            GuiCommand::Act { id, op, body } => {
                if op == "ack" {
                    if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
                        t.needs_ack = false;
                        return (200, json!({ "ok": true }));
                    }
                    return (404, json!({ "error": "no such tab" }));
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
                let Some(t) = self.tabs.iter().find(|t| t.id == id) else {
                    return (404, json!({ "error": "no such tab" }));
                };
                let Some(vte) = t.vte() else {
                    return (409, json!({ "error": "not a terminal tab" }));
                };
                match op.as_str() {
                    "send" => {
                        let raw = body.get("text").and_then(|v| v.as_str()).unwrap_or("");
                        let Some(clean) = sanitize_remote_text(raw) else {
                            return (400, json!({ "error": "text must be 1..20000 characters" }));
                        };
                        if clean.contains('\n') || clean.len() > 120 {
                            let bracketed = format!("\x1b[200~{clean}\x1b[201~");
                            vte.feed_child(bracketed.as_bytes());
                            let tid = id.clone();
                            timeout_add(40, move || {
                                GTK_APP.with(|cell| {
                                    if let Some(ref rc) = *cell.borrow() {
                                        if let Ok(b) = rc.try_borrow() {
                                            if let Some(v) = b.tabs.iter().find(|t| t.id == tid).and_then(|t| t.vte()) {
                                                v.feed_child(b"\r");
                                            }
                                        }
                                    }
                                });
                                false
                            });
                        } else {
                            vte.feed_child(format!("{clean}\r").as_bytes());
                        }
                        (200, json!({ "ok": true }))
                    }
                    "type" => {
                        let raw = body.get("text").and_then(|v| v.as_str()).unwrap_or("");
                        let clean: String = raw
                            .chars()
                            .filter(|&c| c >= ' ' && c != '\x7f')
                            .collect();
                        if clean.is_empty() || clean.chars().count() > 2000 {
                            return (400, json!({ "error": "text must be 1..2000 characters" }));
                        }
                        vte.feed_child(clean.as_bytes());
                        (200, json!({ "ok": true }))
                    }
                    "key" => {
                        let k = body.get("key").and_then(|v| v.as_str()).unwrap_or("");
                        let bytes: &[u8] = match k {
                            "enter" => b"\r",
                            "esc" => b"\x1b",
                            "up" => b"\x1bOA",
                            "down" => b"\x1bOB",
                            "right" => b"\x1bOC",
                            "left" => b"\x1bOD",
                            "tab" => b"\t",
                            "backspace" => b"\x7f",
                            "space" => b" ",
                            "ctrl-c" => b"\x03",
                            "ctrl-d" => b"\x04",
                            "ctrl-z" => b"\x1a",
                            "ctrl-l" => b"\x0c",
                            "ctrl-u" => b"\x15",
                            other if other.len() == 1 => other.as_bytes(),
                            _ => return (400, json!({ "error": "unknown key" })),
                        };
                        vte.feed_child(bytes);
                        (200, json!({ "ok": true }))
                    }
                    _ => (200, json!({ "ok": true })),
                }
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
                match op.as_str() {
                "new" => {
                    let saved = self.build_saved_tab_from_api(&body);
                    let id = self.create_and_focus_tab(saved);
                    (200, json!({ "ok": true, "id": id }))
                }
                "close" => {
                    if let Some(id) = target {
                        if !self.tabs.iter().any(|t| t.id == id) {
                            return (404, json!({ "error": "no such tab" }));
                        }
                        self.close_tab(&id, true);
                        (200, json!({ "ok": true }))
                    } else {
                        (404, json!({ "error": "no such tab" }))
                    }
                }
                "rename" => {
                    if let (Some(id), Some(name)) = (target, body.get("name").and_then(|v| v.as_str())) {
                        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
                            t.saved.label = name.trim().to_string();
                            unsafe { gtk_label_set_text(t.title_lbl, cstr(&t.saved.label).as_ptr()) };
                            self.save_state_soon();
                            return (200, json!({ "ok": true }));
                        }
                    }
                    (404, json!({ "error": "no such tab" }))
                }
                "group" => {
                    let Some(id) = target else {
                        return (404, json!({ "error": "no such tab" }));
                    };
                    if !self.tabs.iter().any(|t| t.id == id) {
                        return (404, json!({ "error": "no such tab" }));
                    }
                    let color = body
                        .get("color")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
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
                    let delta = if let Some(d) = body.get("delta").and_then(|v| v.as_i64()) {
                        d as isize
                    } else if body.get("dir").and_then(|v| v.as_str()) == Some("up") {
                        -1
                    } else {
                        1
                    };
                    self.move_tab(&id, delta);
                    (200, json!({ "ok": true }))
                }
                "groupop" => {
                    let Some(color) = target else {
                        return (404, json!({ "error": "no such group" }));
                    };
                    let gop = body.get("op").and_then(|v| v.as_str()).unwrap_or("");
                    match gop {
                        "rename" => {
                            let new_name = body.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
                            if new_name.is_empty() {
                                self.group_names.remove(&color);
                            } else {
                                self.group_names.insert(color, json!(new_name));
                            }
                            let mut p = Map::new();
                            p.insert("group_names".into(), Value::Object(self.group_names.clone()));
                            let _ = save_settings(&self.cfg_dir.join("settings.json"), &p);
                            self.rebuild_sidebar();
                            (200, json!({ "ok": true }))
                        }
                        "collapse" | "toggle" => {
                            self.toggle_group_collapse(&color);
                            (200, json!({ "ok": true }))
                        }
                        "ungroup" => {
                            for t in &mut self.tabs {
                                if t.saved.color.as_deref() == Some(&color) {
                                    remove_class(t.group_bar, &format!("grp-{color}"));
                                    t.saved.color = None;
                                }
                            }
                            self.collapsed_groups.remove(&color);
                            self.rebuild_sidebar();
                            self.save_state_soon();
                            (200, json!({ "ok": true }))
                        }
                        _ => (400, json!({ "error": "unknown group op" })),
                    }
                }
                _ => (200, json!({ "ok": true })),
                }
            }
            GuiCommand::TabOps { op, target, body } => match op.as_str() {
                "list_ai" => {
                    let gnames = Value::Object(self.group_names.clone());
                    let rows: Vec<Value> = self
                        .tabs
                        .iter()
                        .filter(|t| t.saved.is_ai())
                        .map(|t| {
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
                                "account": "",
                                "effort": "",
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
                "new" | "close" | "rename" => {
                    self.handle_bridge_cmd(GuiCommand::Manage { op, target, body })
                }
                "hook" => {
                    let Some(id) = target else {
                        return (404, json!({ "error": "no such tab" }));
                    };
                    let Some(t) = self.tabs.iter().find(|t| t.id == id) else {
                        return (404, json!({ "error": "no such tab" }));
                    };
                    let cli = t.cli_hint();
                    let sess = t.saved.tmux_session();
                    let key = sess.as_deref().unwrap_or(&t.id);
                    let transcript = resolve_tab_transcript(&hooks_dir(), key, cli, &t.saved.argv);
                    let screen = if matches!(t.last_status.as_str(), "blocked" | "asking" | "waiting") {
                        sess.as_deref()
                            .and_then(|s| tmux_capture_pane(s, false, 40))
                            .or_else(|| t.vte().map(|v| v.bottom_lines(40)))
                            .unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    (
                        200,
                        json!({
                            "id": t.id,
                            "title": t.saved.label,
                            "cli": cli,
                            "status": t.last_status,
                            "asleep": t.saved.asleep,
                            "exited": t.exited,
                            "bg": [],
                            "transcript": transcript,
                            "screen": screen,
                        }),
                    )
                }
                "switch" => {
                    let Some(id) = target else {
                        return (404, json!({ "error": "no such tab" }));
                    };
                    let cli = body.get("cli").and_then(|v| v.as_str()).unwrap_or("");
                    if !matches!(cli, "claude" | "codex" | "grok" | "agy") {
                        return (400, json!({ "error": "unsupported cli" }));
                    }
                    let Some(idx) = self.tabs.iter().position(|t| t.id == id) else {
                        return (404, json!({ "error": "no such tab" }));
                    };
                    if !self.tabs[idx].saved.is_ai() {
                        return (404, json!({ "error": "that is not an AI tab" }));
                    }
                    if let Some(old_sess) = self.tabs[idx].saved.tmux_session() {
                        tmux_kill_session(&old_sess);
                    }
                    let use_tmux = self
                        .settings
                        .get("ai_use_tmux")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(true);
                    let bypass = self
                        .settings
                        .get("ai_claude_bypass")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let ts = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    self.tabs[idx].saved.argv = build_ai_argv(cli, &format!("ai-{cli}-{ts}"), use_tmux, bypass);
                    self.respawn_tab_terminal(&id);
                    self.save_state_soon();
                    (200, json!({ "ok": true, "resumed": false }))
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
                        self.respawn_tab_terminal(&id);
                        self.save_state_soon();
                    }
                    (200, json!({ "ok": true }))
                }
                "sessions" => (200, json!({ "sessions": [] })),
                "bg_list" => (200, json!({ "tasks": [] })),
                "send" => self.handle_bridge_cmd(GuiCommand::Act {
                    id: target.unwrap_or_default(),
                    op: "send".into(),
                    body,
                }),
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
                            "version": format!("v{} · Develop Preview", env!("CARGO_PKG_VERSION")),
                            "update_channel": self.settings.get("update_channel").and_then(|v| v.as_str()).unwrap_or("develop"),
                            "settings": {
                                "ai_use_tmux": self.settings.get("ai_use_tmux").and_then(|v| v.as_bool()).unwrap_or(true),
                                "ai_claude_bypass": self.settings.get("ai_claude_bypass").and_then(|v| v.as_bool()).unwrap_or(false),
                                "ai_fresh_on_restore": self.settings.get("ai_fresh_on_restore").and_then(|v| v.as_bool()).unwrap_or(false),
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
                                "error": "only the AI defaults (true or false), release channel (stable or develop), and upload cleaning (1..3650 days)"
                            }),
                        );
                    }
                    let _ = save_settings(&self.cfg_dir.join("settings.json"), m);
                    let updated = load_settings(&self.cfg_dir.join("settings.json"));
                    self.apply_settings(&updated);
                    (200, json!({ "ok": true }))
                }
                "uploads-clean" => {
                    let keep_days = body
                        .get("keep_days")
                        .and_then(|v| v.as_u64())
                        .or_else(|| {
                            self.settings
                                .get("uploads_keep_days")
                                .and_then(|v| v.as_u64())
                        })
                        .unwrap_or(30);
                    let (removed, bytes) = uploads_clean(&share_dir().join("uploads"), keep_days);
                    (200, json!({ "ok": true, "removed": removed, "bytes": bytes }))
                }
                "update-check" => {
                    let ch = body
                        .get("channel")
                        .and_then(|v| v.as_str())
                        .or_else(|| {
                            self.settings
                                .get("update_channel")
                                .and_then(|v| v.as_str())
                        })
                        .unwrap_or("develop");
                    match check_latest_for_channel(ch) {
                        Ok(Some((rel, asset_url))) => {
                            let info = json!({
                                "available": true,
                                "tag": rel.tag_name,
                                "name": rel.name,
                                "notes": rel.body,
                                "asset_url": asset_url,
                            });
                            *self.update_state.lock().unwrap() = Some(info.clone());
                            (200, info)
                        }
                        Ok(None) => {
                            let info = json!({ "available": false });
                            *self.update_state.lock().unwrap() = Some(info.clone());
                            (200, info)
                        }
                        Err(e) => (502, json!({ "error": e })),
                    }
                }
                "update" => {
                    let ch = body
                        .get("channel")
                        .and_then(|v| v.as_str())
                        .or_else(|| {
                            self.settings
                                .get("update_channel")
                                .and_then(|v| v.as_str())
                        })
                        .unwrap_or("develop")
                        .to_string();
                    let st = Arc::clone(&self.update_state);
                    *st.lock().unwrap() = Some(json!({ "status": "running", "channel": ch }));
                    std::thread::spawn(move || {
                        let res = check_latest_for_channel(&ch).and_then(|opt| {
                            let Some((rel, url)) = opt else {
                                return Err("no release found for channel".into());
                            };
                            run_release_upgrade(&rel, url.as_deref())
                        });
                        match res {
                            Ok(msg) => {
                                *st.lock().unwrap() = Some(json!({ "status": "done", "message": msg }));
                            }
                            Err(e) => {
                                *st.lock().unwrap() = Some(json!({ "status": "error", "error": e }));
                            }
                        }
                    });
                    (200, json!({ "ok": true, "status": "running" }))
                }
                "restart" => {
                    self.save_state_soon();
                    timeout_add(300, || {
                        if let Ok(exe) = std::env::current_exe() {
                            let _ = std::process::Command::new(exe).exec();
                        }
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

fn prompt_two_fields_win(win: *mut c_void, title: &str, l1: &str, v1: &str, l2: &str, v2: &str) -> Option<(String, String)> {
    let dlg = unsafe { gtk_dialog_new() };
    unsafe {
        gtk_window_set_title(dlg, cstr(title).as_ptr());
        gtk_window_set_transient_for(dlg, win);
        gtk_window_set_modal(dlg, 1);
        gtk_window_set_position(dlg, GTK_WIN_POS_CENTER_ON_PARENT);
        gtk_dialog_add_button(dlg, cstr("Cancel").as_ptr(), GTK_RESPONSE_CANCEL);
        gtk_dialog_add_button(dlg, cstr("OK").as_ptr(), GTK_RESPONSE_OK);
    }
    let area = unsafe { gtk_dialog_get_content_area(dlg) };
    let e1 = unsafe { gtk_entry_new() };
    let e2 = unsafe { gtk_entry_new() };
    unsafe {
        gtk_entry_set_text(e1, cstr(v1).as_ptr());
        gtk_entry_set_text(e2, cstr(v2).as_ptr());
        gtk_box_pack_start(area, gtk_label_new(cstr(l1).as_ptr()), 0, 0, 2);
        gtk_box_pack_start(area, e1, 0, 0, 4);
        gtk_box_pack_start(area, gtk_label_new(cstr(l2).as_ptr()), 0, 0, 2);
        gtk_box_pack_start(area, e2, 0, 0, 4);
        gtk_widget_show_all(dlg);
    }
    let r = unsafe { gtk_dialog_run(dlg) };
    let res = if r == GTK_RESPONSE_OK {
        let a = unsafe { ptr_to_string(gtk_entry_get_text(e1)) };
        let b = unsafe { ptr_to_string(gtk_entry_get_text(e2)) };
        Some((a, b))
    } else {
        None
    };
    unsafe { gtk_widget_destroy(dlg) };
    res
}

fn build_ai_argv(cli: &str, sess_name: &str, use_tmux: bool, bypass: bool) -> Vec<String> {
    let mut inner = vec![cli.to_string()];
    if cli == "claude" {
        if bypass {
            inner.push("--dangerously-skip-permissions".into());
        }
        let hooks = share_dir().join("claude-hooks.json");
        if hooks.is_file() {
            inner.push("--settings".into());
            inner.push(hooks.to_string_lossy().into_owned());
        }
    }
    if use_tmux {
        let mut argv = vec![
            "tmux".into(),
            "new-session".into(),
            "-A".into(),
            "-s".into(),
            sess_name.into(),
        ];
        argv.extend(inner);
        argv
    } else {
        inner
    }
}

fn sanitize_remote_text(raw: &str) -> Option<String> {
    let clean: String = raw
        .chars()
        .filter(|&c| c == '\n' || c == '\t' || (c >= ' ' && c != '\x7f'))
        .collect();
    if clean.trim().is_empty() || clean.chars().count() > 20_000 {
        None
    } else {
        Some(clean)
    }
}

fn validate_remote_settings_patch(m: &Map<String, Value>) -> bool {
    m.iter().all(|(k, v)| match k.as_str() {
        "ai_use_tmux" | "ai_claude_bypass" | "ai_fresh_on_restore" | "uploads_auto_clean" => {
            v.is_boolean()
        }
        "update_channel" => v
            .as_str()
            .is_some_and(|s| s == "stable" || s == "develop"),
        "uploads_keep_days" => v
            .as_u64()
            .is_some_and(|n| (1..=3650).contains(&n)),
        _ => false,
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

pub fn touch_hooks_dir() {
    let dir = hooks_dir();
    let _ = fs::create_dir_all(&dir);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    }
}
