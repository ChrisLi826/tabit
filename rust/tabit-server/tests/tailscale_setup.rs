//! Remote's Tailscale setup backend (Python `_tailscale_prepare`, publish,
//! `_tailscale_state`, `_tailscale_up`, ...), driven by a fake runner: no
//! test here runs `tailscale` or `sudo`.

use serde_json::json;
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;
use tabit_server::tailscale::*;

/// A `stream` that ran past its time.
const KILLED: i32 = -99;

type Env = Vec<(String, String)>;

#[derive(Default)]
struct Fake {
    answers: Mutex<HashMap<String, VecDeque<RunOut>>>,
    lines: Mutex<HashMap<String, (Vec<String>, i32)>>,
    calls: Mutex<Vec<(String, Env)>>,
    installed: Mutex<Vec<bool>>, // which("tailscale") answers, in order; the last one stays
    mac: bool,
}

fn out(code: i32, stdout: &str, stderr: &str) -> RunOut {
    RunOut { code: Some(code), stdout: stdout.into(), stderr: stderr.into() }
}

impl Fake {
    fn new() -> Self {
        let f = Fake::default();
        *f.installed.lock().unwrap() = vec![true];
        f
    }
    /// What `cmd` answers, in turn; the last answer stays.
    fn on(&self, cmd: &str, o: RunOut) -> &Self {
        self.answers.lock().unwrap().entry(cmd.into()).or_default().push_back(o);
        self
    }
    fn on_stream(&self, cmd: &str, lines: &[&str], code: i32) -> &Self {
        self.lines.lock().unwrap().insert(cmd.into(), (lines.iter().map(|s| s.to_string()).collect(), code));
        self
    }
    fn ran(&self) -> Vec<String> {
        self.calls.lock().unwrap().iter().map(|(c, _)| c.clone()).collect()
    }
    fn env_of(&self, cmd: &str) -> Env {
        self.calls.lock().unwrap().iter().find(|(c, _)| c == cmd).map(|(_, e)| e.clone()).unwrap_or_default()
    }
}

impl Runner for Fake {
    fn run(&self, argv: &[String], env: &[(String, String)], _t: Duration) -> Result<RunOut, String> {
        let key = argv.join(" ");
        self.calls.lock().unwrap().push((key.clone(), env.to_vec()));
        let mut a = self.answers.lock().unwrap();
        let q = a.get_mut(&key).ok_or_else(|| format!("unexpected: {key}"))?;
        Ok(if q.len() > 1 { q.pop_front().unwrap() } else { q[0].clone() })
    }
    fn stream(
        &self,
        argv: &[String],
        env: &[(String, String)],
        _t: Duration,
        on_line: &mut dyn FnMut(&str),
        _cancel: &(dyn Fn() -> bool + Sync),
    ) -> Result<Option<i32>, String> {
        let key = argv.join(" ");
        self.calls.lock().unwrap().push((key.clone(), env.to_vec()));
        let (lines, code) = self.lines.lock().unwrap().get(&key).cloned().ok_or_else(|| format!("unexpected: {key}"))?;
        for l in lines {
            on_line(&l);
        }
        Ok((code != KILLED).then_some(code))
    }
    fn which(&self, prog: &str) -> bool {
        if prog == "apt-get" {
            return true;
        }
        assert_eq!(prog, "tailscale");
        let mut i = self.installed.lock().unwrap();
        if i.len() > 1 { i.remove(0) } else { i[0] }
    }
    fn sleep(&self, _d: Duration) {}
    fn mac(&self) -> bool {
        self.mac
    }
}

#[derive(Default)]
struct Ui {
    consents: Vec<Vec<String>>,
    answer: bool,
    progress: Vec<String>,
    pending: Vec<Option<(String, String)>>,
    opened: Vec<String>,
    back_on: bool,
}

impl SetupUi for Ui {
    fn consent(&mut self, steps: &[String]) -> bool {
        self.consents.push(steps.to_vec());
        self.answer
    }
    fn progress(&mut self, text: &str) {
        self.progress.push(text.into());
    }
    fn pending(&mut self, what: Option<(&str, &str)>) {
        self.pending.push(what.map(|(a, b)| (a.into(), b.into())));
    }
    fn open_url(&mut self, url: &str) {
        self.opened.push(url.into());
    }
    fn tailscale_back_on(&mut self) {
        self.back_on = true;
    }
}

