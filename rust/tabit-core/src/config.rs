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
        // Record Log, as it was chosen last (Rust only): the time at the start
        // of each line; "log_dir" is its folder, ~/tabit-logs when not there
        "log_times": true,
        "ai_notify": true,
        "ai_sleep_on_pressure": true,
        "ai_notify_urgency": "critical",
        "remote_enabled": false,
        "remote_send": false,
        "remote_files": false,
        // the desktop view (`/api/desk/*`): set only in the Settings dialog
        "remote_desk": false,
        // the knowledge base (`/kb`): "" = the folder and address tabit suggests
        "kb_on": false,
        "kb_dir": "",
        // "Let Claude add notes by itself" and which Claude (kb_curator.rs)
        "kb_ai": false,
        "kb_ai_account": "claude",
        "kb_ai_model": "sonnet",
        // the notes' own daily tidy-up, setup/kb_organize.sh (kb_tidy.rs)
        "kb_tidy": false,
        "kb_tidy_account": "claude",
        "kb_tidy_model": "sonnet",
        "kb_tidy_big": "opus",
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
        // Stable is the Rust (v3+) releases; "python" rolls back to tabit 2
        // (a settings.json that names a channel keeps it)
        "update_channel": "stable",
        // Rust only: look for a new version once a week, at start
        "update_check": true,
        "chat_computers": true,
    }) {
        Value::Object(m) => m,
        _ => unreachable!(),
    }
}

/// Set corrupt JSON file aside to `<realpath>.broken` (if it is not a directory).
fn set_aside_broken(path: &Path) -> io::Result<()> {
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let meta = match fs::symlink_metadata(&target) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if meta.is_dir() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "path is a directory"));
    }
    let broken = PathBuf::from(format!("{}.broken", target.display()));
    fs::rename(&target, broken)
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

/// Python `_load_settings`' `fits`: whether a value read from the file has
/// the type of the default it replaces. A hand edit of the wrong type ("11"
/// for a size) would break every reader, so it reads as the default. Any
/// number fits a number default, but not true (a bool) and not one past
/// a billion.
fn fits_default(default: &Value, v: &Value) -> bool {
    match default {
        Value::Number(_) => v.as_f64().is_some_and(|n| -1e9 < n && n < 1e9),
        Value::Bool(_) => v.is_boolean(),
        Value::String(_) => v.is_string(),
        Value::Array(_) => v.is_array(),
        Value::Object(_) => v.is_object(),
        Value::Null => v.is_null(),
    }
}

/// Load settings JSON merged over defaults, preserving all unknown keys.
/// A known key whose value has the wrong type keeps its default.
pub fn load_settings(path: &Path) -> Map<String, Value> {
    let mut out = default_settings();
    let Ok(raw) = fs::read_to_string(path) else {
        return out;
    };
    match serde_json::from_str::<Value>(&raw) {
        Ok(Value::Object(map)) => {
            for (k, v) in map {
                if out.get(&k).is_none_or(|d| fits_default(d, &v)) {
                    out.insert(k, v);
                }
            }
        }
        _ => {
            let _ = set_aside_broken(path);
        }
    }
    out
}

