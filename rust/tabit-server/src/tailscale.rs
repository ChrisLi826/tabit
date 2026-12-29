//! Tailscale Serve discovery & publish helpers via `tailscale` CLI, and the
//! first-time setup backend of Remote (Python tabit.py `_tailscale_prepare`,
//! `_remote_start.publish`, `_tailscale_state*`, `_tailscale_up`,
//! `_tailscale_account_cmd`, `_tailscale_accounts`, `_sudo`, Settings'
//! `ts_login` and Restart). Python has no HTTP admin route for any of this:
//! it all lives in the GTK Settings dialog and the Remote switch.
//!
//! # Contract (for the Settings panel and the Remote switch)
//!
//! Every setup function takes `&dyn Runner`: `SystemRunner` runs the real
//! programs; tests pass a fake, so they never run `tailscale` or `sudo`.
//! All of them block (sudo dialogs, a browser login of up to 10 minutes):
//! call them on a worker thread, one at a time, never on the GTK thread.
//!
//! - `installed(r) -> bool`: `tailscale` is on PATH.
//! - `state(r) -> TsState {state, text, notes}`: the status line. `state` is
//!   one of missing, daemon (tailscaled not answering), ok, offline,
//!   starting, off, login (NeedsLogin), approve (NeedsMachineAuth), other.
//! - `panel(r, door) -> Panel {state, url, online, needs_login, error}`:
//!   the status for a panel; `url` is `https://<host>/` when Serve already
//!   maps https:443 "/" to `door`, else "".
//! - `accounts(r) -> (Option<String>, Vec<String>)`: the account in use and
//!   the others known here (`tailscale switch --list`).
//! - `login(r, askpass, user, timeout, on_url, cancel) -> Result<(), String>`:
//!   "Log in with another account": `tailscale login` (with sudo when `user`
//!   is not the operator); `on_url` gets the login.tailscale.com link once
//!   (open it in the browser). Err "the login did not finish" on a non-zero exit.
//! - `account_cmd(r, argv, timeout, askpass) -> Result<String, String>`:
//!   `tailscale switch <acct>` / `logout` / `down`, as the operator, else sudo.
//! - `up(r, askpass) -> Result<(), String>`: turn Tailscale on again keeping
//!   this computer's settings (runs the full `tailscale up ...` it suggests).
//! - `restart(r, askpass) -> Result<(), String>`: `sudo systemctl restart
//!   tailscaled`, then waits up to 20 s for its user to be known.
//! - `prepare(r, setup, ui, askpass, cancel) -> Outcome`: get Tailscale ready for
//!   Remote, asking first (install, start tailscaled, `tailscale set
//!   --operator=$USER`, `tailscale up` login). `Outcome::Ready`, or
//!   `Outcome::Failed {why, retry}` (retry: a minute may fix it; false: it
//!   needs the user, so do not retry on a timer). A decline leaves
//!   `setup.agreed == Some(false)`: turn Remote off (`remote_enabled: false`).
//!   `cancel` says Remote was turned off meanwhile: setup stops, and a
//!   login still waiting in `tailscale up` is ended (checked every 0.1 s).
//! - `publish(r, door, setup, ui, askpass) -> Outcome`: `tailscale serve --bg
//!   <door>` (skipped when already mapped); on "must be root" (Tailscale
//!   1.106+) it asks for the password once per `SetupState` with the prompt
//!   `SERVE_PROMPT`. `Outcome::Online {url, owner}` on success; `owner` is the
//!   only login Remote may let in. A Serve not enabled for the tailnet times
//!   out with a link: `ui.pending` + `ui.open_url` (once), then retry.
//! - `askpass_path() -> Option<PathBuf>`: tabit's `sudo_askpass` helper.
//!
//! `SetupState` is the caller's per-"on" memory (Python's `_remote_*`
//! flags): make a fresh one each time Remote is turned on or saved, keep it
//! across the minute retries so no sudo step runs twice and no dialog nags.
//! `SetupUi` is how setup talks to the GUI: consent dialog, progress text,
//! what the user must still do (with its page), opening a page. Errors are
//! plain one-line strings for the panel.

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

/// Turn off HTTPS:443 Serve only when `tailscale serve status --json` confirms
/// that `:443` `/` is currently mapped to `door` (so existing unrelated Serve
/// mappings on this host are never disturbed).
pub fn unpublish_if_ours(r: &dyn Runner, door: &str) {
    let Ok(out) = r.run(&argv(&["tailscale", "serve", "status", "--json"]), &[], Duration::from_secs(10)) else {
        return;
    };
    if out.code != Some(0) {
        return;
    }
    let Ok(st) = serde_json::from_str::<Value>(&out.stdout) else {
        return;
    };
    if !serve_url_of(&st, door).is_empty() {
        let _ = r.run(&argv(&["tailscale", "serve", "--https=443", "off"]), &[], Duration::from_secs(20));
    }
}

// ---------------------------------------------------------------------------
// First-time setup backend (see the contract at the top)

use regex::Regex;
use std::collections::HashSet;
use std::os::unix::io::{AsRawFd, RawFd};
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

/// Where Settings sends the user to approve this computer.
pub const MACHINES_URL: &str = "https://login.tailscale.com/admin/machines";
/// The password prompt of the one sudo `tailscale serve` (Python v2.4.2).
pub const SERVE_PROMPT: &str = "Tailscale needs your password once, to pass tabit Remote on to tabit:";

/// How long a step that may ask for the password waits: the window stays
/// open that long, so a slow answer does not stop the setup.
pub const PASSWORD_WAIT: Duration = Duration::from_secs(300);
/// How long the login page may take.
pub const LOGIN_WAIT: Duration = Duration::from_secs(600);
/// Tailscale's official install script, through a file: with `curl | sh` a
/// failed download looks like success. curl or wget, whichever is here.
pub const INSTALL_SH: &str = "f=$(mktemp) || exit 1; trap 'rm -f \"$f\"' EXIT; u=https://tailscale.com/install.sh; \
    if command -v curl >/dev/null 2>&1; then curl -fsSL \"$u\" -o \"$f\"; \
    elif command -v wget >/dev/null 2>&1; then wget -qO \"$f\" \"$u\"; \
    else echo \"needs curl or wget: install one of them (sudo apt install curl)\" >&2; exit 90; fi \
    || { echo \"could not download $u: is this computer online?\" >&2; exit 91; }; sh \"$f\"";

