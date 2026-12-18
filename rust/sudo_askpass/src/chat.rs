//! The question asked through Tabit Chat (`/api/askpass` on tabit's
//! 127.0.0.1 door), with the desktop dialog shown at the same time.

use crate::{dialog_or, Ask};
use serde_json::{json, Value};
use std::env;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// How long a command waits for the answer.
const WAIT: Duration = Duration::from_secs(120);

/// Some(answer) when tabit took the question (None inside: cancelled or
/// timed out); None when this is not an AI tab of a running tabit, so the
/// plain dialog asks.
pub fn ask(prompt: &str) -> Option<Option<String>> {
    let port: u16 = env::var("TABIT_ASKPASS_PORT").ok()?.parse().ok()?;
    let how = env::var("SSH_ASKPASS_PROMPT").unwrap_or_default();
    if how == "none" {
        // ssh only tells something (touch your key): no answer is read
        return Some(Some(String::new()));
    }
    let tab = agent_key()?;
    let home = env::var_os("HOME")?;
    let key = std::fs::read_to_string(std::path::Path::new(&home).join(".config/tabit/remote-local-key")).ok()?;
    let key = key.trim().to_string();
    let door = Door { port, key };
    let kind = if how == "confirm" { "confirm" } else { "" };
    let req = json!({ "key": tab, "prompt": prompt, "kind": kind, "cmd": asker() });
    let (code, out) = door.call("POST", "/api/askpass", Some(req), Duration::from_secs(5))?;
    let id = out.get("id").and_then(|v| v.as_str()).filter(|_| code == 200)?.to_string();
    // only this helper may collect the answer: the id alone is listed to the page
    let token = out.get("token").and_then(|v| v.as_str())?.to_string();
    let ask = ask_kind(prompt);

    let (tx, rx) = mpsc::channel::<Option<String>>();
    let waiter = door.clone();
    let wid = id.clone();
    std::thread::spawn(move || {
        let until = Instant::now() + WAIT;
        while Instant::now() < until {
            match waiter.call("GET", &format!("/api/askpass/{wid}/wait?token={token}"), None, Duration::from_secs(25)) {
                Some((200, v)) => match v.get("state").and_then(|s| s.as_str()) {
                    Some("answered") => {
                        let _ = tx.send(Some(v.get("value").and_then(|s| s.as_str()).unwrap_or("").to_string()));
                        return;
                    }
                    Some("pending") => {}
                    _ => break,
                },
                _ => std::thread::sleep(Duration::from_secs(1)),
            }
        }
        let _ = tx.send(None);
    });
    let (got, from_dialog) = dialog_or(prompt, ask, || rx.try_recv().ok());
    if from_dialog || got.is_none() {
        // answered on the desktop, or given up: the card goes away
        let _ = door.call("POST", &format!("/api/askpass/{id}/answer"), Some(json!({ "cancel": true })), Duration::from_secs(5));
    }
    Some(if ask == Ask::Confirm { got.map(|_| String::new()) } else { got })
}

/// An AI tab of a tabit with Tabit Chat (`askpass_env` in tabit-gui).
pub fn in_ai_tab() -> bool {
    env::var_os("TABIT_ASKPASS_PORT").is_some()
}

/// What the question wants: a yes or no, a typed answer, or a secret.
pub fn ask_kind(prompt: &str) -> Ask {
    if env::var("SSH_ASKPASS_PROMPT").as_deref() == Ok("confirm") {
        Ask::Confirm
    } else if prompt.contains("(yes/no") {
        Ask::Text
    } else {
        Ask::Secret
    }
}

/// The command that asks (this helper's parent: ssh, sudo, ...), shown on
/// the card so a question nobody expected can be told apart.
fn asker() -> String {
    let ppid = unsafe { libc::getppid() };
    let raw = std::fs::read(format!("/proc/{ppid}/cmdline")).unwrap_or_default();
    let words: Vec<String> = raw.split(|b| *b == 0).filter(|w| !w.is_empty()).map(|w| String::from_utf8_lossy(w).into_owned()).collect();
    words.join(" ").chars().take(300).collect()
}

/// The tab, named as tabit's hooks name it: `TABIT_AGENT`, or the tmux
/// session this runs in.
fn agent_key() -> Option<String> {
    if let Some(k) = env::var("TABIT_AGENT").ok().filter(|k| !k.is_empty()) {
        return Some(k);
    }
    let pane = env::var("TMUX_PANE").ok().filter(|p| !p.is_empty())?;
    let out = std::process::Command::new("tmux")
        .args(["display-message", "-p", "-t", &pane, "#S"])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!name.is_empty()).then_some(name)
}

#[derive(Clone)]
struct Door {
    port: u16,
    key: String,
}

impl Door {
    /// One request to tabit's 127.0.0.1 door: (status, JSON body).
    fn call(&self, method: &str, path: &str, body: Option<Value>, timeout: Duration) -> Option<(u16, Value)> {
        let addr = SocketAddr::from(([127, 0, 0, 1], self.port));
        let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(3)).ok()?;
        s.set_read_timeout(Some(timeout)).ok()?;
        s.set_write_timeout(Some(Duration::from_secs(5))).ok()?;
        let body = body.map(|b| b.to_string()).unwrap_or_default();
        let head = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nCookie: tabit_key={}\r\nX-Tabit: 1\r\n\
Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            self.port,
            self.key,
            body.len()
        );
        s.write_all(head.as_bytes()).ok()?;
        s.write_all(body.as_bytes()).ok()?;
        let mut raw = Vec::new();
        s.read_to_end(&mut raw).ok()?;
        let text = String::from_utf8_lossy(&raw);
        let code: u16 = text.split_whitespace().nth(1)?.parse().ok()?;
        let json = text.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("");
        Some((code, serde_json::from_str(json).unwrap_or(Value::Null)))
    }
}
