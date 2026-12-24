//! AI tab status detection (`tabit-core::agent_status`), hook file reader,
//! Linux PSI memory-pressure sleep guard, and optional libnotify alerts.

use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tabit_core::bg_tasks::{self, BgEnv, BgScan};
use tabit_core::agent_detect::ManifestStore;
use tabit_core::agent_status::{
    agy_bg_tasks_from_screen, apply_raw_to_episode, bg_unseen_step, claude_bg_tasks_from_screen, bottom_live_busy, detect_raw, dialog_open, display_step,
    gather_evidence, Display, Episode, PatternPack, READY_STABLE_S,
};

// Memory pressure (PSI "full avg10": % of time every task waited for
// memory) at which an idle AI tab is put to sleep (Python AI_SLEEP_*).
// systemd-oomd kills a whole scope at 50% for 20 s: act at a lower mark held
// for two looks in a row, then wait before sleeping the next one (much
// shorter near 50%, so old idle tabs clear out before systemd-oomd fires).
pub const AI_SLEEP_PRESSURE: f64 = 20.0;
pub const AI_SLEEP_URGENT_PRESSURE: f64 = 35.0;
pub const AI_SLEEP_POLL_SEC: f64 = 5.0;
pub const AI_SLEEP_WAIT_SEC: f64 = 30.0;
pub const AI_SLEEP_URGENT_WAIT_SEC: f64 = 10.0;

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// The screen patterns: tabit_chrome.toml as Python loads it
/// (`reload_patterns_from_disk`), else the built-in ones. The file knows
/// the "(1m 5s ·" timer of a turn past a minute.
pub(crate) fn default_pack() -> &'static PatternPack {
    static PACK: OnceLock<PatternPack> = OnceLock::new();
    PACK.get_or_init(|| {
        let path = if cfg!(test) {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tabit_chrome.toml")
        } else {
            crate::session::resolve_data_dir().join("tabit_chrome.toml")
        };
        PatternPack::load(&path)
    })
}

pub fn hooks_dir() -> PathBuf {
    if let Some(rt) = std::env::var_os("XDG_RUNTIME_DIR").filter(|s| !s.is_empty()) {
        return PathBuf::from(rt).join("tabit-agent");
    }
    let uid = unsafe { libc::getuid() };
    std::env::temp_dir().join(format!("tabit-agent-{uid}"))
}

/// A tab's hook state file (Python `_agent_hook_raw` reads these four
/// lines). The hooks write a fifth, `who` (the sub-agents asking now), but
/// only the hook scripts read it back.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HookFile {
    /// `working`, `blocked`, `idle`, `background` (or the older `asking`)
    pub state: String,
    /// the transcript the hooks speak for; claude changes it on /clear
    pub tx: String,
    /// the transcript's size when the hook ran
    pub size: u64,
    /// where a sub-agent's question goes back to; empty for the main one
    pub back: String,
    /// the file's mtime (wall secs): when the hook ran
    pub mtime: f64,
}

/// The four lines of a hook state file; None for a word no hook writes
/// (another CLI, a broken file: the screen decides then).
pub fn parse_hook_text(raw: &str) -> Option<(String, String, u64, String)> {
    let mut it = raw.split('\n');
    let mut next = || it.next().unwrap_or("").trim().to_string();
    let state = next().to_ascii_lowercase();
    if !matches!(state.as_str(), "working" | "blocked" | "idle" | "background" | "asking") {
        return None;
    }
    let tx = next();
    let size = next().parse().unwrap_or(0);
    let back = next();
    Some((state, tx, size, back))
}

fn mtime_secs(md: &fs::Metadata) -> f64 {
    md.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0.0, |d| d.as_secs_f64())
}

/// Read hook file `key` in `dir`, if a hook wrote a state there.
pub fn read_hook_file(dir: &Path, key: &str) -> Option<HookFile> {
    if key.is_empty() || key.contains('/') {
        return None;
    }
    let path = dir.join(key);
    let mtime = mtime_secs(&fs::metadata(&path).ok()?);
    let (state, tx, size, back) = parse_hook_text(&fs::read_to_string(&path).ok()?)?;
    Some(HookFile { state, tx, size, back, mtime })
}

/// The mtime of hook file `key` (0 when there is none), for the quick poll.
pub fn hook_file_mtime(dir: &Path, key: &str) -> f64 {
    if key.is_empty() || key.contains('/') {
        return 0.0;
    }
    fs::metadata(dir.join(key)).map_or(0.0, |md| mtime_secs(&md))
}

/// The transcript line claude writes when the user presses Esc or says No
/// to a tool: no hook runs then, so a turn would look busy for good.
pub const AGENT_INTERRUPTED: &[u8] = br#""text":"[Request interrupted by user"#;

/// What the transcript scan has read since the last hook event.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HookScan {
    pub mtime: f64,
    pub pos: u64,
    pub found: bool,
    pub first: bool,
}

/// Esc or No since this hook event (Python `_agent_hook_raw`): read only
/// what the transcript gained since the hook ran (an older interrupt
/// further up must not count), and only what an earlier look did not read.
pub fn scan_interrupt(prev: Option<HookScan>, hook: &HookFile) -> HookScan {
    use std::io::{Read, Seek, SeekFrom};
    let mut seen = match prev {
        Some(s) if s.mtime == hook.mtime => s,
        _ => HookScan { mtime: hook.mtime, pos: hook.size, found: false, first: true },
    };
    if seen.found || !hook.tx.starts_with('/') {
        return seen;
    }
    // after the first look, back up so a line cut in two still counts
    let start = if seen.first { seen.pos } else { seen.pos.saturating_sub(AGENT_INTERRUPTED.len() as u64 - 1) };
    let Ok(mut f) = fs::File::open(&hook.tx) else { return seen };
    if f.seek(SeekFrom::Start(start)).is_err() {
        return seen;
    }
    let mut data = Vec::new();
    if f.take(8 << 20).read_to_end(&mut data).is_ok() {
        let found = data.windows(AGENT_INTERRUPTED.len()).any(|w| w == AGENT_INTERRUPTED);
        seen = HookScan { mtime: hook.mtime, pos: start + data.len() as u64, found, first: false };
    }
    seen
}

/// Esc or Ctrl+C runs no hook. After one pressed in tabit, the turn is
/// over once claude's busy line has been gone this long.
pub const AGENT_HOOK_QUIET_S: f64 = 3.0;
/// A turn stopped before claude answered runs no hook either, and tabit
/// may not have seen the key: no busy line and a screen that has not
/// changed for this long is no turn.
pub const AGENT_HOOK_STALE_S: f64 = 30.0;
/// AI status lines read from the bottom of the screen.
pub const AGENT_TAIL_LINES: i64 = 40;

/// An idle tab's screen is read only when it changed since the hook
/// (Python `idle_quiet`): claude can ask before a turn starts, and no hook
/// says so. If output landed right before the idle hook (SessionStart
/// racing a startup trust prompt), the screen is checked once per
/// (mtime, pty) pair.
pub fn idle_quiet(hook_raw: &str, pty: f64, mtime: f64, quiet_at: Option<(f64, f64)>) -> bool {
    hook_raw == "idle"
        && (pty <= 0.0 || (pty <= mtime && (mtime - pty > 2.0 || quiet_at == Some((mtime, pty)))))
}

/// Esc, or Ctrl+C without Shift (Ctrl+Shift+C is copy and never reaches
/// claude), not with Alt (Python `_on_ai_term_key`). `first_layout` is the
/// key's keyval in the first keyboard layout, so a Cyrillic or other
/// non-Latin one still counts; C as well as c for Caps Lock.
pub fn is_interrupt_key(keyval: u32, first_layout: u32, state: u32) -> bool {
    const SHIFT: u32 = 1;
    const CONTROL: u32 = 1 << 2;
    const MOD1: u32 = 1 << 3;
    if state & MOD1 != 0 {
        return false;
    }
    keyval == 0xff1b || (state & CONTROL != 0 && state & SHIFT == 0 && matches!(first_layout, 0x63 | 0x43))
}

/// Shift, Control, Alt and the like (Gdk `is_modifier`): pressed alone
/// they type nothing.
pub fn is_modifier_keyval(kv: u32) -> bool {
    (0xffe1..=0xffee).contains(&kv) || (0xfe01..=0xfe0f).contains(&kv) || kv == 0xff7e
}

/// The phone's named keys that stop a turn (Python `_remote_act` "key").
pub fn is_interrupt_remote_key(name: &str) -> bool {
    matches!(name, "esc" | "ctrl-c")
}

/// Esc ends a Claude turn and runs no hook. It does not end a Grok turn:
/// Grok reports that cancel itself. A command we cannot parse keeps the
/// Claude rule (Python `_hook_esc_ends_turn`).
pub fn esc_ends_turn(argv: &[String]) -> bool {
    let cli = crate::ai_launch::ai_cli_path_of(argv)
        .map(|(cli, _)| cli)
        .or_else(|| argv.first().cloned())
        .unwrap_or_default();
    crate::session::cli_prog(&cli) != "grok"
}

/// True while a tmux tab is scrolled up (copy mode): it shows old lines
/// that do not move, and keys go to tmux, so nobody can stop claude then.
/// Asked of tmux: the VTE of a tmux tab cannot tell.
/// Runs on the GTK thread, so tmux gets 1 s, as in Python.
pub fn tmux_pane_in_mode(session: &str) -> bool {
    crate::ai_launch::run_timeout(
        Command::new("tmux")
            .args(crate::session::tmux_sock(session))
            .args(["display-message", "-p", "-t", &crate::session::tmux_exact(session), "#{pane_in_mode}"]),
        crate::session::TMUX_GTK_LIMIT,
    )
    .is_some_and(|(ok, out)| ok && out.trim() == "1")
}

