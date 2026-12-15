//! Native `tabit` ELF desktop binary entry point replacing `tabit.py`.

mod accounts;
mod ai_dialog;
mod ai_launch;
mod ai_monitor;
mod ai_sessions;
mod app;
mod bridge_impl;
mod groups_ui;
mod remote_panel;
mod remote_setup;
mod chrome;
mod serial;
mod settings_extra;
mod tmux_ui;
mod toasts;
mod ui_util;
mod hooks;
mod note;
mod note_tools;
mod term_menu;
mod session;
mod settings_dialog;
mod shortcuts;
mod theme;

use app::TabitApp;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tabit_server::bridge::mock::MockBridge;
use tabit_server::{AppRouter, ChatService, ServerConfig, TabitServer};
use tabit_vte::events::{idle_add, timeout_add};
use tabit_vte::gtk::{
    gtk_box_pack_start, gtk_container_add, gtk_main, gtk_paned_new, gtk_paned_pack1,
    gtk_paned_pack2, gtk_paned_set_position, gtk_widget_destroy, gtk_window_new,
    gtk_window_set_default_size, GTK_ORIENTATION_HORIZONTAL,
};
use tabit_vte::{clamp_line_spacing, gtk_widget_realize, init_gtk, pump_events, settle_vte, TerminalPane};

fn rwxp_pss_kb() -> i64 {
    let Ok(raw) = fs::read_to_string("/proc/self/smaps") else {
        return 0;
    };
    let mut tot = 0i64;
    let mut in_rwx = false;
    for line in raw.lines() {
        let mut parts = line.split_whitespace();
        if let (Some(addr), Some(perms)) = (parts.next(), parts.next()) {
            if addr.contains('-') {
                let has_path = line
                    .splitn(6, ' ')
                    .nth(5)
                    .is_some_and(|p| !p.trim().is_empty());
                in_rwx = !has_path && perms.contains('x');
                continue;
            }
        }
        if in_rwx && line.starts_with("Pss:") {
            if let Some(kb) = line
                .split_whitespace()
                .nth(1)
                .and_then(|v| v.parse::<i64>().ok())
            {
                tot += kb;
            }
        }
    }
    tot
}

