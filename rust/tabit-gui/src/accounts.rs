//! Extra Claude and Codex logins, as Python tabit keeps them
//! (tabit.py `_ai_account_add`, `_ai_account_remove`, `_ai_auth_status`,
//! `_remote_login_start`, `_remote_admin_state`).
//!
//! Each account is a folder: `<name>/bin/<prog>` is a small script that
//! points the program at the account's own config folder and links what it
//! shares with the default one. A login runs the program's own login in a
//! pty of tabit's: the page gets the link, and a code comes back through it.
//! Nothing here prints what the login program writes.

use crate::session::{ai_accounts_in, sh_quote};
use serde_json::{json, Map, Value};
use tabit_core::lang::{tr, trf};
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::FromRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Python CLAUDE_SHARED: what every Claude account shares with the default.
pub const CLAUDE_SHARED: [&str; 16] = [
    "settings.json", "settings.local.json", "CLAUDE.md", "agents", "commands", "skills", "plugins", "hooks",
    "output-styles", "keybindings.json", ".mcp.json", "projects", "file-history", "plans", "todos", "history.jsonl",
];
/// Python CLAUDE_SEED_KEYS: first-run answers a new account takes over.
pub const CLAUDE_SEED_KEYS: [&str; 4] = ["hasCompletedOnboarding", "lastOnboardingVersion", "theme", "bypassPermissionsModeAccepted"];
/// Python CODEX_SHARED.
pub const CODEX_SHARED: [&str; 10] =
    ["config.toml", "AGENTS.md", "sessions", "skills", "plugins", "packages", "prompts", "rules", "memories", "history.jsonl"];

/// Where the accounts and the default logins live (tests use a temp dir).
#[derive(Debug, Clone)]
pub struct AccountDirs {
    pub claude_accounts: PathBuf,
    pub codex_accounts: PathBuf,
    pub claude_default_dir: PathBuf,
    pub claude_default_json: PathBuf,
    pub codex_default_dir: PathBuf,
}

impl AccountDirs {
    /// Python CLAUDE_ACCOUNTS_DIR, CODEX_ACCOUNTS_DIR, CLAUDE_DEFAULT_DIR,
    /// CLAUDE_DEFAULT_JSON, CODEX_DEFAULT_DIR.
    pub fn real() -> Self {
        use tabit_server::usage::fetch;
        let share = tabit_core::config::share_dir();
        let cdir = fetch::claude_default_dir();
        let cjson = if std::env::var_os("CLAUDE_CONFIG_DIR").is_some_and(|v| !v.is_empty()) {
            cdir.join(".claude.json")
        } else {
            PathBuf::from(crate::session::expand_tilde("~/.claude.json"))
        };
        Self {
            claude_accounts: share.join("claude-accounts"),
            codex_accounts: share.join("codex-accounts"),
            claude_default_dir: cdir,
            claude_default_json: cjson,
            codex_default_dir: fetch::codex_default_dir(),
        }
    }

    pub fn root(&self, prog: &str) -> &Path {
        if prog == "codex" {
            &self.codex_accounts
        } else {
            &self.claude_accounts
        }
    }

    /// (name, cli) of each extra account of `prog`, by name.
    pub fn accounts(&self, prog: &str) -> Vec<(String, String)> {
        ai_accounts_in(self.root(prog), prog)
    }
}

/// Python `_ai_account_home`: the folder of a new account; Err for a bad
/// or taken name.
pub fn account_home(root: &Path, name: &str) -> Result<PathBuf, String> {
    let ok = (1..=24).contains(&name.chars().count()) && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if !ok || name.eq_ignore_ascii_case("default") {
        return Err("use 1-24 letters, digits, - or _".into());
    }
    let home = root.join(name);
    if fs::symlink_metadata(&home).is_ok() {
        return Err(format!("“{name}” is there already"));
    }
    Ok(home)
}

/// Python `_ai_account_wrapper`: the account's `<home>/bin/<prog>`, byte for
/// byte as Python writes it.
pub fn wrapper_script(home: &Path, prog: &str, label: &str, env: &str, cfg: &Path, default_dir: &Path, shared: &[&str]) -> String {
    let name = home.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let list: Vec<String> = shared.iter().map(|n| sh_quote(n)).collect();
    format!(
        "#!/bin/sh\n# tabit: {label} account \"{name}\". Remove it in Settings > AI.\nc={}\nh={}\nfor n in {}; do\n  [ -e \"$h/$n\" ] && [ ! -e \"$c/$n\" ] && [ ! -L \"$c/$n\" ] && ln -s \"$h/$n\" \"$c/$n\"\ndone\nexport {env}=\"$c\"\nexec {prog} \"$@\"\n",
        sh_quote(&cfg.to_string_lossy()),
        sh_quote(&default_dir.to_string_lossy()),
        list.join(" ")
    )
}

fn mkdir_private(p: &Path) -> std::io::Result<()> {
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::create_dir(p)?;
    fs::set_permissions(p, fs::Permissions::from_mode(0o700))
}

fn write_wrapper(home: &Path, prog: &str, script: &str) -> std::io::Result<String> {
    fs::create_dir_all(home.join("bin"))?;
    let cli = home.join("bin").join(prog);
    fs::write(&cli, script)?;
    fs::set_permissions(&cli, fs::Permissions::from_mode(0o755))?;
    Ok(cli.to_string_lossy().into_owned())
}

