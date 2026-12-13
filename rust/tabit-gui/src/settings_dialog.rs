//! Tabbed Settings & Updates dialog: Appearance (live Theme / Font /
//! Line Spacing), AI & Memory, Remote & Chat, and About + Stable/Develop updater.

use crate::session::{load_telegram_secrets, save_telegram_secrets};
use crate::shortcuts::show_shortcuts_dialog;
use libc::c_void;
use serde_json::{json, Map, Value};
use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::time::{Duration, SystemTime};
use tabit_core::config::{config_dir, load_settings, save_settings};
use tabit_core::version::{
    normalize_update_channel, pick_release_asset, select_channel_releases, ReleaseInfo,
    UpdateChannel,
};
use tabit_vte::events::connect_void;
use tabit_vte::gtk::{
    cstr, gtk_box_new, gtk_box_pack_start, gtk_button_new_with_label,
    gtk_check_button_new_with_label, gtk_combo_box_get_active_id, gtk_combo_box_set_active_id,
    gtk_combo_box_text_append, gtk_combo_box_text_new, gtk_dialog_add_button,
    gtk_dialog_get_content_area, gtk_dialog_new, gtk_dialog_run, gtk_entry_get_text,
    gtk_entry_new, gtk_entry_set_text, gtk_label_new, gtk_label_set_text,
    gtk_notebook_append_page, gtk_notebook_new, gtk_spin_button_get_value,
    gtk_spin_button_new_with_range, gtk_spin_button_set_value, gtk_toggle_button_get_active,
    gtk_toggle_button_set_active, gtk_widget_destroy, gtk_widget_show_all,
    gtk_window_set_default_size, gtk_window_set_modal, gtk_window_set_position,
    gtk_window_set_title, gtk_window_set_transient_for, ptr_to_string, GTK_ORIENTATION_VERTICAL,
    GTK_RESPONSE_CANCEL, GTK_RESPONSE_OK, GTK_WIN_POS_CENTER_ON_PARENT,
};

pub fn machine_arch() -> String {
    Command::new("uname")
        .arg("-m")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| std::env::consts::ARCH.to_string())
}

