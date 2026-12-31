//! Serial consoles (Python `_on_add_serial`, `_serial_spec`,
//! `_serial_argv`, `_device_tab_name`, `_ensure_screen_sh`) and the
//! phone's `GET /api/new-options` answer (`_remote_new_options`).

use crate::app::TabitApp;
use crate::session::{detect_serial_ports, expand_tilde, has_ssh_tool, shlex_split, SavedTab};
use libc::{c_char, c_void};
use serde_json::{json, Map, Value};
use std::cell::RefCell;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use tabit_core::lang::{tr, trf};
use tabit_vte::events::connect_void;
use tabit_vte::gtk::{
    add_class, container_clear, cstr, gtk_bin_get_child, gtk_box_new, gtk_box_pack_start, gtk_button_new_with_label,
    gtk_combo_box_text_append, gtk_combo_box_text_new, gtk_container_add, gtk_dialog_get_content_area,
    gtk_dialog_new, gtk_dialog_response, gtk_dialog_run, gtk_entry_get_text, gtk_entry_new,
    gtk_entry_set_activates_default, gtk_entry_set_placeholder_text, gtk_entry_set_text, gtk_label_new,
    gtk_label_set_text, gtk_label_set_xalign, gtk_widget_destroy, gtk_widget_set_no_show_all,
    gtk_widget_set_visible, gtk_widget_show_all, gtk_window_set_modal, gtk_label_set_ellipsize,
    gtk_widget_set_hexpand, gtk_widget_set_halign,
    gtk_window_set_position, gtk_window_set_title, gtk_window_set_transient_for, ptr_to_string,
    GTK_ORIENTATION_HORIZONTAL, GTK_ORIENTATION_VERTICAL, GTK_RESPONSE_CANCEL, GTK_RESPONSE_OK,
    GTK_WIN_POS_CENTER_ON_PARENT,
};

extern "C" {
    fn gtk_combo_box_text_new_with_entry() -> *mut c_void;
    fn gtk_combo_box_text_get_active_text(combo: *mut c_void) -> *mut c_char;
    fn gtk_combo_box_set_active(combo: *mut c_void, index: libc::c_int);
    fn g_free(p: *mut c_void);
}

/// Bundled screen.sh, kept verbatim from Python's `SCREEN_SH`.
pub const SCREEN_SH: &str = include_str!("screen.sh");
pub const DEFAULT_BAUD: &str = "115200";
pub const SERIAL_BACKENDS: [&str; 5] = ["screen", "kermit", "picocom", "ssh", "telnet"];
/// These target a host, not a /dev device.
pub const SERIAL_NET_BACKENDS: [&str; 2] = ["ssh", "telnet"];
pub const CONNECT_DEVICE_TYPES: [&str; 4] = ["auto", "ap", "gateway", "camera"];

/// The tools that are on this computer, in the list's order: one that is not
/// would open a tab with nothing in it.
pub fn tools_here(has: impl Fn(&str) -> bool) -> Vec<&'static str> {
    SERIAL_BACKENDS.into_iter().filter(|t| has(t)).collect()
}

/// The package that brings a tool. On a Mac screen and ssh are always there,
/// and Homebrew's kermit is no longer looked after: nothing to suggest.
fn tool_package(tool: &str, mac: bool) -> Option<&'static str> {
    match (tool, mac) {
        ("picocom", _) => Some("picocom"),
        ("telnet", _) => Some("telnet"),
        ("screen", false) => Some("screen"),
        ("kermit", false) => Some("ckermit"),
        ("ssh", false) => Some("openssh-client"),
        _ => None,
    }
}

/// Which of `tools` are missing and how to add them, in one line; "" when
/// there is nothing to say.
pub fn tools_missing(tools: &[&str], has: impl Fn(&str) -> bool, mac: bool) -> String {
    let (names, packs): (Vec<&str>, Vec<&str>) =
        tools.iter().filter(|t| !has(t)).filter_map(|t| Some((*t, tool_package(t, mac)?))).unzip();
    if names.is_empty() {
        return String::new();
    }
    let with = if mac { "brew install" } else { "sudo apt install" };
    format!("Not installed: {}. To add: {with} {}", names.join(", "), packs.join(" "))
}

const ON_A_MAC: bool = cfg!(target_os = "macos");

fn is_here(tool: &str) -> bool {
    crate::session::which(tool).is_some()
}

/// Why a tab's program did not start, for the tab to say.
pub fn start_failed_text(prog: &str, installed: bool, err: &str) -> String {
    let name = prog.rsplit('/').next().unwrap_or(prog);
    if installed {
        return format!("could not start {name}: {err}");
    }
    let add = tools_missing(&[name], |_| false, ON_A_MAC);
    match add.split_once(". ") {
        Some((_, how)) => format!("{name} is not installed. {how}"),
        None => format!("{name} is not installed."),
    }
}

pub fn screen_sh_path(cfg_dir: &Path) -> PathBuf {
    cfg_dir.join("screen.sh")
}

fn kermrc() -> PathBuf {
    PathBuf::from(expand_tilde("~/senaoenv/kermrc"))
}

/// Python `_ensure_screen_sh`: write the bundled screen.sh so the
/// "screen" tool works without ~/.local/bin; rewrite only when changed.
pub fn ensure_screen_sh(path: &Path) {
    if fs::read_to_string(path).ok().as_deref() == Some(SCREEN_SH) {
        return;
    }
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    if fs::write(path, SCREEN_SH).is_ok() {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o755));
    }
}

/// Python `_serial_argv`.
pub fn serial_argv(backend: &str, dev: &str, rate: &str, port: &str, screen_sh: &Path, kermrc: &Path) -> Vec<String> {
    let s = |x: &str| x.to_string();
    match backend {
        "ssh" | "telnet" => {
            // host, or "user@host [args]"
            let parts = shlex_split(dev).unwrap_or_else(|| dev.split_whitespace().map(s).collect());
            if backend == "ssh" {
                let mut v = vec![s("ssh")];
                if !port.is_empty() {
                    v.extend([s("-p"), s(port)]);
                }
                v.extend(parts);
                v
            } else {
                let mut v = vec![s("telnet")];
                v.extend(parts);
                if !port.is_empty() {
                    v.push(s(port));
                }
                v
            }
        }
        "screen" => vec![screen_sh.to_string_lossy().into_owned(), s(dev), s(rate)],
        "kermit" => {
            let mut v = vec![s("kermit"), s("-l"), s(dev), s("-b"), s(rate)];
            if kermrc.is_file() {
                v.extend([s("-y"), kermrc.to_string_lossy().into_owned()]);
            }
            v.extend([s("-c"), s("-E")]);
            v
        }
        _ => vec![s("picocom"), s("-b"), s(rate), s(dev)],
    }
}