/// Python `_ai_account_add`: make a Claude or Codex account; its CLI path.
/// Logged out until it logs in once.
pub fn account_add(d: &AccountDirs, prog: &str, name: &str) -> Result<String, String> {
    let io = |e: std::io::Error| e.to_string();
    if prog == "codex" {
        let home = account_home(&d.codex_accounts, name)?;
        let cfg = home.join("home");
        mkdir_private(&cfg).map_err(io)?;
        // a default home that never ran a session has no sessions folder:
        // the account would make its own, unshared, and lose it on removal
        fs::create_dir_all(d.codex_default_dir.join("sessions")).map_err(io)?;
        let s = wrapper_script(&home, "codex", "Codex", "CODEX_HOME", &cfg, &d.codex_default_dir, &CODEX_SHARED);
        return write_wrapper(&home, "codex", &s).map_err(io);
    }
    let home = account_home(&d.claude_accounts, name)?;
    let cfg = home.join("config");
    mkdir_private(&cfg).map_err(io)?;
    let known: Value = fs::read_to_string(&d.claude_default_json).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(json!({}));
    let mut seed = Map::new();
    for k in CLAUDE_SEED_KEYS {
        if let Some(v) = known.get(k) {
            seed.insert(k.into(), v.clone());
        }
    }
    let text = serde_json::to_string_pretty(&Value::Object(seed)).unwrap_or_else(|_| "{}".into());
    fs::write(cfg.join(".claude.json"), text).map_err(io)?;
    let s = wrapper_script(&home, "claude", "Claude", "CLAUDE_CONFIG_DIR", &cfg, &d.claude_default_dir, &CLAUDE_SHARED);
    write_wrapper(&home, "claude", &s).map_err(io)
}

/// Python `_ai_account_remove`: delete an account, its login and its own
/// files. The shared ones are links: removing a link never touches what it
/// points at. A Codex account's background `codex app-server` stops first.
pub fn account_remove(d: &AccountDirs, prog: &str, name: &str) {
    if account_home(Path::new("/nonexistent-root"), name).is_err() {
        return; // not a name an account can have: never a path outside root
    }
    let home = d.root(prog).join(name);
    if prog == "codex" {
        kill_app_servers_under(&format!("{}/", home.join("home").display()));
    }
    #[cfg(target_os = "macos")]
    if prog == "claude" {
        // a Mac keeps the login in the Keychain, not in the folder
        if let Some(item) = tabit_server::usage::fetch::keychain_name(Some(&home.join("config").to_string_lossy())) {
            std::thread::spawn(move || {
                let _ = Command::new("/usr/bin/security").args(["delete-generic-password", "-s", &item]).output();
            });
        }
    }
    let _ = fs::remove_dir_all(&home);
}

/// Why account `name` may not be removed now; None when it may. `tabs`:
/// the AI tabs that use it, `notes`: it writes or tidies the notes.
pub fn remove_blocked(name: &str, tabs: &[String], notes: bool) -> Option<String> {
    if !tabs.is_empty() {
        let (it, them) = if tabs.len() == 1 { ("that tab", "it") } else { ("those tabs", "them") };
        return Some(format!("“{name}” is in use by {}. Give {it} another account first (⋯ in Tabit Chat), or close {them}.", tabs.join(", ")));
    }
    notes.then(|| format!("“{name}” works on the notes. Pick another account for the notes first."))
}

