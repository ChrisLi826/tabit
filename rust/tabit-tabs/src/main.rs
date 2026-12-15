//! Native replacement for `tabit-tabs` (Python).
//!
//! Talks HTTP/1.1 directly over the Unix domain socket pointed to by
//! `TABIT_SOCK`, matching the CLI contract of the original Python script.

use serde_json::{json, Value};
use std::env;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::process::ExitCode;
use std::time::Duration;

const DOC: &str = "\
tabit-tabs: list AI tabs, read one, type into one.

  tabit-tabs list
  tabit-tabs read <tab id> [lines above]
  tabit-tabs send <tab id> <text...>
";

fn pct_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn decode_chunked<R: Read>(reader: &mut BufReader<R>) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let mut size_line = String::new();
        let n = reader
            .read_line(&mut size_line)
            .map_err(|e| format!("chunk size read error: {e}"))?;
        if n == 0 {
            break;
        }
        let hex = size_line
            .trim()
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        if hex.is_empty() {
            continue;
        }
        let len = usize::from_str_radix(hex, 16)
            .map_err(|e| format!("bad chunk size {hex:?}: {e}"))?;
        if len == 0 {
            break;
        }
        let mut buf = vec![0u8; len];
        reader
            .read_exact(&mut buf)
            .map_err(|e| format!("chunk body read error: {e}"))?;
        out.extend_from_slice(&buf);
        let mut crlf = [0u8; 2];
        let _ = reader.read_exact(&mut crlf);
    }
    Ok(out)
}

fn call_unix(
    sock_path: &str,
    owner: &str,
    method: &str,
    path: &str,
    body: Option<&Value>,
    timeout_secs: u64,
) -> Result<Value, String> {
    let mut stream = UnixStream::connect(sock_path)
        .map_err(|e| format!("cannot connect to {sock_path}: {e}"))?;
    let dur = Some(Duration::from_secs(timeout_secs));
    let _ = stream.set_read_timeout(dur);
    let _ = stream.set_write_timeout(dur);

    let payload = body
        .map(|v| serde_json::to_vec(v).map_err(|e| e.to_string()))
        .transpose()?;

    let mut req = format!(
        "{method} {path} HTTP/1.1\r\n\
         Host: tabit\r\n\
         Tailscale-User-Login: {owner}\r\n\
         X-Tabit: 1\r\n\
         Content-Type: application/json\r\n\
         Connection: close\r\n"
    );
    if let Some(ref p) = payload {
        req.push_str(&format!("Content-Length: {}\r\n", p.len()));
    }
    req.push_str("\r\n");

    stream
        .write_all(req.as_bytes())
        .and_then(|_| {
            if let Some(ref p) = payload {
                stream.write_all(p)?;
            }
            stream.flush()
        })
        .map_err(|e| format!("request write failed: {e}"))?;

    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    reader
        .read_line(&mut status_line)
        .map_err(|e| format!("response read failed: {e}"))?;
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("bad HTTP status line: {}", status_line.trim()))?;

    let mut content_length: Option<usize> = None;
    let mut chunked = false;
    loop {
        let mut hline = String::new();
        let n = reader
            .read_line(&mut hline)
            .map_err(|e| format!("header read failed: {e}"))?;
        if n == 0 || hline == "\r\n" || hline == "\n" {
            break;
        }
        if let Some((k, v)) = hline.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            if key == "content-length" {
                content_length = val.parse().ok();
            } else if key == "transfer-encoding"
                && val.to_ascii_lowercase().contains("chunked")
            {
                chunked = true;
            }
        }
    }

    let raw_body = if chunked {
        decode_chunked(&mut reader)?
    } else if let Some(len) = content_length {
        let mut buf = vec![0u8; len];
        reader
            .read_exact(&mut buf)
            .map_err(|e| format!("body read failed: {e}"))?;
        buf
    } else {
        let mut buf = Vec::new();
        reader
            .read_to_end(&mut buf)
            .map_err(|e| format!("body read failed: {e}"))?;
        buf
    };

    let parsed: Value = serde_json::from_slice(&raw_body).unwrap_or_else(|_| {
        json!({ "error": String::from_utf8_lossy(&raw_body).into_owned() })
    });

    if status != 200 {
        let msg = parsed
            .get("error")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| status.to_string());
        return Err(msg);
    }
    Ok(parsed)
}

