//! The watcher agrees with a whole read at every step.
//!
//! A session is written row by row the way opencode writes it: messages
//! inserted then updated, parts inserted then updated in place (a tool
//! part `pending` → `running` → `completed`), a background `task` launch
//! and its end as a later synthetic user message, snapshots chained across
//! assistant turns (with a real snapshot repository, so the turns carry
//! file mutations), and a row stamped earlier than one already read. After
//! every write each watcher polls, and a consumer that keeps the turns by
//! id (replacing on `TurnUpdated`) must hold exactly the turns a whole
//! read of the same database gives, in the same order.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, params};
use tempfile::TempDir;
use toolpath_convo::{
    BackgroundStatus, ConversationProvider, ConversationWatcher as _, Turn, WatcherEvent,
};
use toolpath_opencode::{ConversationWatcher, OpencodeConvo, PathResolver};

const SCHEMA: &str = r#"
CREATE TABLE project (
  id text PRIMARY KEY, worktree text NOT NULL, vcs text, name text,
  icon_url text, icon_color text,
  time_created integer NOT NULL, time_updated integer NOT NULL,
  time_initialized integer, sandboxes text NOT NULL, commands text
);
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
CREATE TABLE part (
  id text PRIMARY KEY, message_id text NOT NULL, session_id text NOT NULL,
  time_created integer NOT NULL, time_updated integer NOT NULL,
  data text NOT NULL
);
INSERT INTO project (id, worktree, time_created, time_updated, sandboxes)
  VALUES ('proj', '/work/demo', 1000, 1000, '[]');
"#;

const DIR: &str = "/work/demo";

/// One write: a message or part upserted with a stamp.
enum Write {
    Message {
        id: &'static str,
        created: i64,
        updated: i64,
        data: String,
    },
    Part {
        id: &'static str,
        message: &'static str,
        created: i64,
        updated: i64,
        data: String,
    },
}

fn user() -> String {
    serde_json::json!({"role":"user","time":{"created":0},"agent":"build","model":{"providerID":"p","modelID":"m"}})
        .to_string()
}

fn assistant(parent: &str, completed: bool) -> String {
    let mut v = serde_json::json!({
        "parentID": parent, "role": "assistant", "mode": "build", "agent": "build",
        "path": {"cwd": DIR, "root": DIR}, "cost": 0.0,
        "tokens": {"input": 0, "output": 0, "reasoning": 0, "cache": {"read": 0, "write": 0}},
        "modelID": "m", "providerID": "p", "time": {"created": 0}
    });
    if completed {
        v["finish"] = "stop".into();
        v["time"]["completed"] = 1.into();
    }
    v.to_string()
}

fn text(t: &str) -> String {
    serde_json::json!({"type": "text", "text": t}).to_string()
}

fn synthetic(t: &str) -> String {
    serde_json::json!({"type": "text", "text": t, "synthetic": true}).to_string()
}

fn step_start(snapshot: &str) -> String {
    serde_json::json!({"type": "step-start", "snapshot": snapshot}).to_string()
}

fn step_finish(snapshot: &str) -> String {
    serde_json::json!({"type": "step-finish", "reason": "stop", "snapshot": snapshot,
        "tokens": {"input": 10, "output": 5, "reasoning": 1, "cache": {"read": 2, "write": 0}},
        "cost": 0.01})
    .to_string()
}

fn tool(call: &str, name: &str, state: serde_json::Value) -> String {
    serde_json::json!({"type": "tool", "tool": name, "callID": call, "state": state}).to_string()
}

fn background_receipt(call: &str, task: &str, at: i64) -> String {
    tool(
        call,
        "task",
        serde_json::json!({
            "status": "completed",
            "input": {"description": "scan", "prompt": "look", "subagent_type": "general", "background": true},
            "output": format!("<task id=\"{task}\" state=\"running\">\n<summary>Background task started</summary>\n<task_result>\nThe task is working in the background.\n</task_result>\n</task>"),
            "title": "scan",
            "metadata": {"parentSessionId": "ses_1", "sessionId": task, "background": true, "jobId": task},
            "time": {"start": at - 5, "end": at}
        }),
    )
}

fn task_end(task: &str, state: &str) -> String {
    synthetic(&format!(
        "<task id=\"{task}\" state=\"{state}\">\n<summary>Background task {}: scan</summary>\n<task_result>\nfound it\n</task_result>\n</task>",
        if state == "completed" {
            "completed"
        } else {
            "failed"
        }
    ))
}

/// A snapshot tree holding `files`, written into the repo; its id.
fn tree(repo: &git2::Repository, files: &[(&str, &str)]) -> String {
    let mut b = repo.treebuilder(None).unwrap();
    for (name, body) in files {
        let blob = repo.blob(body.as_bytes()).unwrap();
        b.insert(name, blob, 0o100644).unwrap();
    }
    b.write().unwrap().to_string()
}

