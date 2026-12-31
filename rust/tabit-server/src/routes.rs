//! HTTP route dispatch for static assets, tabs, files, uploads, admin,
//! chats, groups, planner, and SSE event streams.

use crate::computers::{elsewhere, Computers, Curl, HOP};
use crate::askpass::{Askpass, Waited};
use crate::bridge::TabitBridge;
use crate::chat_service::ChatService;
use crate::http::{
    body_hash, gzip_bytes, parse_query, pct_decode, split_target, HttpRequest, ResponseMeta, StreamRegistry,
    StreamWriter, REMOTE_ICONS,
};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

const REMOTE_FILE_MAX: usize = 8 * 1024 * 1024;
pub const REMOTE_UPLOAD_MAX: usize = 25 * 1024 * 1024;
const REMOTE_PUSH_EVERY: Duration = Duration::from_secs(10);

const DENY_DIRS: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".password-store",
    ".aws",
    ".codex",
    ".kube",
    ".docker",
    ".mozilla",
    ".thunderbird",
    "keyrings",
    ".pki",
];

const DENY_CONFIG: &[&str] = &[
    "gh",
    "rclone",
    "gcloud",
    "hub",
    "op",
    "doctl",
    "github-copilot",
    "Bitwarden CLI",
];

const TEXT_EXTS: &[&str] = &[
    ".md", ".markdown", ".txt", ".log", ".json", ".yaml", ".yml", ".toml", ".ini", ".cfg", ".conf",
    ".csv", ".xml", ".diff", ".patch", ".sql", ".py", ".sh", ".c", ".h", ".cc", ".cpp", ".hpp",
    ".js", ".ts", ".go", ".rs", ".java", ".lua", ".mk", ".cmake", ".html", ".htm",
];

const IMAGE_EXTS: &[(&str, &str)] = &[
    (".png", "image/png"),
    (".jpg", "image/jpeg"),
    (".jpeg", "image/jpeg"),
    (".gif", "image/gif"),
    (".webp", "image/webp"),
    (".svg", "image/svg+xml"),
];

const DOC_CSS: &str = ":root{color-scheme:dark}body{background:#1a1b26;color:#c0caf5;font:15px/1.55 -apple-system,BlinkMacSystemFont,sans-serif;margin:0;padding:14px 16px 40px;word-wrap:break-word}a{color:#7aa2f7}h1,h2,h3{line-height:1.25}h1{font-size:22px}h2{font-size:19px}h3{font-size:16px}code,pre{font:12.5px/1.45 ui-monospace,Menlo,monospace;background:#24283b;border-radius:6px}code{padding:1px 4px}pre{padding:10px;overflow:auto;white-space:pre}pre code{padding:0;background:none}table{border-collapse:collapse;display:block;overflow:auto}td,th{border:1px solid #2f3549;padding:4px 8px}blockquote{border-left:3px solid #414868;margin:0;padding-left:12px;color:#a9b1d6}img{max-width:100%}";

pub struct AppRouter {
    pub bridge: Arc<dyn TabitBridge>,
    pub chat: Arc<ChatService>,
    pub status_streams: Arc<StreamRegistry>,
    pub chat_streams: Arc<StreamRegistry>,
    pub askpass: Arc<Askpass>,
    pub computers: Arc<Computers>,
    /// The page files, gzipped once: name -> the file it came from.
    pages: Mutex<HashMap<String, Page>>,
    kb: crate::kb::Kb,
    /// Remote is off: the notes and nothing else (`notes_only`).
    only_kb: bool,
}

struct Page {
    file: PathBuf,
    stamp: (Option<SystemTime>, u64),
    etag: String,
    gz: Arc<Vec<u8>>,
}

/// The askpass helper's `?token=`.
fn q_token(req: &HttpRequest) -> &str {
    let (_, query) = split_target(&req.target);
    query.split('&').find_map(|kv| kv.strip_prefix("token=")).unwrap_or("")
}

/// Settings the pages may change only on this computer: a phone cannot open
/// more of the computer to itself.
const HERE_ONLY: [&str; 2] = ["remote_files", "remote_desk"];

/// The request comes from this very computer: the 127.0.0.1 door, or
/// Tailscale with one of our own addresses: the way there then starts at
/// that same address (`connect` on UDP only asks the routes, it sends nothing).
fn from_here(req: &HttpRequest) -> bool {
    req.is_local()
        || req
            .header("X-Forwarded-For")
            .and_then(|v| v.rsplit(',').next()?.trim().parse::<std::net::IpAddr>().ok())
            .is_some_and(|ip| {
                let any = if ip.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" };
                let start = std::net::UdpSocket::bind(any).and_then(|s| s.connect((ip, 9)).and_then(|()| s.local_addr()));
                start.is_ok_and(|a| a.ip() == ip)
            })
}

/// The parts' JPEGs in one body, and where each goes in X-Desk-Parts:
/// "x,y,w,h,bytes;...". 204: nothing changed. Never gzipped: JPEG is packed.
fn send_live(writer: &mut StreamWriter, live: Option<crate::desk::DeskLive>) {
    let mut extra_headers = vec![("Cache-Control".into(), "no-store".into()), ("X-Content-Type-Options".into(), "nosniff".into())];
    let (mut status, mut body) = (204, Vec::new());
    if let Some(l) = live {
        status = 200;
        let map: Vec<String> = l.parts.iter().map(|p| format!("{},{},{},{},{}", p.rect.0, p.rect.1, p.rect.2, p.rect.3, p.jpeg.len())).collect();
        extra_headers.push(("X-Desk-Id".into(), l.id));
        extra_headers.push(("X-Desk-Size".into(), format!("{}x{}", l.screen_w, l.screen_h)));
        extra_headers.push(("X-Desk-Parts".into(), map.join(";")));
        body = l.parts.into_iter().flat_map(|p| p.jpeg).collect();
    }
    let meta = ResponseMeta { status, ctype: "application/octet-stream".into(), extra_headers, body };
    writer.send_payload(&meta, &meta.body, false);
}

impl AppRouter {
    pub fn new(bridge: Arc<dyn TabitBridge>, chat: Arc<ChatService>) -> Self {
        let computers = Computers::new(Arc::new(Curl), bridge.share_dir().join("computers.json"));
        chat.set_computers(Arc::clone(&computers));
        Self {
            computers,
            bridge,
            chat,
            status_streams: Arc::new(StreamRegistry::new()),
            chat_streams: Arc::new(StreamRegistry::new()),
            askpass: Arc::new(Askpass::new()),
            pages: Mutex::new(HashMap::new()),
            kb: crate::kb::Kb::default(),
            only_kb: false,
        }
    }

    /// For the notes page while Remote is off: no chat, no tabs, no typing,
    /// no files. (The server around it opens the 127.0.0.1 door only.)
    pub fn notes_only(mut self) -> Self {
        self.only_kb = true;
        self
    }

