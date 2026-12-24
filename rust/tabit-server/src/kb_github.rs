//! GitHub for the knowledge base's guide: log in, make a private repository
//! or list the ones there are. All of it through `gh`, GitHub's own tool,
//! which also keeps the login: tabit never sees a password or a token.

use crate::tailscale::{RunOut, Runner};
use regex::Regex;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

const NET: Duration = Duration::from_secs(30);
/// GitHub's code is good for 15 minutes.
const LOGIN_WAIT: Duration = Duration::from_secs(15 * 60);
pub const DEVICE_URL: &str = "https://github.com/login/device";

#[derive(Debug, Clone, PartialEq)]
pub struct Repo {
    /// `owner/name`
    pub name: String,
    pub private: bool,
}

fn own_tool(share: &Path) -> PathBuf {
    share.join("bin/gh")
}

/// The computer's `gh`, or the one `get_tool` fetched.
pub fn tool(r: &dyn Runner, share: &Path) -> Option<String> {
    if r.which("gh") {
        return Some("gh".into());
    }
    let own = own_tool(share);
    own.is_file().then(|| own.to_string_lossy().into_owned())
}

fn run(r: &dyn Runner, words: &[&str], time: Duration) -> Result<RunOut, String> {
    let argv: Vec<String> = words.iter().map(|w| w.to_string()).collect();
    let env: Vec<(String, String)> = [("GH_PROMPT_DISABLED", "1"), ("NO_COLOR", "1"), ("GH_NO_UPDATE_NOTIFIER", "1"), ("LC_ALL", "C")].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    r.run(&argv, &env, time)
}

fn said(o: &RunOut) -> String {
    if o.code.is_none() {
        return "GitHub did not answer. Is the network up?".into();
    }
    let t = o.both();
    let low = t.to_lowercase();
    if low.contains("could not resolve") || low.contains("no such host") || low.contains("dial tcp") || low.contains("error connecting") {
        return "GitHub cannot be reached. Is the network up?".into();
    }
    t.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("GitHub's tool failed").chars().take(240).collect()
}

/// Who is logged in; None: nobody. Err: GitHub cannot be asked now.
pub fn who(r: &dyn Runner, gh: &str) -> Result<Option<String>, String> {
    let o = run(r, &[gh, "api", "user", "--jq", ".login"], NET)?;
    let name = o.stdout.trim().to_string();
    if o.ok() && !name.is_empty() {
        return Ok(Some(name));
    }
    let low = o.both().to_lowercase();
    // no login at all, or one that GitHub no longer takes
    if low.contains("gh auth login") || low.contains("gh_token") || low.contains("401") || low.contains("bad credentials") {
        return Ok(None);
    }
    Err(said(&o))
}

/// The user's own repositories, the latest used first.
pub fn repos(r: &dyn Runner, gh: &str) -> Result<Vec<Repo>, String> {
    let o = run(r, &[gh, "repo", "list", "--limit", "200", "--json", "nameWithOwner,isPrivate"], NET)?;
    if !o.ok() {
        return Err(said(&o));
    }
    let list: Vec<Value> = serde_json::from_str(o.stdout.trim()).map_err(|_| "GitHub's list could not be read".to_string())?;
    Ok(list
        .iter()
        .filter_map(|v| Some(Repo { name: v["nameWithOwner"].as_str()?.to_string(), private: v["isPrivate"].as_bool().unwrap_or(false) }))
        .collect())
}

/// A name GitHub takes as it is.
pub fn repo_name(typed: &str) -> Result<String, String> {
    let t = typed.trim();
    let ok = !t.is_empty() && t.len() <= 100 && !t.starts_with(['-', '.']) && t.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    if ok {
        Ok(t.to_string())
    } else {
        Err("The repository's name can have letters, digits, - _ and . only.".into())
    }
}

/// Make a new private repository; its `owner/name`.
pub fn create(r: &dyn Runner, gh: &str, owner: &str, name: &str) -> Result<String, String> {
    let name = repo_name(name)?;
    let o = run(r, &[gh, "repo", "create", &name, "--private"], NET)?;
    if o.ok() {
        return Ok(format!("{owner}/{name}"));
    }
    if o.both().to_lowercase().contains("already exists") {
        return Err(format!("You have a repository {name} already. Take another name, or pick it under \u{201c}Use one I have\u{201d}."));
    }
    Err(said(&o))
}

