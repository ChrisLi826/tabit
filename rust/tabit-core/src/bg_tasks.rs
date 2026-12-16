//! Background tasks a Claude tab left running: the `<key>.bg` file its Stop
//! hook writes, which of those tasks still run (read from /proc), and how to
//! read Claude Code's own Background tasks panel off a captured screen.
//! Ported from tabit.py (`_claude_bg_scan`, `_bg_tasks_alive`,
//! `_bg_task_items`, `_claude_bg_panel_match`, `_claude_prompt_empty`, ...).
//! Every root (/proc, /tmp/claude-<uid>, the hook folder) is a parameter so
//! tests never touch the real ones.

use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Processes a stop never signals (Python `_PROTECTED_BG_COMMS`).
pub const PROTECTED_COMMS: [&str; 3] = ["claude", "tmux", "tabit"];

/// Claude Code's watch on an artifact it published: it only waits for
/// comments, so it never counts as running work.
pub const ARTIFACT_WATCH: &str = "live updates for artifact ";

/// Where the scan looks.
#[derive(Debug, Clone)]
pub struct BgEnv {
    /// `/proc`
    pub proc_root: PathBuf,
    /// `/tmp/claude-<uid>`: Claude Code keeps task output files below it.
    pub claude_tmp: PathBuf,
}

impl BgEnv {
    pub fn system(uid: u32) -> Self {
        Self {
            proc_root: PathBuf::from("/proc"),
            claude_tmp: PathBuf::from(format!("/tmp/claude-{uid}")),
        }
    }
}

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).expect("valid regex"))
}

/// A task id Claude Code would make (Python `_BG_TASK_ID_RE`).
pub fn valid_task_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// The parsed `<key>.bg` object, or None when absent or not an object.
pub fn read_bg_meta(hooks_dir: &Path, key: &str) -> Option<Map<String, Value>> {
    if key.is_empty() || key.contains('/') {
        return None;
    }
    let raw = fs::read_to_string(hooks_dir.join(format!("{key}.bg"))).ok()?;
    match serde_json::from_str::<Value>(&raw).ok()? {
        Value::Object(m) => Some(m),
        _ => None,
    }
}

/// Python `str(x or "")` for a JSON value.
fn text_of(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(true)) => "True".to_string(),
        _ => String::new(),
    }
}

fn collapse(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// socket inode -> TCP LISTEN port, from the text of /proc/net/tcp{,6}.
pub fn parse_tcp_listen(text: &str, out: &mut HashMap<String, u16>) {
    for line in text.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 10 || parts[3] != "0A" {
            continue;
        }
        let inode = parts[9];
        if inode == "0" || !inode.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let Some((_, phex)) = parts[1].rsplit_once(':') else {
            continue;
        };
        if let Ok(port) = u16::from_str_radix(phex, 16) {
            if port > 0 {
                out.insert(inode.to_string(), port);
            }
        }
    }
}

pub fn tcp_listen_ports(proc_root: &Path) -> HashMap<String, u16> {
    let mut out = HashMap::new();
    for f in ["net/tcp", "net/tcp6"] {
        if let Ok(t) = fs::read_to_string(proc_root.join(f)) {
            parse_tcp_listen(&t, &mut out);
        }
    }
    out
}

/// Parent PID from /proc/<pid>/stat.
pub fn proc_ppid(proc_root: &Path, pid: i32) -> Option<i32> {
    let stat = fs::read_to_string(proc_root.join(pid.to_string()).join("stat")).ok()?;
    let (_, rest) = stat.rsplit_once(')')?;
    rest.split_whitespace().nth(1)?.parse().ok()
}

/// Whether `pid` is `root` or runs below it (walks parents, at most 64 steps).
pub fn is_descendant(proc_root: &Path, pid: i32, root: i32) -> bool {
    let mut cur = pid;
    for _ in 0..64 {
        if cur == root {
            return true;
        }
        match proc_ppid(proc_root, cur) {
            Some(p) if p > 0 && p != cur => cur = p,
            _ => return false,
        }
    }
    false
}

