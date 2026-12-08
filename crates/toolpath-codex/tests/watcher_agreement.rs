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
use toolpath_convo::{BackgroundKind, BackgroundStatus, ConversationProvider, Turn, WatcherEvent};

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
        assert!(call.background.is_none(), "{id}");
    }
    let cell = calls.iter().find(|c| c.id == "call_cell").unwrap();
    let cell = cell.background.as_ref().unwrap();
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

/// The rounds `1..=rounds`, the first with an exec call `c1` and the
/// second with a patch call `p1`, a line each.
fn rounds_with_calls(rounds: std::ops::RangeInclusive<usize>) -> Vec<String> {
    rounds
        .flat_map(|n| {
            let call = match n {
                1 => Some(("c1", "exec_command")),
                2 => Some(("p1", "apply_patch")),
                _ => None,
            };
            round(n, call)
        })
        .collect()
}

/// Write each of `writes` (one or more lines) after the session meta, with
/// a poll after each; with `agree`, the consumer must hold the whole read
/// after every poll. Returns what the consumer holds and the whole read.
fn replay_writes(writes: &[Vec<String>], agree: bool) -> (Vec<Turn>, Vec<Turn>) {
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
    for (i, write) in writes.iter().enumerate() {
        f.write_all(
            write
                .iter()
                .map(|l| format!("{l}\n"))
                .collect::<String>()
                .as_bytes(),
        )
        .unwrap();
        f.flush().unwrap();
        c.take(w.poll().unwrap());
        if agree {
            assert_eq!(
                c.json(),
                serde_json::to_value(whole(&file)).unwrap(),
                "after write {i}"
            );
        }
    }
    (c.turns, whole(&file))
}

/// `rounds` rounds, then the late ends `tail`, each line written and
/// polled in turn.
fn late_ends(rounds: usize, tail: &[&str]) -> (Vec<Turn>, Vec<Turn>) {
    let writes: Vec<Vec<String>> = rounds_with_calls(1..=rounds)
        .into_iter()
        .chain(tail.iter().map(|l| l.to_string()))
        .map(|l| vec![l])
        .collect();
    replay_writes(&writes, false)
}

fn failed(turns: &[Turn]) -> bool {
    turns
        .iter()
        .flat_map(|t| &t.tool_uses)
        .find(|t| t.id == "c1")
        .and_then(|t| t.result.as_ref())
        .is_some_and(|r| r.is_error)
}

fn patched(turns: &[Turn]) -> bool {
    turns
        .iter()
        .flat_map(|t| &t.file_mutations)
        .any(|m| m.tool_id.as_deref() == Some("p1"))
}

/// A command's or patch's end written after its round is over (Codex
/// writes it within the round) reaches the turn the watcher let go of, as
/// it reaches a whole read: the exit code's error and the patch's file
/// mutations arrive as `TurnUpdated`.
#[test]
fn a_command_or_patch_end_after_its_round_updates_the_released_turn() {
    let (got, want) = late_ends(4, &[EXEC_END, PATCH_END]);
    assert!(failed(&want) && patched(&want), "the whole read takes both");
    assert_eq!(
        serde_json::to_value(&got).unwrap(),
        serde_json::to_value(&want).unwrap()
    );
}

/// The window is bounded: an end written in the eighth round after its
/// call's (`LINGER_ROUNDS`) still lands; one written later reaches a whole
/// read only.
#[test]
fn an_end_many_rounds_late_reaches_only_a_whole_read() {
    let (got, want) = late_ends(1 + 8, &[EXEC_END]);
    assert!(failed(&want) && failed(&got), "eight rounds on, it lands");
    let (got, want) = late_ends(1 + 9, &[EXEC_END]);
    assert!(failed(&want), "the whole read takes the late end");
    assert!(!failed(&got), "the turn expired");
}

/// A late end for a turn in its last lingering round, written in one write
/// with the next round's start (which takes the turn past its window): the
/// end still lands and the turn is sent whole, before it expires at the
/// end of the poll.
#[test]
fn a_late_end_written_with_the_round_that_expires_its_turn_lands_whole() {
    let mut writes: Vec<Vec<String>> = rounds_with_calls(1..=9)
        .into_iter()
        .map(|l| vec![l])
        .collect();
    let mut last = vec![EXEC_END.to_string()];
    last.extend(round(10, None));
    writes.push(last);
    let (got, want) = replay_writes(&writes, true);
    assert!(failed(&got));
    assert_eq!(
        serde_json::to_value(&got).unwrap(),
        serde_json::to_value(&want).unwrap()
    );
}

/// A late record that launches work on a turn the watcher let go of (a v2
/// subagent's `started` item) makes it able to change again: it is held,
/// so the agent's end many rounds later still reaches it.
#[test]
fn a_late_launch_holds_its_turn_again_until_the_work_ends() {
    let item = |kind: &str, id: &str| {
        format!(
            r#"{{"timestamp":"2026-11-02T10:58:00.000Z","type":"event_msg","payload":{{"type":"item_completed","thread_id":"th-root","turn_id":"r","item":{{"type":"SubAgentActivity","id":"{id}","kind":"{kind}","agent_thread_id":"th-x","agent_path":"/root/x","model":null,"reasoning_effort":null}}}}}}"#
        )
    };
    let mut writes: Vec<Vec<String>> = rounds_with_calls(1..=3)
        .into_iter()
        .map(|l| vec![l])
        .collect();
    writes.push(vec![item("started", "c1")]);
    writes.extend(rounds_with_calls(4..=20).into_iter().map(|l| vec![l]));
    writes.push(vec![item("completed", "done-1")]);
    let (got, _) = replay_writes(&writes, true);
    let work = got
        .iter()
        .flat_map(|t| &t.tool_uses)
        .find(|c| c.id == "c1")
        .and_then(|c| c.background.as_ref())
        .expect("the late launch");
    assert!(work.finished.is_some(), "the end reached the held turn");
}

/// At most `LINGER_TURNS` (1024) released turns linger: a round of more
/// than that many turns expires the older ones at once, and a late end for
/// one of them reaches a whole read only.
#[test]
fn the_lingering_turns_are_capped_by_count() {
    let mut big = vec![format!(
        r#"{{"timestamp":"2026-11-02T10:02:00.000Z","type":"turn_context","payload":{{"turn_id":"r2","cwd":"/tmp/proj","model":"m"}}}}"#
    )];
    for k in 0..1030 {
        big.push(format!(
            r#"{{"timestamp":"2026-11-02T10:02:01.000Z","type":"response_item","payload":{{"type":"message","role":"assistant","id":"big{k}","content":[{{"type":"output_text","text":"step {k}"}}]}}}}"#
        ));
    }
    big.push(
        r#"{"timestamp":"2026-11-02T10:02:02.000Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"r2"}}"#
            .to_string(),
    );
    let writes = vec![
        round(1, Some(("c1", "exec_command"))),
        big,
        round(3, None),
        vec![EXEC_END.to_string()],
    ];
    let (got, want) = replay_writes(&writes, false);
    assert!(failed(&want), "the whole read takes the late end");
    assert!(
        !failed(&got),
        "c1's turn expired with the cap, rounds early"
    );
    // Without the flood, the same end lands.
    let writes = vec![
        round(1, Some(("c1", "exec_command"))),
        round(2, None),
        round(3, None),
        vec![EXEC_END.to_string()],
    ];
    let (got, _) = replay_writes(&writes, false);
    assert!(failed(&got));
}