/// Label, argv, icon and sub line of one serial tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SerialSpec {
    pub label: String,
    pub argv: Vec<String>,
    pub icon: String,
    pub sub: String,
}

impl SerialSpec {
    pub fn into_saved(self) -> SavedTab {
        SavedTab {
            label: self.label,
            sub: self.sub,
            icon: self.icon,
            argv: self.argv,
            cwd: "~".into(),
            color: None,
            asleep: false,
            preview: false,
            ai_sessions: None,
            tg: None,
            hunt: false,
            track_cwd: false,
            extra: Map::new(),
        }
    }
}

/// Python `_serial_spec`. The error is a message for the user.
pub fn serial_spec(tool: &str, target: &str, rate: &str, screen_sh: &Path, kermrc: &Path) -> Result<SerialSpec, String> {
    if !SERIAL_BACKENDS.contains(&tool) {
        return Err("pick a serial tool".into());
    }
    let (target, rate) = (target.trim(), rate.trim());
    if target.chars().count() > 500
        || rate.chars().count() > 40
        || target.contains('\n')
        || rate.contains('\n')
        || target.contains('\0')
        || rate.contains('\0')
    {
        return Err("that value is too long".into());
    }
    if SERIAL_NET_BACKENDS.contains(&tool) {
        if target.is_empty() {
            return Err("give a host".into());
        }
        let label = target.split_whitespace().next().unwrap_or(target).to_string();
        let sub = if rate.is_empty() { tool.to_string() } else { format!("{tool}:{rate}") };
        return Ok(SerialSpec {
            label,
            argv: serial_argv(tool, target, "", rate, screen_sh, kermrc),
            icon: "network-transmit-receive-symbolic".into(),
            sub,
        });
    }
    if target.is_empty() {
        return Err("give a device path".into());
    }
    let baud = if rate.is_empty() { DEFAULT_BAUD } else { rate };
    let label = Path::new(target)
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(target)
        .to_string();
    let sub = if tool != "screen" { format!("{tool}:{baud}") } else { baud.to_string() };
    Ok(SerialSpec {
        label,
        argv: serial_argv(tool, target, baud, "", screen_sh, kermrc),
        icon: "network-wired-symbolic".into(),
        sub,
    })
}

/// Python `_agent_notify_title`: the group first, as the sidebar reads.
pub fn tab_title(group: &str, title: &str) -> String {
    let title = if title.is_empty() { tr("AI session") } else { title };
    if group.is_empty() {
        title.to_string()
    } else {
        format!("{group} · {title}")
    }
}

/// A live tab, as the "already open" checks see it.
pub struct TabFacts<'a> {
    pub argv: &'a [String],
    pub exited: bool,
    /// `tab_title(group, label)`.
    pub title: String,
}

/// Python `_device_tab_name`: which live tab has this serial device
/// open (screen.sh, kermit or picocom naming it), or `None`.
pub fn device_tab_name(dev: &str, tabs: &[TabFacts], screen_sh: &Path) -> Option<String> {
    // a bare "115200" would match the baud on every serial argv
    if !dev.starts_with("/dev/") {
        return None;
    }
    // /dev/serial/by-id/... and /dev/ttyUSB0 can be the same line
    let real = |p: &str| fs::canonicalize(p).unwrap_or_else(|_| PathBuf::from(p));
    let want = real(dev);
    let sh = screen_sh.to_string_lossy();
    for t in tabs {
        if t.exited {
            continue; // an exited tab no longer holds the line
        }
        // older Rust builds ran screen.sh through bash
        let argv = if t.argv.first().map(String::as_str) == Some("bash") { &t.argv[1..] } else { t.argv };
        let Some(prog) = argv.first() else {
            continue;
        };
        if prog.as_str() != sh && prog != "kermit" && prog != "picocom" {
            continue;
        }
        if argv[1..].iter().any(|a| a.starts_with("/dev/") && real(a) == want) {
            return Some(t.title.clone());
        }
    }
    None
}

/// Python `_connect_public`: connect defaults for the phone. Secret
/// values stay here; the page only learns that one is saved.
pub fn connect_public(last: &Value, envs: &[String], types: &[String]) -> Value {
    let empty = Map::new();
    let last = last.as_object().unwrap_or(&empty);
    let s = |k: &str| last.get(k).and_then(|v| v.as_str()).map(|v| v.trim().to_string()).unwrap_or_default();
    let flag = |k: &str, d: bool| last.get(k).map(py_truthy).unwrap_or(d);
    let mut dtype = s("device_type");
    if dtype.is_empty() || !types.contains(&dtype) {
        dtype = "auto".into();
    }
    let env = s("env");
    json!({
        "envs": envs,
        "types": types,
        "sn": s("sn"),
        "env": if env.is_empty() { "prod".to_string() } else { env },
        "email": s("email"),
        "org": s("org"),
        "network": s("network"),
        "device_type": dtype,
        "magic_words": s("magic_words"),
        "no_cache": flag("no_cache", false),
        "use_tmux": flag("use_tmux", true),
        "saved_password": !s("password").is_empty(),
        "saved_ticket": !s("ticket").is_empty(),
        "saved_gateway_pass": !s("gateway_pass").is_empty(),
    })
}

fn py_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// Python `ICON_CONNECT` / `ICON_CONNECT_TMUX`.
pub const ICON_CONNECT: &str = "network-transmit-receive-symbolic";
pub const ICON_CONNECT_TMUX: &str = "tabit-connect-tmux";

/// One Connect tab from the phone (Python `_connect_phone_values`).
/// `password`, `ticket` (passcode) and `gateway_pass` are secrets: Debug
/// hides them so they never reach a log.
#[derive(Clone, PartialEq, Default)]
pub struct ConnectFields {
    pub sn: String,
    pub env: String,
    pub email: String,
    pub password: String,
    pub ticket: String,
    pub org: String,
    pub network: String,
    pub device_type: String,
    pub no_cache: bool,
    pub use_tmux: bool,
    pub reconnect: bool,
    pub gateway_pass: String,
    pub magic_words: String,
    pub agent: String,
}

impl std::fmt::Debug for ConnectFields {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let hide = |v: &str| if v.is_empty() { "" } else { "<hidden>" };
        f.debug_struct("ConnectFields")
            .field("sn", &self.sn)
            .field("env", &self.env)
            .field("email", &self.email)
            .field("password", &hide(&self.password))
            .field("ticket", &hide(&self.ticket))
            .field("org", &self.org)
            .field("network", &self.network)
            .field("device_type", &self.device_type)
            .field("no_cache", &self.no_cache)
            .field("use_tmux", &self.use_tmux)
            .field("reconnect", &self.reconnect)
            .field("gateway_pass", &hide(&self.gateway_pass))
            .field("magic_words", &self.magic_words)
            .field("agent", &self.agent)
            .finish()
    }
}