fn pids(proc_root: &Path) -> Vec<i32> {
    let Ok(rd) = fs::read_dir(proc_root) else {
        return Vec::new();
    };
    rd.flatten()
        .filter_map(|e| e.file_name().to_str().and_then(|n| n.parse().ok()))
        .collect()
}

/// One /proc scan: live task output files -> holder PIDs, and output files
/// -> TCP ports their holders (or a child up to 5 levels down) listen on.
#[derive(Debug, Default)]
pub struct BgScan {
    pub pids_by_out: HashMap<String, HashSet<i32>>,
    pub ports_by_out: HashMap<String, Vec<u16>>,
}

pub fn scan(env: &BgEnv) -> BgScan {
    let pre = format!("{}/", env.claude_tmp.display());
    let listen = tcp_listen_ports(&env.proc_root);
    let mut pids_by_out: HashMap<String, HashSet<i32>> = HashMap::new();
    let mut outs_by_pid: HashMap<i32, HashSet<String>> = HashMap::new();
    let mut sock_holders: Vec<(i32, u16)> = Vec::new();
    for pid in pids(&env.proc_root) {
        let d = env.proc_root.join(pid.to_string()).join("fd");
        let Ok(fds) = fs::read_dir(&d) else {
            continue;
        };
        for fd in fds.flatten() {
            let Ok(t) = fs::read_link(fd.path()) else {
                continue;
            };
            let t = t.to_string_lossy();
            if t.starts_with(&pre) && t.ends_with(".output") {
                pids_by_out.entry(t.to_string()).or_default().insert(pid);
                outs_by_pid.entry(pid).or_default().insert(t.to_string());
            } else if !listen.is_empty() {
                if let Some(inode) = t.strip_prefix("socket:[").and_then(|r| r.strip_suffix(']')) {
                    if let Some(&port) = listen.get(inode) {
                        sock_holders.push((pid, port));
                    }
                }
            }
        }
    }
    let mut ports: HashMap<String, HashSet<u16>> = HashMap::new();
    for (spid, port) in sock_holders {
        let mut cur = spid;
        let mut seen = HashSet::new();
        for _ in 0..5 {
            if let Some(outs) = outs_by_pid.get(&cur) {
                for o in outs {
                    ports.entry(o.clone()).or_default().insert(port);
                }
            }
            seen.insert(cur);
            match proc_ppid(&env.proc_root, cur) {
                Some(n) if n > 1 && !seen.contains(&n) => cur = n,
                _ => break,
            }
        }
    }
    let ports_by_out = ports
        .into_iter()
        .filter(|(_, ps)| !ps.is_empty())
        .map(|(o, ps)| {
            let mut v: Vec<u16> = ps.into_iter().collect();
            v.sort_unstable();
            (o, v)
        })
        .collect();
    BgScan { pids_by_out, ports_by_out }
}