/// Log in with the browser. `on_code` gets the code to type there, and
/// whether the page must still be opened (an old gh opens it itself).
pub fn login(r: &dyn Runner, gh: &str, on_code: &mut dyn FnMut(&str, bool), cancel: &(dyn Fn() -> bool + Sync)) -> Result<(), String> {
    static CODE: OnceLock<Regex> = OnceLock::new();
    let code = CODE.get_or_init(|| Regex::new(r"\b([A-Z0-9]{4}-[A-Z0-9]{4})\b").unwrap());
    // an old gh (Ubuntu 22.04's) does not know --git-protocol, and needs it not
    let help = run(r, &[gh, "auth", "login", "--help"], NET)?.both();
    let mut argv: Vec<String> = [gh, "auth", "login", "--hostname", "github.com", "--web"].iter().map(|w| w.to_string()).collect();
    let new = help.contains("--git-protocol");
    if new {
        argv.extend(["--git-protocol".into(), "https".into()]);
    }
    if help.contains("--skip-ssh-key") {
        argv.push("--skip-ssh-key".into());
    }
    let env: Vec<(String, String)> = [("NO_COLOR", "1"), ("GH_NO_UPDATE_NOTIFIER", "1"), ("LC_ALL", "C")].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    let mut last = String::new();
    let rc = r.stream(
        &argv,
        &env,
        LOGIN_WAIT,
        &mut |l| {
            if let Some(c) = code.captures(l) {
                on_code(&c[1], new);
            } else if !l.trim().is_empty() {
                last = l.trim().chars().take(240).collect();
            }
        },
        cancel,
    )?;
    match rc {
        Some(0) => Ok(()),
        None if cancel() => Err(String::new()),
        None => Err("The code was not used in time. Try again.".into()),
        Some(_) if last.is_empty() => Err("The login did not work. Try again.".into()),
        Some(_) => Err(last),
    }
}

/// What git asks for a password when it talks to github.com: gh. Set in the
/// notes' own repository only, never for the whole computer.
pub fn helper(gh: &str) -> String {
    format!("!'{}' auth git-credential", gh.replace('\'', "'\\''"))
}

fn arch() -> Option<&'static str> {
    match std::env::consts::ARCH {
        "x86_64" => Some("amd64"),
        "aarch64" => Some("arm64"),
        "arm" => Some("armv6"),
        _ => None,
    }
}