/// Python `_connect_phone_values`: the fields of a phone's Connect form,
/// checked. A blank secret keeps the saved one (`last`): the page never
/// gets the password, passcode or gateway password, so an empty box means
/// "use what is saved", not "clear it". Err is a key for
/// `connect_phone_error`.
pub fn connect_phone_values(body: &Value, last: &Value, types: &[String]) -> Result<ConnectFields, &'static str> {
    let empty = Map::new();
    let last = last.as_object().unwrap_or(&empty);
    // Python `_connect_text`: one line, at most `limit` characters
    let text = |key: &str, limit: usize, default: &str| -> Result<String, &'static str> {
        match body.get(key) {
            None | Some(Value::Null) => Ok(default.to_string()),
            Some(Value::String(v)) if v.is_empty() => Ok(default.to_string()),
            Some(Value::String(v)) => {
                if v.contains('\n') || v.contains('\0') || v.trim().chars().count() > limit {
                    return Err("long");
                }
                Ok(v.trim().to_string())
            }
            Some(_) => Err("long"),
        }
    };
    let secret = |key: &str, limit: usize| -> Result<String, &'static str> {
        let sent = text(key, limit, "")?;
        if !sent.is_empty() {
            return Ok(sent);
        }
        Ok(last.get(key).and_then(|v| v.as_str()).map(|v| v.trim().to_string()).unwrap_or_default())
    };
    let flag = |key: &'static str, default: bool| -> Result<bool, &'static str> {
        match body.get(key) {
            None => Ok(default),
            Some(Value::Bool(b)) => Ok(*b),
            Some(_) => Err(key),
        }
    };
    let sn = text("sn", 80, "")?;
    if sn.is_empty() {
        return Err("sn");
    }
    let mut device_type = text("device_type", 20, "auto")?;
    if device_type.is_empty() {
        device_type = "auto".into();
    }
    if !types.contains(&device_type) {
        return Err("device_type");
    }
    let mut env = text("env", 40, "")?;
    if env.is_empty() {
        env = "prod".into();
    }
    Ok(ConnectFields {
        sn,
        env,
        email: text("email", 200, "")?,
        password: secret("password", 500)?,
        ticket: secret("ticket", 200)?,
        org: text("org", 200, "")?,
        network: text("network", 200, "")?,
        device_type,
        no_cache: flag("no_cache", false)?,
        use_tmux: flag("use_tmux", true)?,
        reconnect: flag("reconnect", false)?,
        gateway_pass: secret("gateway_pass", 500)?,
        magic_words: text("magic_words", 500, "")?,
        agent: text("agent", 120, "")?,
    })
}

/// Python `_connect_phone_error`: the phone's words for a bad field.
pub fn connect_phone_error(key: &str) -> &'static str {
    match key {
        "sn" => "give a serial number",
        "device_type" => "unknown device type",
        "long" => "a connect field is too long",
        "use_tmux" => "use_tmux must be true or false",
        "no_cache" => "no_cache must be true or false",
        "reconnect" => "reconnect must be true or false",
        _ => "check the connect fields",
    }
}

/// Python `_connect_remember`: what the next Connect form shows. Not the
/// agent, not reconnect.
pub fn connect_remember(f: &ConnectFields) -> Value {
    json!({
        "sn": f.sn, "env": f.env, "email": f.email, "password": f.password,
        "ticket": f.ticket, "org": f.org, "network": f.network,
        "device_type": f.device_type, "no_cache": f.no_cache, "use_tmux": f.use_tmux,
        "gateway_pass": f.gateway_pass, "magic_words": f.magic_words,
    })
}

/// Python `_save_connect_last`: it holds passwords, so 0600 from the start.
pub fn save_connect_last(path: &Path, data: &Value) {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let tmp = path.with_extension("json.tmp");
    let _ = fs::remove_file(&tmp);
    let written = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut f| f.write_all(serde_json::to_string_pretty(data).unwrap_or_default().as_bytes()));
    if written.is_err() || fs::rename(&tmp, path).is_err() {
        let _ = fs::remove_file(&tmp);
    }
}

/// argv, label, icon, sub and tmux session of one Connect tab. No Debug:
/// argv holds the password.
#[derive(Clone, Default, PartialEq)]
pub struct ConnectSpec {
    pub argv: Vec<String>,
    pub label: String,
    pub icon: String,
    pub sub: String,
    pub session: Option<String>,
}

/// Python `_connect_launch` (+ `_connect_tmux_argv`). `reconnect` is not in
/// argv: the command is replayed at every restart, and a kill in it would
/// reconnect the device each time. `conn_py`: ssh_tool's connect.py.
pub fn connect_launch(f: &ConnectFields, conn_py: &str) -> ConnectSpec {
    let mut raw: Vec<String> = vec![
        "python3".into(),
        conn_py.into(),
        "--sn".into(),
        f.sn.clone(),
        "--email".into(),
        f.email.clone(),
        "--password".into(),
        f.password.clone(),
    ];
    // a flag and its value, only when there is a value
    fn opt(raw: &mut Vec<String>, flag: &str, v: &str) {
        if !v.is_empty() {
            raw.push(flag.into());
            raw.push(v.into());
        }
    }
    if f.env != "prod" {
        opt(&mut raw, "--env", &f.env);
    }
    opt(&mut raw, "--ticket", &f.ticket);
    opt(&mut raw, "--org", &f.org);
    opt(&mut raw, "--network", &f.network);
    if f.device_type != "auto" {
        opt(&mut raw, "--device-type", &f.device_type);
    }
    if f.no_cache {
        raw.push("--no-cache".into());
    }
    opt(&mut raw, "--gateway-pass", &f.gateway_pass);
    opt(&mut raw, "--magic-words", &f.magic_words);
    opt(&mut raw, "--agent", &f.agent);
    let label = if f.agent.is_empty() {
        format!("{} (connect)", f.sn)
    } else {
        format!("{} \u{2192} {} (connect)", f.sn, f.agent)
    };
    if !f.use_tmux {
        return ConnectSpec { argv: raw, label, icon: ICON_CONNECT.into(), sub: format!("cloud ({})", f.env), session: None };
    }
    let mut session = format!("conn-{}", f.sn.to_lowercase());
    if !f.agent.is_empty() {
        session.push('-');
        session.push_str(&f.agent.to_lowercase().replace(':', "").replace('.', "-"));
    }
    let cmd = raw.iter().map(|a| crate::session::sh_quote(a)).collect::<Vec<_>>().join(" ");
    ConnectSpec {
        // -A attaches when it runs already: replaying it never kills it
        argv: vec!["tmux".into(), "new-session".into(), "-A".into(), "-s".into(), session.clone(), format!("{cmd}; exec bash")],
        label,
        icon: ICON_CONNECT_TMUX.into(),
        sub: format!("cloud ({}) [tmux]", f.env),
        session: Some(session),
    }
}