/// `<claude_tmp>/*/<session>/tasks/<id>.output`, when it exists.
pub fn task_output_file(env: &BgEnv, session: &str, task_id: &str) -> Option<PathBuf> {
    if session.is_empty() || session.contains('/') || task_id.is_empty() || task_id.contains('/') {
        return None;
    }
    let rd = fs::read_dir(&env.claude_tmp).ok()?;
    for e in rd.flatten() {
        let p = e.path().join(session).join("tasks").join(format!("{task_id}.output"));
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// The tasks Claude listed as running, less its artifact watch.
pub fn running_tasks(tasks: Option<&Value>) -> Vec<Value> {
    let Some(Value::Array(arr)) = tasks else {
        return Vec::new();
    };
    arr.iter()
        .filter(|t| {
            t.is_object()
                && t.get("status").and_then(|v| v.as_str()) == Some("running")
                && !text_of(t.get("description")).starts_with(ARTIFACT_WATCH)
        })
        .cloned()
        .collect()
}

/// index -> .output path, for running shell tasks whose output file exists.
fn output_files(tasks: &[Value], session: &str, env: &BgEnv) -> HashMap<usize, String> {
    let mut files = HashMap::new();
    for (i, t) in tasks.iter().enumerate() {
        let tid = text_of(t.get("id"));
        if t.get("type").and_then(|v| v.as_str()) == Some("shell") {
            if let Some(p) = task_output_file(env, session, &tid) {
                files.insert(i, p.to_string_lossy().into_owned());
            }
        }
    }
    files
}

/// Whether any running task has a live shell `.output` file on disk.
pub fn has_shell_output_files(tasks: Option<&Value>, session: &str, env: &BgEnv) -> bool {
    let run = running_tasks(tasks);
    !output_files(&run, session, env).is_empty()
}

/// Same as `alive_tasks`, using a precomputed `BgScan` when shell output files exist.
pub fn alive_tasks_with_scan(
    tasks: Option<&Value>,
    session: &str,
    include_servers: bool,
    env: &BgEnv,
    sc: &BgScan,
) -> Vec<Value> {
    let run = running_tasks(tasks);
    let files = output_files(&run, session, env);
    if files.is_empty() {
        return run;
    }
    filter_alive(run, &files, sc, include_servers)
}

/// Python `_bg_tasks_alive`: the running tasks less the shells that have
/// ended and, unless `include_servers`, the background servers listening
/// on a TCP port. A task with no output file, or of another kind, is kept.
pub fn alive_tasks(tasks: Option<&Value>, session: &str, include_servers: bool, env: &BgEnv) -> Vec<Value> {
    let run = running_tasks(tasks);
    let files = output_files(&run, session, env);
    if files.is_empty() {
        return run;
    }
    let sc = scan(env);
    filter_alive(run, &files, &sc, include_servers)
}

fn filter_alive(run: Vec<Value>, files: &HashMap<usize, String>, sc: &BgScan, include_servers: bool) -> Vec<Value> {
    run.into_iter()
        .enumerate()
        .filter(|(i, _)| match files.get(i) {
            None => true,
            Some(f) => {
                sc.pids_by_out.contains_key(f) && (include_servers || !sc.ports_by_out.contains_key(f))
            }
        })
        .map(|(_, t)| t)
        .collect()
}

/// One summary line, "shell: <what> (<id>)" (Python `_bg_task_line`).
pub fn task_line(t: &Value) -> String {
    let kind = Some(text_of(t.get("type"))).filter(|s| !s.is_empty()).unwrap_or_else(|| "task".into());
    let mut what = text_of(t.get("description"));
    if what.is_empty() {
        what = text_of(t.get("command"));
    }
    let mut what = collapse(&what);
    if what.chars().count() > 80 {
        what = what.chars().take(79).collect::<String>() + "…";
    }
    let agent = text_of(t.get("agent_type"));
    if !what.is_empty() && !agent.is_empty() {
        what = format!("{what} [{agent}]");
    }
    let tid = Some(text_of(t.get("id"))).filter(|s| !s.is_empty()).unwrap_or_else(|| "?".into());
    if what.is_empty() {
        format!("{kind} ({tid})")
    } else {
        format!("{kind}: {what} ({tid})")
    }
}

/// The "bg" lines of a tab whose status is background.
pub fn task_lines(tasks: &[Value]) -> Vec<String> {
    tasks
        .iter()
        .filter(|t| t.get("status").and_then(|v| v.as_str()) == Some("running"))
        .map(task_line)
        .collect()
}

/// Python `_bg_task_items`: live tasks and servers for the menu and the API,
/// each `{id, type, description, command, label, server, ports, stoppable}`.
pub fn task_items(tasks: Option<&Value>, session: &str, env: &BgEnv) -> Vec<Value> {
    if !has_shell_output_files(tasks, session, env) {
        return task_items_with_scan(tasks, session, env, &BgScan::default());
    }
    task_items_with_scan(tasks, session, env, &scan(env))
}

/// `task_items` with a `/proc` scan made earlier (a cache), so the GTK
/// thread never scans `/proc` itself.
pub fn task_items_with_scan(tasks: Option<&Value>, session: &str, env: &BgEnv, sc: &BgScan) -> Vec<Value> {
    let run = running_tasks(tasks);
    let files0 = output_files(&run, session, env);
    if files0.is_empty() {
        return items_of(&run, &HashMap::new(), &BgScan::default());
    }
    let alive = filter_alive(run, &files0, sc, true);
    let files = output_files(&alive, session, env);
    items_of(&alive, &files, sc)
}

fn items_of(alive: &[Value], files: &HashMap<usize, String>, sc: &BgScan) -> Vec<Value> {
    alive
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let kind = Some(text_of(t.get("type"))).filter(|s| !s.is_empty()).unwrap_or_else(|| "task".into());
            let out_path = files.get(&i);
            let ports: Vec<u16> = out_path
                .and_then(|p| sc.ports_by_out.get(p))
                .cloned()
                .unwrap_or_default();
            json!({
                "id": text_of(t.get("id")),
                "type": kind,
                "description": collapse(&text_of(t.get("description"))),
                "command": collapse(&text_of(t.get("command"))),
                "label": task_line(t),
                "server": !ports.is_empty(),
                "ports": ports,
                "stoppable": kind == "shell" && out_path.is_some(),
            })
        })
        .collect()
}

