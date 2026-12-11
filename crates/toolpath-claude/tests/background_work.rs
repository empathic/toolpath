//! Background work: what a call left running, and its end.
//!
//! `fixtures/background_work.jsonl` is a session in the shapes Claude
//! Code writes: an `Agent` launch receipt, a background `Bash` command,
//! two `Monitor`s (one stopped by `TaskStop`, one that expires), a
//! `SendMessage` that resumes a finished subagent (the first run's end
//! queued and written after the resume), a subagent whose end is written
//! before its receipt, an MCP call moved to the background, and a
//! synchronous `Task`; a subagent resumed when its first run's end was
//! never written, then resumed again with its end naming a call the
//! transcript never shows, then stopped and resumed with the stop's
//! result written twice. Ends arrive as user-role notifications and as
//! queued `queued_command` attachments, some naming only the task id. A
//! person's prompt that quotes a notification ends nothing.
//!
//! A whole read is checked against what the session says; a watcher fed
//! the file one line per poll (so every result is written in a later poll
//! than its call), and one that skips to each line and goes on from
//! there, are checked against a whole read of every prefix.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use toolpath_claude::{ClaudeConvo, ConversationReader};
use toolpath_convo::{
    BackgroundKind, BackgroundStatus, BackgroundWork, ConversationProvider, ConversationView,
};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/background_work.jsonl")
}

fn whole() -> ConversationView {
    let convo = ConversationReader::read_conversation(fixture()).unwrap();
    toolpath_claude::provider::to_view(&convo)
}

/// A call's background work. A Claude Code call starts at most one piece.
fn one(call: &toolpath_convo::ToolInvocation) -> Option<BackgroundWork> {
    assert!(
        call.background.len() <= 1,
        "{}: {:?}",
        call.id,
        call.background
    );
    call.background.first().cloned()
}

/// Every call's background work, by call id.
fn by_call(view: &ConversationView) -> BTreeMap<String, Option<BackgroundWork>> {
    view.turns()
        .flat_map(|t| &t.tool_uses)
        .map(|c| (c.id.clone(), one(c)))
        .collect()
}

fn at(s: &str) -> chrono::DateTime<chrono::Utc> {
    s.parse().unwrap()
}