/// How to add pexpect. A Mac has no apt, and its python3 may be Homebrew's,
/// which takes a package only with the second flag.
pub const PEXPECT_HOW: &str = if cfg!(target_os = "macos") {
    "python3 -m pip install --user pexpect  (Homebrew's python3: add --break-system-packages)"
} else {
    "sudo apt install python3-pexpect  (or: pip install pexpect)"
};

/// Python `_ssh_tool_has_pexpect`: connect.py needs it.
pub fn ssh_tool_has_pexpect() -> bool {
    Command::new("python3")
        .args(["-c", "import pexpect"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Python `_tmux_apply_user_conf`: load ~/.tmux.conf on the running tmux
/// servers, the user's and the AI tabs' (they may have started with
/// another HOME). No file: nothing. It runs on the GTK thread: each call
/// has TMUX_GTK_LIMIT, so a hung server does not freeze the window.
pub fn tmux_apply_user_conf() {
    let conf = expand_tilde("~/.tmux.conf");
    if Path::new(&conf).is_file() {
        for sock in [&[][..], &crate::session::TMUX_AI_SOCKET[..]] {
            let _ = crate::ai_launch::run_timeout(
                Command::new("tmux").args(sock).args(["source-file", &conf]),
                crate::session::TMUX_GTK_LIMIT,
            );
        }
    }
}

/// Python `_remote_new_options`, with the facts passed in.
pub fn new_options_reply(devices: Vec<String>, connect_form: Option<Value>, tools: Vec<&str>, missing: String) -> Value {
    let mut out = json!({
        "devices": devices,
        "baud": DEFAULT_BAUD,
        "tools": tools,
        "tools_missing": missing,
        "connect": connect_form.is_some(),
    });
    if let Some(f) = connect_form {
        out["connect_form"] = f;
    }
    out
}

/// Python `_load_connect_last` (`~/.config/tabit/connect_last.json`).
pub fn load_connect_last(path: &Path) -> Value {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}))
}

/// Python `_ssh_tool_device_types` (connect.py --list-device-types).
pub fn ssh_tool_device_types() -> Vec<String> {
    crate::session::connect_lists().1
}

/// The live `GET /api/new-options` answer. Runs off the GTK thread.
pub fn remote_new_options(cfg_dir: &Path) -> Value {
    let form = has_ssh_tool().then(|| {
        let (envs, types) = crate::session::connect_lists();
        connect_public(&load_connect_last(&cfg_dir.join("connect_last.json")), &envs, &types)
    });
    new_options_reply(detect_serial_ports(), form, tools_here(is_here), tools_missing(&SERIAL_BACKENDS, is_here, ON_A_MAC))
}

/// Python `_screen_sessions`: running GNU screen sessions as
/// `(name, attached)`, from `screen -ls` output.
pub fn parse_screen_ls(out: &str) -> Vec<(String, bool)> {
    let mut found = Vec::new();
    for line in out.lines() {
        // "\t12345.ap-ttyUSB0\t(date)\t(Attached)"
        let t = line.trim_start();
        let digits = t.chars().take_while(char::is_ascii_digit).count();
        if digits == 0 || !t[digits..].starts_with('.') {
            continue;
        }
        let name: String = t[digits + 1..].chars().take_while(|c| !c.is_whitespace()).collect();
        if !name.is_empty() {
            found.push((name, line.contains("(Attached)")));
        }
    }
    found
}

pub(crate) fn screen_sessions() -> Vec<(String, bool)> {
    match Command::new("screen").arg("-ls").output() {
        Ok(o) => parse_screen_ls(&String::from_utf8_lossy(&o.stdout)),
        Err(_) => Vec::new(),
    }
}

/// Live tabs as `TabFacts` (title = group · label).
pub fn tab_facts(app: &TabitApp) -> Vec<TabFacts<'_>> {
    let names = Value::Object(app.group_names.clone());
    app.tabs
        .iter()
        .map(|t| {
            let group = t
                .saved
                .color
                .as_deref()
                .map(|c| crate::theme::group_shown(c, Some(&names)))
                .unwrap_or_default();
            TabFacts { argv: &t.saved.argv, exited: t.exited, title: tab_title(&group, &t.saved.label) }
        })
        .collect()
}

unsafe fn combo_text(combo: *mut c_void) -> String {
    let p = gtk_combo_box_text_get_active_text(combo);
    if p.is_null() {
        let child = gtk_bin_get_child(combo);
        return if child.is_null() { String::new() } else { ptr_to_string(gtk_entry_get_text(child)) };
    }
    let s = ptr_to_string(p);
    g_free(p as *mut c_void);
    s
}

