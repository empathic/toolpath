//! How long a watcher's poll takes on a large composer: idle, while the
//! last bubble streams, and while bubbles are appended. Ignored by default;
//! run it in release:
//!
//! ```sh
//! cargo test --release -p toolpath-cursor --test watcher_bench -- --ignored --nocapture
//! ```
//!
//! `TOOLPATH_BENCH_BUBBLES` sets the size (default 6000 bubbles of about
//! 2 KB: a user message, an answer and a finished shell call in turn). It
//! prints the minimum, median and mean of each kind of poll; on a busy
//! machine the minimum is the figure to compare.

use std::time::Instant;

use rusqlite::{Connection, params};
use serde_json::{Value, json};
use toolpath_convo::ConversationProvider;
use toolpath_cursor::{ConversationWatcher, CursorConvo, PathResolver};

fn bubble(i: usize, extra: &str) -> (String, Value) {
    let body = "lorem ipsum dolor sit amet ".repeat(80);
    let id = format!("b{i:06}");
    let at = format!(
        "2026-06-01T00:{:02}:{:02}.{:03}Z",
        (i / 60000) % 60,
        (i / 1000) % 60,
        i % 1000
    );
    let v = match i % 3 {
        0 => {
            json!({"_v": 3, "type": 1, "bubbleId": id, "createdAt": at, "text": format!("{body}{extra}")})
        }
        1 => {
            json!({"_v": 3, "type": 2, "bubbleId": id, "createdAt": at, "text": format!("{body}{extra}"),
            "modelInfo": {"modelName": "m"}})
        }
        _ => {
            json!({"_v": 3, "type": 2, "bubbleId": id, "createdAt": at, "text": "", "capabilityType": 15,
            "toolFormerData": {"tool": 15, "toolIndex": 0, "modelCallId": "", "toolCallId": format!("call{i}"),
                "status": "completed", "name": "run_terminal_command_v2", "params": "{\"command\":\"cargo build\"}",
                "result": json!({"output": format!("{body}{extra}"), "exitCode": 0}).to_string()}})
        }
    };
    (id, v)
}

fn kind(i: usize) -> u32 {
    if i.is_multiple_of(3) { 1 } else { 2 }
}

fn stats(name: &str, v: &mut [f64]) {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let mean = v.iter().sum::<f64>() / v.len() as f64;
    println!(
        "  {name:<15} min {:.3} median {:.3} mean {:.3} ms",
        v[0] * 1e3,
        v[v.len() / 2] * 1e3,
        mean * 1e3
    );
}

#[test]
#[ignore = "a benchmark: run with --ignored in release"]
fn poll_cost_on_a_large_composer() {
    let n: usize = std::env::var("TOOLPATH_BENCH_BUBBLES")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(6000);
    let dir = tempfile::tempdir().unwrap();
    let user_data = dir.path().join("UserData");
    let global = user_data.join("User/globalStorage");
    std::fs::create_dir_all(&global).unwrap();
    let conn = Connection::open(global.join("state.vscdb")).unwrap();
    conn.execute_batch(
        "PRAGMA journal_mode=WAL;
         CREATE TABLE ItemTable (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB);
         CREATE TABLE cursorDiskKV (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB);",
    )
    .unwrap();
    let head = json!({"type": "head", "composerId": "c1", "name": "T", "createdAt": 1000,
        "lastUpdatedAt": 1000, "unifiedMode": "agent",
        "workspaceIdentifier": {"id": "ws", "uri": {"$mid": 1, "fsPath": "/p", "path": "/p", "scheme": "file"}}});
    conn.execute(
        "INSERT INTO ItemTable VALUES ('composer.composerHeaders', ?1)",
        params![json!({"allComposers": [head]}).to_string()],
    )
    .unwrap();
    let kv = |k: &str, v: &str| {
        conn.execute("INSERT INTO cursorDiskKV VALUES (?1, ?2)", params![k, v])
            .unwrap();
    };
    let header = |listed: &[Value], updated: i64| {
        json!({"_v": 16, "composerId": "c1", "name": "T", "createdAt": 1000, "lastUpdatedAt": updated,
            "isAgentic": true, "unifiedMode": "agent", "modelConfig": {"modelName": "default"},
            "fullConversationHeadersOnly": listed})
        .to_string()
    };
    let mut listed = Vec::new();
    for i in 0..n {
        let (id, v) = bubble(i, "");
        kv(&format!("bubbleId:c1:{id}"), &v.to_string());
        listed.push(json!({"bubbleId": id, "type": kind(i)}));
    }
    kv("composerData:c1", &header(&listed, 1));
    let convo = || {
        CursorConvo::with_resolver(
            PathResolver::new()
                .with_home(dir.path())
                .with_user_data_dir(&user_data),
        )
    };

    let mut w = ConversationWatcher::new(convo(), "c1");
    let t = Instant::now();
    let first = w.poll().unwrap().len();
    let first_t = t.elapsed().as_secs_f64();
    let t = Instant::now();
    convo().load_conversation("", "c1").unwrap();
    let whole_t = t.elapsed().as_secs_f64();

    let mut idle = Vec::new();
    for _ in 0..20 {
        let t = Instant::now();
        assert!(w.poll().unwrap().is_empty());
        idle.push(t.elapsed().as_secs_f64());
    }
    // The last answer grows, 50 times.
    let last = (0..n).rev().find(|i| i % 3 == 1).unwrap();
    let mut stream = Vec::new();
    for k in 0..50 {
        let (id, v) = bubble(last, &"x".repeat(k + 1));
        kv(&format!("bubbleId:c1:{id}"), &v.to_string());
        let t = Instant::now();
        assert!(!w.poll().unwrap().is_empty());
        stream.push(t.elapsed().as_secs_f64());
    }
    // A bubble appended and listed, 50 times.
    let mut append = Vec::new();
    for k in 0..50 {
        let (id, v) = bubble(n + k, "");
        kv(&format!("bubbleId:c1:{id}"), &v.to_string());
        listed.push(json!({"bubbleId": id, "type": kind(n + k)}));
        kv("composerData:c1", &header(&listed, 2 + k as i64));
        let t = Instant::now();
        assert!(!w.poll().unwrap().is_empty());
        append.push(t.elapsed().as_secs_f64());
    }

    println!(
        "{n} bubbles: first poll {first} turns {:.1} ms; whole read {:.1} ms",
        first_t * 1e3,
        whole_t * 1e3
    );
    stats("idle poll", &mut idle);
    stats("streaming poll", &mut stream);
    stats("append poll", &mut append);
    // What the watcher sent is what a whole read gives.
    let mut consumer = ConversationWatcher::new(convo(), "c1");
    let sent: Vec<Value> = consumer
        .poll()
        .unwrap()
        .iter()
        .filter_map(|e| e.as_turn())
        .map(|t| serde_json::to_value(t).unwrap())
        .collect();
    let whole: Vec<Value> = convo()
        .load_conversation("", "c1")
        .unwrap()
        .turns()
        .map(|t| serde_json::to_value(t).unwrap())
        .collect();
    assert_eq!(sent, whole);
}
