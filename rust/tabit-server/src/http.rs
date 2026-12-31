//! Dual-listener HTTP/1.1 + SSE + gzip server over Unix domain socket
//! (Tailscale Serve) and local loopback TCP (`127.0.0.1:47810` + cookie auth).

use crate::routes::{AppRouter, REMOTE_UPLOAD_MAX};
use flate2::write::GzEncoder;
use flate2::Compression;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub const REMOTE_MAX_STREAMS: usize = 8;
/// Keys that open the local door once, within two minutes. The browser gets its
/// address on a command line, which everybody on this computer can read: not
/// a place for the key that stays.
static TICKETS: Mutex<Vec<(String, Instant)>> = Mutex::new(Vec::new());
const TICKET_LIFE: Duration = Duration::from_secs(120);

pub fn ticket() -> Option<String> {
    let mut b = [0u8; 24];
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).ok()?;
    let t: String = b.iter().map(|x| format!("{x:02x}")).collect();
    TICKETS.lock().unwrap_or_else(PoisonError::into_inner).push((t.clone(), Instant::now()));
    Some(t)
}

fn use_ticket(got: &str) -> bool {
    let mut all = TICKETS.lock().unwrap_or_else(PoisonError::into_inner);
    all.retain(|(_, t)| t.elapsed() < TICKET_LIFE);
    let at = all.iter().position(|(t, _)| constant_time_eq(t.as_bytes(), got.as_bytes()));
    at.map(|i| all.remove(i)).is_some()
}

const LOCAL_COOKIE: &str = "tabit_key";  // the name Python uses: the browser keeps its login
const MAX_JSON_BODY: usize = 65536;
const MAX_PLANNER_BODY: usize = 4 * 1024 * 1024;

pub const REMOTE_ICONS: &[&str] = &[
    "/icon.svg",
    "/favicon.png",
    "/apple-touch-icon.png",
    "/icon-192.png",
    "/icon-512.png",
    "/icon-maskable.png",
];

#[derive(Debug, Clone)]
pub struct HttpRequest {
    pub method: String,
    pub target: String,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

impl HttpRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }

    /// Came in on the 127.0.0.1 door, not through Tailscale.
    pub fn is_local(&self) -> bool {
        self.header(LOCAL_MARK) == Some("1")
    }
}

/// With every file shown to a page: what is in it (HTML, SVG) may not run, or
/// act as a page of tabit's own.
pub fn file_headers() -> Vec<(String, String)> {
    [
        ("Cache-Control", "no-store"),
        ("X-Content-Type-Options", "nosniff"),
        ("X-Frame-Options", "SAMEORIGIN"),
        ("Content-Security-Policy", "sandbox; default-src 'none'; img-src data:; style-src 'unsafe-inline'; frame-ancestors 'self'"),
    ]
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .to_vec()
}

pub struct ResponseMeta {
    pub status: u16,
    pub ctype: String,
    pub extra_headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

pub struct StreamRegistry {
    active: Mutex<VecDeque<Arc<AtomicBool>>>,
}

impl StreamRegistry {
    pub fn new() -> Self {
        Self {
            active: Mutex::new(VecDeque::new()),
        }
    }

    pub fn register(&self) -> Arc<AtomicBool> {
        let flag = Arc::new(AtomicBool::new(false));
        let mut q = self.active.lock().unwrap();
        q.push_back(Arc::clone(&flag));
        while q.len() > REMOTE_MAX_STREAMS {
            if let Some(old) = q.pop_front() {
                old.store(true, Ordering::Relaxed);
            }
        }
        flag
    }

    pub fn unregister(&self, flag: &Arc<AtomicBool>) {
        let mut q = self.active.lock().unwrap();
        q.retain(|f| !Arc::ptr_eq(f, flag));
    }
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn split_target(target: &str) -> (String, &str) {
    match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q),
        None => (target.to_string(), ""),
    }
}

pub fn pct_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((h << 4) | l);
                i += 3;
                continue;
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn pct_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn parse_query(query: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        out.insert(pct_decode(k), pct_decode(v));
    }
    out
}

fn parse_cookie(raw: &str, name: &str) -> Option<String> {
    for part in raw.split(';') {
        let trimmed = part.trim();
        if let Some((k, v)) = trimmed.split_once('=') {
            if k.trim() == name {
                return Some(v.trim().trim_matches('"').to_string());
            }
        }
    }
    None
}

