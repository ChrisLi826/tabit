//! Tabbed Settings & Updates dialog: Appearance (live Theme / Font /
//! Line Spacing), AI & Memory, Remote & Chat, and About + Stable/Develop/Python updater.

use libc::c_void;
use serde_json::{json, Map, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};
use tabit_core::lang::{tr, trf};
use tabit_core::config::{config_dir, load_settings, save_settings};
use tabit_core::version::{
    asset_name_of_url, checksum_name_for, normalize_update_channel, parse_release_version, pick_mac_asset, pick_release_asset,
    select_channel_releases, sha256_for, trusted_asset, ReleaseInfo, UpdateChannel,
    TRUSTED_RELEASE_PREFIX, TRUSTED_TARBALL_PREFIX,
};
use tabit_vte::events::{connect_void, idle_add, timeout_add};
use tabit_vte::gtk::{
    add_class, cstr, gtk_box_new, gtk_box_pack_start, gtk_button_new_with_label, gtk_combo_box_get_active_id,
    gtk_combo_box_set_active_id, gtk_combo_box_text_append, gtk_combo_box_text_new, gtk_dialog_add_button,
    gtk_dialog_get_content_area, gtk_dialog_new, gtk_dialog_response, gtk_dialog_run, gtk_entry_get_text, gtk_entry_new,
    gtk_entry_set_text, gtk_label_new, gtk_label_set_text, gtk_notebook_append_page, gtk_notebook_new,
    gtk_toggle_button_get_active, gtk_widget_destroy, gtk_widget_set_sensitive, gtk_widget_set_tooltip_text,
    gtk_widget_show_all, gtk_window_set_modal, gtk_window_set_position, gtk_window_set_title,
    gtk_window_set_transient_for, ptr_to_string, GTK_ORIENTATION_HORIZONTAL, GTK_ORIENTATION_VERTICAL,
    GTK_RESPONSE_ACCEPT, GTK_RESPONSE_CANCEL, GTK_RESPONSE_OK,
    GTK_RESPONSE_REJECT, GTK_WIN_POS_CENTER_ON_PARENT,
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
            // 100: the Python channel's v2 releases sit behind many v3 ones
            "https://api.github.com/repos/ChrisLi826/tabit/releases?per_page=100",
        ])
        .output()
        .map_err(|e| format!("failed to run curl: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    serde_json::from_slice(&out.stdout).map_err(|e| format!("bad JSON from GitHub: {e}"))
}

pub fn check_latest_for_channel(channel_str: &str) -> Result<Option<(ReleaseInfo, Option<String>)>, String> {
    let mac = cfg!(target_os = "macos");
    let ch = normalize_update_channel(channel_str);
    if mac && ch == UpdateChannel::Python {
        return Err("tabit 2 does not run on a Mac: pick another release channel".into());
    }
    let releases = fetch_github_releases()?;
    let mut kept = select_channel_releases(&releases, ch);
    let pick = if mac { pick_mac_asset } else { pick_release_asset };
    let arch = machine_arch();
    if mac {
        // a release can be out without its Mac pack: then the one before it
        kept.retain(|r| pick(r, &arch).is_some());
    }
    let Some(mut best) = kept.first().cloned() else {
        return Ok(None);
    };
    best.body = combined_notes(&kept, tabit_core::version::APP_VERSION, ch);
    let asset = pick(&best, &arch);
    Ok(Some((best, asset)))
}

/// Python `_fetch_latest_release_info`: the notes of every release newer
/// than `current`, newest first, each under a "📦 Release" banner; with
/// nothing newer, the top release's notes marked Current (or its channel).
/// `kept` is the channel's releases, newest first.
pub fn combined_notes(kept: &[ReleaseInfo], current: &str, ch: UpdateChannel) -> String {
    let Some(top) = kept.first() else {
        return String::new();
    };
    let banner = |rel: &ReleaseInfo, mark: Option<&str>| {
        let label = crate::update_dialog::release_label(rel);
        let label = match mark {
            Some(m) => format!("{label} ({m})"),
            None => label,
        };
        let line = "=".repeat(40);
        format!("{line}\n{}\n{line}", trf(format!("\u{1f4e6} Release {label}")))
    };
    let cur = parse_release_version(current);
    let mut notes: Vec<String> = Vec::new();
    if parse_release_version(&top.tag_name) > cur {
        for rel in kept {
            let v = parse_release_version(&rel.tag_name);
            if v > cur {
                notes.push(format!("{}\n\n{}", banner(rel, None), rel.body.trim()));
            } else if v == cur && notes.is_empty() {
                notes.push(format!("{}\n\n{}", banner(rel, Some(tr("Current"))), rel.body.trim()));
                break;
            }
        }
    } else {
        let mark = if parse_release_version(&top.tag_name) == cur { tr("Current") } else { tr(crate::update_dialog::channel_title(ch)) };
        let body = top.body.trim();
        let head = banner(top, Some(mark));
        notes.push(if body.is_empty() { head } else { format!("{head}\n\n{body}") });
    }
    if notes.is_empty() {
        top.body.clone()
    } else {
        notes.join("\n\n\n")
    }
}

/// A private scratch folder for one update: made by `mkdtemp` (random name,
/// mode 0700, owned by us) and removed with everything in it on drop.
pub struct PrivateTempDir {
    path: PathBuf,
}

impl PrivateTempDir {
    /// Under `$XDG_RUNTIME_DIR` (private to the user), else `~/.cache`,
    /// else the system temp dir.
    pub fn new(prefix: &str) -> Result<Self, String> {
        let base = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
            .or_else(|| {
                let c = PathBuf::from(std::env::var_os("HOME")?).join(".cache");
                fs::create_dir_all(&c).ok()?;
                Some(c)
            })
            .unwrap_or_else(std::env::temp_dir);
        Self::new_in(&base, prefix)
    }

    pub fn new_in(base: &Path, prefix: &str) -> Result<Self, String> {
        use std::os::unix::ffi::OsStrExt;
        let tmpl = base.join(format!("{prefix}-XXXXXX"));
        let mut buf = tmpl.as_os_str().as_bytes().to_vec();
        buf.push(0);
        let res = unsafe { libc::mkdtemp(buf.as_mut_ptr() as *mut libc::c_char) };
        if res.is_null() {
            return Err(format!(
                "cannot make a private folder in {}: {}",
                base.display(),
                std::io::Error::last_os_error()
            ));
        }
        buf.pop();
        let path = PathBuf::from(std::ffi::OsStr::from_bytes(&buf));
        Ok(Self { path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for PrivateTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Lower-case SHA-256 of a file, by coreutils `sha256sum`.
pub fn sha256_file(path: &Path) -> Result<String, String> {
    let out = Command::new("sha256sum")
        .arg("--")
        .arg(path)
        .output()
        .map_err(|e| format!("cannot run sha256sum: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .filter(|h| h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| "sha256sum gave no hash".to_string())
}

/// Refuse to run an install script anyone else could have changed: it must
/// be a regular file (not a symlink) owned by us, and neither it nor any
/// folder from it up to `root` may be writable by group or others.
pub fn check_install_script(script: &Path, root: &Path) -> Result<(), String> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let uid = unsafe { libc::getuid() };
    let meta = fs::symlink_metadata(script).map_err(|e| format!("install.sh: {e}"))?;
    if !meta.file_type().is_file() {
        return Err("install.sh in the release is not a regular file".to_string());
    }
    let mut cur = Some(script);
    while let Some(p) = cur {
        let m = fs::symlink_metadata(p).map_err(|e| format!("{}: {e}", p.display()))?;
        if m.uid() != uid || m.permissions().mode() & 0o022 != 0 {
            return Err(format!(
                "{} is writable by others or not ours: refusing to run install.sh",
                p.display()
            ));
        }
        if p == root {
            return Ok(());
        }
        cur = p.parent();
    }
    Err("install.sh is outside the update folder".to_string())
}

/// Unpack a release tarball into a new private folder `dest`. tar runs
/// under umask 077, so with the user's umask 002 nothing it writes becomes
/// group-writable (which `check_install_script` would rightly refuse).
pub fn extract_tarball(tgz: &Path, dest: &Path) -> Result<(), String> {
    use std::os::unix::fs::DirBuilderExt;
    use std::os::unix::process::CommandExt;
    fs::DirBuilder::new()
        .mode(0o700)
        .create(dest)
        .map_err(|e| format!("{}: {e}", dest.display()))?;
    let mut cmd = Command::new("tar");
    cmd.arg("-xzf")
        .arg(tgz)
        .args(["--strip-components=1", "--no-same-owner", "--no-same-permissions", "-C"])
        .arg(dest);
    unsafe {
        cmd.pre_exec(|| {
            libc::umask(0o077);
            Ok(())
        });
    }
    let out = cmd.output().map_err(|e| format!("failed to run tar: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(())
}

/// Copy the installed binary to `<name>.bak` beside it before an update
/// replaces it. Ok(None) when there is nothing installed yet, and on a Mac:
/// there it is a link into tabit.app, writing through it would break the
/// app's signature, and install-mac.sh puts the old app back by itself.
pub fn backup_binary(bin: &Path) -> std::io::Result<Option<PathBuf>> {
    if !bin.is_file() || (cfg!(target_os = "macos") && bin.is_symlink()) {
        return Ok(None);
    }
    let name = bin
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "tabit".to_string());
    let bak = bin.with_file_name(format!("{name}.bak"));
    fs::copy(bin, &bak)?;
    Ok(Some(bak))
}

fn curl_download(url: &str, dest: &Path, max_bytes: Option<u64>) -> Result<(), String> {
    let mut cmd = Command::new("curl");
    cmd.args(["-fsSL", "--proto", "=https", "-m", "120", "-A", "tabit-updater"]);
    if let Some(n) = max_bytes {
        cmd.args(["--max-filesize", &n.to_string()]);
    }
    let dl = cmd
        .arg("-o")
        .arg(dest)
        .arg("--")
        .arg(url)
        .output()
        .map_err(|e| format!("failed to run curl: {e}"))?;
    if !dl.status.success() {
        return Err(format!("download failed: {}", String::from_utf8_lossy(&dl.stderr).trim()));
    }
    Ok(())
}

/// What an update downloads: a prebuilt (native) asset must be listed in
/// the release's `SHA256SUMS`; the Python channel's source tarball (GitHub
/// makes it on request, so no checksum can be published for it) only has
/// to come from the trusted repository over HTTPS.
#[derive(Debug, PartialEq, Eq)]
pub enum UpdatePlan {
    Native { url: String, name: String, sums_url: String },
    Source { url: String },
}

pub fn plan_release_upgrade(
    release: &ReleaseInfo,
    asset_url: Option<&str>,
    channel: UpdateChannel,
) -> Result<UpdatePlan, String> {
    if channel == UpdateChannel::Python {
        // tabit 2 has no binary assets: its source tarball has the
        // install.sh that installs the Python tabit
        return plan_source_upgrade(release);
    }
    if let Some(url) = asset_url.map(str::trim).filter(|s| !s.is_empty()) {
        if !url.starts_with(TRUSTED_RELEASE_PREFIX) {
            return Err("release asset is not from the tabit repository".to_string());
        }
        let name = asset_name_of_url(url)
            .ok_or_else(|| "release asset has no file name".to_string())?
            .to_string();
        let sums = checksum_name_for(&name);
        let Some(sums_url) = trusted_asset(release, &sums) else {
            return Err(format!("release {} has no {sums} file: refusing to install an unverified binary", release.tag_name));
        };
        return Ok(UpdatePlan::Native { url: url.to_string(), name, sums_url });
    }
    Err(format!(
        "release {} has no verified binary asset for this architecture: refusing unverified source fallback",
        release.tag_name
    ))
}

/// The source tarball of `release`: its `tarball_url`, else the tag's
/// GitHub archive.
fn plan_source_upgrade(release: &ReleaseInfo) -> Result<UpdatePlan, String> {
    let url = release.tarball_url.trim();
    if !url.is_empty() {
        if !url.starts_with(TRUSTED_TARBALL_PREFIX) {
            return Err("release tarball is not from the tabit repository".to_string());
        }
        return Ok(UpdatePlan::Source { url: url.to_string() });
    }
    let tag = release.tag_name.trim();
    if tag.is_empty() || !tag.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')) {
        return Err("no download URL found for release".to_string());
    }
    Ok(UpdatePlan::Source { url: format!("{TRUSTED_RELEASE_PREFIX}archive/refs/tags/{tag}.tar.gz") })
}

/// Set while an update installs, in the dialog or from the remote page.
static INSTALL_RUNNING: AtomicBool = AtomicBool::new(false);
/// Set when an update finishes installing so About shows Restart tabit Now.
static INSTALL_DONE: AtomicBool = AtomicBool::new(false);
/// The dialog install's latest progress or result line, so a Settings
/// dialog opened again during the install can show it.
static INSTALL_STATUS: Mutex<String> = Mutex::new(String::new());

fn set_install_status(msg: &str) {
    *INSTALL_STATUS.lock().unwrap_or_else(PoisonError::into_inner) = msg.to_string();
}

pub fn install_done() -> bool {
    INSTALL_DONE.load(Ordering::Acquire)
}

fn mark_install_done(done: bool) {
    INSTALL_DONE.store(done, Ordering::Release);
}

/// Held while an update installs. Only one can exist in the process, so a
/// second click (or the phone at the same time) never starts a second
/// install. Dropping it, also on an early return or a panic, frees the slot.
pub struct InstallGuard(());

impl InstallGuard {
    pub fn try_start() -> Option<Self> {
        INSTALL_RUNNING
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| {
                mark_install_done(false);
                set_install_status("");
                InstallGuard(())
            })
    }
}

impl Drop for InstallGuard {
    fn drop(&mut self) {
        INSTALL_RUNNING.store(false, Ordering::Release);
    }
}

pub fn install_running() -> bool {
    INSTALL_RUNNING.load(Ordering::Acquire)
}

/// Download, verify and install a release. Slow (network, tar, install.sh):
/// call it on a worker thread, never on the GTK thread. `progress` gets a
/// short line before each step.
pub fn run_release_upgrade(
    release: &ReleaseInfo,
    asset_url: Option<&str>,
    channel: UpdateChannel,
    progress: &dyn Fn(&str),
) -> Result<String, String> {
    let plan = plan_release_upgrade(release, asset_url, channel)?;
    let tmp = PrivateTempDir::new("tabit-update")?;
    let bin = PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/bin/tabit");
    let askpass = tabit_core::config::share_dir().join("sudo_askpass");
    install_release(&release.tag_name, &plan, tmp.path(), &bin, &askpass, &curl_download, progress)
}

/// The update dialog's install: `run_release_upgrade`, with each line kept
/// as the shared status so a Settings dialog opened meanwhile can follow
/// it, and the Restart button armed on success. Worker thread only, while
/// holding an `InstallGuard`.
pub fn install_with_status(
    release: &ReleaseInfo,
    asset_url: Option<&str>,
    channel: UpdateChannel,
    log: &dyn Fn(&str),
) -> Result<String, String> {
    let progress = |m: &str| {
        set_install_status(m);
        log(m);
    };
    let res = run_release_upgrade(release, asset_url, channel, &progress);
    match &res {
        Ok(msg) => {
            mark_install_done(true);
            set_install_status(&format!("{msg}. Restart tabit to switch."));
        }
        Err(e) => set_install_status(&format!("Install failed: {e}")),
    }
    res
}

/// Downloads `url` to a file, with an optional size cap (curl_download in use).
type FetchFn<'a> = dyn Fn(&str, &Path, Option<u64>) -> Result<(), String> + 'a;

/// The update steps after planning, with the download and the paths passed
/// in so tests can run them on local files. `tmp` must be a private folder
/// (see `PrivateTempDir`); `bin` is backed up and put back if install.sh fails.
fn install_release(
    tag: &str,
    plan: &UpdatePlan,
    tmp: &Path,
    bin: &Path,
    askpass: &Path,
    fetch: &FetchFn<'_>,
    progress: &dyn Fn(&str),
) -> Result<String, String> {
    let tgz = tmp.join("pkg.tar.gz");
    match plan {
        UpdatePlan::Native { url, name, sums_url } => {
            progress(&format!("Downloading {name}..."));
            fetch(url, &tgz, None)?;
            let sums_name = checksum_name_for(name);
            progress(&format!("Checking {sums_name}..."));
            let sums_path = tmp.join(&sums_name);
            fetch(sums_url, &sums_path, Some(1 << 20))?;
            let sums = fs::read_to_string(&sums_path).map_err(|e| e.to_string())?;
            let want = sha256_for(&sums, name)
                .ok_or_else(|| format!("{sums_name} does not list {name}: refusing to install"))?;
            let got = sha256_file(&tgz)?;
            if got != want {
                return Err(format!("checksum mismatch for {name}: refusing to install"));
            }
        }
        UpdatePlan::Source { url } => {
            progress(&format!("Downloading {tag} source..."));
            fetch(url, &tgz, None)?;
        }
    }

    progress("Unpacking...");
    let extract_dir = tmp.join("src");
    extract_tarball(&tgz, &extract_dir)?;
    let script = extract_dir.join("install.sh");
    check_install_script(&script, tmp)?;

    let backup = backup_binary(bin).map_err(|e| format!("cannot back up {}: {e}", bin.display()))?;

    progress("Running install.sh...");
    // Python `_update_install`: output and errors in one stream, each line
    // to `progress` as it comes; stdin closed so sudo cannot wait on a
    // dead TTY (the password comes only through SUDO_ASKPASS)
    let (reader, writer) = std::io::pipe().map_err(|e| e.to_string())?;
    let mut cmd = Command::new("sh");
    cmd.arg("./install.sh")
        .current_dir(&extract_dir)
        .env("DEBIAN_FRONTEND", "noninteractive")
        .stdin(std::process::Stdio::null())
        .stdout(writer.try_clone().map_err(|e| e.to_string())?)
        .stderr(writer);
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf));
    let mut helpers = vec![extract_dir.join("sudo_askpass"), askpass.to_path_buf()];
    helpers.extend(exe_dir.map(|d| d.join("sudo_askpass")));
    if let Some(helper) = find_askpass(&helpers) {
        // some sudo builds also need this for -A
        cmd.env("SUDO_ASKPASS", helper).env("SUDO_ASKPASS_REQUIRE", "force");
    }
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    // `cmd` holds copies of the pipe's write end: drop them, or the read
    // below never sees the end of the output
    drop(cmd);
    // read on a thread: a process install.sh leaves behind may keep the
    // pipe open, and the install must still end when install.sh does
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        let mut out = std::io::BufReader::new(reader);
        let mut line = Vec::new();
        while std::io::BufRead::read_until(&mut out, b'\n', &mut line).unwrap_or(0) > 0 {
            let text = String::from_utf8_lossy(&line).trim().to_string();
            if !text.is_empty() && tx.send(text).is_err() {
                return;
            }
            line.clear();
        }
    });
    let mut ended: Option<std::time::Instant> = None;
    loop {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(text) => progress(&text),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if ended.is_none() && child.try_wait().map_err(|e| e.to_string())?.is_some() {
                    ended = Some(std::time::Instant::now());
                }
                // install.sh is done: its last lines get a second, then go on
                if ended.is_some_and(|t| t.elapsed() > Duration::from_secs(1)) {
                    break;
                }
            }
        }
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    if !status.success() {
        // put the old binary back so a failed update never leaves tabit broken
        if let Some(ref b) = backup {
            let _ = fs::copy(b, bin);
        }
        let code = status.code().map_or_else(|| "a signal".to_string(), |c| c.to_string());
        let hint = if cfg!(target_os = "macos") { "" } else { " (password cancelled or apt error?)" };
        return Err(format!("install.sh failed with exit code {code}{hint}"));
    }
    Ok(match backup {
        Some(b) => format!("Installed {tag} (previous binary kept as {})", b.display()),
        None => format!("Installed {tag}"),
    })
}

