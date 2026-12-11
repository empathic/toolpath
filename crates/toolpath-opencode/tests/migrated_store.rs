//! A session opencode copied into its current schema derives the document
//! it derived from the older tables before the current schema was read.
//!
//! `fixtures/migrated_store.sql` is a store opencode migrated: one session
//! in the older `session` / `message` / `part` tables with snapshots, and
//! the copy opencode's migration wrote of it into `session_v2` /
//! `session_message`. The fixture is opencode's migration
//! (`transformSession`) applied by hand to the older rows.
//!
//! `fixtures/migrated_store.baseline.json` is what toolpath 05aae5c7
//! (before the current schema was read) derived from the older tables,
//! with the same snapshot repository: its own `derive_path_with_resolver`,
//! as path-cli called it then. That commit's workspace, checked out
//! outside the repository, ran a 40-line example that builds this same
//! store and snapshot repository and prints
//! `serde_json::to_string_pretty(&path)`. Kept as provenance.
//!
//! `fixtures/migrated_store.expected.json` is what the older tables derive
//! now: the baseline with the file-change attribution fixed (a read makes
//! no change; an edit's change keeps the snapshot diff; files are listed
//! once, relative), which [`the_expected_document_is_the_baseline_with_attribution_fixed`]
//! pins to exactly those differences. A migrated session derives it
//! whether read from the older tables or not.
//!
//! Beyond the copy, what opencode writes after the upgrade is read from the
//! current schema, its file changes diffed from its `snapshot` references
//! in the same repository; the watcher agrees with the whole read
//! throughout.

use std::path::{Path, PathBuf};

use rusqlite::Connection;
use tempfile::TempDir;
use toolpath_convo::{ConversationProvider, Turn, WatcherEvent};
use toolpath_opencode::derive::{DeriveConfig, derive_path_with_resolver, derive_session};
use toolpath_opencode::{ConversationWatcher, OpencodeConvo, PathResolver};

const SCHEMA_V2: &str = include_str!("fixtures/current_schema.sql");
const STORE: &str = include_str!("fixtures/migrated_store.sql");
const BASELINE: &str = include_str!("fixtures/migrated_store.baseline.json");
const EXPECTED: &str = include_str!("fixtures/migrated_store.expected.json");

/// A snapshot tree holding `files`, written into the repo; its id.
fn tree(repo: &git2::Repository, files: &[(&str, &str)]) -> String {
    let mut b = repo.treebuilder(None).unwrap();
    for (name, body) in files {
        let blob = repo.blob(body.as_bytes()).unwrap();
        b.insert(name, blob, 0o100644).unwrap();
    }
    b.write().unwrap().to_string()
}

struct Store {
    _temp: TempDir,
    home: PathBuf,
    data: PathBuf,
    conn: Connection,
    /// The snapshot trees, `{S0}` to `{S3}`.
    trees: [String; 4],
}

/// Where the fixture's copy into the current schema starts.
const COPY: &str = "-- ── The copy in the current schema";

impl Store {
    /// The fixture, with its snapshot repository; `edit` runs on the SQL
    /// before it is loaded.
    fn new(edit: impl FnOnce(String) -> String) -> Self {
        let temp = TempDir::new().unwrap();
        let home = temp.path().to_path_buf();
        let data = home.join(".local/share/opencode");
        std::fs::create_dir_all(&data).unwrap();
        let resolver = PathResolver::new().with_home(&home).with_data_dir(&data);
        let gitdir = resolver
            .snapshot_gitdir("proj", Path::new("/work/demo"))
            .unwrap();
        let repo = git2::Repository::init_bare(gitdir).unwrap();
        let s0 = tree(&repo, &[("hello.txt", "hello\n"), ("README.md", "demo\n")]);
        let s1 = tree(
            &repo,
            &[("hello.txt", "hello, world\n"), ("README.md", "demo\n")],
        );
        let s2 = tree(
            &repo,
            &[
                ("hello.txt", "hello, world\n"),
                ("README.md", "demo\n"),
                ("notes.md", "note\n"),
            ],
        );
        // Written after the upgrade: the greeting changed again.
        let s3 = tree(
            &repo,
            &[
                ("hello.txt", "hello, world!\n"),
                ("README.md", "demo\n"),
                ("notes.md", "note\n"),
            ],
        );
        let conn = Connection::open(data.join("opencode.db")).unwrap();
        conn.execute_batch(SCHEMA_V2).unwrap();
        let store = Self {
            _temp: temp,
            home,
            data,
            conn,
            trees: [s0, s1, s2, s3],
        };
        store.load(&edit(STORE.to_string()));
        store
    }

