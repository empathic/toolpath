//! A watcher's turns are a whole read's turns, at every point of a
//! rollout's writing.
//!
//! Each rollout is written into a fresh store one line at a time, every
//! line in two halves, with a poll after each half. After every poll, a
//! consumer that keeps the turns it was sent (replacing a turn by id on
//! `TurnUpdated`) holds exactly the turns `to_view` gives for the complete
//! lines written so far, in the same order. A second watcher started half
//! way with `skip_existing`, its consumer seeded with the whole read at
//! that point, must agree from then on.

use std::io::Write;
use std::path::{Path, PathBuf};

use toolpath_codex::watcher::ConversationWatcher;
use toolpath_codex::{CodexConvo, PathResolver, RolloutReader, to_view};
use toolpath_convo::{
    BackgroundKind, BackgroundStatus, BackgroundWork, ConversationProvider, Turn, WatcherEvent,
};

const STEM: &str = "rollout-2026-11-02T10-00-00-019e0000-0000-7000-8000-00000000bg01";

fn workspace_fixture(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(rel)
}

fn crate_fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// The turns a consumer of a watcher's events holds.
#[derive(Default)]
struct Consumer {
    turns: Vec<Turn>,
}

impl Consumer {
    fn take(&mut self, events: Vec<WatcherEvent>) {
        for event in events {
            let turn = match event {
                WatcherEvent::Turn(t) | WatcherEvent::TurnUpdated(t) => *t,
                WatcherEvent::TurnRemoved(id) => {
                    self.turns.retain(|t| t.id != id);
                    continue;
                }
                WatcherEvent::Progress { .. } => continue,
                _ => continue,
            };
            match self.turns.iter_mut().find(|t| t.id == turn.id) {
                Some(held) => *held = turn,
                None => self.turns.push(turn),
            }
        }
    }

    fn json(&self) -> serde_json::Value {
        serde_json::to_value(&self.turns).unwrap()
    }
}

fn whole(file: &Path) -> Vec<Turn> {
    let session = RolloutReader::read_session(file).unwrap();
    to_view(&session).turns().cloned().collect()
}

fn assert_agrees(fixture: PathBuf) {
    let source = std::fs::read_to_string(&fixture).unwrap();
    let lines: Vec<&str> = source.lines().filter(|l| !l.trim().is_empty()).collect();
    let temp = tempfile::tempdir().unwrap();
    let codex = temp.path().join(".codex");
    let day = codex.join("sessions/2026/11/02");
    std::fs::create_dir_all(&day).unwrap();
    let file = day.join(format!("{STEM}.jsonl"));
    std::fs::write(&file, "").unwrap();
    let convo = || CodexConvo::with_resolver(PathResolver::new().with_codex_dir(&codex));

    let mut watcher = ConversationWatcher::new(convo(), STEM.into());
    let mut consumer = Consumer::default();
    let mut late: Option<(ConversationWatcher, Consumer)> = None;
    let mut out = std::fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap();
    let mut polls = 0;
    for (n, line) in lines.iter().enumerate() {
        // Halves of bytes: a cut may fall inside a character.
        let bytes = format!("{line}\n").into_bytes();
        let half = bytes.len() / 2;
        for part in [&bytes[..half], &bytes[half..]] {
            out.write_all(part).unwrap();
            out.flush().unwrap();
            consumer.take(watcher.poll().unwrap());
            let want = serde_json::to_value(whole(&file)).unwrap();
            assert_eq!(
                consumer.json(),
                want,
                "{}: watcher and whole read differ after line {n} (poll {polls})",
                fixture.display()
            );
            if let Some((w, c)) = late.as_mut() {
                c.take(w.poll().unwrap());
                assert_eq!(
                    c.json(),
                    want,
                    "{}: a watcher started half way differs after line {n}",
                    fixture.display()
                );
            }
            polls += 1;
        }
        if n == lines.len() / 2 {
            let mut w = ConversationWatcher::new(convo(), STEM.into());
            w.skip_existing().unwrap();
            let seeded = Consumer {
                turns: whole(&file),
            };
            late = Some((w, seeded));
        }
    }
    // Idle: nothing more to say.
    assert!(watcher.poll().unwrap().is_empty());
}