fn kill_app_servers_under(own: &str) {
    use tabit_core::procs;
    let (me, root) = (std::process::id() as i32, Path::new("/proc"));
    for pid in procs::pids(root) {
        if pid != me
            && procs::cmdline(pid).windows(10).any(|w| w == b"app-server")
            && procs::fds(root, pid).iter().any(|f| f.target.starts_with(own))
        {
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
}

/// Python `_ai_auth_status`: the login of a claude or codex CLI path, in
/// the shape of `claude auth status` (`loggedIn`, `email`, `subscriptionType`).
/// A claude.ai login also gets `login`: "ok", "expired" or "unknown", as
/// Anthropic says; Claude's own answer is only that there is a login.
pub fn auth_status(d: &AccountDirs, cli: &str) -> Value {
    use tabit_server::usage::fetch;
    if crate::ai_launch::prog_of(cli) == "codex" {
        let home = match crate::session::ai_account_of_in(&d.codex_accounts, cli) {
            Some(a) => d.codex_accounts.join(a).join("home"),
            None => d.codex_default_dir.clone(),
        };
        return fetch::codex_auth(&home);
    }
    let mut st = fetch::claude_auth(cli);
    let is = |k: &str, v: Value| st.get(k) == Some(&v);
    if is("loggedIn", json!(true)) && is("authMethod", json!("claude.ai")) {
        st["login"] = json!(fetch::claude_login(&claude_dir_of(d, cli)));
    }
    st
}

/// The folder where a Claude CLI path keeps its login.
fn claude_dir_of(d: &AccountDirs, cli: &str) -> PathBuf {
    match crate::session::ai_account_of_in(&d.claude_accounts, cli) {
        Some(a) => d.claude_accounts.join(a).join("config"),
        None => d.claude_default_dir.clone(),
    }
}

/// Python `_remote_admin_state` "accounts": each login of claude (and of
/// codex when it is installed).
pub fn accounts_state(d: &AccountDirs, with_codex: bool, auth: &dyn Fn(&str) -> Value) -> Vec<Value> {
    let mut progs = vec!["claude"];
    if with_codex {
        progs.push("codex");
    }
    let mut out = Vec::new();
    for prog in progs {
        let mut all = vec![(String::new(), prog.to_string())];
        all.extend(d.accounts(prog));
        for (name, run) in all {
            let st = auth(&run);
            let s = |k: &str| st.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
            out.push(json!({
                "cli": prog,
                "name": name,
                "loggedIn": st.get("loggedIn").and_then(|v| v.as_bool()).unwrap_or(false),
                "email": s("email"),
                "plan": s("subscriptionType"),
                "login": s("login"),
            }));
        }
    }
    out
}

/// The program that runs as the note keeper's account, once it is sure that
/// it can: installed, still there, logged in. Takes seconds for Claude.
pub fn program_of(w: &tabit_server::kb_curator::Writer) -> Result<String, String> {
    let d = AccountDirs::real();
    let Some(there) = crate::session::which(&w.cli) else {
        return Err(format!("{} is not on this computer.", w.cli));
    };
    if w.cli == "agy" {
        return tabit_server::kb_curator::agy_ready(&there).map(|()| there);
    }
    let run = if w.account.is_empty() { w.cli.clone() } else { crate::session::ai_account_cli(d.root(&w.cli), &w.cli, &w.account)? };
    let own = w.cli == "claude" && !w.account.is_empty();
    let there = if own {
        tabit_server::kb_curator::claude_ready(&run) && tabit_server::usage::fetch::claude_login(&claude_dir_of(&d, &run)) != "expired"
    } else {
        let st = auth_status(&d, &run);
        st.get("loggedIn") == Some(&json!(true)) && st.get("login") != Some(&json!("expired"))
    };
    if !there {
        return Err(format!("{} is not logged in. Log in at Settings > AI, or pick another account at Settings > Knowledge.", w.label()));
    }
    Ok(run)
}

/// The program for the daily tidy-up. It runs with all the user can do, so
/// Antigravity needs no room here; and the user's own Claude is not asked
/// whether it is logged in: the script may bring a login of its own.
pub fn tidy_program_of(w: &tabit_server::kb_curator::Writer) -> Result<String, String> {
    if w.cli == "codex" || !w.account.is_empty() {
        return program_of(w);
    }
    crate::session::which(&w.cli).ok_or_else(|| format!("{} is not on this computer.", w.cli))
}

// ---- the login from the phone ------------------------------------------

/// How long a login from the phone waits for its code (Python
/// `_REMOTE_LOGIN_S`).
const LOGIN_SECS: u64 = 900;

pub struct LoginJob {
    pub cli: String,
    pub account: String,
    pub state: String,
    pub url: String,
    pub code: String,
    pub msg: String,
    fd: i32,
    child: Option<Child>,
}

impl LoginJob {
    pub fn view(&self) -> Value {
        json!({ "cli": self.cli, "account": self.account, "state": self.state, "url": self.url, "code": self.code, "msg": self.msg })
    }
}

pub type LoginSlot = Arc<Mutex<Option<LoginJob>>>;

/// The one login the phone may run at a time.
pub fn login_slot() -> &'static LoginSlot {
    static SLOT: std::sync::OnceLock<LoginSlot> = std::sync::OnceLock::new();
    SLOT.get_or_init(|| Arc::new(Mutex::new(None)))
}

/// Drop terminal escapes and carriage returns (Python's pty reader).
pub fn strip_term(text: &str) -> String {
    let mut out = String::new();
    let mut it = text.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\r' => {}
            '\x1b' if it.peek() == Some(&'[') => {
                it.next();
                // [0-9;?]* then one letter
                while let Some(&n) = it.peek() {
                    it.next();
                    if n.is_ascii_alphabetic() {
                        break;
                    }
                    if !(n.is_ascii_digit() || n == ';' || n == '?') {
                        break;
                    }
                }
            }
            '\x1b' if it.peek() == Some(&']') => {
                for n in it.by_ref() {
                    if n == '\x07' {
                        break;
                    }
                }
            }
            c => out.push(c),
        }
    }
    out
}

/// What the login program wrote so far tells: the link, a device code
/// (codex, alone on its line), and the last plain line.
pub fn read_login_text(job: &mut LoginJob, all: &str, chunk: &str) {
    if job.url.is_empty() {
        // whole only when something follows it: it can come in pieces
        let url = all.find("https://").and_then(|i| all[i..].split_once(char::is_whitespace));
        if let Some((url, _)) = url {
            job.url = url.to_string();
            job.state = "waiting".into();
        }
    }
    if job.code.is_empty() {
        for line in all.split_inclusive('\n').filter(|l| l.ends_with('\n')) {
            let t = line.trim_end_matches('\n').trim_matches([' ', '\t']);
            if let Some((a, b)) = t.split_once('-') {
                let part = |s: &str| s.len() >= 4 && s.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());
                if part(a) && part(b) {
                    job.code = t.to_string();
                    break;
                }
            }
        }
    }
    for line in chunk.lines() {
        if !line.trim().is_empty() && !line.contains("http") && !line.contains("Paste code") {
            job.msg = line.trim().chars().take(200).collect();
        }
    }
}