/// Fetch GitHub's own tool into tabit's folder (about 13 MB, no password),
/// and check it against GitHub's list of sums.
pub fn get_tool(r: &dyn Runner, share: &Path) -> Result<String, String> {
    let arch = arch().ok_or("There is no GitHub tool for this kind of computer. Type the address of your repository instead.")?;
    let base = "https://github.com/cli/cli/releases";
    let o = run(r, &["curl", "-fsSLI", "-m", "20", "-o", "/dev/null", "-w", "%{url_effective}", &format!("{base}/latest")], NET)?;
    let tag = o.stdout.trim().rsplit('/').next().unwrap_or("").to_string();
    let ver = tag.strip_prefix('v').filter(|v| o.ok() && !v.is_empty() && v.chars().all(|c| c.is_ascii_digit() || c == '.')).ok_or("GitHub cannot be reached. Is the network up?")?.to_string();
    let tmp = share.join(format!("gh-download-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    let done = (|| {
        let file = format!("gh_{ver}_linux_{arch}.tar.gz");
        let (pack, sums) = (tmp.join(&file), tmp.join("sums"));
        for (name, to) in [(file.as_str(), &pack), (&format!("gh_{ver}_checksums.txt"), &sums)] {
            let o = run(r, &["curl", "-fsSL", "--proto-redir", "=https", "-m", "170", "-o", &to.to_string_lossy(), &format!("{base}/download/{tag}/{name}")], Duration::from_secs(180))?;
            if !o.ok() {
                return Err("The download did not work. Is the network up?".to_string());
            }
        }
        let want = fs::read_to_string(&sums).unwrap_or_default();
        let want = want.lines().filter_map(|l| l.split_once(char::is_whitespace)).find(|(_, n)| n.trim() == file).map(|(s, _)| s.to_lowercase());
        let got = run(r, &["sha256sum", &pack.to_string_lossy()], NET)?;
        if want.is_none() || got.stdout.split_whitespace().next().map(str::to_lowercase) != want {
            return Err("The download was damaged on the way. Try again.".into());
        }
        let inside = format!("gh_{ver}_linux_{arch}/bin/gh");
        let o = run(r, &["tar", "-xzf", &pack.to_string_lossy(), "-C", &tmp.to_string_lossy(), &inside], NET)?;
        if !o.ok() {
            return Err("The download could not be unpacked.".into());
        }
        let to = own_tool(share);
        fs::create_dir_all(to.parent().unwrap()).and_then(|()| fs::rename(tmp.join(&inside), &to)).map_err(|e| e.to_string())?;
        Ok(to.to_string_lossy().into_owned())
    })();
    let _ = fs::remove_dir_all(&tmp);
    done
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Answers by the first rule whose words are in the command.
    struct Fake(Vec<(&'static str, i32, &'static str)>, Mutex<Vec<String>>);
    impl Fake {
        fn new(rules: &[(&'static str, i32, &'static str)]) -> Self {
            Fake(rules.to_vec(), Mutex::new(Vec::new()))
        }
        fn find(&self, argv: &[String]) -> (i32, &'static str) {
            let line = argv.join(" ");
            self.1.lock().unwrap().push(line.clone());
            self.0.iter().find(|(w, _, _)| line.contains(w)).map_or((127, "no rule"), |(_, c, o)| (*c, *o))
        }
    }
    impl Runner for Fake {
        fn run(&self, argv: &[String], _: &[(String, String)], _: Duration) -> Result<RunOut, String> {
            let (c, o) = self.find(argv);
            let (out, err) = if c == 0 { (o, "") } else { ("", o) };
            Ok(RunOut { code: Some(c), stdout: out.into(), stderr: err.into() })
        }
        fn stream(&self, argv: &[String], _: &[(String, String)], _: Duration, on: &mut dyn FnMut(&str), _: &(dyn Fn() -> bool + Sync)) -> Result<Option<i32>, String> {
            let (c, o) = self.find(argv);
            o.lines().for_each(on);
            Ok(Some(c))
        }
        fn which(&self, _: &str) -> bool {
            true
        }
    }

    #[test]
    fn who_is_logged_in() {
        assert_eq!(who(&Fake::new(&[("api user", 0, "me\n")]), "gh"), Ok(Some("me".into())));
        for no in ["To get started with GitHub CLI, please run:  gh auth login", "gh: Bad credentials (HTTP 401)"] {
            assert_eq!(who(&Fake::new(&[("api user", 1, no)]), "gh"), Ok(None), "{no}");
        }
        let off = Fake::new(&[("api user", 1, "error connecting to api.github.com\ncheck your internet connection")]);
        assert!(who(&off, "gh").unwrap_err().contains("network"));
    }

    #[test]
    fn both_kinds_of_login() {
        let new = Fake::new(&[
            ("--help", 0, "  -p, --git-protocol string\n      --skip-ssh-key"),
            ("auth login", 0, "\n! One-time code (AB12-CD34) copied to clipboard\nOpen this URL to continue in your web browser: https://github.com/login/device\n"),
        ]);
        let mut got = Vec::new();
        login(&new, "gh", &mut |c, open| got.push((c.to_string(), open)), &|| false).unwrap();
        assert_eq!(got, [("AB12-CD34".to_string(), true)]);
        assert!(new.1.lock().unwrap()[1].ends_with("--web --git-protocol https --skip-ssh-key"));
        let old = Fake::new(&[("--help", 0, "  -w, --web"), ("auth login", 1, "! First copy your one-time code: ZZ99-0000\n- Press Enter to open\nexpired")]);
        let mut got = Vec::new();
        assert_eq!(login(&old, "gh", &mut |c, open| got.push((c.to_string(), open)), &|| false), Err("expired".into()));
        assert_eq!(got, [("ZZ99-0000".to_string(), false)]);
        assert!(!old.1.lock().unwrap()[1].contains("--git-protocol"));
    }

    #[test]
    #[ignore = "fetches 13 MB from GitHub"]
    fn the_real_download() {
        let d = PathBuf::from(std::env::var("TABIT_GH_TRY").unwrap());
        let gh = get_tool(&crate::tailscale::SystemRunner, &d).unwrap();
        let out = std::process::Command::new(&gh).arg("--version").output().unwrap();
        println!("{gh}: {}", String::from_utf8_lossy(&out.stdout));
        assert!(out.status.success() && fs::read_dir(&d).unwrap().count() == 1);
    }

    #[test]
    fn repositories() {
        let f = Fake::new(&[
            ("repo list", 0, r#"[{"isPrivate":true,"nameWithOwner":"me/notes"},{"isPrivate":false,"nameWithOwner":"me/site"}]"#),
            ("repo create notes", 1, "GraphQL: Name already exists on this account (createRepository)"),
            ("repo create kb", 0, "https://github.com/me/kb"),
        ]);
        assert_eq!(repos(&f, "gh").unwrap(), [Repo { name: "me/notes".into(), private: true }, Repo { name: "me/site".into(), private: false }]);
        assert_eq!(create(&f, "gh", "me", "kb"), Ok("me/kb".into()));
        assert!(create(&f, "gh", "me", "notes").unwrap_err().contains("already"));
        for bad in ["", "--public", "a b", "a/b", ".x", "名"] {
            assert!(create(&f, "gh", "me", bad).unwrap_err().contains("letters"), "{bad}");
        }
        assert_eq!(helper("/a b/it's/gh"), "!'/a b/it'\\''s/gh' auth git-credential");
    }
}