/// The recent screen of an AI tab (Python `_term_tail_text`): up to 40
/// lines up to the cursor and a screen below it, since Claude's
/// multi-select puts the cursor on an option while "Enter to select / Esc
/// to cancel" sits under it. Never the whole scrollback.
pub fn ai_tail_text(term: &tabit_vte::VteTerminal) -> String {
    let (_col, crow) = term.cursor_position();
    let below = term.row_count().max(16);
    let start = (crow - AGENT_TAIL_LINES as libc::c_long + 1).max(0);
    let end_col = (term.column_count() - 1).max(0);
    let text = term
        .text_range(start, 0, crow + below, end_col)
        .unwrap_or_else(|| term.bottom_lines(AGENT_TAIL_LINES as usize).join("\n"));
    let mut lines: Vec<&str> = text.lines().collect();
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    lines[lines.len().saturating_sub(AGENT_TAIL_LINES as usize)..].join("\n")
}

extern "C" {
    fn gtk_window_is_active(w: *mut std::ffi::c_void) -> libc::c_int;
}

/// The main window has the focus (selected means watched only then).
pub fn window_active(win: *mut std::ffi::c_void) -> bool {
    !win.is_null() && unsafe { gtk_window_is_active(win) } != 0
}

/// The /proc and /tmp/claude-<uid> of this user.
pub fn bg_env() -> BgEnv {
    BgEnv::system(unsafe { libc::getuid() })
}

/// The raw status a hook word gives (Python `_agent_hook_raw`): "background"
/// (the turn is done, work it started still runs) only while some of that
/// work is alive; a listening server alone does not count, so a tab that
/// only keeps a dev server up reads as idle.
pub fn hook_raw_status(word: &str, alive_without_servers: impl FnOnce() -> usize) -> &'static str {
    match word {
        "working" => "working",
        "asking" | "blocked" => "blocked",
        "background" => {
            if alive_without_servers() > 0 {
                "background"
            } else {
                "idle"
            }
        }
        _ => "idle",
    }
}

const BG_SCAN_TTL: Duration = Duration::from_secs(4);

#[derive(Default)]
struct BgScanCacheEntry {
    scan: Option<Arc<BgScan>>,
    started: Option<SystemTime>,
    updated: Option<Instant>,
    in_flight: bool,
}

type BgScanKey = (PathBuf, PathBuf);

fn bg_scan_cache() -> &'static Mutex<HashMap<BgScanKey, BgScanCacheEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<BgScanKey, BgScanCacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn bg_dead_cache() -> &'static Mutex<HashMap<(PathBuf, String), SystemTime>> {
    static CACHE: OnceLock<Mutex<HashMap<(PathBuf, String), SystemTime>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn prune_bg_dead_cache(map: &mut HashMap<(PathBuf, String), SystemTime>) {
    if map.len() > 128 {
        map.retain(|(dir, key), _| dir.join(format!("{key}.bg")).exists());
    }
}

fn bg_meta_mtime(dir: &Path, key: &str) -> Option<SystemTime> {
    if key.is_empty() || key.contains('/') {
        return None;
    }
    fs::metadata(dir.join(format!("{key}.bg"))).ok()?.modified().ok()
}

struct InFlightGuard {
    key: BgScanKey,
    armed: bool,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if self.armed {
            let mut map = bg_scan_cache().lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(entry) = map.get_mut(&self.key) {
                entry.in_flight = false;
            }
        }
    }
}

fn cached_bg_scan_with_time(env: &BgEnv, force_refresh: bool) -> Option<(Arc<BgScan>, SystemTime)> {
    let key = (env.proc_root.clone(), env.claude_tmp.clone());
    let mut map = bg_scan_cache().lock().unwrap_or_else(PoisonError::into_inner);
    if map.len() > 32 {
        let keep = key.clone();
        map.retain(|k, v| k == &keep || v.in_flight || v.updated.is_some_and(|t| t.elapsed() < Duration::from_secs(60)));
    }
    let entry = map.entry(key.clone()).or_default();
    let stale = force_refresh || entry.updated.is_none_or(|t| t.elapsed() >= BG_SCAN_TTL);
    if stale && !entry.in_flight {
        entry.in_flight = true;
        let env_c = env.clone();
        std::thread::spawn(move || {
            let mut guard = InFlightGuard { key: key.clone(), armed: true };
            let started = SystemTime::now();
            let sc = Arc::new(bg_tasks::scan(&env_c));
            let mut map = bg_scan_cache().lock().unwrap_or_else(PoisonError::into_inner);
            let entry = map.entry(key).or_default();
            entry.scan = Some(sc);
            entry.started = Some(started);
            entry.updated = Some(Instant::now());
            entry.in_flight = false;
            guard.armed = false;
        });
    }
    entry.scan.clone().zip(entry.started)
}

/// Non-blocking `/proc` background scan cache (refreshed on a worker thread every 4 s).
#[cfg(test)]
pub fn cached_bg_scan(env: &BgEnv) -> Option<Arc<BgScan>> {
    cached_bg_scan_with_time(env, false).map(|(sc, _)| sc)
}

/// Cached `bg_alive_count` safe for 2 s GTK-thread polling:
/// 1) short-circuits stale hooks already verified dead at the same `.bg` mtime;
/// 2) skips `/proc` scans when there are no shell `.output` files;
/// 3) uses the non-blocking background-refreshed `BgScan` cache otherwise, and refuses
///    to cache a dead verdict if `.bg` is newer than the scan start time.
pub fn bg_alive_count_cached(dir: &Path, key: &str, env: &BgEnv) -> usize {
    let mtime = bg_meta_mtime(dir, key);
    let dead_key = (dir.to_path_buf(), key.to_string());
    if let Some(mt) = mtime {
        let map = bg_dead_cache().lock().unwrap_or_else(PoisonError::into_inner);
        if map.get(&dead_key).is_some_and(|prev| *prev == mt) {
            return 0;
        }
    }
    let Some(meta) = bg_tasks::read_bg_meta(dir, key) else {
        return 1;
    };
    let session = meta.get("session_id").and_then(|v| v.as_str()).unwrap_or("");
    let tasks = meta.get("background_tasks");
    if !bg_tasks::has_shell_output_files(tasks, session, env) {
        let count = bg_tasks::alive_tasks_with_scan(tasks, session, false, env, &BgScan::default()).len();
        let mut map = bg_dead_cache().lock().unwrap_or_else(PoisonError::into_inner);
        if count == 0 {
            if let Some(mt) = mtime {
                prune_bg_dead_cache(&mut map);
                map.insert(dead_key, mt);
            }
        } else {
            map.remove(&dead_key);
        }
        return count;
    }
    let Some((sc, scan_started)) = cached_bg_scan_with_time(env, false) else {
        // Warm-up: trust the hook word until the first async scan finishes.
        return 1;
    };
    let count = bg_tasks::alive_tasks_with_scan(tasks, session, false, env, &sc).len();
    if count == 0 && mtime.is_some_and(|mt| scan_started < mt) {
        let _ = cached_bg_scan_with_time(env, true);
        return 1;
    }
    let mut map = bg_dead_cache().lock().unwrap_or_else(PoisonError::into_inner);
    if count == 0 {
        if let Some(mt) = mtime {
            prune_bg_dead_cache(&mut map);
            map.insert(dead_key, mt);
        }
    } else {
        map.remove(&dead_key);
    }
    count
}

/// Cached variant of `bg_lines` for background `MirrorPoller` hook lookups.
pub fn bg_lines_cached(dir: &Path, key: &str, env: &BgEnv) -> Vec<String> {
    let mtime = bg_meta_mtime(dir, key);
    let dead_key = (dir.to_path_buf(), key.to_string());
    if let Some(mt) = mtime {
        let map = bg_dead_cache().lock().unwrap_or_else(PoisonError::into_inner);
        if map.get(&dead_key).is_some_and(|prev| *prev == mt) {
            return Vec::new();
        }
    }
    let Some(meta) = bg_tasks::read_bg_meta(dir, key) else {
        return Vec::new();
    };
    let session = meta.get("session_id").and_then(|v| v.as_str()).unwrap_or("");
    let tasks = meta.get("background_tasks");
    let mut scan_started: Option<SystemTime> = None;
    let alive = if !bg_tasks::has_shell_output_files(tasks, session, env) {
        bg_tasks::alive_tasks_with_scan(tasks, session, false, env, &BgScan::default())
    } else if let Some((sc, started)) = cached_bg_scan_with_time(env, false) {
        scan_started = Some(started);
        bg_tasks::alive_tasks_with_scan(tasks, session, false, env, &sc)
    } else {
        let started = SystemTime::now();
        let sc = bg_tasks::scan(env);
        scan_started = Some(started);
        bg_tasks::alive_tasks_with_scan(tasks, session, false, env, &sc)
    };
    if alive.is_empty() {
        if let Some(mt) = mtime {
            if scan_started.is_none_or(|started| started >= mt) {
                let mut map = bg_dead_cache().lock().unwrap_or_else(PoisonError::into_inner);
                prune_bg_dead_cache(&mut map);
                map.insert(dead_key, mt);
            } else {
                let _ = cached_bg_scan_with_time(env, true);
            }
        }
    } else {
        bg_dead_cache().lock().unwrap_or_else(PoisonError::into_inner).remove(&dead_key);
    }
    bg_tasks::task_lines(&alive)
}

/// Background lines and live items of hook `key` from the worker's cached
/// `/proc` scan only (for the status tooltip, redone every 3 s on the GTK
/// thread): before the first scan is ready, tasks that need one are left
/// out instead of scanning `/proc` here.
pub fn bg_tip_cached(dir: &Path, key: &str, env: &BgEnv) -> (Vec<String>, Vec<Value>) {
    let Some(meta) = bg_tasks::read_bg_meta(dir, key) else {
        return (Vec::new(), Vec::new());
    };
    let session = meta.get("session_id").and_then(|v| v.as_str()).unwrap_or("");
    let tasks = meta.get("background_tasks");
    let sc = if bg_tasks::has_shell_output_files(tasks, session, env) {
        match cached_bg_scan_with_time(env, false) {
            Some((sc, _)) => sc,
            None => return (Vec::new(), Vec::new()),
        }
    } else {
        Arc::new(BgScan::default())
    };
    let lines = bg_tasks::task_lines(&bg_tasks::alive_tasks_with_scan(tasks, session, false, env, &sc));
    (lines, bg_tasks::task_items_with_scan(tasks, session, env, &sc))
}

