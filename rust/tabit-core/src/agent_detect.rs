//! Herdr-compatible TOML agent-detection manifest evaluator.

use regex::{Regex, RegexBuilder};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use toml::Value;

#[derive(Debug, Clone, Default)]
pub struct DetectFlags {
    pub visible_idle: bool,
    pub visible_blocker: bool,
    pub visible_working: bool,
    pub skip_state_update: bool,
}

#[derive(Debug, Clone)]
pub struct Manifest {
    pub id: String,
    pub version: String,
    pub aliases: Vec<String>,
    pub raw: toml::map::Map<String, Value>,
}

/// Translate herdr `\x{HHHH}` hex escapes into Rust `\u{HHHH}` escapes.
pub fn herdr_regex_to_rust(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len());
    let bytes = pattern.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if i + 3 < bytes.len() && &bytes[i..i + 3] == b"\\x{" {
            if let Some(rel_end) = pattern[i + 3..].find('}') {
                let hex = &pattern[i + 3..i + 3 + rel_end];
                if !hex.is_empty() && hex.chars().all(|c| c.is_ascii_hexdigit()) {
                    out.push_str("\\u{");
                    out.push_str(hex);
                    out.push('}');
                    i += 3 + rel_end + 1;
                    continue;
                }
            }
        }
        let ch = pattern[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn compile_multiline_re(pattern: &str) -> Option<Regex> {
    let converted = herdr_regex_to_rust(pattern);
    RegexBuilder::new(&converted)
        .multi_line(true)
        .build()
        .or_else(|_| RegexBuilder::new(pattern).multi_line(true).build())
        .ok()
}

fn non_empty_lines(text: &str) -> Vec<&str> {
    text.lines().filter(|ln| !ln.trim().is_empty()).collect()
}

fn is_horizontal_rule_line(line: &str) -> bool {
    let s = line.trim();
    let mut count = 0usize;
    for ch in s.chars() {
        if !matches!(ch, '─' | '━' | '-' | '—' | '–') {
            return false;
        }
        count += 1;
    }
    count >= 3
}

fn is_plain_prompt_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    let Some(after) = trimmed.strip_prefix('❯') else {
        return false;
    };
    let rest = after.trim_start();
    let mut digits = 0usize;
    for ch in rest.chars() {
        if ch.is_ascii_digit() {
            digits += 1;
        } else {
            return !(digits > 0 && ch == '.');
        }
    }
    true
}

/// Extract screen region matching Python `agent_detect.extract_region`.
pub fn extract_region(text: &str, region: &str, osc_title: &str, osc_progress: &str) -> String {
    let r = if region.trim().is_empty() {
        "whole_recent"
    } else {
        region.trim()
    };
    if r == "osc_title" {
        return osc_title.to_string();
    }
    if r == "osc_progress" {
        return osc_progress.to_string();
    }
    if text.is_empty() {
        return String::new();
    }
    if r == "whole_recent" || r == "whole" {
        return text.to_string();
    }
    if let Some(inner) = r
        .strip_prefix("bottom_non_empty_lines(")
        .and_then(|s| s.strip_suffix(')'))
    {
        if let Ok(n) = inner.trim().parse::<usize>() {
            let ne = non_empty_lines(text);
            if ne.is_empty() || n == 0 {
                return String::new();
            }
            let start = ne.len().saturating_sub(n);
            return format!("{}\n", ne[start..].join("\n"));
        }
    }
    let lines: Vec<&str> = text.lines().collect();
    if r == "after_last_horizontal_rule" {
        if let Some(idx) = lines.iter().rposition(|ln| is_horizontal_rule_line(ln)) {
            return lines[idx + 1..].join("\n");
        }
        return text.to_string();
    }
    if r == "prompt_box_body" {
        let mut start = None;
        for (i, ln) in lines.iter().enumerate() {
            if is_plain_prompt_line(ln) {
                start = Some(i);
            }
        }
        return match start {
            Some(i) => lines[i..].join("\n"),
            None => String::new(),
        };
    }
    text.to_string()
}