/// Python `_on_add_serial`: device (or host for ssh/telnet), baud (or
/// port), the tool, the running screen sessions with a kill button, and
/// a note when another tab already has the device open.
pub fn run_prompt_new_serial(app: &Rc<RefCell<TabitApp>>) {
    let (win, screen_sh) = {
        let Ok(b) = app.try_borrow() else {
            return;
        };
        (b.win, screen_sh_path(&b.cfg_dir))
    };
    let dlg = unsafe { gtk_dialog_new() };
    unsafe {
        gtk_window_set_title(dlg, cstr(tr("New serial session")).as_ptr());
        gtk_window_set_transient_for(dlg, win);
        gtk_window_set_modal(dlg, 1);
        gtk_window_set_position(dlg, GTK_WIN_POS_CENTER_ON_PARENT);
    }
    use crate::ui_util::ffi as uf;
    // Python: a grid (row/column spacing 6, margin 12), labels on the left
    let grid = unsafe { uf::gtk_grid_new() };
    unsafe {
        uf::gtk_grid_set_row_spacing(grid, 6);
        uf::gtk_grid_set_column_spacing(grid, 6);
    }
    crate::ui_util::set_margin(grid, 12);
    let target_lbl = crate::ui_util::label_left(tr("Device"));
    let combo = unsafe { gtk_combo_box_text_new_with_entry() };
    for d in detect_serial_ports() {
        unsafe { gtk_combo_box_text_append(combo, cstr(&d).as_ptr(), cstr(&d).as_ptr()) };
    }
    unsafe { gtk_combo_box_set_active(combo, 0) };
    let host = unsafe { gtk_entry_new() };
    let dev_note = unsafe { gtk_label_new(cstr("").as_ptr()) };
    add_class(dev_note, "session-sub");
    let rate_lbl = crate::ui_util::label_left(tr("Baud"));
    let baud = unsafe { gtk_entry_new() };
    let port = unsafe { gtk_entry_new() };
    let tool = unsafe { gtk_combo_box_text_new() };
    for t in tools_here(is_here) {
        unsafe { gtk_combo_box_text_append(tool, cstr(t).as_ptr(), cstr(t).as_ptr()) };
    }
    unsafe { gtk_combo_box_set_active(tool, 0) }; // screen
    let missing = tools_missing(&SERIAL_BACKENDS, is_here, ON_A_MAC);
    let screens_box = unsafe { gtk_box_new(GTK_ORIENTATION_VERTICAL, 4) };
    unsafe {
        gtk_entry_set_placeholder_text(host, cstr("user@host").as_ptr());
        gtk_entry_set_text(baud, cstr(DEFAULT_BAUD).as_ptr());
        gtk_entry_set_placeholder_text(port, cstr(tr("port (optional)")).as_ptr());
        gtk_label_set_xalign(dev_note, 0.0);
        gtk_label_set_ellipsize(dev_note, 3);
        for e in [host, baud, port] {
            gtk_entry_set_activates_default(e, 1);
        }
        let child = gtk_bin_get_child(combo);
        if !child.is_null() {
            gtk_entry_set_activates_default(child, 1);
        }
        // the device dropdown and the host entry share one row, as do
        // baud and port: only one of each pair shows
        let target_box = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 0);
        gtk_box_pack_start(target_box, combo, 1, 1, 0);
        gtk_box_pack_start(target_box, host, 1, 1, 0);
        let target_col = gtk_box_new(GTK_ORIENTATION_VERTICAL, 2);
        gtk_box_pack_start(target_col, target_box, 0, 0, 0);
        gtk_box_pack_start(target_col, dev_note, 0, 0, 0);
        let field2_box = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 0);
        gtk_box_pack_start(field2_box, baud, 1, 1, 0);
        gtk_box_pack_start(field2_box, port, 1, 1, 0);
        for w in [target_box, field2_box, tool] {
            gtk_widget_set_hexpand(w, 1);
        }
        uf::gtk_grid_attach(grid, target_lbl, 0, 0, 1, 1);
        uf::gtk_grid_attach(grid, target_col, 1, 0, 1, 1);
        uf::gtk_grid_attach(grid, rate_lbl, 0, 1, 1, 1);
        uf::gtk_grid_attach(grid, field2_box, 1, 1, 1, 1);
        uf::gtk_grid_attach(grid, crate::ui_util::label_left(tr("Tool")), 0, 2, 1, 1);
        uf::gtk_grid_attach(grid, tool, 1, 2, 1, 1);
        if !missing.is_empty() {
            // the command can be marked and copied
            let l = crate::ui_util::label_left(&trf(&missing));
            uf::gtk_label_set_line_wrap(l, 1);
            uf::gtk_label_set_max_width_chars(l, 44);
            uf::gtk_label_set_selectable(l, 1);
            add_class(l, "session-sub");
            uf::gtk_grid_attach(grid, l, 1, 3, 1, 1);
        }
        uf::gtk_widget_set_margin_top(screens_box, 8);
        uf::gtk_grid_attach(grid, screens_box, 0, 4, 2, 1);
        // Python puts Cancel / Open right under the fields, not in the
        // far-right action area; Open is the default (Enter)
        let btns = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6);
        gtk_widget_set_halign(btns, 2); // GTK_ALIGN_END
        uf::gtk_widget_set_margin_top(btns, 6);
        let cancel_b = gtk_button_new_with_label(cstr(tr("Cancel")).as_ptr());
        let open_b = gtk_button_new_with_label(cstr(tr("Open")).as_ptr());
        gtk_box_pack_start(btns, cancel_b, 0, 0, 0);
        gtk_box_pack_start(btns, open_b, 0, 0, 0);
        uf::gtk_grid_attach(grid, btns, 0, 5, 2, 1);
        connect_void(cancel_b, "clicked", move || gtk_dialog_response(dlg, GTK_RESPONSE_CANCEL));
        connect_void(open_b, "clicked", move || gtk_dialog_response(dlg, GTK_RESPONSE_OK));
        crate::ui_util::make_default(dlg, open_b);
        crate::ui_util::enter_is_ok(dlg);
        gtk_container_add(gtk_dialog_get_content_area(dlg), grid);
        gtk_widget_set_no_show_all(dev_note, 1);
    }

    // the "already open in tab X" mark under the device
    let app_note = Rc::clone(app);
    let sh_note = screen_sh.clone();
    let refresh_note = Rc::new(move || unsafe {
        let t = ptr_to_string(active_id(tool));
        let dev = combo_text(combo);
        let where_ = if SERIAL_NET_BACKENDS.contains(&t.as_str()) {
            None
        } else {
            app_note.try_borrow().ok().and_then(|b| device_tab_name(dev.trim(), &tab_facts(&b), &sh_note))
        };
        match where_ {
            Some(w) => {
                gtk_label_set_text(dev_note, cstr(&trf(format!("\u{25cf} {w} already has this device"))).as_ptr());
                gtk_widget_set_visible(dev_note, 1);
            }
            None => gtk_widget_set_visible(dev_note, 0),
        }
    });

    // running screen sessions: kill a stale one, then Open makes a fresh
    let app_scr = Rc::clone(app);
    let refresh_screens: crate::ui_util::Refresh = Rc::new(RefCell::new(None));
    let rs_weak = Rc::downgrade(&refresh_screens);
    let rn = Rc::clone(&refresh_note);
    let rs_fn: Rc<dyn Fn()> = Rc::new(move || {
        container_clear(screens_box);
        let sess = screen_sessions();
        let held: Vec<(String, String)> = app_scr
            .try_borrow()
            .map(|b| screen_holders(&tab_facts(&b)))
            .unwrap_or_default();
        let hdr = if sess.is_empty() { tr("No running screen sessions") } else { tr("Running screens (kill to reopen fresh):") };
        unsafe {
            let h = gtk_label_new(cstr(hdr).as_ptr());
            gtk_label_set_xalign(h, 0.0);
            add_class(h, "session-sub");
            gtk_box_pack_start(screens_box, h, 0, 0, 0);
        }
        for (name, attached) in sess {
            let row = unsafe { gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6) };
            let lbl = unsafe { gtk_label_new(cstr(&name).as_ptr()) };
            unsafe {
                gtk_label_set_xalign(lbl, 0.0);
                gtk_label_set_ellipsize(lbl, 3);
            }
            unsafe { gtk_box_pack_start(row, lbl, 1, 1, 0) };
            if let Some(tag) = open_tag(held_by(&held, &name), attached) {
                let t = unsafe { gtk_label_new(cstr(&tag).as_ptr()) };
                add_class(t, "session-sub");
                unsafe { gtk_box_pack_start(row, t, 0, 0, 0) };
            }
            let kill = crate::ui_util::flat_icon_button("user-trash-symbolic", tr("Kill this screen session"));
            unsafe { gtk_box_pack_start(row, kill, 0, 0, 0) };
            let w = rs_weak.clone();
            let rn2 = Rc::clone(&rn);
            connect_void(kill, "clicked", move || {
                if !crate::ui_util::confirm(dlg, tr("Kill screen session"), &format!("Kill screen session \u{201c}{name}\u{201d}?\nIts running programs will be terminated."), tr("Kill")) {
                    return;
                }
                let _ = Command::new("screen").args(["-S", &name, "-X", "quit"]).output();
                let _ = Command::new("screen").arg("-wipe").output();
                if let Some(f) = w.upgrade().and_then(|c| c.borrow().clone()) {
                    f();
                }
                rn2();
            });
            unsafe { gtk_box_pack_start(screens_box, row, 0, 0, 0) };
        }
        unsafe { gtk_widget_show_all(screens_box) };
    });
    *refresh_screens.borrow_mut() = Some(Rc::clone(&rs_fn));

    let on_tool = {
        let rn = Rc::clone(&refresh_note);
        move || unsafe {
            rn();
            let t = ptr_to_string(active_id(tool));
            let net = SERIAL_NET_BACKENDS.contains(&t.as_str());
            gtk_label_set_text(target_lbl, cstr(if net { tr("Host") } else { tr("Device") }).as_ptr());
            gtk_label_set_text(rate_lbl, cstr(if net { tr("Port") } else { tr("Baud") }).as_ptr());
            gtk_widget_set_visible(combo, i32::from(!net));
            gtk_widget_set_visible(host, i32::from(net));
            gtk_widget_set_visible(baud, i32::from(!net));
            gtk_widget_set_visible(port, i32::from(net));
            // the session list only means something for "screen"
            gtk_widget_set_visible(screens_box, i32::from(t == "screen"));
        }
    };
    let rn_c = Rc::clone(&refresh_note);
    connect_void(combo, "changed", move || rn_c());
    let child = unsafe { gtk_bin_get_child(combo) };
    if !child.is_null() {
        let rn_e = Rc::clone(&refresh_note);
        connect_void(child, "changed", move || rn_e());
    }
    rs_fn();
    unsafe { gtk_widget_show_all(dlg) };
    on_tool(); // after show_all so the hides stick
    connect_void(tool, "changed", on_tool);

    let picked = loop {
        if unsafe { gtk_dialog_run(dlg) } != GTK_RESPONSE_OK {
            break None;
        }
        let t = unsafe { ptr_to_string(active_id(tool)) };
        let net = SERIAL_NET_BACKENDS.contains(&t.as_str());
        let (target, rate) = unsafe {
            if net {
                (ptr_to_string(gtk_entry_get_text(host)), ptr_to_string(gtk_entry_get_text(port)))
            } else {
                (combo_text(combo), ptr_to_string(gtk_entry_get_text(baud)))
            }
        };
        if target.trim().is_empty() {
            let none_found = trf(format!("No {} found. Plug in a device or type a device path.", crate::session::SERIAL_NAMES));
            let (title, text) = if net {
                (tr("Please enter a host"), tr("Host is required for ssh/telnet serial sessions."))
            } else {
                (tr("No serial device selected"), none_found.as_str())
            };
            crate::ui_util::message(dlg, title, text);
            continue;
        }
        match serial_spec(&t, &target, &rate, &screen_sh, &kermrc()) {
            Ok(spec) => break Some(spec),
            Err(why) => crate::ui_util::message(dlg, tr("Cannot open serial"), &trf(&why)),
        }
    };
    *refresh_screens.borrow_mut() = None;
    unsafe { gtk_widget_destroy(dlg) };
    if let Some(spec) = picked {
        if let Ok(mut m) = app.try_borrow_mut() {
            m.create_and_focus_tab(spec.into_saved());
        }
    }
}

