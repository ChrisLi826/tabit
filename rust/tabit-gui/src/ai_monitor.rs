//! AI tab status detection (`tabit-core::agent_status`), hook file reader,
//! Linux PSI memory-pressure sleep guard, and optional libnotify alerts.

use std::fs;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tabit_core::agent_detect::ManifestStore;
use tabit_core::agent_status::{
    apply_raw_to_episode, detect_raw, display_step, gather_evidence, Display, Episode,
    PatternPack, READY_STABLE_S,
};
use tabit_vte::optional::send_desktop_notification;

pub const AI_SLEEP_URGENT_WAIT_SEC: u64 = 10;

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

/// Read hook status word (`working`, `waiting`, `asking`, `idle`) if written for a tmux session.
pub fn read_hook_status(session: &str) -> Option<String> {
    let p = hooks_dir().join(session);
    let raw = fs::read_to_string(p).ok()?;
    let word = raw.lines().next()?.trim().to_ascii_lowercase();
    if word.is_empty() {
        None
    } else {
        Some(word)
    }
}

/// Read `/proc/pressure/memory` `some avg10=<val>`.
pub fn read_psi_mem_some_avg10() -> Option<f64> {
    let raw = fs::read_to_string("/proc/pressure/memory").ok()?;
    for line in raw.lines() {
        if !line.starts_with("some ") {
            continue;
        }
        for tok in line.split_whitespace() {
            if let Some(v) = tok.strip_prefix("avg10=") {
                return v.parse::<f64>().ok();
            }
        }
    }
    None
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
        notify_enabled: bool,
        title: &str,
        critical_urgency: bool,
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
            match hook.as_str() {
                "working" => "working".to_string(),
                "asking" | "blocked" => "blocked".to_string(),
                _ => "idle".to_string(),
            }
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

        let prev = self.last_status.clone();
        let next = self
            .display
            .ui
            .clone()
            .unwrap_or_else(|| "idle".to_string());
        self.last_status = next.clone();

        if notify_enabled
            && !is_selected
            && prev == "working"
            && (next == "ready" || next == "blocked")
        {
            let body = if next == "blocked" {
                "Waiting for approval / answer"
            } else {
                "Finished turn"
            };
            send_desktop_notification(&format!("tabit · {title}"), body, critical_urgency);
        }
        next
    }
}

pub struct PressureGuard {
    pub last_sleep_at: Option<Instant>,
}

impl PressureGuard {
    pub fn new() -> Self {
        Self {
            last_sleep_at: None,
        }
    }

    pub fn should_sleep_idle_ai(&mut self, enabled: bool) -> bool {
        if !enabled {
            return false;
        }
        if let Some(t) = self.last_sleep_at {
            if t.elapsed() < Duration::from_secs(AI_SLEEP_URGENT_WAIT_SEC) {
                return false;
            }
        }
        if let Some(avg10) = read_psi_mem_some_avg10() {
            if avg10 >= 25.0 {
                self.last_sleep_at = Some(Instant::now());
                return true;
            }
        }
        false
    }
}
