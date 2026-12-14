//! AI tab status detection (`tabit-core::agent_status`), hook file reader,
//! Linux PSI memory-pressure sleep guard, and optional libnotify alerts.

use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tabit_core::bg_tasks::{self, BgEnv};
use tabit_core::agent_detect::ManifestStore;
use tabit_core::agent_status::{
    apply_raw_to_episode, detect_raw, display_step, gather_evidence, Display, Episode,
    PatternPack, READY_STABLE_S,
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

/// Live tasks of hook `key` that make it "background" (servers excluded).
pub fn bg_alive_count(dir: &Path, key: &str, env: &BgEnv) -> usize {
    let Some(meta) = bg_tasks::read_bg_meta(dir, key) else {
        // no record (a claude started before that hook): trust the hook word
        return 1;
    };
    let session = meta.get("session_id").and_then(|v| v.as_str()).unwrap_or("");
    bg_tasks::alive_tasks(meta.get("background_tasks"), session, false, env).len()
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

fn tmux_capture(target: &str, ansi: bool) -> Vec<String> {
    let mut cmd = Command::new("tmux");
    cmd.arg("capture-pane");
    if ansi {
        cmd.arg("-e");
    }
    match cmd.args(["-t", target, "-p", "-S", "-40"]).output() {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).lines().map(str::to_string).collect(),
        _ => Vec::new(),
    }
}

fn tmux_key(target: &str, key: &str) {
    let _ = Command::new("tmux").args(["send-keys", "-t", target, key]).output();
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
    let cap = || tmux_capture(&target, false);
    let nap = |ms| std::thread::sleep(Duration::from_millis(ms));
    let me = std::process::id() as i32;

    if !bg_tasks::prompt_empty(&tmux_capture(&target, true)) {
        return false;
    }
    tmux_key(&target, "Down");
    nap(350);
    let mut st = bg_tasks::panel_match(&cap(), &needles);
    if !st.open && st.pill_selected {
        tmux_key(&target, "Enter");
        nap(350);
        st = bg_tasks::panel_match(&cap(), &needles);
    }
    if !st.open {
        if st.pill_selected {
            tmux_key(&target, "Escape");
        }
        return false;
    }
    let done = (|| {
        for _ in 0..12 {
            if st.selected_matches || !st.has_match || !st.in_list {
                break;
            }
            tmux_key(&target, "Down");
            nap(150);
            st = bg_tasks::panel_match(&cap(), &needles);
        }
        if st.selected_matches && st.kill_key.is_empty() {
            tmux_key(&target, "Enter");
            nap(350);
            st = bg_tasks::panel_match(&cap(), &needles);
        }
        if !st.selected_matches || st.kill_key.is_empty() {
            return false;
        }
        tmux_key(&target, &st.kill_key);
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
        tmux_key(&target, "Escape");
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
}

impl AiTracker {
    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &mut self,
        store: &ManifestStore,
        cli_hint: &str,
        session_name: Option<&str>,
        bottom_lines: &[String],
        is_selected: bool,
        exited: bool,
        asleep: bool,
    ) -> String {
        if asleep {
            self.last_status = "asleep".to_string();
            return "asleep".to_string();
        }
        let now = now_secs();
        let prev_raw = self.episode.prev_raw.clone();

        let raw = if exited {
            "exited".to_string()
        } else if let Some(hook) = session_name.and_then(read_hook_status) {
            let key = session_name.unwrap_or("");
            hook_raw_status(&hook, || bg_alive_count(&hooks_dir(), key, &bg_env())).to_string()
        } else {
            let screen = bottom_lines.join("\n");
            let (m_state, m_rule, flags) = store.evaluate(&screen, cli_hint, "", "");
            let pack = default_pack();
            let ev = gather_evidence(&screen, "", m_state, m_rule, flags, pack, true);
            detect_raw(&ev, &self.episode, now, pack, &[cli_hint], &screen, true)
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
}