/// All live background tasks and listening servers of hook `key`
/// (Python `_agent_hook_bg_items`), for the menu and `bg_list`.
pub fn bg_items(dir: &Path, key: &str, env: &BgEnv) -> Vec<Value> {
    let Some(meta) = bg_tasks::read_bg_meta(dir, key) else {
        return Vec::new();
    };
    let session = meta.get("session_id").and_then(|v| v.as_str()).unwrap_or("");
    bg_tasks::task_items(meta.get("background_tasks"), session, env)
}

/// Stop one background shell task by signalling the processes that write
/// its output file: SIGTERM, then SIGKILL after 1.5 s for any still there
/// (Python `_stop_bg_task`). Unlike Python, only PIDs that run below
/// `allowed_root` (the tab's AI process) are signalled.
pub fn stop_bg_task(env: &BgEnv, session: &str, task_id: &str, note_output: bool, allowed_root: i32) -> (u16, Value) {
    if session.is_empty() || session.contains('/') || !bg_tasks::valid_task_id(task_id) {
        return (400, json!({ "error": "invalid task id" }));
    }
    let Some(out_path) = bg_tasks::task_output_file(env, session, task_id) else {
        return (404, json!({ "error": "background task not found or already ended" }));
    };
    let out = out_path.to_string_lossy().into_owned();
    let me = std::process::id() as i32;
    let all = bg_tasks::output_writer_pids(&env.proc_root, &out, me);
    if all.is_empty() {
        return (200, json!({ "ok": true, "stopped": [], "already_ended": true }));
    }
    let pids: Vec<i32> = all
        .into_iter()
        .filter(|&p| bg_tasks::is_descendant(&env.proc_root, p, allowed_root))
        .collect();
    if pids.is_empty() {
        return (409, json!({ "error": "that task is not run by this tab's AI: not stopped" }));
    }
    if note_output {
        if let Ok(mut f) = fs::OpenOptions::new().append(true).open(&out_path) {
            use std::io::Write;
            let _ = f.write_all(b"\n[tabit] Stopped by user.\n");
        }
    }
    let mut sent: Vec<i32> = pids
        .into_iter()
        .filter(|&p| unsafe { libc::kill(p, libc::SIGTERM) } == 0)
        .collect();
    sent.sort_unstable();
    if !sent.is_empty() {
        let env2 = env.clone();
        let sent2 = sent.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1500));
            let still = bg_tasks::output_writer_pids(&env2.proc_root, &out, me);
            for p in sent2.into_iter().filter(|p| still.contains(p)) {
                unsafe { libc::kill(p, libc::SIGKILL) };
            }
        });
    }
    (200, json!({ "ok": true, "stopped": sent }))
}

fn tmux_capture(sock: &[String], target: &str, ansi: bool) -> Vec<String> {
    let mut cmd = Command::new("tmux");
    cmd.args(sock).arg("capture-pane");
    if ansi {
        cmd.arg("-e");
    }
    match cmd.args(["-t", target, "-p", "-S", "-40"]).output() {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).lines().map(str::to_string).collect(),
        _ => Vec::new(),
    }
}

fn tmux_key(sock: &[String], target: &str, key: &str) {
    let _ = Command::new("tmux").args(sock).args(["send-keys", "-t", target, key]).output();
}

/// Stop a background shell through Claude Code's own Background tasks panel,
/// so Claude does not wake up on SIGTERM (Python `_stop_claude_bg_via_ui`).
/// Only when the prompt box is empty. True only once the writers are gone.
/// Blocks for a few seconds: never call it on the GTK thread.
pub fn stop_bg_via_ui(env: &BgEnv, tmux_sess: &str, task: &Value, out_path: &str, allowed_root: i32) -> bool {
    if tmux_sess.is_empty() || out_path.is_empty() || !task.is_object() {
        return false;
    }
    let s = |k: &str| task.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let (d, c, i) = (s("description"), s("command"), s("id"));
    let needles = [d.as_str(), c.as_str(), i.as_str()];
    let target = crate::session::tmux_exact(tmux_sess);
    let sock = crate::session::tmux_sock(tmux_sess);
    let cap = || tmux_capture(&sock, &target, false);
    let nap = |ms| std::thread::sleep(Duration::from_millis(ms));
    let me = std::process::id() as i32;

    if !bg_tasks::prompt_empty(&tmux_capture(&sock, &target, true)) {
        return false;
    }
    tmux_key(&sock, &target, "Down");
    nap(350);
    let mut st = bg_tasks::panel_match(&cap(), &needles);
    if !st.open && st.pill_selected {
        tmux_key(&sock, &target, "Enter");
        nap(350);
        st = bg_tasks::panel_match(&cap(), &needles);
    }
    if !st.open {
        if st.pill_selected {
            tmux_key(&sock, &target, "Escape");
        }
        return false;
    }
    let done = (|| {
        for _ in 0..12 {
            if st.selected_matches || !st.has_match || !st.in_list {
                break;
            }
            tmux_key(&sock, &target, "Down");
            nap(150);
            st = bg_tasks::panel_match(&cap(), &needles);
        }
        if st.selected_matches && st.kill_key.is_empty() {
            tmux_key(&sock, &target, "Enter");
            nap(350);
            st = bg_tasks::panel_match(&cap(), &needles);
        }
        if !st.selected_matches || st.kill_key.is_empty() {
            return false;
        }
        tmux_key(&sock, &target, &st.kill_key);
        for _ in 0..15 {
            nap(200);
            if bg_tasks::output_writer_pids(&env.proc_root, out_path, me).is_empty() {
                return true;
            }
        }
        let after = bg_tasks::panel_match(&cap(), &needles);
        if !after.open || !after.has_match {
            let sess_id = Path::new(out_path)
                .parent()
                .and_then(Path::parent)
                .and_then(Path::file_name)
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            return stop_bg_task(env, &sess_id, &i, false, allowed_root).0 == 200;
        }
        false
    })();
    if bg_tasks::panel_match(&cap(), &needles).open {
        tmux_key(&sock, &target, "Escape");
    }
    done
}

/// Stop one background shell task of hook `key` (Python
/// `_agent_hook_bg_stop`): through Claude's panel when `can_ui`, else (or
/// when that fails) by signalling its writers below `allowed_root`.
pub fn agent_hook_bg_stop(
    env: &BgEnv,
    dir: &Path,
    key: &str,
    task_id: &str,
    tmux_sess: Option<&str>,
    can_ui: bool,
    allowed_root: i32,
) -> (u16, Value) {
    let Some(meta) = bg_tasks::read_bg_meta(dir, key) else {
        return (404, json!({ "error": "no background task record for this tab" }));
    };
    let empty = Vec::new();
    let tasks = meta.get("background_tasks").and_then(|v| v.as_array()).unwrap_or(&empty);
    let Some(hit) = tasks.iter().find(|t| {
        t.is_object() && t.get("id").map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string())).as_deref() == Some(task_id)
    }) else {
        return (404, json!({ "error": "background task not found" }));
    };
    if hit.get("type").and_then(|v| v.as_str()) != Some("shell") {
        return (400, json!({ "error": "only background shell tasks can be stopped" }));
    }
    let session = meta.get("session_id").and_then(|v| v.as_str()).unwrap_or("");
    let desc = {
        let d = hit.get("description").and_then(|v| v.as_str()).unwrap_or("");
        let d = if d.is_empty() { hit.get("command").and_then(|v| v.as_str()).unwrap_or("") } else { d };
        d.trim().to_string()
    };
    let with_task = |mut body: Value| {
        if !desc.is_empty() {
            body["task"] = json!(desc);
        }
        body
    };
    if let Some(ts) = tmux_sess.filter(|s| can_ui && !s.is_empty()) {
        if !session.is_empty() && !session.contains('/') && bg_tasks::valid_task_id(task_id) {
            if let Some(out) = bg_tasks::task_output_file(env, session, task_id) {
                if stop_bg_via_ui(env, ts, hit, &out.to_string_lossy(), allowed_root) {
                    return (200, with_task(json!({ "ok": true, "method": "ui" })));
                }
            }
        }
    }
    let (code, body) = stop_bg_task(env, session, task_id, true, allowed_root);
    if code == 200 {
        (code, with_task(body))
    } else {
        (code, body)
    }
}

/// The PID of the process in a tmux session's pane (for a tabit AI tab:
/// the AI itself, as its wrapper `exec`s it).
/// A tmux that does not answer in time gives None, as an error does.
pub fn tmux_pane_pid(session: &str) -> Option<i32> {
    let (ok, out) = crate::ai_launch::run_timeout(
        Command::new("tmux")
            .args(crate::session::tmux_sock(session))
            .args(["display-message", "-p", "-t", &crate::session::tmux_exact(session), "#{pane_pid}"]),
        crate::session::TMUX_GTK_LIMIT,
    )?;
    if !ok {
        return None;
    }
    out.trim().parse().ok()
}

/// The memory pressure systemd-oomd watches, in % ("full avg10"): this
/// user's systemd, else the whole machine (Python `_mem_pressure`).
pub fn mem_pressure() -> Option<f64> {
    let uid = unsafe { libc::getuid() };
    let user = format!("/sys/fs/cgroup/user.slice/user-{uid}.slice/user@{uid}.service/memory.pressure");
    [user.as_str(), "/proc/pressure/memory"]
        .iter()
        .find_map(|p| fs::read_to_string(p).ok().and_then(|t| parse_psi_full_avg10(&t)))
}

/// `full avg10=<val>` of a PSI file.
pub fn parse_psi_full_avg10(text: &str) -> Option<f64> {
    text.lines()
        .find(|l| l.starts_with("full "))
        .and_then(|l| l.split_whitespace().find_map(|t| t.strip_prefix("avg10=")))
        .and_then(|v| v.parse().ok())
}

