//! A watcher's turns agree with a whole read at every prefix.
//!
//! Each fixture is written out a line at a time (and once a line in two
//! halves), with a poll after every write. After every poll, a consumer
//! that replaces its copy of each turn by id must hold exactly the turns a
//! whole read of the file as it stands gives, in the same order. A second
//! watcher that skips what is written half way, seeded with the whole read
//! at that point, must agree from then on.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::Value;
use tempfile::TempDir;
use toolpath_convo::WatcherEvent;
use toolpath_copilot::{ConversationWatcher, CopilotConvo, EventReader, PathResolver, to_view};

/// The turns a consumer holds: ids in the order first seen, and the latest
/// copy of each.
#[derive(Default)]
struct Consumer {
    order: Vec<String>,
    turns: std::collections::HashMap<String, Value>,
}

impl Consumer {
    fn take(&mut self, events: Vec<WatcherEvent>) {
        for event in events {
            if let Some(id) = event.removed() {
                self.order.retain(|o| o != id);
                self.turns.remove(id);
            }
            if let Some(turn) = event.as_turn() {
                if !self.turns.contains_key(&turn.id) {
                    self.order.push(turn.id.clone());
                }
                self.turns
                    .insert(turn.id.clone(), serde_json::to_value(turn).unwrap());
            }
        }
    }

    fn seeded(whole: &[(String, Value)]) -> Self {
        let mut c = Self::default();
        for (id, turn) in whole {
            c.order.push(id.clone());
            c.turns.insert(id.clone(), turn.clone());
        }
        c
    }

    fn held(&self) -> Vec<(String, Value)> {
        self.order
            .iter()
            .map(|id| (id.clone(), self.turns[id].clone()))
            .collect()
    }
}

fn whole_read(dir: &Path) -> Vec<(String, Value)> {
    let session = EventReader::read_session_dir(dir).unwrap();
    to_view(&session)
        .turns()
        .map(|t| (t.id.clone(), serde_json::to_value(t).unwrap()))
        .collect()
}

fn replay(fixture: &str) {
    let text = fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(fixture),
    )
    .unwrap();
    replay_text(fixture, &text);
}

fn replay_text(fixture: &str, text: &str) {
    let lines: Vec<&str> = text.lines().collect();
    let temp = TempDir::new().unwrap();
    let copilot = temp.path().join(".copilot");
    let dir = copilot.join("session-state").join("replay");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("events.jsonl");
    let mut file = fs::File::create(&path).unwrap();
    let manager = || CopilotConvo::with_resolver(PathResolver::new().with_copilot_dir(&copilot));

    let mut watcher = ConversationWatcher::new(manager(), "replay".into());
    let mut consumer = Consumer::default();
    let mut skipper: Option<(ConversationWatcher, Consumer)> = None;
    let mid = lines.len() / 2;
    let split = lines.len() / 3;
    let mut polls = 0;
    let mut updates = 0;

    for (i, line) in lines.iter().enumerate() {
        // One line goes in two writes, with a poll between.
        let parts: Vec<&str> = if i == split && line.len() > 10 {
            vec![&line[..line.len() / 2], &line[line.len() / 2..]]
        } else {
            vec![line]
        };
        for (j, part) in parts.iter().enumerate() {
            file.write_all(part.as_bytes()).unwrap();
            if j + 1 == parts.len() {
                file.write_all(b"\n").unwrap();
            }
            file.flush().unwrap();

            let events = watcher.poll().unwrap();
            updates += events.iter().filter(|e| e.is_update()).count();
            consumer.take(events);
            let want = whole_read(&dir);
            polls += 1;
            assert_eq!(
                consumer.held(),
                want,
                "{fixture}: from the start, after line {i} part {j}"
            );
            if let Some((w, c)) = skipper.as_mut() {
                c.take(w.poll().unwrap());
                assert_eq!(c.held(), want, "{fixture}: from the skip, after line {i}");
            }
        }
        if i == mid {
            let mut w = ConversationWatcher::new(manager(), "replay".into());
            let skipped = w.skip_existing().unwrap();
            let want = whole_read(&dir);
            assert_eq!(skipped, want.len());
            skipper = Some((w, Consumer::seeded(&want)));
        }
    }
    assert!(polls > lines.len(), "{fixture}: polled every write");
    assert_eq!(watcher.seen_count(), whole_read(&dir).len());
    eprintln!("{fixture}: {polls} polls, {updates} updates");
}

#[test]
fn the_real_session_agrees_with_a_whole_read_after_every_poll() {
    replay("real-session.jsonl");
}

#[test]
fn the_sample_session_agrees_with_a_whole_read_after_every_poll() {
    replay("sample-session.jsonl");
}