fn as_slice(val: &Value) -> Vec<&Value> {
    match val {
        Value::Array(arr) => arr.iter().collect(),
        other => vec![other],
    }
}

fn matcher_ok(region_text: &str, matcher: &toml::map::Map<String, Value>) -> bool {
    let low = region_text.to_lowercase();
    let lines: Vec<&str> = {
        let v: Vec<&str> = region_text.lines().collect();
        if v.is_empty() {
            vec![""]
        } else {
            v
        }
    };

    if let Some(v) = matcher.get("contains") {
        for item in as_slice(v) {
            let needle = item
                .as_str()
                .map(|s| s.to_string())
                .unwrap_or_else(|| item.to_string());
            if !low.contains(&needle.to_lowercase()) {
                return false;
            }
        }
    }

    if let Some(v) = matcher.get("line_regex") {
        let mut ok = false;
        for item in as_slice(v) {
            let pat = item
                .as_str()
                .map(|s| s.to_string())
                .unwrap_or_else(|| item.to_string());
            if let Some(re) = compile_multiline_re(&pat) {
                if lines.iter().any(|ln| re.is_match(ln)) {
                    ok = true;
                    break;
                }
            }
        }
        if !ok {
            return false;
        }
    }

    if let Some(v) = matcher.get("regex") {
        let mut ok = false;
        for item in as_slice(v) {
            let pat = item
                .as_str()
                .map(|s| s.to_string())
                .unwrap_or_else(|| item.to_string());
            if let Some(re) = compile_multiline_re(&pat) {
                if re.is_match(region_text) {
                    ok = true;
                    break;
                }
            }
        }
        if !ok {
            return false;
        }
    }

    if let Some(v) = matcher.get("any") {
        let ok = as_slice(v).into_iter().any(|m| match m.as_table() {
            Some(tbl) => matcher_ok(region_text, tbl),
            None => false,
        });
        if !ok {
            return false;
        }
    }

    if let Some(v) = matcher.get("all") {
        let ok = as_slice(v).into_iter().all(|m| match m.as_table() {
            Some(tbl) => matcher_ok(region_text, tbl),
            None => false,
        });
        if !ok {
            return false;
        }
    }

    if let Some(v) = matcher.get("not") {
        for m in as_slice(v) {
            if let Some(tbl) = m.as_table() {
                if matcher_ok(region_text, tbl) {
                    return false;
                }
            }
        }
    }

    true
}

fn rule_matches(region_text: &str, rule: &toml::map::Map<String, Value>) -> bool {
    let skip: HashSet<&str> = [
        "id",
        "state",
        "priority",
        "region",
        "visible_working",
        "visible_blocker",
        "visible_idle",
        "skip_state_update",
    ]
    .into_iter()
    .collect();
    let mut match_map = toml::map::Map::new();
    for (k, v) in rule {
        if !skip.contains(k.as_str()) {
            match_map.insert(k.clone(), v.clone());
        }
    }
    if match_map.is_empty() {
        return false;
    }
    matcher_ok(region_text, &match_map)
}

/// Evaluate one manifest against screen text, returning `(state, rule_id, flags)`.
pub fn evaluate_manifest(
    screen: &str,
    manifest: &Manifest,
    osc_title: &str,
    osc_progress: &str,
) -> (String, Option<String>, DetectFlags) {
    let mut rules: Vec<&toml::map::Map<String, Value>> = manifest
        .raw
        .get("rules")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|v| v.as_table()).collect())
        .unwrap_or_default();
    rules.sort_by(|a, b| {
        let pa = a.get("priority").and_then(|v| v.as_integer()).unwrap_or(0);
        let pb = b.get("priority").and_then(|v| v.as_integer()).unwrap_or(0);
        pb.cmp(&pa)
    });

    let mut flags = DetectFlags::default();
    for rule in rules {
        let region_name = rule
            .get("region")
            .and_then(|v| v.as_str())
            .unwrap_or("whole_recent");
        let region = extract_region(screen, region_name, osc_title, osc_progress);
        if !rule_matches(&region, rule) {
            continue;
        }
        if rule
            .get("visible_idle")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            flags.visible_idle = true;
        }
        if rule
            .get("visible_blocker")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            flags.visible_blocker = true;
        }
        if rule
            .get("visible_working")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            flags.visible_working = true;
        }
        if rule
            .get("skip_state_update")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            flags.skip_state_update = true;
            continue;
        }
        let raw_state = rule
            .get("state")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .trim()
            .to_ascii_lowercase();
        let state = match raw_state.as_str() {
            "idle" | "working" | "blocked" | "unknown" => raw_state,
            _ => "unknown".to_string(),
        };
        let rule_id = rule
            .get("id")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        return (state, rule_id, flags);
    }

    ("idle".to_string(), None, flags)
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum VersionPart {
    Num(u64),
    Text(String),
}