/// A short hex name of some bytes: equal bytes have the same one.
pub fn body_hash(bytes: &[u8]) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    format!("{:016x}", h.finish())
}

pub fn gzip_bytes(raw: &[u8], level: Compression) -> Option<Vec<u8>> {
    let mut gz = GzEncoder::new(Vec::new(), level);
    gz.write_all(raw).ok()?;
    gz.finish().ok()
}

fn wants_gzip(headers: &HashMap<String, String>) -> bool {
    headers
        .get("accept-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("gzip"))
}

fn reason_phrase(code: u16) -> &'static str {
    match code {
        200 => "OK",
        204 => "No Content",
        303 => "See Other",
        304 => "Not Modified",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Payload Too Large",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "OK",
    }
}

pub struct StreamWriter {
    stream: Box<dyn Write + Send>,
    gzip: bool,
    /// `X-Have` of a GET: the hash of the JSON the page already holds. The
    /// same answer again is a 204 with no body, so a poll that finds nothing
    /// new costs a few bytes and no parsing.
    have: Option<String>,
    /// `Accept-Language`, for a page that tabit writes whole.
    langs: String,
}

impl StreamWriter {
    /// A text for the eye, in the browser's language.
    pub fn say(&self, s: &str) -> String {
        tabit_core::lang::for_reader(&self.langs, s)
    }

    pub fn send_bytes(&mut self, status: u16, ctype: &str, body: &[u8]) {
        self.send_with_meta(ResponseMeta {
            status,
            ctype: ctype.to_string(),
            extra_headers: Vec::new(),
            body: body.to_vec(),
        });
    }

    pub fn send_json(&mut self, status: u16, val: &Value) {
        let bytes = serde_json::to_vec(val).unwrap_or_else(|_| b"{}".to_vec());
        let Some(have) = self.have.take().filter(|_| status == 200) else {
            self.send_bytes(status, "application/json", &bytes);
            return;
        };
        let hash = body_hash(&bytes);
        let same = have == hash;
        self.send_with_meta(ResponseMeta {
            status: if same { 204 } else { 200 },
            ctype: "application/json".to_string(),
            extra_headers: vec![("X-Hash".into(), hash)],
            body: if same { Vec::new() } else { bytes },
        });
    }

    /// Whether the browser takes gzip.
    pub fn takes_gzip(&self) -> bool {
        self.gzip
    }

    pub fn send_with_meta(&mut self, meta: ResponseMeta) {
        let packed = if self.gzip && meta.body.len() >= 128 { gzip_bytes(&meta.body, Compression::fast()) } else { None };
        match packed {
            Some(gz) => self.send_payload(&meta, &gz, true),
            None => self.send_payload(&meta, &meta.body, false),
        }
    }

