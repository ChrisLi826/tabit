use flate2::read::GzDecoder;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tabit_server::bridge::mock::{MockBridge, MockTab};
use tabit_server::{AppRouter, ChatService, MirrorPoller, ServerConfig, TabitBridge, TabitServer};

fn temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "tabit-srv-int-{label}-{}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

struct HttpResp {
    status: u16,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

fn read_http_response<R: Read>(stream: &mut R) -> HttpResp {
    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    reader.read_line(&mut status_line).unwrap();
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let mut headers = HashMap::new();
    let mut cl: Option<usize> = None;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).unwrap();
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            let kl = k.trim().to_ascii_lowercase();
            let val = v.trim().to_string();
            if kl == "content-length" {
                cl = val.parse().ok();
            }
            headers.insert(kl, val);
        }
    }
    let mut body = if let Some(len) = cl {
        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf).unwrap();
        buf
    } else {
        let mut buf = Vec::new();
        reader.read_to_end(&mut buf).unwrap();
        buf
    };
    if headers
        .get("content-encoding")
        .is_some_and(|v| v.eq_ignore_ascii_case("gzip"))
    {
        let mut dec = GzDecoder::new(&body[..]);
        let mut out = Vec::new();
        dec.read_to_end(&mut out).unwrap();
        body = out;
    }
    HttpResp {
        status,
        headers,
        body,
    }
}

fn unix_req(sock: &Path, raw: &[u8]) -> HttpResp {
    let mut s = UnixStream::connect(sock).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    // a body that is too big is answered before all of it was read: on a Mac
    // the rest of the writing then fails, and the answer is there to read
    let _ = s.write_all(raw).and_then(|()| s.flush());
    read_http_response(&mut s)
}

fn tcp_req(port: u16, raw: &[u8]) -> HttpResp {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s.write_all(raw).unwrap();
    s.flush().unwrap();
    read_http_response(&mut s)
}

/// A card with years of comments is sent back whole with each tap: it was
/// refused as too big once it had 64 KB.
#[test]
fn a_planner_card_of_200_kb_can_be_changed_and_its_guard_stays() {
    let base = temp_dir("bigcard");
    let bridge = MockBridge::new(base.clone());
    let sock = base.join("remote.sock");
    let owner = "me@example.ts.net".to_string();
    let chat = ChatService::new(bridge.clone(), sock.clone(), owner.clone());
    let router = Arc::new(AppRouter::new(bridge.clone(), chat.clone()));
    let config = ServerConfig { unix_sock: Some(sock.clone()), owner: owner.clone(), local_bind: None, local_key: String::new() };
    let _server = TabitServer::start(router, config).unwrap();
    let post = |path: &str, body: Value| {
        let b = serde_json::to_string(&body).unwrap();
        let r = unix_req(
            &sock,
            format!(
                "POST {path} HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {owner}\r\nX-Tabit: 1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{b}",
                b.len()
            )
            .as_bytes(),
        );
        (r.status, serde_json::from_slice::<Value>(&r.body).unwrap_or(Value::Null))
    };
    let comments: String = (0..700).map(|i| format!("  > 12-31 10:{:02} me: {}\n", i % 60, "\u{7559}\u{8a00} and words ".repeat(18))).collect();
    fs::write(bridge.planner_file(), format!("- [ ] Release prepare\n{comments}- [ ] Another one\n")).unwrap();
    let get = || {
        let r = unix_req(&sock, format!("GET /api/planner HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {owner}\r\n\r\n").as_bytes());
        serde_json::from_slice::<Value>(&r.body).unwrap()["items"][0].clone()
    };
    let first = get();
    assert!(first["block"].as_str().unwrap().len() > 200_000);
    for (op, more) in [
        ("comment", json!({ "text": "one more" })),
        ("subadd", json!({ "text": "a step" })),
        ("edit", json!({ "text": "Release prepare 2", "date": "", "time": "", "desc": "why", "priority": "medium", "assigned": [] })),
        ("toggle", json!({})),
    ] {
        let it = get();
        let mut body = json!({ "i": it["i"], "block": it["block"] });
        body.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        let (code, out) = post(&format!("/api/planner/{op}"), body);
        assert_eq!(code, 200, "{op}: {}", out["error"]);
        assert_ne!(get()["block"], it["block"], "{op}");
    }
    let now = fs::read_to_string(bridge.planner_file()).unwrap();
    assert!(now.starts_with("- [x] Release prepare 2") && now.contains("one more") && now.contains("a step") && now.contains("- [ ] Another one"));
    // the text of before all that: somebody changed the card meanwhile
    let (code, _) = post("/api/planner/toggle", json!({ "i": first["i"], "block": first["block"] }));
    assert_eq!(code, 409);
    assert_eq!(fs::read_to_string(bridge.planner_file()).unwrap(), now);
    // an AI is told of the comment, not of the whole card
    assert!(bridge.sent.lock().unwrap().iter().all(|s| s.2.len() < 4_000));
    // the other addresses keep the usual limit
    let (code, _) = post("/api/chats", json!({ "title": "x".repeat(70_000) }));
    assert_eq!(code, 413);
}