    /// Run `sql` with the snapshot ids filled in.
    fn load(&self, sql: &str) {
        let mut sql = sql.to_string();
        for (i, t) in self.trees.iter().enumerate() {
            sql = sql.replace(&format!("{{S{i}}}"), t);
        }
        self.conn.execute_batch(&sql).unwrap();
    }

    fn resolver(&self) -> PathResolver {
        PathResolver::new()
            .with_home(&self.home)
            .with_data_dir(&self.data)
    }

    fn manager(&self) -> OpencodeConvo {
        OpencodeConvo::with_resolver(self.resolver())
    }

    fn whole(&self) -> Vec<Turn> {
        self.manager()
            .load_conversation("", "ses_mig")
            .unwrap()
            .turns()
            .cloned()
            .collect()
    }
}

/// What opencode writes into the current schema after the upgrade, one
/// write at a time: a user message, and an assistant message (streamed
/// into part rows) whose shell command edits the greeting, its `snapshot`
/// from `{S2}` to `{S3}`.
const AFTER: &[&str] = &[
    r#"INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data)
       VALUES ('msg_08', 'ses_mig', 'user', 8, 5000, 5000, '{"text":"Add an exclamation mark.","time":{"created":5000}}')"#,
    r#"INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data)
       VALUES ('msg_09', 'ses_mig', 'assistant', 9, 5010, 5010, '{"agent":"build","model":{"providerID":"anthropic","id":"claude-sonnet-4-6","variant":"default"},"content":[],"snapshot":{"start":"{S2}"},"time":{"created":5010}}')"#,
    r#"INSERT INTO session_part (message_id, session_id, ordinal, type, time_created, time_updated, data)
       VALUES ('msg_09', 'ses_mig', 0, 'tool', 5011, 5011, '{"type":"tool","id":"call_sh","name":"shell","state":{"status":"running","input":{"command":"sed -i.bak s/world/world!/ hello.txt","description":"Edit the greeting"}},"time":{"created":5011}}')"#,
    r#"UPDATE session_part SET time_updated = 5020, data = '{"type":"tool","id":"call_sh","name":"shell","state":{"status":"completed","input":{"command":"sed -i.bak s/world/world!/ hello.txt","description":"Edit the greeting"},"content":[{"type":"text","text":""}],"metadata":{"exit":0}},"time":{"created":5011,"completed":5020}}'
       WHERE message_id = 'msg_09' AND ordinal = 0"#,
    r#"INSERT INTO session_part (message_id, session_id, ordinal, type, time_created, time_updated, data)
       VALUES ('msg_09', 'ses_mig', 1, 'text', 5021, 5021, '{"type":"text","text":"Done: hello, world!"}')"#,
    r#"UPDATE session_message SET time_updated = 5030, data = '{"agent":"build","model":{"providerID":"anthropic","id":"claude-sonnet-4-6","variant":"default"},"content":[],"snapshot":{"start":"{S2}","end":"{S3}","files":["hello.txt"]},"finish":"stop","tokens":{"input":7,"output":5,"reasoning":0,"cache":{"read":240,"write":0}},"time":{"created":5010,"completed":5030}}'
       WHERE id = 'msg_09'"#,
    "UPDATE session_v2 SET time_updated = 5030 WHERE id = 'ses_mig'",
];

fn expected() -> serde_json::Value {
    serde_json::from_str(EXPECTED).unwrap()
}

#[test]
fn the_older_tables_still_derive_what_they_did() {
    let store = Store::new(|s| s);
    let session = store.manager().read_session("ses_mig").unwrap();
    let path = derive_path_with_resolver(&session, &DeriveConfig::default(), &store.resolver());
    assert_eq!(serde_json::to_value(&path).unwrap(), expected());
}