/// Comprehensive GTK3 + VTE + split-pane + CJK + ANSI + rewrap + TabitServer smoke suite.
fn run_layout_smoke_test() -> Result<(), String> {
    if !init_gtk() {
        return Err("DISPLAY not available for GTK smoke test".to_string());
    }

    // 1. Construct unrealized GtkWindow + GtkPaned split view containing TerminalPane ([VteTerminal | GtkScrollbar])
    let win = unsafe { gtk_window_new(0) };
    let paned = unsafe { gtk_paned_new(GTK_ORIENTATION_HORIZONTAL) };
    let tp_left = TerminalPane::new(1000, 1.20, "Monospace", 12);
    let tp_right = TerminalPane::new(1000, 1.20, "Monospace", 12);

    unsafe {
        gtk_window_set_default_size(win, 1200, 720);
        gtk_paned_pack1(paned, tp_left.container, 1, 1);
        gtk_paned_pack2(paned, tp_right.container, 1, 1);
        gtk_paned_set_position(paned, 600);
        gtk_container_add(win, paned);
        gtk_widget_realize(win);
        gtk_widget_realize(tp_left.term.as_ptr());
        gtk_widget_realize(tp_right.term.as_ptr());
    }
    tp_left.term.set_size(80, 24);
    pump_events();

    assert_eq!(clamp_line_spacing(1.20), 1.20);
    assert_eq!(tp_left.term.column_count(), 80);
    assert_eq!(tp_left.term.row_count(), 24);

    // 2. Real CJK + box-drawing table + ANSI 256-color + truecolor rendering
    let sample = concat!(
        "┌────────┬────────┐\r\n",
        "│項目名稱│記憶體量│\r\n",
        "├────────┼────────┤\r\n",
        "│\x1b[38;5;196m主程式\x1b[0m  │\x1b[38;2;122;162;247m65.4 MB\x1b[0m │\r\n",
        "└────────┴────────┘\r\n",
    );
    tp_left.term.feed(sample.as_bytes());
    settle_vte();
    let txt = tp_left
        .term
        .text_range(0, 0, 5, 80)
        .ok_or("failed to capture text from VTE")?;
    let lines: Vec<&str> = txt.lines().collect();
    if lines.len() < 5
        || lines[0] != "┌────────┬────────┐"
        || lines[1] != "│項目名稱│記憶體量│"
        || lines[3] != "│主程式  │65.4 MB │"
        || lines[4] != "└────────┴────────┘"
    {
        return Err(format!("console layout mismatch: {lines:#?}"));
    }

    // 3. Resize rewrap: 120 cols -> 60 cols -> 120 cols
    let tp_wrap = TerminalPane::new(1000, 1.20, "Monospace", 12);
    let win_w = unsafe { gtk_window_new(0) };
    unsafe {
        gtk_window_set_default_size(win_w, 1200, 500);
        let box_w = tabit_vte::gtk::gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 0);
        gtk_box_pack_start(box_w, tp_wrap.container, 1, 1, 0);
        gtk_container_add(win_w, box_w);
        gtk_widget_realize(win_w);
        gtk_widget_realize(tp_wrap.term.as_ptr());
    }
    tp_wrap.term.set_size(120, 36);
    pump_events();
    let long_s = "X".repeat(90);
    tp_wrap.term.feed(format!("{long_s}\r\n").as_bytes());
    settle_vte();
    tp_wrap.term.set_size(60, 36);
    pump_events();
    let row0 = tp_wrap.term.text_range(0, 0, 0, 60).unwrap_or_default();
    let row1 = tp_wrap.term.text_range(1, 0, 1, 60).unwrap_or_default();
    if row0.trim_end_matches('\n') != "X".repeat(60)
        || row1.trim_end_matches('\n') != "X".repeat(30)
    {
        return Err(format!("60-col wrap mismatch: row0={row0:?} row1={row1:?}"));
    }
    tp_wrap.term.set_size(120, 36);
    pump_events();
    let unwrapped = tp_wrap.term.text_range(0, 0, 0, 120).unwrap_or_default();
    if unwrapped.trim_end_matches('\n') != long_s {
        return Err(format!("120-col unwrap mismatch: {unwrapped:?}"));
    }
    drop(tp_wrap);
    unsafe { gtk_widget_destroy(win_w) };

    // 4. Verify real child PTY spawn (with native tty_shim if installed) prints CJK box cleanly
    let tp_pty = TerminalPane::new(1000, 1.20, "Monospace", 12);
    let win_p = unsafe { gtk_window_new(0) };
    unsafe {
        gtk_window_set_default_size(win_p, 800, 400);
        gtk_container_add(win_p, tp_pty.container);
        gtk_widget_realize(win_p);
        gtk_widget_realize(tp_pty.term.as_ptr());
    }
    tp_pty.term.set_size(80, 24);
    let mut cmd_vec = vec![
        "/bin/sh".to_string(),
        "-c".to_string(),
        "printf '┌────┬────┐\\n│測試│正常│\\n└────┴────┘\\n'".to_string(),
    ];
    if let Some(shim) = session::resolve_tty_shim() {
        let mut wrapped = vec![shim];
        wrapped.extend(cmd_vec);
        cmd_vec = wrapped;
    }
    tp_pty.term.spawn_async(Some("/tmp"), &cmd_vec, &[], |_| {});
    for _ in 0..8 {
        settle_vte();
        if tp_pty
            .term
            .text_range(0, 0, 5, 80)
            .is_some_and(|s| s.contains("│測試│正常│"))
        {
            break;
        }
    }
    let pty_txt = tp_pty.term.text_range(0, 0, 5, 80).unwrap_or_default();
    if !pty_txt.contains("│測試│正常│") {
        return Err(format!("real PTY CJK layout mismatch: {pty_txt:?}"));
    }
    drop(tp_pty);
    unsafe { gtk_widget_destroy(win_p) };

    // 5. Verify in-process TabitServer serves /api/status + /api/tabs/<id>/screen
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let tmp = std::env::temp_dir().join(format!("tabit-gui-smoke-{}-{nanos}", std::process::id()));
    let bridge = MockBridge::new(tmp.clone());
    let sock = tmp.join("smoke.sock");
    let chat = ChatService::new(bridge.clone(), sock.clone(), "chris".into());
    let router = Arc::new(AppRouter::new(bridge, chat));
    let srv = TabitServer::start(
        router,
        ServerConfig {
            unix_sock: Some(sock.clone()),
            owner: "chris".into(),
            local_bind: None,
            local_key: String::new(),
        },
    )
    .map_err(|e| e.to_string())?;

    let mut conn = UnixStream::connect(&sock).map_err(|e| e.to_string())?;
    conn.set_read_timeout(Some(Duration::from_secs(3))).ok();
    conn.write_all(
        b"GET /api/tabs/tab-1/screen HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: chris\r\n\r\n",
    )
    .map_err(|e| e.to_string())?;
    let mut raw = String::new();
    let _ = conn.read_to_string(&mut raw);
    if !raw.contains("│項目名稱│記憶體量│") {
        return Err(format!("screen API mismatch: {raw}"));
    }
    srv.stop();
    let _ = fs::remove_dir_all(&tmp);

    // 5. Verify 200 idle_add dispatches have zero anon_rwxp leak
    let before = rwxp_pss_kb();
    for _ in 0..200 {
        idle_add(|| {});
    }
    pump_events();
    let after = rwxp_pss_kb();
    if after - before > 8 {
        return Err(format!("anon_rwxp leak detected: {before} KB -> {after} KB"));
    }

    drop(tp_left);
    drop(tp_right);
    unsafe { gtk_widget_destroy(win) };
    println!(
        "smoke-test-layout OK: CJK box-drawing, ANSI colors, 120<->60 rewrap, TabitServer screen API, anon_rwxp {before}KB->{after}KB"
    );
    Ok(())
}