    pub fn handle(&self, req: &HttpRequest, mut writer: StreamWriter, stop: &AtomicBool) {
        let (path, query) = split_target(&req.target);
        let q = parse_query(query);
        let trimmed = path.trim_matches('/');
        let parts: Vec<&str> = if trimmed.is_empty() {
            Vec::new()
        } else {
            trimmed.split('/').collect()
        };

        if self.only_kb {
            let page = matches!(path.as_str(), "/kb" | "/kb.js" | "/settings.js" | "/zh-hant.json") || REMOTE_ICONS.contains(&path.as_str());
            if !page && parts.get(..2) != Some(&["api", "kb"][..]) {
                writer.send_bytes(404, "text/plain", b"Remote is off (tabit's Settings > Remote)");
                return;
            }
        }

        if path == "/api/computers" || path.starts_with("/api/") && elsewhere(req).is_some() {
            self.other_computers(req, &mut writer, stop);
            return;
        }

        if req.method == "POST" {
            self.handle_post(req, &path, &q, &parts, &mut writer);
            return;
        }
        if req.method != "GET" {
            writer.send_json(405, &json!({ "error": "method not allowed" }));
            return;
        }

        // 1. Tab screen capture
        if parts.len() == 4 && parts[0] == "api" && parts[1] == "tabs" && parts[3] == "screen" {
            // what a tab shows is as private as typing into it (Python: 403)
            if !self.bridge.send_enabled() {
                writer.send_json(
                    403,
                    &json!({ "error": "typing from the phone is off (Settings > Remote)" }),
                );
                return;
            }
            let tab_id = pct_decode(parts[2]);
            let color = q.get("color").is_some_and(|v| v == "1");
            let back: usize = q
                .get("back")
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(0)
                .min(3000);
            let want = wanted_room(q.get("cols").map(String::as_str), q.get("rows").map(String::as_str));
            let (cols, rows) = (want.map(|w| w.0), want.map(|w| w.1));
            let (code, body) = self.bridge.tab_screen(&tab_id, color, back, cols, rows);
            writer.send_json(code, &body);
            return;
        }

        if parts.first() == Some(&"api") && parts.get(1) == Some(&"askpass") {
            let (code, res) = self.askpass_get(req, &parts[2..]);
            writer.send_json(code, &res);
            return;
        }

        if parts.len() == 3 && parts[0] == "api" && parts[1] == "desk" {
            self.desk_get(req, parts[2], &q, &mut writer);
            return;
        }

        if parts.len() == 3 && parts[0] == "api" && parts[1] == "kb" {
            self.kb_get(req, parts[2], &q, &mut writer);
            return;
        }

        // 2. Chats / Groups / Planner API & SSE
        if matches!(
            parts.get(..2),
            Some(["api", "chats" | "chat-groups" | "planner"])
        ) {
            self.handle_chat_get(req, &q, &parts, writer, stop);
            return;
        }

        // 3. Static HTML / JS / Manifests / Icons
        match path.as_str() {
            "/" | "/index.html" | "/chat" => {
                self.send_page(req, "chat.html", "text/html; charset=utf-8", &mut writer);
            }
            "/settings.js" => self.send_page(req, "settings.js", "text/javascript; charset=utf-8", &mut writer),
            // the settings' texts in Traditional Chinese; an older tabit has none (404)
            "/zh-hant.json" => Self::send_zh(req, &mut writer),
            "/terminal" => self.send_page(req, "remote.html", "text/html; charset=utf-8", &mut writer),
            "/kb" => self.send_page(req, "kb.html", "text/html; charset=utf-8", &mut writer),
            "/kb.js" => self.send_page(req, "kb.js", "text/javascript; charset=utf-8", &mut writer),
            "/manifest.webmanifest" => {
                let m = json!({
                    "name": "tabit",
                    "short_name": "tabit",
                    "start_url": "terminal",
                    "scope": "./",
                    "display": "standalone",
                    "background_color": "#1a1b26",
                    "theme_color": "#1a1b26",
                    "icons": [
                        { "src": "icon-192.png", "sizes": "192x192", "type": "image/png" },
                        { "src": "icon-512.png", "sizes": "512x512", "type": "image/png" },
                        { "src": "icon-maskable.png", "sizes": "512x512", "type": "image/png", "purpose": "maskable" }
                    ]
                });
                writer.send_bytes(
                    200,
                    "application/manifest+json",
                    serde_json::to_string(&m).unwrap().as_bytes(),
                );
            }
            "/chat.webmanifest" => {
                let m = json!({
                    "name": "tabit chat",
                    "short_name": "chat",
                    "start_url": "./",
                    "scope": "./",
                    "display": "standalone",
                    "background_color": "#1a1b26",
                    "theme_color": "#1a1b26",
                    "icons": [
                        { "src": "icon-192.png", "sizes": "192x192", "type": "image/png" },
                        { "src": "icon-512.png", "sizes": "512x512", "type": "image/png" }
                    ]
                });
                writer.send_bytes(
                    200,
                    "application/manifest+json",
                    serde_json::to_string(&m).unwrap().as_bytes(),
                );
            }
            p if REMOTE_ICONS.contains(&p) => {
                self.serve_icon(p, &mut writer);
            }
            "/api/status" => match self.bridge.snapshot() {
                Ok(snap) => writer.send_json(200, &snap),
                Err((code, body)) => writer.send_json(code, &body),
            },
            "/api/events" => {
                self.stream_status(writer, stop);
            }
            "/api/admin/state" => {
                if !self.bridge.send_enabled() {
                    writer.send_json(
                        403,
                        &json!({ "error": "typing from the phone is off (Settings > Remote)" }),
                    );
                } else {
                    let (code, mut body) = self.bridge.admin("state", &json!({}));
                    body["here"] = json!(from_here(req));
                    writer.send_json(code, &body);
                }
            }
            "/api/file" => {
                self.serve_file(&q, &mut writer);
            }
            "/api/dirs" => {
                self.serve_dirs(&q, &mut writer);
            }
            "/api/new-options" => {
                if !self.bridge.send_enabled() {
                    writer.send_json(
                        403,
                        &json!({ "error": "managing tabs from the phone is off (Settings > Remote)" }),
                    );
                } else {
                    writer.send_json(200, &self.bridge.new_options());
                }
            }
            _ => writer.send_bytes(404, "text/plain", b"not found"),
        }
    }

    /// The chats of the user's other computers, and what a page does in one.
    fn other_computers(&self, req: &HttpRequest, writer: &mut StreamWriter, stop: &AtomicBool) {
        if !self.bridge.send_enabled() {
            writer.send_json(403, &json!({ "error": "chat is off (Settings > Remote > Allow typing into tabs)" }));
            return;
        }
        // one hop only: another tabit asks for what is here
        let on = self.bridge.computers_enabled() && req.header(HOP).is_none();
        match elsewhere(req) {
            Some((pc, target)) if on => self.computers.pass_on(&pc, &target, req, writer, &self.chat_streams, stop),
            Some(_) => writer.send_json(404, &json!({ "error": "other computers are not shown here" })),
            None if on && req.method == "GET" => writer.send_json(200, &self.computers.view()),
            None => writer.send_json(200, &json!({ "me": "", "computers": [], "busy": false })),
        }
    }

