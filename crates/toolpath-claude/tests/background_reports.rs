//! Background work that reports before it ends.
//!
//! Two sessions in the shapes Claude Code writes, trimmed from real ones:
//!
//! - `fixtures/waiting_subagent.jsonl`: a subagent that stops while its
//!   own background command still runs. Claude Code writes a notification
//!   with `<status>completed</status>` then, whose note says the result
//!   may be interim, and the real end 22 seconds later under the same
//!   task id, naming no call. A background command runs beside it.
//! - `fixtures/monitor_events.jsonl`: two monitors. One writes three
//!   events (as a user entry, and as queued attachments while the agent
//!   was busy) and expires; the other writes one and its stream ends.
//!
//! A whole read is checked against what each session says; a watcher fed
//! the file one line per poll, and one that skips to each line and goes
//! on from there, are checked against a whole read of every prefix.

use std::path::{Path, PathBuf};

use toolpath_claude::ConversationReader;
use toolpath_convo::{
    BackgroundReportKind, BackgroundState, BackgroundStatus, BackgroundWork, ConversationView,
};

/// The fixtures.
const WAITING: &str = "waiting_subagent";
const MONITORS: &str = "monitor_events";

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(format!("{name}.jsonl"))
}

fn lines(name: &str) -> Vec<String> {
    std::fs::read_to_string(fixture(name))
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect()
}

/// A whole read of the first `n` lines of a fixture.
fn read(name: &str, n: usize) -> ConversationView {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("session.jsonl");
    std::fs::write(&path, lines(name)[..n].join("\n")).unwrap();
    let convo = ConversationReader::read_conversation(&path).unwrap();
    toolpath_claude::provider::to_view(&convo)
}