/// Python `_sudo_askpass_path`: the first executable password helper of
/// `candidates` (the release's own, the installed one, the one beside
/// this program).
fn find_askpass(candidates: &[PathBuf]) -> Option<&Path> {
    use std::os::unix::fs::PermissionsExt;
    candidates
        .iter()
        .find(|p| fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
        .map(PathBuf::as_path)
}

/// The update tab's widgets as plain addresses, so a worker thread can carry
/// them back to the GTK thread inside an `idle_add` callback. Touch them only
/// on the GTK thread and only while `alive` is true: it turns false just
/// before the dialog is destroyed, so a late result is dropped, not drawn.
#[derive(Clone)]
struct UpdateUi {
    alive: Arc<AtomicBool>,
    checking: Arc<AtomicBool>,
    status: usize,
    check_btn: usize,
    notes_btn: usize,
    restart_btn: usize,
    /// a check found a release: Python shows Release Notes (and its
    /// update dialog) only then
    found: Arc<AtomicBool>,
}

impl UpdateUi {
    /// GTK thread only.
    fn set_status(&self, msg: &str) {
        if self.alive.load(Ordering::Acquire) {
            // an install's own lines stay English: the web page reads them too
            unsafe { gtk_label_set_text(self.status as *mut c_void, cstr(&trf(msg)).as_ptr()) };
        }
    }

    /// GTK thread only: Check is off while an install or a check runs.
    fn refresh_buttons(&self) {
        if !self.alive.load(Ordering::Acquire) {
            return;
        }
        let installing = install_running();
        let checking = self.checking.load(Ordering::Acquire);
        let done = install_done();
        unsafe {
            gtk_widget_set_sensitive(self.check_btn as *mut c_void, i32::from(!installing && !checking));
            let found = self.found.load(Ordering::Acquire);
            tabit_vte::gtk::gtk_widget_set_visible(self.notes_btn as *mut c_void, i32::from(found));
            gtk_widget_set_sensitive(self.restart_btn as *mut c_void, i32::from(done && !installing));
            tabit_vte::gtk::gtk_widget_set_visible(self.restart_btn as *mut c_void, i32::from(done && !installing));
        }
    }
}

/// Show modal Settings dialog and invoke `on_save(updated_settings)` when OK is clicked.
pub fn show_settings_dialog<F>(parent_win: *mut c_void, on_save: F)
where
    F: FnOnce(&Map<String, Value>),
{
    let cfg_path = config_dir().join("settings.json");
    let cur = load_settings(&cfg_path);

    use crate::settings_extra::{check, combo, custom_spin, hrow, spin_value};
    use crate::ui_util::ffi as uf;
    let flag = |k: &str, d: bool| cur.get(k).and_then(|v| v.as_bool()).unwrap_or(d);
    let num = |k: &str, d: i64| cur.get(k).and_then(|v| v.as_f64()).map(|f| f.round() as i64).unwrap_or(d);

    let dlg = unsafe { gtk_dialog_new() };
    unsafe {
        gtk_window_set_title(dlg, cstr(tr("Settings")).as_ptr());
        gtk_window_set_transient_for(dlg, parent_win);
        gtk_window_set_modal(dlg, 1);
        gtk_window_set_position(dlg, GTK_WIN_POS_CENTER_ON_PARENT);
        gtk_dialog_add_button(dlg, cstr(tr("Cancel")).as_ptr(), GTK_RESPONSE_CANCEL);
        let ok = gtk_dialog_add_button(dlg, cstr(tr("Save")).as_ptr(), GTK_RESPONSE_OK);
        tabit_vte::gtk::add_class(ok, "suggested-action");
        gtk_dialog_set_default_response(dlg, GTK_RESPONSE_OK);
    }
    // Python: the content box has spacing 8 and margins 4 / 12 / 12 / 12
    let area = unsafe { gtk_dialog_get_content_area(dlg) };
    unsafe {
        uf::gtk_box_set_spacing(area, 8);
        uf::gtk_widget_set_margin_top(area, 4);
        uf::gtk_widget_set_margin_bottom(area, 12);
        uf::gtk_widget_set_margin_start(area, 12);
        uf::gtk_widget_set_margin_end(area, 12);
    }
    let nb = unsafe { gtk_notebook_new() };

    // ---- Appearance: language, theme, fonts, font preview, tab list position
    let lang = combo(
        &[("", tr("Same as this device")), ("en", "English"), ("zh-Hant", "\u{7e41}\u{9ad4}\u{4e2d}\u{6587}")],
        cur.get("ui_lang").and_then(|v| v.as_str()).unwrap_or(""),
        tr("The language of tabit's own texts. What runs in the terminals and what the AIs say stays as it is."),
    );
    let demo = unsafe { gtk_entry_new() };
    unsafe {
        gtk_entry_set_text(demo, cstr(tr("Tabit Font Preview \u{2014} The quick brown fox jumps over 1234567890")).as_ptr());
        gtk_editable_set_editable(demo, 0);
        tabit_vte::gtk::gtk_widget_set_can_focus(demo, 0);
    }
    let fonts_cb = unsafe { gtk_combo_box_text_new_with_entry() };
    let size_e: std::rc::Rc<std::cell::Cell<*mut c_void>> = std::rc::Rc::new(std::cell::Cell::new(std::ptr::null_mut()));
    let update_preview: std::rc::Rc<dyn Fn()> = {
        let size_e = std::rc::Rc::clone(&size_e);
        std::rc::Rc::new(move || {
            let font = combo_entry_text(fonts_cb);
            let font = if font.is_empty() { "Monospace".to_string() } else { font };
            let e = size_e.get();
            let sz = if e.is_null() { 12 } else { spin_value(e, 12, 6, 28) };
            crate::settings_extra::set_widget_font(demo, &font, sz);
        })
    };
    let combo_theme = unsafe { gtk_combo_box_text_new() };
    for s in crate::theme::SCHEMES {
        unsafe { gtk_combo_box_text_append(combo_theme, cstr(s.key).as_ptr(), cstr(s.name).as_ptr()) };
    }
    let orig_theme = cur.get("theme").and_then(|v| v.as_str()).unwrap_or("tokyo-night").to_string();
    unsafe {
        if gtk_combo_box_set_active_id(combo_theme, cstr(&orig_theme).as_ptr()) == 0 {
            gtk_combo_box_set_active_id(combo_theme, cstr("tokyo-night").as_ptr());
        }
    }
    let orig_ui = num("ui_font_size", 10).clamp(6, 24);
    let preview_btn = unsafe { gtk_button_new_with_label(cstr(&format!("\u{1f3a8} {}", tr("Preview Theme"))).as_ptr()) };
    unsafe {
        gtk_widget_set_tooltip_text(
            preview_btn,
            cstr(tr("Temporarily apply theme to terminals, notes, and UI for preview. Click Save to keep changes.")).as_ptr(),
        )
    };
    {
        let size_e = std::rc::Rc::clone(&size_e);
        connect_void(preview_btn, "clicked", move || {
            let key = unsafe { ptr_to_string(gtk_combo_box_get_active_id(combo_theme)) };
            let font = combo_entry_text(fonts_cb);
            let font = if font.is_empty() { "Monospace".to_string() } else { font };
            let e = size_e.get();
            let sz = if e.is_null() { 12 } else { spin_value(e, 12, 6, 28) };
            crate::settings_extra::preview_theme(&key, orig_ui as i32, &font, sz);
        });
    }
    let theme_box = hrow(tr("Color theme template:"), combo_theme, true);
    unsafe { gtk_box_pack_start(theme_box, preview_btn, 0, 0, 0) };
    let (ui_spin, ui_e) = custom_spin(orig_ui, 6, 24, 4, std::rc::Rc::clone(&update_preview));
    let cur_font = cur.get("term_font").and_then(|v| v.as_str()).unwrap_or("Monospace").to_string();
    let fonts = crate::settings_extra::mono_fonts(parent_win);
    unsafe {
        for f in &fonts {
            gtk_combo_box_text_append(fonts_cb, std::ptr::null(), cstr(f).as_ptr());
        }
        match fonts.iter().position(|f| *f == cur_font) {
            Some(i) => gtk_combo_box_set_active(fonts_cb, i as libc::c_int),
            None => gtk_entry_set_text(gtk_bin_get_child(fonts_cb), cstr(&cur_font).as_ptr()),
        }
    }
    {
        let u = std::rc::Rc::clone(&update_preview);
        connect_void(fonts_cb, "changed", move || u());
    }
    let (size_spin, size_entry) = custom_spin(num("term_font_size", 12).clamp(6, 28), 6, 28, 4, std::rc::Rc::clone(&update_preview));
    size_e.set(size_entry);
    let ls = cur.get("term_line_spacing").and_then(|v| v.as_f64()).unwrap_or(1.20).clamp(1.0, 2.0);
    let (ls_spin, ls_e) = custom_spin((ls * 100.0).round() as i64, 100, 200, 4, std::rc::Rc::clone(&update_preview));
    unsafe {
        gtk_widget_set_tooltip_text(
            ls_spin,
            cstr(tr("100% is VTE's compact default; 120% adds 20% more vertical space without changing the font size.")).as_ptr(),
        )
    };
    let demo_frame = unsafe { gtk_frame_new(cstr(tr("Font Preview")).as_ptr()) };
    unsafe {
        let db = gtk_box_new(GTK_ORIENTATION_VERTICAL, 4);
        crate::ui_util::set_margin(db, 8);
        gtk_box_pack_start(db, demo, 1, 1, 0);
        tabit_vte::gtk::gtk_container_add(demo_frame, db);
    }
    // Python's "center" (between its split panes) shows as Left here, and
    // is kept on save unless the user picks another side
    let side_saved = crate::settings_extra::sidebar_position(cur.get("sidebar_position"));
    let side = combo(&[("left", tr("Left")), ("right", tr("Right"))], crate::chrome::layout_for(side_saved), tr("Where the tab list sits."));

    // ---- Sessions
    let chk_wrap = check(tr("Word wrap notes (recommended)"), tr("When off, very long lines may lag. Default is on."), flag("note_wrap", true));
    let inherit = check(
        tr("New terminal / AI tab opens in the current tab's path"),
        tr("+ Terminal (Ctrl+Shift+T) and + AI start in the focused tab's working directory instead of home. Default is off."),
        flag("shell_inherit_cwd", false),
    );
    // ---- AI
    let ai_fresh = check(
        tr("New +AI tabs do not resume when tabit reopens"),
        tr("Default for \u{201c}Resume when tabit reopens\u{201d} in the +AI dialog (ticked here = unticked there). Each tab \
         keeps its own choice; change one from its rename popover. Default is off (they continue)."),
        flag("ai_fresh_on_restore", false),
    );
    let chk_tmux = check(
        tr("+AI run in tmux (default on)"),
        tr("Pre-ticks \u{201c}Run inside tmux\u{201d} in the +AI dialog. You can still uncheck it there for one session. Default is on."),
        flag("ai_use_tmux", true),
    );
    let chk_notify = check(
        tr("Notify me when an agent finishes or needs input"),
        tr("A desktop popup when an AI tab goes from working to done, to needs-input, or to replied with background work \
         still running, with a button that switches to it. Nothing pops for the tab you are looking at. Default is on."),
        flag("ai_notify", true),
    );
    let urgency = combo(
        &[
            ("critical", tr("Stays until you dismiss it")),
            ("normal", tr("Goes away on its own")),
            ("low", tr("Quiet \u{2014} straight to the tray")),
        ],
        crate::settings_extra::urgency_name(cur.get("ai_notify_urgency")),
        &trf("How hard the popup insists, which is what decides how long it stays.\n\u{2022} Stays until you dismiss it: shows \
         through Do Not Disturb too. Default \u{2014} an agent blocked on you should not scroll past\n\u{2022} Goes away on \
         its own: the desktop decides how long (4 seconds on GNOME)\n\u{2022} Quiet: no banner on some desktops, just the tray"),
    );
    let chk_psi = check(
        tr("Memory low: put idle AI tabs to sleep, longest idle first"),
        tr("When memory pressure stays high, tabit stops the agent of the AI tab used longest ago, one at a time, before \
         the system kills something itself. Only a tab that waits for you, is not on screen, and resumes its \
         conversation. The tab stays: open it and it goes on with the same conversation. Default is on."),
        flag("ai_sleep_on_pressure", true),
    );
    let ai_bypass = check(
        tr("New Claude tabs skip every permission question (bypass)"),
        tr("Claude then starts with --dangerously-skip-permissions: it runs commands and changes files without asking. Holds for \
         +AI (unticked there for one tab), for tabs made from the phone, and when Switch AI turns a tab into Claude."),
        flag("ai_claude_bypass", false),
    );
    // Claude and Codex accounts: add, log in, remove (accounts.rs)
    let acct_box = crate::accounts::accounts_box(dlg);

    // ---- Remote
    let chk_rem = check(
        tr("Show tabit in a browser: this computer and my Tailscale devices"),
        tr("A read-only status page (groups, tabs, AI status) for your phone or another computer. Tailscale Serve \
         publishes it to your own tailnet only; nothing goes through any cloud. Starts after Save; Connect a phone\u{2026} starts it at once."),
        flag("remote_enabled", false),
    );
    let chk_send = check(
        tr("Allow typing into tabs from that page (Tabit Chat needs this)"),
        tr("The page can then show any terminal tab's screen and type into it: text, a keyboard mode and keys (Enter, Esc, \
         Tab, arrows, Ctrl+C ...). For a shell or a serial console that is a remote shell from your phone. Off by default."),
        flag("remote_send", false),
    );
    let chk_files = check(
        tr("Allow opening files from that page"),
        tr("Tap a path in an AI screen, or a note tab, to read the file on the phone: Markdown laid out, HTML without \
         scripts, images, text. Only under home and /tmp, at most 8 MB, never key or password folders and files \
         (.ssh, .gnupg, *.key, .env ...)."),
        flag("remote_files", false),
    );
    let chk_desk = check(
        tr("Allow the desktop view (see and control this screen from Tabit Chat)"),
        tr("Tabit Chat can then show this computer's whole screen and send it taps, scrolls, text and keys: for when you \
         must sign in again somewhere while away. It also needs typing into tabs. The page cannot turn this on; but \
         typing into tabs already gives the phone a shell on this computer, so this is no hard wall. X11 sessions \
         only. Off by default."),
        flag("remote_desk", false),
    );
    for w in [chk_send, chk_files, chk_desk] {
        unsafe {
            uf::gtk_widget_set_margin_start(w, 22);
            gtk_widget_set_sensitive(w, i32::from(flag("remote_enabled", false)));
        }
        connect_void(chk_rem, "toggled", move || unsafe {
            gtk_widget_set_sensitive(w, gtk_toggle_button_get_active(chk_rem));
        });
    }
    // the desktop view works only with typing: grey without it (this handler
    // runs after the one above)
    let desk_follows = move || unsafe {
        let on = gtk_toggle_button_get_active(chk_rem) != 0 && gtk_toggle_button_get_active(chk_send) != 0;
        gtk_widget_set_sensitive(chk_desk, i32::from(on));
    };
    desk_follows();
    connect_void(chk_rem, "toggled", desk_follows);
    connect_void(chk_send, "toggled", desk_follows);
    let remote_box = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, 8) };
    // the phone button, Tailscale's status and account rows, its link; the
    // note says how Remote's setup goes, live (remote_panel.rs)
    let remote_note = crate::ui_util::hint_label("");
    let ts_alive = crate::remote_panel::build(remote_box, dlg, chk_rem, chk_send, remote_note);
    let local_link = crate::settings_extra::local_link_row();
    let chk_login = check(
        tr("Start tabit when I log in to this computer"),
        tr("So the phone finds it again after a restart. It starts with your desktop: a computer that waits at its login \
         screen has no tabit yet. Off by default."),
        crate::settings_extra::autostart_on(),
    );
    unsafe {
        uf::gtk_widget_set_margin_start(remote_note, 22);
        uf::gtk_label_set_line_wrap(remote_note, 1);
        uf::gtk_label_set_max_width_chars(remote_note, 52);
    }
    let uploads = crate::settings_extra::Uploads::build(&cur, dlg);

    let combo_ch = unsafe { gtk_combo_box_text_new() };
    unsafe {
        gtk_combo_box_text_append(combo_ch, cstr("stable").as_ptr(), cstr(tr("Stable (official releases)")).as_ptr());
        gtk_combo_box_text_append(combo_ch, cstr("develop").as_ptr(), cstr(tr("Develop (includes pre-releases)")).as_ptr());
        gtk_combo_box_text_append(combo_ch, cstr("python").as_ptr(), cstr(tr("Python (tabit 2, the previous version)")).as_ptr());
    }
    let ch_val = cur.get("update_channel").and_then(|v| v.as_str()).unwrap_or("stable");
    let ch_id = match normalize_update_channel(ch_val) {
        UpdateChannel::Develop => "develop",
        UpdateChannel::Python => "python",
        UpdateChannel::Stable => "stable",
    };
    unsafe { gtk_combo_box_set_active_id(combo_ch, cstr(ch_id).as_ptr()) };

    let ver_lbl = crate::ui_util::label_left("");
    unsafe {
        uf::gtk_label_set_markup(ver_lbl, cstr(&trf(format!("Version: <b>{}</b>", tabit_core::version::version_label(tabit_core::version::APP_VERSION)))).as_ptr());
    }
    let status_lbl = crate::ui_util::label_left("");
    // wrapped: a long release name must not push Settings off the screen
    unsafe {
        uf::gtk_label_set_line_wrap(status_lbl, 1);
        gtk_label_set_width_chars(status_lbl, 36);
        uf::gtk_label_set_max_width_chars(status_lbl, 50);
    }
    const RESP_RESTART: libc::c_int = 100;
    let check_btn = unsafe { gtk_button_new_with_label(cstr(tr("Check for Updates")).as_ptr()) };
    unsafe { gtk_widget_set_tooltip_text(check_btn, cstr(tr("Check GitHub releases for the latest version")).as_ptr()) };
    let notes_btn = unsafe { gtk_button_new_with_label(cstr(&format!("\u{1f4dc} {}", tr("Release Notes"))).as_ptr()) };
    let restart_btn = unsafe { gtk_button_new_with_label(cstr(&format!("\u{1f680} {}", tr("Restart tabit Now"))).as_ptr()) };
    unsafe {
        add_class(restart_btn, "suggested-action");
        gtk_widget_set_tooltip_text(restart_btn, cstr(tr("Restart tabit to switch to the installed release")).as_ptr());
    }
    for b in [notes_btn, restart_btn] {
        unsafe { tabit_vte::gtk::gtk_widget_set_no_show_all(b, 1) };
    }

    // GitHub and the install run on worker threads; results come back
    // through `idle_add`, so the window never freezes during an update.
    let ui = UpdateUi {
        alive: Arc::new(AtomicBool::new(true)),
        checking: Arc::new(AtomicBool::new(false)),
        status: status_lbl as usize,
        check_btn: check_btn as usize,
        notes_btn: notes_btn as usize,
        restart_btn: restart_btn as usize,
        found: Arc::new(AtomicBool::new(false)),
    };
    let dlg_restart = dlg as usize;
    connect_void(restart_btn, "clicked", move || {
        unsafe { gtk_dialog_response(dlg_restart as *mut c_void, RESP_RESTART) };
    });
    // (channel, release, asset): Release Notes shows a check's release only on its channel
    type Found = Option<(String, ReleaseInfo, Option<String>)>;
    let found_rel: Arc<Mutex<Found>> = Arc::new(Mutex::new(None));
    let f1 = Arc::clone(&found_rel);
    let ui1 = ui.clone();
    // Python: the check writes the status line, then opens the update (or
    // switch) dialog, or says "Already Up to Date"; the install runs there
    connect_void(check_btn, "clicked", move || {
        if ui1.checking.swap(true, Ordering::AcqRel) {
            return;
        }
        let sel = unsafe { ptr_to_string(gtk_combo_box_get_active_id(combo_ch)) };
        ui1.set_status(&trf(format!("Checking {sel} releases on GitHub...")));
        ui1.refresh_buttons();
        let (ui, found, ch) = (ui1.clone(), Arc::clone(&f1), sel.clone());
        let notify = move |ev: crate::update_dialog::Event<'_>| match ev {
            crate::update_dialog::Event::Checked { status, found: rel } => {
                if let Some((rel, asset)) = rel {
                    *found.lock().unwrap_or_else(PoisonError::into_inner) = Some((ch.clone(), rel.clone(), asset.clone()));
                    ui.found.store(true, Ordering::Release);
                }
                ui.checking.store(false, Ordering::Release);
                ui.set_status(status);
                ui.refresh_buttons();
            }
            crate::update_dialog::Event::Installed(line) => {
                ui.set_status(line);
                ui.refresh_buttons();
            }
            // the About button's restart, which also keeps the chosen channel
            crate::update_dialog::Event::Restart => unsafe {
                gtk_dialog_response(dlg_restart as *mut c_void, RESP_RESTART)
            },
        };
        let owner = crate::update_dialog::Owner::new(dlg, Arc::clone(&ui1.alive), Arc::new(notify));
        crate::update_dialog::check(owner, sel, true);
    });

    // Python "Release Notes": the checked release, else the latest one
    let f3 = Arc::clone(&found_rel);
    let alive_n = Arc::clone(&ui.alive);
    connect_void(notes_btn, "clicked", move || {
        let sel = unsafe { ptr_to_string(gtk_combo_box_get_active_id(combo_ch)) };
        let cached = f3
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .filter(|(ch, _, _)| *ch == sel)
            .map(|(_, rel, _)| rel);
        if let Some(rel) = cached {
            crate::settings_extra::show_release_notes(dlg, &rel.tag_name, &rel.body);
            return;
        }
        let (alive, dlg_a) = (Arc::clone(&alive_n), dlg as usize);
        std::thread::spawn(move || {
            let res = check_latest_for_channel(&sel);
            idle_add(move || {
                if !alive.load(Ordering::Acquire) {
                    return;
                }
                let dlg = dlg_a as *mut c_void;
                match res {
                    Ok(Some((rel, _))) => crate::settings_extra::show_release_notes(dlg, &rel.tag_name, &rel.body),
                    Ok(None) => crate::ui_util::message(dlg, tr("Release Notes"), tr("No releases found for channel")),
                    Err(e) => crate::ui_util::message(dlg, tr("Release Notes"), &trf(format!("Error: {e}"))),
                }
            });
        });
    });

    // Python `_on_channel_changed`: the channel is saved at once (Cancel
    // keeps it), and the last check's line and notes go
    {
        let (ui, found, cfg) = (ui.clone(), Arc::clone(&found_rel), cfg_path.clone());
        connect_void(combo_ch, "changed", move || {
            let ch = unsafe { ptr_to_string(gtk_combo_box_get_active_id(combo_ch)) };
            let ch = if ch.is_empty() { "stable".to_string() } else { ch };
            let mut patch = Map::new();
            patch.insert("update_channel".into(), json!(ch));
            let _ = save_settings(&cfg, &patch);
            if let Some(app) = crate::chrome::app_rc() {
                if let Ok(mut m) = app.try_borrow_mut() {
                    m.settings.insert("update_channel".into(), json!(ch));
                }
            }
            *found.lock().unwrap_or_else(PoisonError::into_inner) = None;
            ui.found.store(false, Ordering::Release);
            ui.set_status("");
            ui.refresh_buttons();
        });
    }

    let ch_hint = crate::ui_util::hint_label(
        tr("Stable tracks official releases; Develop includes pre-releases; Python goes back to tabit 2. Switching channels can upgrade or downgrade."),
    );
    unsafe { uf::gtk_label_set_line_wrap(ch_hint, 1) };
    let chk_weekly = check(
        tr("Look for a new version once a week"),
        tr("When tabit starts, at most once a week, it asks GitHub for the newest release. It never installs by itself. Default is on."),
        flag("update_check", true),
    );
    let ver_box = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 8) };
    unsafe {
        for w in [ver_lbl, check_btn, notes_btn, status_lbl] {
            gtk_box_pack_start(ver_box, w, 0, 0, 0);
        }
    }
    let ch_box = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 8) };
    unsafe {
        gtk_box_pack_start(ch_box, crate::ui_util::label_left(tr("Release channel:")), 0, 0, 0);
        gtk_box_pack_start(ch_box, combo_ch, 0, 0, 0);
        gtk_box_pack_start(ch_box, restart_btn, 0, 0, 0);
    }

    // Python's pages, each a box with spacing 8 and margin 10 (its
    // Telegram page is gone from the Rust build)
    let (kb_page, kb_w) = crate::kb_setup::panel(&cur);
    let pages: [(&str, Vec<*mut c_void>); 6] = [
        (
            tr("Appearance"),
            vec![
                hrow(tr("Language:"), lang, false),
                theme_box,
                hrow(tr("UI font size (pt):"), ui_spin, false),
                hrow(tr("Terminal font family:"), fonts_cb, true),
                hrow(tr("Terminal font size (pt):"), size_spin, false),
                hrow(tr("Terminal line spacing (%):"), ls_spin, false),
                demo_frame,
                hrow(tr("Tab list position:"), side, true),
            ],
        ),
        (tr("Tabs"), vec![chk_wrap, inherit]),
        (
            "AI",
            vec![ai_fresh, chk_tmux, chk_notify, hrow(tr("Notification urgency:"), urgency, true), chk_psi, ai_bypass, acct_box],
        ),
        (tr("Remote"), {
            let mut v = vec![chk_rem, chk_send, chk_files, chk_desk, remote_box];
            v.extend(local_link);
            v.extend([remote_note, chk_login, uploads.lbl, uploads.row]);
            v
        }),
        (tr("Knowledge"), kb_page),
        (tr("About"), vec![ver_box, ch_box, ch_hint, chk_weekly]),
    ];
    // a small screen: the page scrolls, and Save stays in sight
    let room = (crate::settings_extra::screen_room(parent_win) - 230).max(240);
    for (name, widgets) in pages {
        let page = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, 8) };
        crate::ui_util::set_margin(page, 10);
        for w in widgets {
            unsafe { gtk_box_pack_start(page, w, 0, 0, 0) };
        }
        unsafe {
            gtk_notebook_append_page(nb, crate::ui_util::scrolled(page, room), gtk_label_new(cstr(name).as_ptr()));
        }
    }
    let foot = crate::ui_util::hint_label(
        tr("Changes count after Save. The release channel, accounts, Tailscale buttons, Connect a phone (with the typing tick) and the notes\u{2019} setup work at once. Stored in ~/.config/tabit/settings.json"),
    );
    unsafe {
        uf::gtk_label_set_line_wrap(foot, 1);
        uf::gtk_label_set_max_width_chars(foot, 80);
        gtk_box_pack_start(area, nb, 1, 1, 0);
        gtk_box_pack_start(area, foot, 0, 0, 0);
    }
    update_preview();

    unsafe { gtk_widget_show_all(dlg) };
    if install_running() {
        // opened again while an install still runs: its worker reports to
        // the old dialog, so follow it here until it ends
        ui.set_status(tr("An update is running..."));
        let ui3 = ui.clone();
        timeout_add(500, move || {
            if !ui3.alive.load(Ordering::Acquire) {
                return false;
            }
            let line = INSTALL_STATUS.lock().unwrap_or_else(PoisonError::into_inner).clone();
            let running = install_running();
            if !line.is_empty() {
                ui3.set_status(&line);
            } else if !running {
                ui3.set_status(tr("The update has finished."));
            }
            if !running {
                ui3.refresh_buttons();
            }
            running
        });
    } else if install_done() {
        let line = INSTALL_STATUS.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if !line.is_empty() {
            ui.set_status(&line);
        } else {
            ui.set_status(tr("The update has finished. Restart tabit to switch."));
        }
    }
    ui.refresh_buttons();
    // what the pages say now
    let collect = || {
        let mut patch = Map::new();
        let l_id = unsafe { ptr_to_string(gtk_combo_box_get_active_id(lang)) };
        if !l_id.is_empty() || cur.contains_key("ui_lang") {
            patch.insert("ui_lang".into(), json!(l_id));
        }
        let t_id = unsafe { ptr_to_string(gtk_combo_box_get_active_id(combo_theme)) };
        if !t_id.is_empty() {
            patch.insert("theme".into(), json!(t_id));
        }
        let font = combo_entry_text(fonts_cb);
        patch.insert("term_font".into(), json!(if font.is_empty() { "Monospace" } else { font.as_str() }));
        let on = |w: *mut c_void| unsafe { gtk_toggle_button_get_active(w) != 0 };
        patch.insert("ui_font_size".into(), json!(spin_value(ui_e, orig_ui, 6, 24)));
        patch.insert("term_font_size".into(), json!(spin_value(size_entry, 12, 6, 28)));
        patch.insert("term_line_spacing".into(), json!(spin_value(ls_e, 120, 100, 200) as f64 / 100.0));
        let side_id = unsafe { ptr_to_string(gtk_combo_box_get_active_id(side)) };
        let side_pos = if crate::chrome::layout_for(side_saved) == side_id {
            side_saved
        } else {
            crate::settings_extra::sidebar_position(Some(&json!(side_id)))
        };
        patch.insert("sidebar_position".into(), json!(side_pos));
        patch.insert("note_wrap".into(), json!(on(chk_wrap)));
        patch.insert("shell_inherit_cwd".into(), json!(on(inherit)));
        patch.insert("ai_fresh_on_restore".into(), json!(on(ai_fresh)));
        patch.insert("ai_use_tmux".into(), json!(on(chk_tmux)));
        patch.insert("ai_notify".into(), json!(on(chk_notify)));
        patch.insert("ai_sleep_on_pressure".into(), json!(on(chk_psi)));
        let u = unsafe { ptr_to_string(gtk_combo_box_get_active_id(urgency)) };
        patch.insert("ai_notify_urgency".into(), json!(crate::settings_extra::urgency_name(Some(&json!(u)))));
        patch.insert("ai_claude_bypass".into(), json!(on(ai_bypass)));
        patch.insert("remote_enabled".into(), json!(on(chk_rem)));
        patch.insert("remote_send".into(), json!(on(chk_send)));
        patch.insert("remote_files".into(), json!(on(chk_files)));
        patch.insert("remote_desk".into(), json!(on(chk_desk)));
        patch.insert("kb_on".into(), json!(on(kb_w.show)));
        patch.insert("kb_ai".into(), json!(on(kb_w.ai)));
        let (who, model) = kb_w.writer.picked();
        patch.insert("kb_ai_account".into(), json!(who));
        patch.insert("kb_ai_model".into(), json!(model));
        patch.insert("kb_tidy".into(), json!(on(kb_w.tidy)));
        let (who, model) = kb_w.tidier.picked();
        patch.insert("kb_tidy_account".into(), json!(who));
        patch.insert("kb_tidy_model".into(), json!(model));
        patch.insert("kb_tidy_big".into(), json!(kb_w.tidier.picked_big()));
        patch.insert("update_check".into(), json!(on(chk_weekly)));
        let ch = unsafe { ptr_to_string(gtk_combo_box_get_active_id(combo_ch)) };
        if !ch.is_empty() {
            patch.insert("update_channel".into(), json!(ch));
        }
        uploads.collect(&mut patch);
        patch
    };
    let start_wanted = || unsafe { gtk_toggle_button_get_active(chk_login) != 0 };
    let (resp, save) = loop {
        let resp = unsafe { gtk_dialog_run(dlg) };
        let mut save = resp == GTK_RESPONSE_OK;
        // Cancel says it; Esc, the window's X and Restart do not
        if !save && resp != GTK_RESPONSE_CANCEL {
            let same = !crate::settings_extra::settings_differ(&load_settings(&cfg_path), &collect())
                && start_wanted() == crate::settings_extra::autostart_on();
            if !same {
                match crate::ui_util::question(
                    dlg,
                    tr("Save your changes?"),
                    tr("You changed something here that is not saved yet."),
                    &[(tr("Go back"), GTK_RESPONSE_CANCEL), (tr("Don't save"), GTK_RESPONSE_REJECT), (tr("Save"), GTK_RESPONSE_ACCEPT)],
                    GTK_RESPONSE_ACCEPT,
                ) {
                    GTK_RESPONSE_ACCEPT => save = true,
                    GTK_RESPONSE_REJECT => {}
                    _ => continue,
                }
            }
        }
        if save && !crate::settings_extra::ok_to_clean(dlg, &load_settings(&cfg_path), &collect()) {
            continue;
        }
        break (resp, save);
    };
    if save {
        let _ = save_settings(&cfg_path, &collect());
        if start_wanted() != crate::settings_extra::autostart_on() {
            if let Err(e) = crate::settings_extra::set_autostart(start_wanted()) {
                crate::ui_util::message(dlg, tr("Start at login"), &trf(format!("Could not change it: {e}")));
            }
        }
        let merged = load_settings(&cfg_path);
        on_save(&merged);
        crate::settings_extra::after_save();
        // macOS asks on this screen, so now and not when a phone opens the view
        #[cfg(target_os = "macos")]
        if merged.get("remote_desk").and_then(|v| v.as_bool()).unwrap_or(false) {
            std::thread::spawn(crate::desk_mac::why);
        }
    } else {
        if resp == RESP_RESTART {
            let ch = unsafe { ptr_to_string(gtk_combo_box_get_active_id(combo_ch)) };
            if !ch.is_empty() {
                let mut patch = Map::new();
                patch.insert("update_channel".into(), json!(ch));
                let _ = save_settings(&cfg_path, &patch);
                let merged = load_settings(&cfg_path);
                on_save(&merged);
            }
        }
        // Cancel / Restart: the previewed theme and note font go back
        let (orig_font, orig_sz) = crate::note::note_font(&cur);
        crate::settings_extra::preview_theme(&orig_theme, orig_ui as i32, &orig_font, orig_sz);
    }
    uploads.close();
    crate::remote_panel::close(&ts_alive);
    // late worker results must not draw on destroyed widgets
    ui.alive.store(false, Ordering::Release);
    crate::kb_setup::close_panel();
    unsafe { gtk_widget_destroy(dlg) };
    if resp == RESP_RESTART {
        crate::app::confirm_and_restart();
    }
}