    /// The head of `meta` with `payload` as the body; `gz`: it is gzipped.
    pub fn send_payload(&mut self, meta: &ResponseMeta, payload: &[u8], gz: bool) {
        let has_csp = meta
            .extra_headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("Content-Security-Policy"));
        let has_xfo = meta
            .extra_headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("X-Frame-Options"));
        let mut head = format!("HTTP/1.1 {} {}\r\nConnection: close\r\n", meta.status, reason_phrase(meta.status));
        // a 304 has no body, and must not say that the page is 0 bytes long
        if meta.status != 304 {
            head.push_str(&format!("Content-Type: {}\r\nContent-Length: {}\r\n", meta.ctype, payload.len()));
        }
        if !has_xfo && !has_csp {
            head.push_str("X-Frame-Options: DENY\r\n");
        }
        if !has_csp {
            head.push_str("Content-Security-Policy: frame-ancestors 'none'\r\n");
        }
        if gz {
            head.push_str("Content-Encoding: gzip\r\n");
        }
        let has_cache = meta
            .extra_headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("Cache-Control"));
        if !has_cache {
            head.push_str("Cache-Control: no-store\r\n");
        }
        for (k, v) in &meta.extra_headers {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        head.push_str("\r\n");
        let _ = self.stream.write_all(head.as_bytes());
        let _ = self.stream.write_all(payload);
        let _ = self.stream.flush();
    }

    pub fn send_redirect_cookie(&mut self, location: &str, cookie_val: &str) {
        let resp = format!(
            "HTTP/1.1 303 See Other\r\n\
             Location: {location}\r\n\
             Set-Cookie: {LOCAL_COOKIE}={cookie_val}; Path=/; Max-Age=31536000; HttpOnly; SameSite=Strict\r\n\
             Content-Length: 0\r\n\
             Cache-Control: no-store\r\n\
             Connection: close\r\n\r\n"
        );
        let _ = self.stream.write_all(resp.as_bytes());
        let _ = self.stream.flush();
    }

    pub fn start_sse(&mut self) -> bool {
        let mut head = String::from(
            "HTTP/1.1 200 OK\r\n\
             Content-Type: text/event-stream\r\n\
             Cache-Control: no-store\r\n\
             Connection: close\r\n",
        );
        if self.gzip {
            head.push_str("Content-Encoding: gzip\r\n");
        }
        head.push_str("\r\n");
        if self.stream.write_all(head.as_bytes()).is_err() {
            return false;
        }
        if self.stream.flush().is_err() {
            return false;
        }
        if self.gzip {
            // Python `_GzipStream`: each chunk is flushed whole (a sync
            // flush), so an event reaches the page at once; a phone behind
            // a Tailscale relay gets about a third of the bytes. The gzip
            // end is written when the writer is dropped.
            let raw = std::mem::replace(&mut self.stream, Box::new(std::io::sink()));
            self.stream = Box::new(GzEncoder::new(raw, Compression::new(6)));
        }
        true
    }

    pub fn write_sse_chunk(&mut self, bytes: &[u8]) -> bool {
        // Twice when packed: with packed bytes still to hand out, the first
        // flush of `GzEncoder` only hands those out and keeps the last
        // letters back. The page then waits for the next event to push them.
        // The second one finds none and does the work (5 bytes when idle).
        self.stream.write_all(bytes).is_ok()
            && self.stream.flush().is_ok()
            && (!self.gzip || self.stream.flush().is_ok())
    }
}

fn read_chunked<R: BufRead>(reader: &mut R, limit: usize) -> Result<Vec<u8>, ()> {
    let mut out = Vec::new();
    loop {
        let line = read_limited_line(reader)?;
        if line.is_empty() {
            break;
        }
        let hex = line.trim().split(';').next().unwrap_or("").trim();
        if hex.is_empty() {
            continue;
        }
        let len = usize::from_str_radix(hex, 16).map_err(|_| ())?;
        if len == 0 {
            break;
        }
        if len > limit.saturating_sub(out.len()) {
            return Err(());
        }
        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf).map_err(|_| ())?;
        out.extend_from_slice(&buf);
        let trailer = read_limited_line(reader)?;
        if !trailer.trim_end_matches(['\r', '\n']).is_empty() {
            return Err(());
        }
    }
    Ok(out)
}

const MAX_LINE: u64 = 65_536; // one request or header line, as Python's http.server
const MAX_HEADERS: usize = 100;

/// One line, at most MAX_LINE bytes: a longer one is an error, not a buffer
/// that grows without end.
fn read_limited_line<R: BufRead>(reader: &mut R) -> Result<String, ()> {
    let mut line = String::new();
    let n = reader.by_ref().take(MAX_LINE).read_line(&mut line).map_err(|_| ())?;
    if n as u64 == MAX_LINE && !line.ends_with('\n') {
        return Err(());
    }
    Ok(line)
}