#[test]
fn captured_rollout() {
    assert_agrees(workspace_fixture("test-fixtures/codex/convo.jsonl"));
}

#[test]
fn sample_rollout() {
    assert_agrees(crate_fixture("sample-codex-python.jsonl"));
}

#[test]
fn compacted_rollout() {
    assert_agrees(crate_fixture("compacted_session.jsonl"));
}

#[test]
fn background_work_rollout() {
    assert_agrees(crate_fixture("background_work.jsonl"));
}

#[test]
fn code_mode_processes_rollout() {
    assert_agrees(crate_fixture("code_mode_processes.jsonl"));
}

/// A store holding `lines` as the session [`STEM`].
fn store(lines: &str) -> (tempfile::TempDir, CodexConvo, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let codex = temp.path().join(".codex");
    let day = codex.join("sessions/2026/11/02");
    std::fs::create_dir_all(&day).unwrap();
    let file = day.join(format!("{STEM}.jsonl"));
    std::fs::write(&file, lines).unwrap();
    let convo = CodexConvo::with_resolver(PathResolver::new().with_codex_dir(&codex));
    (temp, convo, file)
}

/// The whole read of the code-mode fixture (trimmed from two rollouts of
/// Codex 0.164.0, every value made up): the processes scripts started,
/// read from their `CommandExecution` items and from what a script
/// printed.
#[test]
fn code_mode_processes_are_read_from_their_ends_and_from_printed_results() {
    use toolpath_convo::EndRecording::{Recorded, Unknown};
    let source = std::fs::read_to_string(crate_fixture("code_mode_processes.jsonl")).unwrap();
    let (_temp, convo, _) = store(&source);
    let view = convo.load_conversation("", STEM).unwrap();
    let calls: Vec<_> = view.turns().flat_map(|t| &t.tool_uses).collect();
    let call = |id: &str| *calls.iter().find(|c| c.id == id).unwrap();
    let ms = |ms: i64| chrono::DateTime::from_timestamp_millis(1_793_613_600_000 + ms);

    // The script printed only the session id and returned: the process is
    // the call's work, from its item, written 39.9 s on, after the round.
    let bare = call("call_bare").background.first().unwrap();
    assert_eq!(
        (bare.id.as_str(), bare.kind),
        ("4100", BackgroundKind::Task)
    );
    assert_eq!(bare.label.as_deref(), Some("sleep 40"));
    assert_eq!(bare.started_at, ms(3_764));
    assert_eq!(bare.end_recording, Recorded);
    assert_eq!(bare.pid, None);
    let end = bare.finished.as_ref().unwrap();
    assert_eq!(end.status, BackgroundStatus::Completed);
    assert_eq!(end.at, ms(43_646));
    assert_eq!(end.summary.as_deref(), Some("Process exited with code 0"));

    // The script printed `exec_command`'s result: launched at the output,
    // ended by the item, which a later script was polling for.
    let printed = call("call_printed").background.first().unwrap();
    assert_eq!(printed.id, "61895");
    assert_eq!(printed.started_at, ms(66_500));
    assert_eq!(printed.end_recording, Unknown);
    let end = printed.finished.as_ref().unwrap();
    assert_eq!(end.status, BackgroundStatus::Failed);
    assert_eq!(end.summary.as_deref(), Some("Process exited with code 2"));

    // A script that yielded is its cell; the command that ended inside
    // it is not work beside it.
    let [cell] = call("call_cell").background.as_slice() else {
        panic!("the cell alone: {:?}", call("call_cell").background);
    };
    assert_eq!(cell.id, "5");
    assert_eq!(
        cell.finished.as_ref().unwrap().status,
        BackgroundStatus::Completed
    );

    // Never ended in the rollout: launched, and nothing more is known.
    let serve = call("call_serve").background.first().unwrap();
    assert_eq!(serve.id, "20838");
    assert!(serve.finished.is_none() && serve.end_recording == Unknown);

    // Nor is it ended by the item of a later command Codex gave its id to.
    assert!(call("call_reuse").background.is_empty());

    // A script that printed its command's result and then waited the
    // process out names a process that has ended: no work.
    assert!(call("call_waited").background.is_empty());

    // A poll that read as a launch (its script names `exec_command` and
    // printed the poll's result) is taken back when the item says the
    // process started before that script was called; the script that was
    // running then has it.
    assert!(call("call_pollnext").background.is_empty());
    let long = call("call_long").background.first().unwrap();
    assert_eq!(long.id, "7007");
    assert_eq!(long.started_at, ms(182_300));
    assert_eq!(
        long.finished.as_ref().unwrap().status,
        BackgroundStatus::Completed
    );

    // A command that ended inside its script, and the polls, started
    // nothing.
    for id in [
        "call_quick",
        "call_poll1",
        "call_poll2",
        "call_wait",
        "call_wait2",
    ] {
        assert!(call(id).background.is_empty(), "{id}");
    }

    // One piece of work each, the calls above.
    for id in ["call_bare", "call_printed", "call_serve", "call_long"] {
        assert_eq!(call(id).background.len(), 1, "{id}");
    }

    // A completed script that left two processes running holds both, in
    // the order their launches were read: the one whose result it
    // printed, at its output (the script's word, so `Unknown`); the
    // other at its item, launched and ended together.
    let [docs, site] = call("call_pair").background.as_slice() else {
        panic!("two processes: {:?}", call("call_pair").background);
    };
    assert_eq!((docs.id.as_str(), docs.end_recording), ("8101", Unknown));
    assert_eq!(docs.started_at, ms(304_300));
    let end = docs.finished.as_ref().unwrap();
    assert_eq!(
        (&end.status, end.at),
        (&BackgroundStatus::Completed, ms(331_000))
    );
    assert_eq!((site.id.as_str(), site.end_recording), ("8102", Recorded));
    assert_eq!(site.label.as_deref(), Some("make site"));
    assert_eq!(site.started_at, ms(303_200));
    let end = site.finished.as_ref().unwrap();
    assert_eq!(
        (&end.status, end.at),
        (&BackgroundStatus::Failed, ms(320_000))
    );
    assert_eq!(end.summary.as_deref(), Some("Process exited with code 1"));
    assert!(docs.pid.is_none() && site.pid.is_none());

    // A script that yielded holds its cell, and beside it the process
    // that outlived the cell.
    let [cell, bench] = call("call_yield").background.as_slice() else {
        panic!("a cell and a process: {:?}", call("call_yield").background);
    };
    assert_eq!((cell.id.as_str(), cell.end_recording), ("9", Unknown));
    assert_eq!(
        cell.finished.as_ref().unwrap().at,
        ms(372_040),
        "the cell ends at its wait"
    );
    assert_eq!((bench.id.as_str(), bench.end_recording), ("9300", Recorded));
    assert_eq!(bench.label.as_deref(), Some("make bench"));
    assert_eq!(bench.started_at, ms(362_300));
    assert_eq!(bench.finished.as_ref().unwrap().at, ms(410_000));

    // Two processes neither of which the script printed: both from
    // their items.
    let two: Vec<_> = call("call_two")
        .background
        .iter()
        .map(|w| {
            (
                w.id.as_str(),
                w.label.as_deref().unwrap(),
                w.started_at,
                w.finished.as_ref().unwrap().at,
            )
        })
        .collect();
    assert_eq!(
        two,
        [
            ("9401", "sleep 20", ms(422_100), ms(442_100)),
            ("9402", "sleep 30", ms(423_150), ms(453_150)),
        ]
    );
    assert!(call("call_two").background_work("9402").is_some());

    // A poll read as a launch whose end a top-level `write_stdin` read
    // first is taken back all the same when the item shows the process
    // started before the poll's script was called.
    assert!(call("call_pollbuild").background.is_empty());
    let [build] = call("call_build").background.as_slice() else {
        panic!("the build: {:?}", call("call_build").background);
    };
    assert_eq!(build.id, "7300");
    assert_eq!(build.started_at, ms(482_300));
    assert_eq!(build.finished.as_ref().unwrap().at, ms(500_100));

    // Codex gave the script's second process the id of its first: two
    // pieces under one id on one call, told apart for good by their
    // ordinals, so each has a key of its own.
    let twice = call("call_twice");
    let pieces: Vec<_> = twice
        .background
        .iter()
        .map(|w| (w.id.as_str(), w.ordinal, w.started_at))
        .collect();
    assert_eq!(pieces, [("7600", 0, ms(702_100)), ("7600", 1, ms(703_500))]);
    let keys: Vec<_> = twice
        .background
        .iter()
        .map(|w| twice.background_key(w))
        .collect();
    assert_ne!(keys[0], keys[1]);
    assert_eq!(
        twice.background_by_key(&keys[0]).unwrap().started_at,
        ms(702_100)
    );
    assert_eq!(
        twice.background_work("7600").unwrap().ordinal,
        1,
        "the latest"
    );

    // Every turn names the session it was read from.
    assert!(
        view.turns()
            .all(|t| t.session_id.as_deref() == Some(view.id.as_str()))
    );

    // A script Codex timed at 0.0 s that did not await its command left
    // the process running: it is the script's work.
    let [dev] = call("call_dev").background.as_slice() else {
        panic!("the dev server: {:?}", call("call_dev").background);
    };
    assert_eq!((dev.id.as_str(), dev.end_recording), ("7400", Recorded));
    assert_eq!(dev.started_at, ms(542_020));
    let end = dev.finished.as_ref().unwrap();
    assert_eq!(
        (&end.status, end.summary.as_deref()),
        (
            &BackgroundStatus::Failed,
            Some("Process exited with code 130")
        )
    );

    // Nothing in the fixture is left running but what never ended.
    let running: Vec<&str> = view
        .background_work()
        .filter(|(_, w)| w.may_be_running())
        .map(|(c, _)| c.id.as_str())
        .collect();
    assert_eq!(running, ["call_serve"]);
}