fn script(repo: &git2::Repository) -> Vec<Write> {
    use Write::*;
    let s0 = tree(repo, &[("a.txt", "one\n")]);
    let s1 = tree(repo, &[("a.txt", "one\ntwo\n")]);
    let s2 = tree(repo, &[("a.txt", "one\ntwo\n"), ("b.txt", "new\n")]);
    let leak = |s: String| -> &'static str { Box::leak(s.into_boxed_str()) };
    let (s0, s1, s2) = (leak(s0), leak(s1), leak(s2));
    let bash = |status: &str, at: i64| {
        let mut state = serde_json::json!({"status": status, "input": {"command": "ls"}});
        match status {
            "running" => state["time"] = serde_json::json!({"start": at}),
            "completed" => {
                state["output"] = "a.txt".into();
                state["title"] = "ls".into();
                state["metadata"] = serde_json::json!({});
                state["time"] = serde_json::json!({"start": at - 3, "end": at});
            }
            _ => state["raw"] = "".into(),
        }
        tool("call_bash", "bash", state)
    };
    vec![
        Message { id: "msg_01", created: 2000, updated: 2000, data: user() },
        Part { id: "prt_01", message: "msg_01", created: 2000, updated: 2000, data: text("scan the repo") },
        Message { id: "msg_02", created: 2010, updated: 2010, data: assistant("msg_01", false) },
        Part { id: "prt_02", message: "msg_02", created: 2010, updated: 2010, data: step_start(s0) },
        Part { id: "prt_03", message: "msg_02", created: 2011, updated: 2011, data: text("Let") },
        Part { id: "prt_03", message: "msg_02", created: 2011, updated: 2012, data: text("Let me look.") },
        Part { id: "prt_04", message: "msg_02", created: 2013, updated: 2013, data: bash("pending", 2013) },
        Part { id: "prt_04", message: "msg_02", created: 2013, updated: 2014, data: bash("running", 2014) },
        Part { id: "prt_04", message: "msg_02", created: 2013, updated: 2020, data: bash("completed", 2020) },
        Part { id: "prt_05", message: "msg_02", created: 2021, updated: 2021, data: tool("call_task", "task", serde_json::json!({"status": "pending", "input": {}, "raw": ""})) },
        Part { id: "prt_05", message: "msg_02", created: 2021, updated: 2025, data: background_receipt("call_task", "ses_child", 2025) },
        Part { id: "prt_06", message: "msg_02", created: 2026, updated: 2026, data: step_finish(s1) },
        Message { id: "msg_02", created: 2010, updated: 2027, data: assistant("msg_01", true) },
        Message { id: "msg_03", created: 2030, updated: 2030, data: user() },
        Part { id: "prt_07", message: "msg_03", created: 2030, updated: 2030, data: text("and b") },
        Part { id: "prt_08", message: "msg_04", created: 2042, updated: 2042, data: serde_json::json!({"type": "file", "mime": "text/plain", "filename": "x.txt", "url": "file:///x.txt"}).to_string() },
        Message { id: "msg_04", created: 2040, updated: 2040, data: assistant("msg_03", false) },
        Part { id: "prt_09", message: "msg_04", created: 2040, updated: 2040, data: step_start(s1) },
        Part { id: "prt_10", message: "msg_04", created: 2041, updated: 2041, data: tool("call_write", "write", serde_json::json!({"status": "pending", "input": {"filePath": "b.txt"}, "raw": ""})) },
        // Stamped before the step-start already read, committed after it.
        Part { id: "prt_11", message: "msg_04", created: 2039, updated: 2039, data: text("Writing b.") },
        Part { id: "prt_10", message: "msg_04", created: 2041, updated: 2045, data: tool("call_write", "write", serde_json::json!({"status": "completed", "input": {"filePath": "b.txt"}, "output": "ok", "title": "b.txt", "metadata": {}, "time": {"start": 2042, "end": 2045}})) },
        Part { id: "prt_12", message: "msg_04", created: 2046, updated: 2046, data: step_finish(s2) },
        Message { id: "msg_04", created: 2040, updated: 2047, data: assistant("msg_03", true) },
        // The background task's end, prompted into the parent session.
        Message { id: "msg_05", created: 2100, updated: 2100, data: user() },
        Part { id: "prt_13", message: "msg_05", created: 2100, updated: 2100, data: task_end("ses_child", "completed") },
        // The same task resumed in the background, and failing.
        Message { id: "msg_06", created: 2110, updated: 2110, data: assistant("msg_05", false) },
        Part { id: "prt_14", message: "msg_06", created: 2111, updated: 2115, data: background_receipt("call_task2", "ses_child", 2115) },
        Message { id: "msg_06", created: 2110, updated: 2116, data: assistant("msg_05", true) },
        Message { id: "msg_07", created: 2200, updated: 2200, data: user() },
        Part { id: "prt_15", message: "msg_07", created: 2200, updated: 2200, data: task_end("ses_child", "error") },
    ]
}

struct Store {
    _temp: TempDir,
    data: PathBuf,
    home: PathBuf,
    conn: Connection,
}

impl Store {
    fn new() -> (Self, git2::Repository) {
        let temp = TempDir::new().unwrap();
        let home = temp.path().to_path_buf();
        let data = home.join(".local/share/opencode");
        std::fs::create_dir_all(&data).unwrap();
        let conn = Connection::open(data.join("opencode.db")).unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        let resolver = PathResolver::new().with_home(&home).with_data_dir(&data);
        let gitdir = resolver.snapshot_gitdir("proj", Path::new(DIR)).unwrap();
        let repo = git2::Repository::init_bare(gitdir).unwrap();
        (
            Self {
                _temp: temp,
                data,
                home,
                conn,
            },
            repo,
        )
    }

    fn manager(&self) -> OpencodeConvo {
        OpencodeConvo::with_resolver(
            PathResolver::new()
                .with_home(&self.home)
                .with_data_dir(&self.data),
        )
    }

    fn create_session(&self) {
        self.conn
            .execute(
                "INSERT INTO session (id, project_id, slug, directory, title, version, time_created, time_updated)
                 VALUES ('ses_1', 'proj', 'demo', ?1, 'Demo', '1.4.0', 1999, 1999)",
                params![DIR],
            )
            .unwrap();
    }

    fn apply(&self, w: &Write) {
        match w {
            Write::Message {
                id,
                created,
                updated,
                data,
            } => self
                .conn
                .execute(
                    "INSERT INTO message (id, session_id, time_created, time_updated, data)
                     VALUES (?1, 'ses_1', ?2, ?3, ?4)
                     ON CONFLICT(id) DO UPDATE SET data = excluded.data, time_updated = excluded.time_updated",
                    params![id, created, updated, data],
                )
                .unwrap(),
            Write::Part {
                id,
                message,
                created,
                updated,
                data,
            } => self
                .conn
                .execute(
                    "INSERT INTO part (id, message_id, session_id, time_created, time_updated, data)
                     VALUES (?1, ?2, 'ses_1', ?3, ?4, ?5)
                     ON CONFLICT(id) DO UPDATE SET data = excluded.data, time_updated = excluded.time_updated",
                    params![id, message, created, updated, data],
                )
                .unwrap(),
        };
    }

    fn whole(&self) -> Vec<Turn> {
        self.manager()
            .load_conversation("", "ses_1")
            .unwrap()
            .turns()
            .cloned()
            .collect()
    }
}

/// Turns compare by their serialized form (`Turn` has no `PartialEq`).
fn json(turns: &[Turn]) -> serde_json::Value {
    serde_json::to_value(turns).unwrap()
}

/// Turns kept by id in first-appearance order, replaced on update.
#[derive(Default)]
struct Consumer {
    turns: Vec<Turn>,
    at: HashMap<String, usize>,
    progress: Vec<String>,
}