#[test]
fn a_whole_read_records_each_launch_and_its_end() {
    let view = whole();
    let work = by_call(&view);
    let get = |id: &str| work[id].clone().unwrap_or_else(|| panic!("{id} launched"));
    let status = |id: &str| get(id).finished.map(|f| f.status);

    let agent = get("toolu_agent1");
    assert_eq!(agent.id, "a111");
    assert_eq!(agent.kind, BackgroundKind::Delegation);
    assert_eq!(agent.label.as_deref(), Some("Review the parser"));
    assert_eq!(agent.started_at, Some(at("2026-11-20T10:00:03Z")));
    let finish = agent.finished.unwrap();
    assert_eq!(finish.status, BackgroundStatus::Completed);
    // Queued while the agent was busy, and written after the resume
    // below: its call says which run it ends.
    assert_eq!(finish.at, Some(at("2026-11-20T10:03:59Z")));
    assert_eq!(
        finish.summary.as_deref(),
        Some("Agent \"Review the parser\" finished")
    );

    // A background command, ended by a queued notification naming only
    // its task.
    let bash = get("toolu_bash1");
    assert_eq!(
        (bash.id.as_str(), bash.kind),
        ("b222", BackgroundKind::Task)
    );
    assert_eq!(bash.label.as_deref(), Some("Run the tests"));
    assert_eq!(status("toolu_bash1"), Some(BackgroundStatus::Completed));
    assert_eq!(
        get("toolu_bash1").finished.unwrap().at,
        Some(at("2026-11-20T10:01:00Z"))
    );

    // A monitor's event is not its end, nor is a person quoting a
    // notification; the TaskStop is.
    let monitor = get("toolu_mon1").finished.unwrap();
    assert_eq!(monitor.status, BackgroundStatus::Stopped);
    assert_eq!(monitor.at, Some(at("2026-11-20T10:06:01Z")));
    assert_eq!(status("toolu_mon2"), Some(BackgroundStatus::Expired));

    // The resumed subagent is a run of its own, ended by the later
    // notification; the first run keeps its own end.
    let resumed = get("toolu_send1");
    assert_eq!(
        (resumed.id.as_str(), resumed.kind),
        ("a111", BackgroundKind::Delegation)
    );
    assert_eq!(status("toolu_send1"), Some(BackgroundStatus::Failed));

    // An end written before the receipt it ends.
    assert_eq!(get("toolu_agent2").id, "a444");
    assert_eq!(status("toolu_agent2"), Some(BackgroundStatus::Completed));

    // A slow MCP call moved to the background, not yet answered.
    let mcp = get("toolu_mcp1");
    assert_eq!(
        (mcp.id.as_str(), mcp.label.as_deref()),
        ("k555", Some("srv/ask"))
    );
    assert!(mcp.is_running());

    // A synchronous delegation and a stop launch nothing.
    assert_eq!(work["toolu_task_sync"], None);
    assert_eq!(work["toolu_stop1"], None);

    // A subagent resumed with its first run's end never written: the
    // resume ends that run, how unknown, and the task-only end that
    // follows is the resumed run's.
    assert_eq!(status("toolu_agent3"), Some(BackgroundStatus::Ended));
    assert_eq!(
        get("toolu_agent3").finished.unwrap().at,
        Some(at("2026-11-20T10:43:01Z"))
    );
    assert_eq!(status("toolu_send2"), Some(BackgroundStatus::Completed));
    // An end naming a call the transcript never shows falls to the task.
    assert_eq!(status("toolu_send3"), Some(BackgroundStatus::Completed));
    // A stop result written twice stops one run, not the one after it.
    assert_eq!(status("toolu_send4"), Some(BackgroundStatus::Stopped));
    assert!(get("toolu_send5").is_running());

    let running: Vec<&str> = view
        .running_background_work()
        .map(|(c, _)| c.id.as_str())
        .collect();
    assert_eq!(running, ["toolu_mcp1", "toolu_send5"]);
    assert!(ClaudeConvo::new().reports_background_work());
}

#[cfg(feature = "watcher")]
mod watching {
    use super::*;
    use std::io::Write;
    use toolpath_claude::PathResolver;
    use toolpath_convo::{ConversationWatcher, WatcherEvent};