#[derive(Default)]
pub struct AiTracker {
    pub episode: Episode,
    pub display: Display,
    pub last_status: String,
    /// work read off the screen: agy's tasks when idle, Claude's agents
    /// and shells while it works (Claude only)
    pub screen_bg: Vec<String>,
    /// background: the reply of the turn that ended is not seen yet
    pub unseen: bool,
    /// OSC 0/2 window title (a braille spinner says busy)
    pub osc_title: String,
    /// when Esc or Ctrl+C last went to this tab (wall secs)
    pub esc_at: f64,
    /// a status look is due at this wall time (output or title changed)
    pub due: Option<f64>,
    /// hook file mtime the quick poll last saw
    pub polled_mtime: f64,
    hook_mtime: f64,
    hook_back: String,
    hook_scan: Option<HookScan>,
    hook_seen: Option<(&'static str, f64)>,
    hook_busy_at: f64,
    hook_seen_text: Option<String>,
    hook_seen_at: f64,
    idle_quiet_at: Option<(f64, f64)>,
}

/// What a status look needs to know of the tab.
pub struct AiLook<'a> {
    /// herdr agent id (`agent_kind`): picks the manifest; agy has its own menus
    pub kind: &'a str,
    pub argv: &'a [String],
    pub hook_key: Option<&'a str>,
    pub esc_ends_turn: bool,
    /// selected in a window that has the focus
    pub selected: bool,
    pub exited: bool,
    pub asleep: bool,
}

impl AiTracker {
    /// Output came from the tab: PTY time only. It does not enter working
    /// by itself (user keystrokes also fire contents-changed).
    pub fn note_output(&mut self, now: f64) {
        self.episode.last_pty = now;
    }

    /// Esc or Ctrl+C went to this tab. Not when a tmux tab is scrolled up:
    /// the key then goes to tmux, not to claude.
    pub fn note_interrupt(&mut self, now: f64, scrolled: bool) {
        if !scrolled {
            self.esc_at = now;
        }
    }

    /// Hook raw status (Python `_agent_hook_raw`), or None when the tab's
    /// hooks wrote nothing.
    fn hook_raw(&mut self, dir: &Path, key: &str, bg_alive: impl FnOnce() -> usize) -> Option<String> {
        let hook = read_hook_file(dir, key)?;
        self.hook_mtime = hook.mtime;
        self.hook_back = hook.back.clone();
        let st = hook_raw_status(&hook.state, bg_alive);
        if st == "idle" || hook.tx.is_empty() {
            return Some(st.to_string());
        }
        let seen = scan_interrupt(self.hook_scan, &hook);
        self.hook_scan = Some(seen);
        Some((if seen.found { "idle" } else { st }).to_string())
    }

    /// `seen`, the screen's word, unless the tab is scrolled up and shows
    /// old lines (Python `_agent_hook_screen_says`). tmux is asked once per
    /// hook event: a denied question leaves the state blocked until the
    /// next one, and this runs on every look.
    fn screen_says(&mut self, what: &'static str, seen: bool, scrolled: &mut dyn FnMut() -> bool) -> bool {
        if !seen {
            return false;
        }
        if self.hook_seen == Some((what, self.hook_mtime)) {
            return true;
        }
        if scrolled() {
            return false;
        }
        self.hook_seen = Some((what, self.hook_mtime));
        true
    }

    /// Only a hook ends a turn, and a reply streaming in shows no busy
    /// line, so a short quiet alone is not the end (Python
    /// `_agent_hook_still_busy`). After an Esc or Ctrl+C pressed here since
    /// the last event, the turn is over once the busy line has been gone a
    /// few seconds. Without a key, it is over when the busy line is gone and
    /// the screen has not changed for AGENT_HOOK_STALE_S (not while the tab
    /// is scrolled up).
    fn hook_still_busy(&mut self, text: &str, now: f64, pack: &PatternPack, scrolled: &mut dyn FnMut() -> bool) -> bool {
        if bottom_live_busy(text, pack) {
            self.hook_busy_at = now;
            return true;
        }
        if self.hook_seen_text.as_deref() != Some(text) {
            self.hook_seen_text = Some(text.to_string());
            self.hook_seen_at = now;
        }
        let hook_at = self.hook_mtime;
        let quiet = now - self.hook_seen_at.max(self.hook_busy_at).max(hook_at);
        if self.screen_says("stale", quiet >= AGENT_HOOK_STALE_S, scrolled) {
            return false;
        }
        if self.esc_at <= hook_at {
            return true;
        }
        now - self.esc_at.max(self.hook_busy_at) < AGENT_HOOK_QUIET_S
    }

    /// The hook state checked against the screen (Python
    /// `_update_agent_status`): blocked->working when the busy line is back,
    /// a sub-agent's answered question, a dialog on screen, and Esc.
    #[allow(clippy::too_many_arguments)]
    fn hook_screen_step(
        &mut self,
        hook_raw: &str,
        text: &str,
        pty: f64,
        now: f64,
        esc_ends_turn: bool,
        pack: &PatternPack,
        scrolled: &mut dyn FnMut() -> bool,
    ) -> String {
        let mut raw = hook_raw.to_string();
        let asking = dialog_open(text);
        if raw == "blocked" && bottom_live_busy(text, pack) {
            // approved: no hook runs until the tool ends, but the busy line
            // is back (it is not on screen while claude asks)
            raw = "working".into();
        } else if raw == "blocked" && !self.hook_back.is_empty() && self.screen_says("answered", !asking, scrolled) {
            // a sub-agent's question is gone from the screen: approved or
            // denied, and No runs no hook
            raw = self.hook_back.clone();
        } else if raw == "background" && self.screen_says("asking", asking, scrolled) {
            // a sub-agent asks; a Stop from an older hooks file did not know
            raw = "blocked".into();
        }
        if raw == "idle" && !text.is_empty() {
            if self.screen_says("asking", asking, scrolled) {
                // a menu shown before a turn starts (workspace trust,
                // "resume this long, idle conversation?") runs no hook
                raw = "blocked".into();
            } else if pty <= self.hook_mtime {
                self.idle_quiet_at = Some((self.hook_mtime, pty));
            }
        }
        if raw == "working" && self.screen_says("asking", asking, scrolled) {
            // claude asks, but another tool of the turn ended after the
            // question and its hook wrote working
            raw = "blocked".into();
        }
        // Esc ends a Claude turn and runs no hook. Grok reports a cancel
        // on its own, and Esc there does not stop the turn.
        if raw == "working" && esc_ends_turn && !self.hook_still_busy(text, now, pack, scrolled) {
            raw = "idle".into();
        }
        raw
    }

    /// One status look. The screen (`get_text`) is read only when needed:
    /// not asleep, exited, or idle by a hook with a quiet screen. `scrolled`
    /// asks tmux whether the tab is scrolled up, at most once per hook event.
    pub fn update(
        &mut self,
        store: &ManifestStore,
        look: &AiLook,
        hook_dir: &Path,
        get_text: impl FnOnce() -> String,
        mut scrolled: impl FnMut() -> bool,
    ) -> String {
        if look.asleep {
            self.screen_bg.clear();
            self.unseen = false;
            self.last_status = "asleep".to_string();
            return "asleep".to_string();
        }
        let now = now_secs();
        let prev_raw = self.episode.prev_raw.clone();
        let pack = default_pack();
        let hook = if look.exited {
            None
        } else {
            look.hook_key
                .and_then(|key| self.hook_raw(hook_dir, key, || bg_alive_count_cached(hook_dir, key, &bg_env())))
        };

        let raw = if look.exited {
            self.screen_bg.clear();
            "exited".to_string()
        } else if let Some(hook_raw) = hook {
            self.screen_bg.clear();
            let pty = self.episode.last_pty;
            let text = if idle_quiet(&hook_raw, pty, self.hook_mtime, self.idle_quiet_at) {
                String::new()
            } else {
                get_text()
            };
            let raw = self.hook_screen_step(&hook_raw, &text, pty, now, look.esc_ends_turn, pack, &mut scrolled);
            if raw == "working" && look.kind == "claude" {
                self.screen_bg = claude_bg_tasks_from_screen(&text);
            }
            raw
        } else {
            let screen = get_text();
            let (m_state, m_rule, flags) = store.evaluate(&screen, look.kind, &self.osc_title, "");
            // agents whose manifest alone says when they ask: the shared
            // blocked chrome is Claude's, and agy shows "esc to cancel"
            // while it works
            let chrome = look.kind != "agy";
            let ev = gather_evidence(&screen, &self.osc_title, m_state, m_rule, flags, pack, chrome);
            let argv: Vec<&str> = look.argv.iter().map(String::as_str).collect();
            let mut detected = detect_raw(&ev, &self.episode, now, pack, &argv, &screen, chrome);
            if look.kind == "agy" && detected == "idle" {
                let bg = agy_bg_tasks_from_screen(&screen);
                if !bg.is_empty() {
                    detected = "background".to_string();
                    self.screen_bg = bg;
                } else {
                    self.screen_bg.clear();
                }
            } else if detected == "working" && look.kind == "claude" {
                self.screen_bg = claude_bg_tasks_from_screen(&screen);
            } else {
                self.screen_bg.clear();
            }
            detected
        };

        self.episode = apply_raw_to_episode(&self.episode, &raw, now);
        let prev_ui = self.display.ui.clone();
        self.display = display_step(
            &raw,
            &self.display,
            look.selected,
            now,
            READY_STABLE_S,
            look.exited,
            prev_raw.as_deref(),
        );

        let next = self
            .display
            .ui
            .clone()
            .unwrap_or_else(|| "idle".to_string());
        self.unseen = bg_unseen_step(prev_ui.as_deref(), &next, look.selected, self.unseen);
        self.last_status = next.clone();
        // the desktop popup waits out DELAY_S and is sent from toasts.rs
        next
    }
}

/// Output or a title change asks for a status look this long after
/// (Python `_AGENT_DEBOUNCE_MS`). A pending look is not pushed back by more
/// output, so a tab that streams is looked at 2.5 times a second at most.
pub const AI_DEBOUNCE_MS: u32 = 400;
/// How often the hook files are checked for a new state (one stat per AI
/// tab), so a hook that just wrote shows at once, not at the 2 s tick.
pub const AI_HOOK_POLL_MS: u32 = 500;

