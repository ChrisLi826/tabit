//! The New chat form's Conversation list (Python `_ai_folder_sessions`):
//! a folder's past conversations that no tab holds, newest first.

use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tabit_server::sessions::{
    agy_rows, claude_session_title, folder_sessions, held_session_ids, SessionRoots,
};

const A: &str = "11111111-1111-4111-8111-111111111111";
const B: &str = "22222222-2222-4222-8222-222222222222";
const C: &str = "33333333-3333-4333-8333-333333333333";

fn temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("tabit-fsess-{label}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    fs::canonicalize(&dir).unwrap()
}

fn roots(base: &Path) -> SessionRoots {
    SessionRoots {
        claude_projects: base.join("claude/projects"),
        codex_sessions: base.join("codex/sessions"),
        grok_sessions: base.join("grok/sessions"),
        agy_dir: base.join("agy"),
    }
}

/// Write a file and set its mtime `age` seconds back.
fn write_aged(path: &Path, body: &str, age: u64) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
    let f = fs::File::options().write(true).open(path).unwrap();
    f.set_modified(SystemTime::now() - Duration::from_secs(age)).unwrap();
}

fn ids(rows: &[Value]) -> Vec<&str> {
    rows.iter().map(|r| r["id"].as_str().unwrap()).collect()
}

fn user(text: &str) -> String {
    json!({ "type": "user", "message": { "role": "user", "content": text } }).to_string()
}