impl Consumer {
    fn take(&mut self, events: Vec<WatcherEvent>) {
        for e in events {
            match e {
                WatcherEvent::Turn(t) | WatcherEvent::TurnUpdated(t) => match self.at.get(&t.id) {
                    Some(&i) => self.turns[i] = *t,
                    None => {
                        self.at.insert(t.id.clone(), self.turns.len());
                        self.turns.push(*t);
                    }
                },
                WatcherEvent::TurnRemoved(id) => {
                    self.turns.retain(|t| t.id != id);
                    self.at = self
                        .turns
                        .iter()
                        .enumerate()
                        .map(|(i, t)| (t.id.clone(), i))
                        .collect();
                }
                WatcherEvent::Progress { kind, .. } => self.progress.push(kind),
                _ => {}
            }
        }
    }

    fn seeded(turns: Vec<Turn>) -> Self {
        let mut c = Self::default();
        c.take(
            turns
                .into_iter()
                .map(|t| WatcherEvent::Turn(Box::new(t)))
                .collect(),
        );
        c
    }
}

#[test]
fn a_watcher_agrees_with_a_whole_read_after_every_write() {
    let (store, repo) = Store::new();
    let writes = script(&repo);
    let mut watcher = ConversationWatcher::new(store.manager(), "ses_1".into());
    assert!(watcher.poll().unwrap().is_empty(), "no session yet");
    store.create_session();

    let mut live = Consumer::default();
    let mut from_mid: Option<(ConversationWatcher, Consumer)> = None;
    let mut updates = 0;
    for (step, w) in writes.iter().enumerate() {
        store.apply(w);
        let events = watcher.poll().unwrap();
        updates += events.iter().filter(|e| e.is_update()).count();
        live.take(events);
        if let Some((w2, c2)) = from_mid.as_mut() {
            c2.take(w2.poll().unwrap());
        }
        let whole = store.whole();
        assert_eq!(
            json(&live.turns),
            json(&whole),
            "from the start, after write {step}"
        );
        if let Some((_, c2)) = &from_mid {
            assert_eq!(
                json(&c2.turns),
                json(&whole),
                "from the middle, after write {step}"
            );
        }
        if step == writes.len() / 2 {
            let mut w2 = ConversationWatcher::new(store.manager(), "ses_1".into());
            let taken = w2.skip_existing().unwrap();
            assert_eq!(taken, whole.len());
            from_mid = Some((w2, Consumer::seeded(whole)));
        }
    }
    assert!(updates > 0);
    assert!(live.progress.iter().any(|k| k == "part.file"));
    assert_eq!(
        watcher.poll().unwrap().len(),
        0,
        "an idle poll says nothing"
    );

    // What the whole read ended with, as a check on the script itself.
    let whole = store.whole();
    let calls: Vec<_> = whole.iter().flat_map(|t| &t.tool_uses).collect();
    let first = calls.iter().find(|c| c.id == "call_task").unwrap();
    let work = first.background.first().expect("launched");
    assert_eq!(work.id, "ses_child");
    let end = work.finished.as_ref().expect("ended");
    assert_eq!(end.status, BackgroundStatus::Completed);
    assert_eq!(
        end.summary.as_deref(),
        Some("Background task completed: scan")
    );
    let second = calls.iter().find(|c| c.id == "call_task2").unwrap();
    assert_eq!(
        second
            .background
            .first()
            .unwrap()
            .finished
            .as_ref()
            .unwrap()
            .status,
        BackgroundStatus::Failed
    );
    assert!(
        calls
            .iter()
            .filter(|c| c.id != "call_task" && c.id != "call_task2")
            .all(|c| c.background.is_empty())
    );
    let msg4 = whole.iter().find(|t| t.id == "msg_04").unwrap();
    assert!(
        msg4.file_mutations.iter().any(|m| m.path == "b.txt"),
        "the snapshot diff chained from the turn before: {:?}",
        msg4.file_mutations
    );
    assert!(watcher.reports_background_work());
}

#[test]
fn a_watcher_reports_a_background_end_on_the_turn_that_launched_it() {
    let (store, repo) = Store::new();
    store.create_session();
    let writes = script(&repo);
    // Everything up to the end of msg_04.
    let upto = writes
        .iter()
        .position(|w| matches!(w, Write::Message { id: "msg_05", .. }))
        .unwrap();
    for w in &writes[..upto] {
        store.apply(w);
    }
    let mut watcher = ConversationWatcher::new(store.manager(), "ses_1".into());
    watcher.skip_existing().unwrap();
    store.apply(&writes[upto]);
    store.apply(&writes[upto + 1]);
    let events = watcher.poll().unwrap();
    let updated: Vec<&Turn> = events
        .iter()
        .filter(|e| e.is_update())
        .filter_map(|e| e.as_turn())
        .collect();
    let [launcher] = updated.as_slice() else {
        panic!("one update, got {events:?}");
    };
    assert_eq!(launcher.id, "msg_02");
    let work = launcher.tool_uses[1].background.first().unwrap();
    assert_eq!(
        work.finished.as_ref().map(|f| &f.status),
        Some(&BackgroundStatus::Completed)
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, WatcherEvent::Turn(t) if t.id == "msg_05"))
    );
}

// ── The edges (older schema) ──────────────────────────────────────────

/// A session of two user messages, polled once.
fn two_messages() -> (Store, ConversationWatcher, Consumer) {
    let (store, _repo) = Store::new();
    store.create_session();
    for (id, at, t) in [("msg_a", 2000, "one"), ("msg_b", 2100, "two")] {
        store.apply(&Write::Message {
            id,
            created: at,
            updated: at,
            data: user(),
        });
        store.apply(&Write::Part {
            id: if id == "msg_a" { "prt_a" } else { "prt_b" },
            message: id,
            created: at,
            updated: at,
            data: text(t),
        });
    }
    let mut w = ConversationWatcher::new(store.manager(), "ses_1".into());
    let mut c = Consumer::default();
    c.take(w.poll().unwrap());
    assert_eq!(json(&c.turns), json(&store.whole()));
    (store, w, c)
}