thread_local! {
    static AI_TIMER_ARMED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static AI_POLL_ON: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Run `f` on the app and tab `id`, unless the app is busy.
fn with_tab(id: &str, f: impl FnOnce(&mut crate::app::TabitApp, usize)) {
    let Some(app) = crate::chrome::app_rc() else { return };
    let Ok(mut m) = app.try_borrow_mut() else { return };
    if let Some(idx) = m.tabs.iter().position(|t| t.id == id) {
        f(&mut m, idx);
    }
}

/// A look at tab `idx` is due soon, unless one already is.
fn want_look(m: &mut crate::app::TabitApp, idx: usize) {
    let t = &mut m.tabs[idx].ai_tracker;
    if t.due.is_none() {
        t.due = Some(now_secs() + f64::from(AI_DEBOUNCE_MS) / 1000.0);
    }
    arm_look_timer(AI_DEBOUNCE_MS);
}

fn arm_look_timer(ms: u32) {
    if AI_TIMER_ARMED.with(|c| c.replace(true)) {
        return;
    }
    tabit_vte::events::timeout_add(ms, || {
        AI_TIMER_ARMED.with(|c| c.set(false));
        let Some(app) = crate::chrome::app_rc() else { return false };
        let next = match app.try_borrow_mut() {
            Ok(mut m) => {
                let now = now_secs();
                let due: Vec<usize> = (0..m.tabs.len())
                    .filter(|&i| m.tabs[i].ai_tracker.due.is_some_and(|d| d <= now))
                    .collect();
                for &i in &due {
                    m.tabs[i].ai_tracker.due = None;
                }
                m.ai_status_now(&due);
                m.tabs.iter().filter_map(|t| t.ai_tracker.due).reduce(f64::min).map(|d| d - now)
            }
            // busy: try again shortly
            Err(_) => Some(0.05),
        };
        if let Some(wait) = next {
            arm_look_timer(((wait * 1000.0).ceil() as u32).clamp(10, AI_DEBOUNCE_MS));
        }
        false
    });
}

/// contents-changed of an AI tab (Python `_on_activity`).
pub fn on_ai_output(id: &str) {
    with_tab(id, |m, idx| {
        m.tabs[idx].ai_tracker.note_output(now_secs());
        want_look(m, idx);
    });
}

/// window-title-changed of an AI tab (Python `_on_ai_term_title_changed`).
pub fn on_ai_title(id: &str, title: String) {
    with_tab(id, |m, idx| {
        m.tabs[idx].ai_tracker.osc_title = title;
        want_look(m, idx);
    });
}

/// A key pressed in an AI tab's terminal. The key always goes on.
pub fn on_ai_key(id: &str, event: *mut std::ffi::c_void) {
    let (kv, state) = tabit_vte::gtk::event_key(event);
    // typed here: Claude's box is the user's now (Python `_tg_box_back`)
    if !is_modifier_keyval(kv) {
        with_tab(id, |m, idx| m.tabs[idx].box_back = None);
    }
    if kv == 0xff1b || state & (1 << 2) != 0 {
        let first = tabit_vte::gtk::event_key_first_layout(event);
        if is_interrupt_key(kv, first, state) {
            with_tab(id, |m, _| m.ai_note_interrupt(id));
        }
    }
}

/// Check the AI tabs' hook files every AI_HOOK_POLL_MS (started once).
pub fn start_hook_poll() {
    if AI_POLL_ON.with(|c| c.replace(true)) {
        return;
    }
    tabit_vte::events::timeout_add(AI_HOOK_POLL_MS, || {
        let Some(app) = crate::chrome::app_rc() else { return true };
        let Ok(mut m) = app.try_borrow_mut() else { return true };
        let dir = hooks_dir();
        let mut changed = Vec::new();
        for (i, t) in m.tabs.iter_mut().enumerate() {
            if !t.saved.is_ai() || t.exited || t.saved.asleep {
                continue;
            }
            let mt = hook_file_mtime(&dir, &t.hook_key());
            if mt != t.ai_tracker.polled_mtime {
                t.ai_tracker.polled_mtime = mt;
                changed.push(i);
            }
        }
        m.ai_status_now(&changed);
        true
    });
}

impl crate::app::TabitApp {
    /// Esc or Ctrl+C went to AI tab `id` (Python `_agent_note_interrupt`):
    /// a stopped Claude turn runs no hook, so this ends it. The desk keys
    /// call it, and so do the phone's "esc" / "ctrl-c" keys
    /// (`is_interrupt_remote_key`).
    pub fn ai_note_interrupt(&mut self, id: &str) {
        let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) else { return };
        if !t.saved.is_ai() {
            return;
        }
        let scrolled = t.saved.tmux_session().is_some_and(|s| tmux_pane_in_mode(&s));
        t.ai_tracker.note_interrupt(now_secs(), scrolled);
    }
}

/// When to put an idle AI tab to sleep (Python `_ai_sleep_tick`): look every
/// 5 s; pressure at or over 20% two looks in a row, and not within the wait
/// after the last sleep (30 s, or 10 s at 35% and over).
#[derive(Default)]
pub struct PressureGuard {
    high: u32,
    slept_at: Option<f64>,
    last_look: Option<f64>,
}

impl PressureGuard {
    pub fn new() -> Self {
        Self::default()
    }

    /// Seconds on a monotonic clock, for `look`.
    pub fn now() -> f64 {
        static START: OnceLock<Instant> = OnceLock::new();
        START.get_or_init(Instant::now).elapsed().as_secs_f64() + 1.0
    }

    /// Some(pressure) when one tab should sleep now. Call `slept` after
    /// one did.
    pub fn look(&mut self, enabled: bool, now: f64, read: impl FnOnce() -> Option<f64>) -> Option<f64> {
        if self.last_look.is_some_and(|t| now - t < AI_SLEEP_POLL_SEC) {
            return None;
        }
        self.last_look = Some(now);
        if !enabled {
            self.high = 0;
            return None;
        }
        let p = match read() {
            Some(p) if p >= AI_SLEEP_PRESSURE => p,
            _ => {
                self.high = 0;
                return None;
            }
        };
        self.high += 1;
        let wait = if p >= AI_SLEEP_URGENT_PRESSURE { AI_SLEEP_URGENT_WAIT_SEC } else { AI_SLEEP_WAIT_SEC };
        let blocked = self.slept_at.is_some_and(|t| now - t < wait);
        if self.high < 2 || blocked {
            return None;
        }
        Some(p)
    }

    pub fn slept(&mut self, now: f64) {
        self.slept_at = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn psi_full_line_is_read() {
        let t = "some avg10=50.00 avg60=1.00 avg300=0.00 total=1\nfull avg10=22.50 avg60=0.10 avg300=0.00 total=2\n";
        assert_eq!(parse_psi_full_avg10(t), Some(22.5));
        assert_eq!(parse_psi_full_avg10("some avg10=50.00\n"), None);
    }

    #[test]
    fn pressure_needs_two_looks_and_waits_between_sleeps() {
        let mut g = PressureGuard::new();
        assert_eq!(g.look(true, 100.0, || Some(25.0)), None); // first high look
        assert_eq!(g.look(true, 102.0, || Some(25.0)), None); // too soon: not a look
        assert_eq!(g.look(true, 105.0, || Some(25.0)), Some(25.0));
        g.slept(105.0);
        assert_eq!(g.look(true, 110.0, || Some(25.0)), None); // 30 s wait
        assert_eq!(g.look(true, 136.0, || Some(25.0)), Some(25.0));
        g.slept(136.0);
        assert_eq!(g.look(true, 147.0, || Some(40.0)), Some(40.0)); // urgent: 10 s wait
        // low pressure resets the count
        let mut g = PressureGuard::new();
        g.look(true, 0.0, || Some(25.0));
        g.look(true, 5.0, || Some(5.0));
        assert_eq!(g.look(true, 10.0, || Some(25.0)), None);
        assert_eq!(g.look(false, 15.0, || Some(90.0)), None);
        assert_eq!(g.look(true, 20.0, || None), None);
    }

    #[test]
    fn background_hook_word_needs_live_work() {
        assert_eq!(hook_raw_status("working", || 0), "working");
        assert_eq!(hook_raw_status("asking", || 0), "blocked");
        assert_eq!(hook_raw_status("background", || 2), "background");
        assert_eq!(hook_raw_status("background", || 0), "idle");
        assert_eq!(hook_raw_status("idle", || 9), "idle");
    }

    #[test]
    fn hook_bg_stop_refuses_unknown_and_non_shell_tasks() {
        let root = std::env::temp_dir().join(format!("tabit-bgstop-{}-{}", std::process::id(), crate::session::generate_tab_id()));
        let env = BgEnv { proc_root: root.join("proc"), claude_tmp: root.join("claude") };
        fs::create_dir_all(&env.proc_root).unwrap();
        fs::create_dir_all(&env.claude_tmp).unwrap();
        let none = agent_hook_bg_stop(&env, &root, "ai-x", "b1", None, false, 1);
        assert_eq!(none, (404, json!({ "error": "no background task record for this tab" })));
        fs::write(root.join("ai-x.bg"), r#"{"session_id":"s1","background_tasks":[
            {"id":"a1","type":"agent","status":"running"},
            {"id":"b1","type":"shell","status":"running","description":"npm run dev"}]}"#).unwrap();
        assert_eq!(agent_hook_bg_stop(&env, &root, "ai-x", "zz", None, false, 1).0, 404);
        assert_eq!(
            agent_hook_bg_stop(&env, &root, "ai-x", "a1", None, false, 1),
            (400, json!({ "error": "only background shell tasks can be stopped" }))
        );
        // its output file is gone: already ended
        assert_eq!(
            agent_hook_bg_stop(&env, &root, "ai-x", "b1", None, false, 1),
            (404, json!({ "error": "background task not found or already ended" }))
        );
        let tasks = env.claude_tmp.join("-p").join("s1").join("tasks");
        fs::create_dir_all(&tasks).unwrap();
        fs::write(tasks.join("b1.output"), "").unwrap();
        assert_eq!(
            agent_hook_bg_stop(&env, &root, "ai-x", "b1", None, false, 1),
            (200, json!({ "ok": true, "stopped": [], "already_ended": true, "task": "npm run dev" }))
        );
        assert_eq!(stop_bg_task(&env, "s1", "../b1", true, 1).0, 400);
        let _ = fs::remove_dir_all(&root);
    }