#[test]
fn full_server_unix_tcp_csrf_files_uploads_chat_planner_sse_and_cli() {
    let base = temp_dir("e2e");
    let bridge = MockBridge::new(base.clone());
    fs::write(bridge.share_dir().join("chat.html"), "<html>tabit chat</html>").unwrap();
    fs::write(
        bridge.share_dir().join("tabit-remote.svg"),
        "<svg xmlns='http://www.w3.org/2000/svg'/>",
    )
    .unwrap();
    fs::write(bridge.config_dir().join("sessions.json"), "[{\"label\":\"secret\"}]").unwrap();

    let sock = base.join("remote.sock");
    let owner = "chris@example.ts.net".to_string();
    let chat = ChatService::new(bridge.clone(), sock.clone(), owner.clone());
    let router = Arc::new(AppRouter::new(bridge.clone(), chat.clone()));

    let server = TabitServer::start(
        router,
        ServerConfig {
            unix_sock: Some(sock.clone()),
            owner: owner.clone(),
            local_bind: Some("127.0.0.1:0".to_string()),
            local_key: "secret-local-key".to_string(),
        },
    )
    .unwrap();
    let port = server.local_port.unwrap();

    // 1. Unix Tailscale auth + gzip + /api/status + /api/tabs/<id>/screen
    let deny = unix_req(&sock, b"GET /api/status HTTP/1.1\r\nHost: tabit\r\n\r\n");
    assert_eq!(deny.status, 403);

    // the settings' texts in Chinese come from the program, not from a file
    let zh = unix_req(&sock, format!("GET /zh-hant.json HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {owner}\r\n\r\n").as_bytes());
    assert_eq!(zh.status, 200);
    assert_eq!(serde_json::from_slice::<Value>(&zh.body).unwrap()["Save"], "\u{5132}\u{5b58}");

    let ok = unix_req(
        &sock,
        format!(
            "GET /api/status HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {owner}\r\nAccept-Encoding: gzip\r\n\r\n"
        )
        .as_bytes(),
    );
    assert_eq!(ok.status, 200);
    let snap: Value = serde_json::from_slice(&ok.body).unwrap();
    assert_eq!(snap["tabs"][0]["id"], "tab-1");

    let scr = unix_req(
        &sock,
        format!(
            "GET /api/tabs/tab-1/screen HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {owner}\r\n\r\n"
        )
        .as_bytes(),
    );
    assert_eq!(scr.status, 200);
    let scr_v: Value = serde_json::from_slice(&scr.body).unwrap();
    assert_eq!(scr_v["lines"][1], "│項目名稱│記憶體量│");

    // 2. Local TCP auth (?key= redirect + cookie + icon exemption)
    let icon = tcp_req(
        port,
        format!("GET /icon.svg HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n").as_bytes(),
    );
    assert_eq!(icon.status, 200);

    let unauth = tcp_req(
        port,
        format!("GET /api/status HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n").as_bytes(),
    );
    assert_eq!(unauth.status, 403);

    let redir = tcp_req(
        port,
        format!(
            "GET /?key=secret-local-key HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"
        )
        .as_bytes(),
    );
    assert_eq!(redir.status, 303);
    assert_eq!(redir.headers.get("location").map(String::as_str), Some("/"));
    assert!(redir
        .headers
        .get("set-cookie")
        .is_some_and(|c| c.contains("tabit_key=secret-local-key")));

    let authed = tcp_req(
        port,
        format!(
            "GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nCookie: tabit_key=secret-local-key\r\n\r\n"
        )
        .as_bytes(),
    );
    assert_eq!(authed.status, 200);
    assert_eq!(String::from_utf8_lossy(&authed.body), "<html>tabit chat</html>");

    // 3. POST CSRF checks
    let b_hi = r#"{"text":"hi"}"#;
    let no_hdr = unix_req(
        &sock,
        format!(
            "POST /api/tabs/tab-1/send HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {owner}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{b_hi}",
            b_hi.len()
        )
        .as_bytes(),
    );
    assert_eq!(no_hdr.status, 403);

    let bad_origin = tcp_req(
        port,
        format!(
            "POST /api/tabs/tab-1/send HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nCookie: tabit_key=secret-local-key\r\nX-Tabit: 1\r\nOrigin: https://evil.test\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{b_hi}",
            b_hi.len()
        )
        .as_bytes(),
    );
    assert_eq!(bad_origin.status, 403);

    let b_hello = r#"{"text":"hello"}"#;
    let good_send = tcp_req(
        port,
        format!(
            "POST /api/tabs/tab-1/send HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nCookie: tabit_key=secret-local-key\r\nX-Tabit: 1\r\nOrigin: http://127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{b_hello}",
            b_hello.len()
        )
        .as_bytes(),
    );
    assert_eq!(good_send.status, 200);
    assert_eq!(bridge.sent.lock().unwrap().len(), 1);

    // 4. File viewer security + /api/upload
    let tmp_doc = std::env::temp_dir().join(format!("tabit-srv-doc-{}.md", std::process::id()));
    fs::write(&tmp_doc, "# Hello Rust Server").unwrap();
    let f_ok = unix_req(
        &sock,
        format!(
            "GET /api/file?path={}&render=1 HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {owner}\r\n\r\n",
            tmp_doc.display()
        )
        .as_bytes(),
    );
    assert_eq!(f_ok.status, 200);
    // a Markdown file renders to HTML (Python's markdown_lib), in the doc page
    assert!(String::from_utf8_lossy(&f_ok.body).contains("<h1>Hello Rust Server</h1>"));
    assert!(f_ok
        .headers
        .get("content-security-policy")
        .is_some_and(|v| v.contains("sandbox; default-src 'none'")
            && v.contains("frame-ancestors 'self'")
            && !v.contains("frame-ancestors 'none'")));
    assert_eq!(
        f_ok.headers.get("x-frame-options").map(String::as_str),
        Some("SAMEORIGIN")
    );
    assert_eq!(
        f_ok.headers.get("x-content-type-options").map(String::as_str),
        Some("nosniff")
    );
    let _ = fs::remove_file(&tmp_doc);

    let f_deny = unix_req(
        &sock,
        format!(
            "GET /api/file?path={} HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {owner}\r\n\r\n",
            bridge.config_dir().join("sessions.json").display()
        )
        .as_bytes(),
    );
    assert_eq!(f_deny.status, 403);

    let up1 = unix_req(
        &sock,
        format!(
            "POST /api/upload?name=../.evil%20pic.png HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {owner}\r\nX-Tabit: 1\r\nContent-Type: application/octet-stream\r\nContent-Length: 5\r\n\r\nHELLO"
        )
        .as_bytes(),
    );
    assert_eq!(up1.status, 200);
    let up1_v: Value = serde_json::from_slice(&up1.body).unwrap();
    assert_eq!(up1_v["size"], 5);
    let p1 = PathBuf::from(up1_v["path"].as_str().unwrap());
    assert!(p1.file_name().unwrap().to_str().unwrap().starts_with("evil_pic.png"));

    let up2 = unix_req(
        &sock,
        format!(
            "POST /api/upload?name=evil_pic.png HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {owner}\r\nX-Tabit: 1\r\nContent-Type: application/octet-stream\r\nContent-Length: 3\r\n\r\nBYE"
        )
        .as_bytes(),
    );
    assert_eq!(up2.status, 200);
    let up2_v: Value = serde_json::from_slice(&up2.body).unwrap();
    assert!(up2_v["path"].as_str().unwrap().ends_with("evil_pic-1.png"));

    // 5. Chats + Planner + SSE push
    let mk_chat = serde_json::to_string(&json!({
        "title": "PlannerMgr",
        "tab": { "id": "tab-1", "title": "claude" }
    }))
    .unwrap();
    let c_resp = unix_req(
        &sock,
        format!(
            "POST /api/chats HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {owner}\r\nX-Tabit: 1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{mk_chat}",
            mk_chat.len()
        )
        .as_bytes(),
    );
    assert_eq!(c_resp.status, 200);
    let c_val: Value = serde_json::from_slice(&c_resp.body).unwrap();
    let cid = c_val["chat"]["id"].as_str().unwrap().to_string();

    // Open SSE stream for chat and emit an event concurrently
    let mut sse_stream = UnixStream::connect(&sock).unwrap();
    sse_stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    sse_stream
        .write_all(
            format!(
                "GET /api/chats/{cid}/events?tail=10 HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {owner}\r\n\r\n"
            )
            .as_bytes(),
        )
        .unwrap();
    sse_stream.flush().unwrap();

    let chat_clone = chat.clone();
    let cid_clone = cid.clone();
    let emitter = thread::spawn(move || {
        thread::sleep(Duration::from_millis(120));
        let mut ev = serde_json::Map::new();
        ev.insert("t".into(), json!("text"));
        ev.insert("text".into(), json!("sse live event ok"));
        chat_clone.emit_chat(&cid_clone, ev);
    });

    let mut sse_reader = BufReader::new(sse_stream);
    let mut collected = String::new();
    let start = std::time::Instant::now();
    while start.elapsed() < Duration::from_secs(3) {
        let mut line = String::new();
        if sse_reader.read_line(&mut line).is_ok_and(|n| n > 0) {
            collected.push_str(&line);
            if collected.contains("sse live event ok") {
                break;
            }
        } else {
            break;
        }
    }
    drop(sse_reader);
    emitter.join().unwrap();
    assert!(collected.contains("event: chat"));
    assert!(collected.contains("sse live event ok"));

    // Planner add + comment + stale 409 conflict guard
    let set_mgr = serde_json::to_string(&json!({ "chat": cid })).unwrap();
    let mgr_r = unix_req(
        &sock,
        format!(
            "POST /api/planner/settings HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {owner}\r\nX-Tabit: 1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{set_mgr}",
            set_mgr.len()
        )
        .as_bytes(),
    );
    assert_eq!(mgr_r.status, 200);

    let before_sent = bridge.sent.lock().unwrap().len();
    let add_b = serde_json::to_string(&json!({ "text": "Finish Rust GUI", "priority": "urgent" })).unwrap();
    let add_r = unix_req(
        &sock,
        format!(
            "POST /api/planner/add HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {owner}\r\nX-Tabit: 1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{add_b}",
            add_b.len()
        )
        .as_bytes(),
    );
    assert_eq!(add_r.status, 200);
    // Token guard: structural add must NOT wake the Planner manager!
    assert_eq!(bridge.sent.lock().unwrap().len(), before_sent);
    let add_v: Value = serde_json::from_slice(&add_r.body).unwrap();
    let item = &add_v["items"][0];

    let cmt_b = serde_json::to_string(&json!({
        "i": item["i"],
        "block": item["block"],
        "text": "Please check layout"
    }))
    .unwrap();
    let cmt_r = unix_req(
        &sock,
        format!(
            "POST /api/planner/comment HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {owner}\r\nX-Tabit: 1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{cmt_b}",
            cmt_b.len()
        )
        .as_bytes(),
    );
    assert_eq!(cmt_r.status, 200);
    // Comment DOES wake manager with inline card snippet
    assert_eq!(bridge.sent.lock().unwrap().len(), before_sent + 1);
    assert!(bridge.sent.lock().unwrap().last().unwrap().2.contains("Finish Rust GUI"));

    // Stale block fails with 409
    let stale_b = serde_json::to_string(&json!({ "i": item["i"], "block": item["block"] })).unwrap();
    let stale_r = unix_req(
        &sock,
        format!(
            "POST /api/planner/toggle HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {owner}\r\nX-Tabit: 1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{stale_b}",
            stale_b.len()
        )
        .as_bytes(),
    );
    assert_eq!(stale_r.status, 409);

    // Fetch fresh planner list -> delete item cleanly
    let cur_p = unix_req(
        &sock,
        format!("GET /api/planner HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {owner}\r\n\r\n").as_bytes(),
    );
    assert_eq!(cur_p.status, 200);
    let cur_pv: Value = serde_json::from_slice(&cur_p.body).unwrap();
    let fresh_it = &cur_pv["items"][0];
    let del_b = serde_json::to_string(&json!({ "i": fresh_it["i"], "block": fresh_it["block"] })).unwrap();
    let del_r = unix_req(
        &sock,
        format!(
            "POST /api/planner/delete HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {owner}\r\nX-Tabit: 1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{del_b}",
            del_b.len()
        )
        .as_bytes(),
    );
    assert_eq!(del_r.status, 200);
    let del_v: Value = serde_json::from_slice(&del_r.body).unwrap();
    assert!(del_v["items"].as_array().unwrap().is_empty());

    // History pagination + second chat + Chat Group routing
    let hist_r = unix_req(
        &sock,
        format!(
            "GET /api/chats/{cid}/history?before=100 HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {owner}\r\n\r\n"
        )
        .as_bytes(),
    );
    assert_eq!(hist_r.status, 200);
    let hist_v: Value = serde_json::from_slice(&hist_r.body).unwrap();
    assert!(!hist_v["events"].as_array().unwrap().is_empty());

    bridge.tabs.lock().unwrap().insert(
        "tab-2".to_string(),
        tabit_server::bridge::mock::MockTab {
            id: "tab-2".into(),
            title: "Worker2".into(),
            sub: "~/work".into(),
            kind: "ai".into(),
            ai_status: "idle".into(),
            group: "blue".into(),
            transcript: String::new(),
            lines: vec!["──────────────".into(), "❯ ".into()],
        },
    );
    let mk_chat2 = serde_json::to_string(&json!({
        "title": "Worker2",
        "tab": { "id": "tab-2", "title": "Worker2" }
    }))
    .unwrap();
    let c2_resp = unix_req(
        &sock,
        format!(
            "POST /api/chats HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {owner}\r\nX-Tabit: 1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{mk_chat2}",
            mk_chat2.len()
        )
        .as_bytes(),
    );
    assert_eq!(c2_resp.status, 200);
    let cid2 = serde_json::from_slice::<Value>(&c2_resp.body).unwrap()["chat"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let mk_grp = serde_json::to_string(&json!({
        "title": "RustSync",
        "members": [cid, cid2]
    }))
    .unwrap();
    let grp_resp = unix_req(
        &sock,
        format!(
            "POST /api/chat-groups HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {owner}\r\nX-Tabit: 1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{mk_grp}",
            mk_grp.len()
        )
        .as_bytes(),
    );
    assert_eq!(grp_resp.status, 200);
    let gid = serde_json::from_slice::<Value>(&grp_resp.body).unwrap()["group"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let g_msg = serde_json::to_string(&json!({ "text": "@worker2: hello group" })).unwrap();
    let gs_resp = unix_req(
        &sock,
        format!(
            "POST /api/chat-groups/{gid}/send HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {owner}\r\nX-Tabit: 1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{g_msg}",
            g_msg.len()
        )
        .as_bytes(),
    );
    assert_eq!(gs_resp.status, 200);

    // /api/dirs + /api/dirs/new
    let mkdir_b = serde_json::to_string(&json!({
        "parent": base.to_string_lossy(),
        "name": "subproject"
    }))
    .unwrap();
    let mkdir_r = unix_req(
        &sock,
        format!(
            "POST /api/dirs/new HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {owner}\r\nX-Tabit: 1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{mkdir_b}",
            mkdir_b.len()
        )
        .as_bytes(),
    );
    assert_eq!(mkdir_r.status, 200);
    let dirs_r = unix_req(
        &sock,
        format!(
            "GET /api/dirs?path={} HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {owner}\r\n\r\n",
            base.display()
        )
        .as_bytes(),
    );
    assert_eq!(dirs_r.status, 200);
    let dirs_v: Value = serde_json::from_slice(&dirs_r.body).unwrap();
    assert!(dirs_v["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d["name"] == "subproject"));

    // 6. End-to-end Rust-to-Rust CLI test: run `tabit-tabs` against live `tabit-server`
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let target_debug = manifest_dir.parent().unwrap().join("target/debug/tabit-tabs");
    if target_debug.is_file() {
        let out_list = Command::new(&target_debug)
            .arg("list")
            .env("TABIT_SOCK", &sock)
            .env("TABIT_OWNER", &owner)
            .output()
            .unwrap();
        assert!(out_list.status.success(), "{}", String::from_utf8_lossy(&out_list.stderr));
        let list_s = String::from_utf8_lossy(&out_list.stdout);
        assert!(list_s.contains("tab-1\tidle\tclaude"));

        let out_read = Command::new(&target_debug)
            .args(["read", "tab-1"])
            .env("TABIT_SOCK", &sock)
            .env("TABIT_OWNER", &owner)
            .output()
            .unwrap();
        assert!(out_read.status.success());
        let read_s = String::from_utf8_lossy(&out_read.stdout);
        assert!(read_s.contains("│項目名稱│記憶體量│"));
    }

    server.stop();
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn mirror_poller_incremental_and_roster_test() {
    let base = temp_dir("mirror");
    let bridge = MockBridge::new(base.clone());
    let tx_file = base.join("tx-1.jsonl");
    fs::write(
        &tx_file,
        concat!(
            r#"{"type":"user","message":{"role":"user","content":"initial question"}}"#,
            "\n",
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"initial reply"}]}}"#,
            "\n"
        ),
    )
    .unwrap();

    {
        let mut tabs = bridge.tabs.lock().unwrap();
        tabs.get_mut("tab-1").unwrap().transcript = tx_file.to_string_lossy().into_owned();
        tabs.insert(
            "tab-2".to_string(),
            MockTab {
                id: "tab-2".to_string(),
                title: "codex-helper".to_string(),
                sub: "~/work".to_string(),
                kind: "ai".to_string(),
                ai_status: "idle".to_string(),
                group: "green".to_string(),
                transcript: String::new(),
                lines: Vec::new(),
            },
        );
    }

    let sock = base.join("mirror.sock");
    let chat = ChatService::new(bridge.clone(), sock, "chris".into());
    let b_dyn: Arc<dyn TabitBridge> = bridge.clone();
    let roster_dir = base.join("rosters");

    let mut missed = HashMap::new();
    let mut written_rosters = HashMap::new();
    let mut init_chats = HashSet::new();

    // Tick 1: initial sync creates mirrored chats + writes .roster + tails tx-1.jsonl
    MirrorPoller::tick_once(
        &b_dyn,
        &chat,
        Some(&roster_dir),
        &mut missed,
        &mut written_rosters,
        &mut init_chats,
    );
    let r1 = roster_dir.join("tab-1.roster");
    assert!(r1.is_file());
    let r_raw = fs::read_to_string(&r1).unwrap();
    assert!(r_raw.contains("@codex-helper"));

    let targets = chat.mirrored_targets();
    let cid1 = targets
        .iter()
        .find(|(_, tid, _)| tid == "tab-1")
        .unwrap()
        .0
        .clone();
    let (_, hist1) = chat.chat_history(false, &cid1, 100);
    let evs1 = hist1["events"].as_array().unwrap();
    assert!(evs1.iter().any(|e| e["text"] == "initial question" && e["replay"] == true));
    assert!(evs1.iter().any(|e| e["text"] == "initial reply" && e["replay"] == true));
    let count_after_t1 = evs1.len();

    // Tick 2 with no new JSONL data: must NOT duplicate events
    MirrorPoller::tick_once(
        &b_dyn,
        &chat,
        Some(&roster_dir),
        &mut missed,
        &mut written_rosters,
        &mut init_chats,
    );
    let (_, hist2) = chat.chat_history(false, &cid1, 100);
    assert_eq!(hist2["events"].as_array().unwrap().len(), count_after_t1);

    // Append a live user/assistant turn and tick again: must emit non-replay incremental events
    {
        let mut f = OpenOptions::new().append(true).open(&tx_file).unwrap();
        writeln!(
            f,
            r#"{{"type":"user","message":{{"role":"user","content":"follow up"}}}}"#
        )
        .unwrap();
        writeln!(
            f,
            r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"text","text":"follow reply"}}]}}}}"#
        )
        .unwrap();
    }
    MirrorPoller::tick_once(
        &b_dyn,
        &chat,
        Some(&roster_dir),
        &mut missed,
        &mut written_rosters,
        &mut init_chats,
    );
    let (_, hist3) = chat.chat_history(false, &cid1, 100);
    let evs3 = hist3["events"].as_array().unwrap();
    assert_eq!(evs3.len(), count_after_t1 + 2);
    assert!(evs3.iter().any(|e| e["text"] == "follow up" && e.get("replay").is_none()));
    assert!(evs3.iter().any(|e| e["text"] == "follow reply" && e.get("replay").is_none()));

    // tab-1 answers with an @name: line: tabit types it into tab-2, marked
    // [from @me], and tab-1's chat shows the relay
    {
        let mut f = OpenOptions::new().append(true).open(&tx_file).unwrap();
        writeln!(
            f,
            r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"text","text":"@codex-helper: please check the build"}}]}}}}"#
        )
        .unwrap();
    }
    bridge.sent.lock().unwrap().clear();
    MirrorPoller::tick_once(&b_dyn, &chat, Some(&roster_dir), &mut missed, &mut written_rosters, &mut init_chats);
    let sent = bridge.sent.lock().unwrap().clone();
    assert!(
        sent.iter().any(|(id, op, text)| id == "tab-2" && op == "send"
            && text.contains("[from @") && text.contains("please check the build")),
        "{sent:?}"
    );
    let (_, hist_relay) = chat.chat_history(false, &cid1, 100);
    assert!(hist_relay["events"].as_array().unwrap().iter().any(|e| e["t"] == "relay" && e["to"] == "codex-helper"));
    let count_after_t1 = count_after_t1 + 2; // the @name: text line and its relay event

    // a poller left over from before (Remote off and on) commits from an old
    // cursor: its batch is dropped, so nothing shows twice
    let stale = json!({ "t": "text", "text": "follow reply" });
    chat.commit_mirror_batch(&cid1, ("", 0), &tx_file.to_string_lossy(), 1, HashMap::new(), None, vec![stale], Vec::new());
    let (_, hist_stale) = chat.chat_history(false, &cid1, 100);
    assert_eq!(hist_stale["events"].as_array().unwrap().len(), count_after_t1 + 2);

    // Removing tab-2 deletes tab-1.roster & tab-1.roster.sent because no peers remain
    fs::write(roster_dir.join("tab-1.roster.sent"), "x").unwrap();
    bridge.tabs.lock().unwrap().remove("tab-2");
    MirrorPoller::tick_once(
        &b_dyn,
        &chat,
        Some(&roster_dir),
        &mut missed,
        &mut written_rosters,
        &mut init_chats,
    );
    assert!(!r1.exists());
    assert!(!roster_dir.join("tab-1.roster.sent").exists());

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn phase2_3c_regression_send_disabled_gates() {
    let base = temp_dir("p23c-gate");
    let sock = base.join("tabit-remote.sock");
    let owner = "alice@example.com";

    let mut bridge_arc = MockBridge::new(base.clone());
    Arc::get_mut(&mut bridge_arc).unwrap().send_on = false;
    let b_dyn: Arc<dyn TabitBridge> = bridge_arc;
    let chat = ChatService::new(Arc::clone(&b_dyn), sock.clone(), owner.into());
    let router = Arc::new(AppRouter::new(Arc::clone(&b_dyn), Arc::clone(&chat)));
    let srv = TabitServer::start(
        router,
        ServerConfig {
            unix_sock: Some(sock.clone()),
            owner: owner.into(),
            local_bind: None,
            local_key: "k".into(),
        },
    )
    .unwrap();

    // send_enabled == false gates /api/new, /api/tabs/*/send, /api/tabs/*/close, /api/admin/*
    let body_new = serde_json::to_string(&json!({ "kind": "shell" })).unwrap();
    let r_new = unix_req(
        &sock,
        format!(
            "POST /api/new HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {owner}\r\nX-Tabit: 1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body_new}",
            body_new.len()
        )
        .as_bytes(),
    );
    assert_eq!(r_new.status, 403);
    assert_eq!(r_new.headers.get("x-frame-options").map(String::as_str), Some("DENY"));

    let r_adm = unix_req(
        &sock,
        format!("GET /api/admin/state HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {owner}\r\n\r\n")
            .as_bytes(),
    );
    assert_eq!(r_adm.status, 403);

    let hi_body = r#"{"text":"hi"}"#;
    let r_send = unix_req(
        &sock,
        format!(
            "POST /api/tabs/tab-1/send HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {owner}\r\nX-Tabit: 1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{hi_body}",
            hi_body.len()
        )
        .as_bytes(),
    );
    assert_eq!(r_send.status, 403);

    let r_close = unix_req(
        &sock,
        format!(
            "POST /api/tabs/tab-1/close HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {owner}\r\nX-Tabit: 1\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{{}}"
        )
        .as_bytes(),
    );
    assert_eq!(r_close.status, 403);

    drop(srv);
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn phase2_3c_regression_usage_commands_retire_groups_and_large_line() {
    let base = temp_dir("p23c");
    let sock = base.join("tabit-remote.sock");
    let owner = "alice@example.com";

    let bridge = MockBridge::new(base.clone());
    let b_dyn: Arc<dyn TabitBridge> = bridge.clone();
    let chat = ChatService::new(Arc::clone(&b_dyn), sock.clone(), owner.into());
    let router = Arc::new(AppRouter::new(Arc::clone(&b_dyn), Arc::clone(&chat)));
    let srv = TabitServer::start(
        router,
        ServerConfig {
            unix_sock: Some(sock.clone()),
            owner: owner.into(),
            local_bind: None,
            local_key: "k".into(),
        },
    )
    .unwrap();

    // /api/chats has usage:[]
    let chats_list = unix_req(
        &sock,
        format!("GET /api/chats HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {owner}\r\n\r\n")
            .as_bytes(),
    );
    assert_eq!(chats_list.status, 200);
    let chats_v: Value = serde_json::from_slice(&chats_list.body).unwrap();
    assert!(chats_v["usage"].is_array());

    // Mirrored tab + sync_mirrored_tabs + blocked state 409 guard + >4 MB line skip
    let big_tx = base.join("big-tx.jsonl");
    {
        let mut f = fs::File::create(&big_tx).unwrap();
        let junk = "x".repeat(4 * 1024 * 1024 + 512);
        writeln!(f, "{junk}").unwrap();
        writeln!(
            f,
            r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"text","text":"after big line"}}]}}}}"#
        )
        .unwrap();
    }
    bridge.tabs.lock().unwrap().insert(
        "abc123".into(),
        MockTab {
            id: "abc123".into(),
            title: "claude-work".into(),
            sub: "".into(),
            kind: "ai".into(),
            ai_status: "blocked".into(),
            group: "blue".into(),
            transcript: big_tx.to_string_lossy().into_owned(),
            lines: vec!["ok".into()],
        },
    );
    let mut missed = HashMap::new();
    let mut written_rosters = HashMap::new();
    let mut init_chats = HashSet::new();
    MirrorPoller::tick_once(
        &b_dyn,
        &chat,
        None,
        &mut missed,
        &mut written_rosters,
        &mut init_chats,
    );
    MirrorPoller::tick_once(
        &b_dyn,
        &chat,
        None,
        &mut missed,
        &mut written_rosters,
        &mut init_chats,
    );
    let cid = chat
        .mirrored_targets()
        .into_iter()
        .find(|(_, tid, _)| tid == "abc123")
        .unwrap()
        .0;

    let cmd_r = unix_req(
        &sock,
        format!("GET /api/chats/{cid}/commands HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {owner}\r\n\r\n")
            .as_bytes(),
    );
    assert_eq!(cmd_r.status, 200);
    let cmd_v: Value = serde_json::from_slice(&cmd_r.body).unwrap();
    assert_eq!(cmd_v["cli"], "claude");
    assert!(cmd_v["builtins"].as_array().is_some_and(|b| !b.is_empty()));
    assert!(cmd_v["skills"].is_array());

    // Blocked mirrored tab must reject phone sends with 409 (never press Enter on prompt)
    let hi_body = r#"{"text":"hi"}"#;
    let blk_send = unix_req(
        &sock,
        format!(
            "POST /api/chats/{cid}/send HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {owner}\r\nX-Tabit: 1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{hi_body}",
            hi_body.len()
        )
        .as_bytes(),
    );
    assert_eq!(blk_send.status, 409);

    // Group creation saves inside chats/_groups/<gid>
    let cid2 = chat
        .mirrored_targets()
        .into_iter()
        .find(|(_, tid, _)| tid == "tab-1")
        .unwrap()
        .0;
    let grp_body = serde_json::to_string(&json!({ "title": "team", "members": [cid, cid2] })).unwrap();
    let grp_r = unix_req(
        &sock,
        format!(
            "POST /api/chat-groups HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {owner}\r\nX-Tabit: 1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{grp_body}",
            grp_body.len()
        )
        .as_bytes(),
    );
    assert_eq!(grp_r.status, 200);
    let gid = serde_json::from_slice::<Value>(&grp_r.body).unwrap()["group"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(base.join("share/chats/_groups").join(&gid).join("meta.json").is_file());

    // Missing tab 6 ticks -> retired via rename, NOT remove_dir_all, and ignored by ChatStore::load
    bridge.tabs.lock().unwrap().clear();
    for _ in 0..6 {
        MirrorPoller::tick_once(
            &b_dyn,
            &chat,
            None,
            &mut missed,
            &mut written_rosters,
            &mut init_chats,
        );
    }
    let retired = base.join("share/chats").join(format!("{cid}.retired"));
    assert!(retired.is_dir());
    let reloaded = tabit_chat::manager::ChatStore::load(&base.join("share/chats"));
    assert!(!reloaded.chats.contains_key(&cid));
    assert!(reloaded.groups.contains_key(&gid));

    drop(srv);
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn an_empty_local_key_keeps_the_local_door_shut() {
    let base = temp_dir("nokey");
    let b_dyn: Arc<dyn TabitBridge> = MockBridge::new(base.clone());
    let chat = ChatService::new(Arc::clone(&b_dyn), base.join("s.sock"), "me@example.com".into());
    let router = Arc::new(AppRouter::new(Arc::clone(&b_dyn), Arc::clone(&chat)));
    let srv = TabitServer::start(
        router,
        ServerConfig { unix_sock: None, owner: "me@example.com".into(), local_bind: Some("127.0.0.1:0".into()), local_key: String::new() },
    )
    .unwrap();
    let port = srv.local_port.unwrap();
    for raw in [
        format!("GET /api/chats HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
        format!("GET /?key= HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
        format!("GET /api/chats HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nCookie: tabit_key=\r\n\r\n"),
    ] {
        assert_eq!(tcp_req(port, raw.as_bytes()).status, 403, "{raw}");
    }
    srv.stop();
    let _ = fs::remove_dir_all(&base);
}

/// The Tailscale app on a Mac cannot open the socket: Serve comes in at
/// 127.0.0.1, with a secret folder in front of every address.
#[test]
fn serve_gets_in_at_the_local_door_with_its_secret_only() {
    let base = temp_dir("servedoor");
    let b_dyn: Arc<dyn TabitBridge> = MockBridge::new(base.clone());
    let chat = ChatService::new(Arc::clone(&b_dyn), base.join("s.sock"), String::new());
    let router = Arc::new(AppRouter::new(Arc::clone(&b_dyn), Arc::clone(&chat)));
    let key = "k".repeat(40);
    let srv = TabitServer::start(
        router,
        ServerConfig { unix_sock: None, owner: String::new(), local_bind: Some("127.0.0.1:0".into()), local_key: key.clone() },
    )
    .unwrap();
    let port = srv.local_port.unwrap();
    let secret = "0123456789abcdef0123";
    // as Serve sends it: its own Host, who asks, and where it was asked
    let ask = |method: &str, target: &str, login: &str, more: &str, body: &str| {
        let raw = format!(
            "{method} {target} HTTP/1.1\r\nHost: mac.tail1.ts.net\r\nX-Forwarded-Host: mac.tail1.ts.net\r\nX-Forwarded-Proto: https\r\nTailscale-User-Login: {login}\r\n{more}Content-Length: {}\r\n\r\n{body}",
            body.len()
        );
        tcp_req(port, raw.as_bytes()).status
    };
    let status = format!("/serve-{secret}/api/status");
    assert_eq!(ask("GET", &status, "me@example.com", "", ""), 403, "the door is shut until it is opened");
    assert_eq!(srv.open_serve_door("short"), None);
    let door = srv.open_serve_door(secret).unwrap();
    assert_eq!(door, format!("http://127.0.0.1:{port}/serve-{secret}"));
    assert_eq!(ask("GET", &status, "me@example.com", "", ""), 403, "nobody owns it yet");
    srv.set_owner("me@example.com");
    assert_eq!(ask("GET", &status, "me@example.com", "", ""), 200);
    assert_eq!(ask("GET", &format!("{status}?x=1"), "me@example.com", "", ""), 200);
    // anybody else, and any program here that does not know the secret
    assert_eq!(ask("GET", &status, "you@example.com", "", ""), 403);
    for t in ["/api/status".to_string(), "/serve-/api/status".into(), format!("/serve-{}/api/status", "f".repeat(20)), format!("/serve-{secret}x/api/status"), format!("/serve-{secret}")] {
        assert_eq!(ask("GET", &t, "me@example.com", "", ""), 403, "{t}");
    }
    // a page of tabit's own may write, another site's may not
    let json = "X-Tabit: 1\r\nContent-Type: application/json\r\n";
    let send = format!("/serve-{secret}/api/tabs/tab-1/send");
    assert_eq!(ask("POST", &send, "me@example.com", &format!("{json}Origin: https://mac.tail1.ts.net\r\n"), r#"{"text":"hi"}"#), 200);
    assert_eq!(ask("POST", &send, "me@example.com", &format!("{json}Origin: https://evil.example\r\n"), r#"{"text":"hi"}"#), 403);
    // the link for this computer goes on as before
    let raw = format!("GET /api/status HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nCookie: tabit_key={key}\r\n\r\n");
    assert_eq!(tcp_req(port, raw.as_bytes()).status, 200);
    srv.stop();
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn unix_owner_can_be_set_once_remote_publishes() {
    let base = temp_dir("owner");
    let bridge = MockBridge::new(base.clone());
    let sock = base.join("remote.sock");
    let chat = ChatService::new(bridge.clone(), sock.clone(), String::new());
    let router = Arc::new(AppRouter::new(bridge.clone(), chat.clone()));
    let server = TabitServer::start(
        router,
        ServerConfig { unix_sock: Some(sock.clone()), owner: String::new(), local_bind: None, local_key: String::new() },
    )
    .unwrap();
    let get = |who: &str| {
        unix_req(&sock, format!("GET /api/status HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {who}\r\n\r\n").as_bytes()).status
    };
    // no owner yet: nobody, not even an empty login
    assert_eq!(get("a@x"), 403);
    assert_eq!(get(""), 403);
    server.set_owner("a@x");
    chat.set_owner("a@x");
    assert_eq!(get("a@x"), 200);
    assert_eq!(chat.owner(), "a@x");
    // another account: the old login is out
    server.set_owner("b@y");
    assert_eq!(get("a@x"), 403);
    assert_eq!(get("b@y"), 200);
    server.stop();
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn mirror_queue_tracks_claude_enqueue_dequeue_and_calm_clear() {
    let base = temp_dir("mqueue");
    let bridge = MockBridge::new(base.clone());
    let tx_file = base.join("tx-q.jsonl");
    fs::write(
        &tx_file,
        "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"hi\"}}\n",
    )
    .unwrap();
    {
        let mut tabs = bridge.tabs.lock().unwrap();
        let t1 = tabs.get_mut("tab-1").unwrap();
        t1.transcript = tx_file.to_string_lossy().into_owned();
        t1.ai_status = "working".to_string();
    }
    let chat = ChatService::new(bridge.clone(), base.join("q.sock"), "chris".into());
    let b_dyn: Arc<dyn TabitBridge> = bridge.clone();
    let mut missed = HashMap::new();
    let mut written_rosters = HashMap::new();
    let mut init_chats = HashSet::new();

    MirrorPoller::tick_once(&b_dyn, &chat, None, &mut missed, &mut written_rosters, &mut init_chats);
    let cid = chat.mirrored_targets()[0].0.clone();

    {
        let mut f = OpenOptions::new().append(true).open(&tx_file).unwrap();
        writeln!(f, r#"{{"type":"queue-operation","operation":"enqueue","content":"next task"}}"#).unwrap();
    }
    MirrorPoller::tick_once(&b_dyn, &chat, None, &mut missed, &mut written_rosters, &mut init_chats);
    let (_, view) = chat.handle_chats_api("GET", &[&cid], &json!({}));
    let q = view["queued"].as_array().unwrap();
    assert_eq!(q.len(), 1, "{view}");
    assert_eq!(q[0]["text"], "next task");
    assert_eq!(q[0]["key"].as_str().map(str::len), Some(12));
    assert!(q[0].get("held").is_none());

    {
        let mut f = OpenOptions::new().append(true).open(&tx_file).unwrap();
        writeln!(f, r#"{{"type":"queue-operation","operation":"dequeue"}}"#).unwrap();
    }
    MirrorPoller::tick_once(&b_dyn, &chat, None, &mut missed, &mut written_rosters, &mut init_chats);
    let (_, view) = chat.handle_chats_api("GET", &[&cid], &json!({}));
    assert!(view["queued"].as_array().unwrap().is_empty(), "{view}");

    // Second consecutive calm look clears stale queued lines even without a dequeue line
    {
        let mut f = OpenOptions::new().append(true).open(&tx_file).unwrap();
        writeln!(f, r#"{{"type":"queue-operation","operation":"enqueue","content":"second task"}}"#).unwrap();
    }
    MirrorPoller::tick_once(&b_dyn, &chat, None, &mut missed, &mut written_rosters, &mut init_chats);
    assert_eq!(chat.handle_chats_api("GET", &[&cid], &json!({})).1["queued"].as_array().unwrap().len(), 1);

    bridge.tabs.lock().unwrap().get_mut("tab-1").unwrap().ai_status = "idle".to_string();
    MirrorPoller::tick_once(&b_dyn, &chat, None, &mut missed, &mut written_rosters, &mut init_chats);
    assert_eq!(chat.handle_chats_api("GET", &[&cid], &json!({})).1["queued"].as_array().unwrap().len(), 1);
    MirrorPoller::tick_once(&b_dyn, &chat, None, &mut missed, &mut written_rosters, &mut init_chats);
    assert!(chat.handle_chats_api("GET", &[&cid], &json!({})).1["queued"].as_array().unwrap().is_empty());

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn working_mirrored_send_surfaces_in_sent_queue_until_confirmed_or_calm() {
    let base = temp_dir("sentq");
    let bridge = MockBridge::new(base.clone());
    let tx_file = base.join("tx-q2.jsonl");
    fs::write(
        &tx_file,
        "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"init\"}}\n",
    )
    .unwrap();
    {
        let mut tabs = bridge.tabs.lock().unwrap();
        let t1 = tabs.get_mut("tab-1").unwrap();
        t1.transcript = tx_file.to_string_lossy().into_owned();
        t1.ai_status = "working".to_string();
    }
    let chat = ChatService::new(bridge.clone(), base.join("sq.sock"), "chris".into());
    let b_dyn: Arc<dyn TabitBridge> = bridge.clone();
    let mut missed = HashMap::new();
    let mut written_rosters = HashMap::new();
    let mut init_chats = HashSet::new();

    MirrorPoller::tick_once(&b_dyn, &chat, None, &mut missed, &mut written_rosters, &mut init_chats);
    let cid = chat.mirrored_targets()[0].0.clone();

    let (code, _) = chat.handle_chats_api("POST", &[&cid, "send"], &json!({ "text": "mid-turn ping" }));
    assert_eq!(code, 200);
    let (_, view) = chat.handle_chats_api("GET", &[&cid], &json!({}));
    let q = view["queued"].as_array().unwrap();
    assert_eq!(q.len(), 1, "{view}");
    assert_eq!(q[0]["text"], "mid-turn ping");
    assert_eq!(q[0]["sent"], true);

    // If Claude also logs queue-operation enqueue, queued stays deduplicated (1 item).
    {
        let mut f = OpenOptions::new().append(true).open(&tx_file).unwrap();
        writeln!(f, r#"{{"type":"queue-operation","operation":"enqueue","content":"mid-turn ping"}}"#).unwrap();
    }
    MirrorPoller::tick_once(&b_dyn, &chat, None, &mut missed, &mut written_rosters, &mut init_chats);
    let (_, view) = chat.handle_chats_api("GET", &[&cid], &json!({}));
    assert_eq!(view["queued"].as_array().unwrap().len(), 1, "{view}");

    // When dequeued / confirmed, queued clears cleanly.
    {
        let mut f = OpenOptions::new().append(true).open(&tx_file).unwrap();
        writeln!(f, r#"{{"type":"queue-operation","operation":"dequeue"}}"#).unwrap();
    }
    MirrorPoller::tick_once(&b_dyn, &chat, None, &mut missed, &mut written_rosters, &mut init_chats);
    let (_, view) = chat.handle_chats_api("GET", &[&cid], &json!({}));
    assert!(view["queued"].as_array().unwrap().is_empty(), "{view}");

    // Second send clears after two calm polls even if transcript has not recorded it yet.
    let (code, _) = chat.handle_chats_api("POST", &[&cid, "send"], &json!({ "text": "another mid-turn" }));
    assert_eq!(code, 200);
    assert_eq!(chat.handle_chats_api("GET", &[&cid], &json!({})).1["queued"].as_array().unwrap().len(), 1);
    bridge.tabs.lock().unwrap().get_mut("tab-1").unwrap().ai_status = "idle".to_string();
    MirrorPoller::tick_once(&b_dyn, &chat, None, &mut missed, &mut written_rosters, &mut init_chats);
    assert_eq!(chat.handle_chats_api("GET", &[&cid], &json!({})).1["queued"].as_array().unwrap().len(), 1);
    MirrorPoller::tick_once(&b_dyn, &chat, None, &mut missed, &mut written_rosters, &mut init_chats);
    assert!(chat.handle_chats_api("GET", &[&cid], &json!({})).1["queued"].as_array().unwrap().is_empty());

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn the_status_stream_is_gzipped_and_each_event_arrives_at_once() {
    // Python `_GzipStream`: a sync flush per event, so the first one can
    // be read while the stream stays open
    let base = temp_dir("sse-gz");
    let bridge = MockBridge::new(base.clone());
    let sock = base.join("remote.sock");
    let owner = "me@example.com".to_string();
    let chat = ChatService::new(bridge.clone(), sock.clone(), owner.clone());
    let router = Arc::new(AppRouter::new(bridge.clone(), chat.clone()));
    let server = TabitServer::start(
        router,
        ServerConfig { unix_sock: Some(sock.clone()), owner: owner.clone(), local_bind: None, local_key: String::new() },
    )
    .unwrap();
    let mut s = UnixStream::connect(&sock).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let req = format!("GET /api/events HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {owner}\r\nAccept-Encoding: gzip\r\n\r\n");
    s.write_all(req.as_bytes()).unwrap();
    let mut reader = BufReader::new(s);
    let mut head = String::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        if line == "\r\n" || line.is_empty() {
            break;
        }
        head.push_str(&line.to_ascii_lowercase());
    }
    assert!(head.contains("content-encoding: gzip"), "{head}");
    assert!(head.contains("text/event-stream"), "{head}");
    // the 10-byte gzip header, then raw deflate up to a sync flush: no
    // gzip end is needed to read what came so far
    let mut gz_head = [0u8; 10];
    reader.read_exact(&mut gz_head).unwrap();
    assert_eq!(&gz_head[..3], &[0x1f, 0x8b, 8]);
    let mut inflate = flate2::Decompress::new(false);
    let mut got: Vec<u8> = Vec::with_capacity(1 << 16);
    let mut buf = [0u8; 256];
    while !got.windows(2).any(|w| w == b"\n\n") {
        let n = reader.read(&mut buf).unwrap();
        assert!(n > 0, "the stream ended before an event");
        inflate.decompress_vec(&buf[..n], &mut got, flate2::FlushDecompress::Sync).unwrap();
    }
    let text = String::from_utf8_lossy(&got);
    assert!(text.starts_with("event: status\ndata: {"), "{text}");
    drop(reader);
    server.stop();
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn a_taken_local_port_falls_back_to_a_free_one() {
    // Python `_local_start`: another program on the port does not stop
    // Remote; the link in Settings shows the port it got
    let base = temp_dir("port");
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let busy = taken.local_addr().unwrap().port();
    let b_dyn: Arc<dyn TabitBridge> = MockBridge::new(base.clone());
    let chat = ChatService::new(Arc::clone(&b_dyn), base.join("s.sock"), String::new());
    let router = Arc::new(AppRouter::new(Arc::clone(&b_dyn), Arc::clone(&chat)));
    let srv = TabitServer::start(
        router,
        ServerConfig { unix_sock: None, owner: String::new(), local_bind: Some(format!("127.0.0.1:{busy}")), local_key: "k".repeat(40) },
    )
    .expect("a taken port is no reason to fail");
    let port = srv.local_port.unwrap();
    assert_ne!(port, busy);
    let raw = format!("GET /api/status HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nCookie: tabit_key={}\r\n\r\n", "k".repeat(40));
    assert_eq!(tcp_req(port, raw.as_bytes()).status, 200);
    drop(taken);
    srv.stop();
    let _ = fs::remove_dir_all(&base);
}

/// The page is kept by the browser and asked about (304), an unchanged poll
/// has no body (204), no request waits for a listener that sleeps, and the
/// server stops at once.
#[test]
fn a_page_or_poll_that_did_not_change_is_not_sent_again() {
    let base = temp_dir("same");
    let bridge = MockBridge::new(base.clone());
    let page = bridge.share_dir().join("chat.html");
    fs::write(&page, format!("<html>{}</html>", "tabit chat ".repeat(50))).unwrap();
    let sock = base.join("remote.sock");
    let owner = "chris@example.ts.net".to_string();
    let chat = ChatService::new(bridge.clone(), sock.clone(), owner.clone());
    let server = TabitServer::start(
        Arc::new(AppRouter::new(bridge.clone(), chat)),
        ServerConfig { unix_sock: Some(sock.clone()), owner: owner.clone(), local_bind: None, local_key: String::new() },
    )
    .unwrap();
    let get = |path: &str, more: &str| {
        unix_req(&sock, format!("GET {path} HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {owner}\r\n{more}\r\n").as_bytes())
    };

    let first = get("/", "Accept-Encoding: gzip\r\n");
    assert_eq!(first.status, 200);
    assert_eq!(first.headers["cache-control"], "no-cache");
    assert!(String::from_utf8_lossy(&first.body).contains("tabit chat"));
    let plain = get("/", "");
    assert_eq!((plain.status, &plain.body), (200, &first.body));
    let etag = first.headers["etag"].clone();
    let again = get("/", &format!("If-None-Match: {etag}\r\nAccept-Encoding: gzip\r\n"));
    assert_eq!((again.status, again.body.len()), (304, 0));
    assert!(again.headers.contains_key("content-security-policy"));
    // an update shows on the next load
    fs::write(&page, "<html>a newer page</html>").unwrap();
    let new = get("/", &format!("If-None-Match: {etag}\r\nAccept-Encoding: gzip\r\n"));
    assert_eq!(new.status, 200);
    assert!(String::from_utf8_lossy(&new.body).contains("a newer page"));

    let one = get("/api/planner", "X-Have: -\r\n");
    assert_eq!(one.status, 200);
    let hash = one.headers["x-hash"].clone();
    let two = get("/api/planner", &format!("X-Have: {hash}\r\n"));
    assert_eq!((two.status, two.body.len(), two.headers["x-hash"].clone()), (204, 0, hash));
    // a page that does not ask gets the whole answer, as before
    let old = get("/api/planner", "");
    assert_eq!((old.status, &old.body), (200, &one.body));
    assert!(!old.headers.contains_key("x-hash"));
    // an error is never "the same"
    let gone = get("/api/chats/none", "X-Have: -\r\n");
    assert_eq!(gone.status, 404);

    let t = std::time::Instant::now();
    for _ in 0..40 {
        assert_eq!(get("/api/nothing", "").status, 404);
    }
    // 40 requests took 1 s and more when each one could wait up to 50 ms
    assert!(t.elapsed() < Duration::from_millis(700), "{:?}", t.elapsed());
    let t = std::time::Instant::now();
    server.stop();
    assert!(t.elapsed() < Duration::from_millis(500), "{:?}", t.elapsed());
}

/// A phone on a slow line: the request comes some time after the connection.
#[test]
fn a_client_that_is_slow_to_speak_is_waited_for() {
    let base = std::env::temp_dir().join(format!("tabit-slow-{}", std::process::id()));
    fs::create_dir_all(&base).unwrap();
    let sock = base.join("s.sock");
    let bridge = MockBridge::new(base.clone());
    let chat = ChatService::new(bridge.clone(), sock.clone(), "chris".into());
    let router = Arc::new(AppRouter::new(bridge, chat));
    let cfg = ServerConfig {
        unix_sock: Some(sock.clone()),
        owner: "chris".into(),
        local_bind: Some("127.0.0.1:0".into()),
        local_key: "k".into(),
    };
    let srv = TabitServer::start(router, cfg).unwrap();
    let port = srv.local_port.unwrap();
    let pause = || std::thread::sleep(Duration::from_millis(300));
    let mut said = String::new();
    let mut c = UnixStream::connect(&sock).unwrap();
    c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    pause();
    c.write_all(b"GET /api/status HTTP/1.1\r\nHost: tabit\r\n").unwrap();
    pause();
    c.write_all(b"Tailscale-User-Login: chris\r\nConnection: close\r\n\r\n").unwrap();
    c.read_to_string(&mut said).unwrap();
    assert!(said.starts_with("HTTP/1.1 200"), "{said}");
    let mut said = String::new();
    let mut c = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    pause();
    c.write_all(format!("GET /api/status HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nCookie: tabit_key=k\r\nConnection: close\r\n\r\n").as_bytes()).unwrap();
    c.read_to_string(&mut said).unwrap();
    assert!(said.starts_with("HTTP/1.1 200"), "{said}");
    srv.stop();
    let _ = fs::remove_dir_all(&base);
}