#[test]
fn a_message_deleted_by_a_revert_is_removed() {
    let (store, mut w, mut c) = two_messages();
    store
        .conn
        .execute("DELETE FROM part WHERE message_id = 'msg_b'", [])
        .unwrap();
    store
        .conn
        .execute("DELETE FROM message WHERE id = 'msg_b'", [])
        .unwrap();
    let events = w.poll().unwrap();
    assert_eq!(
        events
            .iter()
            .filter_map(|e| e.removed())
            .collect::<Vec<_>>(),
        ["msg_b"]
    );
    c.take(events);
    assert_eq!(json(&c.turns), json(&store.whole()));
    assert_eq!(w.seen_count(), 1);
}

#[test]
fn a_part_deleted_from_a_message_updates_its_turn() {
    let (store, mut w, mut c) = two_messages();
    store.apply(&Write::Part {
        id: "prt_b2",
        message: "msg_b",
        created: 2101,
        updated: 2101,
        data: text("more"),
    });
    c.take(w.poll().unwrap());
    store
        .conn
        .execute("DELETE FROM part WHERE id = 'prt_b2'", [])
        .unwrap();
    let events = w.poll().unwrap();
    assert!(events.iter().any(|e| e.is_update()), "{events:?}");
    c.take(events);
    assert_eq!(json(&c.turns), json(&store.whole()));
}

#[test]
fn a_second_write_in_the_same_millisecond_is_read() {
    let (store, mut w, mut c) = two_messages();
    // Rewritten twice at the newest stamp: the first rewrite is polled,
    // the second keeps the stamp.
    store.apply(&Write::Part {
        id: "prt_b",
        message: "msg_b",
        created: 2100,
        updated: 2200,
        data: text("two!"),
    });
    c.take(w.poll().unwrap());
    store.apply(&Write::Part {
        id: "prt_b",
        message: "msg_b",
        created: 2100,
        updated: 2200,
        data: text("two!!"),
    });
    c.take(w.poll().unwrap());
    assert_eq!(json(&c.turns), json(&store.whole()));
    assert_eq!(c.turns[1].text, "two!!");
}

#[test]
fn a_write_with_any_stamp_is_found() {
    let (store, mut w, mut c) = two_messages();
    store.apply(&Write::Part {
        id: "prt_b",
        message: "msg_b",
        created: 2100,
        updated: 20_000,
        data: text("two"),
    });
    c.take(w.poll().unwrap());
    // A new message committed late with an old stamp.
    store.apply(&Write::Message {
        id: "msg_c",
        created: 2300,
        updated: 2300,
        data: user(),
    });
    store.apply(&Write::Part {
        id: "prt_c",
        message: "msg_c",
        created: 2300,
        updated: 2300,
        data: text("three"),
    });
    c.take(w.poll().unwrap());
    assert_eq!(json(&c.turns), json(&store.whole()));
    // An in-place rewrite stamped long before the newest stamp read.
    store.apply(&Write::Part {
        id: "prt_a",
        message: "msg_a",
        created: 2000,
        updated: 2001,
        data: text("ONE"),
    });
    let events = w.poll().unwrap();
    assert!(
        matches!(events.as_slice(), [WatcherEvent::TurnUpdated(t)] if t.text == "ONE"),
        "{events:?}"
    );
    c.take(events);
    assert_eq!(json(&c.turns), json(&store.whole()));
    // A message row rewritten with an old stamp too.
    store.apply(&Write::Message {
        id: "msg_a",
        created: 2000,
        updated: 2002,
        data: serde_json::json!({"role":"user","time":{"created":0},"agent":"plan","model":{"providerID":"p","modelID":"m"}}).to_string(),
    });
    c.take(w.poll().unwrap());
    assert_eq!(json(&c.turns), json(&store.whole()));
    assert!(w.poll().unwrap().is_empty(), "idle");
}

/// The clock steps back between writes: every write after is stamped
/// before what was read already, and is found all the same, a second
/// write in the same (earlier) millisecond included.
#[test]
fn a_clock_stepped_back_loses_no_write() {
    let (store, mut w, mut c) = two_messages();
    store.apply(&Write::Part {
        id: "prt_b",
        message: "msg_b",
        created: 2100,
        updated: 90_000,
        data: text("two, at 90 s"),
    });
    c.take(w.poll().unwrap());
    // The clock is back at 3 s.
    for (at, t) in [(3000, "two, at 3 s"), (3000, "two, at 3 s, again")] {
        store.apply(&Write::Part {
            id: "prt_b",
            message: "msg_b",
            created: 2100,
            updated: at,
            data: text(t),
        });
        c.take(w.poll().unwrap());
        assert_eq!(json(&c.turns), json(&store.whole()), "{t}");
    }
    store.apply(&Write::Message {
        id: "msg_c",
        created: 3001,
        updated: 3001,
        data: user(),
    });
    store.apply(&Write::Part {
        id: "prt_c",
        message: "msg_c",
        created: 3001,
        updated: 3001,
        data: text("three"),
    });
    c.take(w.poll().unwrap());
    assert_eq!(json(&c.turns), json(&store.whole()));
    assert_eq!(c.turns.len(), 3);
}

/// Writes that leave a message's part count, newest stamp and sum of
/// stamps as they were (what a fingerprint of those would miss): two rows
/// trading stamps, and a row deleted while another is added with its
/// stamp. Each row is compared with itself, so both are found.
#[test]
fn writes_whose_stamps_cancel_out_are_found() {
    let (store, mut w, mut c) = two_messages();
    for (id, at, t) in [("prt_b2", 2101, "more"), ("prt_b3", 2105, "most")] {
        store.apply(&Write::Part {
            id,
            message: "msg_b",
            created: at,
            updated: at,
            data: text(t),
        });
    }
    c.take(w.poll().unwrap());
    c.take(w.poll().unwrap());
    assert_eq!(json(&c.turns), json(&store.whole()));
    // prt_b and prt_b2 trade stamps (2100, 2101): the count, newest and sum
    // stay.
    for (id, created, at, t) in [("prt_b", 2100, 2101, "TWO"), ("prt_b2", 2101, 2100, "MORE")] {
        store.apply(&Write::Part {
            id,
            message: "msg_b",
            created,
            updated: at,
            data: text(t),
        });
    }
    let events = w.poll().unwrap();
    assert!(events.iter().any(|e| e.is_update()), "{events:?}");
    c.take(events);
    c.take(w.poll().unwrap());
    assert_eq!(json(&c.turns), json(&store.whole()));
    // prt_b2 (stamped 2100) is deleted and prt_b4 added at 2100.
    store
        .conn
        .execute("DELETE FROM part WHERE id = 'prt_b2'", [])
        .unwrap();
    store.apply(&Write::Part {
        id: "prt_b4",
        message: "msg_b",
        created: 2101,
        updated: 2100,
        data: text("instead"),
    });
    let events = w.poll().unwrap();
    assert!(events.iter().any(|e| e.is_update()), "{events:?}");
    c.take(events);
    assert_eq!(json(&c.turns), json(&store.whole()));
    assert!(c.turns[1].text.contains("instead"), "{}", c.turns[1].text);
}

