//! Native `tabit` ELF desktop binary entry point replacing `tabit.py`.

#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
mod mac_app;
mod accounts;
mod ai_dialog;
mod ai_launch;
mod ai_monitor;
mod ai_sessions;
mod app;
mod bridge_impl;
mod desk;
#[cfg(target_os = "macos")]
mod desk_mac;
mod groups_ui;
mod kb_setup;
mod phone_setup;
mod reclog;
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
mod update_dialog;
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
use tabit_core::lang::{tr, trf};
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

    // a dialog is no more see-through than the main window: else a Mac draws
    // its title over the text behind (tabit-vte's mac_dialogs.rs)
    #[cfg(target_os = "macos")]
    unsafe {
        extern "C" {
            fn gtk_widget_get_visual(w: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
        }
        let dlg = tabit_vte::gtk::gtk_dialog_new();
        gtk_widget_realize(dlg);
        assert_eq!(gtk_widget_get_visual(dlg), gtk_widget_get_visual(win), "a dialog's title bar is see-through");
        tabit_vte::gtk::gtk_widget_destroy(dlg);
    }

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
    let started = std::rc::Rc::new(std::cell::RefCell::new("no answer yet".to_string()));
    let tell = std::rc::Rc::clone(&started);
    tp_pty.term.spawn_async(Some("/tmp"), &cmd_vec, &[], move |r| *tell.borrow_mut() = format!("{r:?}"));
    // the real main loop, as in tabit: stepping through it by hand loses the
    // words of a short program on a Mac now and then
    let loop_for = |ms: u32| unsafe {
        tabit_vte::events::timeout_add(ms, || {
            tabit_vte::gtk::gtk_main_quit();
            false
        });
        tabit_vte::gtk::gtk_main();
    };
    let end = std::time::Instant::now() + Duration::from_secs(10);
    while std::time::Instant::now() < end {
        loop_for(50);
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
        // did it start, does it still wait to be read?
        let ps = std::process::Command::new("ps").args(["-axo", "pid,ppid,stat,command"]).output().map(|o| o.stdout).unwrap_or_default();
        let ps: Vec<String> = String::from_utf8_lossy(&ps).lines().filter(|l| l.contains("printf") || l.contains("(sh)") || l.contains("tty_shim")).map(|l| l.chars().take(70).collect()).collect();
        return Err(format!("real PTY CJK layout mismatch: {pty_txt:?}; started: {}; programs: {ps:?}", started.borrow()));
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
    drop_env(&CLAUDE_SESSION_ENV);
}

fn drop_env(names: &[&str]) {
    for name in names {
        std::env::remove_var(name);
    }
}

/// Python `_nvm_alias_target`: the version an nvm alias file names. An
/// alias may point at another alias (`lts/*`, a name); "" when none.
fn nvm_alias_target(nvm_dir: &Path, name: &str, depth: u32) -> String {
    if depth > 4 {
        return String::new();
    }
    let Ok(raw) = fs::read_to_string(nvm_dir.join("alias").join(name)) else {
        return String::new();
    };
    let val = raw.trim();
    if val.is_empty() {
        return String::new();
    }
    let head = val.trim_start_matches('v');
    if head.starts_with(|c: char| c.is_ascii_digit()) {
        return head.to_string();
    }
    nvm_alias_target(nvm_dir, val, depth + 1)
}

/// The numbers of a "v20.11.1" folder name; a part that is not a number
/// sorts first, as in Python.
fn nvm_version(name: &str) -> Vec<i64> {
    name.trim_start_matches('v').split('.').map(|b| b.parse().unwrap_or(-1)).collect()
}

/// Python `_nvm_bin_dirs`: the node bin folder nvm would put on PATH.
/// nvm is a shell function from .bashrc, so a desktop launch never runs
/// it. The default alias holds a version prefix ("20"): match whole
/// version parts, so "20" does not pick up v22. No alias: the newest.
fn nvm_bin_dirs(nvm_dir: &Path) -> Vec<PathBuf> {
    let versions = nvm_dir.join("versions").join("node");
    let Ok(rd) = fs::read_dir(&versions) else {
        return Vec::new();
    };
    let mut installed: Vec<String> = rd
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with('v'))
        .collect();
    installed.sort_by_key(|n| nvm_version(n));
    let want = match nvm_alias_target(nvm_dir, "default", 0) {
        a if a.is_empty() => Vec::new(),
        a => nvm_version(&a),
    };
    let picked = (!want.is_empty())
        .then(|| installed.iter().rev().find(|n| nvm_version(n).get(..want.len()) == Some(&want[..])))
        .flatten()
        .or(installed.last());
    let Some(picked) = picked else {
        return Vec::new();
    };
    let bin = versions.join(picked).join("bin");
    if bin.is_dir() {
        vec![bin]
    } else {
        Vec::new()
    }
}