/// PIDs holding `out_path` open for writing, less `exclude` and the
/// protected programs, so a stop only reaches the task's own workers.
pub fn output_writer_pids(proc_root: &Path, out_path: &str, exclude: i32) -> HashSet<i32> {
    let mut out = HashSet::new();
    for pid in pids(proc_root) {
        if pid == exclude {
            continue;
        }
        let base = proc_root.join(pid.to_string());
        let Ok(fds) = fs::read_dir(base.join("fd")) else {
            continue;
        };
        let mut matched = false;
        for fd in fds.flatten() {
            if fs::read_link(fd.path()).map(|t| t.to_string_lossy() != out_path).unwrap_or(true) {
                continue;
            }
            let name = fd.file_name().to_string_lossy().into_owned();
            let mut writer = name == "1" || name == "2";
            if let Ok(info) = fs::read_to_string(base.join("fdinfo").join(&name)) {
                if let Some(v) = info.lines().find_map(|l| l.strip_prefix("flags:")) {
                    if let Ok(f) = u32::from_str_radix(v.trim(), 8) {
                        writer = f & 3 != 0;
                    }
                }
            }
            if writer {
                matched = true;
                break;
            }
        }
        if !matched {
            continue;
        }
        if let Ok(comm) = fs::read_to_string(base.join("comm")) {
            let c = comm.trim().split(':').next().unwrap_or("");
            if PROTECTED_COMMS.contains(&c) {
                continue;
            }
        }
        out.insert(pid);
    }
    out
}

fn sep_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"^\s*─{10,}")
}