    fn handle_post(
        &self,
        req: &HttpRequest,
        path: &str,
        q: &std::collections::HashMap<String, String>,
        parts: &[&str],
        writer: &mut StreamWriter,
    ) {
        if path == "/api/upload" {
            self.handle_upload(req, q, writer);
            return;
        }
        let body: Value = match serde_json::from_slice::<Value>(&req.body) {
            Ok(v) if v.is_object() => v,
            _ => {
                writer.send_json(400, &json!({ "error": "body must be a JSON object" }));
                return;
            }
        };

        if matches!(
            parts.get(..2),
            Some(["api", "chats" | "chat-groups" | "planner"])
        ) {
            if !self.bridge.send_enabled() {
                writer.send_json(
                    403,
                    &json!({ "error": "chat is off (Settings > Remote > Allow typing into tabs)" }),
                );
                return;
            }
            let decoded: Vec<String> = parts[2..].iter().map(|s| pct_decode(s)).collect();
            let refs: Vec<&str> = decoded.iter().map(String::as_str).collect();
            let (code, res) = match parts[1] {
                "chat-groups" => self.chat.handle_groups_api("POST", &refs, &body),
                "planner" => self.chat.handle_planner_api("POST", &refs, &body),
                _ => self.chat.handle_chats_api("POST", &refs, &body),
            };
            writer.send_json(code, &res);
            return;
        }

        if parts.first() == Some(&"api") && parts.get(1) == Some(&"askpass") {
            let (code, res) = self.askpass_post(req, &parts[2..], &body);
            writer.send_json(code, &res);
            return;
        }
        if parts.len() == 3 && parts[0] == "api" && parts[1] == "desk" {
            let (code, res) = self.desk_post(parts[2], &body);
            writer.send_json(code, &res);
            return;
        }
        if parts.len() == 3 && parts[0] == "api" && parts[1] == "kb" {
            let (code, res) = self.kb_post(req, parts[2], &body);
            writer.send_json(code, &res);
            return;
        }
        if parts == ["api", "dirs", "new"] {
            let (code, res) = self.mkdir(&body);
            writer.send_json(code, &res);
            return;
        }
        if parts == ["api", "new"] {
            if !self.bridge.send_enabled() {
                writer.send_json(
                    403,
                    &json!({ "error": "managing tabs from the phone is off (Settings > Remote)" }),
                );
                return;
            }
            let (code, res) = self.bridge.tab_manage("new", None, &body);
            writer.send_json(code, &res);
            return;
        }
        if parts.len() == 3 && parts[0] == "api" && parts[1] == "admin" && parts[2] != "state" {
            if !self.bridge.send_enabled() {
                writer.send_json(
                    403,
                    &json!({ "error": "typing from the phone is off (Settings > Remote)" }),
                );
                return;
            }
            let op = pct_decode(parts[2]);
            if op == "set" && !from_here(req) && body.as_object().is_some_and(|m| HERE_ONLY.iter().any(|k| m.contains_key(*k))) {
                writer.send_json(403, &json!({ "error": "this switch opens more of the computer: change it on the computer itself" }));
                return;
            }
            let (code, res) = self.bridge.admin(&op, &body);
            writer.send_json(code, &res);
            return;
        }
        if parts.len() == 3 && parts[0] == "api" && parts[1] == "groups" {
            if !self.bridge.send_enabled() {
                writer.send_json(
                    403,
                    &json!({ "error": "managing tabs from the phone is off (Settings > Remote)" }),
                );
                return;
            }
            let color = pct_decode(parts[2]);
            let (code, res) = self.bridge.tab_manage("groupop", Some(&color), &body);
            writer.send_json(code, &res);
            return;
        }
        if parts.len() == 4 && parts[0] == "api" && parts[1] == "tabs" {
            let tid = pct_decode(parts[2]);
            let op = parts[3];
            if matches!(op, "close" | "group" | "move" | "rename" | "account") {
                if !self.bridge.send_enabled() {
                    writer.send_json(
                        403,
                        &json!({ "error": "managing tabs from the phone is off (Settings > Remote)" }),
                    );
                    return;
                }
                let (code, res) = self.bridge.tab_manage(op, Some(&tid), &body);
                writer.send_json(code, &res);
                return;
            }
            if matches!(op, "send" | "key" | "type" | "ack") {
                if !self.bridge.send_enabled() {
                    writer.send_json(
                        403,
                        &json!({ "error": "typing from the phone is off (Settings > Remote)" }),
                    );
                    return;
                }
                let (code, res) = self.bridge.tab_act(&tid, op, &body);
                writer.send_json(code, &res);
                return;
            }
        }
        writer.send_json(404, &json!({ "error": "not found" }));
    }

    /// The notes' folder, or why this visitor may not read it: the switch in
    /// Settings, and on the phone also "Allow opening files".
    fn kb_root(&self, req: &HttpRequest) -> Result<PathBuf, (u16, String)> {
        let s = tabit_core::config::load_settings(&self.bridge.config_dir().join("settings.json"));
        if !s.get("kb_on").and_then(|v| v.as_bool()).unwrap_or(false) {
            return Err((403, "The knowledge base is off. On the computer, turn it on in tabit's Settings > Knowledge.".into()));
        }
        if !req.is_local() && !self.bridge.files_enabled() {
            return Err((403, "Reading files from the phone is off. On the computer, turn it on in tabit's Settings > Remote.".into()));
        }
        let root = crate::kb::folder(&s);
        if let Some(why) = crate::kb::folder_problem(&root) {
            return Err((403, format!("{}: {why}", root.display())));
        }
        if !root.is_dir() {
            return Err((404, format!("The folder {} is not there. Settings > Knowledge can make it.", root.display())));
        }
        Ok(root)
    }

    fn kb_get(&self, req: &HttpRequest, what: &str, q: &std::collections::HashMap<String, String>, writer: &mut StreamWriter) {
        let root = match self.kb_root(req) {
            Ok(r) => r,
            Err((code, why)) => return writer.send_json(code, &json!({ "error": why })),
        };
        let arg = |k: &str| q.get(k).map(String::as_str).unwrap_or("");
        match what {
            "list" => writer.send_json(200, &self.kb.list(&root)),
            // what this page may do here, and how the folder stands
            "state" => {
                let mut st = crate::kb_git::state(&crate::tailscale::SystemRunner, &root);
                st["here"] = json!(req.is_local());
                st["send"] = json!(self.bridge.send_enabled());
                st["chat"] = json!(!self.only_kb);
                if st["changed"].as_u64() > Some(0) || st["ahead"].as_u64() > Some(0) {
                    st["held"] = json!(crate::kb_git::held(&crate::tailscale::SystemRunner, &root));
                }
                if let Some((at, text, by)) = crate::kb_curator::last(&self.bridge.share_dir()) {
                    st["ai"] = json!({ "at": at, "said": text, "by": by });
                }
                st["tidy"] = crate::kb_tidy::state(&self.bridge.share_dir(), &root);
                writer.send_json(200, &st);
            }
            "note" => match self.kb.note(&root, arg("p")) {
                Some(n) => writer.send_json(200, &n),
                None => writer.send_json(404, &json!({ "error": "that note is not here any more" })),
            },
            "raw" => match self.kb.raw(&root, arg("p")) {
                Ok(v) => writer.send_json(200, &v),
                Err((code, why)) => writer.send_json(code, &json!({ "error": why })),
            },
            "topics" => writer.send_json(200, &self.kb.topics(&root)),
            "search" => writer.send_json(200, &self.kb.search(&root, &arg("q").chars().take(200).collect::<String>())),
            "file" => {
                let found = crate::kb::picture(&root, arg("p")).filter(|f| self.file_problem(f).is_none());
                let ext = found.as_ref().and_then(|f| f.extension()?.to_str()).map(|e| format!(".{}", e.to_ascii_lowercase()));
                let mime = IMAGE_EXTS.iter().find(|(k, _)| Some(*k) == ext.as_deref()).map(|(_, m)| *m);
                let small = found.as_ref().and_then(|f| fs::metadata(f).ok()).is_some_and(|m| m.len() <= REMOTE_FILE_MAX as u64);
                match (mime, found.filter(|_| small).and_then(|f| fs::read(f).ok())) {
                    (Some(m), Some(data)) => Self::send_file_ok(writer, m, &data),
                    _ => Self::send_file_err(writer, 404, "no such picture"),
                }
            }
            _ => writer.send_bytes(404, "text/plain", b"not found"),
        }
    }

