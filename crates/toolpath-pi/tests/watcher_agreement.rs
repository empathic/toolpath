//! A watcher's turns agree with a whole read at every prefix.
//!
//! Each session is replayed into a file line by line — each line first
//! written in two halves, so a poll sees a line still being written — and
//! the watcher is polled after every write. A consumer that keeps the
//! watcher's turns, replacing each by id on `TurnUpdated`, must hold
//! exactly the turns `load_conversation` gives for the complete lines
//! written so far, in the same order. A second watcher started half way
//! with `skip_existing`, its consumer seeded from a whole read at that
//! point, must agree from then on.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use tempfile::TempDir;
use toolpath_convo::{ConversationProvider, Turn, WatcherEvent};
use toolpath_pi::{ConversationWatcher, PathResolver, PiConvo};

const PROJECT: &str = "/abs/proj";

fn fixture(rel: &str) -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    fs::read_to_string(root.join(rel)).unwrap()
}

/// A session that exercises the fold: a branch (two children of one
/// entry), entries that fold away (model and thinking-level changes, a
/// label, tool results), a delegation whose result comes several entries
/// later, two calls answered in reverse order, a result written before its
/// call, a bash execution, a custom message, a compaction.
fn tree_session() -> String {
    let usage = r#""usage":{"input":10,"output":5,"cacheRead":0,"cacheWrite":0,"totalTokens":15,"cost":{"input":0.0,"output":0.0,"cacheRead":0.0,"cacheWrite":0.0,"total":0.0}}"#;
    let assistant = |id: &str, parent: &str, ts: u32, content: &str| {
        format!(
            r#"{{"type":"message","id":"{id}","parentId":"{parent}","timestamp":"2026-04-16T10:00:{ts:02}Z","message":{{"role":"assistant","content":{content},"api":"anthropic","provider":"anthropic","model":"m",{usage},"stopReason":"toolUse","timestamp":{ts}}}}}"#
        )
    };
    let result = |id: &str, parent: &str, ts: u32, call: &str, text: &str| {
        format!(
            r#"{{"type":"message","id":"{id}","parentId":"{parent}","timestamp":"2026-04-16T10:00:{ts:02}Z","message":{{"role":"toolResult","toolCallId":"{call}","toolName":"x","content":[{{"type":"text","text":"{text}"}}],"isError":false,"timestamp":{ts}}}}}"#
        )
    };
    let user = |id: &str, parent: Option<&str>, ts: u32, text: &str| {
        let parent = parent
            .map(|p| format!(r#""parentId":"{p}","#))
            .unwrap_or_default();
        format!(
            r#"{{"type":"message","id":"{id}",{parent}"timestamp":"2026-04-16T10:00:{ts:02}Z","message":{{"role":"user","content":"{text}","timestamp":{ts}}}}}"#
        )
    };
    [
        r#"{"type":"session","version":3,"id":"tree","timestamp":"2026-04-16T10:00:00Z","cwd":"/abs/proj"}"#.to_string(),
        r#"{"type":"model_change","id":"c0","timestamp":"2026-04-16T10:00:01Z","provider":"anthropic","modelId":"m"}"#.to_string(),
        r#"{"type":"thinking_level_change","id":"c1","parentId":"c0","timestamp":"2026-04-16T10:00:02Z","thinkingLevel":"high"}"#.to_string(),
        user("u1", Some("c1"), 3, "start"),
        assistant(
            "a1",
            "u1",
            4,
            r#"[{"type":"text","text":"delegating"},{"type":"toolCall","id":"t-task","name":"task","arguments":{"prompt":"look around"}},{"type":"toolCall","id":"t-read","name":"read","arguments":{"path":"a.rs"}}]"#,
        ),
        result("r1", "a1", 5, "t-read", "fn a() {}"),
        r#"{"type":"label","id":"l1","parentId":"r1","timestamp":"2026-04-16T10:00:06Z","targetId":"a1","label":"here"}"#.to_string(),
        result("r2", "l1", 7, "t-task", "found three things"),
        assistant(
            "a2",
            "r2",
            8,
            r#"[{"type":"toolCall","id":"t-x","name":"write","arguments":{"path":"b.rs","content":"x"}},{"type":"toolCall","id":"t-y","name":"bash","arguments":{"command":"ls"}}]"#,
        ),
        result("r3", "a2", 9, "t-y", "b.rs"),
        result("r4", "r3", 10, "t-x", "written"),
        // A branch: a second child of u1.
        user("u2", Some("u1"), 11, "try another way"),
        result("r5", "u2", 12, "t-early", "early"),
        assistant(
            "a3",
            "r5",
            13,
            r#"[{"type":"toolCall","id":"t-early","name":"read","arguments":{"path":"c.rs"}}]"#,
        ),
        r#"{"type":"message","id":"b1","parentId":"a3","timestamp":"2026-04-16T10:00:14Z","message":{"role":"bashExecution","command":"ls","output":"a.rs","exitCode":0,"cancelled":false,"truncated":false,"timestamp":14}}"#.to_string(),
        r#"{"type":"custom_message","id":"cm1","parentId":"b1","timestamp":"2026-04-16T10:00:15Z","customType":"note","content":"a note","display":true}"#.to_string(),
        r#"{"type":"compaction","id":"k1","parentId":"cm1","timestamp":"2026-04-16T10:00:16Z","summary":"so far","firstKeptEntryId":"u2","tokensBefore":1000}"#.to_string(),
        assistant(
            "a4",
            "k1",
            17,
            r#"[{"type":"toolCall","id":"t-never","name":"read","arguments":{"path":"d.rs"}}]"#,
        ),
    ]
    .join("\n")
        + "\n"
}

struct Replay {
    _temp: TempDir,
    file: PathBuf,
    resolver: PathResolver,
}

impl Replay {
    fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let resolver = PathResolver::new().with_sessions_dir(temp.path().join("sessions"));
        let dir = resolver.project_dir(PROJECT);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("2026-04-16T10-00-00-000Z_replay.jsonl");
        Self {
            _temp: temp,
            file,
            resolver,
        }
    }

    fn convo(&self) -> PiConvo {
        PiConvo::with_resolver(self.resolver.clone())
    }

    fn watcher(&self) -> ConversationWatcher {
        ConversationWatcher::new(self.convo(), PROJECT.into(), "replay".into())
    }

    fn append(&self, text: &str) {
        let mut f = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.file)
            .unwrap();
        f.write_all(text.as_bytes()).unwrap();
    }

    /// The turns of a whole read of `complete`, written to this replay's
    /// file (the watched file may hold a line still being written, which a
    /// whole read rejects).
    fn whole(&self, complete: &str) -> Vec<Turn> {
        if complete.is_empty() {
            return Vec::new();
        }
        fs::write(&self.file, complete).unwrap();
        self.convo()
            .load_conversation(PROJECT, "replay")
            .unwrap()
            .turns()
            .cloned()
            .collect()
    }
}

