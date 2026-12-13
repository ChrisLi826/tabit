//! Lightweight Telegram Bot API bridge using `curl` (no TLS crate bloat).

use serde_json::{json, Value};
use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone)]
pub struct TelegramClient {
    pub token: String,
    pub chat_id: String,
}

impl TelegramClient {
    pub fn new(token: impl Into<String>, chat_id: impl Into<String>) -> Self {
        Self {
            token: token.into(),
            chat_id: chat_id.into(),
        }
    }

    pub fn configured(&self) -> bool {
        !self.token.trim().is_empty() && !self.chat_id.trim().is_empty()
    }

    pub fn send_message(&self, text: &str, reply_to: Option<i64>) -> Result<Value, String> {
        if !self.configured() {
            return Err("telegram not configured".to_string());
        }
        let url = format!("https://api.telegram.org/bot{}/sendMessage", self.token);
        let mut body = json!({
            "chat_id": self.chat_id,
            "text": text,
        });
        if let Some(mid) = reply_to {
            body["reply_to_message_id"] = json!(mid);
        }
        let payload = serde_json::to_string(&body).map_err(|e| e.to_string())?;
        let out = Command::new("curl")
            .args([
                "-fsS",
                "-m",
                "15",
                "-H",
                "Content-Type: application/json",
                "-d",
                &payload,
                &url,
            ])
            .output()
            .map_err(|e| format!("curl error: {e}"))?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
        }
        serde_json::from_slice(&out.stdout).map_err(|e| format!("bad JSON from telegram: {e}"))
    }

    pub fn get_updates(&self, offset: i64, timeout_secs: u32) -> Result<Vec<Value>, String> {
        if !self.configured() {
            return Err("telegram not configured".to_string());
        }
        let url = format!(
            "https://api.telegram.org/bot{}/getUpdates?offset={offset}&timeout={timeout_secs}",
            self.token
        );
        let max_time = (timeout_secs + 10).to_string();
        let out = Command::new("curl")
            .args(["-fsS", "-m", &max_time, &url])
            .output()
            .map_err(|e| format!("curl error: {e}"))?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
        }
        let parsed: Value =
            serde_json::from_slice(&out.stdout).map_err(|e| format!("bad JSON: {e}"))?;
        Ok(parsed
            .get("result")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default())
    }

    pub fn send_document(&self, path: &Path, caption: Option<&str>) -> Result<Value, String> {
        if !self.configured() {
            return Err("telegram not configured".to_string());
        }
        let url = format!("https://api.telegram.org/bot{}/sendDocument", self.token);
        let mut args = vec![
            "-fsS".to_string(),
            "-m".to_string(),
            "30".to_string(),
            "-F".to_string(),
            format!("chat_id={}", self.chat_id),
            "-F".to_string(),
            format!("document=@{}", path.display()),
        ];
        if let Some(cap) = caption {
            args.push("-F".to_string());
            args.push(format!("caption={cap}"));
        }
        args.push(url);
        let out = Command::new("curl")
            .args(&args)
            .output()
            .map_err(|e| format!("curl error: {e}"))?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
        }
        serde_json::from_slice(&out.stdout).map_err(|e| format!("bad JSON from telegram: {e}"))
    }
}