fn run(args: &[String]) -> Result<(), String> {
    let sock = env::var("TABIT_SOCK").unwrap_or_default();
    let owner = env::var("TABIT_OWNER").unwrap_or_default();
    let check_env = || -> Result<(&str, &str), String> {
        if sock.is_empty() || owner.is_empty() {
            return Err("run this from a Tabit Chat (no TABIT_SOCK)".to_string());
        }
        Ok((sock.as_str(), owner.as_str()))
    };

    match args.first().map(|s| s.as_str()) {
        Some("list") if args.len() == 1 => {
            let (s, o) = check_env()?;
            let out = call_unix(s, o, "GET", "/api/status", None, 30)?;
            if let Some(tabs) = out.get("tabs").and_then(|v| v.as_array()) {
                for t in tabs {
                    if t.get("type").and_then(|v| v.as_str()) == Some("ai") {
                        let id = t.get("id").and_then(|v| v.as_str()).unwrap_or("");
                        let st = t.get("ai_status").and_then(|v| v.as_str()).unwrap_or("");
                        let title = t.get("title").and_then(|v| v.as_str()).unwrap_or("");
                        let sub = t.get("sub").and_then(|v| v.as_str()).unwrap_or("");
                        let suffix = if t.get("can_send").and_then(|v| v.as_bool()) == Some(false) {
                            "\t(cannot type)"
                        } else {
                            ""
                        };
                        println!("{id}\t{st}\t{title}\t{sub}{suffix}");
                    }
                }
            }
            Ok(())
        }
        Some("read") if args.len() == 2 || args.len() == 3 => {
            let (s, o) = check_env()?;
            let back: u64 = args
                .get(2)
                .filter(|v| v.chars().all(|c| c.is_ascii_digit()))
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            let path = format!("/api/tabs/{}/screen?back={back}", pct_encode(&args[1]));
            let out = call_unix(s, o, "GET", &path, None, 30)?;
            let title = out
                .get("title")
                .map(|v| v.as_str().map(|s| s.to_string()).unwrap_or_else(|| v.to_string()))
                .unwrap_or_else(|| "None".to_string());
            let status = out
                .get("ai_status")
                .map(|v| v.as_str().map(|s| s.to_string()).unwrap_or_else(|| v.to_string()))
                .unwrap_or_else(|| "None".to_string());
            println!("title: {title}\nstatus: {status}\n");
            if let Some(lines) = out.get("lines").and_then(|v| v.as_array()) {
                let joined: Vec<&str> = lines.iter().filter_map(|v| v.as_str()).collect();
                println!("{}", joined.join("\n"));
            }
            Ok(())
        }
        Some("send") if args.len() >= 3 => {
            let (s, o) = check_env()?;
            let cid = env::var("TABIT_CHAT_ID").unwrap_or_default();
            if cid.is_empty() {
                return Err("run this from a Tabit Chat (no TABIT_CHAT_ID)".to_string());
            }
            let path = format!(
                "/api/chats/{}/tabs/{}/send",
                pct_encode(&cid),
                pct_encode(&args[1])
            );
            let text = args[2..].join(" ");
            let body = json!({ "text": text });
            let _ = call_unix(s, o, "POST", &path, Some(&body), 600)?;
            println!("sent");
            Ok(())
        }
        _ => Err(DOC.to_string()),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            if msg == DOC {
                eprint!("{msg}");
            } else {
                eprintln!("tabit-tabs: {msg}");
            }
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::net::UnixListener;
    use std::thread;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn pct_encode_and_unix_http_roundtrip() {
        assert_eq!(pct_encode("a b/c?d"), "a%20b%2Fc%3Fd");

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let sock = env::temp_dir().join(format!(
            "tabit-tabs-test-{}-{nanos}.sock",
            std::process::id()
        ));
        let listener = UnixListener::bind(&sock).unwrap();

        let srv = thread::spawn(move || {
            for idx in 0..2 {
                let (mut conn, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(conn.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                loop {
                    let mut h = String::new();
                    reader.read_line(&mut h).unwrap();
                    if h == "\r\n" || h.is_empty() {
                        break;
                    }
                }
                if idx == 0 {
                    let body = r#"{"tabs":[{"id":"t1","type":"ai","ai_status":"idle","title":"claude","sub":"~/work"}]}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    );
                    conn.write_all(resp.as_bytes()).unwrap();
                } else {
                    let body = br#"{"error":"denied"}"#;
                    let resp = format!(
                        "HTTP/1.1 403 Forbidden\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
                        body.len(),
                        std::str::from_utf8(body).unwrap()
                    );
                    conn.write_all(resp.as_bytes()).unwrap();
                }
            }
        });

        let ok = call_unix(sock.to_str().unwrap(), "chris", "GET", "/api/status", None, 5).unwrap();
        assert_eq!(ok["tabs"][0]["id"], "t1");

        let err = call_unix(sock.to_str().unwrap(), "chris", "GET", "/api/status", None, 5)
            .unwrap_err();
        assert_eq!(err, "denied");

        srv.join().unwrap();
        let _ = fs::remove_file(&sock);
    }
}