/// The request line and headers. The body is read only after the sender
/// passed the auth checks (read_body), so a stranger cannot make tabit hold
/// a big upload in memory.
fn read_head<R: BufRead>(reader: &mut R) -> Result<HttpRequest, ()> {
    let first = read_limited_line(reader)?;
    if first.is_empty() {
        return Err(());
    }
    let mut parts = first.split_whitespace();
    let method = parts.next().ok_or(())?.to_ascii_uppercase();
    let target = parts.next().ok_or(())?.to_string();

    let mut headers = HashMap::new();
    let mut count = 0;
    loop {
        let line = read_limited_line(reader)?;
        if line.is_empty() || line == "\r\n" || line == "\n" {
            break;
        }
        count += 1;
        if count > MAX_HEADERS {
            return Err(());
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    Ok(HttpRequest { method, target, headers, body: Vec::new() })
}

/// Err(413) when the body is bigger than this route takes.
fn read_body<R: BufRead>(reader: &mut R, req: &mut HttpRequest) -> Result<(), u16> {
    let max_body = match split_target(&req.target).0.as_str() {
        "/api/upload" => REMOTE_UPLOAD_MAX,
        // the page sends a card's whole text along, to see that nobody changed
        // it meanwhile; one with many comments is far over the usual size
        p if p.starts_with("/api/planner/") => MAX_PLANNER_BODY,
        // a whole note; as JSON its line ends and quotes take twice the room
        "/api/kb/save" | "/api/kb/new" => 2 * crate::kb::MAX_NOTE_BYTES as usize + MAX_JSON_BODY,
        _ => MAX_JSON_BODY,
    };
    req.body = if req
        .headers
        .get("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
    {
        read_chunked(reader, max_body).map_err(|_| 413u16)?
    } else if let Some(len) = req.headers.get("content-length").and_then(|v| v.parse::<usize>().ok()) {
        if len > max_body {
            return Err(413);
        }
        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf).map_err(|_| 400u16)?;
        buf
    } else {
        Vec::new()
    };
    Ok(())
}

fn check_csrf(req: &HttpRequest, local_port: Option<u16>) -> bool {
    if req.method != "POST" {
        return true;
    }
    if req.header("X-Tabit") != Some("1") {
        return false;
    }
    let (path, _) = split_target(&req.target);
    let need = if path == "/api/upload" {
        "application/octet-stream"
    } else {
        "application/json"
    };
    let ctype = req.header("Content-Type").unwrap_or("");
    if !ctype.to_ascii_lowercase().contains(need) {
        return false;
    }
    if let Some(origin) = req.header("Origin") {
        let ours = expected_origin(req, local_port);
        if ours.is_none() || Some(origin) != ours.as_deref() {
            return false;
        }
    }
    true
}

fn expected_origin(req: &HttpRequest, local_port: Option<u16>) -> Option<String> {
    if let Some(port) = local_port {
        let host = req.header("Host")?;
        if host == format!("127.0.0.1:{port}") || host == format!("localhost:{port}") {
            return Some(format!("http://{host}"));
        }
        return None;
    }
    let host = req
        .header("X-Forwarded-Host")
        .or_else(|| req.header("Host"))
        .map(|s| s.split(',').next().unwrap_or("").trim())
        .filter(|s| !s.is_empty())?;
    let proto = req
        .header("X-Forwarded-Proto")
        .map(|s| s.split(',').next().unwrap_or("https").trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("https");
    Some(format!("{proto}://{host}"))
}

/// The header the server sets on a request that came in on the 127.0.0.1
/// door (a client's own is dropped): see `HttpRequest::is_local`.
pub const LOCAL_MARK: &str = "x-tabit-local";

enum AuthMode {
    Unix { owner: String },
    /// `serve`: the secret first folder of what Tailscale Serve sends here,
    /// and the login it may let in (see `TabitServer::open_serve_door`).
    Local { key: String, port: u16, serve: Option<(String, String)> },
}

/// Take the secret folder off the request's address; false: it is not there.
fn through_serve_door(req: &mut HttpRequest, folder: &str) -> bool {
    let Some((head, rest)) = req.target.split_at_checked(folder.len()) else { return false };
    if folder.is_empty() || !rest.starts_with('/') || !constant_time_eq(head.as_bytes(), folder.as_bytes()) {
        return false;
    }
    req.target = rest.to_string();
    true
}

/// Who opened tabit through Tailscale (the addresses Serve passes on, the
/// latest last): the "Connect your phone" window sees by it that the phone
/// got in, also with the page open on a laptop beside it.
static OPENERS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
const OPENERS_KEPT: usize = 16;

pub fn openers() -> Vec<String> {
    OPENERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

fn note_opener(req: &HttpRequest) {
    let Some(ip) = req.header("X-Forwarded-For").and_then(|v| v.rsplit(',').next()).map(str::trim) else { return };
    let mut all = OPENERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if all.iter().any(|a| a == ip) || ip.len() > 64 {
        return;
    }
    if all.len() >= OPENERS_KEPT {
        all.remove(0);
    }
    all.push(ip.to_string());
}

/// The Tailscale door is shut for this visitor: say what to do, in words a
/// phone can show. Anyone on the tailnet may read it, so it names nobody.
fn send_shut(writer: &mut StreamWriter, req: &HttpRequest, ready: bool) {
    let (head, text) = if ready {
        ("This tabit belongs to another Tailscale account",
         "Open the Tailscale app on this device and log in with the account the computer uses. On the computer, tabit shows it in Settings > Remote.")
    } else {
        ("tabit is not ready for the phone yet", "On the computer, open tabit's Settings > Remote and press Connect a phone.")
    };
    if req.header("Accept").is_some_and(|a| a.contains("text/html")) {
        let (head, text) = (writer.say(head), writer.say(text));
        let page = format!(
            "<!doctype html><meta charset=utf-8><meta name=viewport content=\"width=device-width\"><title>tabit</title>\
             <body style=\"font:17px/1.5 system-ui;margin:15vh auto;max-width:26em;padding:0 1.2em;color-scheme:light dark\"><h1 style=\"font-size:1.25em\">{head}</h1><p>{}</p>",
            text.replace('>', "&gt;")
        );
        writer.send_bytes(403, "text/html; charset=utf-8", page.as_bytes());
    } else {
        writer.send_bytes(403, "text/plain", format!("{head}. {text}").as_bytes());
    }
}

fn handle_connection(
    mut stream_in: impl Read + Send,
    stream_out: Box<dyn Write + Send>,
    auth: &AuthMode,
    router: &AppRouter,
    stop: &AtomicBool,
) {
    let mut reader = BufReader::new(&mut stream_in);
    let Ok(mut req) = read_head(&mut reader) else {
        return;
    };
    // set below only for the 127.0.0.1 door: what only this computer may ask
    req.headers.remove(LOCAL_MARK);
    // who may come in through Tailscale; None: the 127.0.0.1 door
    let owner = match auth {
        AuthMode::Unix { owner } => Some(owner),
        AuthMode::Local { serve: Some((folder, owner)), .. } if through_serve_door(&mut req, folder) => Some(owner),
        AuthMode::Local { .. } => None,
    };
    let gzip = wants_gzip(&req.headers);
    let (path, _) = split_target(&req.target);
    // gzip when the client takes it: whole for a reply, flushed chunk by
    // chunk for a stream (`start_sse`)
    let have = req.header("X-Have").filter(|_| req.method == "GET").map(str::to_string);
    let mut writer = StreamWriter { stream: stream_out, gzip, have, langs: req.header("Accept-Language").unwrap_or_default().to_string() };

    let local_port = match (owner, auth) {
        (Some(owner), _) | (None, AuthMode::Unix { owner }) => {
            if owner.is_empty() || req.header("Tailscale-User-Login") != Some(owner.as_str()) {
                send_shut(&mut writer, &req, !owner.is_empty());
                return;
            }
            note_opener(&req);
            None
        }
        (None, AuthMode::Local { key, port, .. }) => {
            // no key, no door: an empty key would match a request with none
            if key.is_empty() {
                writer.send_bytes(403, "text/plain", b"not your tabit");
                return;
            }
            let expected_1 = format!("127.0.0.1:{port}");
            let expected_2 = format!("localhost:{port}");
            let host = req.header("Host").unwrap_or("");
            if host != expected_1 && host != expected_2 {
                writer.send_bytes(403, "text/plain", b"not your tabit");
                return;
            }
            let exempt = req.method == "GET"
                && (REMOTE_ICONS.contains(&path.as_str()) || path.ends_with(".webmanifest"));
            if !exempt {
                let cookie_ok = req
                    .header("Cookie")
                    .and_then(|c| parse_cookie(c, LOCAL_COOKIE))
                    .is_some_and(|v| constant_time_eq(v.as_bytes(), key.as_bytes()));
                if !cookie_ok {
                    let (_, query) = split_target(&req.target);
                    let mut q = parse_query(query);
                    let got_key = q.remove("key").unwrap_or_default();
                    if req.method == "GET"
                        && (constant_time_eq(got_key.as_bytes(), key.as_bytes()) || use_ticket(&got_key))
                    {
                        let safe_path = if path.starts_with('/')
                            && !path.starts_with("//")
                            && !path.contains(['\r', '\n'])
                        {
                            path.as_str()
                        } else {
                            "/"
                        };
                        let mut rest: Vec<String> = q
                            .into_iter()
                            .map(|(k, v)| format!("{}={}", pct_encode(&k), pct_encode(&v)))
                            .collect();
                        rest.sort();
                        let loc = if rest.is_empty() {
                            safe_path.to_string()
                        } else {
                            format!("{safe_path}?{}", rest.join("&"))
                        };
                        writer.send_redirect_cookie(&loc, key);
                        return;
                    }
                    writer.send_bytes(
                        403,
                        "text/plain",
                        b"open the link in tabit's Settings, Remote",
                    );
                    return;
                }
            }
            if !exempt {
                // the key was checked: this computer
                req.headers.insert(LOCAL_MARK.to_string(), "1".to_string());
            }
            Some(*port)
        }
    };

    if !check_csrf(&req, local_port) {
        writer.send_json(403, &json!({ "error": "not from the tabit page" }));
        return;
    }
    if let Err(code) = read_body(&mut reader, &mut req) {
        let msg = if code == 413 { "that is too big" } else { "the request was cut off" };
        writer.send_json(code, &json!({ "error": msg }));
        return;
    }
    drop(reader);

    router.handle(&req, writer, stop);
}

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub unix_sock: Option<PathBuf>,
    pub owner: String,
    pub local_bind: Option<String>,
    pub local_key: String,
}

pub struct TabitServer {
    pub local_port: Option<u16>,
    pub unix_sock: Option<PathBuf>,
    /// The one Tailscale login the unix socket lets in ("" = nobody).
    owner: Arc<RwLock<String>>,
    /// The folder of `open_serve_door`; "" = shut.
    serve_folder: Arc<RwLock<String>>,
    stop: Arc<AtomicBool>,
    /// Closing it wakes the listener threads, which wait with no timeout.
    wake: Mutex<Option<UnixStream>>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

/// Wait for a connection. False once the server stops (`wake` closed).
fn wait_conn(listener: RawFd, wake: &UnixStream) -> bool {
    let mut fds = [
        libc::pollfd { fd: listener, events: libc::POLLIN, revents: 0 },
        libc::pollfd { fd: wake.as_raw_fd(), events: libc::POLLIN, revents: 0 },
    ];
    loop {
        let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
        if n < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return false;
        }
        return fds[1].revents == 0;
    }
}

/// accept() failed: no connection after all, or too many open files. Go on;
/// a listener that ends here would leave Remote dead until a restart.
fn accept_failed(e: &std::io::Error) {
    if e.kind() != std::io::ErrorKind::WouldBlock {
        thread::sleep(Duration::from_millis(50));
    }
}

impl TabitServer {
    pub fn start(router: Arc<AppRouter>, cfg: ServerConfig) -> std::io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let mut threads = Vec::new();
        let mut local_port = None;
        let owner = Arc::new(RwLock::new(cfg.owner.clone()));
        let serve_folder = Arc::new(RwLock::new(String::new()));
        let (wake, woken) = UnixStream::pair()?;

        if let Some(ref sock) = cfg.unix_sock {
            if let Some(parent) = sock.parent() {
                fs::create_dir_all(parent)?;
            }
            let _ = fs::remove_file(sock);
            let listener = UnixListener::bind(sock)?;
            let _ = fs::set_permissions(sock, fs::Permissions::from_mode(0o600));
            listener.set_nonblocking(true)?;

            let r = Arc::clone(&router);
            let s = Arc::clone(&stop);
            let owner = Arc::clone(&owner);
            let woken = woken.try_clone()?;
            threads.push(thread::spawn(move || {
                while wait_conn(listener.as_raw_fd(), &woken) && !s.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            // a Mac hands on the listener's "do not wait"
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
                            let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
                            let Ok(out) = stream.try_clone() else {
                                continue;
                            };
                            let r2 = Arc::clone(&r);
                            let s2 = Arc::clone(&s);
                            // read per connection: Remote may set it later
                            let o2 = owner.read().unwrap_or_else(|e| e.into_inner()).clone();
                            thread::spawn(move || {
                                let auth = AuthMode::Unix { owner: o2 };
                                handle_connection(stream, Box::new(out), &auth, &r2, &s2);
                            });
                        }
                        Err(e) => accept_failed(&e),
                    }
                }
            }));
        }

        // Python `_local_start`: the port taken means any free one, and no
        // local door at all leaves the Tailscale one running
        let local = cfg.local_bind.as_deref().and_then(|addr| match bind_local(addr) {
            Ok(l) => Some(l),
            Err(e) => {
                eprintln!("tabit: local Remote did not start: {e}");
                None
            }
        });
        if let Some((listener, port)) = local {
            local_port = Some(port);

            let r = Arc::clone(&router);
            let s = Arc::clone(&stop);
            let key = cfg.local_key.clone();
            let (folder, owner) = (Arc::clone(&serve_folder), Arc::clone(&owner));
            threads.push(thread::spawn(move || {
                while wait_conn(listener.as_raw_fd(), &woken) && !s.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            // a Mac hands on the listener's "do not wait"
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
                            let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
                            let Ok(out) = stream.try_clone() else {
                                continue;
                            };
                            let r2 = Arc::clone(&r);
                            let s2 = Arc::clone(&s);
                            let k2 = key.clone();
                            let f2 = folder.read().unwrap_or_else(|e| e.into_inner()).clone();
                            let serve = (!f2.is_empty()).then(|| (f2, owner.read().unwrap_or_else(|e| e.into_inner()).clone()));
                            thread::spawn(move || {
                                let auth = AuthMode::Local { key: k2, port, serve };
                                handle_connection(stream, Box::new(out), &auth, &r2, &s2);
                                let _ = stream_shutdown_noop();
                            });
                        }
                        Err(e) => accept_failed(&e),
                    }
                }
            }));
        }

        Ok(Self {
            local_port,
            unix_sock: cfg.unix_sock,
            owner,
            serve_folder,
            stop,
            wake: Mutex::new(Some(wake)),
            threads: Mutex::new(threads),
        })
    }

    /// Let in another Tailscale login from the next request on ("" = nobody):
    /// Remote knows the owner only once it is published (Python sets
    /// `handler.owner` then).
    pub fn set_owner(&self, owner: &str) {
        *self.owner.write().unwrap_or_else(|e| e.into_inner()) = owner.to_string();
    }

    /// Let Tailscale Serve in at 127.0.0.1 too, and give the address to hand
    /// to it. The Tailscale app on a Mac runs in a sandbox and cannot open
    /// tabit's socket. Any program here can reach 127.0.0.1 and claim to be
    /// the owner, so the address holds `secret`, which only Serve is told.
    /// None: that door is not there.
    pub fn open_serve_door(&self, secret: &str) -> Option<String> {
        let port = self.local_port.filter(|_| secret.len() >= 16)?;
        let folder = format!("/serve-{secret}");
        *self.serve_folder.write().unwrap_or_else(|e| e.into_inner()) = folder.clone();
        Some(format!("http://127.0.0.1:{port}{folder}"))
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        drop(self.wake.lock().unwrap_or_else(|e| e.into_inner()).take());
        let mut threads = self.threads.lock().unwrap();
        for h in threads.drain(..) {
            let _ = h.join();
        }
        if let Some(ref sock) = self.unix_sock {
            let _ = fs::remove_file(sock);
        }
    }
}