/// Set by a running claude for the commands it starts. A tabit started from
/// a claude terminal passed them on to every tab, and a claude in a tab then
/// took itself for a child session and saved no transcript. Settings such
/// as CLAUDE_CONFIG_DIR stay. Same list as Python `CLAUDE_SESSION_ENV`.
const CLAUDE_SESSION_ENV: [&str; 15] = [
    "CLAUDECODE",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_EXECPATH",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_PID",
    "CLAUDE_EFFORT",
    "CLAUDE_PLUGIN_DATA",
    "AI_AGENT",
    "CODEX_COMPANION_SESSION_ID",
    "TMUX",
    "TMUX_PANE",
];

/// Remove the claude session variables from this process, so no tab,
/// tmux server or helper started later inherits them.
fn drop_claude_session_env() {
    for name in CLAUDE_SESSION_ENV {
        std::env::remove_var(name);
    }
}

/// Where the lock and the raise request live: the runtime dir, or the
/// config dir when there is none.
fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(tabit_core::config::config_dir)
}

enum LockError {
    /// another tabit (Python or Rust) holds the lock
    Busy,
    Io(String),
}

fn acquire_single_instance_lock() -> Result<std::fs::File, LockError> {
    let lock_path = runtime_dir().join("tabit.lock");
    if let Some(parent) = lock_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .map_err(|e| LockError::Io(format!("cannot open lock file {}: {e}", lock_path.display())))?;
    use std::os::unix::io::AsRawFd;
    // A POSIX record lock, like Python's fcntl.lockf: flock() locks do not
    // see those on Linux, so the two versions could otherwise run at once
    let rc = unsafe { libc::lockf(file.as_raw_fd(), libc::F_TLOCK, 0) };
    if rc != 0 {
        return Err(LockError::Busy);
    }
    Ok(file)
}

/// A second launch writes this file; the running tabit (Python or Rust)
/// sees it within 400 ms and brings its window to the front. Same file
/// as Python's `_raise_request_path`.
const RAISE_FILE: &str = "tabit.raise";

/// Python `_request_existing_tabit_raise`: ask the running tabit to show
/// its window. False when the request cannot be written.
fn request_existing_raise(dir: &Path) -> bool {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    if fs::write(dir.join(RAISE_FILE), now.to_string()).is_err() {
        return false;
    }
    // give the running tabit a moment to notice (it polls every 400 ms)
    std::thread::sleep(Duration::from_millis(600));
    true
}

/// True (once) when a second launch asked this tabit to show itself.
fn take_raise_request(dir: &Path) -> bool {
    let path = dir.join(RAISE_FILE);
    if !path.is_file() {
        return false;
    }
    let _ = fs::remove_file(&path);
    true
}

/// Python `_poll_raise_request`: present the main window (`app::main_window`)
/// and keep it above the others for 300 ms, so the window manager does
/// not leave it behind the window that was clicked.
fn present_main_window() {
    use tabit_vte::gtk::{g_object_ref, g_object_unref, gtk_window_present, gtk_window_set_keep_above};
    let Some(w) = app::main_window() else {
        return;
    };
    unsafe {
        gtk_window_present(w);
        gtk_window_set_keep_above(w, 1);
        // held until the timer drops keep-above again
        let held = g_object_ref(w) as usize;
        timeout_add(300, move || {
            let w = held as *mut libc::c_void;
            gtk_window_set_keep_above(w, 0);
            g_object_unref(w);
            false
        });
    }
}