/// What a program printed. `code` None: it ran past its time and was killed
/// (stdout and stderr then hold what it printed until then).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunOut {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl RunOut {
    pub fn ok(&self) -> bool {
        self.code == Some(0)
    }
    /// stdout + stderr, trimmed (Python's `(r.stdout + r.stderr).strip()`).
    pub fn both(&self) -> String {
        format!("{}{}", self.stdout, self.stderr).trim().to_string()
    }
}

/// How setup runs programs; tests pass a fake.
pub trait Runner: Send + Sync {
    /// Run `argv` (stdin closed, `env` added) for at most `timeout`.
    fn run(&self, argv: &[String], env: &[(String, String)], timeout: Duration) -> Result<RunOut, String>;
    /// Run `argv` with stderr joined to stdout, giving each line to
    /// `on_line` as it comes; kill it after `timeout` or once `cancel` says
    /// so. The exit code; None when it was killed.
    fn stream(
        &self,
        argv: &[String],
        env: &[(String, String)],
        timeout: Duration,
        on_line: &mut dyn FnMut(&str),
        cancel: &(dyn Fn() -> bool + Sync),
    ) -> Result<Option<i32>, String>;
    /// Whether `prog` is on PATH.
    fn which(&self, prog: &str) -> bool;
    /// Wait (a fake returns at once).
    fn sleep(&self, d: Duration) {
        std::thread::sleep(d);
    }
    /// A Mac: no apt, no systemd, and its Tailscale belongs to who runs it.
    fn mac(&self) -> bool {
        false
    }
}

/// Runs the real programs.
pub struct SystemRunner;

fn command(argv: &[String], env: &[(String, String)]) -> Result<Command, String> {
    let (prog, args) = argv.split_first().ok_or("nothing to run")?;
    let mut cmd = Command::new(prog);
    cmd.args(args).stdin(Stdio::null());
    for (k, v) in env {
        cmd.env(k, v);
    }
    Ok(cmd)
}

fn set_nonblocking(fd: RawFd) {
    unsafe {
        let fl = libc::fcntl(fd, libc::F_GETFL);
        if fl >= 0 {
            let _ = libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
        }
    }
}

/// Drain non-blocking bytes from `fd` into `dst`. Returns `true` on EOF/error.
fn drain_fd(fd: RawFd, dst: &mut Vec<u8>) -> bool {
    let mut buf = [0u8; 4096];
    loop {
        let n = unsafe { libc::read(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
        if n > 0 {
            dst.extend_from_slice(&buf[..n as usize]);
        } else if n == 0 {
            return true;
        } else {
            let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            if err == libc::EINTR {
                continue;
            }
            return err != libc::EAGAIN && err != libc::EWOULDBLOCK;
        }
    }
}

/// Ask it to end first: git takes its lock files away then, and a killed git
/// leaves them. Wait on `child` if it has exited cleanly, else reap off-thread so setuid `sudo`
/// refusing `SIGKILL` (`EPERM`) never stalls the caller while holding `TS_LOCK`.
fn reap_or_detach(mut child: Child, killed: bool) -> Option<i32> {
    if !killed {
        return child.wait().ok().and_then(|s| s.code());
    }
    let gone = |child: &mut Child, n: u32| {
        (0..n).any(|_| {
            std::thread::sleep(Duration::from_millis(10));
            !matches!(child.try_wait(), Ok(None))
        })
    };
    if unsafe { libc::kill(child.id() as i32, libc::SIGTERM) } == 0 && gone(&mut child, 100) {
        return child.wait().ok().and_then(|s| s.code());
    }
    let _ = child.kill();
    for _ in 0..5 {
        if let Ok(Some(st)) = child.try_wait() {
            return st.code();
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    None
}

impl Runner for SystemRunner {
    fn mac(&self) -> bool {
        cfg!(target_os = "macos")
    }
    fn run(&self, argv: &[String], env: &[(String, String)], timeout: Duration) -> Result<RunOut, String> {
        let mut cmd = command(argv, env)?;
        let mut child = cmd
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("{}: {e}", argv[0]))?;
        let out = child.stdout.take().unwrap();
        let err = child.stderr.take().unwrap();
        set_nonblocking(out.as_raw_fd());
        set_nonblocking(err.as_raw_fd());
        let (mut out_open, mut err_open) = (true, true);
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let end = Instant::now() + timeout;
        let mut killed = false;
        while out_open || err_open {
            if Instant::now() >= end {
                killed = true;
                break;
            }
            let mut pfds = Vec::with_capacity(2);
            if out_open {
                pfds.push(libc::pollfd { fd: out.as_raw_fd(), events: libc::POLLIN, revents: 0 });
            }
            if err_open {
                pfds.push(libc::pollfd { fd: err.as_raw_fd(), events: libc::POLLIN, revents: 0 });
            }
            let rem_ms = end.saturating_duration_since(Instant::now()).as_millis().min(100) as libc::c_int;
            unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, rem_ms) };
            if out_open && drain_fd(out.as_raw_fd(), &mut stdout) {
                out_open = false;
            }
            if err_open && drain_fd(err.as_raw_fd(), &mut stderr) {
                err_open = false;
            }
        }
        let code = reap_or_detach(child, killed);
        Ok(RunOut {
            code: if killed { None } else { code },
            stdout: String::from_utf8_lossy(&stdout).into_owned(),
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
        })
    }

    fn stream(
        &self,
        argv: &[String],
        env: &[(String, String)],
        timeout: Duration,
        on_line: &mut dyn FnMut(&str),
        cancel: &(dyn Fn() -> bool + Sync),
    ) -> Result<Option<i32>, String> {
        let (reader, writer) = std::io::pipe().map_err(|e| e.to_string())?;
        let mut cmd = command(argv, env)?;
        cmd.stdout(writer.try_clone().map_err(|e| e.to_string())?).stderr(writer);
        let spawned = cmd.spawn().map_err(|e| format!("{}: {e}", argv[0]));
        drop(cmd); // its copies of the pipe's write end: else no end of file
        let child = spawned?;
        set_nonblocking(reader.as_raw_fd());
        let mut buf = Vec::new();
        let end = Instant::now() + timeout;
        let mut killed = false;
        let mut flush_lines = |b: &mut Vec<u8>, eof: bool| {
            while let Some(nl) = b.iter().position(|&c| c == b'\n') {
                let mut line_bytes = b.drain(..=nl).collect::<Vec<u8>>();
                line_bytes.pop();
                if line_bytes.last() == Some(&b'\r') {
                    line_bytes.pop();
                }
                on_line(&String::from_utf8_lossy(&line_bytes));
            }
            if eof && !b.is_empty() {
                if b.last() == Some(&b'\r') {
                    b.pop();
                }
                on_line(&String::from_utf8_lossy(b));
                b.clear();
            }
        };
        loop {
            if Instant::now() >= end || cancel() {
                killed = true;
                break;
            }
            let mut pfd = libc::pollfd { fd: reader.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            let rem_ms = end.saturating_duration_since(Instant::now()).as_millis().min(100) as libc::c_int;
            unsafe { libc::poll(&mut pfd, 1, rem_ms) };
            let eof = drain_fd(reader.as_raw_fd(), &mut buf);
            flush_lines(&mut buf, eof);
            if eof {
                break;
            }
        }
        let code = reap_or_detach(child, killed);
        Ok(if killed { None } else { code })
    }

    fn which(&self, prog: &str) -> bool {
        std::env::var_os("PATH")
            .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(prog).is_file()))
    }
}

