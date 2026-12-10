//! Session lineage: a `/clear` starts a new conversation in a new file,
//! which names the old one in a `derived-from` record.
//!
//! `fixtures/clear_chain/` is three files in the shapes Claude Code
//! writes, trimmed from a session cleared twice: `clear-a` starts a
//! monitor and is cleared into `clear-b`, which is cleared into
//! `clear-c`. The monitor outlives both clears: its event is written in
//! `clear-b` and its expiry in `clear-c`, where a subagent is launched
//! and left running.
//!
//! The three stay three conversations for every whole read; a watcher
//! on the first follows the process through all of them.

use std::path::{Path, PathBuf};

use toolpath_claude::{ClaudeConvo, PathResolver, SessionLineage};
use toolpath_convo::{ConversationProvider, SessionLink, SessionVia};

const PROJECT: &str = "/test/project";
const CHAIN: [&str; 3] = ["clear-a", "clear-b", "clear-c"];

fn fixture(session: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/clear_chain")
        .join(format!("{session}.jsonl"))
}

fn lines(session: &str) -> Vec<String> {
    std::fs::read_to_string(fixture(session))
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect()
}

/// A project directory the test writes session files into.
struct Project {
    _dir: tempfile::TempDir,
    claude_dir: PathBuf,
}

impl Project {
    fn new() -> Self {
        let dir = tempfile::TempDir::new().unwrap();
        let claude_dir = dir.path().join(".claude");
        std::fs::create_dir_all(claude_dir.join("projects/-test-project")).unwrap();
        Project {
            _dir: dir,
            claude_dir,
        }
    }

    /// The whole chain, as it is once the session has been cleared twice.
    fn with_chain() -> Self {
        let project = Self::new();
        for session in CHAIN {
            project.write(session, &lines(session));
        }
        project
    }

    fn file(&self, session: &str) -> PathBuf {
        self.claude_dir
            .join("projects/-test-project")
            .join(format!("{session}.jsonl"))
    }

    fn write(&self, session: &str, lines: &[String]) {
        let mut text = lines.join("\n");
        text.push('\n');
        std::fs::write(self.file(session), text).unwrap();
    }

    fn manager(&self) -> ClaudeConvo {
        ClaudeConvo::with_resolver(PathResolver::new().with_claude_dir(&self.claude_dir))
    }
}

fn clear(id: &str) -> SessionLink {
    SessionLink::new(id, SessionVia::Clear)
}

#[test]
fn a_cleared_session_and_what_it_was_cleared_into_stay_separate_conversations() {
    let project = Project::with_chain();
    let manager = project.manager();

    let mut listed = manager.list_conversations(PROJECT).unwrap();
    listed.sort();
    assert_eq!(listed, CHAIN);
    for session in CHAIN {
        assert_eq!(
            manager.session_chain(PROJECT, session).unwrap(),
            [session],
            "a clear continues nothing"
        );
        let convo = manager.read_conversation(PROJECT, session).unwrap();
        assert!(
            convo
                .entries
                .iter()
                .all(|e| e.session_id.as_deref() == Some(session)),
            "{session} holds only its own entries"
        );
    }
    let first = manager.read_conversation(PROJECT, "clear-a").unwrap();
    let whole_file = toolpath_claude::ConversationReader::read_conversation(fixture("clear-a"));
    assert_eq!(first.entries.len(), whole_file.unwrap().entries.len());
    let view = manager.load_conversation(PROJECT, "clear-a").unwrap();
    assert_eq!(view.session_ids, Vec::<String>::new());
    assert!(
        view.turns().all(|t| !t.text.contains("Summarise the plan")),
        "nothing of clear-b"
    );
}

#[test]
fn lineage_names_where_a_conversation_came_from_and_what_came_from_it() {
    let project = Project::with_chain();
    let manager = project.manager();

    let lineage = |id: &str| manager.session_lineage(PROJECT, id).unwrap();
    assert_eq!(lineage("clear-a").predecessor, None);
    assert_eq!(lineage("clear-a").successors, [clear("clear-b")]);
    assert_eq!(lineage("clear-b").predecessor, Some(clear("clear-a")));
    assert_eq!(lineage("clear-b").successors, [clear("clear-c")]);
    assert_eq!(lineage("clear-c").predecessor, Some(clear("clear-b")));
    assert_eq!(lineage("clear-c").successors, []);
    assert_eq!(lineage("no-such-session"), SessionLineage::default());

    // The shared metadata carries every link, each way.
    let meta = manager.load_metadata(PROJECT, "clear-b").unwrap();
    assert_eq!(meta.predecessors, [clear("clear-a")]);
    assert_eq!(meta.successors, [clear("clear-c")]);
    assert!(!meta.predecessors[0].is_same_conversation());
    let listed = manager.list_metadata(PROJECT).unwrap();
    assert_eq!(listed.len(), 3);
    for meta in listed {
        let lineage = lineage(&meta.id);
        assert_eq!(
            meta.predecessors,
            Vec::from_iter(lineage.predecessor),
            "{}",
            meta.id
        );
        assert_eq!(meta.successors, lineage.successors);
    }
}