/// The key of the local (127.0.0.1) door, made once and kept 0600.
/// None when no random key can be made: the local door then stays shut.
pub fn ensure_local_key_file(path: &PathBuf) -> Option<String> {
    if let Ok(raw) = fs::read_to_string(path) {
        let trimmed = raw.trim();
        if trimmed.len() >= 16 {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o777 != 0o600) {
                    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
                }
            }
            return Some(trimmed.to_string());
        }
    }
    let mut bytes = [0u8; 24];
    let ok = fs::File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut bytes))
        .is_ok();
    if !ok || bytes.iter().all(|&b| b == 0) {
        // a guessable key is worse than none
        return None;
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
        // `mode` only applies to a new file: an old one keeps its own
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    {
        let _ = fs::write(path, format!("{key}\n"));
    }
    Some(key)
}

/// (files, bytes) that `uploads_clean` would delete now.
pub fn uploads_old(upload_dir: &Path, keep_days: u64) -> (u64, u64) {
    let cutoff = SystemTime::now()
        .checked_sub(Duration::from_secs(keep_days.saturating_mul(86400)))
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let (mut files, mut bytes) = (0, 0);
    for day in fs::read_dir(upload_dir).into_iter().flatten().flatten() {
        for f in fs::read_dir(day.path()).into_iter().flatten().flatten() {
            let Ok(md) = f.path().metadata() else { continue };
            if md.is_file() && md.modified().is_ok_and(|mt| mt < cutoff) {
                files += 1;
                bytes += md.len();
            }
        }
    }
    (files, bytes)
}