    fn kb_post(&self, req: &HttpRequest, what: &str, body: &Value) -> (u16, Value) {
        let root = match self.kb_root(req) {
            Ok(r) => r,
            Err((code, why)) => return (code, json!({ "error": why })),
        };
        // all change something on the computer: the phone needs "typing" for it
        if !req.is_local() && !self.bridge.send_enabled() {
            return (403, json!({ "error": "typing from the phone is off (Settings > Remote)" }));
        }
        let text = |k: &str| body.get(k).and_then(|v| v.as_str()).unwrap_or("");
        let told = |r: Result<Value, crate::kb::Refused>| r.map_or_else(|(code, why)| (code, json!({ "error": why })), |v| (200, v));
        match what {
            "save" => told(self.kb.save(&root, text("p"), text("text"), text("have"))),
            "new" => {
                let tags: Vec<String> = text("tags").split([',', '\u{3001}', '\u{ff0c}']).map(|t| t.trim().trim_start_matches('#').to_string()).filter(|t| !t.is_empty()).collect();
                told(self.kb.create(&root, text("dir"), text("title"), &tags, text("text"), &today_ymd()))
            }
            "sync" => {
                let anyway = body.get("anyway").and_then(|v| v.as_bool()).unwrap_or(false);
                match crate::kb_git::sync(&crate::tailscale::SystemRunner, &root, "kb: notes changed on this computer", None, anyway) {
                    Ok(said) => (200, json!({ "ok": true, "said": said })),
                    Err(e @ crate::kb_git::Stop::Held(_)) => (409, json!({ "error": e.to_string(), "held": true })),
                    Err(e) => (409, json!({ "error": e.to_string() })),
                }
            }
            "tidy" => match crate::kb_tidy::ask(&self.bridge.share_dir()) {
                true => (200, json!({ "ok": true })),
                false => (409, json!({ "error": "the daily tidy-up is off (Settings > Notes)" })),
            },
            // the note as a tab of tabit, to write in it
            "open" => {
                let path = body.get("p").and_then(|v| v.as_str()).unwrap_or("");
                if self.kb.note(&root, path).is_none() {
                    return (404, json!({ "error": "that note is not here any more" }));
                }
                self.bridge.tab_ops("open_note", None, &json!({ "path": root.join(path) }))
            }
            _ => (404, json!({ "error": "not found" })),
        }
    }

    /// GET /api/desk/state, /api/desk/live?have=&wait= (what changed on the
    /// screen) and /api/desk/frame?w=&have= (whole pictures, for a page that
    /// was open before tabit had `live`). All need typing from the phone on;
    /// the pictures also need the desktop view's own switch (`desk_why`).
    fn desk_get(&self, req: &HttpRequest, what: &str, q: &std::collections::HashMap<String, String>, writer: &mut StreamWriter) {
        if !matches!(what, "state" | "live" | "frame") {
            writer.send_bytes(404, "text/plain", b"not found");
            return;
        }
        if !self.bridge.send_enabled() {
            writer.send_json(403, &json!({ "error": "typing from the phone is off (Settings > Remote)" }));
            return;
        }
        let why = self.bridge.desk_why();
        if what == "state" {
            let (w, h, ime) = if why.is_none() { self.bridge.desk_info() } else { (0, 0, String::new()) };
            writer.send_json(
                200,
                &json!({ "ok": why.is_none(), "why": why.unwrap_or_default(), "w": w, "h": h, "ime": ime, "here": from_here(req), "mac": cfg!(target_os = "macos") }),
            );
            return;
        }
        if let Some(why) = why {
            writer.send_json(403, &json!({ "error": why }));
            return;
        }
        if what == "live" {
            let wait = q.get("wait").and_then(|v| v.parse().ok()).unwrap_or(0).min(crate::desk::LIVE_MAX_WAIT_MS);
            match self.bridge.desk_live(q.get("have").map_or("", String::as_str), Duration::from_millis(wait)) {
                Ok(live) => send_live(writer, live),
                Err((code, why)) => writer.send_json(code, &json!({ "error": why })),
            }
            return;
        }
        let Some(width) = crate::desk::frame_width(q.get("w").map(String::as_str)) else {
            writer.send_json(400, &json!({ "error": "w must be a whole number" }));
            return;
        };
        let frame = match self.bridge.desk_frame(width) {
            Ok(f) => f,
            Err((code, why)) => {
                writer.send_json(code, &json!({ "error": why }));
                return;
            }
        };
        let hash = crate::desk::frame_hash(&frame.jpeg);
        let same = q.get("have").is_some_and(|h| *h == hash);
        writer.send_with_meta(ResponseMeta {
            status: if same { 204 } else { 200 },
            ctype: "image/jpeg".to_string(),
            extra_headers: vec![
                ("Cache-Control".into(), "no-store".into()),
                ("X-Content-Type-Options".into(), "nosniff".into()),
                ("X-Desk-Hash".into(), hash),
                ("X-Desk-Size".into(), format!("{}x{}", frame.screen_w, frame.screen_h)),
            ],
            body: if same { Vec::new() } else { frame.jpeg },
        });
    }

    /// POST /api/desk/tap|scroll|type|key: input for the whole screen. Typed
    /// text is a secret: it goes to the bridge and nowhere else.
    fn desk_post(&self, op: &str, body: &Value) -> (u16, Value) {
        if !matches!(op, "tap" | "scroll" | "type" | "key") {
            return (404, json!({ "error": "not found" }));
        }
        if !self.bridge.send_enabled() {
            return (403, json!({ "error": "typing from the phone is off (Settings > Remote)" }));
        }
        if let Some(why) = self.bridge.desk_why() {
            return (403, json!({ "error": why }));
        }
        let input = match crate::desk::parse_input(op, body) {
            Ok(i) => i,
            Err(e) => return (400, json!({ "error": e })),
        };
        match self.bridge.desk_input(&input) {
            Ok(missed) if op == "type" => (200, json!({ "ok": true, "missed": missed, "ime": self.bridge.desk_info().2 })),
            Ok(via) if op == "tap" && !via.is_empty() => (200, json!({ "ok": true, "via": via })),
            // the page shows which input method is on now
            Ok(_) if crate::desk::is_ime_switch(&input) => (200, json!({ "ok": true, "ime": self.bridge.desk_info().2 })),
            Ok(_) => (200, json!({ "ok": true })),
            Err((code, why)) => (code, json!({ "error": why })),
        }
    }