/// A call's work arrives piece by piece: the watcher sends the turn again
/// for each, and each copy holds every piece read so far.
#[test]
fn a_call_s_second_piece_of_work_is_sent_as_it_is_read() {
    let source = std::fs::read_to_string(crate_fixture("code_mode_processes.jsonl")).unwrap();
    let lines: Vec<&str> = source.lines().collect();
    let line_of = |needle: &str| lines.iter().position(|l| l.contains(needle)).unwrap();
    let (_temp, convo, file) = store("");
    let mut w = ConversationWatcher::new(convo, STEM.into());
    let mut c = Consumer::default();
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap();
    let mut written = 0;
    // Write up to and including the line holding `needle`, one poll a
    // line, and give what the consumer then holds for `call`: each piece
    // of work's id and whether it has ended.
    let mut upto = |needle: &str, call: &str| -> Vec<(String, bool)> {
        let last = line_of(needle);
        while written <= last {
            writeln!(f, "{}", lines[written]).unwrap();
            f.flush().unwrap();
            c.take(w.poll().unwrap());
            written += 1;
        }
        assert_eq!(
            serde_json::to_value(&c.turns).unwrap(),
            serde_json::to_value(whole(&file)).unwrap(),
            "after {needle}"
        );
        c.turns
            .iter()
            .flat_map(|t| &t.tool_uses)
            .find(|t| t.id == call)
            .map(|t| {
                t.background
                    .iter()
                    .map(|w| (w.id.clone(), w.has_ended()))
                    .collect()
            })
            .unwrap_or_default()
    };
    let s = |id: &str, ended: bool| (id.to_string(), ended);

    // The printed process at the script's output; the round ends.
    assert_eq!(
        upto("\"id\":\"ctco_call_pair\"", "call_pair"),
        [s("8101", false)]
    );
    assert_eq!(
        upto("\"turn_id\":\"r7\",\"last_agent_message\"", "call_pair"),
        [s("8101", false)]
    );
    // The second process, at its item, after the round.
    assert_eq!(
        upto("\"process_id\":\"8102\"", "call_pair"),
        [s("8101", false), s("8102", true)]
    );
    assert_eq!(
        upto("\"process_id\":\"8101\"", "call_pair"),
        [s("8101", true), s("8102", true)]
    );
    // The cell, its end, and the process that outlived it.
    assert_eq!(
        upto("\"id\":\"ctco_call_yield\"", "call_yield"),
        [s("9", false)]
    );
    assert_eq!(upto("\"id\":\"fco_wait2\"", "call_yield"), [s("9", true)]);
    assert_eq!(
        upto("\"process_id\":\"9300\"", "call_yield"),
        [s("9", true), s("9300", true)]
    );
}