impl Drop for TabitServer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The local listener on `addr`, or on a free port of the same host when
/// that one is taken; with the port it got.
fn bind_local(addr: &str) -> std::io::Result<(TcpListener, u16)> {
    let listener = match TcpListener::bind(addr) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("tabit: local Remote port {addr} not free ({e}): taking a free one");
            // same host, port 0 ("[::1]:8080" too, which a split at ':' breaks)
            let mut any: std::net::SocketAddr = addr
                .parse()
                .unwrap_or_else(|_| std::net::SocketAddr::from(([127, 0, 0, 1], 0)));
            any.set_port(0);
            TcpListener::bind(any)?
        }
    };
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    Ok((listener, port))
}

fn stream_shutdown_noop() -> Option<Shutdown> {
    None
}

pub fn ping_tcp_close(port: u16) {
    let _ = TcpStream::connect(("127.0.0.1", port));
}

pub fn ping_unix_close(sock: &PathBuf) {
    let _ = UnixStream::connect(sock);
}

#[cfg(test)]
mod limit_tests {
    use super::*;

    #[test]
    fn a_ticket_opens_the_door_once() {
        let (a, b) = (ticket().unwrap(), ticket().unwrap());
        assert!(a.len() == 48 && a != b);
        assert!(!use_ticket("") && !use_ticket(&a[1..]));
        assert!(use_ticket(&b) && !use_ticket(&b) && use_ticket(&a));
    }
    use std::io::Cursor;