/// A session cleared twice (resumed by another process in between) has
/// two successors, and its metadata holds both.
#[test]
fn metadata_holds_every_successor() {
    let project = Project::new();
    project.write("clear-a", &lines("clear-a"));
    for (child, at) in [("x1", "11:00:00"), ("x2", "12:00:00")] {
        project.write(
            child,
            &[
                serde_json::json!({
                    "type": "derived-from", "v": 1, "sessionId": child,
                    "sessions": [{"type": "claude_code_session", "id": "clear-a", "via": "clear"}],
                })
                .to_string(),
                serde_json::json!({
                    "type": "user", "uuid": format!("{child}-1"),
                    "timestamp": format!("2026-12-01T{at}.000Z"), "sessionId": child,
                    "message": {"role": "user", "content": "after a clear"},
                })
                .to_string(),
            ],
        );
    }
    let manager = project.manager();
    let both = [clear("x1"), clear("x2")];
    assert_eq!(
        manager
            .session_lineage(PROJECT, "clear-a")
            .unwrap()
            .successors,
        both
    );
    assert_eq!(
        manager
            .load_metadata(PROJECT, "clear-a")
            .unwrap()
            .successors,
        both
    );
    let listed = manager.list_metadata(PROJECT).unwrap();
    let a = listed.iter().find(|m| m.id == "clear-a").unwrap();
    assert_eq!(a.successors, both);
}

#[cfg(feature = "watcher")]
mod watching {
    use super::*;
    use std::collections::BTreeMap;
    use toolpath_convo::{
        BackgroundStatus, ConversationWatcher, SessionChange, Turn, WatcherEvent,
    };

    fn append(project: &Project, session: &str, line: &str) {
        use std::io::Write;
        let mut file = std::fs::File::options()
            .create(true)
            .append(true)
            .open(project.file(session))
            .unwrap();
        writeln!(file, "{line}").unwrap();
    }

    fn watcher(project: &Project, session: &str) -> toolpath_claude::ConversationWatcher {
        toolpath_claude::ConversationWatcher::new(project.manager(), PROJECT.into(), session.into())
    }

    /// What a consumer has after folding a watcher's events: its turns,
    /// replaced on update, and the session changes it was told of.
    #[derive(Default)]
    struct Consumer {
        turns: BTreeMap<String, Turn>,
        order: Vec<String>,
        changes: Vec<SessionChange>,
    }

    impl Consumer {
        fn fold(&mut self, events: &[WatcherEvent]) {
            for event in events {
                if let Some(change) = event.as_session_change() {
                    self.changes.push(change.clone());
                }
                if let Some(turn) = event.as_turn() {
                    if !event.is_update() {
                        self.order.push(turn.id.clone());
                    }
                    self.turns.insert(turn.id.clone(), turn.clone());
                }
            }
        }

        /// Poll until a poll says nothing.
        fn drain(&mut self, watcher: &mut toolpath_claude::ConversationWatcher) {
            loop {
                let events = ConversationWatcher::poll(watcher).unwrap();
                if events.is_empty() {
                    return;
                }
                self.fold(&events);
            }
        }

        fn call(&self, id: &str) -> &toolpath_convo::ToolInvocation {
            self.turns
                .values()
                .flat_map(|t| &t.tool_uses)
                .find(|c| c.id == id)
                .unwrap_or_else(|| panic!("{id} was sent"))
        }

        fn texts(&self) -> Vec<&str> {
            self.order
                .iter()
                .map(|id| self.turns[id].text.as_str())
                .collect()
        }
    }