/// A launch read from what a script printed can be taken back: the
/// watcher sends the turn with the work, and again without it when the
/// process's item says another call started it.
#[test]
fn a_poll_read_as_a_launch_is_sent_and_then_taken_back() {
    let source = std::fs::read_to_string(crate_fixture("code_mode_processes.jsonl")).unwrap();
    let lines: Vec<&str> = source.lines().collect();
    let item = lines
        .iter()
        .position(|l| l.contains("\"process_id\":\"7007\""))
        .unwrap();
    let (_temp, convo, file) = store("");
    let mut w = ConversationWatcher::new(convo, STEM.into());
    let mut c = Consumer::default();
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap();
    let work = |turns: &[Turn], call: &str| {
        turns
            .iter()
            .flat_map(|t| &t.tool_uses)
            .find(|t| t.id == call)
            .map(|t| t.background.clone())
            .unwrap_or_default()
    };
    for line in &lines[..item] {
        writeln!(f, "{line}").unwrap();
        f.flush().unwrap();
        c.take(w.poll().unwrap());
    }
    let [poll] = work(&c.turns, "call_pollnext")
        .try_into()
        .expect("the poll, read as a launch");
    assert_eq!(poll.id, "7007");
    assert_eq!(poll.end_recording, toolpath_convo::EndRecording::Unknown);
    assert!(work(&c.turns, "call_long").is_empty());

    writeln!(f, "{}", lines[item]).unwrap();
    f.flush().unwrap();
    c.take(w.poll().unwrap());
    assert!(work(&c.turns, "call_pollnext").is_empty(), "taken back");
    let [long]: [BackgroundWork; 1] = work(&c.turns, "call_long").try_into().expect("the process");
    assert!(long.finished.is_some());
    assert_eq!(
        serde_json::to_value(&c.turns).unwrap(),
        serde_json::to_value(whole(&file)).unwrap()
    );
}