fn argv(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| w.to_string()).collect()
}

/// sudo itself said no (no password, a wrong one, no right to use it):
/// asking a second time with another command does not help.
fn sudo_refused(why: &str) -> bool {
    Regex::new(r"(?i)password (is required|was provided)|incorrect password|^no answer in \d+ minutes|not in the sudoers|not allowed to (execute|run)")
        .unwrap()
        .is_match(why)
}

/// Why Tailscale did not install, after the script and then apt failed: a
/// broken apt source is the usual cause, and `sudo apt-get update` names it.
fn install_failed_text(script_why: &str, apt_why: &str) -> String {
    if script_why.starts_with("needs curl or wget") || script_why.starts_with("could not download") {
        // nothing was tried yet: apt's "no such package" would only confuse
        return format!("Tailscale did not install: {script_why}");
    }
    let mut text = format!("Tailscale did not install: {script_why}");
    if apt_why != script_why {
        text.push_str(&format!(" (apt: {apt_why})"));
    }
    text.push_str(
        ". A broken apt source on this computer can stop it: run `sudo apt-get update` in a terminal to see which, \
         fix or remove it, then try again.",
    );
    text
}

fn last_line(text: &str, dflt: &str) -> String {
    text.trim().lines().last().map(str::to_string).unwrap_or_else(|| dflt.to_string())
}

fn first_word(text: &str, keep: impl Fn(&str) -> bool) -> Option<&str> {
    text.split_whitespace().find(|w| keep(w))
}

/// tabit's SUDO_ASKPASS helper (the native `sudo_askpass`), when installed.
pub fn askpass_path() -> Option<PathBuf> {
    let p = tabit_core::config::share_dir().join("sudo_askpass");
    p.is_file().then_some(p)
}

/// `sudo -A [-p prompt] argv` with tabit's password window; its output, or
/// the last line it said as the error (Python `_sudo`).
pub fn sudo(
    r: &dyn Runner,
    cmd: &[String],
    timeout: Duration,
    prompt: Option<&str>,
    askpass: Option<&Path>,
) -> Result<String, String> {
    let mut full = argv(&["sudo", "-A"]);
    if let Some(p) = prompt {
        full.extend(argv(&["-p", p]));
    }
    full.extend(cmd.iter().cloned());
    // English, whatever the user's language: `sudo_refused` reads its words
    let mut env = vec![("LC_ALL".to_string(), "C".to_string())];
    env.extend(askpass.map(|a| ("SUDO_ASKPASS".to_string(), a.display().to_string())));
    let out = r.run(&full, &env, timeout)?;
    match out.code {
        Some(0) => Ok(out.stdout),
        // the password window was left open, or the program hangs
        None => Err(format!(
            "no answer in {} minutes (was the password window left open?)",
            timeout.as_secs().div_ceil(60)
        )),
        Some(_) => {
            let said = if out.stderr.trim().is_empty() { &out.stdout } else { &out.stderr };
            Err(last_line(said, "failed"))
        }
    }
}

/// `tailscale status --json` read, or None when tailscaled did not answer
/// (with what it said).
fn status_json(r: &dyn Runner) -> Result<(Option<Value>, String), String> {
    let out = r.run(&argv(&["tailscale", "status", "--json"]), &[], Duration::from_secs(10))?;
    if out.code.is_none() {
        return Err("tailscale status timed out after 10 seconds".to_string());
    }
    match serde_json::from_str::<Value>(&out.stdout) {
        Ok(v) => Ok((Some(v), out.stderr)),
        Err(_) => Ok((None, if out.stderr.is_empty() { out.stdout } else { out.stderr })),
    }
}

/// The login of this computer's Tailscale user, from `tailscale status
/// --json`. Just after tailscaled starts its "User" is null: not known yet.
pub fn owner(st: &Value) -> Option<String> {
    let me = st.get("Self")?.get("UserID")?;
    let key = match me {
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        _ => return None,
    };
    st.get("User")?.get(key)?.get("LoginName")?.as_str().filter(|s| !s.is_empty()).map(str::to_string)
}