/// Python `_claude_prompt_empty`: Claude's prompt box (❯) is focused and
/// holds no draft. Lines are captured with ANSI colors.
pub fn prompt_empty(ansi_lines: &[String]) -> bool {
    static DIM: OnceLock<Regex> = OnceLock::new();
    static CSI: OnceLock<Regex> = OnceLock::new();
    static BOX: OnceLock<Regex> = OnceLock::new();
    let dim = re(&DIM, r"\x1b\[2m[^\x1b]*\x1b\[(?:0|22)m");
    let csi = re(&CSI, r"\x1b\[[0-9;?]*[ -/]*[@-~]");
    let clean: Vec<String> = ansi_lines
        .iter()
        .map(|l| {
            let s = dim.replace_all(l, "");
            csi.replace_all(&s, "").replace('\u{a0}', " ")
        })
        .collect();
    let end = &clean[clean.len().saturating_sub(20)..];
    let seps: Vec<usize> = end.iter().enumerate().filter(|(_, l)| sep_re().is_match(l)).map(|(i, _)| i).collect();
    if seps.len() < 2 {
        return false;
    }
    let bx = &end[seps[seps.len() - 2] + 1..seps[seps.len() - 1]];
    if bx.is_empty() || !re(&BOX, r"^\s*❯\s*$").is_match(&bx[0]) {
        return false;
    }
    bx[1..].iter().all(|l| l.trim().is_empty())
}

/// What the screen shows of Claude Code's Background tasks panel.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PanelState {
    pub open: bool,
    pub pill_selected: bool,
    pub kill_key: String,
    pub selected_matches: bool,
    pub has_match: bool,
    pub in_list: bool,
}

