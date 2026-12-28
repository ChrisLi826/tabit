//! Usage meters and logins for the chat list, as Python tabit_chat's
//! ChatManager.usage / note_usage / account_choices, codex_models,
//! agy_models and the limit parsers (claude_limits, codex_limits,
//! grok_limits, agy_limits, agy_shown).
//!
//! What asks the outside world (a Claude login's limits from Anthropic,
//! `claude auth status`, `grok agent stdio`, `agy -p /usage`, `agy models`)
//! is in [`fetch`]. The server never calls it itself: it asks the bridge
//! (tab ops `accounts`, `auth`, `claude_usage`, `grok_usage`, `agy_usage`,
//! `agy_models`, `codex_models`), which the GUI answers with [`fetch`] and a
//! test answers with canned data. The asks run on their own threads, never
//! on a request's, and no more often than Python asks.

use crate::bridge::TabitBridge;
use crate::chat_service::agy_split;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

pub const USAGE_ASK: f64 = 180.0; // seconds between asking Anthropic for one Claude login's usage
pub const GROK_ASK: f64 = 600.0; // ... and Grok for its: a grok without a screen starts each time
pub const AGY_ASK: f64 = 600.0; // ... and agy for its login's quota
pub const AGY_MODELS_KEEP: f64 = 3600.0; // seconds agy's model list is kept
const LABELS_KEEP: f64 = 60.0; // seconds the logins' email and plan are kept
const AGY_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// Python's round(x) for a float: half to even, as an int.
fn py_round(x: f64) -> i64 {
    x.round_ties_even() as i64
}

/// A JSON number (not a bool, not a string), as Python's
/// isinstance(x, (int, float)) is used here.
fn num(v: Option<&Value>) -> Option<f64> {
    v.filter(|v| v.is_number()).and_then(Value::as_f64)
}

/// Python's truthiness of a JSON value.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// `d.get(k) or 0`.
fn or_zero(v: Option<&Value>) -> Value {
    match v {
        Some(x) if truthy(x) => x.clone(),
        _ => json!(0),
    }
}

/// Days from 1970-01-01 to a date (proleptic Gregorian).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Epoch seconds of an ISO 8601 time, as Python's
/// datetime.fromisoformat(...).timestamp() reads it: a time with no zone is
/// local time; "Z" is UTC. A fraction of a second is dropped (the Python
/// callers drop it first). None when it is not such a time.
pub fn iso_epoch(s: &str) -> Option<f64> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(
            r"^(\d{4})-(\d{2})-(\d{2})(?:.(\d{2}):(\d{2})(?::(\d{2}))?(?:\.\d+)?)?(?:(Z)|([+-])(\d{2}):(\d{2}))?$",
        )
        .unwrap()
    });
    let c = re.captures(s.trim())?;
    let n = |i: usize| c.get(i).and_then(|m| m.as_str().parse::<i64>().ok()).unwrap_or(0);
    let (y, mo, d, h, mi, sec) = (n(1), n(2), n(3), n(4), n(5), n(6));
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || sec > 59 {
        return None;
    }
    let zoned = c.get(7).is_some() || c.get(8).is_some();
    if zoned {
        let off = if c.get(8).is_some() {
            let sign = if &c[8] == "-" { -1 } else { 1 };
            sign * (n(9) * 3600 + n(10) * 60)
        } else {
            0
        };
        return Some((days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + sec - off) as f64);
    }
    // no zone: local time, as Python takes a naive time
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = (y - 1900) as i32;
    tm.tm_mon = (mo - 1) as i32;
    tm.tm_mday = d as i32;
    tm.tm_hour = h as i32;
    tm.tm_min = mi as i32;
    tm.tm_sec = sec as i32;
    tm.tm_isdst = -1;
    let t = unsafe { libc::mktime(&mut tm) };
    (t != -1).then_some(t as f64)
}

/// Python's `re.sub(r"\.\d+", "", s)` before fromisoformat.
fn drop_fraction(s: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\.\d+").unwrap()).replace_all(s, "").into_owned()
}

/// 5h, 7d, 30d: what a usage window is called (Python `_window_name`).
pub fn window_name(minutes: Option<&Value>) -> String {
    match num(minutes) {
        Some(m) if m > 0.0 => {
            if m >= 1440.0 {
                format!("{}d", py_round(m / 1440.0))
            } else {
                format!("{}h", py_round(m / 60.0))
            }
        }
        _ => "?".to_string(),
    }
}

/// [{"name", "pct", "resets"}] from the rate_limits Claude hands its status
/// line: five_hour and seven_day (Python `claude_limits`).
pub fn claude_limits(limits: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    for (key, name) in [("five_hour", "5h"), ("seven_day", "7d")] {
        let Some(w) = limits.get(key).filter(|w| w.is_object()) else { continue };
        if let Some(p) = num(w.get("used_percentage")) {
            out.push(json!({ "name": name, "pct": py_round(p), "resets": or_zero(w.get("resets_at")) }));
        }
    }
    out
}

/// The same from Anthropic's answer to /api/oauth/usage, as tabit.py's
/// `_claude_usage` reads it: utilization, and resets_at as an ISO time.
pub fn claude_oauth_limits(got: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    for (key, name) in [("five_hour", "5h"), ("seven_day", "7d")] {
        let Some(w) = got.get(key).filter(|w| w.is_object()) else { continue };
        if let Some(p) = num(w.get("utilization")) {
            let resets = w
                .get("resets_at")
                .and_then(Value::as_str)
                .and_then(|s| iso_epoch(&drop_fraction(&s.replace('Z', "+00:00"))))
                .map(|t| t as i64)
                .unwrap_or(0);
            out.push(json!({ "name": name, "pct": py_round(p), "resets": resets }));
        }
    }
    out
}

/// The same from a Codex rollout line (event_msg token_count), or []
/// (Python `codex_limits`).
pub fn codex_limits(raw: &Value) -> Vec<Value> {
    if raw.get("type").and_then(Value::as_str) != Some("event_msg") {
        return Vec::new();
    }
    let Some(pay) = raw.get("payload").filter(|p| p.is_object()) else {
        return Vec::new();
    };
    if pay.get("type").and_then(Value::as_str) != Some("token_count") {
        return Vec::new();
    }
    let empty = json!({});
    let limits = pay.get("rate_limits").filter(|l| l.is_object()).unwrap_or(&empty);
    let mut out = Vec::new();
    for key in ["primary", "secondary"] {
        // free plans have one window, paid ones two
        let Some(w) = limits.get(key).filter(|w| w.is_object()) else { continue };
        if let Some(p) = num(w.get("used_percent")) {
            out.push(json!({
                "name": window_name(w.get("window_minutes")),
                "pct": py_round(p),
                "resets": or_zero(w.get("resets_at")),
            }));
        }
    }
    out
}

/// A transcript line's own time, as epoch seconds; now if it has none
/// (Python `_raw_time`).
pub fn raw_time(raw: &Value) -> f64 {
    raw.get("timestamp")
        .and_then(Value::as_str)
        .and_then(|s| iso_epoch(&drop_fraction(&s.replace('Z', "+00:00"))))
        .unwrap_or_else(now)
}

