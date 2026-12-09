//! How long a watcher's poll takes on a large session, in each schema:
//! idle, while the last part streams, and while parts are appended.
//! Ignored by default; run it in release:
//!
//! ```sh
//! cargo test --release -p toolpath-opencode --test watcher_bench -- --ignored --nocapture
//! ```
//!
//! `TOOLPATH_BENCH_MESSAGES` and `TOOLPATH_BENCH_PARTS` set the size
//! (default 2000 messages of 25 parts, 50,000 parts of about 400 bytes,
//! user and assistant messages in turn). It prints the minimum, median and
//! mean of each kind of poll; on a busy machine the minimum is the figure
//! to compare.

use std::time::Instant;

use rusqlite::{Connection, params};
use serde_json::json;
use toolpath_convo::{ConversationProvider, Turn};
use toolpath_opencode::{ConversationWatcher, OpencodeConvo, PathResolver};

/// The older tables as opencode creates them, indexes included.
const OLDER: &str = "
CREATE TABLE session (
  id text PRIMARY KEY, project_id text NOT NULL, parent_id text,
  slug text NOT NULL, directory text NOT NULL, title text NOT NULL,
  version text NOT NULL, share_url text,
  summary_additions integer, summary_deletions integer,
  summary_files integer, summary_diffs text, revert text, permission text,
  time_created integer NOT NULL, time_updated integer NOT NULL,
  time_compacting integer, time_archived integer, workspace_id text
);
CREATE TABLE message (
  id text PRIMARY KEY, session_id text NOT NULL,
  time_created integer NOT NULL, time_updated integer NOT NULL,
  data text NOT NULL
);
CREATE INDEX message_session_time_created_id_idx ON message (session_id, time_created, id);
CREATE TABLE part (
  id text PRIMARY KEY, message_id text NOT NULL, session_id text NOT NULL,
  time_created integer NOT NULL, time_updated integer NOT NULL,
  data text NOT NULL
);
CREATE INDEX part_message_id_id_idx ON part (message_id, id);
CREATE INDEX part_session_idx ON part (session_id);
INSERT INTO session (id, project_id, slug, directory, title, version, time_created, time_updated)
  VALUES ('ses_1', 'proj', 'demo', '/work/demo', 'Demo', '1.4.0', 1, 1);
";

/// The current schema, as opencode's migrations leave a fresh store.
const CURRENT: &str = include_str!("fixtures/current_schema.sql");

fn body(extra: &str) -> String {
    format!("{}{extra}", "lorem ipsum dolor sit amet ".repeat(15))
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

fn size() -> (usize, usize) {
    let get = |k: &str, d: usize| {
        std::env::var(k)
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(d)
    };
    (
        get("TOOLPATH_BENCH_MESSAGES", 2000),
        get("TOOLPATH_BENCH_PARTS", 25),
    )
}

/// One schema's writes, for [`run`].
trait Store {
    fn convo(&self) -> OpencodeConvo;
    fn session(&self) -> &'static str;
    /// Write part `j` of message `i` (an upsert) at `at`.
    fn part(&self, i: usize, j: usize, at: i64, extra: &str);
}

fn run(name: &str, store: &impl Store, messages: usize, parts: usize) {
    let mut w = ConversationWatcher::new(store.convo(), store.session().into());
    let t = Instant::now();
    let first = w.poll().unwrap().len();
    let first_t = t.elapsed().as_secs_f64();
    let t = Instant::now();
    store
        .convo()
        .load_conversation("", store.session())
        .unwrap();
    let whole_t = t.elapsed().as_secs_f64();

    let mut idle = Vec::new();
    for _ in 0..50 {
        let t = Instant::now();
        assert!(w.poll().unwrap().is_empty());
        idle.push(t.elapsed().as_secs_f64());
    }
    // The last part of the last (assistant) message grows, 50 times.
    let last = messages - 1;
    let mut stream = Vec::new();
    for k in 0..50 {
        store.part(last, parts - 1, 10_000_000 + k as i64, &"x".repeat(k + 1));
        let t = Instant::now();
        assert!(!w.poll().unwrap().is_empty());
        stream.push(t.elapsed().as_secs_f64());
    }
    // A part appended to the last message, 50 times.
    let mut append = Vec::new();
    for k in 0..50 {
        store.part(last, parts + k, 20_000_000 + k as i64, "");
        let t = Instant::now();
        assert!(!w.poll().unwrap().is_empty());
        append.push(t.elapsed().as_secs_f64());
    }

    println!(
        "{name}: {messages} messages x {parts} parts: first poll {first} events {:.1} ms; whole read {:.1} ms",
        first_t * 1e3,
        whole_t * 1e3
    );
    stats("idle poll", &mut idle);
    stats("streaming poll", &mut stream);
    stats("append poll", &mut append);
    // What a fresh watcher sends is what a whole read gives.
    let json = |t: &Turn| serde_json::to_value(t).unwrap();
    let sent: Vec<_> = ConversationWatcher::new(store.convo(), store.session().into())
        .poll()
        .unwrap()
        .iter()
        .filter_map(|e| e.as_turn())
        .map(json)
        .collect();
    let whole: Vec<_> = store
        .convo()
        .load_conversation("", store.session())
        .unwrap()
        .turns()
        .map(json)
        .collect();
    assert_eq!(sent, whole);
}

struct Db {
    dir: tempfile::TempDir,
    conn: Connection,
}

impl Db {
    fn new(ddl: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("opencode");
        std::fs::create_dir_all(&data).unwrap();
        let conn = Connection::open(data.join("opencode.db")).unwrap();
        conn.execute_batch("PRAGMA journal_mode=WAL;").unwrap();
        conn.execute_batch(ddl).unwrap();
        Self { dir, conn }
    }

    fn convo(&self) -> OpencodeConvo {
        OpencodeConvo::with_resolver(
            PathResolver::new()
                .with_home(self.dir.path())
                .with_data_dir(self.dir.path().join("opencode")),
        )
    }
}

struct Older(Db);

impl Older {
    fn new(messages: usize, parts: usize) -> Self {
        let s = Self(Db::new(OLDER));
        let tx = s.0.conn.unchecked_transaction().unwrap();
        for i in 0..messages {
            let at = 1000 + 100 * i as i64;
            let data = if i % 2 == 0 {
                json!({"role": "user", "time": {"created": at}, "agent": "build",
                    "model": {"providerID": "p", "modelID": "m"}})
            } else {
                json!({"parentID": format!("msg_{:06}", i - 1), "role": "assistant", "mode": "build",
                    "agent": "build", "path": {"cwd": "/work/demo", "root": "/work/demo"}, "cost": 0.0,
                    "tokens": {"input": 0, "output": 0, "reasoning": 0, "cache": {"read": 0, "write": 0}},
                    "modelID": "m", "providerID": "p", "time": {"created": at}})
            };
            s.0.conn
                .execute(
                    "INSERT INTO message VALUES (?1, 'ses_1', ?2, ?2, ?3)",
                    params![format!("msg_{i:06}"), at, data.to_string()],
                )
                .unwrap();
            for j in 0..parts {
                s.part(i, j, at + j as i64, "");
            }
        }
        tx.commit().unwrap();
        s
    }
}

impl Store for Older {
    fn convo(&self) -> OpencodeConvo {
        self.0.convo()
    }

    fn session(&self) -> &'static str {
        "ses_1"
    }

    fn part(&self, i: usize, j: usize, at: i64, extra: &str) {
        let created = 1000 + 100 * i as i64 + j as i64;
        self.0
            .conn
            .execute(
                "INSERT INTO part VALUES (?1, ?2, 'ses_1', ?3, ?4, ?5)
                 ON CONFLICT(id) DO UPDATE SET data = excluded.data, time_updated = excluded.time_updated",
                params![
                    format!("prt_{i:06}_{j:04}"),
                    format!("msg_{i:06}"),
                    created,
                    at,
                    json!({"type": "text", "text": body(extra)}).to_string()
                ],
            )
            .unwrap();
    }
}