/// The gap, pinned: a process a completed script left running, when the
/// script did not print `exec_command`'s result, is in the rollout only
/// once it has ended. Until then neither a whole read nor the watcher has
/// it; when its item lands, after the round is over and the turn settled,
/// the watcher sends the turn again with the launch and the end.
#[test]
fn a_process_a_script_left_running_shows_only_when_it_ends() {
    let source = std::fs::read_to_string(crate_fixture("code_mode_processes.jsonl")).unwrap();
    let lines: Vec<&str> = source.lines().collect();
    let item = lines
        .iter()
        .position(|l| l.contains("\"CommandExecution\""))
        .unwrap();
    assert!(
        lines[item - 1].contains("\"task_complete\""),
        "the item follows its round's end"
    );
    let (_temp, convo, file) = store("");
    let mut w = ConversationWatcher::new(convo, STEM.into());
    let mut c = Consumer::default();
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap();
    let work = |turns: &[Turn]| {
        turns
            .iter()
            .flat_map(|t| &t.tool_uses)
            .find(|t| t.id == "call_bare")
            .map(|t| t.background.clone())
            .unwrap_or_default()
    };
    for line in &lines[..item] {
        writeln!(f, "{line}").unwrap();
        f.flush().unwrap();
        c.take(w.poll().unwrap());
    }
    assert!(work(&c.turns).is_empty(), "the watcher has no process yet");
    assert!(work(&whole(&file)).is_empty(), "nor has a whole read");
    assert!(w.poll().unwrap().is_empty());

    writeln!(f, "{}", lines[item]).unwrap();
    f.flush().unwrap();
    let events = w.poll().unwrap();
    let updated: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            WatcherEvent::TurnUpdated(t) => Some(t.id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(updated.len(), 1, "the call's turn is sent again");
    c.take(events);
    let [got]: [BackgroundWork; 1] = work(&c.turns)
        .try_into()
        .expect("the process, launched and ended");
    assert_eq!(got.id, "4100");
    assert_eq!(
        got.finished.as_ref().map(|f| f.status.clone()),
        Some(BackgroundStatus::Completed)
    );
    assert_eq!(
        serde_json::to_value(&c.turns).unwrap(),
        serde_json::to_value(whole(&file)).unwrap()
    );
}

/// The whole read of the background fixture: what each call left running
/// and how it ended.
#[test]
fn background_work_reads_launches_and_ends() {
    let temp = tempfile::tempdir().unwrap();
    let codex = temp.path().join(".codex");
    let day = codex.join("sessions/2026/11/02");
    std::fs::create_dir_all(&day).unwrap();
    std::fs::copy(
        crate_fixture("background_work.jsonl"),
        day.join(format!("{STEM}.jsonl")),
    )
    .unwrap();
    let convo = CodexConvo::with_resolver(PathResolver::new().with_codex_dir(&codex));
    assert!(convo.reports_background_work());
    let view = convo.load_conversation("", STEM).unwrap();
    let work: Vec<(String, String, BackgroundKind, Option<BackgroundStatus>)> = view
        .background_work()
        .map(|(call, w)| {
            (
                call.id.clone(),
                w.id.clone(),
                w.kind,
                w.finished.as_ref().map(|f| f.status.clone()),
            )
        })
        .collect();
    use BackgroundKind::{Delegation, Task};
    use BackgroundStatus::{Completed, Failed, Stopped};
    let want = [
        ("call_spawn", "/root/review", Delegation, Some(Completed)),
        ("call_cell", "12", Task, Some(Completed)),
        ("call_proc", "4", Task, Some(Failed)),
        ("call_v1", "th-docs", Delegation, Some(Failed)),
        ("call_follow2", "/root/review", Delegation, Some(Failed)),
        ("call_v1b", "th-docs2", Delegation, Some(Stopped)),
        ("call_spawn3", "/root/bench", Delegation, Some(Stopped)),
        ("call_spawn4", "/root/still_running", Delegation, None),
    ];
    let want: Vec<(String, String, BackgroundKind, Option<BackgroundStatus>)> = want
        .into_iter()
        .map(|(c, w, k, s)| (c.to_string(), w.to_string(), k, s))
        .collect();
    assert_eq!(work, want);

    // A follow-up to a busy agent joins its run; a message starts nothing.
    let calls: Vec<_> = view.turns().flat_map(|t| &t.tool_uses).collect();
    for id in ["call_follow", "call_mail", "call_wait1", "call_wait2"] {
        let call = calls.iter().find(|c| c.id == id).unwrap();
        assert!(call.background.is_empty(), "{id}");
    }
    let cell = calls.iter().find(|c| c.id == "call_cell").unwrap();
    let cell = cell.background.first().unwrap();
    assert_eq!(
        cell.label.as_deref(),
        Some("text(await tools.exec_command({cmd:'cargo test --release'}))")
    );
    assert!(cell.finished.as_ref().unwrap().at > cell.started_at);
    let running: Vec<&str> = view
        .running_background_work()
        .map(|(c, _)| c.id.as_str())
        .collect();
    assert_eq!(running, ["call_spawn4"]);
}

const META: &str = r#"{"timestamp":"2026-11-02T10:00:00.000Z","type":"session_meta","payload":{"id":"019e0000-0000-7000-8000-00000000bg01","timestamp":"2026-11-02T10:00:00.000Z","cwd":"/tmp/proj","originator":"codex-tui","cli_version":"0.150.0","source":"cli"}}"#;

/// One round: its context, an assistant message, and (for `call`) a call
/// with its output.
fn round(n: usize, call: Option<(&str, &str)>) -> Vec<String> {
    let mut out = vec![
        format!(
            r#"{{"timestamp":"2026-11-02T10:{n:02}:00.000Z","type":"turn_context","payload":{{"turn_id":"r{n}","cwd":"/tmp/proj","model":"m"}}}}"#
        ),
        format!(
            r#"{{"timestamp":"2026-11-02T10:{n:02}:01.000Z","type":"response_item","payload":{{"type":"message","role":"assistant","id":"a{n}","content":[{{"type":"output_text","text":"round {n}"}}]}}}}"#
        ),
    ];
    if let Some((id, name)) = call {
        out.push(format!(
            r#"{{"timestamp":"2026-11-02T10:{n:02}:02.000Z","type":"response_item","payload":{{"type":"function_call","call_id":"{id}","name":"{name}","arguments":"{{}}"}}}}"#
        ));
        out.push(format!(
            r#"{{"timestamp":"2026-11-02T10:{n:02}:03.000Z","type":"response_item","payload":{{"type":"function_call_output","call_id":"{id}","output":"done"}}}}"#
        ));
    }
    out.push(format!(
        r#"{{"timestamp":"2026-11-02T10:{n:02}:04.000Z","type":"event_msg","payload":{{"type":"task_complete","turn_id":"r{n}"}}}}"#
    ));
    out
}

const EXEC_END: &str = r#"{"timestamp":"2026-11-02T10:59:00.000Z","type":"event_msg","payload":{"type":"exec_command_end","call_id":"c1","command":["false"],"exit_code":1,"stdout":"","stderr":"","aggregated_output":""}}"#;
const PATCH_END: &str = r#"{"timestamp":"2026-11-02T10:59:01.000Z","type":"event_msg","payload":{"type":"patch_apply_end","call_id":"p1","success":true,"changes":{"/tmp/proj/a.rs":{"type":"add","content":"fn main() {}\n"}}}}"#;

/// A process left running by a top-level `exec_command` exits in a later
/// round. Codex's exit watcher writes its `exec_command_end` at the exit
/// (a rollout of a version that keeps that event), and the `write_stdin`
/// that sees the exit can be written first. The command's turn is held
/// through the round its work's end was read in, so the event reaches the
/// watcher as it reaches a whole read.
#[test]
fn a_process_s_end_event_after_the_poll_that_saw_its_exit_reaches_the_watcher() {
    let (_temp, convo, file) = store(&format!("{META}\n"));
    let mut w = ConversationWatcher::new(convo, STEM.into());
    let mut c = Consumer::default();
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap();
    let running = r#"{"timestamp":"2026-11-02T10:01:03.000Z","type":"response_item","payload":{"type":"function_call_output","call_id":"c1","output":"Wall time: 1.0000 seconds\nProcess running with session ID 7\nOutput:\n"}}"#;
    let call = r#"{"timestamp":"2026-11-02T10:01:02.000Z","type":"response_item","payload":{"type":"function_call","call_id":"c1","name":"exec_command","arguments":"{\"cmd\":\"make serve\"}"}}"#;
    let poll = r#"{"timestamp":"2026-11-02T10:02:02.000Z","type":"response_item","payload":{"type":"function_call","call_id":"w1","name":"write_stdin","arguments":"{\"session_id\":7,\"chars\":\"\"}"}}"#;
    let exited = r#"{"timestamp":"2026-11-02T10:02:03.000Z","type":"response_item","payload":{"type":"function_call_output","call_id":"w1","output":"Wall time: 0.1000 seconds\nProcess exited with code 1\nOutput:\n"}}"#;
    let end = r#"{"timestamp":"2026-11-02T10:02:03.100Z","type":"event_msg","payload":{"type":"exec_command_end","call_id":"c1","command":["make","serve"],"exit_code":1,"stdout":"","stderr":"","aggregated_output":""}}"#;
    let mut r1 = round(1, None);
    let done1 = r1.pop().unwrap();
    let mut r2 = round(2, None);
    let done2 = r2.pop().unwrap();
    let lines: Vec<String> = r1
        .into_iter()
        .chain([call.to_string(), running.to_string(), done1])
        .chain(r2)
        .chain([poll.to_string(), exited.to_string(), end.to_string(), done2])
        .collect();
    for line in &lines {
        writeln!(f, "{line}").unwrap();
        f.flush().unwrap();
        c.take(w.poll().unwrap());
        assert_eq!(
            serde_json::to_value(&c.turns).unwrap(),
            serde_json::to_value(whole(&file)).unwrap(),
            "after {line}"
        );
    }
    let failed = c
        .turns
        .iter()
        .flat_map(|t| &t.tool_uses)
        .find(|t| t.id == "c1")
        .and_then(|t| t.result.as_ref())
        .is_some_and(|r| r.is_error);
    assert!(failed, "the exit code reached the command");
}

/// A documented gap: a command's or patch's end written after its round
/// is over (Codex writes it within the round; no sampled rollout has one
/// later) reaches a whole read, but not a turn the watcher has let go of.
#[test]
fn a_command_or_patch_end_after_its_round_reaches_only_a_whole_read() {
    let temp = tempfile::tempdir().unwrap();
    let codex = temp.path().join(".codex");
    let day = codex.join("sessions/2026/11/02");
    std::fs::create_dir_all(&day).unwrap();
    let file = day.join(format!("{STEM}.jsonl"));
    std::fs::write(&file, format!("{META}\n")).unwrap();
    let convo = CodexConvo::with_resolver(PathResolver::new().with_codex_dir(&codex));
    let mut w = ConversationWatcher::new(convo, STEM.into());
    let mut c = Consumer::default();
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap();
    let lines = round(1, Some(("c1", "exec_command")))
        .into_iter()
        .chain(round(2, Some(("p1", "apply_patch"))))
        .chain(round(3, None))
        .chain([EXEC_END.to_string(), PATCH_END.to_string()]);
    for line in lines {
        writeln!(f, "{line}").unwrap();
        f.flush().unwrap();
        c.take(w.poll().unwrap());
    }
    let want = whole(&file);
    let failed = |turns: &[Turn]| {
        turns
            .iter()
            .flat_map(|t| &t.tool_uses)
            .find(|t| t.id == "c1")
            .and_then(|t| t.result.as_ref())
            .is_some_and(|r| r.is_error)
    };
    let patched = |turns: &[Turn]| {
        turns
            .iter()
            .flat_map(|t| &t.file_mutations)
            .any(|m| m.tool_id.as_deref() == Some("p1"))
    };
    assert!(failed(&want) && patched(&want), "the whole read takes both");
    assert!(
        !failed(&c.turns) && !patched(&c.turns),
        "the watcher let both turns go with their rounds"
    );
}