/// Extract a transcript event timestamp rounded to 2 decimal places (`raw["created_at"]`
/// for `agy`, else `raw["timestamp"]`), accepting epoch numbers or ISO strings with
/// optional fractional seconds (matching Python `transcript_events`).
pub fn raw_event_time(raw: &Value, cli: &str) -> Option<f64> {
    static FRAC_RE: OnceLock<Regex> = OnceLock::new();
    let v = if cli == "agy" {
        raw.get("created_at")
    } else {
        raw.get("timestamp")
    }?;
    if let Some(t) = num(Some(v)) {
        return Some((t * 100.0).round() / 100.0);
    }
    let s = v.as_str()?;
    let base = iso_epoch(&drop_fraction(&s.replace('Z', "+00:00")))?;
    let frac = FRAC_RE
        .get_or_init(|| Regex::new(r"\.(\d+)").unwrap())
        .captures(s)
        .and_then(|c| c.get(1))
        .and_then(|m| format!("0.{}", m.as_str()).parse::<f64>().ok())
        .unwrap_or(0.0);
    Some(((base + frac) * 100.0).round() / 100.0)
}

/// [{"name", "pct", "resets"}] from the answer to Grok's _x.ai/billing: the
/// share of the login's credits used in this period, and when it ends
/// (Python `grok_limits`).
pub fn grok_limits(billing: &Value) -> Vec<Value> {
    let Some(cfg) = billing.get("config").filter(|c| c.is_object()) else {
        return Vec::new();
    };
    let Some(p) = num(cfg.get("creditUsagePercent")) else {
        return Vec::new();
    };
    let empty = json!({});
    let period = cfg.get("currentPeriod").filter(|p| p.is_object()).unwrap_or(&empty);
    let end = match period.get("end") {
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    };
    let ends = iso_epoch(&drop_fraction(&end)).unwrap_or(0.0);
    let name = match period.get("type").and_then(Value::as_str) {
        Some("USAGE_PERIOD_TYPE_WEEKLY") => "7d",
        Some("USAGE_PERIOD_TYPE_MONTHLY") => "30d",
        Some("USAGE_PERIOD_TYPE_DAILY") => "1d",
        _ => "?",
    };
    vec![json!({ "name": name, "pct": py_round(p), "resets": ends })]
}

/// [{"name", "pool", "pct", "resets"}] from what `agy -p /usage` prints: one
/// "group<TAB>limit<TAB>NN%<TAB>reset time" per line, NN the share left
/// (Python `agy_limits`). pct is the share used, as for the other AIs.
pub fn agy_limits(text: &str) -> Vec<Value> {
    static RE: OnceLock<[Regex; 5]> = OnceLock::new();
    let [left_re, five, week, day, models] = RE.get_or_init(|| {
        [
            Regex::new(r"^(\d+(?:\.\d+)?)%$").unwrap(),
            Regex::new(r"(?i)five.?hour|5.?hour").unwrap(),
            Regex::new(r"(?i)week").unwrap(),
            Regex::new(r"(?i)dai|day").unwrap(),
            Regex::new(r"(?i)\s+models?$").unwrap(),
        ]
    });
    let mut out = Vec::new();
    for line in text.lines() {
        let parts: Vec<&str> = line.split('\t').map(str::trim).collect();
        if parts.len() != 4 {
            continue;
        }
        let Some(left) = left_re.captures(parts[2]).and_then(|c| c[1].parse::<f64>().ok()) else {
            continue;
        };
        let (group, limit, when) = (parts[0], parts[1], parts[3]);
        let span = if five.is_match(limit) {
            "5h"
        } else if week.is_match(limit) {
            "7d"
        } else if day.is_match(limit) {
            "1d"
        } else {
            ""
        };
        let who = models.replace(group, "").replace(" and ", "/");
        let resets = iso_epoch(&when.replace('Z', "+00:00")).map(Value::from).unwrap_or(Value::Null);
        out.push(json!({
            "name": if span.is_empty() { limit } else { span },
            "pool": who,
            "pct": py_round(100.0 - left).clamp(0, 100),
            "resets": resets,
        }));
    }
    out
}

/// The quota group an agy model counts against: Claude and GPT models have
/// their own, every other model is Gemini's (Python `agy_pool`).
pub fn agy_pool(model: &str) -> &'static str {
    if model.starts_with("claude-") || model.starts_with("gpt-") {
        "Claude/GPT"
    } else {
        "Gemini"
    }
}

/// (the windows the usage row shows, the others): one pool's, so the row is
/// as short as the other AIs'. The pool of the models its chats use;
/// Gemini's when they use both or none yet (Python `agy_shown`).
pub fn agy_shown(windows: &[Value], models: &[String]) -> (Vec<Value>, Vec<Value>) {
    let pools: HashSet<&str> = models.iter().filter(|m| !m.is_empty()).map(|m| agy_pool(m)).collect();
    let pool = if pools.len() == 1 { *pools.iter().next().unwrap() } else { "Gemini" };
    let span = |w: &Value| match w.get("name").and_then(Value::as_str) {
        Some("5h") => 0,
        Some("1d") => 1,
        Some("7d") => 2,
        _ => 3,
    };
    let mut mine: Vec<Value> =
        windows.iter().filter(|w| w.get("pool").and_then(Value::as_str) == Some(pool)).cloned().collect();
    mine.sort_by_key(span); // the short one first, as Claude's row
    if mine.is_empty() {
        return (windows.to_vec(), Vec::new());
    }
    let more = windows
        .iter()
        .filter(|w| !mine.contains(w))
        .map(|w| {
            let mut w = w.clone();
            let name = format!(
                "{} {}",
                w.get("pool").and_then(Value::as_str).unwrap_or("None"),
                w.get("name").and_then(Value::as_str).unwrap_or("")
            );
            w["name"] = json!(name);
            w
        })
        .collect();
    (mine, more)
}