    /// What a stream writes, for a test to look at while it is still open.
    #[derive(Clone, Default)]
    struct Seen(Arc<Mutex<Vec<u8>>>);
    impl Write for Seen {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// The end of an event must not wait for the next one: a chat stayed
    /// black for ten seconds, since its last 170 letters were kept back.
    #[test]
    fn a_packed_event_goes_out_to_its_last_letter() {
        // letters by chance pack badly: a block of them is bigger than the
        // packer's own buffer, and an event that ends just after one was held
        let mut x = 7u64;
        let text: Vec<u8> = (0..62_000)
            .map(|_| {
                x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                b"abcdefghijklmnopqrstuvwxyz0123456789 ,.-"[(x >> 33) as usize % 40]
            })
            .collect();
        let mut held = Vec::new();
        for len in (54_000..=62_000).step_by(100) {
            let seen = Seen::default();
            let mut w = StreamWriter { stream: Box::new(seen.clone()), gzip: true, have: None, langs: String::new() };
            assert!(w.start_sse() && w.write_sse_chunk(&text[..len]));
            let out = seen.0.lock().unwrap().clone();
            let body = out.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4 + 10; // the gzip head
            let mut got = Vec::with_capacity(len + 1024);
            flate2::Decompress::new(false).decompress_vec(&out[body..], &mut got, flate2::FlushDecompress::None).unwrap();
            if got.len() != len {
                held.push((len, len - got.len()));
            }
        }
        assert!(held.is_empty(), "kept back (size, letters): {held:?}");
    }