/// The one write a poll cannot see: a row rewritten with the stamp it
/// already had (a second write in the same millisecond), committed after
/// the poll that follows the one that read the first write. Read again
/// once more after a change, a message misses only that; the turn catches
/// up with the message's next write.
#[test]
fn a_rewrite_that_keeps_its_stamp_is_seen_only_on_the_poll_after_a_change() {
    let (store, mut w, mut c) = two_messages();
    store.apply(&Write::Part {
        id: "prt_b",
        message: "msg_b",
        created: 2100,
        updated: 2200,
        data: text("two!"),
    });
    c.take(w.poll().unwrap());
    // The poll after the change reads the message again: nothing new.
    assert!(w.poll().unwrap().is_empty());
    // Now a rewrite at 2200 again is not seen.
    store.apply(&Write::Part {
        id: "prt_b",
        message: "msg_b",
        created: 2100,
        updated: 2200,
        data: text("two!!"),
    });
    assert!(w.poll().unwrap().is_empty());
    assert_ne!(json(&c.turns), json(&store.whole()));
    // Until the next write to the message.
    store.apply(&Write::Part {
        id: "prt_b",
        message: "msg_b",
        created: 2100,
        updated: 2201,
        data: text("two!!!"),
    });
    c.take(w.poll().unwrap());
    assert_eq!(json(&c.turns), json(&store.whole()));
}

/// The current schema: part rows trading stamps, one deleted while another
/// is added with its stamp, and a rewrite that keeps its stamp.
#[test]
fn current_schema_rows_are_compared_one_by_one() {
    let s = V2::new(false);
    s.message("msg_01", "user", 1, 1100, v2_user("hi", 1100));
    s.message("msg_02", "assistant", 2, 1200, v2_assistant(1200, false));
    for (ordinal, at, t) in [(0, 1201, "a"), (1, 1202, "b"), (2, 1205, "c")] {
        s.part(
            "msg_02",
            ordinal,
            at,
            serde_json::json!({"type": "text", "text": t}),
        );
    }
    let mut w = ConversationWatcher::new(s.manager(), "ses_v2".into());
    let mut c = Consumer::default();
    c.take(w.poll().unwrap());
    assert_eq!(json(&c.turns), json(&s.whole()));
    // Ordinals 0 and 1 trade stamps.
    for (ordinal, at, t) in [(0, 1202, "A"), (1, 1201, "B")] {
        s.part(
            "msg_02",
            ordinal,
            at,
            serde_json::json!({"type": "text", "text": t}),
        );
    }
    let events = w.poll().unwrap();
    assert!(events.iter().any(|e| e.is_update()), "{events:?}");
    c.take(events);
    c.take(w.poll().unwrap());
    assert_eq!(json(&c.turns), json(&s.whole()));
    // Ordinal 1 (stamped 1201) is deleted and ordinal 3 added at 1201.
    s.conn
        .execute(
            "DELETE FROM session_part WHERE message_id = 'msg_02' AND ordinal = 1",
            [],
        )
        .unwrap();
    s.part(
        "msg_02",
        3,
        1201,
        serde_json::json!({"type": "text", "text": "D"}),
    );
    let events = w.poll().unwrap();
    assert!(events.iter().any(|e| e.is_update()), "{events:?}");
    c.take(events);
    assert_eq!(json(&c.turns), json(&s.whole()));
    // After the poll that reads a change again, a rewrite keeping its
    // stamp is not seen, until the message's next write.
    assert!(w.poll().unwrap().is_empty());
    s.part(
        "msg_02",
        3,
        1201,
        serde_json::json!({"type": "text", "text": "DD"}),
    );
    assert!(w.poll().unwrap().is_empty());
    assert_ne!(json(&c.turns), json(&s.whole()));
    s.part(
        "msg_02",
        3,
        1206,
        serde_json::json!({"type": "text", "text": "DDD"}),
    );
    c.take(w.poll().unwrap());
    assert_eq!(json(&c.turns), json(&s.whole()));
}

/// The current schema: a row rewritten in place with an old stamp, and
/// after the clock stepped back.
#[test]
fn a_current_schema_write_with_any_stamp_is_found() {
    let s = V2::new(false);
    s.message("msg_01", "user", 1, 1100, v2_user("hi", 1100));
    s.message("msg_02", "assistant", 2, 1200, v2_assistant(1200, false));
    s.part(
        "msg_02",
        0,
        1201,
        serde_json::json!({"type": "text", "text": "Hello"}),
    );
    s.message("msg_03", "user", 3, 90_000, v2_user("later", 90_000));
    let mut w = ConversationWatcher::new(s.manager(), "ses_v2".into());
    let mut c = Consumer::default();
    c.take(w.poll().unwrap());
    assert_eq!(json(&c.turns), json(&s.whole()));
    for (at, t) in [(1202, "Hello there"), (1202, "Hello there!"), (1150, "Hi")] {
        s.part(
            "msg_02",
            0,
            at,
            serde_json::json!({"type": "text", "text": t}),
        );
        let events = w.poll().unwrap();
        assert!(events.iter().any(|e| e.is_update()), "{t}: {events:?}");
        c.take(events);
        assert_eq!(json(&c.turns), json(&s.whole()), "{t}");
    }
    assert!(w.poll().unwrap().is_empty(), "idle");
}