    /// GET /api/askpass: the open requests (the chat page). GET
    /// /api/askpass/<id>/wait: the helper's wait for its answer, from this
    /// computer only.
    fn askpass_get(&self, req: &HttpRequest, rest: &[&str]) -> (u16, Value) {
        let off = || (403, json!({ "error": "chat is off (Settings > Remote > Allow typing into tabs)" }));
        match rest {
            [] => {
                if !self.bridge.send_enabled() {
                    return off();
                }
                (200, json!({ "asks": self.askpass.list() }))
            }
            [id, "wait"] if req.is_local() => match self.askpass.wait(id, q_token(req), Duration::from_secs(20)) {
                Waited::Pending => (200, json!({ "state": "pending" })),
                Waited::Answered(v) => (200, json!({ "state": "answered", "value": v })),
                Waited::Cancelled => (200, json!({ "state": "cancelled" })),
                Waited::Gone => (200, json!({ "state": "gone" })),
            },
            _ => (404, json!({ "error": "not found" })),
        }
    }

    /// POST /api/askpass {key, prompt, kind}: the helper in a tab asks (this
    /// computer only; `key` is the tab's agent key: its id, or its tmux
    /// session). POST /api/askpass/<id>/answer {value} or {cancel: true}.
    fn askpass_post(&self, req: &HttpRequest, rest: &[&str], body: &Value) -> (u16, Value) {
        if !self.bridge.send_enabled() {
            return (403, json!({ "error": "chat is off (Settings > Remote > Allow typing into tabs)" }));
        }
        let s = |k: &str| body.get(k).and_then(|v| v.as_str()).unwrap_or("");
        match rest {
            [] if req.is_local() => {
                let (code, info) = self.bridge.tab_ops("tab_of_key", Some(s("key")), &json!({}));
                let Some(tab) = info.get("tab").and_then(|v| v.as_str()).filter(|_| code == 200) else {
                    return (404, json!({ "error": "no such tab" }));
                };
                match self.askpass.add(tab, s("prompt"), s("kind"), s("cmd")) {
                    Some((id, token)) => (200, json!({ "id": id, "token": token })),
                    None => (429, json!({ "error": "too many open" })),
                }
            }
            [id, "answer"] => {
                let value = if body.get("cancel").and_then(|v| v.as_bool()) == Some(true) {
                    None
                } else {
                    Some(s("value").to_string())
                };
                if self.askpass.answer(id, value) {
                    (200, json!({ "ok": true }))
                } else {
                    (404, json!({ "error": "the command stopped waiting" }))
                }
            }
            _ => (404, json!({ "error": "not found" })),
        }
    }

    fn handle_chat_get(
        &self,
        req: &HttpRequest,
        q: &std::collections::HashMap<String, String>,
        parts: &[&str],
        mut writer: StreamWriter,
        stop: &AtomicBool,
    ) {
        if !self.bridge.send_enabled() {
            writer.send_json(
                403,
                &json!({ "error": "chat is off (Settings > Remote > Allow typing into tabs)" }),
            );
            return;
        }
        let op = parts.get(3).copied().unwrap_or("");
        if op != "events" && op != "history" {
            let decoded: Vec<String> = parts[2..].iter().map(|s| pct_decode(s)).collect();
            let refs: Vec<&str> = decoded.iter().map(String::as_str).collect();
            let (code, res) = match parts[1] {
                "chat-groups" => self.chat.handle_groups_api("GET", &refs, &json!({})),
                "planner" => self.chat.handle_planner_api("GET", &refs, &json!({})),
                _ => self.chat.handle_chats_api("GET", &refs, &json!({})),
            };
            writer.send_json(code, &res);
            return;
        }

        let is_group = parts[1] == "chat-groups";
        let id = pct_decode(parts[2]);
        if !self.chat.exists(is_group, &id) {
            writer.send_json(
                404,
                &json!({ "error": if is_group { "no such group" } else { "no such chat" } }),
            );
            return;
        }

        if op == "history" {
            let before = q
                .get("before")
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
            let (code, res) = self.chat.chat_history(is_group, &id, before);
            writer.send_json(code, &res);
            return;
        }

        let since = req
            .header("Last-Event-ID")
            .or_else(|| q.get("since").map(String::as_str))
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        let tail = if since == 0 {
            q.get("tail")
                .and_then(|v| v.parse::<usize>().ok())
                .filter(|&n| n > 0)
        } else {
            None
        };
        let kicked = self.chat_streams.register();
        if !writer.start_sse() {
            self.chat_streams.unregister(&kicked);
            return;
        }
        self.chat
            .stream_events(is_group, &id, since, tail, stop, &kicked, |bytes| {
                writer.write_sse_chunk(bytes)
            });
        // a chat stream pushed out by a newer one just ends, as in Python:
        // the browser comes back in a few seconds (only the status stream
        // asks it to wait 30 s)
        self.chat_streams.unregister(&kicked);
    }

    fn stream_status(&self, mut writer: StreamWriter, stop: &AtomicBool) {
        let kicked = self.status_streams.register();
        if !writer.start_sse() {
            self.status_streams.unregister(&kicked);
            return;
        }
        let mut last_key: Option<String> = None;
        while !stop.load(std::sync::atomic::Ordering::Relaxed)
            && !kicked.load(std::sync::atomic::Ordering::Relaxed)
        {
            if let Ok(snap) = self.bridge.snapshot() {
                let mut key_obj = snap.clone();
                if let Some(m) = key_obj.as_object_mut() {
                    m.remove("time");
                }
                let key = serde_json::to_string(&key_obj).unwrap_or_default();
                let frame = if last_key.as_ref() != Some(&key) {
                    last_key = Some(key);
                    format!("event: status\ndata: {snap}\n\n")
                } else {
                    "event: alive\ndata: {}\n\n".to_string()
                };
                if !writer.write_sse_chunk(frame.as_bytes()) {
                    break;
                }
            }
            let deadline = Instant::now() + REMOTE_PUSH_EVERY;
            while Instant::now() < deadline {
                if stop.load(std::sync::atomic::Ordering::Relaxed) {
                    self.status_streams.unregister(&kicked);
                    return;
                }
                if kicked.load(std::sync::atomic::Ordering::Relaxed) {
                    let _ = writer.write_sse_chunk(b"retry: 30000\n\n");
                    self.status_streams.unregister(&kicked);
                    return;
                }
                thread::sleep(Duration::from_millis(100));
            }
        }
        self.status_streams.unregister(&kicked);
    }

    fn read_asset(&self, name: &str) -> Option<Vec<u8>> {
        self.asset_files(name).iter().find_map(|p| fs::read(p).ok())
    }

    /// Where an installed file may be, the first choice first.
    fn asset_files(&self, name: &str) -> Vec<PathBuf> {
        let assets = self.bridge.asset_dir();
        let up = assets.parent().map(|p| p.join(name));
        [Some(assets.join(name)), Some(self.bridge.share_dir().join(name)), up].into_iter().flatten().collect()
    }