/// The Settings status line of Tailscale (Python `_tailscale_state`).
#[derive(Debug, Clone, PartialEq)]
pub struct TsState {
    pub state: String,
    pub text: String,
    pub notes: Vec<String>,
}

/// TsState from `tailscale status --json` (None: tailscaled did not answer).
pub fn state_from(st: Option<&Value>) -> TsState {
    let mk = |s: &str, t: &str, notes: Vec<String>| TsState { state: s.into(), text: t.into(), notes };
    let Some(st) = st.filter(|v| v.is_object()) else {
        return mk("daemon", "not running on this computer (tailscaled)", Vec::new());
    };
    let bs = st.get("BackendState").and_then(|v| v.as_str()).unwrap_or("");
    let me = st.get("Self").cloned().unwrap_or(Value::Null);
    let text_of = |k: &str| me.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let dns = text_of("DNSName").trim_end_matches('.').to_string();
    let name = if dns.is_empty() { text_of("HostName") } else { dns };
    let ip = me
        .get("TailscaleIPs")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let notes: Vec<String> = st
        .get("Health")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter(|h| !h.is_null() && h.as_str() != Some(""))
                .map(|h| h.as_str().map(str::to_string).unwrap_or_else(|| h.to_string()))
                .take(3)
                .collect()
        })
        .unwrap_or_default();
    if bs == "Running" && me.get("Online") == Some(&Value::Bool(false)) {
        return mk("offline", "on, but not connected", notes);
    }
    if bs == "Running" {
        let text: Vec<&str> = ["on", name.as_str(), ip.as_str()].into_iter().filter(|x| !x.is_empty()).collect();
        return mk("ok", &text.join(" · "), notes);
    }
    let (s, t) = match bs {
        "Stopped" => ("off", "off"),
        "Starting" => ("starting", "starting…"),
        "NeedsLogin" => ("login", "not logged in (use Switch account below)"),
        "NeedsMachineAuth" => ("approve", "waits for approval in the admin console"),
        "" => ("other", "no state"),
        other => ("other", other),
    };
    mk(s, t, notes)
}

pub fn installed(r: &dyn Runner) -> bool {
    r.which("tailscale")
}

/// The status line of this computer's Tailscale.
pub fn state(r: &dyn Runner) -> TsState {
    if !installed(r) {
        return TsState { state: "missing".into(), text: "not installed".into(), notes: Vec::new() };
    }
    let st = status_json(r).ok().and_then(|(v, _)| v);
    state_from(st.as_ref())
}

/// `https://<host>/` when `tailscale serve status --json` already sends this
/// host's https:443 "/" to `door`, else "".
pub fn serve_url_of(st: &Value, door: &str) -> String {
    let Some(web) = st.get("Web").and_then(|v| v.as_object()) else {
        return String::new();
    };
    for (hostport, w) in web {
        let proxy = w.get("Handlers").and_then(|h| h.get("/")).and_then(|r| r.get("Proxy")).and_then(|v| v.as_str());
        if let (Some(host), Some(p)) = (hostport.strip_suffix(":443"), proxy) {
            if p == door {
                return format!("https://{host}/");
            }
        }
    }
    String::new()
}

/// What Serve is told to reach tabit's socket.
pub fn socket_door(sock: &Path) -> String {
    format!("unix:{}", sock.display())
}

/// Whether tabit answers at its own address. Serve can take an address that
/// it cannot reach, and then answers 502 itself; any other answer, or none
/// (no certificate yet, no curl), says nothing against it. Not through a
/// proxy: its 502 would be about something else.
fn unreachable(r: &dyn Runner, url: &str) -> bool {
    r.run(&argv(&["curl", "-q", "-s", "-o", "/dev/null", "-m", "5", "--noproxy", "*", "-w", "%{http_code}", url]), &[], Duration::from_secs(8))
        .is_ok_and(|o| o.stdout.trim() == "502")
}

fn online(r: &dyn Runner, url: String, owner: String) -> Outcome {
    if unreachable(r, &url) {
        return failed("Tailscale answers at tabit's address, but it cannot reach tabit on this computer (502)", true);
    }
    Outcome::Online { url, owner }
}

fn serve_url(r: &dyn Runner, door: &str) -> String {
    r.run(&argv(&["tailscale", "serve", "status", "--json"]), &[], Duration::from_secs(10))
        .ok()
        .filter(|o| o.code.is_some())
        .and_then(|o| serde_json::from_str::<Value>(&o.stdout).ok())
        .map(|v| serve_url_of(&v, door))
        .unwrap_or_default()
}

/// A phone or tablet logged in to the same account as this computer.
#[derive(Debug, Clone, PartialEq)]
pub struct Phone {
    pub name: String,
    pub online: bool,
    pub ips: Vec<String>,
}

/// The owner's own phones in `tailscale status --json`, the online ones first.
pub fn phones(st: &Value) -> Vec<Phone> {
    let me = st.get("Self").and_then(|s| s.get("UserID")).filter(|v| !v.is_null());
    let Some(me) = me else { return Vec::new() };
    let mut out: Vec<Phone> = st
        .get("Peer")
        .and_then(|v| v.as_object())
        .into_iter()
        .flat_map(|m| m.values())
        .filter(|p| p.get("UserID") == Some(me))
        .filter(|p| matches!(p.get("OS").and_then(|v| v.as_str()), Some("iOS" | "android")))
        .map(|p| {
            let text = |k: &str| p.get(k).and_then(|v| v.as_str()).unwrap_or("");
            // an iPhone's host name is often "localhost": its tailnet name tells more
            let dns = text("DNSName").split('.').next().unwrap_or("");
            Phone {
                name: if dns.is_empty() { text("HostName") } else { dns }.to_string(),
                online: p.get("Online") == Some(&Value::Bool(true)),
                ips: p
                    .get("TailscaleIPs")
                    .and_then(|v| v.as_array())
                    .map(|a| a.iter().filter_map(|v| v.as_str()).map(str::to_string).collect())
                    .unwrap_or_default(),
            }
        })
        .collect();
    out.sort_by(|a, b| b.online.cmp(&a.online).then_with(|| a.name.cmp(&b.name)));
    out
}