/// `Turn` has no `PartialEq`; its JSON says everything it holds.
fn json(turns: &[Turn]) -> serde_json::Value {
    serde_json::to_value(turns).unwrap()
}

#[derive(Default)]
struct Consumer {
    turns: Vec<Turn>,
}

impl Consumer {
    fn take(&mut self, events: Vec<WatcherEvent>) -> usize {
        let mut updates = 0;
        for event in events {
            let turn = match event {
                WatcherEvent::Turn(turn) | WatcherEvent::TurnUpdated(turn) => turn,
                WatcherEvent::TurnRemoved(id) => {
                    self.turns.retain(|t| t.id != id);
                    continue;
                }
                WatcherEvent::Progress { .. } => continue,
                _ => continue,
            };
            match self.turns.iter_mut().find(|t| t.id == turn.id) {
                Some(have) => {
                    *have = *turn;
                    updates += 1;
                }
                None => self.turns.push(*turn),
            }
        }
        updates
    }
}

/// Replay `session`, checking agreement after every poll. Returns the
/// number of polls and updates seen.
fn replay(session: &str) -> (usize, usize) {
    let lines: Vec<&str> = session.split_inclusive('\n').collect();
    let mid = lines.len() / 2;
    let r = Replay::new();
    let mirror = Replay::new();
    let mut watcher = r.watcher();
    let mut live = Consumer::default();
    let mut skipping: Option<(ConversationWatcher, Consumer)> = None;
    let mut complete = String::new();
    let (mut polls, mut updates) = (0, 0);
    for (i, line) in lines.iter().enumerate() {
        let (a, b) = line.split_at(line.len() / 2);
        for (part, done) in [(a, false), (b, true)] {
            r.append(part);
            if done {
                complete.push_str(line);
            }
            let want = mirror.whole(&complete);
            updates += live.take(watcher.poll().unwrap());
            polls += 1;
            assert_eq!(
                json(&live.turns),
                json(&want),
                "from the start, line {i}, done {done}"
            );
            if let Some((w, c)) = skipping.as_mut() {
                updates += c.take(w.poll().unwrap());
                assert_eq!(
                    json(&c.turns),
                    json(&want),
                    "from the skip, line {i}, done {done}"
                );
            }
        }
        if i + 1 == mid {
            let mut w = r.watcher();
            w.skip_existing().unwrap();
            let c = Consumer {
                turns: mirror.whole(&complete),
            };
            skipping = Some((w, c));
        }
    }
    (polls, updates)
}

