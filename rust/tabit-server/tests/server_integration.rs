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
    s.write_all(raw).unwrap();
    s.flush().unwrap();
    read_http_response(&mut s)
}

fn tcp_req(port: u16, raw: &[u8]) -> HttpResp {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s.write_all(raw).unwrap();
    s.flush().unwrap();
    read_http_response(&mut s)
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
        .is_some_and(|c| c.contains("tabit_local=secret-local-key")));

    let authed = tcp_req(
        port,
        format!(
            "GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nCookie: tabit_local=secret-local-key\r\n\r\n"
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
            "POST /api/tabs/tab-1/send HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nCookie: tabit_local=secret-local-key\r\nX-Tabit: 1\r\nOrigin: https://evil.test\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{b_hi}",
            b_hi.len()
        )
        .as_bytes(),
    );
    assert_eq!(bad_origin.status, 403);

    let b_hello = r#"{"text":"hello"}"#;
    let good_send = tcp_req(
        port,
        format!(
            "POST /api/tabs/tab-1/send HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nCookie: tabit_local=secret-local-key\r\nX-Tabit: 1\r\nOrigin: http://127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{b_hello}",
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
    assert!(f_ok
        .headers
        .get("content-security-policy")
        .is_some_and(|v| v.contains("sandbox; default-src 'none'")));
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

    let mk_chat2 = serde_json::to_string(&json!({
        "title": "Worker2",
        "tab": { "id": "tab-1", "title": "claude" }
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
        assert!(out_list.status.success());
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
