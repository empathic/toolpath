//! Background work in a Gemini CLI chat: shell commands left running.
//!
//! Gemini delegates synchronously: a `task` (or `invoke_agent`) call's
//! result is the sub-agent's answer, written once the sub-agent has ended,
//! so a delegation is never background work. A `run_shell_command` can
//! outlive its call, though, two ways (`packages/core/src/tools/shell.ts`):
//!
//! - called with `is_background: true`, it answers `Command is running in
//!   background. PID: <pid>. Initial output: …`;
//! - moved to the background while it runs (Ctrl+B), it answers `Command
//!   moved to background (PID: <pid>). Output hidden. …`.
//!
//! Its end is written only when the user's
//! `tools.shell.backgroundCompletionBehavior` is `inject` or `notify` (the
//! default, `silent`, writes nothing): a later message then carries
//! `[Background command completed successfully. Output saved to
//! …/background-<pid>.log]`, or `… completed with error: <message>. …`
//! (`ShellExecutionService.formatShellBackgroundCompletion`).
//!
//! So whether a command's end is recorded is the setting's, which the
//! chat does not name. Only a note the CLI wrote counts, one in a turn
//! that is not the model's (an assistant turn may quote a note). A note
//! shows the process that wrote it had ends on, so a chat holding one
//! marks its commands [`EndRecording::Recorded`]; a resumed chat can span
//! processes, so consumers should scope by `started_at`. A chat holding
//! none does not say: [`EndRecording::Unknown`]. The settings files are
//! not read: they say how the CLI is set now, not when the session ran.
//!
//! The PID is the operating-system process id of the shell the CLI
//! spawned, so it is also the work's [`BackgroundWork::pid`]: with ends
//! unrecorded, asking the system after that process is the only way a
//! consumer learns whether the command still runs.
//!
//! Checked against the Gemini CLI source only: no chat on the machine this
//! was written on ran a background command.

use std::collections::HashMap;

use chrono::{DateTime, Utc};

use toolpath_convo::{
    BackgroundFinish, BackgroundKind, BackgroundStatus, BackgroundWork, EndRecording, Role, Turn,
};

/// The most of a label taken from a call's input.
const LABEL_CHARS: usize = 120;

/// Fill in the background work of a chat's turns, in chat order: each
/// background command's launch from its call's result, and its end from
/// the first later message that reports it. A completion for a PID with
/// nothing running ends nothing, and a note in an assistant turn (the
/// model quoting one) is not a note. A chat holding any completion note
/// records ends ([`EndRecording::Recorded`]); in one holding none, whether
/// they are written is not known ([`EndRecording::Unknown`]).
pub(crate) fn fill(turns: &mut [Turn]) {
    let recording = if turns.iter().any(|t| !notes(t, None).is_empty()) {
        EndRecording::Recorded
    } else {
        EndRecording::Unknown
    };
    // (turn, call) of each command running, by PID.
    let mut running: HashMap<String, (usize, usize)> = HashMap::new();
    for t in 0..turns.len() {
        for (pid, finish) in notes(&turns[t], time(&turns[t].timestamp)) {
            if let Some((rt, rc)) = running.remove(&pid)
                && let Some(work) = turns[rt].tool_uses[rc].background_work_mut(&pid)
            {
                work.finished = Some(finish);
            }
        }
        let at = time(&turns[t].timestamp);
        for (c, call) in turns[t].tool_uses.iter_mut().enumerate() {
            if call.name != "run_shell_command" {
                continue;
            }
            let Some(result) = call.result.as_ref().filter(|r| !r.is_error) else {
                continue;
            };
            let Some(pid) = launched(&result.content) else {
                continue;
            };
            let label: Option<String> = call
                .input
                .get("description")
                .or_else(|| call.input.get("command"))
                .and_then(|v| v.as_str())
                .and_then(|s| s.lines().map(str::trim).find(|l| !l.is_empty()))
                .map(|l| l.chars().take(LABEL_CHARS).collect());
            // A result names one PID, so a call starts one command; the
            // list is set whole, so a fill run again over the same turns
            // adds nothing.
            call.background = vec![
                BackgroundWork::new(pid.clone(), BackgroundKind::Task)
                    .with_label(label)
                    .with_started_at(at)
                    .with_end_recording(recording)
                    // The PID is the shell's operating-system process id
                    // (`ShellExecutionService`), so a consumer on the same
                    // machine can ask the system whether it still runs. One
                    // too long for a `u32` is kept as the id alone.
                    .with_pid(pid.parse::<u32>().ok()),
            ];
            running.insert(pid, (t, c));
        }
    }
}

/// The background command ends the CLI reported in `turn`: none in an
/// assistant turn, whose text is the model's.
fn notes(turn: &Turn, at: Option<DateTime<Utc>>) -> Vec<(String, BackgroundFinish)> {
    if turn.role == Role::Assistant {
        return Vec::new();
    }
    ends(&turn.text, at)
}

/// The PID a shell call's result says it left running.
fn launched(result: &str) -> Option<String> {
    let rest = result
        .strip_prefix("Command is running in background. PID: ")
        .or_else(|| result.strip_prefix("Command moved to background (PID: "))?;
    let pid: String = rest.chars().take_while(char::is_ascii_digit).collect();
    Some(pid).filter(|p| !p.is_empty())
}

