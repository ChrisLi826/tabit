//! Native `tabit` ELF desktop binary entry point replacing `tabit.py`.

mod ai_monitor;
mod app;
mod bridge_impl;
mod note;
mod session;
mod settings_dialog;
mod shortcuts;
mod theme;

use app::TabitApp;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tabit_server::bridge::mock::MockBridge;
use tabit_server::{AppRouter, ChatService, ServerConfig, TabitServer};
use tabit_vte::events::idle_add;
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

fn acquire_single_instance_lock() -> Result<std::fs::File, String> {
    let lock_path = std::env::var_os("XDG_RUNTIME_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(tabit_core::config::config_dir)
        .join("tabit.lock");
    if let Some(parent) = lock_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(&lock_path)
        .map_err(|e| format!("cannot open lock file {}: {e}", lock_path.display()))?;
    use std::os::unix::io::AsRawFd;
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        return Err("another tabit instance is already running".to_string());
    }
    Ok(file)
}

fn main() -> ExitCode {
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
        Err(e) => {
            eprintln!("tabit: {e}");
            return ExitCode::FAILURE;
        }
    };

    if !init_gtk() {
        eprintln!("tabit: cannot open GTK display");
        return ExitCode::FAILURE;
    }
    app::touch_hooks_dir();
    let no_remote = args.iter().any(|a| a == "--no-remote");
    TabitApp::launch(no_remote);
    unsafe { gtk_main() };
    ExitCode::SUCCESS
}