    /// Every turn names the conversation it was read from, the one a
    /// whole read of it gives, so after a `/clear` an update for a turn
    /// left behind is told from the new conversation's turns by its
    /// `session_id`. Each move says when the transcript made it.
    #[test]
    fn every_turn_names_its_conversation_and_each_move_its_time() {
        let project = Project::with_chain();
        let mut watcher = watcher(&project, "clear-a");
        let mut events = Vec::new();
        loop {
            let polled = ConversationWatcher::poll(&mut watcher).unwrap();
            if polled.is_empty() {
                break;
            }
            events.extend(polled);
        }
        let at = |s: &str| Some(s.parse::<chrono::DateTime<chrono::Utc>>().unwrap());
        let changes: Vec<_> = events
            .iter()
            .filter_map(|e| e.as_session_change())
            .collect();
        assert_eq!(changes[0].at, at("2026-12-01T10:05:00.000Z"));
        assert_eq!(changes[1].at, at("2026-12-01T10:10:00.000Z"));
        assert_eq!(
            WatcherEvent::conversation_moved_to(&events),
            Some("clear-c")
        );
        // Between the moves, each turn carries the conversation it is of.
        let mut current = "clear-a".to_string();
        let mut left_behind = 0;
        for event in &events {
            if let Some(change) = event.as_session_change() {
                current = change.new_conversation().unwrap().to_string();
                continue;
            }
            let Some(turn) = event.as_turn() else {
                continue;
            };
            let session = turn.session_id.as_deref().expect("every turn says");
            if event.is_update() && session != current {
                // The monitor launched in clear-a reports in clear-b and
                // expires in clear-c.
                assert_eq!(session, "clear-a", "{}", turn.id);
                left_behind += 1;
            } else {
                assert_eq!(session, current, "{}", turn.id);
            }
        }
        assert!(left_behind > 0, "an update for a turn left behind");
        // A whole read of each names its own conversation on every turn.
        let manager = project.manager();
        for session in CHAIN {
            let view = manager.load_conversation(PROJECT, session).unwrap();
            assert!(
                view.turns()
                    .all(|t| t.session_id.as_deref() == Some(session))
            );
        }
    }

    /// The new file's first timestamp: when the transcript made the move.
    fn at(s: &str) -> chrono::DateTime<chrono::Utc> {
        s.parse().unwrap()
    }

    fn both_clears() -> Vec<SessionChange> {
        vec![
            SessionChange::new("clear-a", "clear-b", SessionVia::Clear)
                .with_at(at("2026-12-01T10:05:00Z")),
            SessionChange::new("clear-b", "clear-c", SessionVia::Clear)
                .with_at(at("2026-12-01T10:10:00Z")),
        ]
    }

    #[test]
    fn a_watcher_follows_clears_already_written_and_says_how() {
        let project = Project::with_chain();
        let mut watcher = watcher(&project, "clear-a");
        let mut consumer = Consumer::default();

        // The first file's turns first, with no change yet.
        consumer.fold(&ConversationWatcher::poll(&mut watcher).unwrap());
        assert!(consumer.changes.is_empty());
        assert_eq!(consumer.texts().first(), Some(&"Watch the build"));

        // Each change comes before the turns of the file it leads to.
        let events = ConversationWatcher::poll(&mut watcher).unwrap();
        assert_eq!(events[0].as_session_change(), Some(&both_clears()[0]));
        assert!(events[1..].iter().all(|e| e.as_session_change().is_none()));
        consumer.fold(&events);
        consumer.drain(&mut watcher);

        assert_eq!(consumer.changes, both_clears());
        assert_eq!(watcher.session_id(), "clear-c");
        let texts = consumer.texts();
        for said in [
            "Summarise the plan",
            "Review the parser",
            "The review is running.",
        ] {
            assert!(texts.contains(&said), "{said:?} in {texts:?}");
        }

        // What the third conversation left running is there to see.
        let review = consumer.call("toolu_agent_c").background.first().unwrap();
        assert_eq!(review.id, "a301");
        assert!(review.is_running());

        // Idle polls after the last file say nothing more.
        assert!(ConversationWatcher::poll(&mut watcher).unwrap().is_empty());
        assert!(watcher.take_pending_changes().is_empty());
    }