/// The background command ends a message's text reports, by PID.
fn ends(text: &str, at: Option<DateTime<Utc>>) -> Vec<(String, BackgroundFinish)> {
    const OPEN: &str = "[Background command completed ";
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(from) = rest.find(OPEN) {
        rest = &rest[from + OPEN.len()..];
        let Some(close) = rest.find(']') else { break };
        let note = &rest[..close];
        let Some((how, log)) = note.split_once(". Output saved to ") else {
            continue;
        };
        let Some(pid) = log
            .rsplit_once("background-")
            .and_then(|(_, f)| f.strip_suffix(".log"))
            .filter(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
        else {
            continue;
        };
        let (status, summary) = match how.strip_prefix("with error: ") {
            Some(error) => (BackgroundStatus::Failed, Some(error.to_string())),
            None => (BackgroundStatus::Completed, None),
        };
        out.push((
            pid.to_string(),
            BackgroundFinish::new(status)
                .with_at(at)
                .with_summary(summary),
        ));
    }
    out
}

fn time(timestamp: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(timestamp)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use toolpath_convo::{ToolInvocation, ToolResult};

    fn turn(id: &str, at: &str, text: &str, calls: Vec<ToolInvocation>) -> Turn {
        Turn::new(
            id,
            if calls.is_empty() {
                Role::User
            } else {
                Role::Assistant
            },
            at,
        )
        .with_text(text)
        .with_tool_uses(calls)
    }

    fn shell(id: &str, result: &str) -> ToolInvocation {
        ToolInvocation::new(
            id,
            "run_shell_command",
            json!({"command": "npm run dev", "is_background": true}),
        )
        .with_result(ToolResult::new(result))
    }

    #[test]
    fn a_background_command_runs_until_a_completion_names_its_pid() {
        let mut turns = vec![
            turn(
                "m1",
                "2026-11-01T10:00:00Z",
                "",
                vec![
                    shell(
                        "c1",
                        "Command is running in background. PID: 4242. Initial output:\nready",
                    ),
                    shell(
                        "c2",
                        "Command moved to background (PID: 77). Output hidden. Press Ctrl+B to view.",
                    ),
                    shell("c3", "Output: ok\nExit Code: 0"),
                ],
            ),
            turn(
                "m2",
                "2026-11-01T10:05:00Z",
                "[Background command completed with error: exit 1. Output saved to /tmp/x/background-77.log]\n\n[Background command completed successfully. Output saved to /tmp/x/background-9.log]",
                vec![],
            ),
        ];
        fill(&mut turns);
        let calls = &turns[0].tool_uses;
        let dev = calls[0].background.first().unwrap();
        assert_eq!((dev.id.as_str(), dev.kind), ("4242", BackgroundKind::Task));
        // The PID is the system's, so it is the work's `pid` too.
        assert_eq!(dev.pid, Some(4242));
        assert_eq!(dev.label.as_deref(), Some("npm run dev"));
        // A completion note in the chat says ends are recorded.
        assert_eq!(dev.end_recording, EndRecording::Recorded);
        assert!(dev.is_running());
        let moved = calls[1].background.first().unwrap();
        let end = moved.finished.as_ref().unwrap();
        assert_eq!(end.status, BackgroundStatus::Failed);
        assert_eq!(end.summary.as_deref(), Some("exit 1"));
        assert_eq!(end.at, time("2026-11-01T10:05:00Z"));
        assert!(calls[2].background.is_empty());
    }

    #[test]
    fn with_no_completion_note_whether_ends_are_recorded_is_unknown() {
        let mut turns = vec![turn(
            "m1",
            "2026-11-01T10:00:00Z",
            "",
            vec![shell(
                "c1",
                "Command is running in background. PID: 1. Initial output:\n",
            )],
        )];
        fill(&mut turns);
        let work = turns[0].tool_uses[0].background[0].clone();
        assert_eq!(work.end_recording, EndRecording::Unknown);
        assert!(!work.is_running() && work.may_be_running());
        // What a consumer has left to go on: the process id.
        assert_eq!(work.pid, Some(1));
    }

    #[test]
    fn a_pid_too_long_for_the_system_is_the_id_alone() {
        let mut turns = vec![turn(
            "m1",
            "2026-11-01T10:00:00Z",
            "",
            vec![shell(
                "c1",
                "Command is running in background. PID: 99999999999. Initial output:\n",
            )],
        )];
        fill(&mut turns);
        let work = turns[0].tool_uses[0].background[0].clone();
        assert_eq!(work.id, "99999999999");
        assert_eq!(work.pid, None);
    }

    #[test]
    fn a_note_the_model_quotes_is_not_an_end_nor_says_ends_are_recorded() {
        let mut turns = vec![
            turn(
                "m1",
                "2026-11-01T10:00:00Z",
                "",
                vec![shell(
                    "c1",
                    "Command is running in background. PID: 5. Initial output:\n",
                )],
            ),
            turn(
                "m2",
                "2026-11-01T10:01:00Z",
                "It will say [Background command completed successfully. Output saved to /tmp/x/background-5.log]",
                vec![],
            ),
        ];
        turns[1].role = Role::Assistant;
        fill(&mut turns);
        let work = turns[0].tool_uses[0].background.first().unwrap();
        assert!(work.finished.is_none());
        assert_eq!(work.end_recording, EndRecording::Unknown);
    }

    #[test]
    fn launched_reads_only_a_background_receipt() {
        assert_eq!(
            launched("Command is running in background. PID: 12. Initial output:\n").as_deref(),
            Some("12")
        );
        assert_eq!(
            launched("Output: Command is running in background. PID: 12."),
            None
        );
    }
}