#[test]
fn the_current_schema_copy_derives_what_the_older_tables_did() {
    let store = Store::new(|s| s);
    let path = derive_session(&store.manager(), "ses_mig", &DeriveConfig::default()).unwrap();
    let got = serde_json::to_value(&path).unwrap();
    assert_eq!(
        got,
        expected(),
        "got:\n{}",
        serde_json::to_string_pretty(&got).unwrap()
    );
}

/// The expected document is 05aae5c7's with the tool-input fallback's
/// mistakes fixed, and nothing else: msg_02's `read` makes no change, the
/// `edit` in msg_03 keeps the snapshot diff of `hello.txt` (attributed to
/// it), and `files_changed` names each file once, relative to the session.
#[test]
fn the_expected_document_is_the_baseline_with_attribution_fixed() {
    let mut patched: serde_json::Value = serde_json::from_str(BASELINE).unwrap();
    let want = expected();
    let at = |doc: &serde_json::Value, id: &str| {
        doc["steps"]
            .as_array()
            .unwrap()
            .iter()
            .position(|s| s["step"]["id"] == id)
            .unwrap()
    };
    // msg_02: the read's "touch" change is gone.
    let i = at(&patched, "msg_02");
    let removed = patched["steps"][i]["change"]
        .as_object_mut()
        .unwrap()
        .remove("hello.txt")
        .unwrap();
    assert_eq!(removed["structural"]["tool"], "read");
    // msg_03: the edit's change carries the snapshot diff, attributed.
    let i = at(&patched, "msg_03");
    let hello = &mut patched["steps"][i]["change"]["hello.txt"];
    assert!(hello.get("raw").is_none(), "05aae5c7 lost the diff");
    hello["raw"] = serde_json::json!(
        "diff --git a/hello.txt b/hello.txt\nindex ce01362..4b5fa63 100644\n--- a/hello.txt\n+++ b/hello.txt\n@@ -1 +1 @@\n-hello\n+hello, world\n"
    );
    assert_eq!(hello["structural"]["tool_id"], "call_edit");
    assert_eq!(hello["structural"]["operation"], "update");
    // Each file once, as the document keys it.
    assert_eq!(
        patched["meta"]["files_changed"],
        serde_json::json!([
            "/work/demo/hello.txt",
            "hello.txt",
            "notes.md",
            "/work/demo/build/out.txt"
        ])
    );
    patched["meta"]["files_changed"] =
        serde_json::json!(["hello.txt", "notes.md", "build/out.txt"]);
    assert_eq!(patched, want);
}