    fn spawn_sleep(out: Option<&Path>) -> std::process::Child {
        let mut c = Command::new("sleep");
        c.arg("300");
        if let Some(p) = out {
            c.stdout(std::process::Stdio::from(fs::OpenOptions::new().append(true).open(p).unwrap()));
        }
        c.spawn().unwrap()
    }

    fn gone(child: &mut std::process::Child) -> bool {
        for _ in 0..50 {
            if child.try_wait().unwrap().is_some() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    #[test]
    fn stop_signals_only_writers_below_the_tabs_ai() {
        // real /proc, a temp stand-in for /tmp/claude-<uid>
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!("tabit-bgsig-{}-{}", std::process::id(), crate::session::generate_tab_id()));
        let env = BgEnv { proc_root: PathBuf::from("/proc"), claude_tmp: root.join("claude") };
        let tasks = env.claude_tmp.join("-p").join("s1").join("tasks");
        fs::create_dir_all(&tasks).unwrap();
        let out = tasks.join("b1.output");
        fs::write(&out, "").unwrap();
        let mut worker = spawn_sleep(Some(&out));
        let mut stranger = spawn_sleep(None);
        // the task does not run below `stranger`: refused, worker untouched
        let (code, body) = stop_bg_task(&env, "s1", "b1", true, stranger.id() as i32);
        assert_eq!(code, 409, "{body}");
        assert!(worker.try_wait().unwrap().is_none());
        // below this test process (the tab's AI here): stopped
        let (code, body) = stop_bg_task(&env, "s1", "b1", true, std::process::id() as i32);
        assert_eq!(code, 200, "{body}");
        assert_eq!(body["stopped"], json!([worker.id()]));
        assert!(gone(&mut worker));
        assert!(fs::read_to_string(&out).unwrap().contains("[tabit] Stopped by user."));
        // nothing writes it any more
        assert_eq!(stop_bg_task(&env, "s1", "b1", true, std::process::id() as i32).1["already_ended"], true);
        let _ = stranger.kill();
        let _ = stranger.wait();
        let _ = fs::remove_dir_all(&root);
    }

    fn tmp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tabit-{tag}-{}-{}", std::process::id(), crate::session::generate_tab_id()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn look<'a>(kind: &'a str, argv: &'a [String], key: Option<&'a str>) -> AiLook<'a> {
        AiLook { kind, argv, hook_key: key, esc_ends_turn: esc_ends_turn(argv), selected: false, exited: false, asleep: false }
    }

    fn set_mtime(path: &Path, t: f64) {
        let f = fs::OpenOptions::new().write(true).open(path).unwrap();
        f.set_modified(UNIX_EPOCH + Duration::from_secs_f64(t)).unwrap();
    }