struct Current(Db);

impl Current {
    fn new(messages: usize, parts: usize) -> Self {
        let s = Self(Db::new(CURRENT));
        s.0.conn
            .execute_batch(
                "INSERT INTO project (id, worktree, time_created, time_updated, sandboxes)
                   VALUES ('proj', '/work/demo', 900, 900, '[]');
                 INSERT INTO session_v2 (id, project_id, slug, directory, title, version, time_created, time_updated)
                   VALUES ('ses_v2', 'proj', 'demo', '/work/demo', 'Demo', '2.0.0', 1000, 1000);",
            )
            .unwrap();
        let tx = s.0.conn.unchecked_transaction().unwrap();
        for i in 0..messages {
            let at = 1000 + 100 * i as i64;
            let (kind, data) = if i % 2 == 0 {
                (
                    "user",
                    json!({"text": "hi", "files": [], "agents": [], "skills": [], "time": {"created": at}}),
                )
            } else {
                (
                    "assistant",
                    json!({"agent": "build", "model": {"id": "m", "providerID": "p"}, "content": [],
                        "time": {"created": at}}),
                )
            };
            s.0.conn
                .execute(
                    "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data)
                     VALUES (?1, 'ses_v2', ?2, ?3, ?4, ?4, ?5)",
                    params![format!("msg_{i:06}"), kind, i as i64, at, data.to_string()],
                )
                .unwrap();
            for j in 0..parts {
                s.part(i, j, at + j as i64, "");
            }
        }
        tx.commit().unwrap();
        s
    }
}

impl Store for Current {
    fn convo(&self) -> OpencodeConvo {
        self.0.convo()
    }

    fn session(&self) -> &'static str {
        "ses_v2"
    }

    fn part(&self, i: usize, j: usize, at: i64, extra: &str) {
        self.0
            .conn
            .execute(
                "INSERT INTO session_part (message_id, session_id, ordinal, type, time_created, time_updated, data)
                 VALUES (?1, 'ses_v2', ?2, 'text', ?3, ?3, ?4)
                 ON CONFLICT(message_id, ordinal) DO UPDATE SET data = excluded.data, time_updated = excluded.time_updated",
                params![
                    format!("msg_{i:06}"),
                    j as i64,
                    at,
                    json!({"type": "text", "text": body(extra)}).to_string()
                ],
            )
            .unwrap();
    }
}

#[test]
#[ignore = "a benchmark: run with --ignored in release"]
fn poll_cost_on_a_large_session() {
    let (messages, parts) = size();
    run(
        "older schema",
        &Older::new(messages, parts),
        messages,
        parts,
    );
    run(
        "current schema",
        &Current::new(messages, parts),
        messages,
        parts,
    );
}