    #[test]
    fn head_lines_and_header_count_are_capped() {
        let ok = b"GET / HTTP/1.1\r\nHost: x\r\n\r\n".to_vec();
        assert!(read_head(&mut BufReader::new(Cursor::new(ok))).is_ok());
        let mut long = b"GET /".to_vec();
        long.extend(std::iter::repeat(b'a').take(MAX_LINE as usize + 10));
        long.extend(b" HTTP/1.1\r\n\r\n");
        assert!(read_head(&mut BufReader::new(Cursor::new(long))).is_err());
        let mut many = b"GET / HTTP/1.1\r\n".to_vec();
        for i in 0..=MAX_HEADERS {
            many.extend(format!("X-{i}: 1\r\n").as_bytes());
        }
        many.extend(b"\r\n");
        assert!(read_head(&mut BufReader::new(Cursor::new(many))).is_err());
    }

    #[test]
    fn a_body_over_the_limit_is_refused_without_reading_it() {
        let raw = b"POST /api/chats HTTP/1.1\r\nContent-Length: 999999999\r\n\r\n".to_vec();
        let mut r = BufReader::new(Cursor::new(raw));
        let mut req = read_head(&mut r).unwrap();
        assert_eq!(read_body(&mut r, &mut req), Err(413));
    }

    #[test]
    fn chunked_body_rejects_integer_overflow_and_long_chunk_lines() {
        // Two chunks whose sum overflows usize: 1 byte + ffffffffffffffff
        let raw = b"1\r\na\r\nffffffffffffffff\r\n".to_vec();
        assert!(read_chunked(&mut BufReader::new(Cursor::new(raw)), MAX_JSON_BODY).is_err());

        let mut long_line = vec![b'a'; MAX_LINE as usize + 16];
        long_line.extend_from_slice(b"\r\n");
        assert!(read_chunked(&mut BufReader::new(Cursor::new(long_line)), MAX_JSON_BODY).is_err());

        let valid = b"5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n".to_vec();
        assert_eq!(
            read_chunked(&mut BufReader::new(Cursor::new(valid)), MAX_JSON_BODY).unwrap(),
            b"hello world"
        );
    }
}