/// Python `_remote_login_start`: run `<run> auth login` (claude) or
/// `<run> login --device-auth` (codex) under a pty, wide so the link is one
/// line, with no browser to open. The reader thread fills the job in.
pub fn login_start(slot: &LoginSlot, account: &str, run: &str) -> Result<(), String> {
    if let Some(old) = slot.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        if let Some(c) = old.child.as_mut() {
            if c.try_wait().ok().flatten().is_none() {
                let _ = c.kill();
            }
        }
    }
    let (mut m, mut s) = (0, 0);
    let mut ws = libc::winsize { ws_row: 50, ws_col: 2000, ws_xpixel: 0, ws_ypixel: 0 };
    if unsafe { libc::openpty(&mut m, &mut s, std::ptr::null_mut(), std::ptr::null_mut(), &mut ws) } != 0 {
        return Err("no pty for the login".into());
    }
    // the login must not hold tabit's side open: when that one closes, also
    // because tabit ends, the login gets a hang-up
    unsafe { libc::fcntl(m, libc::F_SETFD, libc::FD_CLOEXEC) };
    let prog = crate::ai_launch::prog_of(run).to_string();
    let args: &[&str] = if prog == "codex" { &["login", "--device-auth"] } else { &["auth", "login"] };
    let dup = |fd: i32| unsafe { Stdio::from(fs::File::from_raw_fd(libc::dup(fd))) };
    let mut cmd = Command::new(run);
    cmd.args(args)
        .stdin(dup(s))
        .stdout(dup(s))
        .stderr(dup(s))
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env("BROWSER", "true")
        .env("TERM", "xterm-256color");
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            libc::ioctl(0, libc::TIOCSCTTY as _, 0);
            Ok(())
        });
    }
    let child = cmd.spawn();
    unsafe { libc::close(s) };
    let child = match child {
        Ok(c) => c,
        Err(e) => {
            unsafe { libc::close(m) };
            return Err(format!("could not run {prog}: {e}"));
        }
    };
    *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(LoginJob {
        cli: prog,
        account: account.into(),
        state: "starting".into(),
        url: String::new(),
        code: String::new(),
        msg: String::new(),
        fd: m,
        child: Some(child),
    });
    let slot = Arc::clone(slot);
    std::thread::spawn(move || login_read(&slot, m));
    Ok(())
}

