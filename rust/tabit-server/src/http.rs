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
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub const REMOTE_MAX_STREAMS: usize = 8;
const LOCAL_COOKIE: &str = "tabit_local";
const MAX_JSON_BODY: usize = 65536;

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

fn wants_gzip(headers: &HashMap<String, String>) -> bool {
    headers
        .get("accept-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("gzip"))
}

fn reason_phrase(code: u16) -> &'static str {
    match code {
        200 => "OK",
        303 => "See Other",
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
}

impl StreamWriter {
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
        self.send_bytes(status, "application/json", &bytes);
    }

    pub fn send_with_meta(&mut self, meta: ResponseMeta) {
        let use_gz = self.gzip && meta.body.len() >= 128;
        let payload = if use_gz {
            let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
            if gz.write_all(&meta.body).is_ok() {
                gz.finish().unwrap_or_else(|_| meta.body.clone())
            } else {
                meta.body.clone()
            }
        } else {
            meta.body
        };

        let mut head = format!(
            "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nX-Frame-Options: DENY\r\nContent-Security-Policy: frame-ancestors 'none'\r\nConnection: close\r\n",
            meta.status,
            reason_phrase(meta.status),
            meta.ctype,
            payload.len()
        );
        if use_gz && payload.len() != 0 {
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
        let _ = self.stream.write_all(&payload);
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
        true
    }

    pub fn write_sse_chunk(&mut self, bytes: &[u8]) -> bool {
        self.stream.write_all(bytes).is_ok() && self.stream.flush().is_ok()
    }
}

fn read_chunked<R: BufRead>(reader: &mut R, limit: usize) -> Result<Vec<u8>, ()> {
    let mut out = Vec::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).map_err(|_| ())? == 0 {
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
        if out.len() + len > limit {
            return Err(());
        }
        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf).map_err(|_| ())?;
        out.extend_from_slice(&buf);
        let mut crlf = [0u8; 2];
        let _ = reader.read_exact(&mut crlf);
    }
    Ok(out)
}

fn read_request<R: Read>(stream: &mut R) -> Result<HttpRequest, ()> {
    let mut reader = BufReader::new(stream);
    let mut first = String::new();
    if reader.read_line(&mut first).map_err(|_| ())? == 0 {
        return Err(());
    }
    let mut parts = first.split_whitespace();
    let method = parts.next().ok_or(())?.to_ascii_uppercase();
    let target = parts.next().ok_or(())?.to_string();

    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).map_err(|_| ())?;
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let is_upload = split_target(&target).0 == "/api/upload";
    let max_body = if is_upload {
        REMOTE_UPLOAD_MAX + 1
    } else {
        MAX_JSON_BODY
    };

    let body = if headers
        .get("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
    {
        read_chunked(&mut reader, max_body)?
    } else if let Some(len) = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
    {
        if len > max_body {
            // Drain up to limit? Return empty or oversized marker
            vec![0u8; max_body]
        } else {
            let mut buf = vec![0u8; len];
            reader.read_exact(&mut buf).map_err(|_| ())?;
            buf
        }
    } else {
        Vec::new()
    };

    Ok(HttpRequest {
        method,
        target,
        headers,
        body,
    })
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

enum AuthMode {
    Unix { owner: String },
    Local { key: String, port: u16 },
}

fn handle_connection(
    mut stream_in: impl Read + Send,
    stream_out: Box<dyn Write + Send>,
    auth: &AuthMode,
    router: &AppRouter,
    stop: &AtomicBool,
) {
    let Ok(req) = read_request(&mut stream_in) else {
        return;
    };
    let gzip = wants_gzip(&req.headers);
    let (path, _) = split_target(&req.target);
    // Keep SSE plain inside StreamWriter so concatenated chunk flushes stay trivial,
    // while regular responses use full gzip when client accepts it.
    let mut writer = StreamWriter {
        stream: stream_out,
        gzip: gzip && !path.ends_with("/events"),
    };

    let local_port = match auth {
        AuthMode::Unix { owner } => {
            if owner.is_empty() || req.header("Tailscale-User-Login") != Some(owner.as_str()) {
                writer.send_bytes(403, "text/plain", b"not your tabit");
                return;
            }
            None
        }
        AuthMode::Local { key, port } => {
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
                    if req.method == "GET" && constant_time_eq(got_key.as_bytes(), key.as_bytes())
                    {
                        let mut rest: Vec<String> = q
                            .into_iter()
                            .map(|(k, v)| format!("{k}={v}"))
                            .collect();
                        rest.sort();
                        let loc = if rest.is_empty() {
                            path.clone()
                        } else {
                            format!("{path}?{}", rest.join("&"))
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
            Some(*port)
        }
    };

    if !check_csrf(&req, local_port) {
        writer.send_json(403, &json!({ "error": "not from the tabit page" }));
        return;
    }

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
    stop: Arc<AtomicBool>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl TabitServer {
    pub fn start(router: Arc<AppRouter>, cfg: ServerConfig) -> std::io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let mut threads = Vec::new();
        let mut local_port = None;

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
            let owner = cfg.owner.clone();
            threads.push(thread::spawn(move || {
                while !s.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
                            let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
                            let Ok(out) = stream.try_clone() else {
                                continue;
                            };
                            let r2 = Arc::clone(&r);
                            let s2 = Arc::clone(&s);
                            let o2 = owner.clone();
                            thread::spawn(move || {
                                let auth = AuthMode::Unix { owner: o2 };
                                handle_connection(stream, Box::new(out), &auth, &r2, &s2);
                            });
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(50));
                        }
                        Err(_) => break,
                    }
                }
            }));
        }

        if let Some(ref addr) = cfg.local_bind {
            let listener = TcpListener::bind(addr)?;
            let port = listener.local_addr()?.port();
            local_port = Some(port);
            listener.set_nonblocking(true)?;

            let r = Arc::clone(&router);
            let s = Arc::clone(&stop);
            let key = cfg.local_key.clone();
            threads.push(thread::spawn(move || {
                while !s.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
                            let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
                            let Ok(out) = stream.try_clone() else {
                                continue;
                            };
                            let r2 = Arc::clone(&r);
                            let s2 = Arc::clone(&s);
                            let k2 = key.clone();
                            thread::spawn(move || {
                                let auth = AuthMode::Local { key: k2, port };
                                handle_connection(stream, Box::new(out), &auth, &r2, &s2);
                                let _ = stream_shutdown_noop();
                            });
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(50));
                        }
                        Err(_) => break,
                    }
                }
            }));
        }

        Ok(Self {
            local_port,
            unix_sock: cfg.unix_sock,
            stop,
            threads: Mutex::new(threads),
        })
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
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

fn stream_shutdown_noop() -> Option<Shutdown> {
    None
}

pub fn ping_tcp_close(port: u16) {
    let _ = TcpStream::connect(("127.0.0.1", port));
}

pub fn ping_unix_close(sock: &PathBuf) {
    let _ = UnixStream::connect(sock);
}