/// Results that come after their call's turn has closed, a sub-agent that
/// finishes turns later, a malformed line, and a shutdown that settles the
/// session's unreported counts on its last assistant turn, which a later
/// turn then takes over.
#[test]
fn late_results_and_a_shutdown_agree_with_a_whole_read_after_every_poll() {
    let text = [
        r#"{"type":"session.start","timestamp":"2026-07-02T10:00:00.000Z","data":{"model":"m","context":{"cwd":"/p"}}}"#,
        r#"{"type":"user.message","timestamp":"2026-07-02T10:00:01.000Z","data":{"content":"go"}}"#,
        r#"{"type":"assistant.turn_start","timestamp":"2026-07-02T10:00:02.000Z","data":{}}"#,
        r#"{"type":"assistant.message","timestamp":"2026-07-02T10:00:03.000Z","data":{"content":"starting","outputTokens":5}}"#,
        r#"{"type":"tool.execution_start","timestamp":"2026-07-02T10:00:04.000Z","data":{"toolCallId":"c1","toolName":"bash","arguments":{"command":"sleep 9"}}}"#,
        r#"{"type":"subagent.started","timestamp":"2026-07-02T10:00:05.000Z","data":{"toolCallId":"c2","agentName":"helper"}}"#,
        r#"{"type":"tool.execution_start","timestamp":"2026-07-02T10:00:05.100Z","data":{"toolCallId":"c2","toolName":"task","arguments":{"prompt":"look","mode":"sync"}}}"#,
        r#"{"type":"assistant.turn_end","timestamp":"2026-07-02T10:00:06.000Z","data":{}}"#,
        r#"{"type":"assistant.turn_start","timestamp":"2026-07-02T10:00:07.000Z","data":{}}"#,
        r#"{"type":"assistant.message","timestamp":"2026-07-02T10:00:07.500Z","data":{"content":"waiting","outputTokens":1}}"#,
        r#"{"type":"assistant.message","timestamp":"2026-07-02T10:00:08.000Z","data":{"content":"sub says hi","parentToolCallId":"c2","outputTokens":2}}"#,
        r#"{"type":"tool.execution_complete","timestamp":"2026-07-02T10:00:09.000Z","data":{"toolCallId":"c1","success":true,"result":{"content":"slept"}}}"#,
        "{not json",
        r#"{"type":"subagent.completed","timestamp":"2026-07-02T10:00:10.000Z","data":{"toolCallId":"c2","agentName":"helper"}}"#,
        r#"{"type":"tool.execution_complete","timestamp":"2026-07-02T10:00:10.100Z","data":{"toolCallId":"c2","success":false,"error":{"message":"agent failed"}}}"#,
        r#"{"type":"assistant.message","timestamp":"2026-07-02T10:00:11.000Z","data":{"content":"done","outputTokens":3}}"#,
        r#"{"type":"assistant.turn_end","timestamp":"2026-07-02T10:00:12.000Z","data":{}}"#,
        r#"{"type":"skill.invoked","timestamp":"2026-07-02T10:00:12.500Z","data":{"name":"x"}}"#,
        r#"{"type":"session.shutdown","timestamp":"2026-07-02T10:00:13.000Z","data":{"usage":{"inputTokens":40,"outputTokens":10}}}"#,
        r#"{"type":"user.message","timestamp":"2026-07-02T10:01:00.000Z","data":{"content":"again"}}"#,
        r#"{"type":"assistant.turn_start","timestamp":"2026-07-02T10:01:01.000Z","data":{}}"#,
        r#"{"type":"assistant.message","timestamp":"2026-07-02T10:01:02.000Z","data":{"content":"ok","outputTokens":1}}"#,
        r#"{"type":"assistant.turn_end","timestamp":"2026-07-02T10:01:03.000Z","data":{}}"#,
    ]
    .join("\n");
    replay_text("synthetic", &text);
}