/// Merge `patch` into existing settings file (preserving unknown fields) and write atomically.
pub fn save_settings(path: &Path, patch: &Map<String, Value>) -> io::Result<()> {
    let mut cur = match fs::read_to_string(path) {
        Ok(raw) => match serde_json::from_str::<Value>(&raw) {
            Ok(Value::Object(m)) => m,
            _ => {
                // keep the unreadable file for the user, as load_settings does;
                // abort if setting it aside fails rather than overwriting it
                set_aside_broken(path)?;
                default_settings()
            }
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => default_settings(),
        // a file there that cannot be read now is not replaced by defaults
        Err(e) => return Err(e),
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
            set_aside_broken(path)?;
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

    #[test]
    fn saving_over_an_unreadable_settings_file_keeps_it_aside() {
        let dir = temp_dir("broken");
        let path = dir.join("settings.json");
        fs::write(&path, "{not json").unwrap();
        let mut p = Map::new();
        p.insert("theme".into(), json!("x"));
        save_settings(&path, &p).unwrap();
        let kept: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains("broken"))
            .collect();
        assert_eq!(kept.len(), 1, "the unreadable file is kept aside");
        assert_eq!(fs::read_to_string(kept[0].path()).unwrap(), "{not json");
        let _ = fs::remove_dir_all(&dir);
    }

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
    fn a_wrong_typed_setting_reads_as_its_default() {
        let dir = temp_dir("types");
        let path = dir.join("settings.json");
        fs::write(
            &path,
            r#"{"term_font_size":"11","ui_font_size":true,"term_line_spacing":2,
               "uploads_keep_days":1e12,"note_wrap":"yes","theme":7,
               "group_names":[],"collapsed_groups":{},"split_pos":null,
               "term_font":"Mono","ai_notify":false,"custom":"kept"}"#,
        )
        .unwrap();
        let s = load_settings(&path);
        let d = default_settings();
        for k in ["term_font_size", "ui_font_size", "uploads_keep_days", "note_wrap", "theme", "group_names", "collapsed_groups", "split_pos"] {
            assert_eq!(s[k], d[k], "{k} keeps its default");
        }
        // an int where a float is the default fits, as in Python
        assert_eq!(s["term_line_spacing"], 2);
        assert_eq!(s["term_font"], "Mono");
        assert_eq!(s["ai_notify"], false);
        assert_eq!(s["custom"], "kept", "a key with no default is not checked");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn telegram_keys_are_not_defaults_but_survive_a_save() {
        assert!(default_settings().keys().all(|k| !k.starts_with("telegram")));
        assert_eq!(default_settings()["update_channel"], "stable");
        let dir = temp_dir("telegram");
        let path = dir.join("settings.json");
        fs::write(&path, r#"{"telegram_enabled":true,"telegram_when":"always"}"#).unwrap();
        let mut patch = Map::new();
        patch.insert("theme".into(), Value::String("nord".into()));
        save_settings(&path, &patch).unwrap();
        let raw: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(raw["telegram_enabled"], true);
        assert_eq!(raw["telegram_when"], "always");
        assert_eq!(raw["theme"], "nord");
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

    #[cfg(unix)]
    #[test]
    fn corrupt_symlink_is_resolved_and_rename_failure_propagates() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = temp_dir("sym-broken");
        let target = dir.join("real-sessions.json");
        let link = dir.join("sessions.json");
        fs::write(&target, "{bad").unwrap();
        symlink(&target, &link).unwrap();
        let rows = load_sessions(&link).unwrap();
        assert!(rows.is_empty());
        assert!(dir.join("real-sessions.json.broken").is_file());
        assert!(!target.exists());

        // If the backup cannot be written (e.g. `.broken` path is an occupied dir),
        // load_sessions & save_settings return Err rather than wiping the user's file.
        let lock_dir = temp_dir("ro-broken");
        let sess2 = lock_dir.join("sessions.json");
        let sett2 = lock_dir.join("settings.json");
        fs::write(&sess2, "{bad").unwrap();
        fs::write(&sett2, "{bad").unwrap();
        fs::set_permissions(&lock_dir, fs::Permissions::from_mode(0o555)).unwrap();
        // Wait: as non-root user 0o555 prevents rename; let's assert Err if not root,
        // otherwise skip this sub-check safely.
        if fs::rename(&sess2, lock_dir.join("x")).is_err() {
            assert!(load_sessions(&sess2).is_err());
            let mut p = Map::new();
            p.insert("theme".into(), json!("x"));
            assert!(save_settings(&sett2, &p).is_err());
            assert_eq!(fs::read_to_string(&sess2).unwrap(), "{bad");
            assert_eq!(fs::read_to_string(&sett2).unwrap(), "{bad");
        }
        fs::set_permissions(&lock_dir, fs::Permissions::from_mode(0o755)).unwrap();
        let _ = fs::remove_dir_all(&lock_dir);
        let _ = fs::remove_dir_all(&dir);
    }
}
