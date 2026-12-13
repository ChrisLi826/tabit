//! Main native GTK3 + VTE desktop application (`TabitApp`).

use crate::ai_monitor::{hooks_dir, AiTracker, PressureGuard};
use crate::bridge_impl::{GuiCommand, GtkTabitBridge};
use crate::note::NotePane;
use crate::session::{
    expand_tilde, load_saved_tabs, resolve_data_dir, spawn_argv_for, tmux_capture_pane,
    tmux_kill_session, write_saved_tabs, SavedTab,
};
use crate::settings_dialog::{ensure_local_key_file, show_settings_dialog};
use crate::theme::{all_group_colors, build_theme_css, get_theme, group_label};
use libc::{c_long, c_void};
use serde_json::{json, Map, Value};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::ptr;
use std::rc::Rc;
use std::sync::{Arc, OnceLock};
use tabit_core::agent_detect::ManifestStore;
use tabit_core::config::{config_dir, load_settings, save_settings};
use tabit_server::bridge::TabitBridge;
use tabit_server::tailscale;
use tabit_server::{AppRouter, ChatService, ServerConfig, TabitServer};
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
    gtk_menu_popup_at_pointer, gtk_menu_shell_append, gtk_paned_get_position, gtk_paned_new,
    gtk_paned_pack1, gtk_paned_pack2, gtk_paned_set_position, gtk_scrolled_window_new,
    gtk_scrolled_window_set_policy, gtk_separator_menu_item_new, gtk_widget_destroy,
    gtk_widget_get_parent, gtk_widget_grab_focus, gtk_widget_hide, gtk_widget_set_can_focus,
    gtk_widget_set_hexpand, gtk_widget_set_no_show_all, gtk_widget_set_size_request,
    gtk_widget_set_vexpand, gtk_widget_show, gtk_widget_show_all, gtk_window_new, gtk_window_present, gtk_window_set_default_size, gtk_window_set_icon,
    gtk_window_set_modal, gtk_window_set_position, gtk_window_set_title,
    gtk_window_set_transient_for, pixbuf_from_svg, ptr_to_string, remove_class, GDK_CONTROL_MASK,
    GDK_SHIFT_MASK, GTK_ORIENTATION_HORIZONTAL, GTK_ORIENTATION_VERTICAL, GTK_POLICY_AUTOMATIC,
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
    pub settings: Map<String, Value>,
    pub group_names: Map<String, Value>,
    pub collapsed_groups: HashSet<String>,
    pub tabs: Vec<TabEntry>,
    pub group_header_rows: Vec<*mut c_void>,
    pub active_left: Option<String>,
    pub active_right: Option<String>,
    pub split_on: bool,
    pub focus_pane: &'static str,
    pub next_id_seq: usize,
    pub filter_text: String,
    pub pressure_guard: PressureGuard,
    pub server: Option<TabitServer>,
    pub chat_service: Option<Arc<ChatService>>,
    pub bridge: Option<Arc<dyn TabitBridge>>,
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
            settings,
            group_names,
            collapsed_groups,
            tabs: Vec::new(),
            group_header_rows: Vec::new(),
            active_left: None,
            active_right: None,
            split_on,
            focus_pane: "left",
            next_id_seq: 1,
            filter_text: String::new(),
            pressure_guard: PressureGuard::new(),
            server: None,
            chat_service: None,
            bridge: None,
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

        // 2-second AI monitor & PSI memory pressure timer (zero RWX leak)
        timeout_add(2000, || {
            GTK_APP.with(|cell| {
                if let Some(ref a) = *cell.borrow() {
                    a.borrow_mut().tick_ai_monitor();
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
            a_flt.borrow_mut().apply_filter(&txt);
        });

        let a_sh = Rc::clone(app);
        connect_void(btn_shell, "clicked", move || {
            a_sh.borrow_mut().prompt_new_shell();
        });
        let a_ai = Rc::clone(app);
        connect_void(btn_ai, "clicked", move || {
            a_ai.borrow_mut().prompt_new_ai();
        });
        let a_nt = Rc::clone(app);
        connect_void(btn_note, "clicked", move || {
            a_nt.borrow_mut().prompt_new_note();
        });
        let a_cn = Rc::clone(app);
        connect_void(btn_connect, "clicked", move || {
            a_cn.borrow_mut().prompt_new_connect();
        });
        let a_sp = Rc::clone(app);
        connect_void(btn_split, "clicked", move || {
            a_sp.borrow_mut().toggle_split();
        });
        let a_st = Rc::clone(app);
        connect_void(btn_settings, "clicked", move || {
            let win_ptr = a_st.borrow().win;
            let a_cb = Rc::clone(&a_st);
            show_settings_dialog(win_ptr, move |updated| {
                a_cb.borrow_mut().apply_settings(updated);
            });
        });
        let a_ch = Rc::clone(app);
        connect_void(btn_chat, "clicked", move || {
            a_ch.borrow().open_remote_browser();
        });

        let a_fp = Rc::clone(app);
        connect_void(find_prev_btn, "clicked", move || {
            a_fp.borrow().terminal_find(false);
        });
        let a_fn = Rc::clone(app);
        connect_void(find_next_btn, "clicked", move || {
            a_fn.borrow().terminal_find(true);
        });
        let a_fa = Rc::clone(app);
        connect_void(find_entry, "activate", move || {
            a_fa.borrow().terminal_find(true);
        });
        let a_fc = Rc::clone(app);
        connect_void(find_close_btn, "clicked", move || {
            let b = a_fc.borrow();
            unsafe { gtk_widget_hide(b.find_bar) };
            b.focus_active_content();
        });

        // Keyboard shortcuts on main window
        let a_key = Rc::clone(app);
        connect_event(win, "key-press-event", move |ev| {
            let (kv, state) = event_key(ev);
            a_key.borrow_mut().handle_window_key(kv, state)
        });
    }

    pub fn sync_server(&mut self) {
        let enabled = self
            .settings
            .get("remote_enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if !enabled {
            if let Some(srv) = self.server.take() {
                srv.stop();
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
            self.data_dir.clone(),
            self.cfg_dir.clone(),
            Box::new(|cmd| {
                GtkTabitBridge::dispatch_on_idle(move || {
                    GTK_APP.with(|cell| {
                        let b = cell.borrow();
                        let Some(ref rc) = *b else {
                            return (503, json!({ "error": "shutting down" }));
                        };
                        let res = rc.borrow_mut().handle_bridge_cmd(cmd);
                        res
                    })
                })
            }),
        ));
        let chat = ChatService::new(Arc::clone(&bridge), sock.clone(), owner.clone());
        let router = Arc::new(AppRouter::new(Arc::clone(&bridge), Arc::clone(&chat)));
        if let Ok(srv) = TabitServer::start(
            router,
            ServerConfig {
                unix_sock: Some(sock),
                owner,
                local_bind: Some(format!("127.0.0.1:{local_port}")),
                local_key,
            },
        ) {
            self.server = Some(srv);
            self.chat_service = Some(chat);
            self.bridge = Some(bridge);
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

    pub fn next_id(&mut self) -> String {
        let id = format!("tab-{}", self.next_id_seq);
        self.next_id_seq += 1;
        id
    }

    pub fn restore_sessions(&mut self) {
        let saved = load_saved_tabs(&self.cfg_dir.join("sessions.json"));
        if saved.is_empty() {
            let def = SavedTab {
                label: "bash".to_string(),
                sub: "~".to_string(),
                icon: "utilities-terminal-symbolic".to_string(),
                argv: vec![],
                cwd: "~".to_string(),
                color: None,
                asleep: false,
                preview: false,
                ai_sessions: None,
                tg: false,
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

    pub fn add_tab(&mut self, saved: SavedTab, spawn_now: bool) -> String {
        let id = self.next_id();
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
                    rc.borrow_mut().close_tab(&id_close, true);
                }
            });
        });

        let id_ctx = id.clone();
        connect_event(row, "button-press-event", move |ev| {
            let (btn, _st) = event_button(ev);
            if btn == 3 {
                GTK_APP.with(|cell| {
                    if let Some(ref rc) = *cell.borrow() {
                        rc.borrow().show_tab_context_menu(&id_ctx, ev);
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
            let path = saved
                .extra
                .get("file_path")
                .and_then(|v| v.as_str())
                .or_else(|| {
                    saved
                        .label
                        .starts_with('/')
                        .then_some(saved.label.as_str())
                })
                .map(|p| PathBuf::from(expand_tilde(p)));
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
                    rc.borrow_mut().mark_exited(&id_exit);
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
        for hdr in self.group_header_rows.drain(..) {
            unsafe { gtk_widget_destroy(hdr) };
        }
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
                                    rc.borrow_mut().toggle_group_collapse(&c_click);
                                }
                            });
                            return true;
                        }
                        false
                    });
                    self.group_header_rows.push(hdr_row);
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
            if let Some(sess) = removed.saved.tmux_session() {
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

        for t in &mut self.tabs {
            if !t.saved.is_ai() {
                continue;
            }
            let is_sel = selected_id.as_deref() == Some(t.id.as_str());
            let sess = t.saved.tmux_session().map(str::to_string);
            let lines = t
                .vte()
                .map(|v| v.bottom_lines(18))
                .unwrap_or_default();
            let cli = t.cli_hint().to_string();
            let title = t.saved.label.clone();
            let asleep = t.saved.asleep;
            let exited = t.exited;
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
            if st != t.last_status {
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
            ("Close tab", "close"),
            ("Put to sleep", "sleep"),
            ("Split right / focus left", "split"),
        ];
        for (lbl, op) in items {
            let mi = unsafe { gtk_menu_item_new_with_label(cstr(lbl).as_ptr()) };
            unsafe { gtk_menu_shell_append(menu, mi) };
            let id_c = id.to_string();
            let op_s = op.to_string();
            connect_void(mi, "activate", move || {
                GTK_APP.with(|cell| {
                    if let Some(ref rc) = *cell.borrow() {
                        let mut app = rc.borrow_mut();
                        match op_s.as_str() {
                            "rename" => app.prompt_rename_tab(&id_c),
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

    fn handle_window_key(&mut self, kv: u32, state: u32) -> bool {
        let ctrl = (state & GDK_CONTROL_MASK) != 0;
        let shift = (state & GDK_SHIFT_MASK) != 0;
        if !ctrl {
            return false;
        }
        // GDK keyvals: 'C'=0x43, 'c'=0x63, 'V'=0x56, 'v'=0x76, 'F'=0x46, 'f'=0x66,
        // 's'=0x73, 't'=0x74, 'w'=0x77, '+'=0x2b, '='=0x3d, '-'=0x2d, '0'=0x30
        if shift && (kv == 0x43 || kv == 0x63) {
            if let Some(vte) = self.active_vte() {
                vte.copy_clipboard();
                return true;
            }
        }
        if shift && (kv == 0x56 || kv == 0x76) {
            if let Some(vte) = self.active_vte() {
                vte.paste_clipboard();
                return true;
            }
        }
        if shift && (kv == 0x46 || kv == 0x66) {
            unsafe {
                gtk_widget_show_all(self.find_bar);
                gtk_widget_grab_focus(self.find_entry);
            }
            return true;
        }
        if kv == 0x73 {
            // Ctrl+S on active note
            let aid = self.active_left.clone();
            if let Some(id) = aid {
                if let Some(t) = self.tabs.iter().find(|t| t.id == id) {
                    if let Some(TabContent::Note(ref np)) = t.content {
                        np.save();
                        return true;
                    }
                }
            }
        }
        if kv == 0x66 {
            // Ctrl+F on active note
            let aid = self.active_left.clone();
            if let Some(id) = aid {
                if let Some(t) = self.tabs.iter().find(|t| t.id == id) {
                    if let Some(TabContent::Note(ref np)) = t.content {
                        np.show_find();
                        return true;
                    }
                }
            }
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

    fn prompt_two_fields(&self, title: &str, l1: &str, v1: &str, l2: &str, v2: &str) -> Option<(String, String)> {
        let dlg = unsafe { gtk_dialog_new() };
        unsafe {
            gtk_window_set_title(dlg, cstr(title).as_ptr());
            gtk_window_set_transient_for(dlg, self.win);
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

    fn prompt_new_shell(&mut self) {
        if let Some((name, cwd)) = self.prompt_two_fields("New Shell", "Title:", "bash", "Folder:", "~") {
            let saved = SavedTab {
                label: if name.trim().is_empty() { "bash".into() } else { name.trim().into() },
                sub: cwd.trim().into(),
                icon: "utilities-terminal-symbolic".into(),
                argv: vec![],
                cwd: if cwd.trim().is_empty() { "~".into() } else { cwd.trim().into() },
                color: None,
                asleep: false,
                preview: false,
                ai_sessions: None,
                tg: false,
                hunt: false,
                track_cwd: true,
                extra: Map::new(),
            };
            let id = self.add_tab(saved, true);
            self.rebuild_sidebar();
            if let Some(row) = self.tabs.iter().find(|t| t.id == id).map(|t| t.row) {
                unsafe { gtk_list_box_select_row(self.listbox, row) };
            }
            self.mount_tab_in_focused_pane(&id);
            self.save_state_soon();
        }
    }

    fn prompt_new_ai(&mut self) {
        let dlg = unsafe { gtk_dialog_new() };
        unsafe {
            gtk_window_set_title(dlg, cstr("New AI Session").as_ptr());
            gtk_window_set_transient_for(dlg, self.win);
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
        for (c, _) in all_group_colors().iter().take(20) {
            let lbl = group_label(c, Some(&Value::Object(self.group_names.clone())));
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
        if unsafe { gtk_dialog_run(dlg) } == GTK_RESPONSE_OK {
            let cli = unsafe { ptr_to_string(gtk_combo_box_get_active_id(cli_cb)) };
            let title = unsafe { ptr_to_string(gtk_entry_get_text(name_e)) };
            let cwd = unsafe { ptr_to_string(gtk_entry_get_text(cwd_e)) };
            let grp = unsafe { ptr_to_string(gtk_combo_box_get_active_id(grp_cb)) };
            let use_tmux = self
                .settings
                .get("ai_use_tmux")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let sess_name = format!(
                "ai-{}-{}",
                cli,
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0)
            );
            let argv = if use_tmux {
                vec![
                    "tmux".to_string(),
                    "new-session".to_string(),
                    "-A".to_string(),
                    "-s".to_string(),
                    sess_name,
                    cli.clone(),
                ]
            } else {
                vec![cli.clone()]
            };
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
                tg: false,
                hunt: false,
                track_cwd: false,
                extra: Map::new(),
            };
            let id = self.add_tab(saved, true);
            self.rebuild_sidebar();
            if let Some(row) = self.tabs.iter().find(|t| t.id == id).map(|t| t.row) {
                unsafe { gtk_list_box_select_row(self.listbox, row) };
            }
            self.mount_tab_in_focused_pane(&id);
            self.save_state_soon();
        }
        unsafe { gtk_widget_destroy(dlg) };
    }

    fn prompt_new_note(&mut self) {
        if let Some((title, path)) = self.prompt_two_fields("New Note", "Title:", "note", "File path:", "~/note.md") {
            let mut extra = Map::new();
            extra.insert("file_path".into(), json!(path.trim()));
            let saved = SavedTab {
                label: if title.trim().is_empty() { "note".into() } else { title.trim().into() },
                sub: path.trim().into(),
                icon: "text-x-generic-symbolic".into(),
                argv: vec![],
                cwd: "~".into(),
                color: None,
                asleep: false,
                preview: false,
                ai_sessions: None,
                tg: false,
                hunt: false,
                track_cwd: false,
                extra,
            };
            let id = self.add_tab(saved, true);
            self.rebuild_sidebar();
            if let Some(row) = self.tabs.iter().find(|t| t.id == id).map(|t| t.row) {
                unsafe { gtk_list_box_select_row(self.listbox, row) };
            }
            self.mount_tab_in_focused_pane(&id);
            self.save_state_soon();
        }
    }

    fn prompt_new_connect(&mut self) {
        if let Some((title, cmd)) = self.prompt_two_fields("New Connection", "Title:", "serial", "Command:", "picocom -b 115200 /dev/ttyUSB0") {
            let argv: Vec<String> = cmd.split_whitespace().map(str::to_string).collect();
            let saved = SavedTab {
                label: if title.trim().is_empty() { "serial".into() } else { title.trim().into() },
                sub: cmd.trim().into(),
                icon: "network-wired-symbolic".into(),
                argv,
                cwd: "~".into(),
                color: None,
                asleep: false,
                preview: false,
                ai_sessions: None,
                tg: false,
                hunt: false,
                track_cwd: false,
                extra: Map::new(),
            };
            let id = self.add_tab(saved, true);
            self.rebuild_sidebar();
            if let Some(row) = self.tabs.iter().find(|t| t.id == id).map(|t| t.row) {
                unsafe { gtk_list_box_select_row(self.listbox, row) };
            }
            self.mount_tab_in_focused_pane(&id);
            self.save_state_soon();
        }
    }

    fn prompt_rename_tab(&mut self, id: &str) {
        let Some(cur) = self.tabs.iter().find(|t| t.id == id).map(|t| t.saved.label.clone()) else {
            return;
        };
        if let Some((new_name, _)) = self.prompt_two_fields("Rename Tab", "Name:", &cur, "Subtitle (optional):", "") {
            if !new_name.trim().is_empty() {
                if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
                    t.saved.label = new_name.trim().to_string();
                    unsafe { gtk_label_set_text(t.title_lbl, cstr(&t.saved.label).as_ptr()) };
                }
                self.save_state_soon();
            }
        }
    }

    pub fn save_state_soon(&mut self) {
        let tabs: Vec<SavedTab> = self.tabs.iter().map(|t| t.saved.clone()).collect();
        write_saved_tabs(&self.cfg_dir.join("sessions.json"), &tabs);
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
        if let Some(srv) = self.server.take() {
            srv.stop();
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
                (
                    200,
                    json!({
                        "time": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
                        "version": format!("v{}", env!("CARGO_PKG_VERSION")),
                        "send": self.settings.get("remote_send").and_then(|v| v.as_bool()).unwrap_or(false),
                        "files": self.settings.get("remote_files").and_then(|v| v.as_bool()).unwrap_or(false),
                        "connect": false,
                        "colors": colors,
                        "color_hex": {},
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
                cols,
                rows,
            } => {
                let Some(t) = self.tabs.iter().find(|t| t.id == id) else {
                    return (404, json!({ "error": "no such tab" }));
                };
                if let Some(sess) = t.saved.tmux_session() {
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
                    if let (Some(c), Some(r)) = (cols, rows) {
                        vte.set_size(c as c_long, r as c_long);
                    }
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
                let Some(t) = self.tabs.iter().find(|t| t.id == id) else {
                    return (404, json!({ "error": "no such tab" }));
                };
                let Some(vte) = t.vte() else {
                    return (409, json!({ "error": "not a terminal tab" }));
                };
                match op.as_str() {
                    "send" => {
                        let txt = body.get("text").and_then(|v| v.as_str()).unwrap_or("");
                        if txt.trim().is_empty() {
                            return (400, json!({ "error": "write something first" }));
                        }
                        vte.feed_child(format!("{txt}\r").as_bytes());
                        (200, json!({ "ok": true }))
                    }
                    "type" => {
                        let txt = body.get("text").and_then(|v| v.as_str()).unwrap_or("");
                        vte.feed_child(txt.as_bytes());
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
            GuiCommand::Manage { op, target, body } => match op.as_str() {
                "close" => {
                    if let Some(id) = target {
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
                _ => (200, json!({ "ok": true })),
            },
            GuiCommand::TabOps { op, target, body } => match op.as_str() {
                "hook" => {
                    let Some(id) = target else {
                        return (404, json!({ "error": "no such tab" }));
                    };
                    let Some(t) = self.tabs.iter().find(|t| t.id == id) else {
                        return (404, json!({ "error": "no such tab" }));
                    };
                    (
                        200,
                        json!({
                            "id": t.id,
                            "title": t.saved.label,
                            "cli": t.cli_hint(),
                            "status": t.last_status,
                        }),
                    )
                }
                "send" => self.handle_bridge_cmd(GuiCommand::Act {
                    id: target.unwrap_or_default(),
                    op: "send".into(),
                    body,
                }),
                "wake" => {
                    if let Some(id) = target {
                        self.mount_tab_in_focused_pane(&id);
                    }
                    (200, json!({ "ok": true }))
                }
                _ => (200, json!({ "ok": true })),
            },
            GuiCommand::Admin { op, body } => match op.as_str() {
                "state" => (
                    200,
                    json!({
                        "version": format!("v{} · Develop Preview", env!("CARGO_PKG_VERSION")),
                        "update_channel": self.settings.get("update_channel").and_then(|v| v.as_str()).unwrap_or("develop"),
                        "settings": {
                            "ai_use_tmux": self.settings.get("ai_use_tmux").and_then(|v| v.as_bool()).unwrap_or(true),
                            "ai_claude_bypass": self.settings.get("ai_claude_bypass").and_then(|v| v.as_bool()).unwrap_or(false),
                            "ai_fresh_on_restore": self.settings.get("ai_fresh_on_restore").and_then(|v| v.as_bool()).unwrap_or(false),
                        },
                        "uploads": { "files": 0, "bytes": 0, "auto": false, "keep_days": 30 },
                        "accounts": [],
                        "login": null,
                        "update": null,
                    }),
                ),
                "set" => {
                    if let Some(m) = body.as_object() {
                        let _ = save_settings(&self.cfg_dir.join("settings.json"), m);
                        self.settings = load_settings(&self.cfg_dir.join("settings.json"));
                        (200, json!({ "ok": true }))
                    } else {
                        (400, json!({ "error": "invalid body" }))
                    }
                }
                _ => (404, json!({ "error": "not found" })),
            },
        }
    }
}

    pub fn touch_hooks_dir() {
    let _ = fs::create_dir_all(hooks_dir());
}