/// Remove uploaded files older than `keep_days` and prune empty daily folders.
/// Returns (files, bytes, day folders) removed.
pub fn uploads_clean(upload_dir: &Path, keep_days: u64) -> (u64, u64, u64) {
    let mut del_files = 0u64;
    let mut del_bytes = 0u64;
    let mut del_days = 0u64;
    let cutoff = SystemTime::now()
        .checked_sub(Duration::from_secs(keep_days.saturating_mul(86400)))
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let Ok(days) = fs::read_dir(upload_dir) else {
        return (0, 0, 0);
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
        if remaining == 0 && fs::remove_dir(&day_path).is_ok() {
            del_days += 1;
        }
    }
    (del_files, del_bytes, del_days)
}

/// The text of a combo box with an entry: the picked item or what was typed.
fn combo_entry_text(cb: *mut c_void) -> String {
    unsafe { ptr_to_string(gtk_entry_get_text(gtk_bin_get_child(cb))) }.trim().to_string()
}

extern "C" {
    fn gtk_combo_box_text_new_with_entry() -> *mut c_void;
    fn gtk_combo_box_set_active(cb: *mut c_void, i: libc::c_int);
    fn gtk_bin_get_child(bin: *mut c_void) -> *mut c_void;
    fn gtk_editable_set_editable(e: *mut c_void, on: libc::c_int);
    fn gtk_frame_new(label: *const libc::c_char) -> *mut c_void;
    fn gtk_dialog_set_default_response(d: *mut c_void, r: libc::c_int);
    fn gtk_label_set_width_chars(l: *mut c_void, n: libc::c_int);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn rel(tarball: &str, assets: &[(&str, &str)]) -> ReleaseInfo {
        ReleaseInfo {
            tag_name: "v3.0.0-dev.1".into(),
            name: String::new(),
            draft: false,
            prerelease: true,
            tarball_url: tarball.into(),
            body: String::new(),
            assets: assets
                .iter()
                .map(|(n, u)| tabit_core::version::ReleaseAsset { name: (*n).into(), browser_download_url: (*u).into() })
                .collect(),
        }
    }

    #[test]
    fn update_notes_name_every_newer_release() {
        let r = |tag: &str, body: &str| ReleaseInfo { tag_name: tag.into(), body: body.into(), prerelease: false, ..rel("", &[]) };
        let kept = [r("v3.0.7", "seven"), r("v3.0.6.2", "six two "), r("v3.0.6.1", "six one"), r("v3.0.6", "six")];
        let line = "=".repeat(40);
        let got = combined_notes(&kept, "3.0.6.1", UpdateChannel::Stable);
        assert_eq!(
            got,
            format!("{line}\n\u{1f4e6} Release v3.0.7\n{line}\n\nseven\n\n\n{line}\n\u{1f4e6} Release v3.0.6.2\n{line}\n\nsix two")
        );
        // up to date: the top release, marked Current
        let cur = combined_notes(&kept, "3.0.7", UpdateChannel::Stable);
        assert_eq!(cur, format!("{line}\n\u{1f4e6} Release v3.0.7 (Current)\n{line}\n\nseven"));
        // a channel behind this one (a switch): marked with the channel
        let py = [r("v2.5.0.6", "")];
        assert_eq!(combined_notes(&py, "3.0.7", UpdateChannel::Python), format!("{line}\n\u{1f4e6} Release v2.5.0.6 (Python)\n{line}"));
        assert_eq!(combined_notes(&[], "3.0.7", UpdateChannel::Stable), "");
    }

    #[test]
    fn native_update_needs_sha256sums_and_source_needs_trusted_tarball() {
        let asset = "https://github.com/ChrisLi826/tabit/releases/download/v3/tabit-linux-x86_64.tar.gz";
        let sums = "https://github.com/ChrisLi826/tabit/releases/download/v3/SHA256SUMS";
        let no_sums = rel("", &[("tabit-linux-x86_64.tar.gz", asset)]);
        assert!(plan_release_upgrade(&no_sums, Some(asset), UpdateChannel::Develop)
            .unwrap_err()
            .contains("SHA256SUMS"));
        let ok = rel("", &[("tabit-linux-x86_64.tar.gz", asset), ("SHA256SUMS", sums)]);
        assert_eq!(
            plan_release_upgrade(&ok, Some(asset), UpdateChannel::Develop).unwrap(),
            UpdatePlan::Native { url: asset.into(), name: "tabit-linux-x86_64.tar.gz".into(), sums_url: sums.into() }
        );
        assert!(plan_release_upgrade(&ok, Some("https://evil.example/t.tar.gz"), UpdateChannel::Develop).is_err());
        let src = rel("https://api.github.com/repos/ChrisLi826/tabit/tarball/v2.5.0", &[]);
        // Stable and Develop never fall back to an unverified source tarball
        for ch in [UpdateChannel::Stable, UpdateChannel::Develop] {
            assert!(plan_release_upgrade(&src, None, ch)
                .unwrap_err()
                .contains("refusing unverified source fallback"));
        }
        // Python installs tabit 2 from its source tarball, even next to an asset
        assert_eq!(
            plan_release_upgrade(&src, None, UpdateChannel::Python).unwrap(),
            UpdatePlan::Source { url: "https://api.github.com/repos/ChrisLi826/tabit/tarball/v2.5.0".into() }
        );
        let src_asset = rel(&src.tarball_url, &[("tabit-linux-x86_64.tar.gz", asset), ("SHA256SUMS", sums)]);
        assert!(matches!(
            plan_release_upgrade(&src_asset, Some(asset), UpdateChannel::Python),
            Ok(UpdatePlan::Source { .. })
        ));
        // no tarball_url: the tag's GitHub archive
        assert_eq!(
            plan_release_upgrade(&rel("", &[]), None, UpdateChannel::Python).unwrap(),
            UpdatePlan::Source { url: "https://github.com/ChrisLi826/tabit/archive/refs/tags/v3.0.0-dev.1.tar.gz".into() }
        );
        let bad_src = rel("https://evil.example/tarball/v2.5.0", &[]);
        assert!(plan_release_upgrade(&bad_src, None, UpdateChannel::Python).is_err());
        let mut bad_tag = rel("", &[]);
        bad_tag.tag_name = "v2/../x".into();
        assert!(plan_release_upgrade(&bad_tag, None, UpdateChannel::Python).is_err());
        assert!(plan_release_upgrade(&rel("", &[]), None, UpdateChannel::Stable).is_err());
    }

    #[test]
    fn update_temp_dir_is_private_random_and_removed() {
        let base = std::env::temp_dir().join(format!("tabit-upd-{}-{}", std::process::id(), crate::session::generate_tab_id()));
        fs::create_dir_all(&base).unwrap();
        let a = PrivateTempDir::new_in(&base, "tabit-update").unwrap();
        let b = PrivateTempDir::new_in(&base, "tabit-update").unwrap();
        assert_ne!(a.path(), b.path());
        assert_eq!(fs::metadata(a.path()).unwrap().permissions().mode() & 0o777, 0o700);
        assert!(a.path().file_name().unwrap().to_str().unwrap().starts_with("tabit-update-"));
        let kept = a.path().to_path_buf();
        fs::write(kept.join("f"), "x").unwrap();
        drop(a);
        assert!(!kept.exists());
        drop(b);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn install_script_must_be_private_regular_file() {
        let t = PrivateTempDir::new_in(&std::env::temp_dir(), "tabit-inst-test").unwrap();
        let src = t.path().join("src");
        fs::create_dir(&src).unwrap();
        fs::set_permissions(&src, fs::Permissions::from_mode(0o755)).unwrap();
        let script = src.join("install.sh");
        fs::write(&script, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(check_install_script(&script, t.path()).is_ok());
        fs::set_permissions(&script, fs::Permissions::from_mode(0o757)).unwrap();
        assert!(check_install_script(&script, t.path()).is_err());
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&src, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(check_install_script(&script, t.path()).is_err());
        fs::set_permissions(&src, fs::Permissions::from_mode(0o755)).unwrap();
        fs::remove_file(&script).unwrap();
        std::os::unix::fs::symlink("/bin/true", &script).unwrap();
        assert!(check_install_script(&script, t.path()).is_err());
        // a script outside the update folder is refused too
        let other = PrivateTempDir::new_in(&std::env::temp_dir(), "tabit-inst-other").unwrap();
        let s2 = other.path().join("install.sh");
        fs::write(&s2, "").unwrap();
        assert!(check_install_script(&s2, t.path()).is_err());
    }

    #[test]
    fn extracted_release_passes_the_script_check_whatever_the_umask() {
        let work = PrivateTempDir::new_in(&std::env::temp_dir(), "tabit-tar-test").unwrap();
        // a release tree packed with group-writable modes, as umask 002 makes
        let pkg = work.path().join("pkg").join("tabit-linux-x86_64");
        fs::create_dir_all(&pkg).unwrap();
        fs::write(pkg.join("install.sh"), "#!/bin/sh\n").unwrap();
        fs::set_permissions(pkg.join("install.sh"), fs::Permissions::from_mode(0o775)).unwrap();
        fs::set_permissions(&pkg, fs::Permissions::from_mode(0o775)).unwrap();
        let tgz = work.path().join("pkg.tar.gz");
        let st = Command::new("tar")
            .arg("-czf")
            .arg(&tgz)
            .arg("-C")
            .arg(work.path().join("pkg"))
            .arg("tabit-linux-x86_64")
            .status()
            .unwrap();
        assert!(st.success());
        let upd = PrivateTempDir::new_in(&std::env::temp_dir(), "tabit-update-test").unwrap();
        let src = upd.path().join("src");
        extract_tarball(&tgz, &src).unwrap();
        let script = src.join("install.sh");
        assert!(script.is_file());
        assert_eq!(fs::metadata(&script).unwrap().permissions().mode() & 0o022, 0);
        check_install_script(&script, upd.path()).unwrap();
        assert!(extract_tarball(&work.path().join("missing.tgz"), &upd.path().join("x")).is_err());
    }

    #[test]
    fn sha256_and_backup_helpers() {
        let t = PrivateTempDir::new_in(&std::env::temp_dir(), "tabit-sha-test").unwrap();
        let f = t.path().join("abc");
        fs::write(&f, "abc").unwrap();
        assert_eq!(sha256_file(&f).unwrap(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        let bin = t.path().join("tabit");
        assert_eq!(backup_binary(&bin).unwrap(), None);
        fs::write(&bin, "old").unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        let bak = backup_binary(&bin).unwrap().unwrap();
        assert_eq!(bak, t.path().join("tabit.bak"));
        assert_eq!(fs::read_to_string(&bak).unwrap(), "old");
        assert_eq!(fs::metadata(&bak).unwrap().permissions().mode() & 0o777, 0o755);
    }

    #[test]
    fn local_key_file_is_kept_and_made_private() {
        let dir = std::env::temp_dir().join(format!("tabit-key-{}-{}", std::process::id(), crate::session::generate_tab_id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("remote-local-key");
        fs::write(&path, "0123456789abcdef0123\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(ensure_local_key_file(&path).as_deref(), Some("0123456789abcdef0123"));
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);

        fs::write(&path, "short").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let key = ensure_local_key_file(&path).unwrap();
        assert_eq!(key.len(), 48);
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A release tarball with this install.sh, made in `dir`; its path.
    fn make_release(dir: &Path, script: &str) -> PathBuf {
        let pkg = dir.join("pkg").join("tabit-linux-x86_64");
        fs::create_dir_all(&pkg).unwrap();
        fs::write(pkg.join("install.sh"), script).unwrap();
        let tgz = dir.join("release.tar.gz");
        let st = Command::new("tar")
            .arg("-czf")
            .arg(&tgz)
            .arg("-C")
            .arg(dir.join("pkg"))
            .arg("tabit-linux-x86_64")
            .status()
            .unwrap();
        assert!(st.success());
        tgz
    }

    const ASSET: &str = "tabit-linux-x86_64.tar.gz";

    fn native_plan() -> UpdatePlan {
        UpdatePlan::Native { url: "asset-url".into(), name: ASSET.into(), sums_url: "sums-url".into() }
    }

    /// A stand-in for curl: copies local files, no network.
    fn local_fetch<'a>(tgz: &'a Path, sums: &'a str) -> impl Fn(&str, &Path, Option<u64>) -> Result<(), String> + 'a {
        move |url, dest, _max| {
            match url {
                "asset-url" => fs::copy(tgz, dest).map(|_| ()),
                "sums-url" => fs::write(dest, sums),
                _ => panic!("unexpected url {url}"),
            }
            .map_err(|e| e.to_string())
        }
    }

    #[test]
    fn install_guard_allows_one_install_at_a_time() {
        mark_install_done(true);
        assert!(install_done());
        let first = InstallGuard::try_start().expect("free at start");
        assert!(!install_done());
        assert!(install_running());
        assert!(InstallGuard::try_start().is_none());
        drop(first);
        assert!(!install_running());
        // freed even when the holder panics
        let r = std::thread::spawn(|| {
            let _g = InstallGuard::try_start().unwrap();
            panic!("install broke");
        })
        .join();
        assert!(r.is_err());
        assert!(InstallGuard::try_start().is_some());
        mark_install_done(true);
        assert!(install_done());
        mark_install_done(false);
    }

    #[test]
    fn install_refuses_a_checksum_mismatch_before_unpacking() {
        let work = PrivateTempDir::new_in(&std::env::temp_dir(), "tabit-inst-work").unwrap();
        let marker = work.path().join("ran");
        let tgz = make_release(work.path(), &format!("#!/bin/sh\ntouch '{}'\n", marker.display()));
        let tmp = PrivateTempDir::new_in(&std::env::temp_dir(), "tabit-update-test").unwrap();
        let bin = work.path().join("tabit");
        fs::write(&bin, "old").unwrap();
        let sums = format!("{}  {ASSET}\n", "0".repeat(64));
        let steps = std::cell::RefCell::new(Vec::new());
        let err = install_release(
            "v3",
            &native_plan(),
            tmp.path(),
            &bin,
            &work.path().join("no-askpass"),
            &local_fetch(&tgz, &sums),
            &|m| steps.borrow_mut().push(m.to_string()),
        )
        .unwrap_err();
        assert!(err.contains("checksum mismatch"), "{err}");
        assert!(!tmp.path().join("src").exists(), "unpacked before the check");
        assert!(!marker.exists());
        assert_eq!(fs::read_to_string(&bin).unwrap(), "old");
        assert!(!steps.borrow().iter().any(|s| s.starts_with("Unpacking")));
        // a SHA256SUMS that does not list the asset is refused too
        let err = install_release(
            "v3",
            &native_plan(),
            tmp.path(),
            &bin,
            &work.path().join("no-askpass"),
            &local_fetch(&tgz, "abc  other.tar.gz\n"),
            &|_| {},
        )
        .unwrap_err();
        assert!(err.contains("does not list"), "{err}");
    }

    #[test]
    fn failed_install_script_restores_the_old_binary() {
        let work = PrivateTempDir::new_in(&std::env::temp_dir(), "tabit-inst-work").unwrap();
        let bin = work.path().join("tabit");
        fs::write(&bin, "old").unwrap();
        let tgz = make_release(
            work.path(),
            &format!("#!/bin/sh\nprintf broken > '{}'\necho nope >&2\nexit 3\n", bin.display()),
        );
        let sums = format!("{}  {ASSET}\n", sha256_file(&tgz).unwrap());
        let tmp = PrivateTempDir::new_in(&std::env::temp_dir(), "tabit-update-test").unwrap();
        let lines = std::cell::RefCell::new(Vec::new());
        let err = install_release(
            "v3",
            &native_plan(),
            tmp.path(),
            &bin,
            &work.path().join("no-askpass"),
            &local_fetch(&tgz, &sums),
            &|m| lines.borrow_mut().push(m.to_string()),
        )
        .unwrap_err();
        assert!(err.starts_with("install.sh failed with exit code 3"), "{err}");
        // the script's own output reaches the log, errors included
        assert_eq!(lines.borrow().last().map(String::as_str), Some("nope"));
        assert_eq!(fs::read_to_string(&bin).unwrap(), "old");
    }

    #[test]
    fn verified_install_backs_up_and_reports_each_step() {
        let work = PrivateTempDir::new_in(&std::env::temp_dir(), "tabit-inst-work").unwrap();
        let bin = work.path().join("tabit");
        fs::write(&bin, "old").unwrap();
        let tgz = make_release(work.path(), &format!("#!/bin/sh\nprintf new > '{}'\n", bin.display()));
        let sums = format!("{}  {ASSET}\n", sha256_file(&tgz).unwrap());
        let tmp = PrivateTempDir::new_in(&std::env::temp_dir(), "tabit-update-test").unwrap();
        let steps = std::cell::RefCell::new(Vec::new());
        let msg = install_release(
            "v3",
            &native_plan(),
            tmp.path(),
            &bin,
            &work.path().join("no-askpass"),
            &local_fetch(&tgz, &sums),
            &|m| steps.borrow_mut().push(m.to_string()),
        )
        .unwrap();
        assert!(msg.starts_with("Installed v3 (previous binary kept as"), "{msg}");
        assert_eq!(fs::read_to_string(&bin).unwrap(), "new");
        assert_eq!(fs::read_to_string(work.path().join("tabit.bak")).unwrap(), "old");
        assert_eq!(
            *steps.borrow(),
            vec![
                format!("Downloading {ASSET}..."),
                "Checking SHA256SUMS...".to_string(),
                "Unpacking...".to_string(),
                "Running install.sh...".to_string(),
            ]
        );
    }

    #[test]
    fn the_mac_pack_needs_its_own_checksum_file() {
        let at = |n: &str| format!("https://github.com/ChrisLi826/tabit/releases/download/v3.1.1.5/{n}");
        let (pack, sum) = ("tabit-macos-arm64.tar.gz", "tabit-macos-arm64.tar.gz.sha256");
        let plan = |names: &[&str]| {
            let urls: Vec<String> = names.iter().map(|n| at(n)).collect();
            let assets: Vec<(&str, &str)> = names.iter().copied().zip(urls.iter().map(String::as_str)).collect();
            plan_release_upgrade(&rel("", &assets), Some(&at(pack)), UpdateChannel::Stable)
        };
        assert_eq!(plan(&[pack, sum, "SHA256SUMS"]).unwrap(), UpdatePlan::Native { url: at(pack), name: pack.into(), sums_url: at(sum) });
        assert!(plan(&[pack, "SHA256SUMS"]).unwrap_err().contains("has no tabit-macos-arm64.tar.gz.sha256"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_failed_update_never_writes_into_the_app() {
        let work = PrivateTempDir::new_in(&std::env::temp_dir(), "tabit-inst-work").unwrap();
        let (app, bin) = (work.path().join("in-the-app"), work.path().join("tabit"));
        fs::write(&app, "signed").unwrap();
        std::os::unix::fs::symlink(&app, &bin).unwrap();
        assert_eq!(backup_binary(&bin).unwrap(), None);
        assert!(!work.path().join("tabit.bak").exists());
    }

    /// The whole update from GitHub into the home folder it is given:
    /// HOME=/tmp/some-new-folder cargo test -p tabit-gui real_update -- --ignored
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "asks GitHub and installs into $HOME"]
    fn real_update_on_a_mac() {
        let home = std::env::var("HOME").unwrap();
        assert!(!home.starts_with("/Users/"), "give it a home folder of its own");
        let (rel, url) = check_latest_for_channel("stable").unwrap().expect("a release with a Mac pack");
        let said = run_release_upgrade(&rel, url.as_deref(), UpdateChannel::Stable, &|l| println!("  {l}")).unwrap();
        println!("{said}");
        let out = Command::new(format!("{home}/.local/bin/tabit")).arg("--version").output().unwrap();
        let out = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(out.contains(&rel.tag_name), "{out}");
    }

    #[test]
    fn install_script_output_streams_with_pythons_env() {
        let work = PrivateTempDir::new_in(&std::env::temp_dir(), "tabit-inst-work").unwrap();
        let askpass = work.path().join("askpass");
        fs::write(&askpass, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&askpass, fs::Permissions::from_mode(0o755)).unwrap();
        let script = "#!/bin/sh\necho \"front=$DEBIAN_FRONTEND\"\n\
                      echo \"askpass=$SUDO_ASKPASS require=$SUDO_ASKPASS_REQUIRE\"\n\
                      read x && echo \"stdin=$x\"\necho oops >&2\n";
        let tgz = make_release(work.path(), script);
        let sums = format!("{}  {ASSET}\n", sha256_file(&tgz).unwrap());
        let tmp = PrivateTempDir::new_in(&std::env::temp_dir(), "tabit-update-test").unwrap();
        let lines = std::cell::RefCell::new(Vec::new());
        install_release(
            "v3",
            &native_plan(),
            tmp.path(),
            &work.path().join("tabit"),
            &askpass,
            &local_fetch(&tgz, &sums),
            &|m| lines.borrow_mut().push(m.to_string()),
        )
        .unwrap();
        let lines = lines.into_inner();
        let after = lines.iter().position(|l| l == "Running install.sh...").unwrap();
        assert_eq!(
            lines[after + 1..],
            [
                "front=noninteractive".to_string(),
                format!("askpass={} require=force", askpass.display()),
                "oops".to_string(),
            ]
        );
        // only executable files count as a password helper
        let plain = work.path().join("plain");
        fs::write(&plain, "").unwrap();
        assert_eq!(find_askpass(&[plain.clone(), askpass.clone()]), Some(askpass.as_path()));
        assert_eq!(find_askpass(&[plain]), None);
    }
}
