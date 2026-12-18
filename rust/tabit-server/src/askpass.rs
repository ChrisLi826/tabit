//! Passwords a command in an AI tab asks for (ssh, `sudo -A`), answered
//! from Tabit Chat.
//!
//! The tab's `SSH_ASKPASS` / `SUDO_ASKPASS` helper (`sudo_askpass`) adds a
//! request here and waits; the chat page shows a card and sends the answer,
//! which goes back to the helper once and is then gone. Nothing is written
//! to disk, to a chat, or to a log.

use std::collections::HashMap;
use std::io::Read;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

/// A request nobody answered is dropped after this (the helper gives up sooner).
const MAX_AGE: Duration = Duration::from_secs(300);
/// The helper is back within this while it waits (each wait is 20 s): one
/// not seen for longer was stopped, and its card goes.
const GONE_AFTER: Duration = Duration::from_secs(35);
const MAX_CMD: usize = 300;
const MAX_OPEN: usize = 16;
const MAX_PROMPT: usize = 600;

struct Entry {
    tab: String,
    prompt: String,
    /// the command that asks (the helper's parent)
    cmd: String,
    kind: &'static str,
    /// only the helper has it: the answer is collected with it
    token: String,
    created: Instant,
    /// the helper's last wait
    seen: Instant,
    /// None: still open. Some(None): cancelled. Some(Some(v)): answered.
    answer: Option<Option<String>>,
}

/// What the helper gets back from [`Askpass::wait`].
#[derive(Debug, PartialEq)]
pub enum Waited {
    Pending,
    Answered(String),
    Cancelled,
    Gone,
}

#[derive(Default)]
pub struct Askpass {
    open: Mutex<HashMap<String, Entry>>,
    changed: Condvar,
}

/// "secret" (hidden field), "text" (a yes/no question), or "confirm"
/// (`SSH_ASKPASS_PROMPT=confirm`: only yes or no).
pub fn kind_of(kind: &str, prompt: &str) -> &'static str {
    match kind {
        "confirm" => "confirm",
        _ if prompt.contains("(yes/no") => "text",
        _ => "secret",
    }
}