/// One look for the "Connect your phone" window: no lock, nothing changed.
#[derive(Debug, Clone, PartialEq)]
pub struct Look {
    pub state: TsState,
    pub owner: Option<String>,
    pub phones: Vec<Phone>,
}

pub fn look(r: &dyn Runner) -> Look {
    if !installed(r) {
        return Look { state: state(r), owner: None, phones: Vec::new() };
    }
    let st = status_json(r).ok().and_then(|(v, _)| v);
    Look {
        state: state_from(st.as_ref()),
        owner: st.as_ref().and_then(owner),
        phones: st.as_ref().map(phones).unwrap_or_default(),
    }
}

/// Is a published Remote still there? Only asks, never changes anything.
/// `Ok(login)`: Tailscale runs, under that login. `Err`: why Remote cannot
/// be reached now. None: no clear answer (starting, busy), look again later.
pub fn still_up(r: &dyn Runner) -> Option<Result<String, String>> {
    let out = r.run(&argv(&["tailscale", "status", "--json", "--peers=false"]), &[], Duration::from_secs(10)).ok()?;
    out.code?;
    let Ok(st) = serde_json::from_str::<Value>(&out.stdout) else {
        return Some(Err("Tailscale does not run any more on this computer".into()));
    };
    match st.get("BackendState").and_then(|v| v.as_str()).unwrap_or("") {
        "Running" => owner(&st).map(Ok),
        "Stopped" => Some(Err("Tailscale was turned off on this computer".into())),
        "NeedsLogin" => Some(Err("Tailscale is logged out on this computer".into())),
        "NeedsMachineAuth" => Some(Err("this computer waits for approval in the Tailscale admin console".into())),
        _ => None,
    }
}

/// What a Settings panel shows of Tailscale and Remote's place in it.
#[derive(Debug, Clone, PartialEq)]
pub struct Panel {
    pub state: TsState,
    /// `https://<host>/` when Serve already passes it on to `door`, else "".
    pub url: String,
    /// Tailscale is up and connected (state "ok").
    pub online: bool,
    /// Not logged in (NeedsLogin): offer the login.
    pub needs_login: bool,
    /// Why it cannot work now (missing, tailscaled down, an unknown state).
    pub error: Option<String>,
}

pub fn panel(r: &dyn Runner, door: &str) -> Panel {
    let st = state(r);
    let online = st.state == "ok";
    let url = if online { serve_url(r, door) } else { String::new() };
    let error = match st.state.as_str() {
        "missing" | "daemon" | "other" => Some(st.text.clone()),
        _ => None,
    };
    Panel { needs_login: st.state == "login", online, url, error, state: st }
}

/// (account in use or None, the other accounts known here) from `tailscale
/// switch --list`: ID, Tailnet, Account, a * on the one in use.
pub fn accounts_from(text: &str) -> (Option<String>, Vec<String>) {
    let (mut current, mut others) = (None, Vec::new());
    for line in text.lines().skip(1) {
        let bits: Vec<&str> = line.split_whitespace().collect();
        if bits.len() < 3 {
            continue;
        }
        let acct = bits[bits.len() - 1];
        if acct.ends_with('*') {
            current = Some(acct.trim_end_matches('*').to_string());
        } else {
            others.push(acct.to_string());
        }
    }
    (current, others)
}

pub fn accounts(r: &dyn Runner) -> (Option<String>, Vec<String>) {
    match r.run(&argv(&["tailscale", "switch", "--list"]), &[], Duration::from_secs(5)) {
        Ok(o) if o.code.is_some() => accounts_from(&o.stdout),
        _ => (None, Vec::new()),
    }
}

/// `tailscale switch/logout/down ...` as the operator, else with sudo.
pub fn account_cmd(r: &dyn Runner, cmd: &[String], timeout: Duration, askpass: Option<&Path>) -> Result<String, String> {
    let out = r.run(cmd, &[], timeout)?;
    if out.code.is_none() {
        return Err(format!("{} timed out after {} seconds", cmd.join(" "), timeout.as_secs()));
    }
    let said = out.both();
    if out.ok() {
        return Ok(said);
    }
    if Regex::new(r"(?i)denied|operator|root|permission").unwrap().is_match(&said) {
        return sudo(r, cmd, timeout.max(PASSWORD_WAIT), None, askpass);
    }
    Err(last_line(&said, "failed"))
}

/// Turn Tailscale on again, keeping this computer's settings. A bare
/// `tailscale up` may be refused when settings differ from the defaults; it
/// then prints the command that names them all, and that one runs. Never
/// --reset: it drops them.
pub fn up(r: &dyn Runner, askpass: Option<&Path>) -> Result<(), String> {
    let wait = Duration::from_secs(60);
    let run = |cmd: &[String]| -> Result<(bool, String), String> {
        let o = r.run(cmd, &[], wait)?;
        if o.code.is_none() {
            return Err(format!("{} timed out after 60 seconds", cmd.join(" ")));
        }
        Ok((o.ok(), o.both()))
    };
    let mut cmd = argv(&["tailscale", "up"]);
    let (ok, mut out) = run(&cmd)?;
    if ok {
        return Ok(());
    }
    let full = out
        .lines()
        .map(str::trim)
        .find(|l| (l.starts_with("tailscale up ") || l.starts_with("sudo tailscale up ")) && !l.contains("--reset"))
        .map(str::to_string);
    if let Some(full) = full {
        let words = shell_words(full.strip_prefix("sudo ").unwrap_or(&full))
            .ok_or("could not read the command tailscale up gave")?;
        cmd = words;
        let (ok, again) = run(&cmd)?;
        if ok {
            return Ok(());
        }
        out = again;
    }
    if Regex::new(r"(?i)access denied|permission|must be root|not the operator").unwrap().is_match(&out) {
        return sudo(r, &cmd, PASSWORD_WAIT, None, askpass).map(|_| ());
    }
    Err(last_line(&out, "tailscale up failed"))
}

