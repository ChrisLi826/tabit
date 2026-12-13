//! Tailscale Serve discovery & publish helpers via `tailscale` CLI.

use serde_json::Value;
use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone, Default)]
pub struct TailscaleStatus {
    pub backend_state: String,
    pub dns_name: String,
    pub login_name: String,
}

/// Query `tailscale status --json`. Returns `None` if tailscale is absent or fails.
pub fn query_status() -> Option<TailscaleStatus> {
    let out = Command::new("tailscale")
        .args(["status", "--json"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let val: Value = serde_json::from_slice(&out.stdout).ok()?;
    let self_obj = val.get("Self")?;
    let backend_state = val
        .get("BackendState")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let dns_name = self_obj
        .get("DNSName")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim_end_matches('.')
        .to_string();
    let uid = self_obj.get("UserID").and_then(|v| v.as_u64());
    let login_name = uid
        .and_then(|id| val.get("User")?.get(id.to_string())?.get("LoginName")?.as_str())
        .unwrap_or("")
        .to_string();
    Some(TailscaleStatus {
        backend_state,
        dns_name,
        login_name,
    })
}

/// Return current Tailscale URL (`https://<dns_name>`) if running.
pub fn https_url() -> Option<String> {
    let st = query_status()?;
    if st.backend_state == "Running" && !st.dns_name.is_empty() {
        Some(format!("https://{}", st.dns_name))
    } else {
        None
    }
}

/// Publish `unix_sock` over Tailscale Serve HTTPS:443 in the background.
pub fn serve_publish(unix_sock: &Path) -> Result<(), String> {
    let target = format!("unix:{}", unix_sock.display());
    let out = Command::new("tailscale")
        .args(["serve", "--bg", "--https=443", &target])
        .output()
        .map_err(|e| format!("failed to run tailscale serve: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Unpublish Tailscale Serve HTTPS:443 configuration.
pub fn serve_unpublish() -> Result<(), String> {
    let out = Command::new("tailscale")
        .args(["serve", "--https=443", "off"])
        .output()
        .map_err(|e| format!("failed to run tailscale serve off: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}