#[test]
fn the_watcher_agrees_with_a_whole_read_on_the_basic_fixture() {
    replay(&fixture("tests/fixtures/basic_session.jsonl"));
}

#[test]
fn the_watcher_agrees_with_a_whole_read_on_the_compacted_fixture() {
    replay(&fixture("tests/fixtures/compacted_session.jsonl"));
}

#[test]
fn the_watcher_agrees_with_a_whole_read_on_the_real_fixture() {
    let (polls, updates) = replay(&fixture("../../test-fixtures/pi/convo.jsonl"));
    assert!(polls > 40);
    assert!(updates > 0, "late results reach turns already emitted");
}

#[test]
fn the_watcher_agrees_with_a_whole_read_on_a_branching_session() {
    let session = tree_session();
    // Every line is one the reader knows: none is skipped as unknown.
    for line in session.lines() {
        serde_json::from_str::<toolpath_pi::Entry>(line).unwrap();
    }
    let (_, updates) = replay(&session);
    assert!(updates >= 3);
}

// ── The edges ─────────────────────────────────────────────────────────

const HEADER: &str = r#"{"type":"session","version":3,"id":"replay","timestamp":"2026-04-16T10:00:00Z","cwd":"/abs/proj"}"#;

fn user(id: &str, parent: &str, text: &str) -> String {
    format!(
        r#"{{"type":"message","id":"{id}","parentId":"{parent}","timestamp":"2026-04-16T10:00:01Z","message":{{"role":"user","content":"{text}","timestamp":1}}}}"#
    )
}

fn call(id: &str, parent: &str, call: &str) -> String {
    format!(
        r#"{{"type":"message","id":"{id}","parentId":"{parent}","timestamp":"2026-04-16T10:00:02Z","message":{{"role":"assistant","content":[{{"type":"toolCall","id":"{call}","name":"read","arguments":{{"path":"a.rs"}}}}],"api":"anthropic","provider":"anthropic","model":"m","usage":{{"input":1,"output":1,"cacheRead":0,"cacheWrite":0,"totalTokens":2,"cost":{{"input":0.0,"output":0.0,"cacheRead":0.0,"cacheWrite":0.0,"total":0.0}}}},"stopReason":"toolUse","timestamp":2}}}}"#
    )
}