/// Python's dialog when the running tabit could not be asked to show.
fn show_already_running_dialog() {
    use tabit_vte::gtk::{
        cstr, gtk_dialog_run, gtk_message_dialog_format_secondary_text, gtk_message_dialog_new,
        GTK_BUTTONS_OK, GTK_MESSAGE_WARNING,
    };
    if !init_gtk() {
        return;
    }
    let fmt = cstr("%s");
    let text = cstr("tabit is already running");
    let detail = cstr(concat!(
        "Could not signal the existing process.\n",
        "If you do not see the window, end the old process and remove ",
        "the lock, then start again:\n",
        "  killall -9 tabit 2>/dev/null; ",
        "rm -f \"$XDG_RUNTIME_DIR/tabit.lock\""
    ));
    unsafe {
        let d = gtk_message_dialog_new(
            std::ptr::null_mut(),
            0,
            GTK_MESSAGE_WARNING,
            GTK_BUTTONS_OK,
            fmt.as_ptr(),
            text.as_ptr(),
        );
        if d.is_null() {
            return;
        }
        gtk_message_dialog_format_secondary_text(d, fmt.as_ptr(), detail.as_ptr());
        gtk_dialog_run(d);
        gtk_widget_destroy(d);
    }
}

fn main() -> ExitCode {
    // first, before anything can spawn and pass them on
    drop_claude_session_env();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("tabit v{} (native Rust GTK3+VTE)", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    if args.iter().any(|a| a == "--smoke-test-layout") {
        return match run_layout_smoke_test() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("smoke-test-layout FAILED: {e}");
                ExitCode::FAILURE
            }
        };
    }

    let _instance_lock = match acquire_single_instance_lock() {
        Ok(f) => f,
        Err(LockError::Busy) => {
            // re-clicking the launcher: ask the live instance to show itself
            if request_existing_raise(&runtime_dir()) {
                return ExitCode::SUCCESS;
            }
            eprintln!("tabit is already running");
            show_already_running_dialog();
            return ExitCode::FAILURE;
        }
        Err(LockError::Io(e)) => {
            eprintln!("tabit: {e}");
            return ExitCode::FAILURE;
        }
    };
    // AI tabs need these files (claude --settings, the status line, Grok's
    // hooks, Codex's notify script); write them before any tab is restored
    hooks::ensure_all();

    if !init_gtk() {
        eprintln!("tabit: cannot open GTK display");
        return ExitCode::FAILURE;
    }
    app::touch_hooks_dir();
    let no_remote = args.iter().any(|a| a == "--no-remote");
    TabitApp::launch(no_remote);
    // a second launch asks this window to come to the front
    let raise_dir = runtime_dir();
    timeout_add(400, move || {
        if take_raise_request(&raise_dir) {
            present_main_window();
        }
        true
    });
    unsafe { gtk_main() };
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drop_claude_session_env_removes_session_vars_only() {
        std::env::set_var("CLAUDE_CODE_SESSION_ID", "x");
        std::env::set_var("CODEX_COMPANION_SESSION_ID", "y");
        std::env::set_var("TMUX", "/tmp/tmux-1000/default,1,0");
        std::env::set_var("TMUX_PANE", "%1");
        std::env::set_var("CLAUDE_CONFIG_DIR", "/tmp/keep");
        drop_claude_session_env();
        assert!(std::env::var_os("CLAUDE_CODE_SESSION_ID").is_none());
        assert!(std::env::var_os("CODEX_COMPANION_SESSION_ID").is_none());
        assert!(std::env::var_os("TMUX").is_none());
        assert!(std::env::var_os("TMUX_PANE").is_none());
        assert_eq!(std::env::var("CLAUDE_CONFIG_DIR").as_deref(), Ok("/tmp/keep"));
        std::env::remove_var("CLAUDE_CONFIG_DIR");
    }

    #[test]
    fn second_launch_raise_request_is_seen_once() {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("tabit-raise-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        assert!(!take_raise_request(&dir));
        assert!(request_existing_raise(&dir));
        assert!(dir.join(RAISE_FILE).is_file());
        assert!(take_raise_request(&dir));
        assert!(!take_raise_request(&dir));
        assert!(!request_existing_raise(&dir.join("missing")));
        let _ = fs::remove_dir_all(&dir);
    }
}