/// Python's shlex.split for the simple quoting `tailscale up` prints.
fn shell_words(s: &str) -> Option<Vec<String>> {
    let (mut out, mut cur, mut quote, mut any) = (Vec::new(), String::new(), None::<char>, false);
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some('"'), '\\') => cur.push(chars.next()?),
            (Some(_), c) => cur.push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                any = true;
            }
            (None, '\\') => {
                cur.push(chars.next()?);
                any = true;
            }
            (None, c) if c.is_whitespace() => {
                if any || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            (None, c) => cur.push(c),
        }
    }
    if quote.is_some() {
        return None;
    }
    if any || !cur.is_empty() {
        out.push(cur);
    }
    Some(out)
}

fn operator_of(r: &dyn Runner) -> Option<String> {
    let o = r.run(&argv(&["tailscale", "debug", "prefs"]), &[], Duration::from_secs(10)).ok()?;
    serde_json::from_str::<Value>(&o.stdout).ok()?.get("OperatorUser")?.as_str().map(str::to_string)
}

/// "Log in with another account" (Settings): `tailscale login`, with sudo
/// when `user` is not Tailscale's operator. `on_url` gets its login page
/// once; it gives up after `timeout` (Python: 10 minutes) or on `cancel`.
pub fn login(
    r: &dyn Runner,
    askpass: Option<&Path>,
    user: &str,
    timeout: Duration,
    on_url: &mut dyn FnMut(&str),
    cancel: &(dyn Fn() -> bool + Sync),
) -> Result<(), String> {
    let mut cmd = argv(&["tailscale", "login"]);
    let mut env = Vec::new();
    let user = user.trim();
    if user.is_empty() || operator_of(r).as_deref() != Some(user) {
        if let Some(a) = askpass {
            env.push(("SUDO_ASKPASS".to_string(), a.display().to_string()));
        }
        cmd.splice(0..0, argv(&["sudo", "-A"]));
    }
    let mut opened = false;
    let code = r.stream(
        &cmd,
        &env,
        timeout,
        &mut |line| {
            if let Some(url) = first_word(line, |w| w.starts_with("https://login.tailscale.com/")) {
                if !opened {
                    opened = true;
                    on_url(url);
                }
            }
        },
        cancel,
    )?;
    if code == Some(0) {
        Ok(())
    } else {
        Err("the login did not finish".to_string())
    }
}

/// Restart tailscaled (sudo), then wait until it knows its user (or is up
/// with no user coming): Remote can start right after.
pub fn restart(r: &dyn Runner, askpass: Option<&Path>) -> Result<(), String> {
    sudo(r, &argv(&["systemctl", "restart", "tailscaled"]), PASSWORD_WAIT, None, askpass)?;
    for _ in 0..20 {
        r.sleep(Duration::from_secs(1));
        let Ok((Some(st), _)) = status_json(r) else { continue };
        let bs = st.get("BackendState").and_then(|v| v.as_str()).unwrap_or("");
        if owner(&st).is_some() || matches!(bs, "Stopped" | "NeedsLogin" | "NeedsMachineAuth") {
            break;
        }
    }
    Ok(())
}

/// The caller's memory for one Remote "on" (Python's `_remote_*` flags).
#[derive(Debug, Clone, Default)]
pub struct SetupState {
    /// This computer's user name ($USER): the operator to set.
    pub user: String,
    /// Settings' `tailscale_off`: turned off in Settings, Remote does not
    /// turn it on again.
    pub tailscale_off: bool,
    /// None: not asked yet; Some(true): a yes holds; Some(false): declined.
    pub agreed: Option<bool>,
    /// The steps already run (install, start, operator, login, serve): each
    /// runs at most once per "on", so a minute retry never nags.
    pub steps_done: HashSet<String>,
    /// The "turn on Serve" page was opened already.
    pub link_opened: bool,
}

impl SetupState {
    pub fn new(user: &str, tailscale_off: bool) -> Self {
        Self { user: user.to_string(), tailscale_off, ..Self::default() }
    }
}

/// How setup talks to the GUI. Called on setup's own (worker) thread.
pub trait SetupUi {
    /// Ask once: "Set up Tailscale for tabit Remote?" listing `steps`.
    fn consent(&mut self, steps: &[String]) -> bool;
    /// A short line of what runs now ("installing Tailscale…").
    fn progress(&mut self, text: &str);
    /// What the user must still do and its page; None: nothing now.
    fn pending(&mut self, what: Option<(&str, &str)>);
    /// Open a page in the browser.
    fn open_url(&mut self, url: &str);
    /// Tailscale is on again some other way: save `tailscale_off: false`.
    fn tailscale_back_on(&mut self);
}

/// How setup ended.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// Tailscale is ready (prepare).
    Ready,
    /// Remote is published here (publish); only `owner` may open it.
    Online { url: String, owner: String },
    /// `retry`: a minute may fix it; false: it needs the user.
    Failed { why: String, retry: bool },
}

fn failed(why: impl Into<String>, retry: bool) -> Outcome {
    Outcome::Failed { why: why.into(), retry }
}

/// Get Tailscale ready for Remote, asking first (Python `_tailscale_prepare`):
/// installed? (official script, sudo) -> tailscaled up? (systemctl, sudo) ->
/// may this user run it? (`tailscale set --operator=$USER`, sudo) -> logged
/// in? (`tailscale up` as this user, its login page opened).
pub fn prepare(
    r: &dyn Runner,
    setup: &mut SetupState,
    ui: &mut dyn SetupUi,
    askpass: Option<&Path>,
    cancel: &(dyn Fn() -> bool + Sync),
) -> Outcome {
    match prepare_steps(r, setup, ui, askpass, cancel) {
        Ok(None) => Outcome::Ready,
        Ok(Some(o)) => o,
        Err(SetupErr::NeedsUser(e)) => failed(format!("Tailscale setup: {e}"), false),
        // tailscaled half up (a timeout, a program that did not start): a
        // minute may fix it
        Err(SetupErr::Retry(e)) => failed(format!("Tailscale setup: {e}"), true),
    }
}