/// Python `_claude_bg_panel_match`: read the footer pill or the opened panel
/// off a plain captured screen, against the task's `needles` (description,
/// command, id).
pub fn panel_match(lines: &[String], needles: &[&str]) -> PanelState {
    static PILL: OnceLock<Regex> = OnceLock::new();
    static MARK: OnceLock<Regex> = OnceLock::new();
    static HDR: OnceLock<Regex> = OnceLock::new();
    static KILL: OnceLock<Regex> = OnceLock::new();
    static DETAIL: OnceLock<Regex> = OnceLock::new();
    static ROW: OnceLock<Regex> = OnceLock::new();
    static ROWX: OnceLock<Regex> = OnceLock::new();
    static SEL: OnceLock<Regex> = OnceLock::new();
    let tail: Vec<&str> = lines[lines.len().saturating_sub(40)..].iter().map(|l| l.trim_end()).collect();
    let clean: Vec<String> = needles
        .iter()
        .filter(|s| !s.trim().is_empty())
        .map(|s| collapse(s).to_lowercase().chars().take(28).collect())
        .collect();
    let seps: Vec<usize> = tail.iter().enumerate().filter(|(_, l)| sep_re().is_match(l)).map(|(i, _)| i).collect();
    let footer: &[&str] = match seps.last() {
        Some(&i) => &tail[i + 1..],
        None => &tail,
    };
    let footer_body = collapse(&footer.join(" ")).to_lowercase();
    let pill_selected = re(&PILL, r"·\s*\d+\s+\w+s?\s*·\s*(?:enter\b|ent(?:er?)?…)").is_match(&footer_body);
    let closed = PanelState { pill_selected, ..Default::default() };
    let non_empty: Vec<usize> = tail.iter().enumerate().filter(|(_, l)| !l.trim().is_empty()).map(|(i, _)| i).collect();
    let mark = re(
        &MARK,
        r"(?i)(?:(?:^|\s|·)[a-zA-Z]\s+to\s+(?:stop|kill)\b|esc to close|enter/space to close|← to go back|background tasks)",
    );
    let min_idx = seps.last().map(|i| i + 1).unwrap_or(0);
    let Some(marker_idx) = non_empty[non_empty.len().saturating_sub(6)..]
        .iter()
        .rev()
        .copied()
        .find(|&i| i >= min_idx && mark.is_match(tail[i]))
    else {
        return closed;
    };
    let hdr = re(&HDR, r"(?i)^\s*(?:background tasks\b|status:\s)");
    let anchor = (0..=marker_idx).rev().find(|&i| hdr.is_match(tail[i])).unwrap_or(marker_idx);
    let panel_start = seps.iter().rev().find(|&&i| i < anchor).map(|i| i + 1).unwrap_or(0);
    let panel = &tail[panel_start..];
    let body = collapse(&panel.join(" ")).to_lowercase();
    let kill_key = re(&KILL, r"(?:^|\s|·)([a-zA-Z])\s+to\s+(?:stop|kill)\b")
        .captures(&body)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
        .unwrap_or_default();
    let in_panel = !kill_key.is_empty()
        || body.contains("esc to close")
        || body.contains("enter/space to close")
        || body.contains("← to go back")
        || panel.iter().any(|l| l.to_lowercase().contains("background tasks"));
    if !in_panel {
        return closed;
    }
    let is_detail = body.contains("← to go back") || re(&DETAIL, r"(?:^|\s)status:\s+\S.*\bcommand:\s").is_match(&body);
    let rowx = re(&ROWX, r"(?i)(?:esc to close|to stop|to kill|to go back)");
    let list_rows: Vec<&str> = panel
        .iter()
        .copied()
        .filter(|l| re(&ROW, r"^\s*(?:❯\s+)?\S").is_match(l) && !rowx.is_match(l))
        .collect();
    let sel = if is_detail {
        None
    } else {
        panel.iter().copied().find(|l| re(&SEL, r"^\s*❯\s+\S").is_match(l))
    };
    let in_list = sel.is_some();
    let (selected_matches, has_match) = if let Some(sel) = sel {
        let sel_norm = collapse(sel).to_lowercase();
        let rows: Vec<String> = list_rows.iter().map(|r| collapse(r).to_lowercase()).collect();
        (
            !clean.is_empty() && clean.iter().any(|n| sel_norm.contains(n.as_str())),
            !clean.is_empty() && rows.iter().any(|r| clean.iter().any(|n| r.contains(n.as_str()))),
        )
    } else {
        let m = !clean.is_empty() && clean.iter().any(|n| body.contains(n.as_str()));
        (m, m)
    };
    PanelState { open: true, pill_selected, kill_key, selected_matches, has_match, in_list }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn tdir(label: &str) -> PathBuf {
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let d = std::env::temp_dir().join(format!("tabit-bg-{label}-{}-{n}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// A fake /proc and /tmp/claude-<uid> in a temp folder.
    struct Fake {
        root: PathBuf,
        env: BgEnv,
    }

    impl Fake {
        fn new(label: &str) -> Self {
            let root = tdir(label);
            let env = BgEnv { proc_root: root.join("proc"), claude_tmp: root.join("claude-1000") };
            fs::create_dir_all(env.proc_root.join("net")).unwrap();
            Self { root, env }
        }
        fn output(&self, session: &str, tid: &str) -> String {
            let d = self.env.claude_tmp.join("-home-u-repo").join(session).join("tasks");
            fs::create_dir_all(&d).unwrap();
            let p = d.join(format!("{tid}.output"));
            fs::write(&p, "").unwrap();
            p.to_string_lossy().into_owned()
        }
        fn proc(&self, pid: i32, ppid: i32, comm: &str, fds: &[(&str, &str, &str)]) {
            let d = self.env.proc_root.join(pid.to_string());
            fs::create_dir_all(d.join("fd")).unwrap();
            fs::create_dir_all(d.join("fdinfo")).unwrap();
            fs::write(d.join("stat"), format!("{pid} ({comm} x) S {ppid} 1 1")).unwrap();
            fs::write(d.join("comm"), format!("{comm}\n")).unwrap();
            for (fd, target, flags) in fds {
                symlink(target, d.join("fd").join(fd)).unwrap();
                fs::write(d.join("fdinfo").join(fd), format!("pos:\t0\nflags:\t{flags}\n")).unwrap();
            }
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn task_ids_and_meta_are_read_safely() {
        assert!(valid_task_id("b1x-9_Z"));
        assert!(!valid_task_id(""));
        assert!(!valid_task_id("a/b"));
        assert!(!valid_task_id(&"a".repeat(65)));
        let d = tdir("meta");
        fs::write(d.join("ai-k.bg"), r#"{"session_id":"s1","background_tasks":[]}"#).unwrap();
        fs::write(d.join("bad.bg"), "[1]").unwrap();
        assert_eq!(read_bg_meta(&d, "ai-k").unwrap()["session_id"], "s1");
        assert!(read_bg_meta(&d, "bad").is_none());
        assert!(read_bg_meta(&d, "missing").is_none());
        assert!(read_bg_meta(&d, "../ai-k").is_none());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn tcp_listen_lines_give_inode_ports() {
        let text = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
   0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 4242 1\n\
   1: 0100007F:0050 0200007F:A000 01 00000000:00000000 00:00000000 00000000  1000        0 4343 1\n";
        let mut m = HashMap::new();
        parse_tcp_listen(text, &mut m);
        assert_eq!(m.get("4242"), Some(&8080));
        assert!(!m.contains_key("4343"));
    }

    #[test]
    fn lines_and_items_follow_python_format() {
        let t = json!({"id": "b7", "type": "shell", "status": "running", "description": "  npm   run dev ", "command": "npm run dev"});
        assert_eq!(task_line(&t), "shell: npm run dev (b7)");
        assert_eq!(task_line(&json!({"status": "running"})), "task (?)");
        let long = json!({"id": "x", "type": "agent", "description": "d".repeat(90), "agent_type": "Explore"});
        let l = task_line(&long);
        assert!(l.starts_with(&format!("agent: {}… [Explore]", "d".repeat(79))));
        let tasks = json!([
            t,
            {"id": "done", "type": "shell", "status": "completed"},
            {"id": "w", "type": "monitor", "status": "running", "description": "live updates for artifact https://x (y)"}
        ]);
        assert_eq!(task_lines(running_tasks(Some(&tasks)).as_slice()), ["shell: npm run dev (b7)"]);
        // no output files at all: every running task is kept, none stoppable
        let f = Fake::new("items0");
        let items = task_items(Some(&tasks), "s1", &f.env);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["stoppable"], false);
        assert_eq!(items[0]["server"], false);
        assert_eq!(items[0]["label"], "shell: npm run dev (b7)");
    }

    #[test]
    fn ended_shells_drop_and_servers_count_only_when_asked() {
        let f = Fake::new("alive");
        let srv_out = f.output("s1", "srv");
        let job_out = f.output("s1", "job");
        let _gone = f.output("s1", "gone");
        fs::write(f.env.proc_root.join("net/tcp"),
            "h\n   0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000 0 777 1\n").unwrap();
        // the server's shell holds the output file; its child listens on 8080
        f.proc(100, 1, "bash", &[("1", &srv_out, "0100001")]);
        f.proc(101, 100, "node", &[("5", "socket:[777]", "02")]);
        f.proc(200, 1, "make", &[("1", &job_out, "0100001")]);
        // claude reads the file: not a writer, and protected anyway
        f.proc(300, 1, "claude", &[("9", &job_out, "0100000")]);
        let tasks = json!([
            {"id": "srv", "type": "shell", "status": "running", "description": "server"},
            {"id": "job", "type": "shell", "status": "running", "description": "build"},
            {"id": "gone", "type": "shell", "status": "running", "description": "ended"},
            {"id": "sub", "type": "agent", "status": "running", "description": "sub-agent"}
        ]);
        let ids = |v: Vec<Value>| v.iter().map(|t| t["id"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        assert_eq!(ids(alive_tasks(Some(&tasks), "s1", false, &f.env)), ["job", "sub"]);
        assert_eq!(ids(alive_tasks(Some(&tasks), "s1", true, &f.env)), ["srv", "job", "sub"]);
        let items = task_items(Some(&tasks), "s1", &f.env);
        assert_eq!(items[0]["server"], true);
        assert_eq!(items[0]["ports"], json!([8080]));
        assert_eq!(items[0]["stoppable"], true);
        assert_eq!(items[2]["stoppable"], false);
        assert_eq!(output_writer_pids(&f.env.proc_root, &job_out, 0), HashSet::from([200]));
        assert_eq!(output_writer_pids(&f.env.proc_root, &job_out, 200), HashSet::new());
        assert!(is_descendant(&f.env.proc_root, 101, 100));
        assert!(!is_descendant(&f.env.proc_root, 200, 100));
        assert_eq!(task_output_file(&f.env, "s1", "../x"), None);
    }

    fn lines(s: &str) -> Vec<String> {
        s.lines().map(str::to_string).collect()
    }

    #[test]
    fn prompt_box_empty_only_with_nothing_typed() {
        let rule = "─".repeat(40);
        let empty = lines(&format!("output\n{rule}\n\x1b[1m❯\x1b[0m \u{a0}\n{rule}\n  ? for shortcuts"));
        assert!(prompt_empty(&empty));
        let draft = lines(&format!("{rule}\n❯ fix the bug\n{rule}"));
        assert!(!prompt_empty(&draft));
        let hint = lines(&format!("{rule}\n❯ \x1b[2mTry \"refactor\"\x1b[0m\n{rule}"));
        assert!(prompt_empty(&hint));
        assert!(!prompt_empty(&lines("no box here")));
    }

    #[test]
    fn panel_reading_finds_pill_list_selection_and_kill_key() {
        let rule = "─".repeat(40);
        let pill = lines(&format!("{rule}\n❯\n{rule}\n  ⏵⏵ bypass · 2 shells · enter to view"));
        let st = panel_match(&pill, &["npm run dev"]);
        assert!(!st.open);
        assert!(st.pill_selected);

        let list = lines(&format!(
            "{rule}\n  Background tasks\n  ❯ cargo build --release (running)\n    npm run dev (running)\n  ↑/↓ to select · Enter to view · k to kill · Esc to close"
        ));
        let st = panel_match(&list, &["npm run dev", "", "b7"]);
        assert!(st.open && st.in_list && st.has_match && !st.selected_matches);
        assert_eq!(st.kill_key, "k");
        let st = panel_match(&list, &["cargo build --release"]);
        assert!(st.selected_matches);

        let detail = lines(&format!(
            "{rule}\n  Status: running  Command: npm run dev\n  ← to go back · x to stop"
        ));
        let st = panel_match(&detail, &["npm run dev"]);
        assert!(st.open && !st.in_list && st.selected_matches);
        assert_eq!(st.kill_key, "x");

        let none = lines(&format!("{rule}\n❯\n{rule}\n  ? for shortcuts"));
        assert_eq!(panel_match(&none, &["x"]), PanelState::default());
    }

    #[test]
    fn alive_tasks_with_scan_and_shell_check() {
        let f = Fake::new("scan_cache");
        let monitor_only = json!([
            {"id": "mon1", "type": "monitor", "status": "running", "description": "watch"}
        ]);
        assert!(!has_shell_output_files(Some(&monitor_only), "s1", &f.env));
        let kept = alive_tasks_with_scan(Some(&monitor_only), "s1", false, &f.env, &BgScan::default());
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0]["id"], "mon1");

        let job_out = f.output("s1", "job");
        f.proc(200, 1, "sh", &[("1", &job_out, "0100001")]);
        let shell_tasks = json!([
            {"id": "job", "type": "shell", "status": "running", "description": "build"},
            {"id": "gone", "type": "shell", "status": "running", "description": "ended"}
        ]);
        assert!(has_shell_output_files(Some(&shell_tasks), "s1", &f.env));
        let sc = scan(&f.env);
        assert_eq!(
            alive_tasks_with_scan(Some(&shell_tasks), "s1", false, &f.env, &sc),
            alive_tasks(Some(&shell_tasks), "s1", false, &f.env)
        );
    }
}