impl TabitApp {
    /// The phone's serial request: `tool` / `target` / `rate` (Python
    /// `_remote_new` kind "serial").
    pub(crate) fn serial_spec_from_api(&self, body: &Value) -> Result<SerialSpec, String> {
        let s = |k: &str, d: &'static str| body.get(k).and_then(|v| v.as_str()).unwrap_or(d).to_string();
        let tool = s("tool", "screen");
        let spec = serial_spec(&tool, &s("target", ""), &s("rate", ""), &screen_sh_path(&self.cfg_dir), &kermrc())?;
        if !is_here(&tool) {
            return Err(start_failed_text(&tool, false, ""));
        }
        Ok(spec)
    }
}

unsafe fn active_id(combo: *mut c_void) -> *const c_char {
    tabit_vte::gtk::gtk_combo_box_get_active_id(combo)
}

/// The screen session named in a live tab's screen.sh argv, with the
/// tab's title: Python's `_session_tab_map` for kind "screen".
/// screen.sh names its session `ap-<tty>` after the device.
pub fn screen_holders(tabs: &[TabFacts]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for t in tabs {
        if t.exited {
            continue;
        }
        let argv = if t.argv.first().map(String::as_str) == Some("bash") { &t.argv[1..] } else { t.argv };
        if argv.first().is_some_and(|p| p.ends_with("/screen.sh")) {
            if let Some(dev) = argv.get(1) {
                let tty = Path::new(dev).file_name().and_then(|s| s.to_str()).unwrap_or("");
                out.push((format!("ap-{tty}"), t.title.clone()));
            }
        }
    }
    out
}

/// All tabs that hold `name`: one title, or "first +N" (Python).
pub fn held_by(held: &[(String, String)], name: &str) -> Option<String> {
    let who: Vec<&String> = held.iter().filter(|(n, _)| n == name).map(|(_, t)| t).collect();
    match who.len() {
        0 => None,
        1 => Some(who[0].clone()),
        n => Some(format!("{} +{}", who[0], n - 1)),
    }
}

