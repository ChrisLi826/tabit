//! Release version comparison, Stable/Develop/Python channel filter, and asset picker.

use serde::{Deserialize, Serialize};
use std::cmp::Ordering;

pub const TRUSTED_RELEASE_PREFIX: &str = "https://github.com/ChrisLi826/tabit/";

/// The version this build is, without the "v" (docs/releasing.md).
/// rust/Cargo.toml holds the first three digits, since Cargo takes no
/// fourth; a hotfix (v3.0.6.1) adds the fourth here, as tabit.py's
/// APP_VERSION does. Shown in Settings, `--version` and the phone, and
/// compared with the latest release by the update check.
pub const APP_VERSION: &str = "3.1.2";

/// The release codename (docs/releasing.md). Keep it equal to APP_CODENAME
/// in tabit.py when cutting a release.
pub const APP_CODENAME: &str = "Mutton Hot Pot + Small Sausage in Large Sausage";

/// "v3.0.3 · Turkey Rice + Tangyuan"; a pre-release says "Develop Preview".
pub fn version_label(version: &str) -> String {
    let name = if version.contains('-') { "Develop Preview" } else { APP_CODENAME };
    format!("v{version} · {name}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateChannel {
    Stable,
    Develop,
    /// The previous version, Python tabit 2 (a rollback).
    Python,
}

/// Normalize channel strings (`"develop"` -> Develop, `"python"` -> Python,
/// everything else -> Stable).
pub fn normalize_update_channel(val: &str) -> UpdateChannel {
    let v = val.trim();
    if v.eq_ignore_ascii_case("develop") {
        UpdateChannel::Develop
    } else if v.eq_ignore_ascii_case("python") {
        UpdateChannel::Python
    } else {
        UpdateChannel::Stable
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PreToken {
    Num(u64),
    Text(String),
}

impl Ord for PreToken {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (PreToken::Num(a), PreToken::Num(b)) => a.cmp(b),
            (PreToken::Num(_), PreToken::Text(_)) => Ordering::Less,
            (PreToken::Text(_), PreToken::Num(_)) => Ordering::Greater,
            (PreToken::Text(a), PreToken::Text(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreToken {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseVersion {
    core: [u64; 4],
    is_final: bool,
    pre: Vec<PreToken>,
}

impl Ord for ReleaseVersion {
    fn cmp(&self, other: &Self) -> Ordering {
        self.core
            .cmp(&other.core)
            .then_with(|| self.is_final.cmp(&other.is_final))
            .then_with(|| self.pre.cmp(&other.pre))
    }
}

impl PartialOrd for ReleaseVersion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn strip_git_describe_suffix(s: &str) -> &str {
    let base = s.strip_suffix("-dirty").unwrap_or(s);
    let Some(g_pos) = base.rfind("-g") else {
        return s;
    };
    let hash = &base[g_pos + 2..];
    if hash.is_empty() || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
        return s;
    }
    let before_g = &base[..g_pos];
    let Some(dash_pos) = before_g.rfind('-') else {
        return s;
    };
    let commits = &before_g[dash_pos + 1..];
    if !commits.is_empty() && commits.chars().all(|c| c.is_ascii_digit()) {
        &before_g[..dash_pos]
    } else {
        s
    }
}

/// Parse a release tag matching Python `_parse_release_version`.
pub fn parse_release_version(tag: &str) -> ReleaseVersion {
    let raw = tag.trim().trim_start_matches('v');
    let raw = strip_git_describe_suffix(raw);
    if raw.is_empty() {
        return ReleaseVersion {
            core: [0, 0, 0, 0],
            is_final: true,
            pre: Vec::new(),
        };
    }
    let (core_str, pre_str) = match raw.find('-') {
        Some(idx) => (&raw[..idx], &raw[idx + 1..]),
        None => (raw, ""),
    };
    let nums: Vec<u64> = core_str
        .split('.')
        .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()))
        .filter_map(|s| s.parse::<u64>().ok())
        .collect();
    if nums.is_empty() {
        return ReleaseVersion {
            core: [0, 0, 0, 0],
            is_final: true,
            pre: Vec::new(),
        };
    }
    let mut core = [0u64; 4];
    for (i, n) in nums.into_iter().take(4).enumerate() {
        core[i] = n;
    }
    if pre_str.is_empty() {
        return ReleaseVersion {
            core,
            is_final: true,
            pre: Vec::new(),
        };
    }
    let pre = pre_str
        .split(['.', '-'])
        .filter(|t| !t.is_empty())
        .map(|tok| {
            if tok.chars().all(|c| c.is_ascii_digit()) {
                PreToken::Num(tok.parse::<u64>().unwrap_or(0))
            } else {
                PreToken::Text(tok.to_ascii_lowercase())
            }
        })
        .collect();
    ReleaseVersion {
        core,
        is_final: false,
        pre,
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ReleaseAsset {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub browser_download_url: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ReleaseInfo {
    #[serde(default)]
    pub tag_name: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub tarball_url: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub assets: Vec<ReleaseAsset>,
}

/// Filter non-draft releases for `channel` and sort newest first. Stable is
/// the Rust (v3+) releases, Develop adds their pre-releases, and Python is
/// the v2 releases.
pub fn select_channel_releases(
    releases: &[ReleaseInfo],
    channel: UpdateChannel,
) -> Vec<ReleaseInfo> {
    let mut kept: Vec<ReleaseInfo> = releases
        .iter()
        .filter(|r| {
            if r.draft || r.tag_name.trim().is_empty() {
                return false;
            }
            let major = parse_release_version(&r.tag_name).core[0];
            match channel {
                UpdateChannel::Stable => !r.prerelease && major >= 3,
                UpdateChannel::Develop => major >= 3,
                UpdateChannel::Python => !r.prerelease && major == 2,
            }
        })
        .cloned()
        .collect();
    kept.sort_by(|a, b| {
        parse_release_version(&b.tag_name).cmp(&parse_release_version(&a.tag_name))
    });
    kept
}

/// Return trusted Linux tarball asset URL matching `machine` (e.g. `x86_64`), if present.
pub fn pick_release_asset(release: &ReleaseInfo, machine: &str) -> Option<String> {
    let arch = machine.trim().to_ascii_lowercase();
    let tokens: &[&str] = match arch.as_str() {
        "x86_64" | "amd64" => &["x86_64", "amd64"],
        "aarch64" | "arm64" => &["aarch64", "arm64"],
        "" => return None,
        other => {
            for asset in &release.assets {
                let name = asset.name.trim().to_ascii_lowercase();
                let url = asset.browser_download_url.trim();
                if name.contains("linux")
                    && name.contains(other)
                    && (name.ends_with(".tar.gz") || name.ends_with(".tgz"))
                    && url.starts_with(TRUSTED_RELEASE_PREFIX)
                {
                    return Some(url.to_string());
                }
            }
            return None;
        }
    };
    for asset in &release.assets {
        let name = asset.name.trim().to_ascii_lowercase();
        let url = asset.browser_download_url.trim();
        if name.contains("linux")
            && tokens.iter().any(|t| name.contains(t))
            && (name.ends_with(".tar.gz") || name.ends_with(".tgz"))
            && url.starts_with(TRUSTED_RELEASE_PREFIX)
        {
            return Some(url.to_string());
        }
    }
    None
}

/// The Mac pack of a release for `machine`, if it has one: Apple Silicon only.
pub fn pick_mac_asset(release: &ReleaseInfo, machine: &str) -> Option<String> {
    if !matches!(machine.trim(), "arm64" | "aarch64") {
        return None;
    }
    trusted_asset(release, MAC_ASSET_NAME)
}

/// What scripts/package-macos.sh makes; its checksum is in `<name>.sha256`.
pub const MAC_ASSET_NAME: &str = "tabit-macos-arm64.tar.gz";

/// The checksum file a release must carry before tabit installs one of its
/// prebuilt (native) assets: `sha256sum` output, one `<hex>  <file name>`
/// line per asset.
pub const CHECKSUM_ASSET_NAME: &str = "SHA256SUMS";

/// Source tarballs GitHub makes for a release (the Stable / Python path).
pub const TRUSTED_TARBALL_PREFIX: &str = "https://api.github.com/repos/ChrisLi826/tabit/tarball/";

/// The name of the file with the checksum of the asset `name`: the Mac pack
/// has one of its own, the others are in `SHA256SUMS`.
pub fn checksum_name_for(name: &str) -> String {
    if name == MAC_ASSET_NAME {
        format!("{name}.sha256")
    } else {
        CHECKSUM_ASSET_NAME.to_string()
    }
}

/// The download URL of the release's asset called `name`, when it has one
/// from the trusted repository.
pub fn trusted_asset(release: &ReleaseInfo, name: &str) -> Option<String> {
    release
        .assets
        .iter()
        .find(|a| {
            a.name.trim() == name
                && a.browser_download_url.trim().starts_with(TRUSTED_RELEASE_PREFIX)
        })
        .map(|a| a.browser_download_url.trim().to_string())
}

/// The asset name of a download URL (its last path part).
pub fn asset_name_of_url(url: &str) -> Option<&str> {
    url.rsplit('/').next().filter(|s| !s.is_empty())
}

/// The lower-case SHA-256 for `file_name` in `sha256sum` output, accepting
/// the text (`<hex>  name`) and binary (`<hex> *name`) forms. None when the
/// file is not listed or its line is malformed.
pub fn sha256_for(sums: &str, file_name: &str) -> Option<String> {
    for line in sums.lines() {
        let line = line.trim_end_matches('\r');
        let Some((hex, rest)) = line.split_once(char::is_whitespace) else {
            continue;
        };
        let name = rest.trim_start_matches([' ', '\t']);
        let name = name.strip_prefix('*').unwrap_or(name);
        if name == file_name
            && hex.len() == 64
            && hex.chars().all(|c| c.is_ascii_hexdigit())
        {
            return Some(hex.to_ascii_lowercase());
        }
    }
    None
}

#[cfg(test)]
mod tests {

    #[test]
    fn app_version_starts_with_the_crate_version() {
        // Cargo has the first three digits; a hotfix adds one more
        let crate_v = env!("CARGO_PKG_VERSION");
        let rest = APP_VERSION.strip_prefix(crate_v).expect("APP_VERSION starts with rust/Cargo.toml's version");
        // "", ".1", or ".1-rc.1" (a hotfix's pre-release; the workflow takes those)
        let digit = rest.strip_prefix('.').map(|r| r.split('-').next().unwrap_or(""));
        assert!(rest.is_empty() || digit.is_some_and(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_digit())), "{APP_VERSION}");
    }

    use super::*;

    #[test]
    fn checksum_asset_and_lines_are_read_strictly() {
        let rel = ReleaseInfo {
            tag_name: "v3.0.0-dev.1".into(),
            name: String::new(),
            draft: false,
            prerelease: true,
            tarball_url: String::new(),
            body: String::new(),
            assets: vec![
                ReleaseAsset { name: "SHA256SUMS".into(), browser_download_url: "https://evil.example/SHA256SUMS".into() },
                ReleaseAsset { name: "SHA256SUMS".into(), browser_download_url: format!("{TRUSTED_RELEASE_PREFIX}releases/download/v3/SHA256SUMS") },
            ],
        };
        assert_eq!(
            trusted_asset(&rel, CHECKSUM_ASSET_NAME).as_deref(),
            Some("https://github.com/ChrisLi826/tabit/releases/download/v3/SHA256SUMS")
        );
        let h = "a".repeat(64);
        let sums = format!("{}  other.tar.gz\n{}  tabit-linux-x86_64.tar.gz\n", "b".repeat(64), h.to_uppercase());
        assert_eq!(sha256_for(&sums, "tabit-linux-x86_64.tar.gz"), Some(h.clone()));
        assert_eq!(sha256_for(&format!("{h} *t.tgz"), "t.tgz"), Some(h.clone()));
        assert_eq!(sha256_for(&sums, "missing.tar.gz"), None);
        assert_eq!(sha256_for("abc  t.tgz", "t.tgz"), None);
        assert_eq!(asset_name_of_url("https://x/y/tabit-linux-x86_64.tar.gz"), Some("tabit-linux-x86_64.tar.gz"));
        assert_eq!(asset_name_of_url("https://x/y/"), None);
    }

    #[test]
    fn prerelease_ordering_matches_python() {
        let tags = [
            "v2.4.3",
            "v2.5.0",
            "v3.0.0-alpha.1",
            "v3.0.0-dev.1",
            "v3.0.0-dev.2",
            "v3.0.0-dev.10",
            "v3.0.0-rc.1",
            "v3.0.0",
            "v3.0.0.1",
        ];
        let mut parsed: Vec<(ReleaseVersion, &str)> = tags
            .iter()
            .rev()
            .map(|&t| (parse_release_version(t), t))
            .collect();
        parsed.sort_by(|a, b| a.0.cmp(&b.0));
        let ordered: Vec<&str> = parsed.into_iter().map(|(_, t)| t).collect();
        assert_eq!(ordered, tags);
        assert_eq!(
            parse_release_version("v2.5.0-3-g1234abcd-dirty"),
            parse_release_version("v2.5.0")
        );
    }

    #[test]
    fn channel_filter_and_asset_pick() {
        let rels = vec![
            ReleaseInfo {
                tag_name: "v3.0.0-dev.2".into(),
                name: "v3.0.0-dev.2".into(),
                draft: false,
                prerelease: true,
                tarball_url: "".into(),
                body: "".into(),
                assets: vec![ReleaseAsset {
                    name: "tabit-linux-x86_64.tar.gz".into(),
                    browser_download_url: format!(
                        "{TRUSTED_RELEASE_PREFIX}releases/download/v3.0.0-dev.2/tabit-linux-x86_64.tar.gz"
                    ),
                }],
            },
            ReleaseInfo {
                tag_name: "v2.5.0".into(),
                name: "v2.5.0".into(),
                draft: false,
                prerelease: false,
                tarball_url: "".into(),
                body: "".into(),
                assets: vec![],
            },
        ];
        let stable = select_channel_releases(&rels, UpdateChannel::Stable);
        assert!(stable.is_empty());

        let dev = select_channel_releases(&rels, UpdateChannel::Develop);
        assert_eq!(dev.len(), 1);
        assert_eq!(dev[0].tag_name, "v3.0.0-dev.2");
        assert!(pick_release_asset(&dev[0], "x86_64").is_some());
        assert!(pick_release_asset(&dev[0], "aarch64").is_none());
    }

    #[test]
    fn a_mac_takes_its_own_pack_and_checksum() {
        let at = |n: &str| format!("{TRUSTED_RELEASE_PREFIX}releases/download/v3.1.1.5/{n}");
        let asset = |n: &str, url: String| ReleaseAsset { name: n.into(), browser_download_url: url };
        let sum = "tabit-macos-arm64.tar.gz.sha256";
        let mut rel = mixed_releases().remove(0);
        rel.assets = ["tabit-linux-x86_64.tar.gz", CHECKSUM_ASSET_NAME, sum, MAC_ASSET_NAME].iter().map(|n| asset(n, at(n))).collect();
        assert_eq!(pick_mac_asset(&rel, "arm64"), Some(at(MAC_ASSET_NAME)));
        assert_eq!(pick_mac_asset(&rel, "x86_64"), None, "no pack for an Intel Mac");
        assert_eq!(checksum_name_for(MAC_ASSET_NAME), sum);
        assert_eq!(checksum_name_for("tabit-linux-x86_64.tar.gz"), CHECKSUM_ASSET_NAME);
        // Linux never gets the Mac's
        assert_eq!(pick_release_asset(&rel, "arm64"), None);
        rel.assets = vec![asset(MAC_ASSET_NAME, "https://evil.example/tabit-macos-arm64.tar.gz".into())];
        assert_eq!(pick_mac_asset(&rel, "arm64"), None);
    }

    fn mixed_releases() -> Vec<ReleaseInfo> {
        let rel = |tag: &str, draft: bool, prerelease: bool| ReleaseInfo {
            tag_name: tag.into(),
            name: tag.into(),
            draft,
            prerelease,
            tarball_url: "".into(),
            body: "".into(),
            assets: vec![],
        };
        vec![
            rel("v2.5.0.2", false, false),
            rel("v3.0.3-dev.1", false, true),
            rel("v3.0.3", false, false),
            rel("v3.0.4", true, false),
            rel("v2.5.0.1", false, false),
        ]
    }

    fn tags(rels: Vec<ReleaseInfo>) -> Vec<String> {
        rels.into_iter().map(|r| r.tag_name).collect()
    }

    #[test]
    fn stable_channel_is_rust_releases_only() {
        let got = tags(select_channel_releases(&mixed_releases(), UpdateChannel::Stable));
        assert_eq!(got, ["v3.0.3"]);
    }

    #[test]
    fn develop_channel_is_every_rust_release() {
        let got = tags(select_channel_releases(&mixed_releases(), UpdateChannel::Develop));
        assert_eq!(got, ["v3.0.3", "v3.0.3-dev.1"]);
    }

    #[test]
    fn python_channel_is_v2_releases() {
        let got = tags(select_channel_releases(&mixed_releases(), UpdateChannel::Python));
        assert_eq!(got, ["v2.5.0.2", "v2.5.0.1"]);
    }

    #[test]
    fn channel_names_normalize() {
        assert_eq!(normalize_update_channel("develop"), UpdateChannel::Develop);
        assert_eq!(normalize_update_channel(" Python "), UpdateChannel::Python);
        assert_eq!(normalize_update_channel("stable"), UpdateChannel::Stable);
        assert_eq!(normalize_update_channel(""), UpdateChannel::Stable);
        assert_eq!(normalize_update_channel("weird"), UpdateChannel::Stable);
    }
}