pub fn fetch_github_releases() -> Result<Vec<ReleaseInfo>, String> {
    let out = Command::new("curl")
        .args([
            "-fsSL",
            "-m",
            "15",
            "-H",
            "User-Agent: tabit-updater",
            "-H",
            "Accept: application/vnd.github+json",
            "https://api.github.com/repos/ChrisLi826/tabit/releases?per_page=30",
        ])
        .output()
        .map_err(|e| format!("failed to run curl: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    serde_json::from_slice(&out.stdout).map_err(|e| format!("bad JSON from GitHub: {e}"))
}

pub fn check_latest_for_channel(channel_str: &str) -> Result<Option<(ReleaseInfo, Option<String>)>, String> {
    let releases = fetch_github_releases()?;
    let ch = normalize_update_channel(channel_str);
    let kept = select_channel_releases(&releases, ch);
    let Some(best) = kept.into_iter().next() else {
        return Ok(None);
    };
    let asset = pick_release_asset(&best, &machine_arch());
    Ok(Some((best, asset)))
}

pub fn run_release_upgrade(release: &ReleaseInfo, asset_url: Option<&str>) -> Result<String, String> {
    let url = asset_url
        .filter(|s| !s.is_empty())
        .unwrap_or(release.tarball_url.as_str());
    if url.is_empty() {
        return Err("no download URL found for release".to_string());
    }
    let tmp = std::env::temp_dir().join(format!("tabit-update-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    let tgz = tmp.join("pkg.tar.gz");

    let dl = Command::new("curl")
        .args([
            "-fsSL",
            "-m",
            "120",
            "-A",
            "tabit-updater",
            "-o",
            tgz.to_string_lossy().as_ref(),
            url,
        ])
        .output()
        .map_err(|e| e.to_string())?;
    if !dl.status.success() {
        let _ = fs::remove_dir_all(&tmp);
        return Err(String::from_utf8_lossy(&dl.stderr).trim().to_string());
    }

    let extract_dir = tmp.join("src");
    fs::create_dir_all(&extract_dir).map_err(|e| e.to_string())?;
    let untar = Command::new("tar")
        .args([
            "-xzf",
            tgz.to_string_lossy().as_ref(),
            "--strip-components=1",
            "-C",
            extract_dir.to_string_lossy().as_ref(),
        ])
        .output()
        .map_err(|e| e.to_string())?;
    if !untar.status.success() {
        let _ = fs::remove_dir_all(&tmp);
        return Err(String::from_utf8_lossy(&untar.stderr).trim().to_string());
    }

    let askpass = tabit_core::config::share_dir().join("sudo_askpass");
    let mut cmd = Command::new("sh");
    cmd.arg("./install.sh").current_dir(&extract_dir);
    if askpass.is_file() {
        cmd.env("SUDO_ASKPASS", &askpass);
    }
    let inst = cmd.output().map_err(|e| e.to_string())?;
    let _ = fs::remove_dir_all(&tmp);
    if !inst.status.success() {
        return Err(String::from_utf8_lossy(&inst.stderr).trim().to_string());
    }
    Ok(format!("Installed {}", release.tag_name))
}

/// Show modal Settings dialog and invoke `on_save(updated_settings)` when OK is clicked.
pub fn show_settings_dialog<F>(parent_win: *mut c_void, on_save: F)
where
    F: FnOnce(&Map<String, Value>),
{
    let cfg_path = config_dir().join("settings.json");
    let cur = load_settings(&cfg_path);

    let dlg = unsafe { gtk_dialog_new() };
    unsafe {
        gtk_window_set_title(dlg, cstr("tabit Settings").as_ptr());
        gtk_window_set_transient_for(dlg, parent_win);
        gtk_window_set_modal(dlg, 1);
        gtk_window_set_position(dlg, GTK_WIN_POS_CENTER_ON_PARENT);
        gtk_window_set_default_size(dlg, 480, 420);
        gtk_dialog_add_button(dlg, cstr("Cancel").as_ptr(), GTK_RESPONSE_CANCEL);
        gtk_dialog_add_button(dlg, cstr("Save").as_ptr(), GTK_RESPONSE_OK);
    }

    let area = unsafe { gtk_dialog_get_content_area(dlg) };
    let nb = unsafe { gtk_notebook_new() };
    unsafe { gtk_box_pack_start(area, nb, 1, 1, 6) };

    // Tab 1: Appearance
    let page_app = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, 8) };
    let combo_theme = unsafe { gtk_combo_box_text_new() };
    for s in crate::theme::SCHEMES {
        unsafe { gtk_combo_box_text_append(combo_theme, cstr(s.key).as_ptr(), cstr(s.name).as_ptr()) };
    }
    let cur_theme = cur.get("theme").and_then(|v| v.as_str()).unwrap_or("tokyo-night");
    unsafe { gtk_combo_box_set_active_id(combo_theme, cstr(cur_theme).as_ptr()) };

    let entry_font = unsafe { gtk_entry_new() };
    let cur_font = cur.get("term_font").and_then(|v| v.as_str()).unwrap_or("Monospace");
    unsafe { gtk_entry_set_text(entry_font, cstr(cur_font).as_ptr()) };

    let spin_sz = unsafe { gtk_spin_button_new_with_range(6.0, 32.0, 1.0) };
    unsafe {
        gtk_spin_button_set_value(
            spin_sz,
            cur.get("term_font_size").and_then(|v| v.as_f64()).unwrap_or(12.0),
        );
    }

    let spin_ls = unsafe { gtk_spin_button_new_with_range(1.0, 2.0, 0.05) };
    unsafe {
        gtk_spin_button_set_value(
            spin_ls,
            cur.get("term_line_spacing").and_then(|v| v.as_f64()).unwrap_or(1.20),
        );
    }

    let spin_ui = unsafe { gtk_spin_button_new_with_range(6.0, 24.0, 1.0) };
    unsafe {
        gtk_spin_button_set_value(
            spin_ui,
            cur.get("ui_font_size").and_then(|v| v.as_f64()).unwrap_or(10.0),
        );
    }

    let chk_wrap = unsafe { gtk_check_button_new_with_label(cstr("Wrap lines in notes").as_ptr()) };
    unsafe {
        gtk_toggle_button_set_active(
            chk_wrap,
            i32::from(cur.get("note_wrap").and_then(|v| v.as_bool()).unwrap_or(true)),
        );
    }

    unsafe {
        gtk_box_pack_start(page_app, gtk_label_new(cstr("Color theme:").as_ptr()), 0, 0, 2);
        gtk_box_pack_start(page_app, combo_theme, 0, 0, 2);
        gtk_box_pack_start(page_app, gtk_label_new(cstr("Terminal font family:").as_ptr()), 0, 0, 2);
        gtk_box_pack_start(page_app, entry_font, 0, 0, 2);
        gtk_box_pack_start(page_app, gtk_label_new(cstr("Terminal font size (pt):").as_ptr()), 0, 0, 2);
        gtk_box_pack_start(page_app, spin_sz, 0, 0, 2);
        gtk_box_pack_start(page_app, gtk_label_new(cstr("Terminal line spacing (1.0 - 2.0):").as_ptr()), 0, 0, 2);
        gtk_box_pack_start(page_app, spin_ls, 0, 0, 2);
        gtk_box_pack_start(page_app, gtk_label_new(cstr("Sidebar UI font size (pt):").as_ptr()), 0, 0, 2);
        gtk_box_pack_start(page_app, spin_ui, 0, 0, 2);
        gtk_box_pack_start(page_app, chk_wrap, 0, 0, 2);
        gtk_notebook_append_page(nb, page_app, gtk_label_new(cstr("Appearance").as_ptr()));
    }

    // Tab 2: AI & Remote
    let page_ai = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, 8) };
    let chk_tmux = unsafe { gtk_check_button_new_with_label(cstr("Wrap AI CLIs in tmux sessions").as_ptr()) };
    let chk_psi = unsafe { gtk_check_button_new_with_label(cstr("Sleep idle AI tabs under high memory pressure").as_ptr()) };
    let chk_notify = unsafe { gtk_check_button_new_with_label(cstr("Desktop notifications on AI completion").as_ptr()) };
    let chk_rem = unsafe { gtk_check_button_new_with_label(cstr("Enable Remote & Tabit Chat web server").as_ptr()) };
    let chk_send = unsafe { gtk_check_button_new_with_label(cstr("Allow remote typing & managing tabs").as_ptr()) };
    let chk_files = unsafe { gtk_check_button_new_with_label(cstr("Allow opening files from remote page").as_ptr()) };
    unsafe {
        gtk_toggle_button_set_active(chk_tmux, i32::from(cur.get("ai_use_tmux").and_then(|v| v.as_bool()).unwrap_or(true)));
        gtk_toggle_button_set_active(chk_psi, i32::from(cur.get("ai_sleep_on_pressure").and_then(|v| v.as_bool()).unwrap_or(true)));
        gtk_toggle_button_set_active(chk_notify, i32::from(cur.get("ai_notify").and_then(|v| v.as_bool()).unwrap_or(true)));
        gtk_toggle_button_set_active(chk_rem, i32::from(cur.get("remote_enabled").and_then(|v| v.as_bool()).unwrap_or(false)));
        gtk_toggle_button_set_active(chk_send, i32::from(cur.get("remote_send").and_then(|v| v.as_bool()).unwrap_or(false)));
        gtk_toggle_button_set_active(chk_files, i32::from(cur.get("remote_files").and_then(|v| v.as_bool()).unwrap_or(false)));
        for w in [chk_tmux, chk_psi, chk_notify, chk_rem, chk_send, chk_files] {
            gtk_box_pack_start(page_ai, w, 0, 0, 2);
        }
        let shortcuts_btn = gtk_button_new_with_label(cstr("Keyboard Shortcuts...").as_ptr());
        connect_void(shortcuts_btn, "clicked", move || {
            show_shortcuts_dialog(dlg, |_| {});
        });
        gtk_box_pack_start(page_ai, shortcuts_btn, 0, 0, 4);
        gtk_notebook_append_page(nb, page_ai, gtk_label_new(cstr("AI & Remote").as_ptr()));
    }

    // Tab 3: Telegram
    let page_tg = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, 8) };
    let tg_sec = load_telegram_secrets();
    let chk_tg = unsafe { gtk_check_button_new_with_label(cstr("Enable Telegram bot notifications & remote reply").as_ptr()) };
    let chk_tg_reply = unsafe { gtk_check_button_new_with_label(cstr("Allow replying to tabs from Telegram").as_ptr()) };
    let combo_tg_when = unsafe { gtk_combo_box_text_new() };
    unsafe {
        gtk_combo_box_text_append(combo_tg_when, cstr("away").as_ptr(), cstr("Only when away / remote").as_ptr());
        gtk_combo_box_text_append(combo_tg_when, cstr("always").as_ptr(), cstr("Always").as_ptr());
        gtk_combo_box_set_active_id(
            combo_tg_when,
            cstr(cur.get("telegram_when").and_then(|v| v.as_str()).unwrap_or("away")).as_ptr(),
        );
        gtk_toggle_button_set_active(chk_tg, i32::from(cur.get("telegram_enabled").and_then(|v| v.as_bool()).unwrap_or(false)));
        gtk_toggle_button_set_active(chk_tg_reply, i32::from(cur.get("telegram_reply").and_then(|v| v.as_bool()).unwrap_or(false)));
    }
    let ent_tg_tok = unsafe { gtk_entry_new() };
    let ent_tg_chat = unsafe { gtk_entry_new() };
    unsafe {
        gtk_entry_set_text(ent_tg_tok, cstr(&tg_sec.bot_token).as_ptr());
        gtk_entry_set_text(ent_tg_chat, cstr(&tg_sec.chat_id).as_ptr());
        gtk_box_pack_start(page_tg, chk_tg, 0, 0, 2);
        gtk_box_pack_start(page_tg, chk_tg_reply, 0, 0, 2);
        gtk_box_pack_start(page_tg, gtk_label_new(cstr("When to notify:").as_ptr()), 0, 0, 2);
        gtk_box_pack_start(page_tg, combo_tg_when, 0, 0, 2);
        gtk_box_pack_start(page_tg, gtk_label_new(cstr("Bot token (stored 0o600 in telegram.json):").as_ptr()), 0, 0, 2);
        gtk_box_pack_start(page_tg, ent_tg_tok, 0, 0, 2);
        gtk_box_pack_start(page_tg, gtk_label_new(cstr("Chat ID:").as_ptr()), 0, 0, 2);
        gtk_box_pack_start(page_tg, ent_tg_chat, 0, 0, 2);
        gtk_notebook_append_page(nb, page_tg, gtk_label_new(cstr("Telegram").as_ptr()));
    }

    // Tab 3: About & Updates
    let page_upd = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, 8) };
    let combo_ch = unsafe { gtk_combo_box_text_new() };
    unsafe {
        gtk_combo_box_text_append(combo_ch, cstr("stable").as_ptr(), cstr("Stable Release (Python)").as_ptr());
        gtk_combo_box_text_append(combo_ch, cstr("develop").as_ptr(), cstr("Develop Preview (Native Rust)").as_ptr());
    }
    let ch_val = cur.get("update_channel").and_then(|v| v.as_str()).unwrap_or("develop");
    let ch_id = if normalize_update_channel(ch_val) == UpdateChannel::Develop {
        "develop"
    } else {
        "stable"
    };
    unsafe { gtk_combo_box_set_active_id(combo_ch, cstr(ch_id).as_ptr()) };

    let ver_lbl = unsafe {
        gtk_label_new(cstr(&format!("Current binary: v{} (native Rust ELF)", env!("CARGO_PKG_VERSION"))).as_ptr())
    };
    let status_lbl = unsafe { gtk_label_new(cstr("Click Check Updates to query GitHub releases.").as_ptr()) };
    let check_btn = unsafe { gtk_button_new_with_label(cstr("Check Updates").as_ptr()) };
    let upgrade_btn = unsafe { gtk_button_new_with_label(cstr("Install Selected Channel Release").as_ptr()) };

    let found_rel: Rc<RefCell<Option<(ReleaseInfo, Option<String>)>>> = Rc::new(RefCell::new(None));
    let f1 = Rc::clone(&found_rel);
    connect_void(check_btn, "clicked", move || {
        let sel = unsafe { ptr_to_string(gtk_combo_box_get_active_id(combo_ch)) };
        match check_latest_for_channel(&sel) {
            Ok(Some((rel, asset))) => {
                let msg = format!("Latest on {sel}: {}", rel.tag_name);
                unsafe { gtk_label_set_text(status_lbl, cstr(&msg).as_ptr()) };
                *f1.borrow_mut() = Some((rel, asset));
            }
            Ok(None) => unsafe {
                gtk_label_set_text(status_lbl, cstr("No releases found for channel").as_ptr());
            },
            Err(e) => unsafe {
                gtk_label_set_text(status_lbl, cstr(&format!("Error: {e}")).as_ptr());
            },
        }
    });

    let f2 = Rc::clone(&found_rel);
    connect_void(upgrade_btn, "clicked", move || {
        let item = f2.borrow().clone().or_else(|| {
            let sel = unsafe { ptr_to_string(gtk_combo_box_get_active_id(combo_ch)) };
            check_latest_for_channel(&sel).ok().flatten()
        });
        let Some((rel, asset)) = item else {
            unsafe { gtk_label_set_text(status_lbl, cstr("Could not resolve release").as_ptr()) };
            return;
        };
        match run_release_upgrade(&rel, asset.as_deref()) {
            Ok(msg) => unsafe {
                gtk_label_set_text(status_lbl, cstr(&format!("{msg}. Restart tabit to switch.")).as_ptr());
            },
            Err(e) => unsafe {
                gtk_label_set_text(status_lbl, cstr(&format!("Install failed: {e}")).as_ptr());
            },
        }
    });

    unsafe {
        gtk_box_pack_start(page_upd, ver_lbl, 0, 0, 4);
        gtk_box_pack_start(page_upd, gtk_label_new(cstr("Release channel:").as_ptr()), 0, 0, 2);
        gtk_box_pack_start(page_upd, combo_ch, 0, 0, 2);
        gtk_box_pack_start(page_upd, check_btn, 0, 0, 2);
        gtk_box_pack_start(page_upd, upgrade_btn, 0, 0, 2);
        gtk_box_pack_start(page_upd, status_lbl, 0, 0, 4);
        gtk_notebook_append_page(nb, page_upd, gtk_label_new(cstr("About & Updates").as_ptr()));
    }

    unsafe { gtk_widget_show_all(dlg) };
    let resp = unsafe { gtk_dialog_run(dlg) };
    if resp == GTK_RESPONSE_OK {
        let mut patch = Map::new();
        let t_id = unsafe { ptr_to_string(gtk_combo_box_get_active_id(combo_theme)) };
        if !t_id.is_empty() {
            patch.insert("theme".into(), json!(t_id));
        }
        let font = unsafe { ptr_to_string(gtk_entry_get_text(entry_font)) };
        if !font.trim().is_empty() {
            patch.insert("term_font".into(), json!(font.trim()));
        }
        unsafe {
            patch.insert("term_font_size".into(), json!(gtk_spin_button_get_value(spin_sz) as i64));
            patch.insert("term_line_spacing".into(), json!(gtk_spin_button_get_value(spin_ls)));
            patch.insert("ui_font_size".into(), json!(gtk_spin_button_get_value(spin_ui) as i64));
            patch.insert("note_wrap".into(), json!(gtk_toggle_button_get_active(chk_wrap) != 0));
            patch.insert("ai_use_tmux".into(), json!(gtk_toggle_button_get_active(chk_tmux) != 0));
            patch.insert("ai_sleep_on_pressure".into(), json!(gtk_toggle_button_get_active(chk_psi) != 0));
            patch.insert("ai_notify".into(), json!(gtk_toggle_button_get_active(chk_notify) != 0));
            patch.insert("remote_enabled".into(), json!(gtk_toggle_button_get_active(chk_rem) != 0));
            patch.insert("remote_send".into(), json!(gtk_toggle_button_get_active(chk_send) != 0));
            patch.insert("remote_files".into(), json!(gtk_toggle_button_get_active(chk_files) != 0));
            let ch = ptr_to_string(gtk_combo_box_get_active_id(combo_ch));
            if !ch.is_empty() {
                patch.insert("update_channel".into(), json!(ch));
            }
            patch.insert("telegram_enabled".into(), json!(gtk_toggle_button_get_active(chk_tg) != 0));
            patch.insert("telegram_reply".into(), json!(gtk_toggle_button_get_active(chk_tg_reply) != 0));
            let tg_w = ptr_to_string(gtk_combo_box_get_active_id(combo_tg_when));
            if !tg_w.is_empty() {
                patch.insert("telegram_when".into(), json!(tg_w));
            }
            let tok = ptr_to_string(gtk_entry_get_text(ent_tg_tok));
            let cid = ptr_to_string(gtk_entry_get_text(ent_tg_chat));
            save_telegram_secrets(&tok, &cid);
        }
        let _ = save_settings(&cfg_path, &patch);
        let merged = load_settings(&cfg_path);
        on_save(&merged);
    }
    unsafe { gtk_widget_destroy(dlg) };
}