/// A session of the current schema alone: each file-writing call is
/// attributed the snapshot diff's change of the file it names, whether it
/// names it by absolute or relative path; a read makes no change; a write
/// the diff does not cover (a gitignored path) gets one from the call. A
/// previous snapshot the repository does not hold is skipped.
#[test]
fn current_schema_calls_are_attributed_their_snapshot_diffs() {
    let store = Store::new(|s| s);
    let tool = |id: &str, name: &str, input: serde_json::Value| {
        serde_json::json!({"type": "tool", "id": id, "name": name, "state": {"status": "completed", "input": input,
            "content": [{"type": "text", "text": "ok"}]}, "time": {"created": 1, "completed": 2}})
    };
    let assistant = |content: Vec<serde_json::Value>, start: &str, end: &str| {
        serde_json::json!({"agent": "build", "model": {"providerID": "p", "id": "m"}, "content": content,
            "snapshot": {"start": start, "end": end}, "finish": "stop", "time": {"created": 1}})
            .to_string()
    };
    let rows = [
        (
            "c1",
            "user",
            serde_json::json!({"text": "go", "time": {"created": 1}}).to_string(),
        ),
        // Its snapshot is in no repository here (one the session moved
        // from): the next diff starts from that message's own `start`.
        (
            "c1b",
            "assistant",
            assistant(
                vec![],
                "dead00000000000000000000000000000000beef",
                "dead00000000000000000000000000000000beef",
            ),
        ),
        (
            "c2",
            "assistant",
            assistant(
                vec![
                    tool(
                        "t_read",
                        "read",
                        serde_json::json!({"path": "/work/demo/hello.txt"}),
                    ),
                    tool(
                        "t_edit",
                        "edit",
                        serde_json::json!({"path": "/work/demo/hello.txt", "oldString": "hello", "newString": "hello, world"}),
                    ),
                ],
                "{S0}",
                "{S1}",
            ),
        ),
        (
            "c3",
            "assistant",
            assistant(
                vec![
                    tool(
                        "t_note",
                        "write",
                        serde_json::json!({"path": "notes.md", "content": "note\n"}),
                    ),
                    tool(
                        "t_build",
                        "write",
                        serde_json::json!({"path": "/work/demo/build/x.txt", "content": "x"}),
                    ),
                ],
                "{S1}",
                "{S2}",
            ),
        ),
        (
            "c4",
            "assistant",
            assistant(
                vec![tool(
                    "t_edit2",
                    "edit",
                    serde_json::json!({"path": "hello.txt", "oldString": "world", "newString": "world!"}),
                )],
                "{S2}",
                "{S3}",
            ),
        ),
    ];
    store.load(
        "INSERT INTO session_v2 (id, project_id, slug, directory, title, version, time_created, time_updated)
         VALUES ('ses_cur', 'proj', 'cur', '/work/demo', 'Current', '2.0.0', 1, 1);",
    );
    for (seq, (id, kind, data)) in rows.iter().enumerate() {
        store.load(&format!(
            "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data)
             VALUES ('{id}', 'ses_cur', '{kind}', {seq}, {seq}, {seq}, '{}');",
            data.replace('\'', "''")
        ));
    }
    let path = derive_session(&store.manager(), "ses_cur", &DeriveConfig::default()).unwrap();
    let doc = serde_json::to_value(&path).unwrap();
    let changes = |id: &str| {
        let step = doc["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["step"]["id"] == id)
            .unwrap();
        file_changes(step)
    };
    let c2 = changes("c2");
    assert_eq!(
        c2.as_object().unwrap().len(),
        1,
        "the read makes none: {c2}"
    );
    assert_eq!(c2["hello.txt"]["structural"]["tool_id"], "t_edit");
    assert!(
        c2["hello.txt"]["raw"]
            .as_str()
            .unwrap()
            .contains("+hello, world\n")
    );
    let c3 = changes("c3");
    assert_eq!(c3["notes.md"]["structural"]["tool_id"], "t_note");
    assert_eq!(c3["notes.md"]["structural"]["operation"], "add");
    assert!(c3["notes.md"]["raw"].as_str().unwrap().contains("+note"));
    assert_eq!(c3["build/x.txt"]["structural"]["tool_id"], "t_build");
    assert!(
        c3["build/x.txt"].get("raw").is_none(),
        "no snapshot holds it"
    );
    let c4 = changes("c4");
    assert_eq!(c4["hello.txt"]["structural"]["tool_id"], "t_edit2");
    assert!(
        c4["hello.txt"]["raw"]
            .as_str()
            .unwrap()
            .contains("+hello, world!")
    );
    assert_eq!(
        doc["meta"]["files_changed"],
        serde_json::json!(["hello.txt", "notes.md", "build/x.txt"])
    );
}

/// A step's file changes: every artifact but the conversation.
fn file_changes(step: &serde_json::Value) -> serde_json::Value {
    let mut change = step["change"].as_object().unwrap().clone();
    change.retain(|k, _| !k.starts_with("opencode://"));
    serde_json::Value::Object(change)
}

/// opencode may drop the older tables one day: the copy alone then gives
/// the same file changes, from its `snapshot` references, step by step.
#[test]
fn the_copy_alone_gives_the_same_file_changes() {
    let store = Store::new(|s| s + "DELETE FROM part; DELETE FROM message; DELETE FROM session;");
    let path = derive_session(&store.manager(), "ses_mig", &DeriveConfig::default()).unwrap();
    let got = serde_json::to_value(&path).unwrap();
    let want = expected();
    for step in want["steps"].as_array().unwrap() {
        let id = &step["step"]["id"];
        let ours = got["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| &s["step"]["id"] == id)
            .unwrap_or_else(|| panic!("no step {id}"));
        assert_eq!(file_changes(ours), file_changes(step), "step {id}");
    }
    assert_eq!(got["meta"]["files_changed"], want["meta"]["files_changed"]);
    assert!(
        file_changes(&want["steps"][5])["notes.md"]["raw"]
            .as_str()
            .unwrap()
            .contains("+note"),
        "the fixture has a snapshot diff to compare"
    );
}

/// What opencode writes after the copy follows the older tables' steps:
/// chained to their last turn, its snapshot diff starting where theirs
/// ended.
#[test]
fn what_opencode_writes_after_the_copy_follows_it() {
    let store = Store::new(|s| s);
    for sql in AFTER {
        store.load(sql);
    }
    let path = derive_session(&store.manager(), "ses_mig", &DeriveConfig::default()).unwrap();
    let got = serde_json::to_value(&path).unwrap();
    let want = expected();
    let steps = got["steps"].as_array().unwrap();
    assert_eq!(
        &steps[..7],
        want["steps"].as_array().unwrap().as_slice(),
        "the older tables' steps are unchanged"
    );
    let ids: Vec<&str> = steps[7..]
        .iter()
        .map(|s| s["step"]["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        ["msg_08", "msg_09"],
        "the notice the copy added is not read"
    );
    assert_eq!(steps[7]["step"]["parents"], serde_json::json!(["msg_07"]));
    assert_eq!(steps[8]["step"]["parents"], serde_json::json!(["msg_08"]));
    let hello = &steps[8]["change"]["hello.txt"];
    let raw = hello["raw"].as_str().expect("a snapshot diff");
    assert!(
        raw.contains("-hello, world\n+hello, world!"),
        "diffed from {{S2}}, where the older tables ended: {raw}"
    );
    assert_eq!(got["path"]["head"], "msg_09");
}

/// Turns compare by their serialized form.
fn json(turns: &[Turn]) -> serde_json::Value {
    serde_json::to_value(turns).unwrap()
}

/// A watcher on the session from before the upgrade, through the copy, to
/// what opencode writes after it, agrees with a whole read after every
/// write.
#[test]
fn a_watcher_agrees_through_the_upgrade() {
    let at = STORE.find(COPY).unwrap();
    let store = Store::new(|s| s[..at].to_string());
    let mut w = ConversationWatcher::new(store.manager(), "ses_mig".into());
    let mut turns: Vec<Turn> = Vec::new();
    let take = |turns: &mut Vec<Turn>, events: Vec<WatcherEvent>| {
        for e in events {
            match e {
                WatcherEvent::Turn(t) | WatcherEvent::TurnUpdated(t) => {
                    match turns.iter_mut().find(|h| h.id == t.id) {
                        Some(h) => *h = *t,
                        None => turns.push(*t),
                    }
                }
                WatcherEvent::TurnRemoved(id) => turns.retain(|t| t.id != id),
                WatcherEvent::Progress { .. } => {}
                _ => {}
            }
        }
    };
    take(&mut turns, w.poll().unwrap());
    assert_eq!(json(&turns), json(&store.whole()), "before the upgrade");
    assert_eq!(turns.len(), 7);

    store.load(&STORE[at..]);
    let events = w.poll().unwrap();
    assert!(events.is_empty(), "the copy is no news: {events:?}");
    assert_eq!(json(&turns), json(&store.whole()), "after the copy");

    for (i, sql) in AFTER.iter().enumerate() {
        store.load(sql);
        take(&mut turns, w.poll().unwrap());
        assert_eq!(json(&turns), json(&store.whole()), "after write {i}");
    }
    assert!(
        turns
            .last()
            .unwrap()
            .file_mutations
            .iter()
            .any(|m| m.path == "hello.txt" && m.raw_diff.is_some())
    );
    assert!(w.poll().unwrap().is_empty(), "idle");

    // A watcher started after the upgrade agrees too.
    let mut late = ConversationWatcher::new(store.manager(), "ses_mig".into());
    let mut from_late: Vec<Turn> = Vec::new();
    take(&mut from_late, late.poll().unwrap());
    assert_eq!(json(&from_late), json(&store.whole()));
    assert_eq!(late.seen_count(), 9);
}

/// Right after the upgrade the person reverts the last exchange (opencode
/// deletes those rows of the copy, and the notice after them) and goes
/// on. What follows continues from the copy's last surviving row, with
/// its snapshot diff from the older tables' last snapshot up to there;
/// the reverted turns stay, as dead ends. A watcher agrees throughout.
#[test]
fn a_revert_right_after_the_upgrade_continues_from_where_it_reverted_to() {
    let at = STORE.find(COPY).unwrap();
    let store = Store::new(|s| s[..at].to_string());
    let mut w = ConversationWatcher::new(store.manager(), "ses_mig".into());
    let mut turns: Vec<Turn> = Vec::new();
    let take = |turns: &mut Vec<Turn>, events: Vec<WatcherEvent>| {
        for e in events {
            match e {
                WatcherEvent::Turn(t) | WatcherEvent::TurnUpdated(t) => {
                    match turns.iter_mut().find(|h| h.id == t.id) {
                        Some(h) => *h = *t,
                        None => turns.push(*t),
                    }
                }
                WatcherEvent::TurnRemoved(id) => turns.retain(|t| t.id != id),
                WatcherEvent::Progress { .. } => {}
                _ => {}
            }
        }
    };
    take(&mut turns, w.poll().unwrap());
    store.load(&STORE[at..]);
    let writes = [
        "DELETE FROM session_message WHERE session_id = 'ses_mig' AND seq >= 5",
        r#"INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data)
           VALUES ('msg_08', 'ses_mig', 'user', 5, 5000, 5000, '{"text":"Just the note, then.","time":{"created":5000}}')"#,
        r#"INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data)
           VALUES ('msg_09', 'ses_mig', 'assistant', 6, 5010, 5030, '{"agent":"build","model":{"providerID":"anthropic","id":"claude-sonnet-4-6"},"content":[{"type":"text","text":"Noted."}],"snapshot":{"start":"{S1}","end":"{S2}"},"finish":"stop","time":{"created":5010,"completed":5030}}')"#,
    ];
    for (i, sql) in writes.iter().enumerate() {
        store.load(sql);
        take(&mut turns, w.poll().unwrap());
        assert_eq!(json(&turns), json(&store.whole()), "after write {i}");
    }

    let path = derive_session(&store.manager(), "ses_mig", &DeriveConfig::default()).unwrap();
    let doc = serde_json::to_value(&path).unwrap();
    let step = |id: &str| {
        doc["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["step"]["id"] == id)
            .unwrap_or_else(|| panic!("no step {id}"))
            .clone()
    };
    assert_eq!(
        step("msg_08")["step"]["parents"],
        serde_json::json!(["msg_05"])
    );
    assert_eq!(
        step("msg_09")["step"]["parents"],
        serde_json::json!(["msg_08"])
    );
    assert!(
        step("msg_09")["change"]["notes.md"]["raw"]
            .as_str()
            .is_some_and(|r| r.contains("+note")),
        "diffed from {{S1}}, where msg_04 ended, not {{S2}}, where reverted msg_07 did"
    );
    assert_eq!(doc["path"]["head"], "msg_09");
    // The reverted turns are kept, off the head's ancestry.
    let ancestry = toolpath::v1::query::ancestors(&path.steps, &path.path.head);
    let on = |id: &str| ancestry.iter().any(|a| a.as_str() == id);
    step("msg_07");
    assert!(!on("msg_06") && !on("msg_07"));
    assert!(on("msg_05"));
}

/// A migrated session lists as many messages as a whole read reads: the
/// older tables' seven, not the copy's eight, then those written after.
#[test]
fn a_migrated_session_lists_the_messages_it_reads() {
    let store = Store::new(|s| s);
    let count = || {
        store
            .manager()
            .io()
            .read_metadata("ses_mig")
            .unwrap()
            .message_count
    };
    assert_eq!(count(), 7);
    for sql in AFTER {
        store.load(sql);
    }
    assert_eq!(count(), 9);
    let listed = store.manager().list_sessions().unwrap();
    assert_eq!(listed[0].message_count, 9);
}