#[test]
fn a_poll_that_fails_keeps_nothing_it_read() {
    let (store, mut w, mut c) = two_messages();
    // A rewrite, then a poll that fails after it read the message stamps
    // (the part table is out of reach).
    store.apply(&Write::Part {
        id: "prt_b",
        message: "msg_b",
        created: 2100,
        updated: 2500,
        data: text("two, again"),
    });
    store.apply(&Write::Message {
        id: "msg_b",
        created: 2100,
        updated: 2500,
        data: user(),
    });
    store
        .conn
        .execute("ALTER TABLE part RENAME TO part_away", [])
        .unwrap();
    assert!(w.poll().is_err());
    store
        .conn
        .execute("ALTER TABLE part_away RENAME TO part", [])
        .unwrap();
    // The next poll still reads both rows.
    c.take(w.poll().unwrap());
    assert_eq!(json(&c.turns), json(&store.whole()));
    assert_eq!(c.turns[1].text, "two, again");
}

// ── The current schema (session_v2) ───────────────────────────────────

/// opencode's own DDL for a fresh store (current schema only), as its
/// migrations leave it.
const SCHEMA_V2: &str = include_str!("fixtures/current_schema.sql");

/// The older session tables, for a store opencode migrated (it keeps them).
fn legacy_session_tables() -> &'static str {
    let from = SCHEMA.find("CREATE TABLE session (").unwrap();
    let to = SCHEMA.find("INSERT INTO project").unwrap();
    &SCHEMA[from..to]
}

struct V2 {
    _temp: TempDir,
    data: PathBuf,
    home: PathBuf,
    conn: Connection,
}

impl V2 {
    /// A store with the current schema, and the older one too when
    /// `migrated` (opencode keeps the old tables after copying them).
    fn new(migrated: bool) -> Self {
        let temp = TempDir::new().unwrap();
        let home = temp.path().to_path_buf();
        let data = home.join("opencode");
        std::fs::create_dir_all(&data).unwrap();
        let conn = Connection::open(data.join("opencode.db")).unwrap();
        conn.execute_batch(SCHEMA_V2).unwrap();
        conn.execute(
            "INSERT INTO project (id, worktree, time_created, time_updated, sandboxes) VALUES ('proj', ?1, 900, 900, '[]')",
            params![DIR],
        )
        .unwrap();
        if migrated {
            conn.execute_batch(legacy_session_tables()).unwrap();
        }
        conn.execute(
            "INSERT INTO session_v2 (id, project_id, slug, directory, title, version, time_created, time_updated)
             VALUES ('ses_v2', 'proj', 'demo', ?1, 'Demo', '2.0.0', 1000, 1000)",
            params![DIR],
        )
        .unwrap();
        Self {
            _temp: temp,
            data,
            home,
            conn,
        }
    }

    fn manager(&self) -> OpencodeConvo {
        OpencodeConvo::with_resolver(
            PathResolver::new()
                .with_home(&self.home)
                .with_data_dir(&self.data),
        )
    }

    fn message(&self, id: &str, kind: &str, seq: i64, at: i64, data: serde_json::Value) {
        self.conn
            .execute(
                "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data)
                 VALUES (?1, 'ses_v2', ?2, ?3, ?4, ?4, ?5)
                 ON CONFLICT(id) DO UPDATE SET data = excluded.data, time_updated = excluded.time_updated",
                params![id, kind, seq, at, data.to_string()],
            )
            .unwrap();
    }

    fn part(&self, message: &str, ordinal: i64, at: i64, data: serde_json::Value) {
        let kind = data["type"].as_str().unwrap().to_string();
        self.conn
            .execute(
                "INSERT INTO session_part (message_id, session_id, ordinal, type, time_created, time_updated, data)
                 VALUES (?1, 'ses_v2', ?2, ?3, ?4, ?4, ?5)
                 ON CONFLICT(message_id, ordinal) DO UPDATE SET data = excluded.data, time_updated = excluded.time_updated",
                params![message, ordinal, kind, at, data.to_string()],
            )
            .unwrap();
    }

    fn whole(&self) -> Vec<Turn> {
        self.manager()
            .load_conversation("", "ses_v2")
            .unwrap()
            .turns()
            .cloned()
            .collect()
    }
}

fn v2_user(text: &str, at: i64) -> serde_json::Value {
    serde_json::json!({"text": text, "files": [], "agents": [], "skills": [], "time": {"created": at}})
}

fn v2_assistant(at: i64, done: bool) -> serde_json::Value {
    let mut v = serde_json::json!({"agent": "build", "model": {"id": "m", "providerID": "p"}, "content": [], "time": {"created": at}});
    if done {
        v["finish"] = "stop".into();
        v["tokens"] = serde_json::json!({"input": 10, "output": 4, "reasoning": 2, "cache": {"read": 1, "write": 0}});
        v["time"]["completed"] = (at + 50).into();
    }
    v
}

fn v2_tool(id: &str, name: &str, state: serde_json::Value, at: i64) -> serde_json::Value {
    serde_json::json!({"type": "tool", "id": id, "name": name, "state": state, "time": {"created": at, "completed": at + 5}})
}