fn version_key(ver: &str) -> Vec<VersionPart> {
    ver.split('.')
        .map(|part| match part.parse::<u64>() {
            Ok(n) => VersionPart::Num(n),
            Err(_) => VersionPart::Text(part.to_string()),
        })
        .collect()
}

/// Store of loaded agent-detection manifests keyed by canonical ID and aliases.
#[derive(Debug, Default)]
pub struct ManifestStore {
    manifests: HashMap<String, Manifest>,
    aliases: HashMap<String, String>,
}

impl ManifestStore {
    pub fn load(vendored_dir: Option<&Path>, cache_dir: Option<&Path>) -> Self {
        let mut store = Self::default();
        // Load vendored first, then cache overrides if its version >= vendored.
        for dir in [vendored_dir, cache_dir].into_iter().flatten() {
            if !dir.is_dir() {
                continue;
            }
            let Ok(entries) = fs::read_dir(dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if !name.ends_with(".toml") || name == "index.toml" {
                    continue;
                }
                let Ok(raw) = fs::read_to_string(&path) else {
                    continue;
                };
                let Ok(val) = raw.parse::<Value>() else {
                    continue;
                };
                let Some(tbl) = val.as_table() else {
                    continue;
                };
                let Some(id_val) = tbl.get("id").and_then(|v| v.as_str()) else {
                    continue;
                };
                let mid = id_val.to_string();
                let version = tbl
                    .get("version")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let aliases: Vec<String> = tbl
                    .get("aliases")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str().map(|s| s.to_string()))
                            .collect()
                    })
                    .unwrap_or_default();

                let replace = match store.manifests.get(&mid) {
                    None => true,
                    Some(prev) => version_key(&version) >= version_key(&prev.version),
                };
                if replace {
                    for a in &aliases {
                        store.aliases.insert(a.to_ascii_lowercase(), mid.clone());
                    }
                    store.aliases.insert(mid.to_ascii_lowercase(), mid.clone());
                    store.manifests.insert(
                        mid.clone(),
                        Manifest {
                            id: mid,
                            version,
                            aliases,
                            raw: tbl.clone(),
                        },
                    );
                }
            }
        }
        store
    }

    pub fn resolve_agent(&self, kind: &str) -> Option<&str> {
        let k = kind.trim().to_ascii_lowercase();
        if k.is_empty() {
            return None;
        }
        if let Some(id) = self.aliases.get(&k) {
            return Some(id.as_str());
        }
        self.manifests.get(&k).map(|m| m.id.as_str())
    }

    pub fn evaluate(
        &self,
        screen: &str,
        agent_kind: &str,
        osc_title: &str,
        osc_progress: &str,
    ) -> (Option<String>, Option<String>, DetectFlags) {
        let Some(mid) = self.resolve_agent(agent_kind) else {
            return (None, None, DetectFlags::default());
        };
        let Some(manifest) = self.manifests.get(mid) else {
            return (None, None, DetectFlags::default());
        };
        let (st, rid, flags) = evaluate_manifest(screen, manifest, osc_title, osc_progress);
        (Some(st), rid, flags)
    }

    pub fn manifest_ids(&self) -> Vec<&str> {
        self.manifests.keys().map(|s| s.as_str()).collect()
    }
}
