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
//! So whether a command's end is recorded is the setting's, which the chat
//! does not show. [`completion_recording`] reads it from the settings
//! files, in Gemini's precedence (system over workspace over user over
//! system defaults): `inject`/`notify` is
//! [`EndRecording::Recorded`], `silent` (or no file setting it) is
//! [`EndRecording::NotRecorded`], a file that cannot be read is
//! [`EndRecording::Unknown`]. The files say how the CLI is set *now*, not
//! when the session ran; a chat that holds a completion note was recorded
//! with ends on, whatever the files say now.
//!
//! Checked against the Gemini CLI source only: no chat on the machine this
//! was written on ran a background command.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use std::path::{Path, PathBuf};

use toolpath_convo::{
    BackgroundFinish, BackgroundKind, BackgroundStatus, BackgroundWork, EndRecording, Turn,
};

/// The most of a label taken from a call's input.
const LABEL_CHARS: usize = 120;

/// Fill in the background work of a chat's turns, in chat order: each
/// background command's launch from its call's result, and its end from
/// the first later message that reports it. A completion for a PID with
/// nothing running ends nothing. `recording` is what the settings say of
/// ends ([`completion_recording`]); a chat holding any completion note
/// records them.
pub(crate) fn fill(turns: &mut [Turn], recording: EndRecording) {
    let recording = if turns.iter().any(|t| !ends(&t.text, None).is_empty()) {
        EndRecording::Recorded
    } else {
        recording
    };
    // (turn, call) of each command running, by PID.
    let mut running: HashMap<String, (usize, usize)> = HashMap::new();
    for t in 0..turns.len() {
        for (pid, finish) in ends(&turns[t].text, time(&turns[t].timestamp)) {
            if let Some((rt, rc)) = running.remove(&pid)
                && let Some(work) = turns[rt].tool_uses[rc].background.as_mut()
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
            let label = call
                .input
                .get("description")
                .or_else(|| call.input.get("command"))
                .and_then(|v| v.as_str())
                .and_then(|s| s.lines().map(str::trim).find(|l| !l.is_empty()))
                .map(|l| l.chars().take(LABEL_CHARS).collect());
            call.background = Some(BackgroundWork {
                id: pid.clone(),
                kind: BackgroundKind::Task,
                label,
                started_at: at,
                finished: None,
                end_recording: recording,
            });
            running.insert(pid, (t, c));
        }
    }
}

/// The settings files Gemini CLI reads, highest precedence first: system,
/// the project's workspace, the user's (`<gemini dir>/settings.json`),
/// system defaults (`packages/cli/src/config/settings.ts`).
pub(crate) fn settings_files(gemini_dir: Option<&Path>, project: Option<&str>) -> Vec<PathBuf> {
    let system = std::env::var_os("GEMINI_CLI_SYSTEM_SETTINGS_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(if cfg!(target_os = "macos") {
                "/Library/Application Support/GeminiCli/settings.json"
            } else if cfg!(windows) {
                "C:\\ProgramData\\gemini-cli\\settings.json"
            } else {
                "/etc/gemini-cli/settings.json"
            })
        });
    let defaults = std::env::var_os("GEMINI_CLI_SYSTEM_DEFAULTS_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|| system.with_file_name("system-defaults.json"));
    let mut files = vec![system];
    if let Some(project) = project {
        files.push(Path::new(project).join(".gemini/settings.json"));
    }
    if let Some(dir) = gemini_dir {
        files.push(dir.join("settings.json"));
    }
    files.push(defaults);
    files
}

/// Whether a background command's end is written, by the first of `files`
/// (highest precedence first) that sets
/// `tools.shell.backgroundCompletionBehavior`. No file setting it means
/// the default, `silent`. A file that exists but cannot be read or parsed
/// might set it: [`EndRecording::Unknown`].
pub(crate) fn completion_recording(files: &[PathBuf]) -> EndRecording {
    for file in files {
        let text = match std::fs::read_to_string(file) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return EndRecording::Unknown,
        };
        let Ok(settings) = serde_json::from_str::<serde_json::Value>(&strip_comments(&text)) else {
            return EndRecording::Unknown;
        };
        let value = settings
            .pointer("/tools/shell/backgroundCompletionBehavior")
            .and_then(|v| v.as_str());
        match value {
            Some("inject" | "notify") => return EndRecording::Recorded,
            Some("silent") => return EndRecording::NotRecorded,
            Some(_) => return EndRecording::Unknown,
            None => continue,
        }
    }
    EndRecording::NotRecorded
}