fn whole(name: &str) -> ConversationView {
    read(name, lines(name).len())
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

fn work(view: &ConversationView, call: &str) -> BackgroundWork {
    view.turns()
        .flat_map(|t| &t.tool_uses)
        .find(|c| c.id == call)
        .and_then(one)
        .unwrap_or_else(|| panic!("{call} launched"))
}

fn at(s: &str) -> chrono::DateTime<chrono::Utc> {
    s.parse().unwrap()
}

/// The line of a fixture that holds `needle`, counted from 1.
fn line_with(name: &str, needle: &str) -> usize {
    lines(name)
        .iter()
        .position(|l| l.contains(needle))
        .unwrap_or_else(|| panic!("{needle:?} in {name}"))
        + 1
}

#[test]
fn an_interim_notification_leaves_the_subagent_waiting_and_the_later_one_ends_it() {
    // Up to the interim notification: launched, and waiting.
    let interim = line_with(WAITING, "is waiting on its own background work");
    let before = work(&read(WAITING, interim - 1), "toolu_agent_w");
    assert_eq!(before.state(), BackgroundState::Running);
    assert_eq!(before.reports, 0);

    let waiting = work(&read(WAITING, interim), "toolu_agent_w");
    assert_eq!(waiting.id, "a202");
    assert_eq!(waiting.finished, None, "not the end");
    assert!(waiting.is_running() && waiting.is_waiting());
    assert_eq!(waiting.reports, 1);
    let report = waiting.last_report.clone().unwrap();
    assert_eq!(report.kind, BackgroundReportKind::Waiting);
    assert_eq!(report.at, Some(at("2026-12-01T11:00:12Z")));
    assert_eq!(
        report.summary.as_deref(),
        Some("Agent \"nap\" is waiting on its own background work")
    );
    assert!(matches!(waiting.state(), BackgroundState::Waiting(r) if *r == report));

    // The subagent's hand-back, a peer's message, ends nothing.
    let handed_back = line_with(WAITING, "\"handback\":true");
    assert!(work(&read(WAITING, handed_back + 1), "toolu_agent_w").is_waiting());

    // The real end: the same task id, no call named.
    let done = work(&whole(WAITING), "toolu_agent_w");
    let finish = done.finished.clone().unwrap();
    assert_eq!(finish.status, BackgroundStatus::Completed);
    assert_eq!(finish.at, Some(at("2026-12-01T11:00:34Z")));
    assert_eq!(finish.summary.as_deref(), Some("Agent \"nap\" finished"));
    assert_eq!(done.started_at, Some(at("2026-12-01T11:00:04Z")));
    // What it last said before it ended stays.
    assert_eq!(done.reports, 1);
    assert_eq!(done.last_report, Some(report));
    assert!(!done.is_waiting());

    // The command beside it is ended by its own notification alone.
    let command = work(&whole(WAITING), "toolu_bash_w");
    assert_eq!(command.reports, 0);
    assert_eq!(
        command.finished.unwrap().at,
        Some(at("2026-12-01T11:00:46Z"))
    );
    assert_eq!(whole(WAITING).running_background_work().count(), 0);
}

#[test]
fn a_monitor_s_events_are_reports_and_its_expiry_or_its_stream_ending_the_end() {
    let view = whole(MONITORS);

    let build = work(&view, "toolu_mon1");
    assert_eq!(build.id, "m301");
    assert_eq!(build.label.as_deref(), Some("the build"));
    // Three events: one written at once, one queued, one after the other
    // monitor ended. The enqueue record of the first is not a second.
    assert_eq!(build.reports, 3);
    let last = build.last_report.clone().unwrap();
    assert_eq!(last.kind, BackgroundReportKind::Event);
    assert_eq!(last.summary.as_deref(), Some("linking"));
    assert_eq!(last.at, Some(at("2026-12-01T12:00:50Z")));
    let finish = build.finished.clone().unwrap();
    assert_eq!(finish.status, BackgroundStatus::Expired);
    assert_eq!(finish.at, Some(at("2026-12-01T12:01:00Z")));

    let deploy = work(&view, "toolu_mon2");
    assert_eq!(deploy.id, "m302");
    // The line its end carries is part of the end, not a report.
    assert_eq!(deploy.reports, 1);
    assert_eq!(
        deploy.last_report.clone().unwrap().summary.as_deref(),
        Some("uploading")
    );
    let finish = deploy.finished.clone().unwrap();
    assert_eq!(finish.status, BackgroundStatus::Completed);
    assert_eq!(
        finish.summary.as_deref(),
        Some("Monitor \"the deploy\" stream ended")
    );

    // Midway: an event leaves the monitor running, and an event of
    // several lines is summarised by its first.
    let queued = line_with(MONITORS, "tests: 3 passed");
    let midway = work(&read(MONITORS, queued), "toolu_mon1");
    assert_eq!(midway.state(), BackgroundState::Running);
    assert_eq!(midway.reports, 2);
    assert_eq!(
        midway.last_report.unwrap().summary.as_deref(),
        Some("tests: 3 passed")
    );
}

#[cfg(feature = "watcher")]
mod watching {
    use super::*;
    use std::collections::BTreeMap;
    use std::io::Write;
    use toolpath_claude::{ClaudeConvo, PathResolver};
    use toolpath_convo::{ConversationProvider, ConversationWatcher, WatcherEvent};

    /// The session id a fixture's entries carry, which names its file.
    fn session(name: &str) -> &'static str {
        match name {
            WAITING => "wait-session",
            _ => "monitor-session",
        }
    }

    type Calls = BTreeMap<String, (Option<String>, Option<BackgroundWork>)>;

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
        fn calls(&self) -> Calls {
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

    fn view_calls(view: &ConversationView) -> Calls {
        let mut consumer = Consumer::default();
        consumer.seed(view);
        consumer.calls()
    }

    /// A session directory the test writes a fixture into line by line.
    struct Replay {
        _dir: tempfile::TempDir,
        claude_dir: PathBuf,
        session: &'static str,
        file: std::fs::File,
    }

    impl Replay {
        fn new(name: &str) -> Self {
            let dir = tempfile::TempDir::new().unwrap();
            let claude_dir = dir.path().join(".claude");
            let project = claude_dir.join("projects/-test-project");
            std::fs::create_dir_all(&project).unwrap();
            let session = session(name);
            let file = std::fs::File::create(project.join(format!("{session}.jsonl"))).unwrap();
            Replay {
                _dir: dir,
                claude_dir,
                session,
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
                self.session.into(),
            )
        }

        fn write(&mut self, line: &str) {
            writeln!(self.file, "{line}").unwrap();
            self.file.flush().unwrap();
        }

        fn load(&self) -> ConversationView {
            self.manager()
                .load_conversation("/test/project", self.session)
                .unwrap()
        }
    }

    #[test]
    fn a_watcher_polled_after_every_line_keeps_up_with_a_whole_read() {
        for name in [WAITING, MONITORS] {
            let mut replay = Replay::new(name);
            let mut watcher = replay.watcher();
            let mut consumer = Consumer::default();
            for (k, line) in lines(name).iter().enumerate() {
                replay.write(line);
                consumer.fold(&ConversationWatcher::poll(&mut watcher).unwrap());
                assert_eq!(
                    consumer.calls(),
                    view_calls(&replay.load()),
                    "{name} after line {}",
                    k + 1
                );
            }
            assert_eq!(consumer.calls(), view_calls(&whole(name)), "{name}");
        }
    }

    #[test]
    fn a_watcher_that_skips_what_is_written_still_reports_what_changes_it() {
        for name in [WAITING, MONITORS] {
            let all = lines(name);
            for skip_at in 1..all.len() {
                let mut replay = Replay::new(name);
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
                    view_calls(&whole(name)),
                    "{name}, skipping the first {skip_at} lines"
                );
            }
        }
    }

    /// The update a report sends: the launching turn again, with the
    /// report on it and no end.
    fn update_at(name: &str, line: usize, call: &str) -> BackgroundWork {
        let all = lines(name);
        let mut replay = Replay::new(name);
        let mut watcher = replay.watcher();
        for line in &all[..line - 1] {
            replay.write(line);
        }
        ConversationWatcher::poll(&mut watcher).unwrap();
        replay.write(&all[line - 1]);
        let events = ConversationWatcher::poll(&mut watcher).unwrap();
        let updates: Vec<BackgroundWork> = events
            .iter()
            .filter(|e| e.is_update())
            .filter_map(WatcherEvent::as_turn)
            .flat_map(|t| &t.tool_uses)
            .filter(|c| c.id == call)
            .filter_map(one)
            .collect();
        let [update] = updates.as_slice() else {
            panic!("one update of {call} at line {line} of {name}, got {events:?}");
        };
        update.clone()
    }

    #[test]
    fn a_report_updates_the_launching_turn() {
        let waiting = update_at(
            WAITING,
            line_with(WAITING, "is waiting on its own background work"),
            "toolu_agent_w",
        );
        assert!(waiting.is_waiting());
        assert_eq!(waiting.reports, 1);

        let ended = update_at(
            WAITING,
            line_with(WAITING, "Agent \\\"nap\\\" finished"),
            "toolu_agent_w",
        );
        assert_eq!(ended.finished.unwrap().status, BackgroundStatus::Completed);

        // A monitor's event, written at once and queued.
        for (event, count) in [("compiling", 1), ("tests: 3 passed", 2), ("linking", 3)] {
            // The notifier's own entry, not the enqueue record before it.
            let notified = lines(MONITORS)
                .iter()
                .position(|l| {
                    l.contains(&format!("<event>{event}"))
                        && l.contains("\"kind\":\"task-notification\"")
                })
                .unwrap()
                + 1;
            let build = update_at(MONITORS, notified, "toolu_mon1");
            assert!(build.is_running(), "{event}");
            assert_eq!(build.reports, count, "{event}");
        }
    }
}