pub fn ensure_local_key_file(path: &PathBuf) -> String {
    if let Ok(raw) = fs::read_to_string(path) {
        let trimmed = raw.trim();
        if trimmed.len() >= 16 {
            return trimmed.to_string();
        }
    }
    let mut bytes = [0u8; 24];
    let ok = fs::File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut bytes))
        .is_ok();
    if !ok || bytes.iter().all(|&b| b == 0) {
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let pid = std::process::id() as u128;
        let mut x = nanos ^ (pid.wrapping_mul(0x9e37_79b9_7f4a_7c15)) ^ 0x517cc1b727220a95;
        for b in &mut bytes {
            *b = (x & 0xff) as u8;
            x = x.rotate_right(7).wrapping_add(0x41);
        }
    }
    let key: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    if let Some(p) = path.parent() {
        let _ = fs::create_dir_all(p);
    }
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        if let Ok(mut f) = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
        {
            let _ = f.write_all(format!("{key}\n").as_bytes());
        }
    }
    #[cfg(not(unix))]
    {
        let _ = fs::write(path, format!("{key}\n"));
    }
    key
}

/// Remove uploaded files older than `keep_days` and prune empty daily folders.
pub fn uploads_clean(upload_dir: &Path, keep_days: u64) -> (u64, u64) {
    let mut del_files = 0u64;
    let mut del_bytes = 0u64;
    let cutoff = SystemTime::now()
        .checked_sub(Duration::from_secs(keep_days.saturating_mul(86400)))
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let Ok(days) = fs::read_dir(upload_dir) else {
        return (0, 0);
    };
    for day_ent in days.flatten() {
        let day_path = day_ent.path();
        if !day_path.is_dir() {
            continue;
        }
        let mut remaining = 0usize;
        if let Ok(entries) = fs::read_dir(&day_path) {
            for f in entries.flatten() {
                let fp = f.path();
                if let Ok(md) = fp.metadata() {
                    if md.is_file() {
                        let old = md.modified().is_ok_and(|mt| mt < cutoff);
                        if old && fs::remove_file(&fp).is_ok() {
                            del_files += 1;
                            del_bytes += md.len();
                            continue;
                        }
                    }
                }
                remaining += 1;
            }
        }
        if remaining == 0 {
            let _ = fs::remove_dir(&day_path);
        }
    }
    (del_files, del_bytes)
}