    fn lines() -> Vec<String> {
        std::fs::read_to_string(fixture())
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// A consumer that keeps every turn it is sent, replacing on update.
    #[derive(Default)]
    struct Consumer {
        turns: BTreeMap<String, toolpath_convo::Turn>,
    }

    impl Consumer {
        fn fold(&mut self, events: &[WatcherEvent]) {
            for turn in events.iter().filter_map(WatcherEvent::as_turn) {
                self.turns.insert(turn.id.clone(), turn.clone());
            }
        }

        fn seed(&mut self, view: &ConversationView) {
            for turn in view.turns() {
                self.turns.insert(turn.id.clone(), turn.clone());
            }
        }

        /// Every call's result and background work, by call id.
        fn calls(&self) -> BTreeMap<String, (Option<String>, Option<BackgroundWork>)> {
            self.turns
                .values()
                .flat_map(|t| &t.tool_uses)
                .map(|c| {
                    (
                        c.id.clone(),
                        (c.result.as_ref().map(|r| r.content.clone()), one(c)),
                    )
                })
                .collect()
        }
    }

    fn view_calls(
        view: &ConversationView,
    ) -> BTreeMap<String, (Option<String>, Option<BackgroundWork>)> {
        let mut consumer = Consumer::default();
        consumer.seed(view);
        consumer.calls()
    }

    /// A session directory the test writes the fixture into line by line.
    struct Replay {
        _dir: tempfile::TempDir,
        claude_dir: PathBuf,
        file: std::fs::File,
    }

    impl Replay {
        fn new() -> Self {
            let dir = tempfile::TempDir::new().unwrap();
            let claude_dir = dir.path().join(".claude");
            let project = claude_dir.join("projects/-test-project");
            std::fs::create_dir_all(&project).unwrap();
            let file = std::fs::File::create(project.join("bg-session.jsonl")).unwrap();
            Replay {
                _dir: dir,
                claude_dir,
                file,
            }
        }

        fn manager(&self) -> ClaudeConvo {
            ClaudeConvo::with_resolver(PathResolver::new().with_claude_dir(&self.claude_dir))
        }

        fn watcher(&self) -> toolpath_claude::ConversationWatcher {
            toolpath_claude::ConversationWatcher::new(
                self.manager(),
                "/test/project".into(),
                "bg-session".into(),
            )
        }

        fn write(&mut self, line: &str) {
            writeln!(self.file, "{line}").unwrap();
            self.file.flush().unwrap();
        }

        fn load(&self) -> ConversationView {
            self.manager()
                .load_conversation("/test/project", "bg-session")
                .unwrap()
        }
    }

    #[test]
    fn a_watcher_polled_after_every_line_keeps_up_with_a_whole_read() {
        let mut replay = Replay::new();
        let mut watcher = replay.watcher();
        let mut consumer = Consumer::default();
        for (k, line) in lines().iter().enumerate() {
            replay.write(line);
            consumer.fold(&ConversationWatcher::poll(&mut watcher).unwrap());
            assert_eq!(
                consumer.calls(),
                view_calls(&replay.load()),
                "after line {}",
                k + 1
            );
        }
        assert_eq!(by_call(&replay.load()), by_call(&whole()));
    }

    #[test]
    fn a_watcher_that_skips_what_is_written_still_reports_what_changes_it() {
        let all = lines();
        for skip_at in 1..all.len() {
            let mut replay = Replay::new();
            for line in &all[..skip_at] {
                replay.write(line);
            }
            let mut watcher = replay.watcher();
            watcher.skip_existing().unwrap();
            let mut consumer = Consumer::default();
            consumer.seed(&replay.load());
            for line in &all[skip_at..] {
                replay.write(line);
                consumer.fold(&ConversationWatcher::poll(&mut watcher).unwrap());
            }
            assert_eq!(
                consumer.calls(),
                view_calls(&whole()),
                "skipping the first {skip_at} lines"
            );
        }
    }

    #[test]
    fn a_late_result_updates_its_turn_and_a_finish_updates_the_launching_turn() {
        let all = lines();
        let mut replay = Replay::new();
        let mut watcher = replay.watcher();
        // The user prompt and the Agent call, then its receipt, then on to
        // just past the queued notification that ends it.
        replay.write(&all[0]);
        replay.write(&all[1]);
        ConversationWatcher::poll(&mut watcher).unwrap();
        replay.write(&all[2]);
        let events = ConversationWatcher::poll(&mut watcher).unwrap();
        let [WatcherEvent::TurnUpdated(turn)] = events.as_slice() else {
            panic!("one update for the receipt, got {events:?}");
        };
        let call = &turn.tool_uses[0];
        assert!(
            call.result
                .as_ref()
                .unwrap()
                .content
                .starts_with("Async agent launched")
        );
        assert_eq!(
            turn.delegations[0].result,
            call.result.as_ref().map(|r| r.content.clone())
        );
        assert!(call.background.first().unwrap().is_running());

        // On to the resume of the same subagent: Claude Code resumes only
        // a stopped agent, so the first run has ended, how not yet known.
        for line in &all[3..12] {
            replay.write(line);
        }
        let status_of_first_run = |events: &[WatcherEvent]| -> Vec<BackgroundStatus> {
            events
                .iter()
                .filter(|e| e.is_update())
                .filter_map(WatcherEvent::as_turn)
                .filter(|t| t.id == turn.id)
                .map(|t| {
                    let work = t.tool_uses[0].background.first().unwrap();
                    work.finished.as_ref().unwrap().status.clone()
                })
                .collect()
        };
        let events = ConversationWatcher::poll(&mut watcher).unwrap();
        assert_eq!(status_of_first_run(&events), [BackgroundStatus::Ended]);

        // Then its own end, queued, names its call and says how.
        replay.write(&all[12]);
        let events = ConversationWatcher::poll(&mut watcher).unwrap();
        assert_eq!(status_of_first_run(&events), [BackgroundStatus::Completed]);
        // The queued notification still reaches the consumer as it did.
        assert!(
            events
                .iter()
                .any(|e| matches!(e.as_progress(), Some(("attachment", _))))
        );
    }
}
