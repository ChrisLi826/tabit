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
    agy_bg_tasks_from_screen, apply_raw_to_episode, detect_raw, display_step, gather_evidence,
    Display, Episode, PatternPack, READY_STABLE_S,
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

fn default_pack() -> &'static PatternPack {
    static PACK: OnceLock<PatternPack> = OnceLock::new();
    PACK.get_or_init(PatternPack::builtin)
}

pub fn hooks_dir() -> PathBuf {
    if let Some(rt) = std::env::var_os("XDG_RUNTIME_DIR").filter(|s| !s.is_empty()) {
        return PathBuf::from(rt).join("tabit-agent");
    }
    let uid = unsafe { libc::getuid() };
    std::env::temp_dir().join(format!("tabit-agent-{uid}"))
}

/// Read hook status word (`working`, `blocked`, `asking`, `idle`,
/// `background`) if written for this hook key.
pub fn read_hook_status(key: &str) -> Option<String> {
    read_hook_status_in(&hooks_dir(), key)
}

pub fn read_hook_status_in(dir: &Path, key: &str) -> Option<String> {
    if key.is_empty() || key.contains('/') {
        return None;
    }
    let raw = fs::read_to_string(dir.join(key)).ok()?;
    let word = raw.lines().next()?.trim().to_ascii_lowercase();
    if word.is_empty() {
        None
    } else {
        Some(word)
    }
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

/// The "bg" lines of a tab in background status (Python `_agent_hook_bg`).
pub fn bg_lines(dir: &Path, key: &str, env: &BgEnv) -> Vec<String> {
    let Some(meta) = bg_tasks::read_bg_meta(dir, key) else {
        return Vec::new();
    };
    let session = meta.get("session_id").and_then(|v| v.as_str()).unwrap_or("");
    bg_tasks::task_lines(&bg_tasks::alive_tasks(meta.get("background_tasks"), session, false, env))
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
pub fn tmux_pane_pid(session: &str) -> Option<i32> {
    let out = Command::new("tmux")
        .args(crate::session::tmux_sock(session))
        .args(["display-message", "-p", "-t", &crate::session::tmux_exact(session), "#{pane_pid}"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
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
    pub screen_bg: Vec<String>,
}

impl AiTracker {

    #[allow(clippy::too_many_arguments)]
    pub fn update_lazy(
        &mut self,
        store: &ManifestStore,
        cli_hint: &str,
        session_name: Option<&str>,
        get_bottom_lines: impl FnOnce() -> Vec<String>,
        is_selected: bool,
        exited: bool,
        asleep: bool,
    ) -> String {
        if asleep {
            self.screen_bg.clear();
            self.last_status = "asleep".to_string();
            return "asleep".to_string();
        }
        let now = now_secs();
        let prev_raw = self.episode.prev_raw.clone();

        let raw = if exited {
            self.screen_bg.clear();
            "exited".to_string()
        } else if let Some(hook) = session_name.and_then(read_hook_status) {
            self.screen_bg.clear();
            let key = session_name.unwrap_or("");
            hook_raw_status(&hook, || bg_alive_count_cached(&hooks_dir(), key, &bg_env())).to_string()
        } else {
            let bottom_lines = get_bottom_lines();
            let screen = bottom_lines.join("\n");
            let (m_state, m_rule, flags) = store.evaluate(&screen, cli_hint, "", "");
            let pack = default_pack();
            let ev = gather_evidence(&screen, "", m_state, m_rule, flags, pack, true);
            let mut detected = detect_raw(&ev, &self.episode, now, pack, &[cli_hint], &screen, true);
            if cli_hint == "agy" && detected == "idle" {
                let bg = agy_bg_tasks_from_screen(&screen);
                if !bg.is_empty() {
                    detected = "background".to_string();
                    self.screen_bg = bg;
                } else {
                    self.screen_bg.clear();
                }
            } else {
                self.screen_bg.clear();
            }
            detected
        };

        self.episode = apply_raw_to_episode(&self.episode, &raw, now);
        self.display = display_step(
            &raw,
            &self.display,
            is_selected,
            now,
            READY_STABLE_S,
            exited,
            prev_raw.as_deref(),
        );

        let next = self
            .display
            .ui
            .clone()
            .unwrap_or_else(|| "idle".to_string());
        self.last_status = next.clone();
        // the desktop popup waits out DELAY_S and is sent from toasts.rs
        next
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
        let root = std::env::temp_dir().join(format!("tabit-bgsig-{}-{}", std::process::id(), crate::session::generate_tab_id()));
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

    #[test]
    fn update_lazy_skips_vte_read_when_asleep_exited_or_hooked() {
        let store = ManifestStore::load(None, None);
        let mut tracker = AiTracker::default();
        let mut calls = 0usize;

        assert_eq!(
            tracker.update_lazy(&store, "claude", None, || { calls += 1; vec![] }, false, false, true),
            "asleep"
        );
        assert_eq!(calls, 0);

        assert_eq!(
            tracker.update_lazy(&store, "claude", None, || { calls += 1; vec![] }, false, true, false),
            "exited"
        );
        assert_eq!(calls, 0);

        let dir = hooks_dir();
        let _ = fs::create_dir_all(&dir);
        let key = format!("tabit-lazy-test-{}", crate::session::generate_tab_id());
        fs::write(dir.join(&key), "working\n").unwrap();
        let st = tracker.update_lazy(&store, "claude", Some(&key), || { calls += 1; vec![] }, false, false, false);
        let _ = fs::remove_file(dir.join(&key));
        assert_eq!(st, "working");
        assert_eq!(calls, 0);

        let miss_key = format!("tabit-lazy-miss-{}", crate::session::generate_tab_id());
        let _ = tracker.update_lazy(
            &store,
            "claude",
            Some(&miss_key),
            || {
                calls += 1;
                vec!["❯ ".to_string()]
            },
            false,
            false,
            false,
        );
        assert_eq!(calls, 1);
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
    fn update_lazy_detects_and_clears_agy_background_tasks() {
        let store = ManifestStore::load(None, None);
        let mut tracker = AiTracker::default();
        let agy_bg_lines = vec![
            ">".to_string(),
            "● [14:32:18] cd /home/chris/tabit-rust running".to_string(),
            "● [14:32:13] claude -p running".to_string(),
            "● [12:31:13] gh release view running".to_string(),
            "? for shortcuts   auto · Orchestrator · 3 task(s) · /tasks".to_string(),
        ];
        let st = tracker.update_lazy(&store, "agy", None, || agy_bg_lines.clone(), false, false, false);
        assert_eq!(st, "background");
        assert_eq!(tracker.screen_bg.len(), 3);

        let idle_lines = vec![
            ">".to_string(),
            "? for shortcuts   auto · Orchestrator · Gemini 4 Neon · high".to_string(),
        ];
        let _ = tracker.update_lazy(&store, "agy", None, || idle_lines.clone(), false, false, false);
        assert!(tracker.screen_bg.is_empty());
    }
}