fn new_id() -> String {
    let mut b = [0u8; 16];
    let ok = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).is_ok();
    if !ok {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        b = n.to_le_bytes();
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

impl Askpass {
    pub fn new() -> Self {
        Self::default()
    }

    fn prune(open: &mut HashMap<String, Entry>) {
        open.retain(|_, e| e.created.elapsed() < MAX_AGE && e.seen.elapsed() < GONE_AFTER);
    }

    /// A new open request for `tab`: (id, token), None when too many are open.
    pub fn add(&self, tab: &str, prompt: &str, kind: &str, cmd: &str) -> Option<(String, String)> {
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        Self::prune(&mut open);
        if open.values().filter(|e| e.answer.is_none()).count() >= MAX_OPEN {
            return None;
        }
        let (id, token) = (new_id(), new_id());
        let prompt: String = prompt.chars().take(MAX_PROMPT).collect();
        let now = Instant::now();
        open.insert(
            id.clone(),
            Entry {
                tab: tab.to_string(),
                kind: kind_of(kind, &prompt),
                prompt,
                cmd: cmd.chars().take(MAX_CMD).collect(),
                token: token.clone(),
                created: now,
                seen: now,
                answer: None,
            },
        );
        Some((id, token))
    }

    /// The open requests, for the chat page: never an answer.
    pub fn list(&self) -> Vec<serde_json::Value> {
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        Self::prune(&mut open);
        let mut out: Vec<(&Instant, serde_json::Value)> = open
            .iter()
            .filter(|(_, e)| e.answer.is_none())
            .map(|(id, e)| (&e.created, serde_json::json!({ "id": id, "tab": e.tab, "prompt": e.prompt, "cmd": e.cmd, "kind": e.kind })))
            .collect();
        out.sort_by_key(|(t, _)| **t);
        out.into_iter().map(|(_, v)| v).collect()
    }

    /// Answer (`Some`) or cancel (`None`) an open request; false when it is
    /// not open any more.
    pub fn answer(&self, id: &str, value: Option<String>) -> bool {
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        Self::prune(&mut open);
        let Some(e) = open.get_mut(id).filter(|e| e.answer.is_none()) else {
            return false;
        };
        e.answer = Some(value);
        self.changed.notify_all();
        true
    }

    /// The helper's wait: up to `limit` for an answer. An answer is handed
    /// out once, then forgotten. Without the request's token: Gone.
    pub fn wait(&self, id: &str, token: &str, limit: Duration) -> Waited {
        let until = Instant::now() + limit;
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        match open.get_mut(id) {
            Some(e) if e.token == token && !token.is_empty() => e.seen = Instant::now(),
            _ => return Waited::Gone,
        }
        loop {
            match open.get(id) {
                None => return Waited::Gone,
                Some(e) if e.answer.is_some() => {
                    let e = open.remove(id).expect("just seen");
                    return match e.answer {
                        Some(Some(v)) => Waited::Answered(v),
                        _ => Waited::Cancelled,
                    };
                }
                Some(_) => {}
            }
            let now = Instant::now();
            if now >= until {
                return Waited::Pending;
            }
            open = self.changed.wait_timeout(open, until - now).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_reaches_the_helper_once() {
        let a = Askpass::new();
        let (id, tok) = a.add("tab-1", "chris@host's password: ", "", "ssh host").unwrap();
        let listed = a.list();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0]["tab"], "tab-1");
        assert_eq!(listed[0]["kind"], "secret");
        assert!(listed[0].get("answer").is_none());
        assert_eq!(listed[0]["cmd"], "ssh host");
        assert!(listed[0].get("token").is_none(), "the page never gets the token");
        assert_eq!(a.wait(&id, &tok, Duration::from_millis(10)), Waited::Pending);
        assert!(a.answer(&id, Some("pw".into())));
        assert_eq!(a.wait(&id, "guess", Duration::from_millis(10)), Waited::Gone, "no token, no answer");
        assert!(a.list().is_empty(), "an answered request is not shown");
        assert!(!a.answer(&id, Some("again".into())), "only one answer");
        assert_eq!(a.wait(&id, &tok, Duration::from_millis(10)), Waited::Answered("pw".into()));
        assert_eq!(a.wait(&id, &tok, Duration::from_millis(10)), Waited::Gone);
    }

    #[test]
    fn a_waiting_helper_wakes_on_the_answer() {
        let a = std::sync::Arc::new(Askpass::new());
        let (id, tok) = a.add("t", "Password:", "", "").unwrap();
        let (a2, id2) = (a.clone(), id.clone());
        let h = std::thread::spawn(move || a2.wait(&id2, &tok, Duration::from_secs(5)));
        std::thread::sleep(Duration::from_millis(50));
        a.answer(&id, None);
        assert_eq!(h.join().unwrap(), Waited::Cancelled);
    }

    #[test]
    fn a_helper_that_stopped_waiting_loses_its_card() {
        let a = Askpass::new();
        let (id, _) = a.add("t", "p", "", "").unwrap();
        a.open.lock().unwrap().get_mut(&id).unwrap().seen -= GONE_AFTER;
        assert!(a.list().is_empty());
        assert!(!a.answer(&id, Some("pw".into())), "nobody would collect it");
    }

    #[test]
    fn kinds_follow_the_prompt() {
        assert_eq!(kind_of("", "Are you sure you want to continue connecting (yes/no/[fingerprint])? "), "text");
        assert_eq!(kind_of("confirm", "Allow use of key?"), "confirm");
        assert_eq!(kind_of("", "Enter passphrase for key '/x': "), "secret");
    }

    #[test]
    fn open_requests_are_capped() {
        let a = Askpass::new();
        for _ in 0..MAX_OPEN {
            assert!(a.add("t", "p", "", "").is_some());
        }
        assert!(a.add("t", "p", "", "").is_none());
    }
}