fn login_read(slot: &LoginSlot, fd: i32) {
    let end = Instant::now() + Duration::from_secs(LOGIN_SECS);
    let (mut raw, mut all) = (Vec::new(), String::new());
    while Instant::now() < end {
        let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        let n = unsafe { libc::poll(&mut pfd, 1, 500) };
        if n <= 0 {
            let gone = slot
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_mut()
                .filter(|j| j.fd == fd)
                .and_then(|j| j.child.as_mut())
                .is_none_or(|c| c.try_wait().ok().flatten().is_some());
            if gone {
                break;
            }
            continue;
        }
        let mut buf = [0u8; 4096];
        let got = unsafe { libc::read(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
        if got <= 0 {
            break; // the program closed the pty
        }
        // from the start each time: a read can end inside a terminal escape
        raw.extend_from_slice(&buf[..got as usize]);
        let text = strip_term(&String::from_utf8_lossy(&raw));
        let new = text.strip_prefix(all.as_str()).unwrap_or(&text).to_string();
        all = text;
        if let Some(j) = slot.lock().unwrap_or_else(|e| e.into_inner()).as_mut().filter(|j| j.fd == fd) {
            read_login_text(j, &all, &new);
        }
    }
    let mut g = slot.lock().unwrap_or_else(|e| e.into_inner());
    let Some(j) = g.as_mut().filter(|j| j.fd == fd) else {
        unsafe { libc::close(fd) };
        return;
    };
    let ok = j.child.as_mut().is_some_and(|c| {
        if c.try_wait().ok().flatten().is_none() {
            let _ = c.kill();
        }
        c.wait().is_ok_and(|st| st.success())
    });
    unsafe { libc::close(fd) };
    j.fd = -1;
    j.child = None;
    j.state = if ok { "done" } else { "failed" }.into();
    if !ok && j.msg.is_empty() {
        j.msg = "the login stopped".into();
    }
}

/// Python `_remote_admin_login_code`: type the code from the login page
/// into the waiting login.
pub fn login_code(slot: &LoginSlot, code: Option<&Value>) -> (u16, Value) {
    let mut g = slot.lock().unwrap_or_else(|e| e.into_inner());
    let Some(job) = g.as_mut().filter(|j| j.state == "waiting" && j.fd >= 0) else {
        return (409, json!({ "error": "no login is waiting for a code" }));
    };
    let code = code.and_then(|c| c.as_str()).unwrap_or("");
    let t = code.trim();
    if t.is_empty() || code.chars().count() > 500 || t.chars().any(char::is_control) {
        return (400, json!({ "error": "paste the code from the login page" }));
    }
    job.msg = "checking the code…".into();
    let mut f = unsafe { fs::File::from_raw_fd(libc::dup(job.fd)) };
    let _ = f.write_all(format!("{t}\r").as_bytes());
    (200, json!({ "ok": true }))
}

/// The remote admin ops that need no window (Python `_remote_admin`:
/// account-add, login-start, login-code). None: not one of them.
pub fn admin_op(d: &AccountDirs, slot: &LoginSlot, op: &str, body: &Value) -> Option<(u16, Value)> {
    let prog = if body.get("cli").and_then(|v| v.as_str()) == Some("codex") { "codex" } else { "claude" };
    let who = if prog == "codex" { "Codex" } else { "Claude" };
    if matches!(op, "account-add" | "login-start") && body.get("name").is_some_and(|n| !n.is_string()) {
        return Some((400, json!({ "error": "name is text" })));
    }
    let name = body.get("name").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    Some(match op {
        "account-add" => match account_add(d, prog, &name) {
            Ok(run) => match login_start(slot, &name, &run) {
                Ok(()) => (200, json!({ "ok": true })),
                Err(e) => (500, json!({ "error": e })),
            },
            Err(e) => (400, json!({ "error": e })),
        },
        "login-start" => {
            let raw = body.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let run = if raw.is_empty() { Some(prog.to_string()) } else { d.accounts(prog).into_iter().find(|(n, _)| n == raw).map(|(_, c)| c) };
            let Some(run) = run else {
                return Some((400, json!({ "error": format!("no {who} account “{raw}”") })));
            };
            match login_start(slot, raw, &run) {
                Ok(()) => (200, json!({ "ok": true })),
                Err(e) => (500, json!({ "error": e })),
            }
        }
        "login-code" => login_code(slot, body.get("code")),
        _ => return None,
    })
}

/// The command of a desktop login tab (Python Settings `acct_login`): the
/// program's own login, then a shell.
pub fn login_tab_argv(run: &str) -> Vec<String> {
    let sub = if crate::ai_launch::prog_of(run) == "codex" { "login" } else { "auth login" };
    vec!["/bin/sh".into(), "-c".into(), format!("{} {sub}; exec \"${{SHELL:-sh}}\"", sh_quote(run))]
}

// ---- Settings > AI: the accounts list (desktop) ---------------------------

/// What a desktop Settings row shows of one login.
pub fn account_row_text(prog: &str, name: &str, st: &Value, many_progs: bool) -> String {
    let who = if st.get("loggedIn").and_then(|v| v.as_bool()).unwrap_or(false) {
        let email = st.get("email").and_then(|v| v.as_str()).filter(|e| !e.is_empty()).unwrap_or(tr("logged in"));
        let mut who = match st.get("subscriptionType").and_then(|v| v.as_str()).filter(|p| !p.is_empty()) {
            Some(plan) => format!("{email} · {plan}"),
            None => email.to_string(),
        };
        match st.get("login").and_then(|v| v.as_str()) {
            Some("expired") => who += &format!(" · {}", tr("login expired")),
            Some("unknown") => who += &format!(" · {}", tr("not checked")),
            _ => {}
        }
        who
    } else {
        tr("not logged in").to_string()
    };
    let tag = if many_progs { format!("{} · ", capitalize(prog)) } else { String::new() };
    format!("{tag}{} — {who}", if name.is_empty() { tr("Default") } else { name })
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// The accounts part of Settings > AI (Python Settings `acct_*`): each
/// Claude (and Codex) login with Log in and Remove, and Add. Logins are
/// checked on a thread of their own; a login runs in a tab.
/// One login as the Settings list shows it: (prog, name, cli, auth status).
type Login = (String, String, String, Value);
/// A refresh the rows' buttons can run once it exists.
type LateFn = std::rc::Rc<std::cell::RefCell<Option<std::rc::Rc<dyn Fn()>>>>;

pub fn accounts_box(dialog: *mut libc::c_void) -> *mut libc::c_void {
    use tabit_vte::events::{connect_void, timeout_add};
    use tabit_vte::gtk::{
        container_clear, cstr, g_object_ref, g_object_unref, gtk_box_new, gtk_box_pack_start, gtk_button_new_with_label, gtk_combo_box_get_active_id,
        gtk_combo_box_set_active_id, gtk_combo_box_text_append, gtk_combo_box_text_new, gtk_entry_get_text, gtk_entry_new,
        gtk_entry_set_placeholder_text, gtk_entry_set_text, gtk_label_new, gtk_label_set_ellipsize, gtk_label_set_text, gtk_label_set_xalign,
        gtk_widget_set_tooltip_text, gtk_widget_show_all, ptr_to_string, GTK_ORIENTATION_HORIZONTAL, GTK_ORIENTATION_VERTICAL,
    };
    type W = *mut libc::c_void;
    let progs: Vec<&'static str> = if crate::session::which("codex").is_some() { vec!["claude", "codex"] } else { vec!["claude"] };
    let many = progs.len() > 1;
    let label = |t: &str| -> W {
        let l = unsafe { gtk_label_new(cstr(t).as_ptr()) };
        unsafe { gtk_label_set_xalign(l, 0.0) };
        l
    };
    let outer = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, 4) };
    let head = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6) };
    let title = label(if many { tr("AI accounts") } else { tr("Claude accounts") });
    let again = crate::ui_util::flat_icon_button("view-refresh-symbolic", tr("Check the logins again"));
    let rows = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, 4) };
    let add_row = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6) };
    let prog_cb = unsafe { gtk_combo_box_text_new() };
    let new_name = unsafe { gtk_entry_new() };
    let add = unsafe { gtk_button_new_with_label(cstr(tr("Add")).as_ptr()) };
    // Python: a dim note that wraps (an unwrapped one widened Settings)
    let msg = crate::ui_util::hint_label("");
    unsafe {
        crate::ui_util::ffi::gtk_label_set_line_wrap(msg, 1);
        crate::ui_util::ffi::gtk_widget_set_margin_top(outer, 8);
        gtk_widget_set_tooltip_text(
            title,
            cstr(tr("Each account logs in on its own, and +AI picks one per tab. They share settings, instructions, skills and the session list, so a session can go on under another account.")).as_ptr(),
        );
        gtk_box_pack_start(head, title, 1, 1, 0);
        gtk_box_pack_start(head, again, 0, 0, 0);
        for p in &progs {
            gtk_combo_box_text_append(prog_cb, cstr(p).as_ptr(), cstr(&capitalize(p)).as_ptr());
        }
        gtk_combo_box_set_active_id(prog_cb, cstr("claude").as_ptr());
        if many {
            gtk_box_pack_start(add_row, prog_cb, 0, 0, 0);
        }
        gtk_entry_set_placeholder_text(new_name, cstr(tr("new account name, e.g. work")).as_ptr());
        gtk_box_pack_start(add_row, new_name, 1, 1, 0);
        gtk_box_pack_start(add_row, add, 0, 0, 0);
        for w in [head, rows, add_row, msg] {
            gtk_box_pack_start(outer, w, 0, 0, 0);
        }
    }
    let login = move |run: &str, name: &str| {
        // in a tab: the browser page opens from there, and a code, if the
        // program asks for one, is typed there
        crate::app::TabitApp::open_login_tab(run, name);
        let text = trf(format!(
            "A tab to log in to “{name}” is open. Close Settings, finish there (a browser page, maybe a code to paste), then reopen Settings to see it."
        ));
        unsafe { gtk_label_set_text(msg, cstr(&text).as_ptr()) };
    };
    let refresh: LateFn = std::rc::Rc::new(std::cell::RefCell::new(None));
    let fill = {
        let refresh = std::rc::Rc::clone(&refresh);
        move |found: Vec<Login>| {
            container_clear(rows);
            for (prog, name, run, st) in found {
                let r = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6) };
                unsafe { crate::ui_util::ffi::gtk_widget_set_margin_start(r, 12) };
                let l = label(&account_row_text(&prog, &name, &st, many));
                unsafe {
                    gtk_label_set_ellipsize(l, 3);
                    gtk_box_pack_start(r, l, 1, 1, 0);
                }
                // always there: whether a login still works cannot always be checked
                let again = st.get("loggedIn").and_then(|v| v.as_bool()).unwrap_or(false);
                let b = unsafe { gtk_button_new_with_label(cstr(if again { tr("Log in again") } else { tr("Log in") }).as_ptr()) };
                let shown = if name.is_empty() { tr("Default").to_string() } else { name.clone() };
                let run2 = run.clone();
                connect_void(b, "clicked", move || login(&run2, &shown));
                unsafe { gtk_box_pack_start(r, b, 0, 0, 0) };
                if !name.is_empty() {
                    let b = crate::ui_util::flat_icon_button("user-trash-symbolic", tr("Remove this account"));
                    unsafe { tabit_vte::gtk::gtk_widget_set_can_focus(b, 1) };
                    let (p2, n2, run2, rf) = (prog.clone(), name.clone(), run.clone(), std::rc::Rc::clone(&refresh));
                    connect_void(b, "clicked", move || {
                        // a tab on it would lose its login under its feet
                        let why = match crate::app::TabitApp::account_users_now(&run2, &format!("{p2}:{n2}")) {
                            Some((tabs, notes)) => remove_blocked(&n2, &tabs, notes),
                            None => Some(tr("tabit is busy: try again.").to_string()),
                        };
                        if let Some(t) = why {
                            unsafe { gtk_label_set_text(msg, cstr(&trf(&t)).as_ptr()) };
                            return;
                        }
                        let q = trf(format!("Remove {} account “{n2}”?", capitalize(&p2)));
                        let detail = tr("This computer forgets its login. Sessions and settings stay: they are shared.");
                        if confirm_dialog(dialog, &q, detail) {
                            account_remove(&AccountDirs::real(), &p2, &n2);
                            let f = rf.borrow().clone();
                            if let Some(f) = f {
                                f();
                            }
                        }
                    });
                    unsafe { gtk_box_pack_start(r, b, 0, 0, 0) };
                }
                unsafe { gtk_box_pack_start(rows, r, 0, 0, 0) };
            }
            unsafe { gtk_widget_show_all(rows) };
        }
    };
    let fill = std::rc::Rc::new(fill);
    // false once the list is gone (Settings closed): a check still running
    // then fills nothing
    let alive = std::rc::Rc::new(std::cell::Cell::new(true));
    {
        let a = std::rc::Rc::clone(&alive);
        connect_void(rows, "destroy", move || a.set(false));
    }
    let do_refresh: std::rc::Rc<dyn Fn()> = {
        let progs = progs.clone();
        std::rc::Rc::new(move || {
            let got: Arc<Mutex<Option<Vec<Login>>>> = Arc::new(Mutex::new(None));
            let (g2, progs) = (Arc::clone(&got), progs.clone());
            std::thread::spawn(move || {
                let d = AccountDirs::real();
                let mut found = Vec::new();
                for prog in progs {
                    let mut all = vec![(String::new(), prog.to_string())];
                    all.extend(d.accounts(prog));
                    for (name, run) in all {
                        let st = auth_status(&d, &run);
                        found.push((prog.to_string(), name, run, st));
                    }
                }
                *g2.lock().unwrap_or_else(|e| e.into_inner()) = Some(found);
            });
            unsafe { g_object_ref(rows) };
            let (fill, alive) = (std::rc::Rc::clone(&fill), std::rc::Rc::clone(&alive));
            timeout_add(150, move || {
                if !alive.get() {
                    unsafe { g_object_unref(rows) };
                    return false;
                }
                let Some(found) = got.lock().unwrap_or_else(|e| e.into_inner()).take() else {
                    return true;
                };
                fill(found);
                unsafe { g_object_unref(rows) };
                false
            });
        })
    };
    *refresh.borrow_mut() = Some(std::rc::Rc::clone(&do_refresh));
    {
        let f = std::rc::Rc::clone(&do_refresh);
        connect_void(again, "clicked", move || f());
    }
    let on_add = {
        let f = std::rc::Rc::clone(&do_refresh);
        move || {
            let name = unsafe { ptr_to_string(gtk_entry_get_text(new_name)) }.trim().to_string();
            let prog = unsafe { ptr_to_string(gtk_combo_box_get_active_id(prog_cb)) };
            let prog = if prog == "codex" { "codex" } else { "claude" };
            match account_add(&AccountDirs::real(), prog, &name) {
                Err(e) => unsafe { gtk_label_set_text(msg, cstr(&trf(format!("Not added: {e}"))).as_ptr()) },
                Ok(run) => {
                    unsafe { gtk_entry_set_text(new_name, cstr("").as_ptr()) };
                    f();
                    login(&run, &name);
                }
            }
        }
    };
    let on_add = std::rc::Rc::new(on_add);
    for (w, sig) in [(add, "clicked"), (new_name, "activate")] {
        let f = std::rc::Rc::clone(&on_add);
        connect_void(w, sig, move || f());
    }
    do_refresh();
    outer
}