    #[test]
    fn update_reads_the_screen_only_when_needed() {
        let store = ManifestStore::load(None, None);
        let dir = tmp_dir("lazy");
        let argv = vec!["claude".to_string()];
        let mut tracker = AiTracker::default();
        let mut calls = 0usize;
        let mut l = look("claude", &argv, None);
        l.asleep = true;
        assert_eq!(tracker.update(&store, &l, &dir, || { calls += 1; String::new() }, || false), "asleep");
        let mut l = look("claude", &argv, None);
        l.exited = true;
        assert_eq!(tracker.update(&store, &l, &dir, || { calls += 1; String::new() }, || false), "exited");
        assert_eq!(calls, 0);

        // an idle hook with no output since: the screen is not read
        fs::write(dir.join("k1"), "idle\n\n0\n\n").unwrap();
        let mut tracker = AiTracker::default();
        let st = tracker.update(&store, &look("claude", &argv, Some("k1")), &dir, || { calls += 1; String::new() }, || false);
        assert_eq!((st.as_str(), calls), ("idle", 0));
        // a working hook: the screen is read (a dialog or an Esc may show)
        fs::write(dir.join("k1"), "working\n\n0\n\n").unwrap();
        let st = tracker.update(&store, &look("claude", &argv, Some("k1")), &dir, || { calls += 1; "· Simmering… (2s · thinking)".into() }, || false);
        assert_eq!((st.as_str(), calls), ("working", 1));
        // no hook file: the screen decides
        let _ = tracker.update(&store, &look("claude", &argv, Some("nope")), &dir, || { calls += 1; "❯ ".into() }, || false);
        assert_eq!(calls, 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn hook_file_reads_four_lines_and_known_words_only() {
        assert_eq!(
            parse_hook_text("blocked\n/t/s.jsonl\n42\nbackground\nagent1 agent2\n"),
            Some(("blocked".into(), "/t/s.jsonl".into(), 42, "background".into()))
        );
        assert_eq!(parse_hook_text("idle\n"), Some(("idle".into(), String::new(), 0, String::new())));
        assert_eq!(parse_hook_text("thinking\n"), None);
        assert_eq!(parse_hook_text(""), None);
    }

    use std::io::Write as _;

    const MARKER: &[u8] = b"{\"type\":\"user\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"[Request interrupted by user]\"}]}}\n";

    /// Python TestHookRaw: a hook file and the transcript written around it.
    fn hook_raw_with(dir: &Path, state: &str, before: &[u8], after: &[u8]) -> Option<String> {
        let tx = dir.join("s.jsonl");
        fs::write(&tx, before).unwrap();
        fs::write(dir.join("k1"), format!("{state}\n{}\n{}\n", tx.display(), before.len())).unwrap();
        fs::OpenOptions::new().append(true).open(&tx).unwrap().write_all(after).unwrap();
        AiTracker::default().hook_raw(dir, "k1", || 1)
    }

    #[test]
    fn hook_raw_sees_an_esc_in_the_transcript_since_the_event() {
        let dir = tmp_dir("hookraw");
        assert_eq!(AiTracker::default().hook_raw(&dir, "k1", || 1), None);
        for s in ["working", "blocked", "idle", "background"] {
            assert_eq!(hook_raw_with(&dir, s, b"", b"").as_deref(), Some(s));
        }
        assert_eq!(hook_raw_with(&dir, "background", b"", MARKER).as_deref(), Some("idle"));
        assert_eq!(hook_raw_with(&dir, "background", MARKER, b"").as_deref(), Some("background"));
        assert_eq!(hook_raw_with(&dir, "working", b"", MARKER).as_deref(), Some("idle"));
        let no = String::from_utf8_lossy(MARKER).replace("user]", "user for tool use]");
        assert_eq!(hook_raw_with(&dir, "blocked", b"", no.as_bytes()).as_deref(), Some("idle"));
        assert_eq!(hook_raw_with(&dir, "working", MARKER, b"{\"type\":\"assistant\"}\n").as_deref(), Some("working"));
        let quoted = br#"{"type":"user","content":"\"text\":\"[Request interrupted by user]\""}"#;
        assert_eq!(hook_raw_with(&dir, "working", b"", quoted).as_deref(), Some("working"));
        // a background hook whose work has all ended is idle
        fs::write(dir.join("k1"), "background\n\n0\n").unwrap();
        assert_eq!(AiTracker::default().hook_raw(&dir, "k1", || 0).as_deref(), Some("idle"));

        // the scan reads on from where it stopped, and counts a line cut in two
        let tx = dir.join("s.jsonl");
        fs::write(&tx, b"").unwrap();
        fs::write(dir.join("k1"), format!("working\n{}\n0\n", tx.display())).unwrap();
        let mut t = AiTracker::default();
        let half = MARKER.len() / 2;
        fs::OpenOptions::new().append(true).open(&tx).unwrap().write_all(&MARKER[..half]).unwrap();
        assert_eq!(t.hook_raw(&dir, "k1", || 1).as_deref(), Some("working"));
        fs::OpenOptions::new().append(true).open(&tx).unwrap().write_all(&MARKER[half..]).unwrap();
        assert_eq!(t.hook_raw(&dir, "k1", || 1).as_deref(), Some("idle"));
        let _ = fs::remove_dir_all(&dir);
    }

    // Claude Code screens from Python tests/test_agent_hooks.py
    fn foot(prompt: &str, mode: &str) -> String {
        let rule = "─".repeat(40);
        format!("{rule}\n❯ {prompt}\n{rule}\n  ◆ Haiku 5.5 │ ░░░░░░░░░░ 0% 1M │ $0.00\n  w2\n  ⏵⏵ {mode} (shift+tab to cycle) · ← for agents\n")
    }
    fn busy() -> String {
        format!("❯ Write an essay.\n· Simmering… (2s · thinking)\n{}", foot("", "bypass permissions on"))
    }
    fn busy_long() -> String {
        format!("❯ Write an essay.\n✻ Moonwalking… (1m 5s · ↓ 2.2k tokens · thinking)\n{}", foot("", "bypass permissions on"))
    }
    fn quiet() -> String {
        format!("\n{}", foot("Write an essay.", "bypass permissions on"))
    }
    fn not_asking() -> [String; 2] {
        [
            format!("\n{}", foot("", "accept edits on")),
            format!("● Two agents still run. Do you want to merge once they finish?\n\n{}", foot("", "bypass permissions on")),
        ]
    }
    fn streaming() -> String {
        format!("● The Cat\n\n  One\n\n  At the end of the lane, an old bookshop.\n\n\n{}", foot("", "bypass permissions on"))
    }
    const ASKING: &str = "● Bash(mkdir newdir)\n  ⎿  Waiting…\n Do you want to proceed?\n ❯ 1. Yes\n   2. No\n";
    const DIALOG: &str = "● Bash(touch /tmp/t)\n  ⎿  Waiting…\n\n Bash command\n  touch /tmp/t\n Do you want to proceed?\n ❯ 1. Yes\n   2. Yes, and always allow access to /tmp from this project\n   3. No\n\n Esc to cancel · Tab to amend\n";
    /// Claude's hint line while sub-agents run: "esc to cancel" comes last.
    const AGENTS_DIALOG: &str = " │ rm -rf $P/*\n\n Do you want to proceed?\n ❯ 1. Yes\n   2. No\n ↑ 1 more line\n tab to amend · ctrl+x ctrl+k twice to stop background agents · esc to cancel\n";
    const RESUME: &str = " This conversation has been inactive for 1h 8m and is 269.2k tokens long.\n Resuming it will use about 5% of your 5-hour usage limit.\n\n ❯ 1. Resume\n   2. Start a new conversation  Claude can look this one up\n\n Enter to confirm · Esc to resume\n";

    /// Python TestHookBeatsScreen.run_update: (status, screen read).
    #[derive(Default)]
    struct Run {
        esc_age: Option<f64>,
        event_age: Option<f64>,
        pty_age: Option<f64>,
        scrolled: bool,
        back: &'static str,
        busy_age: Option<f64>,
        seen_age: Option<f64>,
        grok: bool,
    }

    fn run_update(state: &str, screen: &str, r: Run) -> (String, bool, AiTracker) {
        let store = ManifestStore::load(None, None);
        let dir = tmp_dir("hookscreen");
        let path = dir.join("k1");
        fs::write(&path, format!("{state}\n\n0\n{}\n", r.back)).unwrap();
        let now = now_secs();
        set_mtime(&path, now - r.event_age.unwrap_or(10.0));
        let mut t = AiTracker {
            display: Display { ui: Some("idle".into()), ..Default::default() },
            ..Default::default()
        };
        t.episode.last_pty = r.pty_age.map_or(0.0, |a| now - a);
        t.esc_at = r.esc_age.map_or(0.0, |a| now - a);
        t.hook_busy_at = r.busy_age.map_or(0.0, |a| now - a);
        if let Some(a) = r.seen_age {
            t.hook_seen_text = Some(screen.to_string());
            t.hook_seen_at = now - a;
        }
        let argv: Vec<String> = if r.grok {
            ["bash", "-c", "cd /tmp/x || exit 1; exec grok"].map(String::from).to_vec()
        } else {
            vec!["claude".into()]
        };
        let mut read = false;
        let st = t.update(&store, &look("claude", &argv, Some("k1")), &dir, || { read = true; screen.to_string() }, || r.scrolled);
        let _ = fs::remove_dir_all(&dir);
        (st, read, t)
    }

    fn st(state: &str, screen: &str, r: Run) -> String {
        run_update(state, screen, r).0
    }

    #[test]
    fn hook_state_checked_against_the_screen() {
        let pty1 = || Run { pty_age: Some(1.0), ..Default::default() };
        // idle: not read without output since the hook; a menu before a turn is blocked
        let (s, read, _) = run_update("idle", &busy(), Run::default());
        assert_eq!((s.as_str(), read), ("idle", false));
        let (s, read, _) = run_update("idle", RESUME, pty1());
        assert_eq!((s.as_str(), read), ("blocked", true));
        assert_eq!(st("idle", &quiet(), pty1()), "idle");
        // SessionStart hook landed 0.2 s after a dialog was drawn
        assert_eq!(st("idle", RESUME, Run { pty_age: Some(10.2), ..Default::default() }), "blocked");
        // background: a sub-agent's dialog is blocked, nobody asking stays
        assert_eq!(st("background", DIALOG, Run::default()), "blocked");
        assert_eq!(st("background", AGENTS_DIALOG, Run::default()), "blocked");
        assert_eq!(st("blocked", AGENTS_DIALOG, Run { back: "background", ..Default::default() }), "blocked");
        for s in std::iter::once(quiet()).chain(not_asking()) {
            assert_eq!(st("background", &s, Run::default()), "background", "{s}");
            // a sub-agent's answered question goes back
            assert_eq!(st("blocked", &s, Run { back: "background", ..Default::default() }), "background", "{s}");
        }
        assert_eq!(st("blocked", DIALOG, Run { back: "background", ..Default::default() }), "blocked");
        assert_eq!(st("blocked", &quiet(), Run::default()), "blocked");
        assert_eq!(st("blocked", ASKING, Run::default()), "blocked");
        // approved: the busy line is back
        assert_eq!(st("blocked", &busy(), Run::default()), "working");
        // working stays working on a busy screen, even after an Esc
        assert_eq!(st("working", &busy(), Run { esc_age: Some(5.0), ..Default::default() }), "working");
        assert_eq!(st("working", &busy_long(), Run { esc_age: Some(5.0), ..Default::default() }), "working");
        // a question on screen beats working
        assert_eq!(st("working", DIALOG, Run::default()), "blocked");
    }

    #[test]
    fn esc_and_a_still_screen_end_a_turn() {
        let w = |r: Run| st("working", &quiet(), r);
        // a stalled reply with no Esc stays working
        for s in [streaming(), quiet()] {
            assert_eq!(st("working", &s, Run { event_age: Some(60.0), ..Default::default() }), "working");
        }
        // Esc then quiet for 3 s: idle; not for grok, not right away, not before the event
        assert_eq!(w(Run { esc_age: Some(5.0), ..Default::default() }), "idle");
        assert_eq!(w(Run { esc_age: Some(5.0), grok: true, ..Default::default() }), "working");
        assert_eq!(w(Run { esc_age: Some(1.0), ..Default::default() }), "working");
        assert_eq!(w(Run { esc_age: Some(5.0), event_age: Some(1.0), ..Default::default() }), "working");
        // typing into the prompt after an Esc does not hold working
        assert_eq!(w(Run { esc_age: Some(5.0), pty_age: Some(0.2), ..Default::default() }), "idle");
        // the busy line went only a second ago
        assert_eq!(w(Run { esc_age: Some(5.0), busy_age: Some(1.0), ..Default::default() }), "working");
        // still for 30 s with no busy line: idle, unless too soon or scrolled up
        let still = |seen: f64, event: f64| Run { event_age: Some(event), seen_age: Some(seen), ..Default::default() };
        assert_eq!(w(still(40.0, 600.0)), "idle");
        assert_eq!(w(still(20.0, 600.0)), "working");
        assert_eq!(w(still(40.0, 10.0)), "working");
        assert_eq!(w(Run { busy_age: Some(10.0), ..still(40.0, 600.0) }), "working");
        assert_eq!(st("working", &busy(), still(40.0, 600.0)), "working");
        assert_eq!(w(Run { scrolled: true, ..still(40.0, 600.0) }), "working");
        // a changed screen starts the wait again
        let (s, _, mut t) = run_update("working", &quiet(), still(40.0, 600.0));
        assert_eq!(s, "idle");
        t.hook_seen_text = Some("something else".into());
        t.hook_seen_at = now_secs() - 40.0;
        assert!(t.hook_still_busy(&quiet(), now_secs(), default_pack(), &mut || false));
    }

    #[test]
    fn tmux_is_asked_once_per_hook_event() {
        let mut t = AiTracker { hook_mtime: 5.0, ..Default::default() };
        let mut calls = 0;
        for _ in 0..5 {
            assert!(t.screen_says("answered", true, &mut || { calls += 1; false }));
        }
        assert_eq!(calls, 1);
        t.hook_mtime = 6.0;
        t.screen_says("answered", true, &mut || { calls += 1; false });
        assert_eq!(calls, 2);
        assert!(!t.screen_says("answered", false, &mut || false));
        let mut t = AiTracker { hook_mtime: 5.0, ..Default::default() };
        assert!(!t.screen_says("asking", true, &mut || true));
    }

    #[test]
    fn interrupt_keys_and_where_they_count() {
        const ESC: u32 = 0xff1b;
        const CTRL: u32 = 4;
        assert!(is_interrupt_key(ESC, ESC, 0));
        assert!(is_interrupt_key(0x63, 0x63, CTRL));
        assert!(is_interrupt_key(0x43, 0x43, CTRL)); // Caps Lock
        // Cyrillic es on the C key: the first layout says c
        assert!(is_interrupt_key(0x6f3, 0x63, CTRL));
        assert!(!is_interrupt_key(0x63, 0x63, 0));
        assert!(!is_interrupt_key(0xff0d, 0xff0d, 0));
        assert!(!is_interrupt_key(0x43, 0x43, CTRL | 1)); // Ctrl+Shift+C is copy
        assert!(!is_interrupt_key(ESC, ESC, 8)); // Alt+Esc
        assert!(is_interrupt_remote_key("esc") && is_interrupt_remote_key("ctrl-c"));
        assert!(!is_interrupt_remote_key("enter"));
        let mut t = AiTracker::default();
        t.note_interrupt(7.0, true); // scrolled up: the key went to tmux
        assert_eq!(t.esc_at, 0.0);
        t.note_interrupt(7.0, false);
        assert_eq!(t.esc_at, 7.0);
        assert!(esc_ends_turn(&["claude".to_string()]));
        assert!(!esc_ends_turn(&["/usr/bin/grok".to_string()]));
    }

    #[test]
    fn idle_quiet_reads_a_racing_screen_once() {
        assert!(idle_quiet("idle", 0.0, 100.0, None));
        assert!(!idle_quiet("working", 0.0, 100.0, None));
        assert!(!idle_quiet("idle", 101.0, 100.0, None)); // output after the hook
        assert!(idle_quiet("idle", 97.0, 100.0, None)); // long before it
        assert!(!idle_quiet("idle", 99.8, 100.0, None)); // racing it: look once
        assert!(idle_quiet("idle", 99.8, 100.0, Some((100.0, 99.8))));
        // Python test_idle_sessionstart_race_reads_quiet_screen_only_once
        let store = ManifestStore::load(None, None);
        let dir = tmp_dir("quiet");
        let path = dir.join("k1");
        fs::write(&path, "idle\n\n0\n\n").unwrap();
        let now = now_secs();
        set_mtime(&path, now - 10.0);
        let argv = vec!["claude".to_string()];
        let mut t = AiTracker::default();
        t.episode.last_pty = now - 10.2;
        let mut reads = 0;
        for _ in 0..2 {
            let s = t.update(&store, &look("claude", &argv, Some("k1")), &dir, || { reads += 1; quiet() }, || false);
            assert_eq!(s, "idle");
        }
        assert_eq!(reads, 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn osc_title_spinner_and_pty_feed_the_screen_rules() {
        let store = ManifestStore::load(None, None);
        let dir = tmp_dir("osc");
        let argv = vec!["codex".to_string()];
        let mut t = AiTracker::default();
        t.osc_title = "⠋ codex".into();
        let s = t.update(&store, &look("codex", &argv, None), &dir, || "some reply text".into(), || false);
        assert_eq!(s, "working");
        // the spinner is gone but output came just now: the episode holds
        t.osc_title.clear();
        t.note_output(now_secs());
        let s = t.update(&store, &look("codex", &argv, None), &dir, || "some reply text".into(), || false);
        assert_eq!(s, "working");
        let _ = fs::remove_dir_all(&dir);
    }

    /// After an account switch, `claude --resume` of a conversation another
    /// login started asks which login goes on, before any turn (seen on a
    /// real tab). SessionStart has written idle by then: the screen must
    /// still say the tab waits for the user. tabit does not pick for them.
    #[test]
    fn the_other_account_question_after_a_switch_is_blocked() {
        let store = ManifestStore::load(None, None);
        let dir = tmp_dir("acct");
        let rule = "─".repeat(155);
        let screen = format!(
            "● NO_NEW 13:21\n\n✻ Worked for 3s · done 1:21 PM\n\n{rule}\n  This session belongs to another account\n\n  Started as    another account\n  Logged in as  me@example.com (Org)\n\n  ❯ Exit Claude Code\n    Change login\n    Copy to me@example.com (Org) and continue\n\n\n  enter to confirm · esc to exit\n{rule}\n"
        );
        assert!(dialog_open(&screen));
        let argv = vec!["claude".to_string()];
        // no hook file yet: the screen alone
        let s = AiTracker::default().update(&store, &look("claude", &argv, Some("none")), &dir, || screen.clone(), || false);
        assert_eq!(s, "blocked");
        // SessionStart wrote idle; the question was drawn just before or after it
        let path = dir.join("k1");
        fs::write(&path, "idle\n\n0\n\n").unwrap();
        let now = now_secs();
        set_mtime(&path, now - 5.0);
        for pty in [now - 5.3, now - 4.0] {
            let mut t = AiTracker::default();
            t.episode.last_pty = pty;
            for _ in 0..3 {
                assert_eq!(t.update(&store, &look("claude", &argv, Some("k1")), &dir, || screen.clone(), || false), "blocked");
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn agy_menus_are_its_manifests_alone() {
        // agy shows "esc to cancel" while it works: not a question for agy
        let store = ManifestStore::load(None, None);
        let dir = tmp_dir("agy");
        let screen = "Edit file?\n❯ 1. Yes\n  2. No\nenter to confirm · esc to cancel\n";
        let argv = vec!["agy".to_string()];
        let s = AiTracker::default().update(&store, &look("agy", &argv, None), &dir, || screen.into(), || false);
        assert_ne!(s, "blocked");
        let argv = vec!["claude".to_string()];
        let s = AiTracker::default().update(&store, &look("claude", &argv, None), &dir, || screen.into(), || false);
        assert_eq!(s, "blocked");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bg_alive_count_cached_short_circuits_dead_bg_until_mtime_changes() {
        let root = std::env::temp_dir().join(format!("tabit-bgcache-{}-{}", std::process::id(), crate::session::generate_tab_id()));
        let env = BgEnv { proc_root: root.join("proc"), claude_tmp: root.join("claude") };
        let tasks = env.claude_tmp.join("-p").join("s1").join("tasks");
        fs::create_dir_all(&env.proc_root).unwrap();
        fs::create_dir_all(&tasks).unwrap();
        fs::write(tasks.join("b1.output"), "").unwrap();

        let key = "ai-cache-test";
        let bg_path = root.join(format!("{key}.bg"));
        fs::write(&bg_path, r#"{"session_id":"s1","background_tasks":[{"id":"b1","type":"shell","status":"running"}]}"#).unwrap();

        // First call warms the async BgScan worker (returns 1 initially).
        let _ = bg_alive_count_cached(&root, key, &env);
        for _ in 0..40 {
            if cached_bg_scan(&env).is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        // Wait until initial async scan finishes and sees 0 writers for b1.output, caching dead mtime.
        assert_eq!(bg_alive_count_cached(&root, key, &env), 0);
        // Corrupt .bg while preserving mtime -> dead cache still returns 0 without reading file.
        let prev_mt = fs::metadata(&bg_path).unwrap().modified().unwrap();
        fs::write(&bg_path, "corrupt").unwrap();
        let f = fs::OpenOptions::new().write(true).open(&bg_path).unwrap();
        f.set_modified(prev_mt).unwrap();
        assert_eq!(bg_alive_count_cached(&root, key, &env), 0);
        // Bump mtime past dead cache and restore JSON with non-shell agent task -> cache invalidates and returns 1.
        fs::write(&bg_path, r#"{"session_id":"s1","background_tasks":[{"id":"a1","type":"agent","status":"running"}]}"#).unwrap();
        let f2 = fs::OpenOptions::new().write(true).open(&bg_path).unwrap();
        f2.set_modified(prev_mt + Duration::from_secs(2)).unwrap();
        assert_eq!(bg_alive_count_cached(&root, key, &env), 1);

        // Fresh .bg written AFTER an already-warm scan must NOT be poisoned into bg_dead_cache.
        let fresh_key = "ai-fresh-bg-test";
        let fresh_bg = root.join(format!("{fresh_key}.bg"));
        fs::write(&fresh_bg, r#"{"session_id":"s1","background_tasks":[{"id":"b1","type":"shell","status":"running"}]}"#).unwrap();
        let newer_mt = SystemTime::now() + Duration::from_secs(10);
        fs::OpenOptions::new().write(true).open(&fresh_bg).unwrap().set_modified(newer_mt).unwrap();
        assert_eq!(bg_alive_count_cached(&root, fresh_key, &env), 1);
        assert!(
            !bg_dead_cache()
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains_key(&(root.clone(), fresh_key.to_string()))
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn claude_work_list_while_working_and_an_unseen_reply_beside_it() {
        let store = ManifestStore::load(None, None);
        let dir = tmp_dir("unseen");
        let argv = vec!["claude".to_string()];
        let rule = "─".repeat(40);
        let screen = format!(
            "✻ Cogitating… (6m 50s · esc to interrupt)\n{rule}\n❯ \n{rule}\n  ● main\n  ◯ general-purpose  Probing Xvfb and screenshot too… 6m 42s · ↓ 144.5k tokens\n  ◯ general-purpose  Editing note.rs struct and help… 6m 27s · ↓ 128.8k tokens"
        );
        let mut t = AiTracker::default();
        let mut go = |t: &mut AiTracker, state: &str, selected: bool| {
            fs::write(dir.join("k1"), format!("{state}\n\n0\n\n")).unwrap();
            let mut l = look("claude", &argv, Some("k1"));
            l.selected = selected;
            t.update(&store, &l, &dir, || screen.clone(), || false)
        };
        // working: the list under "● main" is the work, nothing unseen
        assert_eq!(go(&mut t, "working", false), "working");
        assert_eq!(t.screen_bg, [
            "general-purpose: Probing Xvfb and screenshot too… · 6m 42s",
            "general-purpose: Editing note.rs struct and help… · 6m 27s",
        ]);
        assert!(!t.unseen);
        // the turn ends with work running (no .bg file counts as running)
        assert_eq!(go(&mut t, "background", false), "background");
        assert!(t.unseen && t.screen_bg.is_empty());
        assert_eq!(go(&mut t, "background", false), "background");
        assert!(t.unseen);
        // looked at: seen, and it stays seen while the work runs
        assert_eq!(go(&mut t, "background", true), "background");
        assert!(!t.unseen);
        assert_eq!(go(&mut t, "background", false), "background");
        assert!(!t.unseen);
        // a new turn, then it ends while the tab is watched: seen at once
        assert_eq!(go(&mut t, "working", false), "working");
        assert_eq!(go(&mut t, "background", true), "background");
        assert!(!t.unseen);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn update_detects_and_clears_agy_background_tasks() {
        let store = ManifestStore::load(None, None);
        let mut tracker = AiTracker::default();
        let dir = tmp_dir("agybg");
        let argv = vec!["agy".to_string()];
        let agy_bg_lines = vec![
            ">".to_string(),
            "● [14:32:18] cd /home/chris/tabit-rust running".to_string(),
            "● [14:32:13] claude -p running".to_string(),
            "● [12:31:13] gh release view running".to_string(),
            "? for shortcuts   auto · Orchestrator · 3 task(s) · /tasks".to_string(),
        ];
        let st = tracker.update(&store, &look("agy", &argv, None), &dir, || agy_bg_lines.join("\n"), || false);
        assert_eq!(st, "background");
        assert_eq!(tracker.screen_bg.len(), 3);

        let idle_lines = vec![
            ">".to_string(),
            "? for shortcuts   auto · Orchestrator · Gemini 4 Neon · high".to_string(),
        ];
        let _ = tracker.update(&store, &look("agy", &argv, None), &dir, || idle_lines.join("\n"), || false);
        assert!(tracker.screen_bg.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod phone_key_tests {
    use super::*;

    #[test]
    fn modifier_keys_alone_do_not_count_as_typing() {
        for kv in [0xffe1, 0xffe3, 0xffe9, 0xffeb, 0xfe03] {
            assert!(is_modifier_keyval(kv), "{kv:x}");
        }
        for kv in [0x61, 0xff1b, 0xff0d, 0xff51] {
            assert!(!is_modifier_keyval(kv), "{kv:x}");
        }
    }
}