/// `text` with `//` line comments and `/* */` block comments outside
/// strings removed: Gemini's settings files are JSON with comments.
fn strip_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            if c == '\\' {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_string = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                for n in chars.by_ref() {
                    if n == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut prev = ' ';
                for n in chars.by_ref() {
                    if prev == '*' && n == '/' {
                        break;
                    }
                    prev = n;
                }
            }
            _ => out.push(c),
        }
    }
    out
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
            BackgroundFinish {
                at,
                status,
                summary,
            },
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
    use toolpath_convo::{Role, ToolInvocation, ToolResult};

    fn turn(id: &str, at: &str, text: &str, calls: Vec<ToolInvocation>) -> Turn {
        Turn {
            provider: None,
            id: id.into(),
            parent_id: None,
            group_id: None,
            role: if calls.is_empty() {
                Role::User
            } else {
                Role::Assistant
            },
            timestamp: at.into(),
            text: text.into(),
            thinking: None,
            thinking_signature: None,
            tool_uses: calls,
            model: None,
            stop_reason: None,
            token_usage: None,
            attributed_token_usage: None,
            environment: None,
            delegations: vec![],
            file_mutations: vec![],
        }
    }

    fn shell(id: &str, result: &str) -> ToolInvocation {
        ToolInvocation {
            id: id.into(),
            name: "run_shell_command".into(),
            input: json!({"command": "npm run dev", "is_background": true}),
            result: Some(ToolResult {
                content: result.into(),
                is_error: false,
            }),
            category: None,
            background: None,
        }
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
        fill(&mut turns, EndRecording::Unknown);
        let calls = &turns[0].tool_uses;
        let dev = calls[0].background.as_ref().unwrap();
        assert_eq!((dev.id.as_str(), dev.kind), ("4242", BackgroundKind::Task));
        assert_eq!(dev.label.as_deref(), Some("npm run dev"));
        // A completion note in the chat says ends are recorded.
        assert_eq!(dev.end_recording, EndRecording::Recorded);
        assert!(dev.is_running());
        let moved = calls[1].background.as_ref().unwrap();
        let end = moved.finished.as_ref().unwrap();
        assert_eq!(end.status, BackgroundStatus::Failed);
        assert_eq!(end.summary.as_deref(), Some("exit 1"));
        assert_eq!(end.at, time("2026-11-01T10:05:00Z"));
        assert!(calls[2].background.is_none());
    }

    #[test]
    fn with_no_completion_note_the_settings_say_whether_ends_are_recorded() {
        let launch = || {
            vec![turn(
                "m1",
                "2026-11-01T10:00:00Z",
                "",
                vec![shell(
                    "c1",
                    "Command is running in background. PID: 1. Initial output:\n",
                )],
            )]
        };
        let dir = tempfile::tempdir().unwrap();
        let user = dir.path().join("user.json");
        let project = dir.path().join("project.json");
        let missing = dir.path().join("none.json");
        let recording = |files: &[PathBuf]| {
            let mut turns = launch();
            fill(&mut turns, completion_recording(files));
            turns[0].tool_uses[0].background.clone().unwrap()
        };
        // No file sets it: the default, silent, writes no end.
        let work = recording(std::slice::from_ref(&missing));
        assert_eq!(work.end_recording, EndRecording::NotRecorded);
        assert!(!work.is_running() && work.may_be_running());
        std::fs::write(
            &user,
            r#"{ // mine
          "tools": {"shell": {"backgroundCompletionBehavior": "notify"}} }"#,
        )
        .unwrap();
        assert_eq!(
            recording(&[missing, user.clone()]).end_recording,
            EndRecording::Recorded
        );
        // A higher-precedence file wins.
        std::fs::write(
            &project,
            r#"{"tools":{"shell":{"backgroundCompletionBehavior":"silent"}}}"#,
        )
        .unwrap();
        assert_eq!(
            recording(&[project.clone(), user.clone()]).end_recording,
            EndRecording::NotRecorded
        );
        // One that does not parse might set anything.
        std::fs::write(&project, "{ not json").unwrap();
        assert_eq!(
            recording(&[project, user]).end_recording,
            EndRecording::Unknown
        );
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