/// [{"name", "label", "efforts"}] from what `agy models` prints (one
/// "id<TAB>Label (Effort)" per line): one row per family, its efforts in
/// order; agy's default first (Python `agy_model_rows`).
pub fn agy_model_rows(text: &str) -> Vec<Value> {
    static RE: OnceLock<(Regex, Regex)> = OnceLock::new();
    let (id_re, named_re) = RE.get_or_init(|| {
        (Regex::new(r"^[a-z0-9][\w.-]*$").unwrap(), Regex::new(r"^(.+?)\s*\((\w+)\)$").unwrap())
    });
    // (name, label, efforts), the default first
    let mut rows: Vec<(String, String, Vec<String>)> = vec![(String::new(), "default".into(), vec![String::new()])];
    for line in text.lines() {
        let Some((mid, label)) = line.split_once('\t') else { continue };
        let (mid, mut label) = (mid.trim(), label.trim().to_string());
        if !id_re.is_match(mid) {
            continue;
        }
        let (mut name, mut effort) = agy_split(mid);
        let named = named_re.captures(&label).map(|c| (c[1].to_string(), c[2].to_lowercase()));
        match named {
            Some((first, e)) if !effort.is_empty() && e == effort => label = first,
            _ if !effort.is_empty() => {
                // "-high" that is not its effort
                name = mid.to_string();
                effort = String::new();
            }
            _ => {}
        }
        let i = match rows.iter().position(|r| r.0 == name && !r.0.is_empty()) {
            Some(i) => i,
            None => {
                let shown = if label.is_empty() { name.clone() } else { label };
                rows.push((name, shown, vec![String::new()]));
                rows.len() - 1
            }
        };
        if !effort.is_empty() && !rows[i].2.contains(&effort) {
            rows[i].2.push(effort);
        }
    }
    let rank = |e: &String| AGY_EFFORTS.iter().position(|x| x == e).map(|p| p + 1).unwrap_or(0);
    rows.into_iter()
        .map(|(name, label, mut efforts)| {
            efforts.sort_by_key(rank);
            json!({ "name": name, "label": label, "efforts": efforts })
        })
        .collect()
}