fn result(id: &str, parent: &str, call: &str, text: &str) -> String {
    format!(
        r#"{{"type":"message","id":"{id}","parentId":"{parent}","timestamp":"2026-04-16T10:00:03Z","message":{{"role":"toolResult","toolCallId":"{call}","toolName":"read","content":[{{"type":"text","text":"{text}"}}],"isError":false,"timestamp":3}}}}"#
    )
}

/// Write `lines` one poll at a time (in byte halves), checking agreement
/// after every poll against a whole read of the complete lines.
fn agree_line_by_line(lines: &[String]) {
    let r = Replay::new();
    let mirror = Replay::new();
    let mut w = r.watcher();
    let mut c = Consumer::default();
    let mut complete = String::new();
    for (i, line) in lines.iter().enumerate() {
        let bytes = line.as_bytes();
        let half = bytes.len() / 2;
        for (part, done) in [(&bytes[..half], false), (&bytes[half..], true)] {
            let mut f = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&r.file)
                .unwrap();
            f.write_all(part).unwrap();
            if done {
                complete.push_str(line);
            }
            c.take(w.poll().unwrap());
            assert_eq!(
                json(&c.turns),
                json(&mirror.whole(&complete)),
                "line {i}, done {done}"
            );
        }
    }
}

#[test]
fn a_torn_line_is_skipped_and_the_session_goes_on() {
    // Pi crashed mid-line; on resume it ends the line with a newline and
    // appends after it.
    let torn = &user("m2", "m1", "torn")[..30];
    let lines = vec![
        format!("{HEADER}\n"),
        format!("{}\n", user("m1", "", "go")),
        format!("{torn}\n"),
        format!("{}\n", user("m3", "m1", "resumed")),
    ];
    agree_line_by_line(&lines);
    let r = Replay::new();
    r.append(&lines.concat());
    let mut w = r.watcher();
    let ids: Vec<String> = w
        .poll()
        .unwrap()
        .iter()
        .filter_map(|e| e.as_turn().map(|t| t.id.clone()))
        .collect();
    assert_eq!(ids, ["m1", "m3"]);
}

#[test]
fn a_second_result_before_the_next_user_turn_updates_the_turn() {
    let lines = vec![
        format!("{HEADER}\n"),
        format!("{}\n", user("m1", "", "go")),
        format!("{}\n", call("m2", "m1", "tc-1")),
        format!("{}\n", result("m3", "m2", "tc-1", "first")),
        format!("{}\n", result("m4", "m3", "tc-1", "second")),
        format!("{}\n", user("m5", "m4", "next")),
    ];
    agree_line_by_line(&lines);
}

#[test]
fn a_rewrite_that_drops_turns_removes_them() {
    let r = Replay::new();
    let full = [
        format!("{HEADER}\n"),
        format!("{}\n", user("m1", "", "go")),
        format!("{}\n", call("m2", "m1", "tc-1")),
        format!("{}\n", result("m3", "m2", "tc-1", "ok")),
        format!("{}\n", user("m4", "m3", "more")),
    ]
    .concat();
    r.append(&full);
    let mut w = r.watcher();
    let mut c = Consumer::default();
    c.take(w.poll().unwrap());
    assert_eq!(c.turns.len(), 3);
    // Pi rewrites the file (a migration) without the last turn.
    let shorter = [
        format!("{HEADER}\n"),
        format!("{}\n", user("m1", "", "go")),
        format!("{}\n", call("m2", "m1", "tc-1")),
    ]
    .concat();
    fs::write(&r.file, &shorter).unwrap();
    let events = w.poll().unwrap();
    let removed: Vec<&str> = events.iter().filter_map(|e| e.removed()).collect();
    assert_eq!(removed, ["m4"]);
    c.take(events);
    assert_eq!(json(&c.turns), json(&Replay::new().whole(&shorter)));
}