fn status(bs: &str) -> RunOut {
    out(
        0,
        &json!({ "BackendState": bs, "Self": { "UserID": 7, "DNSName": "box.tail1.ts.net.", "HostName": "box",
            "TailscaleIPs": ["100.1.2.3"], "Online": true }, "User": { "7": { "LoginName": "me@example.com" } } })
        .to_string(),
        "",
    )
}

const ASKPASS: &str = "/opt/tabit/sudo_askpass";
const DOOR: &str = "unix:/run/user/1000/tabit-remote.sock";

#[test]
fn the_status_line_says_what_settings_shows() {
    assert_eq!(state_from(None).state, "daemon");
    let st: serde_json::Value = serde_json::from_str(&status("Running").stdout).unwrap();
    let s = state_from(Some(&st));
    assert_eq!((s.state.as_str(), s.text.as_str()), ("ok", "on · box.tail1.ts.net · 100.1.2.3"));
    let mut off = st.clone();
    off["Self"]["Online"] = json!(false);
    off["Health"] = json!(["a", "", "b", "c", "d"]);
    let s = state_from(Some(&off));
    assert_eq!((s.state.as_str(), s.notes.clone()), ("offline", vec!["a".to_string(), "b".into(), "c".into()]));
    for (bs, want) in [("Stopped", "off"), ("Starting", "starting"), ("NeedsLogin", "login"), ("NeedsMachineAuth", "approve"), ("Weird", "other")] {
        assert_eq!(state_from(Some(&json!({ "BackendState": bs }))).state, want);
    }
    assert_eq!(owner(&st).as_deref(), Some("me@example.com"));
    assert_eq!(owner(&json!({ "Self": { "UserID": 7 }, "User": null })), None);

    let f = Fake::new();
    *f.installed.lock().unwrap() = vec![false];
    assert_eq!(state(&f).state, "missing");
    assert!(f.ran().is_empty());

    let f = Fake::new();
    f.on("tailscale status --json", status("NeedsLogin"));
    let p = panel(&f, DOOR);
    assert!(p.needs_login && !p.online && p.url.is_empty() && p.error.is_none(), "{p:?}");
    let served = json!({ "Web": { "box.tail1.ts.net:443": { "Handlers": { "/": { "Proxy": DOOR } } } } });
    let f = Fake::new();
    f.on("tailscale status --json", status("Running")).on("tailscale serve status --json", out(0, &served.to_string(), ""));
    let p = panel(&f, DOOR);
    assert_eq!((p.online, p.url.as_str()), (true, "https://box.tail1.ts.net/"));
    assert_eq!(serve_url_of(&served, "unix:/other.sock"), "");
}

#[test]
fn accounts_come_from_switch_list() {
    let text = "ID    Tailnet        Account\nab12  me.github      me@example.com*\ncd34  work.org       me@work.org\n";
    assert_eq!(accounts_from(text), (Some("me@example.com".into()), vec!["me@work.org".to_string()]));
    assert_eq!(accounts_from(""), (None, vec![]));
}