/// The current schema written the way opencode writes it, one write per
/// step.
fn v2_script(s: &V2, step: usize) -> bool {
    match step {
        0 => s.message("msg_01", "user", 1, 1100, v2_user("review it, and run the build", 1100)),
        1 => s.message("msg_02", "assistant", 2, 1200, v2_assistant(1200, false)),
        2 => s.part("msg_02", 0, 1201, serde_json::json!({"type": "reasoning", "text": "plan"})),
        3 => s.part("msg_02", 1, 1202, serde_json::json!({"type": "text", "text": "On it"})),
        // A subagent launched (always in the background).
        4 => s.part("msg_02", 2, 1203, v2_tool("call_sub", "subagent",
            serde_json::json!({"status": "running", "input": {"description": "review", "prompt": "look"}, "metadata": {}}), 1203)),
        5 => s.part("msg_02", 2, 1204, v2_tool("call_sub", "subagent",
            serde_json::json!({"status": "completed", "input": {"description": "review", "prompt": "look"},
                "content": [{"type": "text", "text": "The subagent is working in the background (sessionID: ses_child). You will receive a <background-result kind=\"subagent\"> message when it goes idle."}],
                "metadata": {"sessionID": "ses_child", "status": "running"}}), 1204)),
        // A shell command moved to the background.
        6 => s.part("msg_02", 3, 1205, v2_tool("call_sh", "shell",
            serde_json::json!({"status": "completed", "input": {"command": "cargo build", "description": "Build", "background": true},
                "content": [{"type": "text", "text": "Command moved to the background (shell ID: sh_1)."}],
                "metadata": {"shellID": "sh_1", "status": "running"}}), 1205)),
        // The streaming text grows in the same millisecond as its last write.
        7 => s.part("msg_02", 1, 1205, serde_json::json!({"type": "text", "text": "On it."})),
        8 => s.message("msg_02", "assistant", 2, 1300, v2_assistant(1200, true)),
        9 => s.message("msg_03", "idle", 3, 1310, serde_json::json!({"outcome": "succeeded", "time": {"created": 1310}})),
        // The subagent's end, as a synthetic message.
        10 => s.message("msg_04", "synthetic", 4, 1400, serde_json::json!({
            "text": "<background-result kind=\"subagent\" sessionID=\"ses_child\" state=\"completed\" description=\"review\">\nLooks fine.\n</background-result>",
            "metadata": {"source": "subagent", "childID": "ses_child", "state": "completed"}, "time": {"created": 1400}})),
        11 => s.message("msg_05", "user", 5, 1500, v2_user("and the lexer", 1500)),
        12 => s.message("msg_06", "assistant", 6, 1600, v2_assistant(1600, false)),
        13 => s.part("msg_06", 0, 1601, serde_json::json!({"type": "text", "text": "Looking"})),
        // Reverted: the last exchange deleted.
        14 => {
            s.conn.execute("DELETE FROM session_part WHERE message_id = 'msg_06'", []).unwrap();
            s.conn.execute("DELETE FROM session_message WHERE id IN ('msg_05', 'msg_06')", []).unwrap();
        }
        // The shell command's end.
        15 => s.message("msg_07", "synthetic", 7, 1700, serde_json::json!({
            "text": "<background-result kind=\"shell\" id=\"job_1\" state=\"error\" command=\"cargo build\">\nerror[E0425]\n</background-result>",
            "metadata": {"source": "shell", "shellID": "sh_1", "jobID": "job_1", "state": "error"}, "time": {"created": 1700}})),
        16 => s.message("msg_08", "assistant", 8, 1800, v2_assistant(1800, false)),
        // A Code Mode script started in the background, and an image job
        // (`codemode/job.ts`, `tool/plugin/image-generate.ts`).
        17 => s.part("msg_08", 0, 1801, v2_tool("call_cm", "codemode",
            serde_json::json!({"status": "completed", "input": {"code": "await tools.build()", "background": true},
                "content": [{"type": "text", "text": "Script cm_1 started in the background. Its result will arrive as a <background-result> message, even after you end your turn."}],
                "metadata": {"jobID": "cm_1"}}), 1801)),
        18 => s.part("msg_08", 1, 1802, v2_tool("call_img", "image_generate",
            serde_json::json!({"status": "completed", "input": {"prompt": "a pickle"},
                "content": [{"type": "text", "text": "Image job img_1 started in the background. It will be saved to /p/pickle.png."}],
                "metadata": {"jobID": "img_1", "path": "/p/pickle.png"}}), 1802)),
        19 => s.message("msg_08", "assistant", 8, 1850, v2_assistant(1800, true)),
        // Their ends; a `>` inside a quoted attribute does not close the tag.
        20 => s.message("msg_09", "synthetic", 9, 1900, serde_json::json!({
            "text": "<background-result kind=\"image\" id=\"img_1\" state=\"completed\" prompt=\"x > y\">\nSaved /p/pickle.png\n</background-result>",
            "metadata": {"source": "image_generate", "jobID": "img_1", "state": "completed"}, "time": {"created": 1900}})),
        21 => s.message("msg_10", "synthetic", 10, 2000, serde_json::json!({
            "text": "<background-result kind=\"codemode\" id=\"cm_1\" state=\"cancelled\">\nInterrupted\n</background-result>",
            "metadata": {"source": "codemode", "jobID": "cm_1", "state": "cancelled"}, "time": {"created": 2000}})),
        22 => s.message("msg_11", "assistant", 11, 2100, v2_assistant(2100, false)),
        // A command and a description holding quotes, which opencode
        // writes into the end's tag unescaped.
        23 => s.part("msg_11", 0, 2101, v2_tool("call_sh2", "shell",
            serde_json::json!({"status": "completed", "input": {"command": "git commit -m \"fix it\"", "background": true},
                "content": [{"type": "text", "text": "Command moved to the background (shell ID: sh_2)."}],
                "metadata": {"shellID": "sh_2", "status": "running"}}), 2101)),
        24 => s.part("msg_11", 1, 2102, v2_tool("call_sub2", "subagent",
            serde_json::json!({"status": "completed", "input": {"description": "review \"parser\"", "prompt": "look"},
                "content": [{"type": "text", "text": "The subagent is working in the background (sessionID: ses_child2)."}],
                "metadata": {"sessionID": "ses_child2", "status": "running"}}), 2102)),
        25 => s.message("msg_11", "assistant", 11, 2150, v2_assistant(2100, true)),
        26 => s.message("msg_12", "synthetic", 12, 2200, serde_json::json!({
            "text": "<background-result kind=\"shell\" id=\"job_2\" state=\"completed\" command=\"git commit -m \"fix it\"\">\n[main 1a2b3c] fix it\n</background-result>",
            "metadata": {"source": "shell", "shellID": "sh_2", "jobID": "job_2", "state": "completed"}, "time": {"created": 2200}})),
        27 => s.message("msg_13", "synthetic", 13, 2300, serde_json::json!({
            "text": "<background-result kind=\"subagent\" sessionID=\"ses_child2\" state=\"completed\" description=\"review \"parser\"\">\nAll good.\n</background-result>",
            "metadata": {"source": "subagent", "childID": "ses_child2", "state": "completed"}, "time": {"created": 2300}})),
        _ => return false,
    }
    true
}