    #[test]
    fn a_watcher_follows_clears_as_they_happen() {
        let project = Project::new();
        project.write("clear-a", &lines("clear-a"));
        let mut watcher = watcher(&project, "clear-a");
        let mut consumer = Consumer::default();
        consumer.drain(&mut watcher);
        // Idle, and looked for a successor more than once: the session
        // is cleared after that, with no further line in this file.
        for _ in 0..3 {
            assert!(ConversationWatcher::poll(&mut watcher).unwrap().is_empty());
        }

        for (session, parent) in [("clear-b", "clear-a"), ("clear-c", "clear-b")] {
            for (k, line) in lines(session).iter().enumerate() {
                append(&project, session, line);
                let events = ConversationWatcher::poll(&mut watcher).unwrap();
                // The record is the fourth line and the first line with
                // a timestamp the seventh: the watcher moves once the
                // file says when it began, not before.
                let moved = events
                    .iter()
                    .filter_map(WatcherEvent::as_session_change)
                    .collect::<Vec<_>>();
                if k == 6 {
                    assert_eq!(
                        moved,
                        [&SessionChange::new(parent, session, SessionVia::Clear)
                            .with_at(moved[0].at.expect("the new file's first time"))]
                    );
                } else {
                    assert!(moved.is_empty(), "line {} of {session}", k + 1);
                }
                consumer.fold(&events);
            }
            assert_eq!(watcher.session_id(), session);
        }
        assert_eq!(consumer.changes, both_clears());
        assert!(consumer.texts().contains(&"The review is running."));
        assert!(
            consumer
                .call("toolu_agent_c")
                .background
                .first()
                .unwrap()
                .is_running()
        );
    }

    /// The monitor started before the first clear runs on through both:
    /// its event is written in the second file and its expiry in the
    /// third. The watcher, on the same process throughout, reports both
    /// on the turn that launched it. No whole read does: the first
    /// conversation ends with the monitor running, and the others hold
    /// no launch to put its news on.
    #[test]
    fn work_launched_before_a_clear_is_reported_from_the_file_after_it() {
        let project = Project::with_chain();
        let mut watcher = watcher(&project, "clear-a");
        let mut consumer = Consumer::default();

        consumer.fold(&ConversationWatcher::poll(&mut watcher).unwrap());
        assert!(
            consumer
                .call("toolu_mon_a")
                .background
                .first()
                .unwrap()
                .is_running()
        );

        let events = ConversationWatcher::poll(&mut watcher).unwrap();
        let updated: Vec<&Turn> = events
            .iter()
            .filter(|e| e.is_update())
            .filter_map(WatcherEvent::as_turn)
            .collect();
        assert_eq!(updated.len(), 1, "the event in clear-b updates the launch");
        let monitor = updated[0].tool_uses[0].background.first().unwrap();
        assert_eq!(monitor.reports, 1);
        assert_eq!(
            monitor.last_report.as_ref().unwrap().summary.as_deref(),
            Some("compiling")
        );
        assert!(monitor.is_running());
        consumer.fold(&events);
        consumer.drain(&mut watcher);

        let monitor = consumer.call("toolu_mon_a").background.first().unwrap();
        assert_eq!(monitor.id, "m101");
        assert_eq!(
            monitor.finished.as_ref().unwrap().status,
            BackgroundStatus::Expired
        );
        assert_eq!(monitor.reports, 1);

        let manager = project.manager();
        let whole = manager.load_conversation(PROJECT, "clear-a").unwrap();
        let running: Vec<&str> = whole
            .running_background_work()
            .map(|(call, _)| call.id.as_str())
            .collect();
        assert_eq!(running, ["toolu_mon_a"], "a whole read stops at the clear");
        let last = manager.load_conversation(PROJECT, "clear-c").unwrap();
        let launched: Vec<&str> = last
            .turns()
            .flat_map(|t| &t.tool_uses)
            .filter(|c| !c.background.is_empty())
            .map(|c| c.id.as_str())
            .collect();
        assert_eq!(launched, ["toolu_agent_c"]);
    }