#[test]
fn a_new_user_is_made_operator_and_logged_in_after_one_yes() {
    let f = Fake::new();
    f.on("tailscale status --json", status("NeedsLogin"))
        .on("tailscale status --json", status("Running"))
        .on("tailscale debug prefs", out(0, r#"{"OperatorUser":""}"#, ""))
        .on("sudo -A tailscale set --operator=chris", out(0, "", ""))
        .on_stream(
            "tailscale up",
            &["", "To authenticate, visit:", "\thttps://login.tailscale.com/a/abc123", "Success."],
            0,
        );
    let mut setup = SetupState::new("chris", false);
    let mut ui = Ui { answer: true, ..Ui::default() };
    assert_eq!(prepare(&f, &mut setup, &mut ui, Some(Path::new(ASKPASS)), &|| false), Outcome::Ready);
    assert_eq!(ui.consents.len(), 1, "one question for all steps");
    assert_eq!(
        ui.consents[0],
        ["let chris run Tailscale and its Serve without sudo", "open a Tailscale login page in your browser if needed"]
    );
    assert_eq!(f.env_of("sudo -A tailscale set --operator=chris"), [("LC_ALL".to_string(), "C".to_string()), ("SUDO_ASKPASS".to_string(), ASKPASS.to_string())]);
    assert_eq!(ui.opened, ["https://login.tailscale.com/a/abc123"]);
    assert_eq!(ui.pending.first(), Some(&Some(("log in to Tailscale".into(), "https://login.tailscale.com/a/abc123".into()))));
    assert_eq!(ui.pending.last(), Some(&None));
    assert!(setup.steps_done.contains("operator") && setup.steps_done.contains("login"));
    assert_eq!(setup.agreed, Some(true));
}

#[test]
fn a_no_stops_setup_for_good_and_runs_nothing() {
    let f = Fake::new();
    f.on("tailscale status --json", status("Running")).on("tailscale debug prefs", out(0, "{}", ""));
    let mut setup = SetupState::new("chris", false);
    let mut ui = Ui::default(); // says no
    let got = prepare(&f, &mut setup, &mut ui, None, &|| false);
    assert_eq!(got, Outcome::Failed { why: "chris may not run Tailscale (setup declined)".into(), retry: false });
    assert_eq!(setup.agreed, Some(false));
    assert!(!f.ran().iter().any(|c| c.starts_with("sudo")), "{:?}", f.ran());
    // the next try (a minute later) does not ask again
    let _ = prepare(&f, &mut setup, &mut ui, None, &|| false);
    assert_eq!(ui.consents.len(), 1);
}

#[test]
fn install_runs_the_official_script_once() {
    let f = Fake::new();
    *f.installed.lock().unwrap() = vec![false, false];
    f.on(&format!("sudo -A sh -c {INSTALL_SH}"), out(0, "", ""));
    let mut setup = SetupState::new("chris", false);
    let mut ui = Ui { answer: true, ..Ui::default() };
    let got = prepare(&f, &mut setup, &mut ui, None, &|| false);
    assert_eq!(got, Outcome::Failed { why: "Tailscale did not install".into(), retry: false });
    assert_eq!(ui.consents[0].len(), 4);
    assert!(ui.progress.contains(&"installing Tailscale…".to_string()));
    // a second try in the same "on": the step does not run again
    *f.installed.lock().unwrap() = vec![false];
    let got = prepare(&f, &mut setup, &mut ui, None, &|| false);
    assert_eq!(got, Outcome::Failed { why: "Tailscale setup: installing Tailscale did not help".into(), retry: false });
    assert_eq!(f.ran().iter().filter(|c| c.contains("install.sh")).count(), 1);
}

#[test]
fn off_in_settings_or_waiting_for_approval_is_retried_not_forced() {
    let ready = |bs: &str| {
        let f = Fake::new();
        f.on("tailscale status --json", status(bs)).on("tailscale debug prefs", out(0, r#"{"OperatorUser":"chris"}"#, ""));
        f
    };
    let mut ui = Ui::default();
    let got = prepare(&ready("Stopped"), &mut SetupState::new("chris", true), &mut ui, None, &|| false);
    assert_eq!(got, Outcome::Failed { why: "Tailscale is off (turned off in Settings > Remote)".into(), retry: true });
    // on again some other way: the setting follows
    let mut setup = SetupState::new("chris", true);
    assert_eq!(prepare(&ready("Running"), &mut setup, &mut ui, None, &|| false), Outcome::Ready);
    assert!(ui.back_on && !setup.tailscale_off);
    let got = prepare(&ready("NeedsMachineAuth"), &mut SetupState::new("chris", false), &mut ui, None, &|| false);
    assert!(matches!(got, Outcome::Failed { retry: true, .. }), "{got:?}");
    assert_eq!(ui.pending.last(), Some(&Some(("approve this computer in Tailscale".into(), MACHINES_URL.into()))));
    assert!(ui.consents.is_empty());
}

#[test]
fn a_status_that_times_out_or_does_not_run_is_retried_but_a_failed_step_is_not() {
    // `tailscale status --json` killed after 10 s: tailscaled half up
    let f = Fake::new();
    f.on("tailscale status --json", RunOut { code: None, stdout: String::new(), stderr: String::new() });
    let got = prepare(&f, &mut SetupState::new("chris", false), &mut Ui::default(), None, &|| false);
    assert_eq!(
        got,
        Outcome::Failed { why: "Tailscale setup: tailscale status timed out after 10 seconds".into(), retry: true }
    );
    // the runner could not start it at all (the fake says "unexpected")
    let f = Fake::new();
    let got = prepare(&f, &mut SetupState::new("chris", false), &mut Ui::default(), None, &|| false);
    assert!(matches!(&got, Outcome::Failed { retry: true, why } if why.starts_with("Tailscale setup: ")), "{got:?}");
    // a sudo step that fails (password refused) still needs the user
    let f = Fake::new();
    f.on("tailscale status --json", status("Running"))
        .on("tailscale debug prefs", out(0, "{}", ""))
        .on("sudo -A tailscale set --operator=chris", out(1, "", "sudo: no password was provided"));
    let mut ui = Ui { answer: true, ..Ui::default() };
    let got = prepare(&f, &mut SetupState::new("chris", false), &mut ui, None, &|| false);
    assert_eq!(got, Outcome::Failed { why: "Tailscale setup: sudo: no password was provided".into(), retry: false });
}

#[test]
fn a_daemon_that_does_not_answer_is_started_with_consent() {
    let f = Fake::new();
    f.on("tailscale status --json", out(1, "", "failed to connect to local tailscaled"))
        .on("tailscale status --json", status("Running"))
        .on("systemctl is-active tailscaled", out(3, "inactive\n", ""))
        .on("sudo -A systemctl enable --now tailscaled", out(0, "", ""))
        .on("tailscale debug prefs", out(0, r#"{"OperatorUser":"chris"}"#, ""));
    let mut ui = Ui { answer: true, ..Ui::default() };
    assert_eq!(prepare(&f, &mut SetupState::new("chris", false), &mut ui, None, &|| false), Outcome::Ready);
    assert_eq!(ui.consents[0][0], "start the Tailscale service");
}

#[test]
fn serve_asks_for_the_password_once_when_it_must_be_root() {
    let f = Fake::new();
    let serve = format!("tailscale serve --bg {DOOR}");
    f.on("tailscale status --json", status("Running"))
        .on("tailscale serve status --json", out(0, "{}", ""))
        .on(&serve, out(1, "", "serve: must be root, or be an operator and use a socket you own"))
        .on(&format!("sudo -A -p {SERVE_PROMPT} {serve}"), out(0, "Available within your tailnet:\n\nhttps://box.tail1.ts.net/\n", ""));
    let mut setup = SetupState::new("chris", false);
    let mut ui = Ui::default();
    let got = publish(&f, DOOR, &mut setup, &mut ui, Some(Path::new(ASKPASS)));
    assert_eq!(got, Outcome::Online { url: "https://box.tail1.ts.net/".into(), owner: "me@example.com".into() });
    assert!(ui.progress.contains(&"asking for your password".to_string()));
    // once per "on": the next refusal is said, not asked again
    let got = publish(&f, DOOR, &mut setup, &mut ui, None);
    assert_eq!(
        got,
        Outcome::Failed { why: "serve: must be root, or be an operator and use a socket you own".into(), retry: false }
    );
    assert_eq!(f.ran().iter().filter(|c| c.starts_with("sudo")).count(), 1);
}

/// Serve takes a door that it cannot open, and says 502 to every visitor:
/// that is not "on".
#[test]
fn an_address_that_does_not_reach_tabit_is_a_failure() {
    let curl = "curl -q -s -o /dev/null -m 5 --noproxy * -w %{http_code} https://box.tail1.ts.net/";
    let door = "http://127.0.0.1:47810/serve-0123456789abcdef";
    // it was mapped to the socket before: the new door takes its place
    let before = json!({ "Web": { "box.tail1.ts.net:443": { "Handlers": { "/": { "Proxy": DOOR } } } } });
    for (code, on) in [("502", false), ("403", true), ("000", true)] {
        let f = Fake::new();
        f.on("tailscale status --json", status("Running"))
            .on("tailscale serve status --json", out(0, &before.to_string(), ""))
            .on(&format!("tailscale serve --bg {door}"), out(0, "Available within your tailnet:\n\nhttps://box.tail1.ts.net/\n", ""))
            .on(curl, out(0, code, ""));
        let got = publish(&f, door, &mut SetupState::default(), &mut Ui::default(), None);
        assert_eq!(matches!(got, Outcome::Online { .. }), on, "{code}: {got:?}");
        if !on {
            assert!(matches!(&got, Outcome::Failed { retry: true, why } if why.contains("cannot reach tabit")), "{got:?}");
        }
        assert!(f.ran().iter().any(|c| c == &format!("tailscale serve --bg {door}")));
    }
}

#[test]
fn serve_already_mapped_or_not_enabled_for_the_tailnet() {
    let served = json!({ "Web": { "box.tail1.ts.net:443": { "Handlers": { "/": { "Proxy": DOOR } } } } });
    let f = Fake::new();
    f.on("tailscale status --json", status("Running")).on("tailscale serve status --json", out(0, &served.to_string(), ""));
    let got = publish(&f, DOOR, &mut SetupState::default(), &mut Ui::default(), None);
    assert_eq!(got, Outcome::Online { url: "https://box.tail1.ts.net/".into(), owner: "me@example.com".into() });
    assert!(!f.ran().iter().any(|c| c.starts_with("tailscale serve --bg")));

    let f = Fake::new();
    let link = "https://login.tailscale.com/f/serve?node=abc";
    f.on("tailscale status --json", status("Running"))
        .on("tailscale serve status --json", out(0, "{}", ""))
        .on(
            &format!("tailscale serve --bg {DOOR}"),
            RunOut { code: None, stdout: format!("Serve is not enabled on your tailnet.\nTo enable, visit:\n\n         {link}\n"), stderr: String::new() },
        );
    let (mut setup, mut ui) = (SetupState::default(), Ui::default());
    for _ in 0..2 {
        let got = publish(&f, DOOR, &mut setup, &mut ui, None);
        assert!(matches!(&got, Outcome::Failed { retry: true, why } if why.contains(link)), "{got:?}");
    }
    assert_eq!(ui.opened, [link], "the page opens once, not at every retry");
    assert_eq!(ui.pending.last(), Some(&Some(("turn on Serve for your tailnet".into(), link.into()))));

    let f = Fake::new();
    f.on("tailscale status --json", out(0, r#"{"BackendState":"Running","Self":{"UserID":1},"User":null}"#, ""));
    let got = publish(&f, DOOR, &mut SetupState::default(), &mut Ui::default(), None);
    assert_eq!(got, Outcome::Failed { why: "Tailscale is not logged in here".into(), retry: true });
}

#[test]
fn up_runs_the_full_command_tailscale_suggests_and_account_commands_fall_back_to_sudo() {
    let f = Fake::new();
    f.on(
        "tailscale up",
        out(1, "", "Error: changing settings via 'tailscale up' requires mentioning all\nnon-default flags. To proceed, either re-run your command with --reset or\nuse the command below to explicitly mention the current value of\nall non-default settings:\n\n\ttailscale up --exit-node=100.64.0.1 --hostname='my box'\n"),
    )
    .on("tailscale up --exit-node=100.64.0.1 --hostname=my box", out(0, "", ""));
    assert_eq!(up(&f, None), Ok(()));
    assert_eq!(f.ran().last().unwrap(), "tailscale up --exit-node=100.64.0.1 --hostname=my box");

    let f = Fake::new();
    f.on("tailscale logout", out(1, "", "Access denied: logout access denied"))
        .on("sudo -A tailscale logout", out(0, "ok", ""));
    let cmd: Vec<String> = vec!["tailscale".into(), "logout".into()];
    assert_eq!(account_cmd(&f, &cmd, Duration::from_secs(30), Some(Path::new(ASKPASS))), Ok("ok".into()));
    let f = Fake::new();
    f.on("tailscale logout", out(1, "", "something else\nbroke"));
    assert_eq!(account_cmd(&f, &cmd, Duration::from_secs(30), None), Err("broke".into()));
}

#[test]
fn login_with_another_account_uses_sudo_when_not_operator() {
    let f = Fake::new();
    f.on("tailscale debug prefs", out(0, r#"{"OperatorUser":"root"}"#, ""))
        .on_stream("sudo -A tailscale login", &["visit https://login.tailscale.com/a/x1", "again https://login.tailscale.com/a/x1"], 0);
    let mut urls = Vec::new();
    let got = login(&f, Some(Path::new(ASKPASS)), "chris", Duration::from_secs(600), &mut |u| urls.push(u.to_string()), &|| false);
    assert_eq!(got, Ok(()));
    assert_eq!(urls, ["https://login.tailscale.com/a/x1"]);
    assert_eq!(f.env_of("sudo -A tailscale login"), [("SUDO_ASKPASS".to_string(), ASKPASS.to_string())]);

    let f = Fake::new();
    f.on("tailscale debug prefs", out(0, r#"{"OperatorUser":"chris"}"#, "")).on_stream("tailscale login", &[], 1);
    let got = login(&f, None, "chris", Duration::from_secs(600), &mut |_| {}, &|| false);
    assert_eq!(got, Err("the login did not finish".into()));
}

#[test]
fn the_system_runner_keeps_output_and_stops_late_programs() {
    // harmless shell commands only: the real runner, not tailscale
    let r = SystemRunner;
    let sh = |s: &str| vec!["sh".to_string(), "-c".into(), s.into()];
    let o = r.run(&sh("echo out; echo err >&2; exit 3"), &[("X".into(), "1".into())], Duration::from_secs(10)).unwrap();
    assert_eq!(o, out(3, "out\n", "err\n"));
    let o = r.run(&sh("echo early; exec sleep 5"), &[], Duration::from_millis(300)).unwrap();
    assert_eq!((o.code, o.stdout.as_str()), (None, "early\n"));
    let mut lines = Vec::new();
    let code = r.stream(&sh("echo a; echo b >&2; echo $X"), &[("X".into(), "c".into())], Duration::from_secs(10), &mut |l| lines.push(l.to_string()), &|| false);
    assert_eq!((code, lines), (Ok(Some(0)), vec!["a".to_string(), "b".into(), "c".into()]));
    let code = r.stream(&sh("echo go; exec sleep 5"), &[], Duration::from_secs(10), &mut |_| {}, &|| true);
    assert_eq!(code, Ok(None));
    assert!(r.which("sh"));
}

#[test]
fn turning_remote_off_ends_setup_and_a_waiting_login() {
    use std::sync::atomic::{AtomicBool, Ordering};
    // off before a sudo step: nothing runs
    let f = Fake::new();
    f.on("tailscale status --json", status("Running")).on("tailscale debug prefs", out(0, "{}", ""));
    let mut ui = Ui { answer: true, ..Ui::default() };
    let got = prepare(&f, &mut SetupState::new("chris", false), &mut ui, None, &|| true);
    assert_eq!(got, Outcome::Failed { why: "Tailscale setup: Remote was turned off".into(), retry: false });
    assert!(!f.ran().iter().any(|c| c.starts_with("sudo")));

    // off while `tailscale up` waits for the login: the runner is told to stop it
    struct Watch(AtomicBool);
    impl Runner for Watch {
        fn run(&self, argv: &[String], _e: &[(String, String)], _t: Duration) -> Result<RunOut, String> {
            Ok(match argv.join(" ").as_str() {
                "tailscale status --json" => status("NeedsLogin"),
                _ => out(0, r#"{"OperatorUser":"chris"}"#, ""),
            })
        }
        fn stream(
            &self,
            _a: &[String],
            _e: &[(String, String)],
            _t: Duration,
            _l: &mut dyn FnMut(&str),
            cancel: &(dyn Fn() -> bool + Sync),
        ) -> Result<Option<i32>, String> {
            self.0.store(cancel(), Ordering::SeqCst);
            Ok(None)
        }
        fn which(&self, _p: &str) -> bool {
            true
        }
    }
    let w = Watch(AtomicBool::new(false));
    let off = AtomicBool::new(false);
    struct Flip<'a>(&'a AtomicBool, Ui);
    impl SetupUi for Flip<'_> {
        fn consent(&mut self, s: &[String]) -> bool {
            self.1.consent(s)
        }
        fn progress(&mut self, t: &str) {
            if t.starts_with("log in") {
                self.0.store(true, Ordering::SeqCst); // the user turns Remote off now
            }
        }
        fn pending(&mut self, _w: Option<(&str, &str)>) {}
        fn open_url(&mut self, _u: &str) {}
        fn tailscale_back_on(&mut self) {}
    }
    let mut flip = Flip(&off, Ui { answer: true, ..Ui::default() });
    let got = prepare(&w, &mut SetupState::new("chris", false), &mut flip, None, &|| off.load(Ordering::SeqCst));
    assert!(w.0.load(Ordering::SeqCst), "the login wait saw the cancel");
    assert_eq!(got, Outcome::Failed { why: "Tailscale login: did not finish".into(), retry: false });
}

#[test]
fn unpublish_only_turns_off_serve_when_mapped_to_our_socket() {
    let other = json!({ "Web": { "box.tail1.ts.net:443": { "Handlers": { "/": { "Proxy": "http://127.0.0.1:8080" } } } } });
    let f = Fake::new();
    f.on("tailscale serve status --json", out(0, &other.to_string(), ""));
    unpublish_if_ours(&f, DOOR);
    assert!(!f.ran().iter().any(|c| c.contains("--https=443 off")), "{:?}", f.ran());

    let ours = json!({ "Web": { "box.tail1.ts.net:443": { "Handlers": { "/": { "Proxy": DOOR } } } } });
    let f = Fake::new();
    f.on("tailscale serve status --json", out(0, &ours.to_string(), ""))
        .on("tailscale serve --https=443 off", out(0, "", ""));
    unpublish_if_ours(&f, DOOR);
    assert!(f.ran().iter().any(|c| c == "tailscale serve --https=443 off"), "{:?}", f.ran());
}

#[test]
fn empty_username_never_runs_operator_clear() {
    let f = Fake::new();
    f.on("tailscale status --json", status("Running"))
        .on("tailscale debug prefs", out(0, r#"{"OperatorUser":"chris"}"#, ""));
    let mut ui = Ui { answer: true, ..Ui::default() };
    let got = prepare(&f, &mut SetupState::new("", false), &mut ui, None, &|| false);
    assert!(matches!(got, Outcome::Failed { retry: false, .. }), "{got:?}");
    assert!(!f.ran().iter().any(|c| c.contains("--operator=")), "{:?}", f.ran());
}

#[test]
fn a_refused_password_is_not_asked_for_twice() {
    for (code, said, want) in [
        (Some(1), "sudo: no password was provided\nsudo: a password is required", "sudo: a password is required"),
        (Some(1), "sudo: 3 incorrect password attempts", "sudo: 3 incorrect password attempts"),
        (Some(1), "chris is not in the sudoers file.  This incident will be reported.", "not in the sudoers file"),
        (None, "", "no answer in 15 minutes"),
    ] {
        let f = Fake::new();
        *f.installed.lock().unwrap() = vec![false];
        f.on(&format!("sudo -A sh -c {INSTALL_SH}"), RunOut { code, stdout: String::new(), stderr: said.into() });
        let mut ui = Ui { answer: true, ..Ui::default() };
        let got = prepare(&f, &mut SetupState::new("chris", false), &mut ui, None, &|| false);
        let Outcome::Failed { why, retry: false } = got else { panic!("{got:?}") };
        assert!(why.contains(want) && !why.contains("apt"), "{why}");
        assert_eq!(f.ran().iter().filter(|c| c.starts_with("sudo")).count(), 1, "{:?}", f.ran());
    }
}

#[test]
fn no_download_says_so_and_a_slow_password_has_time() {
    let f = Fake::new();
    *f.installed.lock().unwrap() = vec![false];
    let why = "could not download https://tailscale.com/install.sh: is this computer online?";
    f.on(&format!("sudo -A sh -c {INSTALL_SH}"), out(91, "", &format!("curl: (6) Could not resolve host\n{why}\n")))
        .on("sudo -A apt-get install -y tailscale", out(100, "", "E: Unable to locate package tailscale"));
    let mut ui = Ui { answer: true, ..Ui::default() };
    let got = prepare(&f, &mut SetupState::new("chris", false), &mut ui, None, &|| false);
    let Outcome::Failed { why: said, retry: false } = got else { panic!("{got:?}") };
    assert!(said.ends_with(why), "the real reason, not apt's: {said}");
    assert!(PASSWORD_WAIT >= Duration::from_secs(300));
    // the window left open: said in words, not "tailscale set ... timed out"
    let f = Fake::new();
    f.on("tailscale status --json", status("Running"))
        .on("tailscale debug prefs", out(0, "{}", ""))
        .on("sudo -A tailscale set --operator=chris", RunOut { code: None, ..Default::default() });
    let got = prepare(&f, &mut SetupState::new("chris", false), &mut ui, None, &|| false);
    assert!(matches!(&got, Outcome::Failed { why, .. } if why.contains("no answer in 5 minutes")), "{got:?}");
}

#[test]
fn a_mac_is_told_what_to_do_and_nothing_is_run_with_sudo() {
    let go = |f: &Fake| {
        let mut ui = Ui { answer: true, ..Ui::default() };
        let got = prepare(f, &mut SetupState::new("chris", false), &mut ui, None, &|| false);
        assert!(!f.ran().iter().any(|c| c.contains("sudo") || c.contains("systemctl")), "{:?}", f.ran());
        assert!(ui.consents.is_empty(), "nothing to agree to");
        got
    };
    let f = Fake { mac: true, ..Fake::new() };
    *f.installed.lock().unwrap() = vec![false];
    assert!(matches!(go(&f), Outcome::Failed { why, retry: false } if why.contains("brew install tailscale")));
    let f = Fake { mac: true, ..Fake::new() };
    f.on("tailscale status --json", out(1, "", "failed to connect to local Tailscale service"));
    assert!(matches!(go(&f), Outcome::Failed { why, retry: true } if why.contains("start it") && why.contains("failed to connect")));
    let f = Fake { mac: true, ..Fake::new() };
    f.on("tailscale status --json", status("Running"));
    assert!(matches!(go(&f), Outcome::Ready));
}

#[test]
fn the_install_script_goes_through_a_file() {
    // real sh, fake curl / wget: only what is on this PATH can run
    let dir = std::env::temp_dir().join(format!("tabit-install-sh-{}", std::process::id()));
    let put = |name: &str, body: &str| {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    std::fs::create_dir_all(&dir).unwrap();
    for t in ["mktemp", "rm", "cat"] {
        let real = ["/usr/bin", "/bin"].iter().map(|d| format!("{d}/{t}")).find(|p| std::path::Path::new(p).exists()).unwrap();
        put(t, &format!("exec {real} \"$@\""));
    }
    put("sh", "exec /bin/sh \"$@\"");
    let go = || {
        let o = std::process::Command::new("/bin/sh").args(["-c", INSTALL_SH]).env_clear().env("PATH", &dir).output().unwrap();
        (o.status.code(), String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&o.stderr).into_owned())
    };
    let (code, _, err) = go();
    assert!(code == Some(90) && err.starts_with("needs curl or wget"), "{code:?} {err}");
    put("wget", "echo 'echo by-wget' > \"$2\"");
    assert_eq!(go().1, "by-wget\n");
    put("curl", "echo 'curl: (6) no host' >&2; exit 6");
    let (code, _, err) = go();
    assert!(code == Some(91) && err.trim().lines().last().unwrap().starts_with("could not download"), "{code:?} {err}");
    put("curl", "echo 'echo by-curl; exit 7' > \"$4\"");
    let (code, said, _) = go();
    assert_eq!((code, said.as_str()), (Some(7), "by-curl\n"), "the script's own result counts");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_login_page_left_open_offers_a_new_one() {
    let f = Fake::new();
    f.on("tailscale status --json", status("NeedsLogin"))
        .on("tailscale debug prefs", out(0, r#"{"OperatorUser":"chris"}"#, ""))
        .on_stream("tailscale up", &["To authenticate, visit:", "", "\thttps://login.tailscale.com/a/x1"], KILLED);
    let mut ui = Ui { answer: true, ..Ui::default() };
    let got = prepare(&f, &mut SetupState::new("chris", false), &mut ui, None, &|| false);
    assert!(matches!(&got, Outcome::Failed { why, retry: false } if why.contains("within 10 minutes") && !why.contains("login.tailscale.com")), "{got:?}");
    assert_eq!(ui.pending.last(), Some(&None), "the dead page is not offered");
}

#[test]
fn own_phones_are_found_and_others_are_not() {
    let st = json!({"BackendState": "Running", "Self": {"UserID": 1, "DNSName": "box.t.ts.net.", "Online": true}, "User": {"1": {"LoginName": "me@x"}}, "Peer": {
        "a": {"UserID": 1, "OS": "android", "HostName": "Pixel", "DNSName": "pixel.t.ts.net.", "Online": false, "TailscaleIPs": ["100.1.1.1"]},
        "b": {"UserID": 1, "OS": "iOS", "HostName": "localhost", "DNSName": "iphone.t.ts.net.", "Online": true, "TailscaleIPs": ["100.1.1.2", "fd7a::2"]},
        "c": {"UserID": 2, "OS": "iOS", "DNSName": "other.t.ts.net.", "Online": true},
        "d": {"UserID": 1, "OS": "macOS", "DNSName": "mac.t.ts.net.", "Online": true},
    }});
    let got = phones(&st);
    assert_eq!(got.iter().map(|p| (p.name.as_str(), p.online)).collect::<Vec<_>>(), [("iphone", true), ("pixel", false)]);
    assert_eq!(got[0].ips, ["100.1.1.2", "fd7a::2"]);
    assert!(phones(&json!({"BackendState": "NeedsLogin", "Peer": null})).is_empty());
}

#[test]
fn a_published_remote_is_watched_without_changing_anything() {
    let q = "tailscale status --json --peers=false";
    let ask = |o: RunOut| {
        let f = Fake::new();
        f.on(q, o);
        let got = still_up(&f);
        assert_eq!(f.ran(), [q], "only asks");
        got
    };
    assert_eq!(ask(status("Running")), Some(Ok("me@example.com".into())));
    assert_eq!(ask(status("Starting")), None);
    assert_eq!(ask(RunOut::default()), None, "timed out: no clear answer");
    assert!(matches!(ask(status("Stopped")), Some(Err(w)) if w.contains("turned off")));
    assert!(matches!(ask(status("NeedsLogin")), Some(Err(w)) if w.contains("logged out")));
    assert!(matches!(ask(out(1, "", "failed to connect to local tailscaled")), Some(Err(_))));
}