/// Python `_ensure_user_path`, as plain path work: PATH with ~/.local/bin
/// and nvm's node bin in front, or None when it has them already. A
/// desktop launch gives a stripped PATH, and +Command and AI tabs run a
/// non-interactive sh (no .bashrc), so screen.sh, node and the agent CLIs
/// installed through npm (codex, gemini) would be missing.
fn user_path(path: &str, home: &Path, nvm_dir: &Path) -> Option<String> {
    let mut wanted = vec![home.join(".local").join("bin")];
    wanted.extend(nvm_bin_dirs(nvm_dir));
    let have: Vec<&str> = path.split(':').collect();
    let add: Vec<String> = wanted
        .iter()
        .map(|d| d.to_string_lossy().into_owned())
        .filter(|d| !have.contains(&d.as_str()))
        .collect();
    if add.is_empty() {
        return None;
    }
    let mut out = add.join(":");
    if !path.is_empty() {
        out = format!("{out}:{path}");
    }
    Some(out)
}

/// PATH with Homebrew's folders in front: an app opened from the Finder gets
/// only the system's own, and tmux and git live in Homebrew's.
#[cfg(any(target_os = "macos", test))]
fn with_homebrew(path: &str) -> String {
    let have: Vec<&str> = path.split(':').filter(|d| !d.is_empty()).collect();
    let brew = ["/opt/homebrew/bin", "/usr/local/bin"].into_iter().filter(|d| !have.contains(d));
    brew.chain(have.iter().copied()).collect::<Vec<_>>().join(":")
}