/// A `session.start` written after lines that made turns: a whole read
/// gives its model to every turn that names none, those before it too,
/// and the watcher folds what it read again to agree.
#[test]
fn a_late_session_start_agrees_with_a_whole_read_after_every_poll() {
    let text = [
        r#"{"type":"user.message","timestamp":"2026-07-02T10:00:01.000Z","data":{"content":"go"}}"#,
        r#"{"type":"assistant.turn_start","timestamp":"2026-07-02T10:00:02.000Z","data":{}}"#,
        r#"{"type":"assistant.message","timestamp":"2026-07-02T10:00:03.000Z","data":{"content":"one"}}"#,
        r#"{"type":"assistant.turn_end","timestamp":"2026-07-02T10:00:04.000Z","data":{}}"#,
        r#"{"type":"user.message","timestamp":"2026-07-02T10:00:05.000Z","data":{"content":"more"}}"#,
        r#"{"type":"assistant.turn_start","timestamp":"2026-07-02T10:00:06.000Z","data":{}}"#,
        r#"{"type":"assistant.message","timestamp":"2026-07-02T10:00:07.000Z","data":{"content":"two","model":"named"}}"#,
        r#"{"type":"assistant.turn_end","timestamp":"2026-07-02T10:00:08.000Z","data":{}}"#,
        r#"{"type":"user.message","timestamp":"2026-07-02T10:00:09.000Z","data":{"content":"again"}}"#,
        r#"{"type":"session.start","timestamp":"2026-07-02T10:00:10.000Z","data":{"model":"m","context":{"cwd":"/p"}}}"#,
        r#"{"type":"assistant.turn_start","timestamp":"2026-07-02T10:00:11.000Z","data":{}}"#,
        r#"{"type":"assistant.message","timestamp":"2026-07-02T10:00:12.000Z","data":{"content":"three"}}"#,
        r#"{"type":"assistant.turn_end","timestamp":"2026-07-02T10:00:13.000Z","data":{}}"#,
        r#"{"type":"session.start","timestamp":"2026-07-02T10:00:14.000Z","data":{"model":"other","context":{"cwd":"/p"}}}"#,
        r#"{"type":"user.message","timestamp":"2026-07-02T10:00:15.000Z","data":{"content":"last"}}"#,
    ]
    .join("\n");
    replay_text("late start", &text);
}

/// After a late `session.start`, the watcher folds what it read again; a
/// turn it already sent comes again only as a `TurnUpdated`, and only when
/// it changed: each id is sent as a new `Turn` once.
#[test]
fn a_late_session_start_sends_each_turn_as_new_once() {
    let lines = [
        r#"{"type":"user.message","timestamp":"2026-07-02T10:00:01.000Z","data":{"content":"go"}}"#,
        r#"{"type":"assistant.turn_start","timestamp":"2026-07-02T10:00:02.000Z","data":{}}"#,
        r#"{"type":"assistant.message","timestamp":"2026-07-02T10:00:03.000Z","data":{"content":"one"}}"#,
        r#"{"type":"assistant.turn_end","timestamp":"2026-07-02T10:00:04.000Z","data":{}}"#,
        r#"{"type":"user.message","timestamp":"2026-07-02T10:00:05.000Z","data":{"content":"more"}}"#,
        r#"{"type":"assistant.turn_start","timestamp":"2026-07-02T10:00:06.000Z","data":{}}"#,
        r#"{"type":"assistant.message","timestamp":"2026-07-02T10:00:07.000Z","data":{"content":"two"}}"#,
        r#"{"type":"assistant.turn_end","timestamp":"2026-07-02T10:00:08.000Z","data":{}}"#,
        r#"{"type":"session.start","timestamp":"2026-07-02T10:00:10.000Z","data":{"model":"m","context":{"cwd":"/p"}}}"#,
        r#"{"type":"user.message","timestamp":"2026-07-02T10:00:15.000Z","data":{"content":"last"}}"#,
    ];
    let temp = TempDir::new().unwrap();
    let copilot = temp.path().join(".copilot");
    let dir = copilot.join("session-state").join("late");
    fs::create_dir_all(&dir).unwrap();
    let mut file = fs::File::create(dir.join("events.jsonl")).unwrap();
    let mut w = ConversationWatcher::new(
        CopilotConvo::with_resolver(PathResolver::new().with_copilot_dir(&copilot)),
        "late".into(),
    );
    let mut new: std::collections::HashMap<String, usize> = Default::default();
    let mut updated: std::collections::HashMap<String, usize> = Default::default();
    for line in lines {
        writeln!(file, "{line}").unwrap();
        file.flush().unwrap();
        for e in w.poll().unwrap() {
            match e {
                WatcherEvent::Turn(t) => *new.entry(t.id).or_default() += 1,
                WatcherEvent::TurnUpdated(t) => *updated.entry(t.id).or_default() += 1,
                _ => {}
            }
        }
    }
    assert!(new.values().all(|&n| n == 1), "{new:?}");
    assert_eq!(new.len(), whole_read(&dir).len());
    // The assistant turns took the model: updates; the user turns did
    // not change: nothing.
    assert!(
        updated.contains_key("t1") && updated.contains_key("t3"),
        "{updated:?}"
    );
    assert!(
        !updated.contains_key("t0") && !updated.contains_key("t2"),
        "{updated:?}"
    );
}