/// Python `_session_open_tag` text: the tab holding it, or "open" when
/// attached from outside tabit, or nothing.
pub fn open_tag(where_: Option<String>, attached: bool) -> Option<String> {
    if where_.is_none() && !attached {
        return None;
    }
    Some(where_.map_or_else(|| tr("\u{25cf} open").to_string(), |w| format!("\u{25cf} {w}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn types() -> Vec<String> {
        CONNECT_DEVICE_TYPES.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn phone_connect_fields_follow_python() {
        let last = json!({"password": " old ", "ticket": "t0", "gateway_pass": "g0", "agent": "x"});
        // defaults; a blank secret keeps the saved one; the agent is not kept
        let f = connect_phone_values(&json!({"sn": " AB12 ", "password": ""}), &last, &types()).unwrap();
        assert_eq!((f.sn.as_str(), f.env.as_str(), f.device_type.as_str()), ("AB12", "prod", "auto"));
        assert_eq!((f.password.as_str(), f.ticket.as_str(), f.gateway_pass.as_str()), ("old", "t0", "g0"));
        assert!(f.use_tmux && !f.no_cache && !f.reconnect && f.agent.is_empty());
        // a sent secret wins
        let f = connect_phone_values(&json!({"sn": "a", "password": "new", "env": "dev"}), &last, &types()).unwrap();
        assert_eq!((f.password.as_str(), f.env.as_str()), ("new", "dev"));
        // the errors, with Python's words
        let err = |b: Value| connect_phone_values(&b, &json!({}), &types()).map(|_| ()).unwrap_err();
        assert_eq!(err(json!({})), "sn");
        assert_eq!(err(json!({"sn": "a", "device_type": "toaster"})), "device_type");
        assert_eq!(err(json!({"sn": "a", "email": "x\ny"})), "long");
        assert_eq!(err(json!({"sn": "s".repeat(81)})), "long");
        assert_eq!(err(json!({"sn": "a", "org": 5})), "long");
        assert_eq!(err(json!({"sn": "a", "use_tmux": "yes"})), "use_tmux");
        assert_eq!(err(json!({"sn": "a", "no_cache": null})), "no_cache");
        assert_eq!(connect_phone_error("use_tmux"), "use_tmux must be true or false");
        assert_eq!(connect_phone_error("long"), "a connect field is too long");
        assert_eq!(connect_phone_error("x"), "check the connect fields");
        // secrets never show in a debug print
        let f = connect_phone_values(&json!({"sn": "a", "password": "hunter2"}), &json!({}), &types()).unwrap();
        assert!(!format!("{f:?}").contains("hunter2"));
    }

    #[test]
    fn phone_connect_argv_matches_python_connect_launch() {
        let mut f = ConnectFields {
            sn: "AB12".into(),
            env: "prod".into(),
            email: "me@x".into(),
            password: "p w".into(),
            device_type: "auto".into(),
            ..Default::default()
        };
        let plain = connect_launch(&f, "/t/connect.py");
        assert_eq!(plain.argv, ["python3", "/t/connect.py", "--sn", "AB12", "--email", "me@x", "--password", "p w"]);
        assert_eq!((plain.label.as_str(), plain.icon.as_str(), plain.sub.as_str()), ("AB12 (connect)", ICON_CONNECT, "cloud (prod)"));
        assert_eq!(plain.session, None);
        f.env = "dev".into();
        f.ticket = "123".into();
        f.org = "o".into();
        f.network = "n".into();
        f.device_type = "ap".into();
        f.no_cache = true;
        f.gateway_pass = "gw".into();
        f.magic_words = "a,b".into();
        f.agent = "AA:BB.1".into();
        f.reconnect = true; // never part of argv
        f.use_tmux = true;
        let t = connect_launch(&f, "/t/connect.py");
        assert_eq!(t.session.as_deref(), Some("conn-ab12-aabb-1"));
        assert_eq!(t.label, "AB12 \u{2192} AA:BB.1 (connect)");
        assert_eq!((t.icon.as_str(), t.sub.as_str()), (ICON_CONNECT_TMUX, "cloud (dev) [tmux]"));
        assert_eq!(
            t.argv,
            [
                "tmux", "new-session", "-A", "-s", "conn-ab12-aabb-1",
                "python3 /t/connect.py --sn AB12 --email me@x --password 'p w' --env dev --ticket 123 --org o \
                 --network n --device-type ap --no-cache --gateway-pass gw --magic-words a,b --agent AA:BB.1; exec bash",
            ]
        );
        // remembered: not the agent, not reconnect
        let r = connect_remember(&f);
        assert!(r.get("agent").is_none() && r.get("reconnect").is_none());
        assert_eq!((r["password"].as_str(), r["use_tmux"].as_bool()), (Some("p w"), Some(true)));
    }

    #[test]
    fn connect_last_is_saved_private() {
        let d = std::env::temp_dir().join(format!("tabit-connlast-{}", std::process::id()));
        let p = d.join("connect_last.json");
        save_connect_last(&p, &json!({"password": "s"}));
        assert_eq!(fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(load_connect_last(&p)["password"], "s");
        save_connect_last(&p, &json!({"password": "t"}));
        assert_eq!(load_connect_last(&p)["password"], "t");
        let _ = fs::remove_dir_all(&d);
    }

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tabit-serial-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn screen_sh_is_written_once_and_executable() {
        let d = tmpdir("sh");
        let p = d.join("cfg").join("screen.sh");
        ensure_screen_sh(&p);
        assert_eq!(fs::read_to_string(&p).unwrap(), SCREEN_SH);
        assert_eq!(fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o755);
        assert!(SCREEN_SH.starts_with("#!/bin/bash\n# screen.sh"));
        fs::write(&p, "old").unwrap();
        ensure_screen_sh(&p);
        assert_eq!(fs::read_to_string(&p).unwrap(), SCREEN_SH);
        let _ = fs::remove_dir_all(&d);
    }

    /// A Mac's screen is from 2006: joined just after its last client lost its
    /// terminal (tabit restarted) it hangs. There the script waits first.
    #[test]
    fn a_mac_waits_before_it_joins_a_running_screen() {
        let d = std::env::temp_dir().join(format!("tabit-scrwait-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        let put = |name: &str, body: &str| {
            let p = d.join(name);
            fs::write(&p, format!("#!/bin/bash\n{body}\n")).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        };
        put("fuser", "echo ' 4242'");
        put("uname", "echo \"$FAKE_OS\"");
        put("sleep", "echo \"sleep $1\" >> \"$STEPS\"");
        put("screen", "case $1 in -ls) printf '\\t4242.ap-null\\t(Detached)\\n';; *) echo \"screen $*\" >> \"$STEPS\";; esac");
        let sh = d.join("screen.sh");
        ensure_screen_sh(&sh);
        let steps = |os: &str| {
            let log = d.join(format!("steps-{os}"));
            let path = format!("{}:{}", d.display(), std::env::var("PATH").unwrap());
            let out = Command::new("bash").arg(&sh).args(["/dev/null", "115200"]).env("PATH", path).env("FAKE_OS", os).env("STEPS", &log).output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            fs::read_to_string(&log).unwrap()
        };
        assert_eq!(steps("Darwin"), "sleep 2\nscreen -x 4242.ap-null\n");
        assert_eq!(steps("Linux"), "screen -x 4242.ap-null\n");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn serial_spec_matches_python() {
        let sh = Path::new("/cfg/screen.sh");
        let kr = Path::new("/nonexistent/kermrc");
        let s = serial_spec("screen", " /dev/ttyUSB0 ", "", sh, kr).unwrap();
        assert_eq!(s.argv, ["/cfg/screen.sh", "/dev/ttyUSB0", "115200"]);
        assert_eq!((s.label.as_str(), s.sub.as_str()), ("ttyUSB0", "115200"));
        assert_eq!(s.icon, "network-wired-symbolic");
        let s = serial_spec("picocom", "/dev/ttyACM1", "9600", sh, kr).unwrap();
        assert_eq!(s.argv, ["picocom", "-b", "9600", "/dev/ttyACM1"]);
        assert_eq!(s.sub, "picocom:9600");
        let s = serial_spec("kermit", "/dev/ttyUSB1", "", sh, kr).unwrap();
        assert_eq!(s.argv, ["kermit", "-l", "/dev/ttyUSB1", "-b", "115200", "-c", "-E"]);
        let s = serial_spec("ssh", "admin@cs1 -o X=1", "2001", sh, kr).unwrap();
        assert_eq!(s.argv, ["ssh", "-p", "2001", "admin@cs1", "-o", "X=1"]);
        assert_eq!((s.label.as_str(), s.sub.as_str()), ("admin@cs1", "ssh:2001"));
        assert_eq!(s.icon, "network-transmit-receive-symbolic");
        let s = serial_spec("telnet", "cs1", "7001", sh, kr).unwrap();
        assert_eq!(s.argv, ["telnet", "cs1", "7001"]);
        assert_eq!(serial_spec("minicom", "/dev/x", "", sh, kr).unwrap_err(), "pick a serial tool");
        assert_eq!(serial_spec("ssh", " ", "", sh, kr).unwrap_err(), "give a host");
        assert_eq!(serial_spec("screen", "", "", sh, kr).unwrap_err(), "give a device path");
        assert_eq!(serial_spec("screen", "/dev/a\nb", "", sh, kr).unwrap_err(), "that value is too long");
    }

    #[test]
    fn only_tools_that_are_here_are_listed_and_the_rest_says_how() {
        let has = |t: &str| t == "screen" || t == "ssh";
        assert_eq!(tools_here(has), ["screen", "ssh"]);
        assert_eq!(tools_here(|_| true), SERIAL_BACKENDS);
        assert_eq!(tools_missing(&SERIAL_BACKENDS, |_| true, false), "");
        assert_eq!(
            tools_missing(&SERIAL_BACKENDS, has, false),
            "Not installed: kermit, picocom, telnet. To add: sudo apt install ckermit picocom telnet"
        );
        // Homebrew's kermit is not looked after any more: not suggested
        assert_eq!(tools_missing(&SERIAL_BACKENDS, has, true), "Not installed: picocom, telnet. To add: brew install picocom telnet");
        assert_eq!(start_failed_text("/x/foo", false, "e"), "foo is not installed.");
        assert_eq!(start_failed_text("foo", true, "no more memory"), "could not start foo: no more memory");
        assert!(start_failed_text("picocom", false, "").starts_with("picocom is not installed. To add: "));
    }

    #[test]
    fn device_tab_name_finds_only_live_local_tools() {
        let sh = Path::new("/cfg/screen.sh");
        let a1 = vec!["/cfg/screen.sh".to_string(), "/dev/ttyUSB7".into(), "115200".into()];
        let a2 = vec!["ssh".to_string(), "box".into(), "/dev/ttyUSB8".into()];
        let a3 = vec!["picocom".to_string(), "-b".into(), "9600".into(), "/dev/ttyUSB9".into()];
        let tabs = vec![
            TabFacts { argv: &a1, exited: false, title: tab_title("Lab", "ttyUSB7") },
            TabFacts { argv: &a2, exited: false, title: "ssh".into() },
            TabFacts { argv: &a3, exited: true, title: "dead".into() },
        ];
        assert_eq!(device_tab_name("/dev/ttyUSB7", &tabs, sh).as_deref(), Some("Lab · ttyUSB7"));
        assert_eq!(device_tab_name("/dev/ttyUSB8", &tabs, sh), None);
        assert_eq!(device_tab_name("/dev/ttyUSB9", &tabs, sh), None);
        assert_eq!(device_tab_name("115200", &tabs, sh), None);
        let held = screen_holders(&tabs);
        assert_eq!(held, vec![("ap-ttyUSB7".to_string(), "Lab · ttyUSB7".to_string())]);
        assert_eq!(open_tag(held_by(&held, "ap-ttyUSB7"), false).as_deref(), Some("\u{25cf} Lab · ttyUSB7"));
        assert_eq!(open_tag(None, true).as_deref(), Some("\u{25cf} open"));
        assert_eq!(open_tag(None, false), None);
    }

    #[test]
    fn screen_ls_is_parsed_like_python() {
        let out = "There are screens on:\n\t12345.ap-ttyUSB0\t(12/13/26 10:00:00)\t(Attached)\n\t678.work\t(Detached)\n2 Sockets in /run/screen.\n";
        assert_eq!(parse_screen_ls(out), vec![("ap-ttyUSB0".into(), true), ("work".into(), false)]);
    }

    #[test]
    fn new_options_has_the_python_shape() {
        let last = json!({ "sn": " AB12 ", "password": "x", "device_type": "nope", "use_tmux": false });
        let envs = vec!["prod".to_string(), "dev".into()];
        let types: Vec<String> = CONNECT_DEVICE_TYPES.iter().map(|s| s.to_string()).collect();
        let form = connect_public(&last, &envs, &types);
        assert_eq!(form["sn"], "AB12");
        assert_eq!(form["env"], "prod");
        assert_eq!(form["device_type"], "auto");
        assert_eq!(form["use_tmux"], false);
        assert_eq!(form["saved_password"], true);
        assert_eq!(form["saved_ticket"], false);
        assert!(form.get("password").is_none(), "secrets never leave");
        let out = new_options_reply(vec!["/dev/ttyUSB0".into()], Some(form), SERIAL_BACKENDS.to_vec(), String::new());
        assert_eq!(out["devices"], json!(["/dev/ttyUSB0"]));
        assert_eq!(out["baud"], "115200");
        assert_eq!(out["tools"], json!(["screen", "kermit", "picocom", "ssh", "telnet"]));
        assert_eq!(out["connect"], true);
        assert_eq!(out["connect_form"]["envs"], json!(["prod", "dev"]));
        let out = new_options_reply(vec![], None, vec![], "Not installed: screen".into());
        assert_eq!((&out["tools"], &out["tools_missing"]), (&json!([]), &json!("Not installed: screen")));
        assert_eq!(out["connect"], false);
        assert!(out.get("connect_form").is_none());
    }

    #[test]
    fn connect_last_reads_an_object_or_nothing() {
        let d = tmpdir("last");
        let p = d.join("connect_last.json");
        assert_eq!(load_connect_last(&p), json!({}));
        fs::write(&p, "[1]").unwrap();
        assert_eq!(load_connect_last(&p), json!({}));
        fs::write(&p, r#"{"sn":"x"}"#).unwrap();
        assert_eq!(load_connect_last(&p)["sn"], "x");
        let _ = fs::remove_dir_all(&d);
    }
}