/// Why setup stopped early.
enum SetupErr {
    /// A step failed or Remote was turned off: trying again in a minute
    /// will not help (each step runs once per "on").
    NeedsUser(String),
    /// `tailscale` / `systemctl` did not run or answer in time.
    Retry(String),
}

impl From<String> for SetupErr {
    /// A runner error (`?` on `r.run`, `r.stream`, `status_json`).
    fn from(e: String) -> Self {
        SetupErr::Retry(e)
    }
}

fn prepare_steps(
    r: &dyn Runner,
    setup: &mut SetupState,
    ui: &mut dyn SetupUi,
    askpass: Option<&Path>,
    cancel: &(dyn Fn() -> bool + Sync),
) -> Result<Option<Outcome>, SetupErr> {
    let user = setup.user.clone();
    let manage = format!("let {user} run Tailscale and its Serve without sudo");
    let login_step = "open a Tailscale login page in your browser if needed".to_string();
    let mut asked: Option<bool> = None;
    let mut consent = |setup: &mut SetupState, ui: &mut dyn SetupUi, steps: Vec<String>| -> bool {
        if let Some(a) = asked {
            return a;
        }
        if let Some(a) = setup.agreed {
            return a; // a yes holds until a fresh "on"; a no too
        }
        let ok = ui.consent(&steps);
        asked = Some(ok);
        setup.agreed = Some(ok);
        ok
    };
    let step = |setup: &mut SetupState, ui: &mut dyn SetupUi, name: &str, text: &str, cmd: Vec<String>, wait: Duration| {
        if cancel() {
            return Err(SetupErr::NeedsUser("Remote was turned off".to_string()));
        }
        if setup.steps_done.contains(name) {
            // it ran and did not fix it: once more will not either
            return Err(SetupErr::NeedsUser(format!("{} did not help", text.trim_end_matches('…'))));
        }
        setup.steps_done.insert(name.to_string());
        ui.progress(text);
        // a refused password or a failed step needs the user
        sudo(r, &cmd, wait, None, askpass).map(|_| ()).map_err(SetupErr::NeedsUser)
    };

    if r.mac() && !r.which("tailscale") {
        return Ok(Some(failed("Tailscale is not installed: run \"brew install tailscale\", or see https://tailscale.com/download/mac", false)));
    }
    if !r.which("tailscale") {
        let steps = vec![
            "install Tailscale (official script from tailscale.com: adds its apt repository)".to_string(),
            "start the Tailscale service".to_string(),
            manage.clone(),
            login_step.clone(),
        ];
        if !consent(setup, ui, steps) {
            return Ok(Some(failed("Tailscale is not installed (setup declined)", false)));
        }
        // a second try in the same "on" runs neither step again
        let ran_before = setup.steps_done.contains("install");
        let script = step(
            setup,
            ui,
            "install",
            "installing Tailscale…",
            argv(&["sh", "-c", INSTALL_SH]),
            Duration::from_secs(900),
        );
        if let (Err(SetupErr::NeedsUser(why)), false) = (&script, ran_before) {
            let why = why.clone();
            // the script stops when `apt-get update` meets any broken apt
            // source on this computer, often after it has added Tailscale's
            // own: install from that source anyway
            if !r.which("apt-get") || sudo_refused(&why) {
                return Err(SetupErr::NeedsUser(format!("Tailscale did not install: {why}")));
            }
            if let Err(SetupErr::NeedsUser(apt_why)) = step(
                setup,
                ui,
                "install-apt",
                "installing Tailscale with apt…",
                argv(&["apt-get", "install", "-y", "tailscale"]),
                Duration::from_secs(600),
            ) {
                return Err(SetupErr::NeedsUser(install_failed_text(&why, &apt_why)));
            }
        } else {
            script?;
        }
        if !r.which("tailscale") {
            return Ok(Some(failed("Tailscale did not install", false)));
        }
    }
    let (mut st, mut err) = status_json(r)?;
    if st.is_none() && r.mac() {
        return Ok(Some(failed(format!("Tailscale is not running: start it, then try again ({})", last_line(&err, "no answer")), true)));
    }
    if st.is_none() {
        let active = r
            .run(&argv(&["systemctl", "is-active", "tailscaled"]), &[], Duration::from_secs(10))?
            .stdout
            .trim()
            .to_string();
        if active == "activating" {
            return Ok(Some(failed("Tailscale is starting", true))); // e.g. just after a boot
        }
        if active != "active" {
            if !consent(setup, ui, vec!["start the Tailscale service".to_string(), manage.clone(), login_step.clone()]) {
                return Ok(Some(failed("the Tailscale service is not running (setup declined)", false)));
            }
            step(setup, ui, "start", "starting Tailscale…", argv(&["systemctl", "enable", "--now", "tailscaled"]), PASSWORD_WAIT)?;
            for _ in 0..10 {
                r.sleep(Duration::from_secs(1));
                (st, err) = status_json(r)?;
                if st.is_some() {
                    break;
                }
            }
        }
        if st.is_none() {
            // running but not answering: denied stays denied, the rest may pass soon
            let why = last_line(&err, "?");
            let denied = Regex::new(r"(?i)denied|permission").unwrap().is_match(&why);
            return Ok(Some(failed(format!("Tailscale does not answer: {why}"), !denied)));
        }
    }
    let st = st.unwrap_or(Value::Null);
    let user = user.trim();
    if user.is_empty() {
        return Ok(Some(failed("cannot determine current username for Tailscale operator", false)));
    }
    if !r.mac() && operator_of(r).as_deref() != Some(user) {
        // unknown counts as no
        if !consent(setup, ui, vec![manage.clone(), login_step.clone()]) {
            return Ok(Some(failed(format!("{user} may not run Tailscale (setup declined)"), false)));
        }
        step(
            setup,
            ui,
            "operator",
            "letting you run Tailscale…",
            vec!["tailscale".into(), "set".into(), format!("--operator={user}")],
            PASSWORD_WAIT,
        )?;
    }
    let state = st.get("BackendState").and_then(|v| v.as_str()).unwrap_or("").to_string();
    if setup.tailscale_off {
        if state != "Running" {
            // turned off in Settings: Remote does not turn it on again
            return Ok(Some(failed("Tailscale is off (turned off in Settings > Remote)", true)));
        }
        setup.tailscale_off = false; // on again some other way (the command line, a login)
        ui.tailscale_back_on();
    }
    if state == "Starting" {
        return Ok(Some(failed("Tailscale is starting", true)));
    }
    if state == "NeedsMachineAuth" {
        ui.pending(Some(("approve this computer in Tailscale", MACHINES_URL)));
        return Ok(Some(failed("this computer waits for approval in the Tailscale admin console", true)));
    }
    if state != "Running" {
        // NeedsLogin, Stopped, NoState
        if !consent(setup, ui, vec![login_step.clone()]) {
            return Ok(Some(failed("Tailscale is not logged in (setup declined)", false)));
        }
        if cancel() {
            return Ok(Some(failed("Remote was turned off", false)));
        }
        if !setup.steps_done.insert("login".to_string()) {
            return Ok(Some(failed("Tailscale login did not finish", false)));
        }
        ui.progress("log in to Tailscale in your browser…");
        // as the operator, no sudo; no flags, so it keeps this computer's settings
        let (mut opened, mut said) = (false, Vec::<String>::new());
        let code = r.stream(
            &argv(&["tailscale", "up"]),
            &[],
            LOGIN_WAIT,
            &mut |line| {
                if !line.trim().is_empty() {
                    said.push(line.trim().to_string());
                }
                if let Some(url) = first_word(line, |w| w.starts_with("https://login.tailscale.com/")) {
                    if !opened {
                        opened = true;
                        ui.pending(Some(("log in to Tailscale", url)));
                        ui.open_url(url);
                        ui.progress("log in to Tailscale in the browser page that opened");
                    }
                }
            },
            cancel,
        )?;
        if code.is_none() && !cancel() {
            // the login page was left open: the old page is no use any more
            ui.pending(None);
            return Ok(Some(failed(
                format!("nobody logged in within {} minutes. Try again to get a new login page", LOGIN_WAIT.as_secs() / 60),
                false,
            )));
        }
        if code != Some(0) {
            // its own words: e.g. it wants this computer's other settings spelled out
            return Ok(Some(failed(
                format!("Tailscale login: {}", said.last().map(String::as_str).unwrap_or("did not finish")),
                false,
            )));
        }
        let (st, _) = status_json(r)?;
        if st.as_ref().and_then(|s| s.get("BackendState")).and_then(|v| v.as_str()) != Some("Running") {
            return Ok(Some(failed("Tailscale is still not logged in", false)));
        }
        ui.pending(None); // logged in: that page is done
    }
    Ok(None)
}

