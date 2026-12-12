//! Settings and session persistence matching Python tabit's on-disk JSON schemas.

use serde_json::{json, Map, Value};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Return user config directory (`~/.config/tabit`).
pub fn config_dir() -> PathBuf {
    let home = std::env::var_os("HOME").unwrap_or_default();
    PathBuf::from(home).join(".config").join("tabit")
}

/// Return user data directory (`~/.local/share/tabit`).
pub fn share_dir() -> PathBuf {
    let home = std::env::var_os("HOME").unwrap_or_default();
    PathBuf::from(home).join(".local").join("share").join("tabit")
}

/// Default settings matching `DEFAULT_SETTINGS` in `tabit.py`.
pub fn default_settings() -> Map<String, Value> {
    match json!({
        "theme": "tokyo-night",
        "note_wrap": true,
        "shell_inherit_cwd": false,
        "ai_notify": true,
        "ai_sleep_on_pressure": true,
        "ai_notify_urgency": "critical",
        "telegram_enabled": false,
        "telegram_when": "away",
        "telegram_reply": false,
        "telegram_quote": false,
        "telegram_ask_file": true,
        "remote_enabled": false,
        "remote_send": false,
        "remote_files": false,
        "uploads_auto_clean": false,
        "uploads_keep_days": 30,
        "ai_fresh_on_restore": false,
        "ai_use_tmux": true,
        "ai_claude_bypass": false,
        "group_names": {},
        "collapsed_groups": [],
        "agent_manifest_check": true,
        "split_enabled": false,
        "split_pos": 0,
        "split_right_label": "",
        "split_right_sub": "",
        "split_right_icon": "",
        "sidebar_position": "left",
        "ui_font_size": 10,
        "term_font": "Monospace",
        "term_font_size": 12,
        "term_line_spacing": 1.20,
        "update_channel": "stable",
    }) {
        Value::Object(m) => m,
        _ => unreachable!(),
    }
}

/// Set corrupt JSON file aside to `<path>.broken` (if it is not a directory).
fn set_aside_broken(path: &Path) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if meta.is_dir() {
        return;
    }
    let broken = PathBuf::from(format!("{}.broken", path.display()));
    let _ = fs::rename(path, broken);
}

/// Atomically write JSON via `<realpath>.new.<pid>` + `sync_all` + `rename`.
///
/// Preserves symlinks (follows target realpath if it already exists).
pub fn write_json_atomic(path: &Path, val: &Value, mode: Option<u32>) -> io::Result<()> {
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = PathBuf::from(format!(
        "{}.new.{}.{}",
        target.display(),
        std::process::id(),
        nonce
    ));

    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(mode.unwrap_or(0o666));
    }

    let mut file = opts.open(&tmp)?;
    #[cfg(unix)]
    if let Some(m) = mode {
        use std::os::unix::fs::PermissionsExt;
        let _ = file.set_permissions(fs::Permissions::from_mode(m));
    }

    let serialized = serde_json::to_vec_pretty(val)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    if let Err(e) = file.write_all(&serialized).and_then(|_| file.sync_all()) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    drop(file);
    if let Err(e) = fs::rename(&tmp, &target) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// Load settings JSON merged over defaults, preserving all unknown keys.
pub fn load_settings(path: &Path) -> Map<String, Value> {
    let mut out = default_settings();
    let Ok(raw) = fs::read_to_string(path) else {
        return out;
    };
    match serde_json::from_str::<Value>(&raw) {
        Ok(Value::Object(map)) => {
            for (k, v) in map {
                out.insert(k, v);
            }
        }
        _ => {
            set_aside_broken(path);
        }
    }
    out
}

/// Merge `patch` into existing settings file (preserving unknown fields) and write atomically.
pub fn save_settings(path: &Path, patch: &Map<String, Value>) -> io::Result<()> {
    let mut cur = match fs::read_to_string(path) {
        Ok(raw) => match serde_json::from_str::<Value>(&raw) {
            Ok(Value::Object(m)) => m,
            _ => default_settings(),
        },
        Err(_) => default_settings(),
    };
    for (k, v) in patch {
        cur.insert(k.clone(), v.clone());
    }
    write_json_atomic(path, &Value::Object(cur), Some(0o600))
}

/// Load sessions JSON array (moves corrupt non-directory JSON to `.broken`).
pub fn load_sessions(path: &Path) -> io::Result<Vec<Value>> {
    let raw = match fs::read_to_string(path) {
        Ok(r) => r,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    match serde_json::from_str::<Value>(&raw) {
        Ok(Value::Array(arr)) => Ok(arr),
        _ => {
            set_aside_broken(path);
            Ok(Vec::new())
        }
    }
}

/// Save sessions JSON array atomically with `0o600` permissions.
pub fn save_sessions(path: &Path, sessions: &[Value]) -> io::Result<()> {
    write_json_atomic(path, &Value::Array(sessions.to_vec()), Some(0o600))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "tabit-core-cfg-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn settings_preserve_unknown_keys() {
        let dir = temp_dir("unknown");
        let path = dir.join("settings.json");
        fs::write(&path, r#"{"update_channel":"develop","custom_ext":{"k":42}}"#).unwrap();

        let loaded = load_settings(&path);
        assert_eq!(loaded["update_channel"], "develop");
        assert_eq!(loaded["theme"], "tokyo-night");
        assert_eq!(loaded["custom_ext"]["k"], 42);

        let mut patch = Map::new();
        patch.insert("theme".into(), Value::String("nord".into()));
        save_settings(&path, &patch).unwrap();

        let reloaded = load_settings(&path);
        assert_eq!(reloaded["theme"], "nord");
        assert_eq!(reloaded["update_channel"], "develop");
        assert_eq!(reloaded["custom_ext"]["k"], 42);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_json_is_moved_to_broken() {
        let dir = temp_dir("broken");
        let sp = dir.join("settings.json");
        fs::write(&sp, "{not json").unwrap();
        let s = load_settings(&sp);
        assert_eq!(s["theme"], "tokyo-night");
        assert!(dir.join("settings.json.broken").is_file());

        let sess = dir.join("sessions.json");
        fs::write(&sess, "{bad").unwrap();
        let rows = load_sessions(&sess).unwrap();
        assert!(rows.is_empty());
        assert!(dir.join("sessions.json.broken").is_file());
        let _ = fs::remove_dir_all(&dir);
    }
}