#[test]
fn claude_lists_titled_sessions_newest_first_and_skips_held_ones() {
    let base = temp_dir("claude");
    let work = base.join("my work");
    fs::create_dir_all(&work).unwrap();
    let r = roots(&base);
    let slug: String = work.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let dir = r.claude_projects.join(slug);
    write_aged(&dir.join(format!("{A}.jsonl")), &user("fix   the\nbuild"), 30);
    let renamed = [user("first"), json!({ "type": "custom-title", "customTitle": "Renamed one" }).to_string()].join("\n");
    write_aged(&dir.join(format!("{B}.jsonl")), &renamed, 10);
    // headless (SDK) and untitled ones are left out, and so is a non-id file
    write_aged(&dir.join(format!("{C}.jsonl")), r#"{"entrypoint":"sdk-py","type":"user"}"#, 5);
    write_aged(&dir.join("notes.jsonl"), &user("x"), 1);

    let rows = folder_sessions(&r, "claude", &work, &HashSet::new());
    assert_eq!(ids(&rows), [B, A]);
    assert_eq!(rows[0]["title"], "Renamed one");
    assert_eq!(rows[1]["title"], "fix the build");
    assert!(rows[0]["ts"].as_f64().unwrap() > rows[1]["ts"].as_f64().unwrap());

    let held: HashSet<String> = [B.to_string()].into();
    assert_eq!(ids(&folder_sessions(&r, "claude", &work, &held)), [A]);
    assert!(folder_sessions(&r, "nope", &work, &HashSet::new()).is_empty());
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn claude_titles_skip_commands_tool_results_and_meta_lines() {
    let base = temp_dir("title");
    let p = base.join("t.jsonl");
    let lines = [
        json!({ "type": "user", "isMeta": true, "message": { "content": "hook text" } }).to_string(),
        user("<command-name>/clear</command-name>"),
        json!({ "type": "user", "message": { "content": [{ "type": "tool_result", "content": "x" }] } }).to_string(),
        json!({ "type": "user", "message": { "content": [{ "type": "text", "text": "real prompt" }] } }).to_string(),
    ];
    fs::write(&p, lines.join("\n")).unwrap();
    assert_eq!(claude_session_title(&p).as_deref(), Some("real prompt"));
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn codex_and_grok_list_the_folders_conversations() {
    let base = temp_dir("cg");
    let work = base.join("w");
    fs::create_dir_all(&work).unwrap();
    let r = roots(&base);
    let meta = |id: &str, cwd: &Path| {
        json!({ "type": "session_meta", "payload": { "id": id, "cwd": cwd.to_string_lossy() } }).to_string()
    };
    let typed = |t: &str| {
        json!({ "type": "event_msg", "payload": { "type": "item_completed",
            "item": { "type": "UserMessage", "id": "u1", "content": [{ "type": "text", "text": t }] } } })
        .to_string()
    };
    let day = r.codex_sessions.join("2026/12/13");
    write_aged(&day.join("rollout-a.jsonl"), &[meta(A, &work), typed("codex one")].join("\n"), 20);
    write_aged(&day.join("rollout-b.jsonl"), &[meta(B, &base), typed("other folder")].join("\n"), 10);
    write_aged(&day.join("rollout-c.jsonl"), &[meta(C, &work), typed("codex newer")].join("\n"), 5);
    let rows = folder_sessions(&r, "codex", &work, &HashSet::new());
    assert_eq!(ids(&rows), [C, A], "{rows:?}");
    assert_eq!(rows[0]["title"], "codex newer");
    let held: HashSet<String> = [C.to_string()].into();
    assert_eq!(ids(&folder_sessions(&r, "codex", &work, &held)), [A]);

    // grok: ~/.grok/sessions/<quoted folder>/<id>/updates.jsonl
    let quoted: String = work
        .to_string_lossy()
        .bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"_.-~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect();
    let gline = json!({ "method": "session/update", "params": { "update": {
        "sessionUpdate": "user_message_chunk", "content": { "type": "text", "text": "grok hello" } } } })
    .to_string();
    write_aged(&r.grok_sessions.join(&quoted).join(A).join("updates.jsonl"), &gline, 3);
    let g = folder_sessions(&r, "grok", &work, &HashSet::new());
    assert_eq!(ids(&g), [A], "{g:?}");
    assert_eq!(g[0]["title"], "grok hello");
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn agy_rows_match_the_folder_by_its_file_uri() {
    let work = Path::new("/tmp/a b");
    let rows = vec![
        json!({ "conversation_id": A, "title": "", "preview": "  agy   first ", "workspace_uris": "[\"file:///tmp/a%20b\"]", "last_modified_time": "2026-12-13 10:00:00" }),
        json!({ "conversation_id": B, "title": "elsewhere", "preview": "", "workspace_uris": "[\"file:///other\"]", "last_modified_time": "2026-12-13 09:00:00" }),
        json!({ "conversation_id": "not-an-id", "title": "bad", "preview": "", "workspace_uris": "[\"file:///tmp/a b\"]", "last_modified_time": "" }),
    ];
    let got = agy_rows(&rows, work, 20);
    assert_eq!(got, vec![json!({ "id": A, "title": "agy first", "ts": 1_797_156_000.0 })]);
}

#[test]
fn held_ids_come_from_tab_commands_and_hook_files() {
    let base = temp_dir("held");
    let hooks = base.join("hooks");
    fs::create_dir_all(&hooks).unwrap();
    fs::write(hooks.join("ai-claude-x"), format!("idle\n/h/.claude/projects/-w/{A}.jsonl\n")).unwrap();
    fs::write(hooks.join("ai-grok-y"), format!("idle\n/h/.grok/sessions/%2Fw/{B}/updates.jsonl\n")).unwrap();
    fs::write(hooks.join("ai-codex-z"), "idle\n\n").unwrap();
    fs::write(hooks.join("ai-codex-z.codex"), format!("old 44444444-4444-4444-8444-444444444444\nnew {C}\n")).unwrap();
    fs::write(hooks.join("ai-claude-x.usage"), "{}").unwrap();
    // only the open tabs' keys count: a closed tab's hook file stays behind
    fs::write(hooks.join("closed-tab"), "idle\n/h/.claude/projects/-w/66666666-6666-4666-8666-666666666666.jsonl\n").unwrap();
    let keys: Vec<String> = ["ai-claude-x", "ai-codex-z", "ai-grok-y", "../escape"].iter().map(|s| s.to_string()).collect();
    let argv = vec!["claude".to_string(), "--resume".to_string(), "55555555-5555-4555-8555-555555555555".to_string()];
    let got = held_session_ids(&[argv], &hooks, &keys);
    let want: HashSet<String> =
        [A, B, C, "55555555-5555-4555-8555-555555555555"].iter().map(|s| s.to_string()).collect();
    assert_eq!(got, want);
    let _ = fs::remove_dir_all(&base);
}