/// Set PATH from `user_path`. Call it before any thread starts.
fn ensure_user_path() {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    // no home: a relative .local/bin would follow the current folder;
    // a PATH that is not UTF-8 is left as it is rather than lost
    let Ok(path) = std::env::var("PATH") else { return };
    if !home.is_absolute() {
        return;
    }
    let nvm_dir = std::env::var_os("NVM_DIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".nvm"));
    #[cfg(target_os = "macos")]
    let path = {
        // an app opened from the Finder has no language: tmux and the AIs
        // would show Chinese as question marks
        if ["LC_ALL", "LC_CTYPE", "LANG"].iter().all(|v| std::env::var_os(v).is_none_or(|s| s.is_empty())) {
            std::env::set_var("LANG", "en_US.UTF-8");
        }
        with_homebrew(&path)
    };
    if let Some(p) = user_path(&path, &home, &nvm_dir) {
        std::env::set_var("PATH", p);
    }
}

/// A tmux server's PATH with what `ours` has and it lacks put in front,
/// or None when it lacks nothing. Merge, do not replace: the server may
/// have been started from a real terminal whose PATH is the richer one.
fn merged_tmux_path(server_path: &str, ours: &str) -> Option<String> {
    let have: Vec<&str> = server_path.split(':').collect();
    let add: Vec<&str> = ours.split(':').filter(|d| !d.is_empty() && !have.contains(d)).collect();
    if add.is_empty() {
        return None;
    }
    let mut out = add.join(":");
    if !server_path.is_empty() {
        out = format!("{out}:{server_path}");
    }
    Some(out)
}

/// Python `_ensure_tmux_path`: give the tmux servers that already run
/// (the user's and the AI tabs' `-L tabit`) our PATH additions too. AI
/// tabs live in tmux sessions that outlive tabit, so the server may hold
/// an older tabit's stripped desktop PATH, and new sessions take the
/// server's environment, not ours. `tmux(args)` runs tmux and gives its
/// output on success. A socket with no server is left alone: nothing here
/// starts one, and the one tabit starts later inherits our env.
fn ensure_tmux_path_with(ours: &str, mut tmux: impl FnMut(&[&str]) -> Option<String>) {
    for sock in [&[][..], &session::TMUX_AI_SOCKET[..]] {
        if !tmux(&[sock, &["list-sessions"]].concat()).is_some_and(|out| !out.trim().is_empty()) {
            continue;
        }
        let Some(line) = tmux(&[sock, &["show-environment", "-g", "PATH"]].concat()) else {
            continue;
        };
        let Some(server_path) = line.trim().strip_prefix("PATH=") else {
            continue;
        };
        if let Some(merged) = merged_tmux_path(server_path, ours) {
            tmux(&[sock, &["set-environment", "-g", "PATH", &merged]].concat());
        }
    }
}

fn ensure_tmux_path() {
    let ours = std::env::var("PATH").unwrap_or_default();
    ensure_tmux_path_with(&ours, |args| {
        match ai_launch::run_timeout(std::process::Command::new("tmux").args(args), Duration::from_secs(3)) {
            Some((true, out)) => Some(out),
            _ => None,
        }
    });
}

/// The clock a process's start is given in.
fn uptime_s() -> f64 {
    tabit_core::procs::clock()
}

/// When this tabit (not the pid: a restart execs in place) started. Set on
/// the first line of `main`, before anything is spawned.
static RUN_START_S: std::sync::OnceLock<f64> = std::sync::OnceLock::new();

/// Pids of this process's children, from every thread.
fn child_pids() -> Vec<i32> {
    #[cfg(target_os = "macos")]
    return tabit_core::procs::text(Path::new(&format!("/proc/{0}/task/{0}/children", std::process::id())))
        .map(|c| c.split_whitespace().filter_map(|x| x.parse().ok()).collect())
        .unwrap_or_default();
    #[cfg(not(target_os = "macos"))]
    child_pids_of_threads()
}

#[cfg(not(target_os = "macos"))]
fn child_pids_of_threads() -> Vec<i32> {
    let mut pids = std::collections::BTreeSet::new();
    let Ok(tasks) = fs::read_dir("/proc/self/task") else {
        return Vec::new();
    };
    for t in tasks.flatten() {
        if let Ok(raw) = fs::read_to_string(t.path().join("children")) {
            pids.extend(raw.split_whitespace().filter_map(|x| x.parse::<i32>().ok()));
        }
    }
    pids.into_iter().collect()
}

/// (state letter, start in seconds since boot) from a /proc/PID/stat line.
fn parse_state_start(stat: &str, clk_tck: f64) -> Option<(char, f64)> {
    let rest: Vec<&str> = stat.get(stat.rfind(')')? + 2..)?.split_whitespace().collect();
    let state = rest.first()?.chars().next()?;
    let start: f64 = rest.get(19)?.parse().ok()?;
    Some((state, start / clk_tck))
}

fn proc_state_start(pid: i32) -> Option<(char, f64)> {
    let stat = tabit_core::procs::text(Path::new(&format!("/proc/{pid}/stat")))?;
    let tck = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
    parse_state_start(&stat, if tck > 0.0 { tck } else { 100.0 })
}

/// Python `_reap_old_children`: wait for the exited children an earlier
/// tabit started; gives how many. A restart execs tabit in place, so what
/// the old one spawned (tab clients, screen, helpers) stays this pid's
/// children, and each one that exits stays a zombie. Only a zombie that
/// started before `since` is waited for, by its own pid: never
/// waitpid(-1), which would take the children GTK, VTE and this run's
/// helpers wait for themselves.
fn reap_old_children(since: f64, pids: &[i32]) -> usize {
    let mut n = 0;
    for &pid in pids {
        if let Some(('Z', start)) = proc_state_start(pid) {
            if start < since && unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) } == pid {
                n += 1;
            }
        }
    }
    n
}