fn v2_replay(migrated: bool) {
    let s = V2::new(migrated);
    let mut w = ConversationWatcher::new(s.manager(), "ses_v2".into());
    let mut c = Consumer::default();
    let mut late: Option<(ConversationWatcher, Consumer)> = None;
    let (mut step, mut removed) = (0, 0);
    while v2_script(&s, step) {
        let events = w.poll().unwrap();
        removed += events.iter().filter(|e| e.removed().is_some()).count();
        c.take(events);
        let whole = s.whole();
        assert_eq!(
            json(&c.turns),
            json(&whole),
            "after step {step} (migrated: {migrated})"
        );
        if let Some((w2, c2)) = late.as_mut() {
            c2.take(w2.poll().unwrap());
            assert_eq!(json(&c2.turns), json(&whole), "skipping, after step {step}");
        }
        if step == 6 {
            let mut w2 = ConversationWatcher::new(s.manager(), "ses_v2".into());
            assert_eq!(w2.skip_existing().unwrap(), whole.len());
            late = Some((w2, Consumer::seeded(whole)));
        }
        step += 1;
    }
    assert_eq!(removed, 2, "the reverted user and assistant turns");
    assert!(w.poll().unwrap().is_empty(), "idle");

    let view = s.manager().load_conversation("", "ses_v2").unwrap();
    let work: Vec<(&str, &str, Option<BackgroundStatus>)> = view
        .background_work()
        .map(|(call, w)| {
            (
                call.id.as_str(),
                w.id.as_str(),
                w.finished.as_ref().map(|f| f.status.clone()),
            )
        })
        .collect();
    assert_eq!(
        work,
        [
            ("call_sub", "ses_child", Some(BackgroundStatus::Completed)),
            ("call_sh", "sh_1", Some(BackgroundStatus::Failed)),
            ("call_cm", "cm_1", Some(BackgroundStatus::Stopped)),
            ("call_img", "img_1", Some(BackgroundStatus::Completed)),
            ("call_sh2", "sh_2", Some(BackgroundStatus::Completed)),
            ("call_sub2", "ses_child2", Some(BackgroundStatus::Completed)),
        ]
    );
    let msg2 = view.turns().find(|t| t.id == "msg_02").unwrap();
    assert_eq!(msg2.text, "On it.");
    assert_eq!(msg2.thinking.as_deref(), Some("plan"));
    assert_eq!(msg2.token_usage.as_ref().unwrap().output_tokens, Some(6));
    assert!(view.events().any(|e| e.event_type == "idle"));
    let img = view
        .background_work()
        .find(|(c, _)| c.id == "call_img")
        .and_then(|(_, w)| w.finished.as_ref()?.summary.clone());
    assert_eq!(img.as_deref(), Some("Saved /p/pickle.png"));
}

#[test]
fn a_current_schema_session_agrees_after_every_write() {
    v2_replay(false);
}

#[test]
fn a_migrated_store_reads_a_session_from_the_current_schema() {
    v2_replay(true);
}

#[test]
fn the_current_schema_is_listed_and_preferred_over_a_copy_in_the_old() {
    let s = V2::new(true);
    s.message("msg_01", "user", 1, 1100, v2_user("hello v2", 1100));
    // The same session copied into the old tables, older.
    s.conn
        .execute(
            "INSERT INTO session (id, project_id, slug, directory, title, version, time_created, time_updated)
             VALUES ('ses_v2', 'proj', 'demo', ?1, 'Old', '1.0.0', 900, 900)",
            params![DIR],
        )
        .unwrap();
    let mgr = s.manager();
    let ids = mgr.list_conversations("").unwrap();
    assert_eq!(ids, ["ses_v2"]);
    let metas = mgr.list_metadata("").unwrap();
    assert_eq!(metas.len(), 1);
    assert_eq!(metas[0].message_count, 1);
    let view = mgr.load_conversation("", "ses_v2").unwrap();
    assert_eq!(view.turns().next().unwrap().text, "hello v2");
    // A store with only the current schema lists and reads too.
    let only = V2::new(false);
    only.message("msg_01", "user", 1, 1100, v2_user("hi", 1100));
    assert_eq!(only.manager().list_conversations("").unwrap(), ["ses_v2"]);
    assert_eq!(only.whole().len(), 1);
}

/// One `CREATE TABLE` statement of opencode's DDL.
fn ddl_table(name: &str) -> String {
    let from = SCHEMA_V2.find(&format!("CREATE TABLE `{name}` (")).unwrap();
    let to = from + SCHEMA_V2[from..].find(");").unwrap() + 2;
    SCHEMA_V2[from..to].to_string()
}

/// opencode upgraded while a session is watched: it copies the session
/// into the current schema and writes there from then on. The watcher
/// keeps what the older tables gave, as a whole read does, and follows
/// what opencode writes after the copy.
#[test]
fn a_session_copied_into_the_current_schema_mid_watch_is_followed_there() {
    let (store, mut w, mut c) = two_messages();
    for t in ["session_v2", "session_message", "session_part"] {
        store.conn.execute_batch(&ddl_table(t)).unwrap();
    }
    store
        .conn
        .execute(
            "INSERT INTO session_v2 (id, project_id, slug, directory, title, version, time_created, time_updated)
             VALUES ('ses_1', 'proj', 'demo', ?1, 'Demo', '2.0.0', 1999, 3000)",
            params![DIR],
        )
        .unwrap();
    // The copy (its text differs, to show it is not what is read).
    for (id, seq, text) in [("msg_a", 0, "one (copy)"), ("msg_b", 1, "two (copy)")] {
        store
            .conn
            .execute(
                "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data)
                 VALUES (?1, 'ses_1', 'user', ?2, 3000, 3000, ?3)",
                params![id, seq, v2_user(text, 2000).to_string()],
            )
            .unwrap();
    }
    let events = w.poll().unwrap();
    assert!(events.is_empty(), "the copy is no news: {events:?}");
    // Written after the copy.
    store
        .conn
        .execute(
            "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data)
             VALUES ('msg_c', 'ses_1', 'user', 2, 3100, 3100, ?1)",
            params![v2_user("three", 3100).to_string()],
        )
        .unwrap();
    let events = w.poll().unwrap();
    assert!(
        matches!(events.as_slice(), [WatcherEvent::Turn(t)] if t.id == "msg_c" && t.parent_id.as_deref() == Some("msg_b")),
        "{events:?}"
    );
    c.take(events);
    let whole = store.whole();
    assert_eq!(json(&c.turns), json(&whole));
    assert_eq!(
        whole.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(),
        ["one", "two", "three"]
    );
    assert_eq!(w.seen_count(), 3);
    assert!(w.poll().unwrap().is_empty());
}
