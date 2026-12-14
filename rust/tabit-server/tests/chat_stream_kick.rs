//! A chat stream pushed out by newer ones just ends, as in Python: no
//! "retry: 30000", so the page is back within seconds, not half a minute.

use serde_json::json;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tabit_server::bridge::mock::MockBridge;
use tabit_server::http::REMOTE_MAX_STREAMS;
use tabit_server::{AppRouter, ChatService, ServerConfig, TabitBridge, TabitServer};

#[test]
fn a_chat_stream_pushed_out_ends_without_a_long_retry() {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let base = std::env::temp_dir().join(format!("tabit-kick-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&base).unwrap();
    let bridge = MockBridge::new(base.clone());
    let b: Arc<dyn TabitBridge> = bridge.clone();
    let sock = base.join("remote.sock");
    let owner = "me@example.ts.net".to_string();
    let chat = ChatService::new(Arc::clone(&b), sock.clone(), owner.clone());
    let (_, made) = chat.handle_chats_api("POST", &[], &json!({ "cwd": base.display().to_string() }));
    let cid = made["chat"]["id"].as_str().unwrap().to_string();
    let router = Arc::new(AppRouter::new(Arc::clone(&b), chat.clone()));
    let _server = TabitServer::start(
        router,
        ServerConfig { unix_sock: Some(sock.clone()), owner: owner.clone(), local_bind: None, local_key: String::new() },
    )
    .unwrap();

    let open = || {
        let mut s = UnixStream::connect(&sock).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
        let req = format!("GET /api/chats/{cid}/events HTTP/1.1\r\nHost: tabit\r\nTailscale-User-Login: {owner}\r\n\r\n");
        s.write_all(req.as_bytes()).unwrap();
        s
    };
    let mut first = open();
    std::thread::sleep(Duration::from_millis(300));
    let others: Vec<UnixStream> = (0..REMOTE_MAX_STREAMS).map(|_| open()).collect();

    let start = Instant::now();
    let mut got = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match first.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => got.extend_from_slice(&buf[..n]),
            Err(e) => panic!("the first stream did not end: {e}"),
        }
        assert!(start.elapsed() < Duration::from_secs(8), "the first stream did not end");
    }
    let text = String::from_utf8_lossy(&got);
    assert!(text.contains("event: chat"), "{text}");
    assert!(!text.contains("retry:"), "{text}");
    drop(others);
    let _ = fs::remove_dir_all(&base);
}