    /// A page file. The browser keeps it and asks each time whether it
    /// changed (`no-cache` + ETag): a page that did not change is a 304 with
    /// no body, and an update still shows on the next load. It is gzipped
    /// once per version of the file, not once per request.
    /// The table of the texts in Chinese. A browser asks at each load whether its copy still holds.
    fn send_zh(req: &HttpRequest, writer: &mut StreamWriter) {
        let body = tabit_core::lang::ZH_HANT.as_bytes();
        let etag = format!("W/\"{}\"", body_hash(body));
        let same = req.header("If-None-Match").is_some_and(|v| v.split(',').any(|t| t.trim() == etag));
        writer.send_with_meta(ResponseMeta {
            status: if same { 304 } else { 200 },
            ctype: "application/json".into(),
            extra_headers: vec![("Cache-Control".into(), "no-cache".into()), ("ETag".into(), etag), ("Vary".into(), "Accept-Encoding".into())],
            body: if same { Vec::new() } else { body.to_vec() },
        });
    }

    fn send_page(&self, req: &HttpRequest, name: &str, ctype: &str, writer: &mut StreamWriter) {
        let found = self.asset_files(name).into_iter().find_map(|p| {
            let md = fs::metadata(&p).ok().filter(|m| m.is_file())?;
            Some((p, (md.modified().ok(), md.len())))
        });
        let missing = format!("{name} not installed");
        let Some((file, stamp)) = found else {
            writer.send_bytes(404, "text/plain", missing.as_bytes());
            return;
        };
        let mut raw = None;
        let kept = {
            let pages = self.pages.lock().unwrap_or_else(|e| e.into_inner());
            pages.get(name).filter(|p| p.file == file && p.stamp == stamp).map(|p| (p.etag.clone(), Arc::clone(&p.gz)))
        };
        let (etag, gz) = match kept {
            Some(k) => k,
            None => {
                let packed = fs::read(&file).ok().and_then(|b| {
                    let gz = gzip_bytes(&b, flate2::Compression::best())?;
                    Some((format!("W/\"{}\"", body_hash(&b)), Arc::new(gz), b))
                });
                let Some((etag, gz, b)) = packed else {
                    writer.send_bytes(404, "text/plain", missing.as_bytes());
                    return;
                };
                raw = Some(b);
                let page = Page { file: file.clone(), stamp, etag: etag.clone(), gz: Arc::clone(&gz) };
                self.pages.lock().unwrap_or_else(|e| e.into_inner()).insert(name.to_string(), page);
                (etag, gz)
            }
        };
        let same = req.header("If-None-Match").is_some_and(|v| v.split(',').any(|t| t.trim() == etag));
        let mut meta = ResponseMeta {
            status: if same { 304 } else { 200 },
            ctype: ctype.to_string(),
            extra_headers: vec![
                ("Cache-Control".into(), "no-cache".into()),
                ("ETag".into(), etag),
                ("Vary".into(), "Accept-Encoding".into()),
            ],
            body: Vec::new(),
        };
        // notes may hold text from anywhere: on their page only our own
        // script file runs, and nothing is loaded from or sent elsewhere
        if name == "kb.html" {
            let csp = "default-src 'none'; script-src 'self'; style-src 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; \
                       manifest-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";
            meta.extra_headers.push(("Content-Security-Policy".into(), csp.into()));
            meta.extra_headers.push(("Referrer-Policy".into(), "no-referrer".into()));
        }
        if same {
            writer.send_payload(&meta, &[], false);
        } else if writer.takes_gzip() {
            writer.send_payload(&meta, &gz, true);
        } else {
            let raw = raw.or_else(|| fs::read(&file).ok()).unwrap_or_default();
            writer.send_payload(&meta, &raw, false);
        }
    }

    fn serve_icon(&self, path: &str, writer: &mut StreamWriter) {
        let (file, size) = match path {
            "/icon.svg" => ("tabit-remote.svg", None),
            "/favicon.png" => ("tabit-remote.svg", Some(32)),
            "/apple-touch-icon.png" => ("tabit-remote-app.svg", Some(180)),
            "/icon-192.png" => ("tabit-remote.svg", Some(192)),
            "/icon-512.png" => ("tabit-remote.svg", Some(512)),
            "/icon-maskable.png" => ("tabit-remote-app.svg", Some(512)),
            _ => {
                writer.send_bytes(404, "text/plain", b"icon not installed");
                return;
            }
        };
        let Some(svg) = self.read_asset(file) else {
            writer.send_bytes(404, "text/plain", b"icon not installed");
            return;
        };
        if let Some(sz) = size {
            if let Some(png) = self.bridge.render_svg_png(&svg, sz) {
                Self::send_icon(writer, "image/png", png);
                return;
            }
        }
        Self::send_icon(writer, "image/svg+xml", svg);
    }

    /// Icons are kept a day: drawing one takes the GTK thread, and the pages
    /// ask for a new `?v=` when an icon changes.
    fn send_icon(writer: &mut StreamWriter, ctype: &str, body: Vec<u8>) {
        let extra_headers = vec![("Cache-Control".into(), "private, max-age=86400".into())];
        writer.send_with_meta(ResponseMeta { status: 200, ctype: ctype.to_string(), extra_headers, body });
    }

    fn upload_name(raw: &str) -> String {
        let base = raw.replace('\\', "/");
        let leaf = base.rsplit('/').next().unwrap_or("").trim();
        let cleaned: String = leaf
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || matches!(c, '.' | '-' | '_') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let trimmed = cleaned.trim_start_matches(['.', '_']);
        let capped: String = trimmed.chars().take(100).collect();
        if capped.is_empty() {
            "upload".to_string()
        } else {
            capped
        }
    }

    fn handle_upload(
        &self,
        req: &HttpRequest,
        q: &std::collections::HashMap<String, String>,
        writer: &mut StreamWriter,
    ) {
        if !self.bridge.send_enabled() {
            writer.send_json(
                403,
                &json!({ "error": "uploads come with typing (Settings > Remote)" }),
            );
            return;
        }
        if req.body.is_empty() {
            writer.send_json(400, &json!({ "error": "empty upload" }));
            return;
        }
        if req.body.len() > REMOTE_UPLOAD_MAX {
            writer.send_json(413, &json!({ "error": "bigger than 25 MB" }));
            return;
        }
        let name = Self::upload_name(q.get("name").map(String::as_str).unwrap_or(""));
        let folder = self.bridge.upload_dir().join(today_ymd());
        if let Err(e) = fs::create_dir_all(&folder) {
            writer.send_json(500, &json!({ "error": e.to_string() }));
            return;
        }
        let (stem, ext) = match name.rfind('.') {
            Some(i) if i > 0 => (&name[..i], &name[i..]),
            _ => (name.as_str(), ""),
        };
        let mut chosen: Option<(PathBuf, fs::File)> = None;
        for n in 0..1000 {
            let fname = if n == 0 {
                name.clone()
            } else {
                format!("{stem}-{n}{ext}")
            };
            let cand = folder.join(fname);
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&cand)
            {
                Ok(f) => {
                    chosen = Some((cand, f));
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => {
                    writer.send_json(500, &json!({ "error": e.to_string() }));
                    return;
                }
            }
        }
        let Some((path, mut file)) = chosen else {
            writer.send_json(409, &json!({ "error": "too many files with that name" }));
            return;
        };
        if let Err(e) = std::io::Write::write_all(&mut file, &req.body) {
            let _ = fs::remove_file(&path);
            writer.send_json(400, &json!({ "error": e.to_string() }));
            return;
        }
        writer.send_json(200, &json!({ "path": path, "size": req.body.len() }));
    }