/// A question with Cancel and Remove; true on Remove.
fn confirm_dialog(parent: *mut libc::c_void, text: &str, detail: &str) -> bool {
    use tabit_vte::gtk::{
        cstr, gtk_dialog_add_button, gtk_dialog_run, gtk_dialog_set_default_response, gtk_message_dialog_format_secondary_text,
        gtk_message_dialog_new, gtk_widget_destroy, GTK_BUTTONS_NONE, GTK_DIALOG_MODAL, GTK_MESSAGE_QUESTION, GTK_RESPONSE_CANCEL, GTK_RESPONSE_OK,
    };
    let fmt = cstr("%s");
    unsafe {
        let d = gtk_message_dialog_new(parent, GTK_DIALOG_MODAL, GTK_MESSAGE_QUESTION, GTK_BUTTONS_NONE, fmt.as_ptr(), cstr(text).as_ptr());
        if d.is_null() {
            return false;
        }
        gtk_message_dialog_format_secondary_text(d, fmt.as_ptr(), cstr(detail).as_ptr());
        gtk_dialog_add_button(d, cstr(tr("Cancel")).as_ptr(), GTK_RESPONSE_CANCEL);
        gtk_dialog_add_button(d, cstr(tr("Remove")).as_ptr(), GTK_RESPONSE_OK);
        gtk_dialog_set_default_response(d, GTK_RESPONSE_CANCEL);
        let go = gtk_dialog_run(d) == GTK_RESPONSE_OK;
        gtk_widget_destroy(d);
        go
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dirs() -> (PathBuf, AccountDirs) {
        let root = std::env::temp_dir().join(format!("tabit-acct-{}", crate::ai_launch::uuid4()));
        fs::create_dir_all(root.join("claude-default")).unwrap();
        fs::write(root.join("claude.json"), r#"{"theme":"dark","oauthAccount":{"x":1},"hasCompletedOnboarding":true}"#).unwrap();
        let d = AccountDirs {
            claude_accounts: root.join("claude-accounts"),
            codex_accounts: root.join("codex-accounts"),
            claude_default_dir: root.join("claude-default"),
            claude_default_json: root.join("claude.json"),
            codex_default_dir: root.join("codex-default"),
        };
        (root, d)
    }

    #[test]
    fn add_and_remove_accounts_like_python() {
        let (root, d) = dirs();
        let cli = account_add(&d, "claude", "work").unwrap();
        assert_eq!(cli, d.claude_accounts.join("work/bin/claude").to_string_lossy());
        let seed: Value = serde_json::from_str(&fs::read_to_string(d.claude_accounts.join("work/config/.claude.json")).unwrap()).unwrap();
        assert_eq!(seed, json!({"theme": "dark", "hasCompletedOnboarding": true}), "never the login");
        let mode = fs::metadata(d.claude_accounts.join("work/config")).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        let script = fs::read_to_string(&cli).unwrap();
        let cfg = d.claude_accounts.join("work/config");
        assert_eq!(
            script,
            format!(
                "#!/bin/sh\n# tabit: Claude account \"work\". Remove it in Settings > AI.\nc={}\nh={}\nfor n in settings.json settings.local.json CLAUDE.md agents commands skills plugins hooks output-styles keybindings.json .mcp.json projects file-history plans todos history.jsonl; do\n  [ -e \"$h/$n\" ] && [ ! -e \"$c/$n\" ] && [ ! -L \"$c/$n\" ] && ln -s \"$h/$n\" \"$c/$n\"\ndone\nexport CLAUDE_CONFIG_DIR=\"$c\"\nexec claude \"$@\"\n",
                cfg.display(),
                d.claude_default_dir.display()
            )
        );
        assert_eq!(d.accounts("claude"), [("work".to_string(), cli.clone())]);
        assert_eq!(account_add(&d, "claude", "work").unwrap_err(), "“work” is there already");
        assert_eq!(account_add(&d, "claude", "Default").unwrap_err(), "use 1-24 letters, digits, - or _");
        assert!(account_add(&d, "claude", "a/b").is_err());
        let cx = account_add(&d, "codex", "w2").unwrap();
        assert!(d.codex_default_dir.join("sessions").is_dir());
        assert!(fs::read_to_string(&cx).unwrap().contains("export CODEX_HOME=\"$c\"\nexec codex \"$@\"\n"));
        // a shared link goes with the account, never what it points at
        fs::write(d.claude_default_dir.join("CLAUDE.md"), "keep").unwrap();
        std::os::unix::fs::symlink(d.claude_default_dir.join("CLAUDE.md"), cfg.join("CLAUDE.md")).unwrap();
        account_remove(&d, "claude", "..");
        assert!(d.claude_accounts.is_dir());
        account_remove(&d, "claude", "work");
        assert!(!d.claude_accounts.join("work").exists());
        assert_eq!(fs::read_to_string(d.claude_default_dir.join("CLAUDE.md")).unwrap(), "keep");
        account_remove(&d, "codex", "w2");
        assert!(d.codex_accounts.join("w2").symlink_metadata().is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn state_lists_each_login() {
        let (root, d) = dirs();
        account_add(&d, "claude", "work").unwrap();
        let auth = |cli: &str| if cli.ends_with("/work/bin/claude") { json!({"loggedIn": true, "email": "a@b", "subscriptionType": "max", "login": "expired"}) } else { json!({}) };
        let st = accounts_state(&d, false, &auth);
        assert_eq!(
            st,
            [
                json!({"cli": "claude", "name": "", "loggedIn": false, "email": "", "plan": "", "login": ""}),
                json!({"cli": "claude", "name": "work", "loggedIn": true, "email": "a@b", "plan": "max", "login": "expired"}),
            ]
        );
        assert_eq!(accounts_state(&d, true, &auth).len(), 3);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn login_text_gives_link_code_and_message() {
        assert_eq!(strip_term("\x1b[1;32mhi\x1b[0m\r\n\x1b]0;title\x07x"), "hi\nx");
        let mut j = LoginJob { cli: "codex".into(), account: "".into(), state: "starting".into(), url: "".into(), code: "".into(), msg: "".into(), fd: -1, child: None };
        read_login_text(&mut j, "Open https://auth.exam", "Open https://auth.exam");
        assert_eq!((j.url.as_str(), j.state.as_str()), ("", "starting"), "half a link is no link");
        let text = "Open https://auth.example/device?x=1 in a browser\n   ABCD-12345  \nWaiting for you\n";
        read_login_text(&mut j, text, text);
        assert_eq!((j.url.as_str(), j.code.as_str(), j.state.as_str(), j.msg.as_str()), ("https://auth.example/device?x=1", "ABCD-12345", "waiting", "Waiting for you"));
        assert_eq!(login_tab_argv("/a/b/codex")[2], "/a/b/codex login; exec \"${SHELL:-sh}\"");
        assert_eq!(login_tab_argv("claude")[2], "claude auth login; exec \"${SHELL:-sh}\"");
        let st = json!({"loggedIn": true, "email": "a@b", "subscriptionType": "pro"});
        assert_eq!(account_row_text("codex", "w", &st, true), "Codex · w — a@b · pro");
        assert_eq!(account_row_text("claude", "", &json!({}), false), "Default — not logged in");
        for (login, end) in [("ok", ""), ("expired", " · login expired"), ("unknown", " · not checked")] {
            let st = json!({"loggedIn": true, "email": "a@b", "subscriptionType": "pro", "login": login});
            assert_eq!(account_row_text("claude", "", &st, false), format!("Default — a@b · pro{end}"));
        }
    }

    /// The whole phone login with a fake claude: the link reaches the job,
    /// the code goes back through the pty, and the job ends done.
    #[test]
    fn phone_login_runs_under_a_pty() {
        let (root, d) = dirs();
        let fake = root.join("bin/claude");
        fs::create_dir_all(fake.parent().unwrap()).unwrap();
        fs::write(&fake, "#!/bin/sh\n[ \"$1 $2\" = 'auth login' ] || exit 3\n[ -t 0 ] || exit 4\nprintf '\\033]8;;https://claude.example/oa'\nsleep 0.3\nprintf 'uth?code=1\\007https://claude.example/oa'\nsleep 0.3\nprintf 'uth?code=1\\033]8;;\\007\\n'\nprintf 'Paste code here: '\nread c\n[ \"$c\" = 'ok-123' ] && echo 'Login successful' && exit 0\nexit 5\n").unwrap();
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
        let slot: LoginSlot = Arc::new(Mutex::new(None));
        assert_eq!(login_code(&slot, Some(&json!("x"))).0, 409);
        login_start(&slot, "", &fake.to_string_lossy()).unwrap();
        let wait = |want: &str| {
            for _ in 0..200 {
                if slot.lock().unwrap().as_ref().is_some_and(|j| j.state == want) {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            false
        };
        assert!(wait("waiting"));
        // tabit's end closes its side of the pty: that must end the login too
        let pid = slot.lock().unwrap().as_ref().unwrap().child.as_ref().unwrap().id() as i32;
        let fds = tabit_core::procs::fds(Path::new("/proc"), pid);
        assert!(!fds.iter().any(|f| f.target.contains("ptmx")), "the login holds tabit's side open: {fds:?}");
        assert_eq!(unsafe { libc::getsid(pid) }, pid);
        let tty = Command::new("ps").args(["-o", "tty=", "-p", &pid.to_string()]).output().unwrap().stdout;
        assert!(!String::from_utf8_lossy(&tty).trim().starts_with('?'), "the pty is not its terminal: no hang-up reaches it");
        assert_eq!(slot.lock().unwrap().as_ref().unwrap().view()["url"], "https://claude.example/oauth?code=1");
        assert_eq!(login_code(&slot, Some(&json!("  "))).0, 400);
        assert_eq!(login_code(&slot, Some(&json!(" ok-123 "))).0, 200);
        assert!(wait("done"), "{:?}", slot.lock().unwrap().as_ref().map(|j| j.view()));
        assert_eq!(slot.lock().unwrap().as_ref().unwrap().view()["msg"], "Login successful");
        // the admin ops: names checked before anything runs
        assert_eq!(admin_op(&d, &slot, "login-start", &json!({"name": 3})).unwrap().0, 400);
        assert_eq!(admin_op(&d, &slot, "login-start", &json!({"name": "nobody"})).unwrap(), (400, json!({"error": "no Claude account “nobody”"})));
        assert_eq!(admin_op(&d, &slot, "account-add", &json!({"cli": "codex", "name": "bad name"})).unwrap().0, 400);
        // removing: a tab or the notes that use it say no
        let tabs = |n: &[&str]| n.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(remove_blocked("work", &[], false).is_none());
        assert_eq!(remove_blocked("work", &tabs(&["api"]), true).unwrap(), "“work” is in use by api. Give that tab another account first (⋯ in Tabit Chat), or close it.");
        assert!(remove_blocked("work", &tabs(&["api", "web"]), false).unwrap().contains("in use by api, web. Give those tabs"));
        assert!(remove_blocked("work", &[], true).unwrap().contains("works on the notes"));
        assert!(admin_op(&d, &slot, "state", &json!({})).is_none());
        let _ = fs::remove_dir_all(&root);
    }
}