/// Publish `door` (`socket_door`, or `TabitServer::open_serve_door`) at `https://<host>/` with Tailscale Serve (Python
/// `_remote_start.publish`, after prepare). Asks for the password once when
/// Tailscale serves a unix socket only for root (1.106+).
pub fn publish(r: &dyn Runner, door: &str, setup: &mut SetupState, ui: &mut dyn SetupUi, askpass: Option<&Path>) -> Outcome {
    // who may look: this login only, not everyone on the tailnet
    let owner = match status_json(r) {
        Ok((Some(st), _)) => owner(&st),
        Ok((None, _)) => None,
        Err(e) => return failed(e, true),
    };
    let Some(owner) = owner else {
        // also just after tailscaled starts: a retry in a minute
        return failed("Tailscale is not logged in here", true);
    };
    // set up already (by sudo once): nothing to send, and a newer Tailscale
    // would refuse the same setup from us
    let mut url = serve_url(r, door);
    if !url.is_empty() {
        return online(r, url, owner);
    }
    let cmd = vec!["tailscale".into(), "serve".into(), "--bg".into(), door.into()];
    let o = match r.run(&cmd, &[], Duration::from_secs(20)) {
        Ok(o) => o,
        Err(e) => return failed(e, true),
    };
    let mut out = o.both();
    if o.code.is_none() {
        // Serve not enabled for the tailnet: it prints a link and waits
        let link = first_word(&out, |w| w.contains("login.tailscale.com")).unwrap_or("").to_string();
        if link.is_empty() {
            return failed("tailscale serve did not answer", true);
        }
        ui.pending(Some(("turn on Serve for your tailnet", &link)));
        if !setup.link_opened {
            // one click in the browser; the minute retry picks it up
            setup.link_opened = true;
            ui.open_url(&link);
        }
        return failed(format!("turn on Serve in the browser page that opened ({link}): tabit looks again by itself"), true);
    }
    url = first_word(&out, |w| w.starts_with("https://")).unwrap_or("").to_string();
    let mut ok = o.ok() && !url.is_empty();
    let root = Regex::new(r"(?i)must be root").unwrap();
    if !ok && root.is_match(&out) && !setup.steps_done.contains("serve") {
        // once with the password, then tailscaled keeps it
        setup.steps_done.insert("serve".to_string());
        ui.progress("asking for your password");
        match sudo(r, &cmd, PASSWORD_WAIT, Some(SERVE_PROMPT), askpass) {
            Ok(said) => out = said.trim().to_string(),
            Err(e) => {
                return failed(format!("Tailscale needs your password once ({e}). Try again to get the password window"), false)
            }
        }
        url = first_word(&out, |w| w.starts_with("https://")).unwrap_or("").to_string();
        ok = !url.is_empty();
    }
    if ok {
        ui.pending(None);
        return online(r, url, owner);
    }
    if Regex::new(r"(?i)denied|must be root|operator").unwrap().is_match(&out) {
        // a minute changes nothing, so say it once
        return failed(last_line(&out, "tailscale serve was refused"), false);
    }
    failed(last_line(&out, "tailscale serve failed"), true)
}