    fn deny_name_re() -> &'static regex::Regex {
        static RE: OnceLock<regex::Regex> = OnceLock::new();
        RE.get_or_init(|| {
            regex::Regex::new(
                r"(?i)(^\.env(\..*)?$|^id_(rsa|dsa|ecdsa|ed25519)|\.(key|pem|p12|pfx|kdbx|keystore|jks)$|^\.netrc$|^\.git-credentials$|^\.pgpass$|^telegram\.json$|credentials|secret|passw|tokens?\b|\bauth\b)",
            )
            .unwrap()
        })
    }

    fn file_problem(&self, real: &Path) -> Option<String> {
        let home = expand_tilde("~");
        let home_real = fs::canonicalize(&home).unwrap_or(home);
        let tmp_real = fs::canonicalize("/tmp").unwrap_or_else(|_| PathBuf::from("/tmp"));
        if !real.starts_with(&home_real) && !real.starts_with(&tmp_real) {
            return Some("only files under your home or /tmp".to_string());
        }
        let conf_real = fs::canonicalize(self.bridge.config_dir())
            .unwrap_or_else(|_| self.bridge.config_dir());
        if real.starts_with(&conf_real) {
            return Some("that folder holds keys or passwords".to_string());
        }
        let components: Vec<String> = real
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        if components.iter().any(|c| DENY_DIRS.contains(&c.as_str()))
            || components
                .windows(2)
                .any(|w| w[0] == ".config" && DENY_CONFIG.contains(&w[1].as_str()))
        {
            return Some("that folder holds keys or passwords".to_string());
        }
        let base = real.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if Self::deny_name_re().is_match(base) {
            return Some("that file looks like a key or a password".to_string());
        }
        let ext = real
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| format!(".{}", e.to_ascii_lowercase()))
            .unwrap_or_default();
        let allowed_img = IMAGE_EXTS.iter().any(|(k, _)| *k == ext);
        let allowed_txt = TEXT_EXTS.contains(&ext.as_str());
        if !allowed_img && !allowed_txt {
            return Some(format!(
                "{} files are not opened from the phone",
                if ext.is_empty() { "that" } else { &ext }
            ));
        }
        None
    }

    fn serve_file(&self, q: &std::collections::HashMap<String, String>, writer: &mut StreamWriter) {
        let raw = q.get("path").map(String::as_str).unwrap_or("");
        let render = q.get("render").is_some_and(|v| v == "1");
        if !self.bridge.files_enabled() {
            Self::send_file_err(
                writer,
                403,
                "opening files from the phone is off (Settings > Remote)",
            );
            return;
        }
        if !raw.starts_with('/') && !raw.starts_with("~/") {
            Self::send_file_err(writer, 400, "give a full path");
            return;
        }
        let expanded = expand_tilde(raw);
        let Ok(real) = fs::canonicalize(&expanded) else {
            Self::send_file_err(writer, 404, "cannot read it");
            return;
        };
        if let Some(why) = self.file_problem(&real) {
            Self::send_file_err(writer, 403, &why);
            return;
        }
        let Ok(file) = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&real)
        else {
            Self::send_file_err(writer, 404, "cannot read it");
            return;
        };
        let Ok(md) = file.metadata() else {
            Self::send_file_err(writer, 404, "cannot read it");
            return;
        };
        if !md.is_file() || md.file_type().is_fifo() {
            Self::send_file_err(writer, 403, "only plain files");
            return;
        }
        if md.len() > REMOTE_FILE_MAX as u64 {
            Self::send_file_err(
                writer,
                413,
                &format!("bigger than {} MB", REMOTE_FILE_MAX / (1024 * 1024)),
            );
            return;
        }
        let mut data = Vec::new();
        if file
            .take((REMOTE_FILE_MAX + 1) as u64)
            .read_to_end(&mut data)
            .is_err()
        {
            Self::send_file_err(writer, 404, "cannot read it");
            return;
        }
        let ext = real
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| format!(".{}", e.to_ascii_lowercase()))
            .unwrap_or_default();
        if let Some((_, mime)) = IMAGE_EXTS.iter().find(|(k, _)| *k == ext) {
            if render || ext != ".svg" {
                Self::send_file_ok(writer, mime, &data);
                return;
            }
        }
        let text = String::from_utf8_lossy(&data);
        if render && matches!(ext.as_str(), ".md" | ".markdown") {
            let page = format!(
                "<!doctype html><meta charset=utf-8><meta name=viewport content='width=device-width,initial-scale=1'><style>{DOC_CSS}</style>{}",
                markdown_body(&text)
            );
            Self::send_file_ok(writer, "text/html; charset=utf-8", page.as_bytes());
            return;
        }
        if render && matches!(ext.as_str(), ".html" | ".htm") {
            Self::send_file_ok(writer, "text/html; charset=utf-8", &data);
            return;
        }
        if render {
            let body = format!("<pre>{}</pre>", html_escape(&text));
            let page = format!(
                "<!doctype html><meta charset=utf-8><meta name=viewport content='width=device-width,initial-scale=1'><style>{DOC_CSS}</style>{body}"
            );
            Self::send_file_ok(writer, "text/html; charset=utf-8", page.as_bytes());
        } else {
            Self::send_file_ok(writer, "text/plain; charset=utf-8", &data);
        }
    }

    fn send_file_ok(writer: &mut StreamWriter, ctype: &str, data: &[u8]) {
        writer.send_with_meta(ResponseMeta {
            status: 200,
            ctype: ctype.to_string(),
            extra_headers: crate::http::file_headers(),
            body: data.to_vec(),
        });
    }

    fn send_file_err(writer: &mut StreamWriter, code: u16, msg: &str) {
        let html = format!(
            "<!doctype html><meta charset=utf-8><meta name=viewport content='width=device-width,initial-scale=1'><style>{DOC_CSS}</style><p style='color:#f7768e'>{}</p>",
            html_escape(&writer.say(msg))
        );
        writer.send_with_meta(ResponseMeta {
            status: code,
            ctype: "text/html; charset=utf-8".to_string(),
            extra_headers: vec![(
                "Content-Security-Policy".into(),
                "sandbox; default-src 'none'; style-src 'unsafe-inline'".into(),
            )],
            body: html.into_bytes(),
        });
    }

    fn serve_dirs(&self, q: &std::collections::HashMap<String, String>, writer: &mut StreamWriter) {
        if !self.bridge.send_enabled() {
            writer.send_json(
                403,
                &json!({ "error": "managing tabs from the phone is off (Settings > Remote)" }),
            );
            return;
        }
        let raw = q
            .get("path")
            .map(String::as_str)
            .unwrap_or("~")
            .trim();
        let raw = if raw.is_empty() { "~" } else { raw };
        let show_hidden = q.get("hidden").is_some_and(|v| v == "1");
        let real = fs::canonicalize(expand_tilde(raw)).unwrap_or_else(|_| expand_tilde(raw));
        if !real.is_dir() {
            writer.send_json(400, &json!({ "error": format!("no such folder: {raw}") }));
            return;
        }
        let Ok(rd) = fs::read_dir(&real) else {
            writer.send_json(403, &json!({ "error": "cannot read it" }));
            return;
        };
        let mut names: Vec<String> = rd
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        names.sort_by_key(|s| s.to_ascii_lowercase());
        let mut dirs = Vec::new();
        let mut more = false;
        let mut seen = HashSet::new();
        for name in names {
            if !seen.insert(name.clone()) || name == "." || name == ".." {
                continue;
            }
            if name.starts_with('.') && !show_hidden {
                continue;
            }
            let full = real.join(&name);
            if !full.is_dir() {
                continue;
            }
            if dirs.len() >= 400 {
                more = true;
                break;
            }
            dirs.push(json!({ "name": name, "path": full }));
        }
        let home = expand_tilde("~");
        let home_real = fs::canonicalize(&home).unwrap_or(home);
        let show = if real == home_real {
            "~".to_string()
        } else if let Ok(rel) = real.strip_prefix(&home_real) {
            format!("~/{}", rel.display())
        } else {
            real.to_string_lossy().into_owned()
        };
        let parent = real
            .parent()
            .filter(|p| *p != real.as_path())
            .map(|p| json!(p));
        writer.send_json(
            200,
            &json!({
                "path": real,
                "show": show,
                "parent": parent,
                "dirs": dirs,
                "more": more,
            }),
        );
    }

    fn mkdir(&self, body: &Value) -> (u16, Value) {
        if !self.bridge.send_enabled() {
            return (
                403,
                json!({ "error": "managing tabs from the phone is off (Settings > Remote)" }),
            );
        }
        let parent_raw = body.get("parent").and_then(|v| v.as_str()).unwrap_or("~");
        let parent = fs::canonicalize(expand_tilde(parent_raw))
            .unwrap_or_else(|_| expand_tilde(parent_raw));
        let name = body.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
        if name.is_empty()
            || name.len() > 200
            || name == "."
            || name == ".."
            || name.contains('/')
            || name.contains('\0')
        {
            return (
                400,
                json!({ "error": "a folder name of one plain word or phrase, no /" }),
            );
        }
        if !parent.is_dir() {
            return (
                400,
                json!({ "error": format!("no such folder: {}", parent.display()) }),
            );
        }
        let target = parent.join(name);
        match fs::create_dir(&target) {
            Ok(()) => (200, json!({ "path": target })),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                (409, json!({ "error": format!("{name} is already there") }))
            }
            Err(e) => (403, json!({ "error": e.to_string() })),
        }
    }
}