/// [{"name", "label", "efforts"}] of the models Codex lists in its own
/// picker, the default first, from the list Codex keeps in its home
/// (`models_cache.json`). The default model takes the efforts every model
/// takes (Python `codex_models`).
pub fn codex_models_in(home: &Path) -> Vec<Value> {
    let mut rows: Vec<(String, String, Vec<String>)> = vec![(String::new(), "default".into(), vec![String::new()])];
    let got = fs::read_to_string(home.join("models_cache.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.get("models").and_then(Value::as_array).cloned())
        .unwrap_or_default();
    for m in &got {
        let slug = m.get("slug").and_then(Value::as_str).unwrap_or("");
        if m.get("visibility").and_then(Value::as_str) != Some("list") || slug.is_empty() {
            continue;
        }
        let mut efforts = vec![String::new()];
        for x in m.get("supported_reasoning_levels").and_then(Value::as_array).into_iter().flatten() {
            if let Some(e) = x.get("effort").and_then(Value::as_str).filter(|e| !e.is_empty()) {
                efforts.push(e.to_string());
            }
        }
        let label = m.get("display_name").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or(slug);
        rows.push((slug.to_string(), label.to_string(), efforts));
    }
    if rows.len() > 1 {
        let common: Vec<String> = rows[1].2[1..]
            .iter()
            .filter(|e| rows[2..].iter().all(|r| r.2.contains(e)))
            .cloned()
            .collect();
        rows[0].2.extend(common);
    }
    rows.into_iter().map(|(n, l, e)| json!({ "name": n, "label": l, "efforts": e })).collect()
}

/// A Codex login in the shape of `claude auth status` (loggedIn, email and
/// subscriptionType, the ChatGPT plan), from the text of its auth.json
/// (tabit.py `_codex_auth_status`). Only the id token's public claims are
/// read; nothing of it is kept or shown but the email and the plan.
pub fn codex_auth_info(text: Option<&str>) -> Value {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;
    let Some(auth) = text.and_then(|t| serde_json::from_str::<Value>(t).ok()).filter(Value::is_object) else {
        return json!({ "loggedIn": false });
    };
    let tokens = auth.get("tokens").cloned().unwrap_or(Value::Null);
    if truthy(&tokens) && !tokens.is_object() {
        return json!({ "loggedIn": false });
    }
    let id = match tokens.get("id_token") {
        Some(Value::String(s)) => s.as_str(),
        Some(v) if truthy(v) => return json!({ "loggedIn": false }),
        _ => "",
    };
    let parts: Vec<&str> = id.split('.').collect();
    let info = if parts.len() == 3 {
        URL_SAFE_NO_PAD
            .decode(parts[1].trim_end_matches('='))
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}))
    } else {
        json!({})
    };
    let plan = info
        .get("https://api.openai.com/auth")
        .and_then(|a| a.get("chatgpt_plan_type"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let email = info.get("email").and_then(Value::as_str).unwrap_or("");
    let logged = truthy(&tokens) || auth.get("OPENAI_API_KEY").is_some_and(truthy);
    json!({ "loggedIn": logged, "email": email, "subscriptionType": plan })
}

/// The label of one login in the New chat form: "Work — me@x.com · max"
/// (Python account_choices). `info` is None when nothing can tell.
fn login_label(name: &str, info: Option<&Value>) -> String {
    let who = match info {
        None => String::new(),
        Some(info) => {
            let logged = match info.get("loggedIn") {
                Some(v) => truthy(v),
                None => info.as_object().is_some_and(|m| !m.is_empty()),
            };
            if logged {
                let email = info.get("email").filter(|v| truthy(v)).and_then(Value::as_str).unwrap_or("logged in");
                match info.get("subscriptionType").filter(|v| truthy(v)) {
                    Some(sub) => format!("{email} · {}", sub.as_str().map(str::to_string).unwrap_or_else(|| sub.to_string())),
                    None => email.to_string(),
                }
            } else {
                "not logged in".to_string()
            }
        }
    };
    let shown = if name.is_empty() { "Default" } else { name };
    if who.is_empty() {
        shown.to_string()
    } else {
        format!("{shown} — {who}")
    }
}

/// (name, cli) of one extra login of claude or codex.
pub type Login = (String, String);

/// One chat's login, for the usage rows (Python usage()'s walk over the
/// chats): its AI, its account, its tab's hook key (where a Claude tab's
/// status line keeps its usage: "" for none) and its tab's model.
#[derive(Debug, Clone, Default)]
pub struct InUse {
    pub cli: String,
    pub account: String,
    pub key: String,
    pub model: String,
}

#[derive(Default)]
struct BookState {
    usage: Map<String, Value>, // "cli/account" -> {"windows", "ts"}, kept in usage.json
    asked: HashMap<String, f64>, // account (or "grok/", "agy/") -> when it was last asked
    seen: HashMap<String, String>, // tab key -> its status line's last rate_limits
    labels: HashMap<String, (f64, Vec<Value>)>, // cli -> (when, rows) of account_choices
    labels_asking: HashSet<String>,
    agy_rows: Option<Vec<Value>>,
    agy_ts: f64,
    agy_asking: bool,
}

/// The usage seen of each AI login, and the logins and model lists the
/// chat list offers.
pub struct UsageBook {
    root: PathBuf,
    bridge: Arc<dyn TabitBridge>,
    st: Mutex<BookState>,
}

impl UsageBook {
    /// `root` is the chats folder: usage.json and account.json live there.
    pub fn new(root: PathBuf, bridge: Arc<dyn TabitBridge>) -> Arc<Self> {
        let usage = fs::read_to_string(root.join("usage.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        Arc::new(Self { root, bridge, st: Mutex::new(BookState { usage, ..BookState::default() }) })
    }

    /// Keep the newest usage seen for one login of one AI (Python
    /// `note_usage`): an older reading, or the same one again within a
    /// minute, changes nothing.
    pub fn note(&self, cli: &str, account: &str, windows: Vec<Value>, ts: f64) {
        let key = format!("{cli}/{account}");
        let mut st = self.st.lock().unwrap();
        let old = st.usage.get(&key).cloned().unwrap_or_else(|| json!({}));
        let old_ts = old.get("ts").and_then(Value::as_f64).unwrap_or(0.0);
        let same = old.get("windows").and_then(Value::as_array) == Some(&windows);
        if ts < old_ts || (same && ts - old_ts < 60.0) {
            return;
        }
        st.usage.insert(key, json!({ "windows": windows, "ts": ts }));
        let _ = fs::create_dir_all(&self.root);
        let path = self.root.join("usage.json");
        let tmp = self.root.join("usage.json.tmp");
        if let Ok(bytes) = serde_json::to_vec(&st.usage) {
            if fs::write(&tmp, bytes).is_err() || fs::rename(&tmp, &path).is_err() {
                let _ = fs::remove_file(&tmp);
            }
        }
    }

    /// (name, cli) of the extra logins of claude and of codex, as the
    /// bridge finds them on disk (Python `accounts()`, `codex_accounts()`).
    pub fn logins(&self) -> (Vec<Login>, Vec<Login>) {
        let (code, out) = self.bridge.tab_ops("accounts", None, &json!({}));
        let of = |prog: &str| -> Vec<Login> {
            if code != 200 {
                return Vec::new();
            }
            out.get(prog)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|r| {
                    let name = r.get("name").and_then(Value::as_str).filter(|n| !n.is_empty())?;
                    Some((name.to_string(), r.get("cli").and_then(Value::as_str).unwrap_or("").to_string()))
                })
                .collect()
        };
        (of("claude"), of("codex"))
    }

    /// The login a chat that picked none uses: the one account.json names,
    /// when it is still there (Python ChatManager.account).
    pub fn default_account(&self, claude: &[(String, String)]) -> String {
        let name = fs::read_to_string(self.root.join("account.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|v| v.get("account").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_default();
        if claude.iter().any(|(n, _)| *n == name) {
            name
        } else {
            String::new()
        }
    }

    /// [{"name", "label"}]: the default login first, then each extra one, of
    /// claude or codex (Python `account_choices`). The email and plan come
    /// from asking the program, which can take seconds: that runs on its own
    /// thread, and until it is done the labels are the names alone. They
    /// are kept a minute.
    pub fn account_choices(self: &Arc<Self>, prog: &str, logins: &[Login]) -> Vec<Value> {
        let t = now();
        let mut st = self.st.lock().unwrap();
        let kept = st.labels.get(prog).cloned();
        if let Some((stamp, rows)) = &kept {
            if !rows.is_empty() && t - stamp < LABELS_KEEP {
                return rows.clone();
            }
        }
        // the bridge finds the program of each login itself: it runs only
        // its own logins' programs, never a path it is handed
        let all: Vec<String> = std::iter::once(String::new()).chain(logins.iter().map(|(n, _)| n.clone())).collect();
        if st.labels_asking.insert(prog.to_string()) {
            let me = Arc::clone(self);
            let (prog, all) = (prog.to_string(), all.clone());
            thread::spawn(move || {
                let rows: Vec<Value> = all
                    .iter()
                    .map(|name| {
                        let (code, info) = me.bridge.tab_ops("auth", None, &json!({ "cli": prog, "account": name }));
                        let info = (code == 200).then(|| if info.is_object() { info } else { json!({}) });
                        json!({ "name": name, "label": login_label(name, info.as_ref()) })
                    })
                    .collect();
                let mut st = me.st.lock().unwrap();
                st.labels.insert(prog.clone(), (now(), rows));
                st.labels_asking.remove(&prog);
            });
        }
        match kept {
            Some((_, rows)) if !rows.is_empty() => rows,
            _ => all.iter().map(|name| json!({ "name": name, "label": login_label(name, None) })).collect(),
        }
    }

    /// The rows of agy_model_rows() for the agy on PATH (Python
    /// `agy_models(block=False)`). `agy models` asks Google and takes
    /// seconds, so the list is kept AGY_MODELS_KEEP seconds and asked again
    /// on its own thread; [] until there is one.
    pub fn agy_models(self: &Arc<Self>) -> Vec<Value> {
        let mut st = self.st.lock().unwrap();
        let start = now() - st.agy_ts > AGY_MODELS_KEEP && !st.agy_asking;
        if start {
            st.agy_asking = true;
            let me = Arc::clone(self);
            thread::spawn(move || {
                let (code, out) = me.bridge.tab_ops("agy_models", None, &json!({}));
                let rows = out.get("rows").and_then(Value::as_array).cloned().filter(|_| code == 200);
                let mut st = me.st.lock().unwrap();
                if let Some(rows) = rows.filter(|r| r.len() > 1) {
                    st.agy_rows = Some(rows);
                    st.agy_ts = now();
                }
                st.agy_asking = false;
            });
        }
        st.agy_rows.clone().unwrap_or_default()
    }

    /// agy's model rows, asked of the bridge now when none are kept yet
    /// (Python `agy_models(block=True)`): a new tab's model is checked
    /// against them. May take seconds the first time.
    pub fn agy_models_wait(self: &Arc<Self>) -> Vec<Value> {
        if let Some(rows) = self.st.lock().unwrap().agy_rows.clone().filter(|r| !r.is_empty()) {
            return rows;
        }
        let (code, out) = self.bridge.tab_ops("agy_models", None, &json!({}));
        let rows = out.get("rows").and_then(Value::as_array).cloned().filter(|r| code == 200 && r.len() > 1);
        let mut st = self.st.lock().unwrap();
        if let Some(rows) = &rows {
            st.agy_rows = Some(rows.clone());
            st.agy_ts = now();
        }
        rows.unwrap_or_default()
    }

    /// Codex's models, as the bridge reads them from Codex's home; the
    /// default row alone when it cannot.
    pub fn codex_models(&self) -> Vec<Value> {
        match self.bridge.tab_ops("codex_models", None, &json!({})) {
            (200, out) => match out.get("rows").and_then(Value::as_array) {
                Some(rows) if !rows.is_empty() => rows.clone(),
                _ => vec![json!({ "name": "", "label": "default", "efforts": [""] })],
            },
            _ => vec![json!({ "name": "", "label": "default", "efforts": [""] })],
        }
    }

    /// [{"cli", "account", "windows", "ts"}] for each AI login the chats use
    /// now, Claude first (Python `usage`). A Claude tab's usage comes from
    /// its status line (`<hook dir>/<tab key>.usage`), a Codex tab's from
    /// its rollout (see `note`). A Claude login is also asked of Anthropic,
    /// Grok's and agy's of the program, each on its own thread and no more
    /// often than USAGE_ASK, GROK_ASK, AGY_ASK. Antigravity's row shows one
    /// quota group's windows; the others go in "more", the group in "label".
    pub fn usage(self: &Arc<Self>, uses: &[InUse], hook_dir: Option<&Path>) -> Vec<Value> {
        static KEY: OnceLock<Regex> = OnceLock::new();
        let key_re = KEY.get_or_init(|| Regex::new(r"^[\w.-]{1,80}$").unwrap());
        let mut inuse: Vec<(String, String)> = Vec::new();
        for u in uses {
            let pair = (u.cli.clone(), u.account.clone());
            if !inuse.contains(&pair) {
                inuse.push(pair);
            }
            let Some(dir) = hook_dir.filter(|_| u.cli == "claude" && key_re.is_match(&u.key)) else {
                continue;
            };
            let got = fs::read_to_string(dir.join(format!("{}.usage", u.key)))
                .ok()
                .and_then(|t| serde_json::from_str::<Value>(&t).ok());
            if let Some(got) = got.filter(Value::is_object) {
                let limits = got.get("rate_limits").unwrap_or(&Value::Null);
                // An idle tab redraws its status line with the limits of its
                // last turn, hours old, under a new time: only a tab whose
                // limits changed since the last look tells something new. A
                // reset (lower numbers in the same window) is a change too. A
                // tab seen for the first time tells nothing yet: Anthropic is
                // asked instead. (serde_json keeps keys sorted, so equal
                // limits give equal text.)
                let seen = limits.to_string();
                let before = self.st.lock().unwrap().seen.insert(u.key.clone(), seen.clone());
                let windows = claude_limits(limits);
                if !windows.is_empty() && before.is_some_and(|b| b != seen) {
                    let ts = got.get("ts").and_then(Value::as_f64).unwrap_or(0.0);
                    self.note("claude", &u.account, windows, ts);
                }
            }
        }
        let t = now();
        let mut asks: Vec<(String, String)> = Vec::new(); // (op, account)
        {
            let mut st = self.st.lock().unwrap();
            let ts_of = |st: &BookState, k: &str| {
                st.usage.get(k).and_then(|u| u.get("ts")).and_then(Value::as_f64).unwrap_or(0.0)
            };
            for (cli, acct) in &inuse {
                // a running claude tells only after it restarts: ask too
                let asked = |st: &BookState, k: &str| st.asked.get(k).copied().unwrap_or(0.0);
                if cli == "claude"
                    && t - ts_of(&st, &format!("claude/{acct}")) > USAGE_ASK
                    && t - asked(&st, acct) > USAGE_ASK
                {
                    st.asked.insert(acct.clone(), t);
                    asks.push(("claude_usage".into(), acct.clone()));
                }
                if cli == "grok" && t - ts_of(&st, "grok/") > GROK_ASK && t - asked(&st, "grok/") > GROK_ASK {
                    st.asked.insert("grok/".into(), t);
                    asks.push(("grok_usage".into(), String::new()));
                }
                if cli == "agy" {
                    // or kept before limits had a pool
                    let no_pool = st
                        .usage
                        .get("agy/")
                        .and_then(|u| u.get("windows"))
                        .and_then(Value::as_array)
                        .is_some_and(|ws| ws.iter().any(|w| w.get("pool").is_none()));
                    if (t - ts_of(&st, "agy/") > AGY_ASK || no_pool) && t - asked(&st, "agy/") > AGY_ASK {
                        st.asked.insert("agy/".into(), t);
                        asks.push(("agy_usage".into(), String::new()));
                    }
                }
            }
        }
        for (op, acct) in asks {
            let me = Arc::clone(self);
            thread::spawn(move || {
                let (code, out) = me.bridge.tab_ops(&op, None, &json!({ "account": acct }));
                let windows = out.get("windows").and_then(Value::as_array).cloned().unwrap_or_default();
                if code == 200 && !windows.is_empty() {
                    let cli = op.trim_end_matches("_usage");
                    me.note(cli, &acct, windows, now());
                }
            });
        }
        inuse.sort_by(|a, b| {
            (a.0 != "claude", &a.0, !a.1.is_empty(), &a.1).cmp(&(b.0 != "claude", &b.0, !b.1.is_empty(), &b.1))
        });
        let st = self.st.lock().unwrap();
        let agy_models: Vec<String> = uses.iter().filter(|u| u.cli == "agy").map(|u| u.model.clone()).collect();
        inuse
            .iter()
            .map(|(cli, acct)| {
                let mut row = json!({ "cli": cli, "account": acct, "windows": [], "ts": 0 });
                if let Some(kept) = st.usage.get(&format!("{cli}/{acct}")).and_then(Value::as_object) {
                    for (k, v) in kept {
                        row[k] = v.clone();
                    }
                }
                let windows = row["windows"].as_array().cloned().unwrap_or_default();
                if cli == "agy" && !windows.is_empty() {
                    let (shown, more) = agy_shown(&windows, &agy_models);
                    row["label"] = json!(shown[0].get("pool").and_then(Value::as_str).unwrap_or(""));
                    row["windows"] = json!(shown);
                    row["more"] = json!(more);
                }
                row
            })
            .collect()
    }
}

/// The asks of the outside world, for the GUI's side of the bridge: run on
/// a server thread, never on the GTK one. Nothing here logs, and a login's
/// token never goes on a command line.
pub mod fetch {
    use super::*;
    use std::io::{Read, Write};
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";

    fn home() -> PathBuf {
        PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
    }

    /// A program's path on PATH (Python shutil.which), for the default
    /// login's claude.
    pub fn on_path(name: &str) -> Option<String> {
        let path = std::env::var_os("PATH")?;
        std::env::split_paths(&path).map(|d| d.join(name)).find(|p| p.is_file()).map(|p| p.to_string_lossy().into_owned())
    }

    /// Claude's own folder for the default login: $CLAUDE_CONFIG_DIR, else
    /// ~/.claude (tabit.py CLAUDE_DEFAULT_DIR).
    pub fn claude_default_dir() -> PathBuf {
        match std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty()) {
            Some(d) => PathBuf::from(d),
            None => home().join(".claude"),
        }
    }

    /// Codex's home for the default login: $CODEX_HOME, else ~/.codex
    /// (tabit.py CODEX_DEFAULT_DIR).
    pub fn codex_default_dir() -> PathBuf {
        match std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()) {
            Some(d) => PathBuf::from(d),
            None => home().join(".codex"),
        }
    }

    /// Run a program, `input` on its stdin, and give its output as text;
    /// None when it does not start or does not end within `wait` (then it
    /// is killed), as Python's subprocess.run(timeout=...) fails.
    fn run(cmd: &mut Command, input: Option<&[u8]>, wait: Duration) -> Option<String> {
        let mut child = cmd
            .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        if let (Some(mut sin), Some(data)) = (child.stdin.take(), input) {
            let _ = sin.write_all(data);
        }
        let mut out = child.stdout.take()?;
        let reader = thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = out.read_to_end(&mut buf);
            buf
        });
        let end = Instant::now() + wait;
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if Instant::now() < end => thread::sleep(Duration::from_millis(50)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        }
        reader.join().ok().map(|b| String::from_utf8_lossy(&b).into_owned())
    }

    /// The curl arguments and the stdin that ask Anthropic for a login's
    /// usage. The token rides in the headers on stdin (`-H @-`), never in
    /// the arguments, where any process could read it.
    pub fn usage_request(token: &str) -> (Vec<&'static str>, String) {
        let args = vec!["-q", "-sS", "--fail", "--max-time", "8", "-H", "@-", USAGE_URL];
        let input = format!("Authorization: Bearer {token}\nanthropic-beta: oauth-2025-04-20\n");
        (args, input)
    }

    /// The token and expiry of a Claude login from its .credentials.json
    /// text, or None when it cannot ask with it (no login, a token past its
    /// time: claude renews it the next time it runs).
    pub fn usage_token(creds: &str, at: f64) -> Option<String> {
        let got: Value = serde_json::from_str(creds).ok()?;
        let oauth = got.get("claudeAiOauth")?;
        let expires = match oauth.get("expiresAt") {
            None => 0.0,
            Some(v) => num(Some(v))?,
        };
        if expires / 1000.0 < at + 30.0 {
            return None;
        }
        let token = oauth.get("accessToken")?.as_str()?;
        // a header line cannot hold a line break
        (!token.contains(['\r', '\n'])).then(|| token.to_string())
    }

    /// The Keychain name of a Claude login on a Mac: a folder set with
    /// CLAUDE_CONFIG_DIR adds the start of its path's SHA-256.
    #[cfg(target_os = "macos")]
    pub fn keychain_name(own_dir: Option<&str>) -> Option<String> {
        let Some(dir) = own_dir else {
            return Some("Claude Code-credentials".into());
        };
        let sum = run(Command::new("/usr/bin/shasum").args(["-a", "256"]), Some(dir.as_bytes()), Duration::from_secs(5))?;
        let start = sum.get(..8).filter(|s| s.bytes().all(|b| b.is_ascii_hexdigit()))?;
        Some(format!("Claude Code-credentials-{start}"))
    }

    #[cfg(target_os = "macos")]
    fn keychain_creds(dir: &Path) -> Option<String> {
        let moved = std::env::var_os("CLAUDE_CONFIG_DIR").is_some_and(|v| !v.is_empty());
        let plain = !moved && dir == home().join(".claude");
        let path = dir.to_string_lossy();
        let name = keychain_name((!plain).then_some(&*path))?;
        // a locked Keychain can ask in a window: do not wait for it for long
        run(Command::new("/usr/bin/security").args(["find-generic-password", "-s", &name, "-w"]), None, Duration::from_secs(5))
            .filter(|s| !s.trim().is_empty())
    }

    /// What Claude keeps of a login, as JSON text: in the Keychain on a Mac,
    /// else in .credentials.json. It holds the tokens: never print it.
    fn claude_creds(dir: &Path) -> Option<String> {
        #[cfg(target_os = "macos")]
        if let Some(got) = keychain_creds(dir) {
            return Some(got);
        }
        fs::read_to_string(dir.join(".credentials.json")).ok()
    }

    /// Whether a login can still work, by its own times: the token to ask
    /// Anthropic with, or Err("expired" | "unknown"). A token past its time
    /// is no dead login: Claude renews it the next time it runs. tabit never
    /// does that itself, it could log out a Claude that runs now.
    pub fn login_token(creds: &str, at: f64) -> Result<String, &'static str> {
        let got: Value = serde_json::from_str(creds).unwrap_or_default();
        let Some(oauth) = got.get("claudeAiOauth") else { return Err("unknown") };
        let past = |k: &str| num(oauth.get(k)).is_some_and(|t| t > 0.0 && t / 1000.0 < at);
        let renews = oauth.get("refreshToken").and_then(Value::as_str).is_some_and(|t| !t.is_empty());
        if past("expiresAt") && (!renews || past("refreshTokenExpiresAt")) {
            return Err("expired");
        }
        usage_token(creds, at).filter(|t| !t.is_empty()).ok_or("unknown")
    }

    /// What Anthropic's HTTP status says of a login. Only a 401 is a refusal:
    /// no network (000), a 429 or a 5xx says nothing about the login.
    pub fn login_answer(code: &str) -> &'static str {
        match code.trim() {
            "200" => "ok",
            "401" => "expired",
            _ => "unknown",
        }
    }

    /// `creds` gives the login, `ask` the HTTP status for a token. A refused
    /// token is looked up again: Claude may have renewed it just then.
    pub fn login_check(creds: &dyn Fn() -> Option<String>, ask: &dyn Fn(&str) -> &'static str, at: f64) -> &'static str {
        let token = || creds().map_or(Err("unknown"), |c| login_token(&c, at));
        let first = match token() {
            Ok(t) => t,
            Err(e) => return e,
        };
        match ask(&first) {
            "expired" => match token() {
                Ok(t) if t != first => ask(&t),
                Err(e) => e,
                _ => "expired",
            },
            other => other,
        }
    }

    /// "ok", "expired" or "unknown" for the Claude login in `dir`:
    /// `claude auth status` only tells that there is one. It asks for the
    /// usage, which runs no model. The open Settings page asks every 2 s
    /// during a login, so an answer is kept for 30 s, for that token only.
    pub fn claude_login(dir: &Path) -> &'static str {
        use std::hash::{BuildHasher, RandomState};
        type Kept = (RandomState, HashMap<u64, (Instant, &'static str)>);
        static KEPT: OnceLock<Mutex<Kept>> = OnceLock::new();
        let kept = KEPT.get_or_init(Default::default);
        let ask = |token: &str| {
            let key = {
                let g = kept.lock().unwrap_or_else(|e| e.into_inner());
                let key = g.0.hash_one(token);
                if let Some((_, said)) = g.1.get(&key).filter(|(t, _)| t.elapsed() < Duration::from_secs(30)) {
                    return *said;
                }
                key
            };
            let (_, input) = usage_request(token);
            let args = ["-q", "-sS", "--max-time", "5", "-o", "/dev/null", "-w", "%{http_code}", "-H", "@-", USAGE_URL];
            let code = run(Command::new("curl").args(args), Some(input.as_bytes()), Duration::from_secs(7)).unwrap_or_default();
            let said = login_answer(&code);
            let mut g = kept.lock().unwrap_or_else(|e| e.into_inner());
            g.1.retain(|_, (t, _)| t.elapsed() < Duration::from_secs(30));
            g.1.insert(key, (Instant::now(), said));
            said
        };
        login_check(&|| claude_creds(dir), &ask, now())
    }

    /// [{"name", "pct", "resets"}] of a Claude login's limits, asked of
    /// Anthropic the way Claude's own /usage asks, with that login's token
    /// (tabit.py `_claude_usage`). `dir` is the login's Claude folder.
    pub fn claude_usage(dir: &Path) -> Option<Vec<Value>> {
        let creds = claude_creds(dir)?;
        let token = usage_token(&creds, now())?;
        let (args, input) = usage_request(&token);
        drop(token);
        let out = run(Command::new("curl").args(args), Some(input.as_bytes()), Duration::from_secs(10))?;
        drop(input);
        let got: Value = serde_json::from_str(&out).ok()?;
        Some(claude_oauth_limits(&got)).filter(|w| !w.is_empty())
    }

    /// `claude auth status` of one login as a JSON object, {} if unknown
    /// (tabit.py `_claude_auth_status`).
    pub fn claude_auth(cli: &str) -> Value {
        run(Command::new(cli).args(["auth", "status"]), None, Duration::from_secs(10))
            .and_then(|out| serde_json::from_str::<Value>(if out.trim().is_empty() { "{}" } else { &out }).ok())
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}))
    }

    /// A Codex login's status from `<home>/auth.json` (tabit.py
    /// `_codex_auth_status`).
    pub fn codex_auth(home: &Path) -> Value {
        codex_auth_info(fs::read_to_string(home.join("auth.json")).ok().as_deref())
    }

    /// The agy login's quota, as agy_limits() gives it, or None. Its print
    /// mode answers /usage without a model call (Python `agy_usage`).
    pub fn agy_usage(agy: &str) -> Option<Vec<Value>> {
        let out = run(Command::new(agy).args(["-p", "/usage"]).current_dir(home()), None, Duration::from_secs(40))?;
        Some(agy_limits(&out)).filter(|w| !w.is_empty())
    }

    /// agy_model_rows() of what `agy models` prints (Python `agy_models`'s ask).
    pub fn agy_models(agy: &str) -> Option<Vec<Value>> {
        let out = run(Command::new(agy).arg("models").current_dir(home()), None, Duration::from_secs(30))?;
        Some(agy_model_rows(&out))
    }

    /// The Grok login's credit use, as grok_limits() gives it, or None.
    /// Asked of a grok with no screen (grok agent stdio) the way its /usage
    /// screen asks: no prompt is sent, so it costs nothing (Python
    /// `grok_usage`).
    pub fn grok_usage(grok: &str) -> Option<Vec<Value>> {
        let mut child = Command::new(grok)
            .args(["agent", "--no-leader", "stdio"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0) // its helpers go with it
            .spawn()
            .ok()?;
        let pid = child.id() as i32;
        let mut sin = child.stdin.take();
        let out = child.stdout.take();
        let answer = (|| {
            let sin = sin.as_mut()?;
            for (i, method, params) in [
                (1, "initialize", json!({ "protocolVersion": 1, "clientCapabilities": {} })),
                (2, "_x.ai/billing", json!({})),
            ] {
                let line = json!({ "jsonrpc": "2.0", "id": i, "method": method, "params": params });
                writeln!(sin, "{line}").ok()?;
            }
            sin.flush().ok()?;
            // a thread reads the lines: one can wait in the pipe's buffer
            let (tx, rx) = mpsc::channel::<String>();
            let mut out = out?;
            thread::spawn(move || {
                use std::io::BufRead;
                for line in std::io::BufReader::new(&mut out).lines().map_while(Result::ok) {
                    if tx.send(line).is_err() {
                        return;
                    }
                }
            });
            let end = Instant::now() + Duration::from_secs(30);
            loop {
                let left = end.checked_duration_since(Instant::now())?;
                let line = rx.recv_timeout(left.max(Duration::from_millis(10))).ok()?;
                let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
                if msg.get("id").and_then(Value::as_i64) == Some(2) {
                    return Some(grok_limits(msg.get("result").unwrap_or(&Value::Null))).filter(|w| !w.is_empty());
                }
            }
        })();
        unsafe {
            libc::killpg(pid, libc::SIGKILL);
        }
        drop(sin);
        let _ = child.wait();
        answer
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_times_read_as_python_reads_them() {
        assert_eq!(iso_epoch("1970-01-02T00:00:00+00:00"), Some(86_400.0));
        assert_eq!(iso_epoch("2026-12-13T10:00:00Z"), Some(1_797_156_000.0));
        assert_eq!(iso_epoch("2026-12-13T12:00:00+02:00"), Some(1_797_156_000.0));
        assert_eq!(iso_epoch("not a time"), None);
        assert_eq!(drop_fraction("2026-12-13T10:00:00.123456+00:00"), "2026-12-13T10:00:00+00:00");
    }

    #[test]
    fn limits_parse_as_python() {
        let sl = json!({"five_hour": {"used_percentage": 12.5, "resets_at": 1_800_000_000}, "seven_day": {"used_percentage": 40.6}});
        assert_eq!(
            claude_limits(&sl),
            vec![json!({"name": "5h", "pct": 12, "resets": 1_800_000_000}), json!({"name": "7d", "pct": 41, "resets": 0})]
        );
        assert!(claude_limits(&json!(null)).is_empty());
        let api = json!({"five_hour": {"utilization": 13.0, "resets_at": "1970-01-01T01:00:00.5+00:00"}, "seven_day": {"utilization": 2, "resets_at": null}});
        assert_eq!(
            claude_oauth_limits(&api),
            vec![json!({"name": "5h", "pct": 13, "resets": 3600}), json!({"name": "7d", "pct": 2, "resets": 0})]
        );
        let raw = json!({"type": "event_msg", "timestamp": "1970-01-01T00:01:40.250Z", "payload": {"type": "token_count",
            "rate_limits": {"primary": {"used_percent": 7.0, "window_minutes": 300, "resets_at": 99},
                            "secondary": {"used_percent": 50.5, "window_minutes": 10080}}}});
        assert_eq!(
            codex_limits(&raw),
            vec![json!({"name": "5h", "pct": 7, "resets": 99}), json!({"name": "7d", "pct": 50, "resets": 0})]
        );
        assert_eq!(raw_time(&raw), 100.0);
        assert!(codex_limits(&json!({"type": "response_item"})).is_empty());
        assert_eq!(window_name(Some(&json!(43200))), "30d");
        assert_eq!(window_name(None), "?");
        let bill = json!({"config": {"creditUsagePercent": 33.4, "currentPeriod": {"type": "USAGE_PERIOD_TYPE_MONTHLY", "end": "1970-01-01T00:00:10.9Z"}}});
        assert_eq!(grok_limits(&bill), vec![json!({"name": "30d", "pct": 33, "resets": 10.0})]);
        assert!(grok_limits(&json!({"config": {}})).is_empty());
    }

    #[test]
    fn agy_limits_and_pools() {
        let text = "Gemini Models\tFive hour limit\t80%\t1970-01-01T00:00:20Z\n\
                    Claude and GPT models\tWeekly limit\t25.5%\tsoon\n\
                    Gemini Models\tWeekly limit\t10%\t1970-01-01T00:00:30Z\n\
                    junk line\n";
        let ws = agy_limits(text);
        assert_eq!(ws[0], json!({"name": "5h", "pool": "Gemini", "pct": 20, "resets": 20.0}));
        assert_eq!(ws[1], json!({"name": "7d", "pool": "Claude/GPT", "pct": 74, "resets": null}));
        assert_eq!(ws.len(), 3);
        let (shown, more) = agy_shown(&ws, &["gemini-3-pro".into()]);
        assert_eq!(shown.iter().map(|w| w["name"].as_str().unwrap()).collect::<Vec<_>>(), ["5h", "7d"]);
        assert_eq!(more, vec![json!({"name": "Claude/GPT 7d", "pool": "Claude/GPT", "pct": 74, "resets": null})]);
        let (shown, _) = agy_shown(&ws, &["claude-sonnet".into()]);
        assert_eq!(shown[0]["pool"], "Claude/GPT");
    }

    #[test]
    fn model_lists_parse_as_python() {
        let rows = agy_model_rows("gemini-4-neon-high\tGemini 4 Neon (High)\ngemini-4-neon-low\tGemini 4 Neon (Low)\nfoo-max\tFoo Max\nBad\tx\n");
        assert_eq!(
            rows,
            vec![
                json!({"name": "", "label": "default", "efforts": [""]}),
                json!({"name": "gemini-4-neon", "label": "Gemini 4 Neon", "efforts": ["", "low", "high"]}),
                json!({"name": "foo-max", "label": "Foo Max", "efforts": [""]}),
            ]
        );
        let dir = std::env::temp_dir().join(format!("tabit-codex-models-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(codex_models_in(&dir), vec![json!({"name": "", "label": "default", "efforts": [""]})]);
        fs::write(
            dir.join("models_cache.json"),
            r#"{"models": [{"slug": "gpt-5", "display_name": "GPT-5", "visibility": "list",
                "supported_reasoning_levels": [{"effort": "low"}, {"effort": "high"}]},
               {"slug": "gpt-5-mini", "visibility": "list", "supported_reasoning_levels": [{"effort": "high"}]},
               {"slug": "hidden", "visibility": "hide"}]}"#,
        )
        .unwrap();
        assert_eq!(
            codex_models_in(&dir),
            vec![
                json!({"name": "", "label": "default", "efforts": ["", "high"]}),
                json!({"name": "gpt-5", "label": "GPT-5", "efforts": ["", "low", "high"]}),
                json!({"name": "gpt-5-mini", "label": "gpt-5-mini", "efforts": ["", "high"]}),
            ]
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn logins_are_labelled_as_python() {
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use base64::Engine;
        let claims = URL_SAFE_NO_PAD.encode(
            r#"{"email":"me@example.com","https://api.openai.com/auth":{"chatgpt_plan_type":"plus"}}"#,
        );
        let auth = format!(r#"{{"tokens": {{"id_token": "h.{claims}.s"}}}}"#);
        let info = codex_auth_info(Some(&auth));
        assert_eq!(info, json!({"loggedIn": true, "email": "me@example.com", "subscriptionType": "plus"}));
        assert_eq!(codex_auth_info(None), json!({"loggedIn": false}));
        assert_eq!(login_label("", Some(&info)), "Default — me@example.com · plus");
        assert_eq!(login_label("Work", Some(&json!({"loggedIn": false}))), "Work — not logged in");
        assert_eq!(login_label("Work", Some(&json!({}))), "Work — not logged in");
        assert_eq!(login_label("Work", Some(&json!({"loggedIn": true}))), "Work — logged in");
        assert_eq!(login_label("", None), "Default");
    }

    #[test]
    fn the_token_stays_off_the_command_line() {
        let creds = r#"{"claudeAiOauth": {"accessToken": "sk-secret-123", "expiresAt": 4000000000000}}"#;
        let token = fetch::usage_token(creds, 1_000.0).unwrap();
        let (args, input) = fetch::usage_request(&token);
        assert!(args.iter().all(|a| !a.contains("sk-secret")));
        assert!(args.contains(&"@-"));
        assert!(input.starts_with("Authorization: Bearer sk-secret-123\n"));
        // past its time (30 s of slack), missing, or with a line break: no ask
        assert_eq!(fetch::usage_token(creds, 4_000_000_000.0 - 10.0), None);
        assert_eq!(fetch::usage_token(r#"{"claudeAiOauth": {"accessToken": "a\nb", "expiresAt": 4000000000000}}"#, 0.0), None);
        assert_eq!(fetch::usage_token("{}", 0.0), None);
    }

    fn login(token: &str, expires: i64, refresh: &str, refresh_expires: i64) -> String {
        json!({ "claudeAiOauth": { "accessToken": token, "expiresAt": expires * 1000, "refreshToken": refresh, "refreshTokenExpiresAt": refresh_expires * 1000 } }).to_string()
    }

    #[test]
    fn a_login_is_expired_only_when_nothing_can_renew_it() {
        let state = |c: &str| fetch::login_token(c, 1_000.0);
        assert_eq!(state(&login("t", 2_000, "r", 9_000)), Ok("t".into()));
        assert_eq!(state(&login("t", 500, "r", 9_000)), Err("unknown"), "Claude renews this one");
        assert_eq!(state(&login("t", 500, "r", 900)), Err("expired"));
        assert_eq!(state(&login("t", 500, "", 9_000)), Err("expired"));
        assert_eq!(state(&login("t", 2_000, "r", 900)), Ok("t".into()), "still works: ask");
        // an older Claude keeps no time for the second token
        assert_eq!(state(r#"{"claudeAiOauth": {"accessToken": "t", "expiresAt": 500000, "refreshToken": "r"}}"#), Err("unknown"));
        for none in ["", "{}", "not json", r#"{"claudeAiOauth": {}}"#] {
            assert_eq!(state(none), Err("unknown"), "{none}");
        }
    }

    #[test]
    fn only_a_refusal_makes_a_login_expired() {
        use std::cell::Cell;
        for (code, want) in [("200", "ok"), ("401", "expired"), ("403", "unknown"), ("429", "unknown"), ("500", "unknown"), ("000", "unknown"), ("", "unknown")] {
            assert_eq!(fetch::login_answer(code), want, "{code}");
        }
        let old = || Some(login("old", 2_000, "r", 9_000));
        assert_eq!(fetch::login_check(&old, &|_| "expired", 1_000.0), "expired");
        assert_eq!(fetch::login_check(&old, &|_| "unknown", 1_000.0), "unknown");
        assert_eq!(fetch::login_check(&|| None, &|_| panic!("nothing to ask with"), 1_000.0), "unknown");
        // Claude renewed the token while tabit asked with the old one
        let reads = Cell::new(0);
        let renewed = || {
            reads.set(reads.get() + 1);
            Some(login(if reads.get() == 1 { "old" } else { "new" }, 2_000, "r", 9_000))
        };
        assert_eq!(fetch::login_check(&renewed, &|t| if t == "new" { "ok" } else { "expired" }, 1_000.0), "ok");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_mac_login_has_its_folder_in_its_name() {
        assert_eq!(fetch::keychain_name(None).unwrap(), "Claude Code-credentials");
        assert_eq!(fetch::keychain_name(Some("abc")).unwrap(), "Claude Code-credentials-ba7816bf");
    }
}