/// One round of `reap_old_children` for the timer.
fn reap_tick() {
    if let Some(&since) = RUN_START_S.get() {
        reap_old_children(since, &child_pids());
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
pub(crate) fn present_main_window() {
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
    show_warning(
        tr("tabit is already running"),
        &trf(
            "Could not signal the existing process.\n\
             If you do not see the window, end the old process and remove the lock, then start again:\n  \
             killall -9 tabit 2>/dev/null; rm -f \"$XDG_RUNTIME_DIR/tabit.lock\"",
        ),
    );
}

/// A warning before there is a window; it returns when it was read.
fn show_warning(text: &str, detail: &str) {
    use tabit_vte::gtk::{
        cstr, gtk_dialog_run, gtk_message_dialog_format_secondary_text, gtk_message_dialog_new,
        GTK_BUTTONS_OK, GTK_MESSAGE_WARNING,
    };
    if !init_gtk() {
        return;
    }
    let fmt = cstr("%s");
    let (text, detail) = (cstr(text), cstr(detail));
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
        tabit_vte::gtk::say_ok(d);
        gtk_dialog_run(d);
        gtk_widget_destroy(d);
    }
}

fn main() -> ExitCode {
    // two malloc arenas, not eight a core: what the many short threads
    // free would stay in theirs and never go back to the system
    #[cfg(target_env = "gnu")]
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, 2)
    };
    // before anything is spawned: children started later are this run's
    let _ = RUN_START_S.set(uptime_s());
    // first, before anything can spawn and pass them on
    drop_claude_session_env();
    // before any thread starts: set_var is not safe beside other threads
    ensure_user_path();
    let args: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(target_os = "macos")]
    let own = mac_app::Own::start();
    #[cfg(target_os = "macos")]
    if args.first().is_some_and(|a| a == "--settle") {
        return match own.settle() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("tabit: {e}");
                ExitCode::FAILURE
            }
        };
    }
    #[cfg(target_os = "macos")]
    if args.first().is_some_and(|a| a == "--desk-allowed") {
        desk_mac::say_allowed();
        return ExitCode::SUCCESS;
    }
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("tabit v{} (native Rust GTK3+VTE)", tabit_core::version::APP_VERSION);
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

    tabit_core::lang::follow_settings();
    ui_util::say_again();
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
    #[cfg(target_os = "macos")]
    if let Err(e) = own.settle() {
        eprintln!("tabit: {e}");
        show_warning(tr("tabit cannot start from here"), &trf(&e));
        return ExitCode::FAILURE;
    }
    // tmux servers that already run get the PATH set above; before any tab
    ensure_tmux_path();
    // AI tabs need these files (claude --settings, the status line, Grok's
    // hooks, Codex's notify script); write them before any tab is restored
    hooks::ensure_all();

    if !init_gtk() {
        eprintln!("tabit: cannot open GTK display");
        return ExitCode::FAILURE;
    }
    #[cfg(target_os = "macos")]
    own.loaded();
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
    // what the tabit before a restart spawned exits later: wait for it
    idle_add(reap_tick);
    timeout_add(60_000, || {
        reap_tick();
        true
    });
    unsafe { gtk_main() };
    app::release_app();
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drop_claude_session_env_removes_session_vars_only() {
        // names of its own: the other tests run beside this one, and TMUX set to
        // the user's server for a moment sent one of them there
        std::env::set_var("TABIT_TEST_GONE", "x");
        std::env::set_var("TABIT_TEST_KEPT", "y");
        drop_env(&["TABIT_TEST_GONE", "TABIT_TEST_NEVER"]);
        assert!(std::env::var_os("TABIT_TEST_GONE").is_none());
        assert_eq!(std::env::var("TABIT_TEST_KEPT").as_deref(), Ok("y"));
        std::env::remove_var("TABIT_TEST_KEPT");
        for name in ["CLAUDE_CODE_SESSION_ID", "CODEX_COMPANION_SESSION_ID", "TMUX", "TMUX_PANE"] {
            assert!(CLAUDE_SESSION_ENV.contains(&name), "{name}");
        }
        assert!(!CLAUDE_SESSION_ENV.contains(&"CLAUDE_CONFIG_DIR"));
    }

    /// tmux 3.2a ends, with all that runs in it, when `display-message` asks
    /// for `session_created` of a session that is not there.
    #[test]
    fn nothing_asks_tmux_the_question_that_ends_it() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        for f in fs::read_dir(src).unwrap().flatten() {
            let text = fs::read_to_string(f.path()).unwrap_or_default();
            let bad = text.lines().find(|l| !l.trim_start().starts_with("//") && l.contains("\"display-message\"") && l.contains("session_created"));
            assert!(bad.is_none(), "{:?}: {bad:?}", f.path());
        }
    }

    fn temp(label: &str) -> PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let d = std::env::temp_dir().join(format!("tabit-{label}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn user_path_adds_local_bin_and_the_nvm_node_once() {
        let home = temp("upath");
        let nvm = home.join(".nvm");
        for v in ["v20.9.0", "v20.11.1", "v22.1.0", "v18.0.0"] {
            fs::create_dir_all(nvm.join("versions/node").join(v).join("bin")).unwrap();
        }
        let local = home.join(".local/bin").to_string_lossy().into_owned();
        let node = |v: &str| nvm.join("versions/node").join(v).join("bin").to_string_lossy().into_owned();
        // no alias: the newest
        assert_eq!(user_path("/usr/bin", &home, &nvm), Some(format!("{local}:{}:/usr/bin", node("v22.1.0"))));
        // "20" matches whole version parts: v20.11 over v20.9, never v22
        fs::create_dir_all(nvm.join("alias")).unwrap();
        fs::write(nvm.join("alias/default"), "20\n").unwrap();
        assert_eq!(user_path("/usr/bin", &home, &nvm), Some(format!("{local}:{}:/usr/bin", node("v20.11.1"))));
        // an alias that names another alias (lts/*)
        fs::create_dir_all(nvm.join("alias/lts")).unwrap();
        fs::write(nvm.join("alias/default"), "lts/*").unwrap();
        fs::write(nvm.join("alias/lts/*"), "lts/hydrogen").unwrap();
        fs::write(nvm.join("alias/lts/hydrogen"), "v18.0.0").unwrap();
        assert_eq!(user_path("", &home, &nvm), Some(format!("{local}:{}", node("v18.0.0"))));
        // what PATH has already is not added again
        let full = format!("{}:/usr/bin:{local}", node("v18.0.0"));
        assert_eq!(user_path(&full, &home, &nvm), None);
        // a version folder with no bin gives no node
        fs::remove_dir_all(nvm.join("versions/node/v18.0.0/bin")).unwrap();
        assert_eq!(user_path("/usr/bin", &home, &nvm), Some(format!("{local}:/usr/bin")));
        // no nvm at all
        assert_eq!(user_path("/usr/bin", &home, &home.join("none")), Some(format!("{local}:/usr/bin")));
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn homebrew_comes_first_and_once() {
        assert_eq!(with_homebrew("/usr/bin:/bin"), "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin");
        assert_eq!(with_homebrew("/usr/bin:/opt/homebrew/bin"), "/usr/local/bin:/usr/bin:/opt/homebrew/bin");
        assert_eq!(with_homebrew(""), "/opt/homebrew/bin:/usr/local/bin");
    }

    #[test]
    fn tmux_path_merges_into_running_servers_only() {
        assert_eq!(merged_tmux_path("/usr/bin:/bin", "/h/.local/bin:/usr/bin"), Some("/h/.local/bin:/usr/bin:/bin".into()));
        assert_eq!(merged_tmux_path("/a:/b", "/b::/a"), None);
        assert_eq!(merged_tmux_path("", "/a"), Some("/a".into()));

        // the default server runs and lacks a folder; -L tabit has no server
        let mut calls: Vec<Vec<String>> = Vec::new();
        ensure_tmux_path_with("/new:/usr/bin", |args| {
            calls.push(args.iter().map(|s| s.to_string()).collect());
            let tabit = args.first() == Some(&"-L");
            match args.iter().find(|a| !a.starts_with('-') && **a != "tabit").copied() {
                Some("list-sessions") if !tabit => Some("main: 1 windows\n".into()),
                Some("show-environment") if !tabit => Some("PATH=/usr/bin:/bin\n".into()),
                Some("set-environment") => Some(String::new()),
                _ => None,
            }
        });
        let want: Vec<Vec<String>> = [
            &["list-sessions"][..],
            &["show-environment", "-g", "PATH"],
            &["set-environment", "-g", "PATH", "/new:/usr/bin:/bin"],
            &["-L", "tabit", "list-sessions"],
        ]
        .iter()
        .map(|v| v.iter().map(|s| s.to_string()).collect())
        .collect();
        assert_eq!(calls, want, "no server on -L tabit: nothing but the probe runs there");

        // both servers already have it: only reads
        let mut writes = 0;
        ensure_tmux_path_with("/usr/bin", |args| {
            if args.contains(&"set-environment") {
                writes += 1;
            }
            if args.contains(&"list-sessions") {
                Some("s: 1 windows".into())
            } else {
                Some("PATH=/usr/bin".into())
            }
        });
        assert_eq!(writes, 0);
    }

    /// A child that has exited and that nothing waits for, like one an
    /// earlier tabit spawned.
    fn zombie() -> std::process::Child {
        let child = std::process::Command::new("true").spawn().unwrap();
        for _ in 0..200 {
            if proc_state_start(child.id() as i32).is_some_and(|(st, _)| st == 'Z') {
                return child;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the child did not exit");
    }

    #[test]
    fn stat_line_gives_state_and_start() {
        let line = "1234 (a (b) c) Z 1 1234 1234 0 -1 4194560 0 0 0 0 0 0 0 0 20 0 1 0 500 0 0";
        assert_eq!(parse_state_start(line, 100.0), Some(('Z', 5.0)));
        assert_eq!(parse_state_start("garbage", 100.0), None);
    }

    #[test]
    fn a_zombie_from_an_earlier_run_is_waited_for() {
        let child = zombie();
        let pid = child.id() as i32;
        assert!(child_pids().contains(&pid));
        assert_eq!(reap_old_children(f64::INFINITY, &[pid]), 1);
        assert!(!child_pids().contains(&pid));
    }

    #[test]
    fn a_zombie_this_run_started_is_left_to_its_owner() {
        let mut child = zombie();
        let pid = child.id() as i32;
        assert_eq!(reap_old_children(0.0, &[pid]), 0);
        assert_eq!(proc_state_start(pid).map(|s| s.0), Some('Z'));
        // whoever spawned it can still wait for it
        assert!(child.wait().unwrap().success());
    }

    #[test]
    fn the_run_start_clock_matches_proc_start_times() {
        let before = uptime_s() - 0.02;
        let mut child = zombie();
        let pid = child.id() as i32;
        assert_eq!(reap_old_children(before, &[pid]), 0, "started after `before`: this run's");
        assert_eq!(proc_state_start(pid).map(|s| s.0), Some('Z'));
        assert_eq!(reap_old_children(uptime_s() + 1.0, &[pid]), 1);
        assert!(child.try_wait().is_err(), "already waited for");
    }

    #[test]
    fn a_live_child_is_left_alone() {
        let mut child = std::process::Command::new("/bin/sleep").arg("5").spawn().unwrap();
        assert_eq!(reap_old_children(f64::INFINITY, &[child.id() as i32]), 0);
        assert!(child.try_wait().unwrap().is_none());
        let _ = child.kill();
        let _ = child.wait();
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