/// The (cols, rows) a phone asked for on the screen route, or None when it
/// did not ask, or asked for a size out of range (Python
/// `_remote_wanted_room`): both, 24..=120 columns and 12..=80 rows.
pub fn wanted_room(cols: Option<&str>, rows: Option<&str>) -> Option<(u16, u16)> {
    let cols: u16 = cols?.trim().parse().ok()?;
    let rows: u16 = rows?.trim().parse().ok()?;
    ((24..=120).contains(&cols) && (12..=80).contains(&rows)).then_some((cols, rows))
}

pub(crate) fn expand_tilde(raw: &str) -> PathBuf {
    let home = std::env::var_os("HOME").unwrap_or_default();
    if raw == "~" {
        PathBuf::from(home)
    } else if let Some(rest) = raw.strip_prefix("~/") {
        PathBuf::from(home).join(rest)
    } else {
        PathBuf::from(raw)
    }
}

/// A Markdown file as the body of /api/file?render=1 (Python renders with
/// python-markdown and fenced_code, tables, nl2br, sane_lists). YAML front
/// matter shows as the block it is. Raw HTML in the file is shown as text,
/// never passed on: the page's sandbox CSP stays the second guard, not the only one.
pub fn markdown_body(text: &str) -> String {
    use pulldown_cmark::{html, Event, Options, Parser};
    let mut front = String::new();
    let mut rest = text;
    // Python: re.match(r"---\n(.*?)\n---\n", text, re.S)
    if let Some(after) = text.strip_prefix("---\n") {
        if let Some(end) = after.find("\n---\n") {
            front = format!("<pre>{}</pre>", html_escape(&after[..end]));
            rest = &after[end + "\n---\n".len()..];
        }
    }
    let events = Parser::new_ext(rest, Options::ENABLE_TABLES).map(|ev| match ev {
        Event::Html(raw) | Event::InlineHtml(raw) => Event::Text(raw),
        Event::SoftBreak => Event::HardBreak, // nl2br: a line break in the file is one on the page
        other => other,
    });
    let mut out = front;
    html::push_html(&mut out, events);
    out
}

pub(crate) fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(c),
        }
    }
    out
}

fn today_ymd() -> String {
    let mut t: libc::time_t = 0;
    unsafe {
        libc::time(&mut t);
    }
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        libc::localtime_r(&t, &mut tm);
    }
    format!(
        "{:04}-{:02}-{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday
    )
}

#[cfg(test)]
mod tests {
    use super::{markdown_body, wanted_room};

    #[test]
    fn the_phone_room_is_both_sizes_in_range_or_none() {
        assert_eq!(wanted_room(Some("42"), Some("40")), Some((42, 40)));
        assert_eq!(wanted_room(Some("24"), Some("12")), Some((24, 12)));
        assert_eq!(wanted_room(Some("120"), Some("80")), Some((120, 80)));
        assert_eq!(wanted_room(Some("23"), Some("40")), None);
        assert_eq!(wanted_room(Some("42"), Some("81")), None);
        assert_eq!(wanted_room(Some("42"), None), None);
        assert_eq!(wanted_room(None, Some("40")), None);
        assert_eq!(wanted_room(Some("x"), Some("40")), None);
    }

    #[test]
    fn markdown_renders_tables_fences_and_line_breaks() {
        let html = markdown_body("# Title\n\none\ntwo\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n```rust\nlet x = 1 < 2;\n```\n");
        assert!(html.contains("<h1>Title</h1>"), "{html}");
        assert!(html.contains("one<br />\ntwo"), "{html}");
        assert!(html.contains("<table>") && html.contains("<td>1</td>"), "{html}");
        assert!(html.contains("<pre><code class=\"language-rust\">let x = 1 &lt; 2;"), "{html}");
    }

    #[test]
    fn raw_html_is_shown_as_text_never_run() {
        let html = markdown_body("<script>alert(1)</script>\n\nhi <img src=x onerror=alert(2)> there\n\n<div onclick=\"x()\">box</div>\n");
        assert!(!html.contains("<script"), "{html}");
        assert!(!html.contains("<img"), "{html}");
        assert!(!html.contains("<div"), "{html}");
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"), "{html}");
        assert!(html.contains("&lt;img src=x onerror=alert(2)&gt;"), "{html}");
    }

    #[test]
    fn front_matter_is_a_block_of_its_own() {
        let html = markdown_body("---\ntitle: <b>x</b>\n---\n# Body\n");
        assert!(html.starts_with("<pre>title: &lt;b&gt;x&lt;/b&gt;</pre>"), "{html}");
        assert!(html.contains("<h1>Body</h1>"), "{html}");
        // only at the very top
        let mid = markdown_body("text\n\n---\na: 1\n---\n");
        assert!(!mid.starts_with("<pre>"), "{mid}");
    }
}