    /// A file reached by a clear can rotate, and a rotated file can be
    /// cleared: each move says which it was.
    #[test]
    fn a_watcher_follows_a_rotation_after_a_clear_and_a_clear_after_a_rotation() {
        let project = Project::with_chain();
        let entry = |session: &str, uuid: &str, text: &str| {
            serde_json::json!({
                "type": "user", "uuid": uuid, "timestamp": "2026-12-01T11:00:00.000Z",
                "sessionId": session, "message": {"role": "user", "content": text},
            })
            .to_string()
        };
        // clear-c rotates into clear-d: a bridge entry carrying the old id.
        project.write(
            "clear-d",
            &[
                entry("clear-c", "d-bridge", "bridge"),
                entry("clear-d", "d-1", "after the rotation"),
            ],
        );
        // clear-d is cleared into clear-e.
        project.write(
            "clear-e",
            &[
                serde_json::json!({"type": "mode", "mode": "normal", "sessionId": "clear-e"})
                    .to_string(),
                serde_json::json!({
                    "type": "derived-from", "v": 1, "sessionId": "clear-e",
                    "sessions": [{"type": "claude_code_session", "id": "clear-d", "via": "clear"}],
                })
                .to_string(),
                entry("clear-e", "e-1", "after the last clear"),
            ],
        );

        let mut watcher = watcher(&project, "clear-a");
        let mut consumer = Consumer::default();
        consumer.drain(&mut watcher);
        let mut expected = both_clears();
        expected.push(
            SessionChange::new("clear-c", "clear-d", SessionVia::Continuation)
                .with_at(at("2026-12-01T11:00:00Z")),
        );
        expected.push(
            SessionChange::new("clear-d", "clear-e", SessionVia::Clear)
                .with_at(at("2026-12-01T11:00:00Z")),
        );
        assert_eq!(consumer.changes, expected);
        let texts = consumer.texts();
        assert!(texts.contains(&"after the rotation"));
        // A rotation keeps the conversation and its id: the turns of
        // clear-d carry clear-c, the chain's first file, as a whole read
        // of either gives them; the clear after it names clear-e.
        let session_of = |text: &str| {
            consumer
                .turns
                .values()
                .find(|t| t.text == text)
                .and_then(|t| t.session_id.clone())
        };
        assert_eq!(session_of("after the rotation").as_deref(), Some("clear-c"));
        assert_eq!(
            session_of("after the last clear").as_deref(),
            Some("clear-e")
        );
        let whole = project
            .manager()
            .load_conversation(PROJECT, "clear-d")
            .unwrap();
        assert_eq!(whole.id, "clear-c");
        assert!(
            whole
                .turns()
                .all(|t| t.session_id.as_deref() == Some("clear-c"))
        );
        assert!(texts.contains(&"after the last clear"));
        assert!(!texts.contains(&"bridge"));

        // The rotation is one conversation for a whole read; the clears
        // around it are not.
        let manager = project.manager();
        assert_eq!(
            manager.session_chain(PROJECT, "clear-d").unwrap(),
            ["clear-c", "clear-d"]
        );
        let lineage = manager.session_lineage(PROJECT, "clear-d").unwrap();
        assert_eq!(lineage.predecessor, Some(clear("clear-b")));
        assert_eq!(lineage.successors, [clear("clear-e")]);
        assert_eq!(
            manager
                .session_lineage(PROJECT, "clear-e")
                .unwrap()
                .predecessor,
            Some(clear("clear-c")),
            "named by its chain head"
        );
    }

    /// A session another one started as a subprocess is another process:
    /// the watcher stays where it is, and the link is there to read.
    #[test]
    fn a_watcher_does_not_follow_a_subprocess() {
        let project = Project::new();
        project.write("clear-a", &lines("clear-a"));
        project.write(
            "child",
            &[
                serde_json::json!({
                    "type": "derived-from", "v": 1, "sessionId": "child",
                    "sessions": [{"type": "claude_code_session", "id": "clear-a", "via": "subprocess", "started": "child"}],
                })
                .to_string(),
                serde_json::json!({
                    "type": "user", "uuid": "child-1", "timestamp": "2026-12-01T11:00:00.000Z",
                    "sessionId": "child", "message": {"role": "user", "content": "in the subprocess"},
                })
                .to_string(),
            ],
        );
        let mut watcher = watcher(&project, "clear-a");
        let mut consumer = Consumer::default();
        consumer.drain(&mut watcher);
        assert!(consumer.changes.is_empty());
        assert_eq!(watcher.session_id(), "clear-a");
        assert!(!consumer.texts().contains(&"in the subprocess"));
        assert_eq!(
            project
                .manager()
                .session_lineage(PROJECT, "clear-a")
                .unwrap()
                .successors,
            [SessionLink::new("child", SessionVia::Subprocess)]
        );
    }

    /// The entry-level poll follows the same way and says how.
    #[test]
    fn the_entry_poll_reports_each_move_with_its_via() {
        let project = Project::with_chain();
        let mut watcher = watcher(&project, "clear-a");
        let mut moves = Vec::new();
        let mut sessions = Vec::new();
        loop {
            let entries = watcher.poll().unwrap();
            moves.extend(watcher.take_pending_changes());
            if entries.is_empty() {
                break;
            }
            sessions.extend(entries.into_iter().filter_map(|e| e.session_id));
        }
        assert_eq!(moves, both_clears());
        sessions.dedup();
        assert_eq!(sessions, CHAIN);
    }
}
