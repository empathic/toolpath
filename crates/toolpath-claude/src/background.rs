//! Background work in a Claude Code transcript: what a call left running,
//! and what says it ended.
//!
//! Claude Code answers several calls at once with a receipt and runs the
//! work out of the model's sight. Each launch is the call's result, with a
//! structured `toolUseResult` on the carrying entry and the same facts in
//! its text:
//!
//! - `Agent` (and the older `Task`): `Async agent launched successfully.`,
//!   `toolUseResult.{isAsync: true, agentId, description}` — for every
//!   delegation, whether or not it asked to run in the background.
//! - `SendMessage` to a subagent that had stopped: `toolUseResult.resumedAgentId`
//!   — the same agent runs again, under the same id.
//! - `Bash` with `run_in_background`, or one that outran its timeout:
//!   `toolUseResult.backgroundTaskId`.
//! - `Monitor`: `Monitor started (task <id>, …`, `toolUseResult.taskId`.
//! - An MCP tool still running after its time limit: `It was moved to the
//!   background as task <id>`, with no structured result.
//!
//! The end arrives later as a `<task-notification>` block naming the
//! `<task-id>`, its `<status>` and a `<summary>`, and usually the
//! `<tool-use-id>` of the call that started the run it ends (the `Agent`
//! call, or the `SendMessage` that resumed it); many name only the
//! task. A run's end can be written after the next run's launch, so
//! the call it names decides which run it ends ([`Run`]). Claude Code
//! writes it as a user entry when the agent was idle, and as a
//! `queued_command` attachment entry when it was busy. Both carry
//! `origin.kind: "task-notification"`. A notification with no `<status>`
//! is not an end: a monitor's events come that way, and its end is the
//! event `[Monitor expired …]`. A successful `TaskStop` (or the older
//! `KillShell`, not seen in the transcripts sampled) ends the task it
//! names, whether or not a notification follows.
//!
//! Claude Code resumes only a subagent that has stopped, so a resume
//! ends every earlier run of that agent still open here, as
//! [`BackgroundStatus::Ended`]: some runs' ends are never written, or are
//! queued past the resume. A later notification naming such a run's call
//! says how it ended, until a later run of the same work has finished: by
//! then a queued end would have been written, and `Ended` is final. An end naming a call the transcript never shows
//! (one sampled resumed run's end does) falls to the task's oldest
//! running run.
//!
//! Not read: a subagent the person resumes from its transcript view. Its
//! notification says so with no status and no call, and no call starts
//! the run, so there is nothing to record it on; its end, when it comes,
//! ends nothing.
//!
//! [`Tracker`] folds these into [`ToolInvocation::background`] in file
//! order. A whole read and the watcher run the same fold, so a watcher's
//! updates come to what a whole read of the same lines shows.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde_json::Value;
use toolpath_convo::{
    BackgroundFinish, BackgroundKind, BackgroundStatus, BackgroundWork, EndRecording,
    ToolInvocation,
};

use crate::types::ConversationEntry;

/// The most of a label taken from a call's input.
const LABEL_CHARS: usize = 120;

/// The calls a fold can reach, wherever their turns are held.
pub(crate) trait Calls {
    /// The call `id`, and the time of the turn that made it.
    fn call_mut(&mut self, id: &str) -> Option<(&mut ToolInvocation, Option<DateTime<Utc>>)>;

    /// Whether the fold has read the call `id`, whatever became of it
    /// since: a call it can no longer reach was let go of once nothing on
    /// it could change, which a call it never read was not.
    fn seen(&self, id: &str) -> bool;

    /// Note that the call `id` changed, so its turn is due an update.
    fn touched(&mut self, id: &str);

    /// The calls read whose results have not been read yet.
    fn awaiting(&self) -> Vec<String>;
}

/// The fold over a transcript's background work.
#[derive(Debug, Default)]
pub(crate) struct Tracker {
    /// Calls whose work is running, by the work's id, in launch order.
    running: HashMap<String, Vec<String>>,
    /// Ends read before the launch they end, oldest first. A launch is a
    /// call's result, so, the file being written in the order things
    /// happened, only a call read before the end whose result is still to
    /// come can be its launch: an end is held only while such a call still
    /// awaits its result. (The rule this replaces held every early end, up
    /// to 256, for any later launch its time allowed; of 1258 early ends in
    /// 1598 sampled transcripts, none ever met one.)
    early: Vec<Early>,
    /// The calls awaiting their results when a held early end was read,
    /// each with the number ([`Early::since`]) of the first such end: a
    /// call is read before the end numbered `k` exactly when it is here
    /// with a number at most `k`. Emptied with `early`.
    awaited: HashMap<String, usize>,
    /// Early ends held so far, to number the next.
    held: usize,
    /// Runs a resume ended ([`BackgroundStatus::Ended`]) whose own end
    /// may still come and say how, by the work's id. Once a later run of
    /// the same work has finished, an earlier run's queued end would have
    /// been written: the run is final, and leaves this list.
    refinable: HashMap<String, Vec<String>>,
}

/// An end read before any run it could end, numbered in the order such
/// ends were held: the calls in [`Tracker::awaited`] numbered at most
/// `since` are the ones that could still be the launch it ends.
#[derive(Debug)]
struct Early {
    end: End,
    since: usize,
}

/// An end the transcript recorded.
#[derive(Debug, Clone, PartialEq)]
struct End {
    run: Run,
    finish: BackgroundFinish,
}

/// Which run an end is the end of.
///
/// The same work can run more than once (a subagent resumed), and a run's
/// end can be written after the next run's launch, when the news of it
/// was queued. A notification names the call that started its run, when
/// it names one; one that names only the task ends the run of it that
/// started first. A stop stops what runs now: the run started last.
#[derive(Debug, Clone, PartialEq)]
enum Run {
    /// The run the call `call` started. `task` is the work's id, for a
    /// call the transcript never shows (a run started from somewhere the
    /// transcript does not record): that end falls to the task's oldest
    /// running run.
    Call { call: String, task: Option<String> },
    /// The earliest run of this task still running.
    Oldest(String),
    /// The latest run of this task still running.
    Newest(String),
}

impl Tracker {
    /// Read the result of the call `call_id`, just merged into it from
    /// `entry`: a launch, or a stop. `single` says whether the result is
    /// the entry's only one, so that the entry's `toolUseResult` is its.
    /// The caller passes only a result it merged: a repeat of a result
    /// already read is not read again. Returns the calls whose runs it made
    /// final (see [`Self::is_refinable`]), so that a holder of their turns
    /// can let them go.
    pub(crate) fn result(
        &mut self,
        calls: &mut impl Calls,
        call_id: &str,
        entry: &ConversationEntry,
        single: bool,
    ) -> Vec<String> {
        let made_final = self.read_result(calls, call_id, entry, single);
        // That call is answered: an end that only calls answered now could
        // have been launched by has no launch to come.
        if self.awaited.remove(call_id).is_some() {
            let oldest = self.awaited.values().min().copied();
            self.early
                .retain(|early| oldest.is_some_and(|k| k <= early.since));
        }
        if self.early.is_empty() {
            self.awaited.clear();
        }
        made_final
    }

    fn read_result(
        &mut self,
        calls: &mut impl Calls,
        call_id: &str,
        entry: &ConversationEntry,
        single: bool,
    ) -> Vec<String> {
        let structured = if single {
            entry.tool_use_result.as_ref()
        } else {
            None
        };
        let at = time(&entry.timestamp);
        let Some((call, called_at)) = calls.call_mut(call_id) else {
            return Vec::new();
        };
        if call.background.is_some() {
            // Read already: a result is read once.
            return Vec::new();
        }
        if let Some(task) = stopped(call, structured) {
            return self.end(
                calls,
                End {
                    run: Run::Newest(task),
                    finish: BackgroundFinish {
                        at,
                        status: BackgroundStatus::Stopped,
                        summary: None,
                    },
                },
            );
        }
        let Some((id, kind, label)) = launch(call, structured) else {
            return Vec::new();
        };
        let resumes = resumed(call, structured).is_some();
        if resumes {
            // Claude Code resumes only a subagent that has stopped, so every
            // earlier run of it has ended, whether or not its end has been
            // written (it may be queued, or never come). How is not known
            // until a notification naming its call says. An end held for
            // the task alone belongs to one of those runs, not this one.
            self.early.retain(|early| match &early.end.run {
                Run::Oldest(task) | Run::Newest(task) => *task != id,
                Run::Call { .. } => true,
            });
            for earlier in self.running.remove(&id).unwrap_or_default() {
                if let Some((earlier_call, _)) = calls.call_mut(&earlier)
                    && let Some(work) = earlier_call.background.as_mut()
                {
                    work.finished = Some(BackgroundFinish {
                        at,
                        status: BackgroundStatus::Ended,
                        summary: None,
                    });
                    calls.touched(&earlier);
                    self.refinable.entry(id.clone()).or_default().push(earlier);
                }
            }
        }
        // An end written between the call and its receipt is this run's;
        // one written before the call is an earlier run's.
        let early = self
            .early
            .iter()
            .position(|Early { end, .. }| match &end.run {
                Run::Call { call, .. } => call == call_id,
                Run::Oldest(task) | Run::Newest(task) => {
                    *task == id
                        && match (end.finish.at, called_at) {
                            (Some(ended), Some(called)) => ended >= called,
                            _ => true,
                        }
                }
            });
        let finished = early.map(|k| self.early.remove(k).end.finish);
        if finished.is_none() {
            self.running
                .entry(id.clone())
                .or_default()
                .push(call_id.to_string());
        }
        let Some((call, _)) = calls.call_mut(call_id) else {
            return Vec::new();
        };
        call.background = Some(BackgroundWork {
            id,
            kind,
            label,
            started_at: at,
            finished,
            // Claude Code's task notifier writes every end: a subagent's,
            // a background command's, a monitor's expiry.
            end_recording: EndRecording::Recorded,
        });
        calls.touched(call_id);
        Vec::new()
    }

    /// Read the ends `entry` records, if it is a task notification.
    /// Returns the calls whose runs they made final, as
    /// [`Self::result`] does.
    pub(crate) fn entry(
        &mut self,
        calls: &mut impl Calls,
        entry: &ConversationEntry,
    ) -> Vec<String> {
        let at = time(&entry.timestamp);
        notified(entry, at)
            .into_iter()
            .flat_map(|end| self.end(calls, end))
            .collect()
    }

    /// End the run `end` names, or hold the end for a launch not read
    /// yet. An end for a run already ended (the news repeated) ends
    /// nothing, except that it says how a run ended that was known only
    /// to have ended ([`BackgroundStatus::Ended`]). Returns the calls whose
    /// runs became final.
    fn end(&mut self, calls: &mut impl Calls, end: End) -> Vec<String> {
        let (seen, refinable) = match &end.run {
            Run::Call { call, .. } => (calls.seen(call), self.is_refinable(call)),
            _ => (false, false),
        };
        let call_id = match &end.run {
            Run::Call {
                call: call_id,
                task,
            } => match calls.call_mut(call_id) {
                Some((call, _)) => match &call.background {
                    // Launched, and running; or ended, how not known yet.
                    Some(work) if work.finished.is_none() || refinable => Some(call_id.clone()),
                    // Its result not read yet: the end came first.
                    None if call.result.is_none() => None,
                    // Ended already, or launched nothing.
                    _ => return Vec::new(),
                },
                // Let go of once nothing on it could change.
                None if seen => return Vec::new(),
                // A call the transcript never showed: the task says whose.
                None => match task {
                    Some(task) => {
                        let task = task.clone();
                        return self.end(
                            calls,
                            End {
                                run: Run::Oldest(task),
                                finish: end.finish,
                            },
                        );
                    }
                    None => return Vec::new(),
                },
            },
            Run::Oldest(task) => self.running.get(task).and_then(|r| r.first()).cloned(),
            Run::Newest(task) => self.running.get(task).and_then(|r| r.last()).cloned(),
        };
        let Some(call_id) = call_id else {
            // Ended already, or launched before this transcript, when no
            // call awaits its result: no launch is to come.
            let awaiting = calls.awaiting();
            if !awaiting.is_empty() {
                let since = self.held;
                self.held += 1;
                for call in awaiting {
                    self.awaited.entry(call).or_insert(since);
                }
                self.early.push(Early { end, since });
            }
            return Vec::new();
        };
        let Some((call, _)) = calls.call_mut(&call_id) else {
            return Vec::new();
        };
        let Some(work) = call.background.as_mut() else {
            return Vec::new();
        };
        let refined = work.finished.is_some();
        work.finished = Some(end.finish);
        let task = work.id.clone();
        calls.touched(&call_id);
        if refined {
            // How a resumed-over run ended: it is final now.
            if let Some(waiting) = self.refinable.get_mut(&task) {
                waiting.retain(|c| *c != call_id);
                if waiting.is_empty() {
                    self.refinable.remove(&task);
                }
            }
            return vec![call_id];
        }
        if let Some(running) = self.running.get_mut(&task) {
            running.retain(|c| *c != call_id);
            if running.is_empty() {
                self.running.remove(&task);
            }
        }
        // A later run of this work has finished: the end of any earlier
        // run a resume ended would have been written by now.
        self.refinable.remove(&task).unwrap_or_default()
    }

    /// Whether the call `id`'s run ended by a resume can still learn how.
    pub(crate) fn is_refinable(&self, id: &str) -> bool {
        self.refinable
            .values()
            .any(|calls| calls.iter().any(|c| c == id))
    }
}

/// The work a call's result says it launched: its id, kind and label.
/// Read from the entry's `toolUseResult` when there is one, else from the
/// result's text.
fn launch(
    call: &ToolInvocation,
    structured: Option<&Value>,
) -> Option<(String, BackgroundKind, Option<String>)> {
    let result = call.result.as_ref().filter(|r| !r.is_error)?;
    let text = result.content.trim_start();
    let s = |k: &str| {
        structured
            .and_then(|v| v.get(k))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let input = |k: &str| label(call.input.get(k).and_then(Value::as_str));
    let delegation =
        |id: String, label: Option<String>| Some((id, BackgroundKind::Delegation, label));
    let task = |id: String, label: Option<String>| Some((id, BackgroundKind::Task, label));

    let is_async = structured
        .and_then(|v| v.get("isAsync"))
        .and_then(Value::as_bool)
        == Some(true);
    if is_async && let Some(id) = s("agentId") {
        return delegation(
            id,
            label(s("description").as_deref()).or_else(|| input("description")),
        );
    }
    if text.starts_with("Async agent launched")
        && let Some(id) = after(text, "agentId:")
    {
        return delegation(id, input("description"));
    }
    if let Some(id) = resumed(call, structured) {
        return delegation(id, input("summary"));
    }
    let what = || input("description").or_else(|| input("command"));
    if let Some(id) = s("backgroundTaskId")
        .or_else(|| after(text, "Command running in background with ID:"))
        .or_else(|| after(text, "moved to the background (ID:"))
    {
        return task(id, what());
    }
    if call.name == "Monitor"
        && let Some(id) = s("taskId").or_else(|| after(text, "Monitor started (task"))
    {
        return task(id, what());
    }
    if let Some(id) = after(text, "moved to the background as task") {
        let tool = text
            .strip_prefix("MCP tool \"")
            .and_then(|rest| rest.split('"').next())
            .map(str::to_string);
        return task(
            id,
            label(tool.as_deref()).or_else(|| Some(call.name.clone())),
        );
    }
    None
}

/// The subagent a call's result says it resumed: a `SendMessage` to one
/// that had stopped.
fn resumed(call: &ToolInvocation, structured: Option<&Value>) -> Option<String> {
    let result = call.result.as_ref().filter(|r| !r.is_error)?;
    structured
        .and_then(|v| v.get("resumedAgentId"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| resumed_in_text(result.content.trim_start()))
}

/// The task a stopping call's result says it stopped.
fn stopped(call: &ToolInvocation, structured: Option<&Value>) -> Option<String> {
    call.result.as_ref().filter(|r| !r.is_error)?;
    let named = |v: Option<&Value>, k: &str| {
        v.and_then(|v| v.get(k))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    match call.name.as_str() {
        "TaskStop" => named(structured, "task_id")
            .or_else(|| named(Some(&call.input), "task_id"))
            .or_else(|| named(Some(&call.input), "shell_id")),
        "KillShell" | "KillBash" => named(Some(&call.input), "shell_id"),
        _ => None,
    }
}

/// The agent id a `SendMessage` result's JSON text says it resumed.
fn resumed_in_text(text: &str) -> Option<String> {
    if !text.starts_with('{') || !text.contains("resumedAgentId") {
        return None;
    }
    let v: Value = serde_json::from_str(text).ok()?;
    v.get("resumedAgentId")?
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// The id after the first `marker` in `text`: a run of letters, digits,
/// `-` and `_`.
fn after(text: &str, marker: &str) -> Option<String> {
    let rest = text[text.find(marker)? + marker.len()..].trim_start();
    let end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .unwrap_or(rest.len());
    Some(rest[..end].to_string()).filter(|id| !id.is_empty())
}

/// The first line of `text`, cut to [`LABEL_CHARS`], when it has one.
fn label(text: Option<&str>) -> Option<String> {
    let line = text?.lines().map(str::trim).find(|l| !l.is_empty())?;
    Some(line.chars().take(LABEL_CHARS).collect())
}

/// The ends a task-notification entry records: a user entry, or a
/// `queued_command` attachment, from Claude Code's task notifier.
fn notified(entry: &ConversationEntry, at: Option<DateTime<Utc>>) -> Vec<End> {
    let (text, origin) = if let Some(attachment) = entry.extra.get("attachment") {
        if attachment.get("type").and_then(Value::as_str) != Some("queued_command") {
            return Vec::new();
        }
        let text = match attachment.get("prompt") {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Array(blocks)) => blocks
                .iter()
                .filter_map(|b| b.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n"),
            _ => return Vec::new(),
        };
        (text, attachment.get("origin"))
    } else if entry.entry_type == "user"
        && let Some(message) = &entry.message
    {
        (message.text(), entry.extra.get("origin"))
    } else {
        return Vec::new();
    };
    // A person's prompt may quote a notification. The notifier's own
    // entries say they are one (`origin.kind`); an entry with any other
    // origin (a person, a peer, a coordinator) is not, whatever it holds.
    // An entry with no origin is taken for one only when it is nothing
    // but notification blocks: words of a person's own around a block say
    // it was quoted.
    let from_notifier = match origin {
        Some(origin) => origin.get("kind").and_then(Value::as_str) == Some("task-notification"),
        None => only_blocks(&text),
    };
    if !from_notifier {
        return Vec::new();
    }
    ends(&text, at)
}

const BLOCK: &str = "<task-notification>";

/// Whether `text`, trimmed, is one or more `<task-notification>` blocks
/// and nothing else but the whitespace between them.
fn only_blocks(text: &str) -> bool {
    const CLOSE: &str = "</task-notification>";
    let mut rest = text.trim();
    if rest.is_empty() {
        return false;
    }
    while !rest.is_empty() {
        let Some(inner) = rest.strip_prefix(BLOCK) else {
            return false;
        };
        let Some(end) = inner.find(CLOSE) else {
            return false;
        };
        rest = inner[end + CLOSE.len()..].trim_start();
    }
    true
}

/// An [`End`] for each `<task-notification>` block in `text` that records
/// one.
fn ends(text: &str, at: Option<DateTime<Utc>>) -> Vec<End> {
    text.split(BLOCK)
        .skip(1)
        .filter_map(|block| {
            let block = block.split("</task-notification>").next()?;
            let status = match tag(block, "status").as_deref() {
                Some("completed") => BackgroundStatus::Completed,
                Some("failed") => BackgroundStatus::Failed,
                Some("killed" | "stopped") => BackgroundStatus::Stopped,
                Some(other) => BackgroundStatus::Other(other.to_string()),
                None if tag(block, "event").is_some_and(|e| e.starts_with("[Monitor expired")) => {
                    BackgroundStatus::Expired
                }
                // An event, or a word that the work runs again: not an end.
                None => return None,
            };
            let run = match (tag(block, "tool-use-id"), tag(block, "task-id")) {
                (Some(call), task) => Run::Call { call, task },
                (None, Some(task)) => Run::Oldest(task),
                (None, None) => return None,
            };
            Some(End {
                run,
                finish: BackgroundFinish {
                    at,
                    status,
                    summary: tag(block, "summary"),
                },
            })
        })
        .collect()
}

/// The trimmed text of the first `<name>…</name>` in `block`, when it has
/// any.
fn tag(block: &str, name: &str) -> Option<String> {
    let open = format!("<{name}>");
    let from = block.find(&open)? + open.len();
    let len = block[from..].find(&format!("</{name}>"))?;
    Some(block[from..from + len].trim().to_string()).filter(|s| !s.is_empty())
}

/// An RFC 3339 time, or `None` for one that does not read.
pub(crate) fn time(timestamp: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(timestamp)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

#[cfg(test)]
mod tests {
    use super::*;
    use toolpath_convo::{ToolCategory, ToolResult};

    fn call(name: &str, input: Value, result: &str) -> ToolInvocation {
        ToolInvocation {
            id: "c1".into(),
            name: name.into(),
            input,
            result: Some(ToolResult {
                content: result.into(),
                is_error: false,
            }),
            category: None,
            background: None,
        }
    }

    fn entry(json: Value) -> ConversationEntry {
        serde_json::from_value(json).unwrap()
    }

    #[test]
    fn a_launch_reads_from_the_text_when_there_is_no_structured_result() {
        let receipt = call(
            "Agent",
            serde_json::json!({"description": "Review it"}),
            "Async agent launched successfully.\nagentId: a9f3 (internal ID)",
        );
        assert_eq!(
            launch(&receipt, None),
            Some((
                "a9f3".into(),
                BackgroundKind::Delegation,
                Some("Review it".into())
            ))
        );
        let bash = |text: &str| {
            launch(
                &call("Bash", serde_json::json!({"command": "make\nmore"}), text),
                None,
            )
        };
        assert_eq!(
            bash("Command running in background with ID: b1x. Output is being written to: /t"),
            Some(("b1x".into(), BackgroundKind::Task, Some("make".into())))
        );
        assert_eq!(
            bash(
                "Command did not complete within its 600s timeout and was moved to the background (ID: b2y). Output"
            ),
            Some(("b2y".into(), BackgroundKind::Task, Some("make".into())))
        );
        assert_eq!(bash("hello"), None);
        let monitor = call(
            "Monitor",
            serde_json::json!({}),
            "Monitor started (task b3z, expires in 30m)",
        );
        assert_eq!(launch(&monitor, None).map(|l| l.0), Some("b3z".into()));
        let resumed = call(
            "SendMessage",
            serde_json::json!({"to": "a9f3"}),
            r#"{"success":true,"message":"Resuming agent a9f3","resumedAgentId":"a9f3"}"#,
        );
        assert_eq!(
            launch(&resumed, None).map(|l| (l.0, l.1)),
            Some(("a9f3".into(), BackgroundKind::Delegation))
        );
        // A message queued for a subagent still running starts nothing.
        let queued = call(
            "SendMessage",
            serde_json::json!({"to": "a9f3"}),
            r#"{"success":true,"message":"Message queued for delivery to a9f3"}"#,
        );
        assert_eq!(launch(&queued, None), None);
    }

    #[test]
    fn a_launch_prefers_the_structured_result_and_never_reads_an_error() {
        let receipt = call(
            "Agent",
            serde_json::json!({"description": "input says"}),
            "Async agent launched successfully.\nagentId: from-text",
        );
        let structured = serde_json::json!({"isAsync": true, "agentId": "from-tur", "description": "result says"});
        assert_eq!(
            launch(&receipt, Some(&structured)),
            Some((
                "from-tur".into(),
                BackgroundKind::Delegation,
                Some("result says".into())
            ))
        );
        // A synchronous delegation's result names its agent, not a launch.
        let answer = call("Task", serde_json::json!({}), "The answer is 42.");
        let sync = serde_json::json!({"agentId": "a7", "result": "The answer is 42."});
        assert_eq!(launch(&answer, Some(&sync)), None);

        let mut refused = receipt.clone();
        refused.result.as_mut().unwrap().is_error = true;
        assert_eq!(launch(&refused, Some(&structured)), None);
        refused.result = None;
        assert_eq!(launch(&refused, Some(&structured)), None);
    }

    #[test]
    fn a_stop_names_the_task_it_stopped() {
        let stop = call(
            "TaskStop",
            serde_json::json!({"task_id": "b1"}),
            "Successfully stopped",
        );
        assert_eq!(stopped(&stop, None), Some("b1".into()));
        let kill = call(
            "KillShell",
            serde_json::json!({"shell_id": "b2"}),
            "Successfully killed",
        );
        assert_eq!(stopped(&kill, None), Some("b2".into()));
        let mut failed = stop.clone();
        failed.result.as_mut().unwrap().is_error = true;
        assert_eq!(stopped(&failed, None), None);
        assert_eq!(
            stopped(
                &call("Bash", serde_json::json!({"task_id": "b1"}), "ok"),
                None
            ),
            None
        );
    }

    #[test]
    fn only_a_status_or_an_expiry_is_an_end() {
        let text = "<task-notification>\n<task-id>t1</task-id>\n<status>killed</status>\n</task-notification>\
            <task-notification><task-id>t2</task-id><tool-use-id>c2</tool-use-id><status>exploded</status><summary> it blew up </summary></task-notification>\
            <task-notification><task-id>t3</task-id><event>build passed</event></task-notification>\
            <task-notification><task-id>t4</task-id><event>[Monitor expired after 30m with no events delivered.]</event></task-notification>\
            <task-notification><task-id>t5</task-id><summary>Agent was resumed by the user</summary></task-notification>\
            <task-notification><status>completed</status></task-notification>";
        let got: Vec<(Run, BackgroundStatus, Option<String>)> = ends(text, None)
            .into_iter()
            .map(|e| (e.run, e.finish.status, e.finish.summary))
            .collect();
        assert_eq!(
            got,
            [
                (Run::Oldest("t1".into()), BackgroundStatus::Stopped, None),
                (
                    Run::Call {
                        call: "c2".into(),
                        task: Some("t2".into())
                    },
                    BackgroundStatus::Other("exploded".into()),
                    Some("it blew up".into())
                ),
                (Run::Oldest("t4".into()), BackgroundStatus::Expired, None),
            ]
        );
    }

    #[test]
    fn only_the_notifier_s_entries_are_read_for_ends() {
        let block = "<task-notification><task-id>t1</task-id><status>completed</status></task-notification>";
        let user = |text: &str, origin: Option<Value>| {
            let mut json = serde_json::json!({
                "type": "user", "uuid": "u", "timestamp": "2026-01-01T00:00:00Z",
                "message": {"role": "user", "content": text},
            });
            if let Some(origin) = origin {
                json["origin"] = origin;
            }
            notified(&entry(json), None).len()
        };
        let notifier = serde_json::json!({"kind": "task-notification"});
        assert_eq!(user(block, Some(notifier.clone())), 1);
        assert_eq!(user(block, None), 1, "no origin, only a block");
        assert_eq!(user(&format!("what is {block}?"), None), 0);
        assert_eq!(user(block, Some(serde_json::json!({"kind": "human"}))), 0);

        let attachment = |kind: &str, prompt: Value| {
            notified(
                &entry(serde_json::json!({
                    "type": "attachment", "uuid": "q", "timestamp": "2026-01-01T00:00:00Z",
                    "attachment": {"type": kind, "prompt": prompt, "origin": notifier},
                })),
                None,
            )
            .len()
        };
        assert_eq!(attachment("queued_command", block.into()), 1);
        assert_eq!(
            attachment(
                "queued_command",
                serde_json::json!([{"type": "text", "text": block}])
            ),
            1
        );
        assert_eq!(attachment("prompt_snapshot", block.into()), 0);
    }

    #[test]
    fn an_entry_is_a_notification_by_its_origin_or_else_by_being_only_blocks() {
        let block = "<task-notification><task-id>t1</task-id><status>completed</status></task-notification>";
        let user = |text: &str, origin: Option<&str>| {
            let mut json = serde_json::json!({
                "type": "user", "uuid": "u", "timestamp": "2026-01-01T00:00:00Z",
                "message": {"role": "user", "content": text},
            });
            if let Some(kind) = origin {
                json["origin"] = serde_json::json!({ "kind": kind });
            }
            notified(&entry(json), None).len()
        };
        let two = format!("  {block}\n\n{}\n", block.replace("t1", "t2"));
        assert_eq!(user(block, None), 1, "no origin, no version, only a block");
        assert_eq!(user(&two, None), 2, "blocks with whitespace between");
        assert_eq!(user(&format!("{block} why?"), None), 0, "words after");
        assert_eq!(user(&format!("see {block}"), None), 0, "words before");
        assert_eq!(
            user(&format!("{block} and {block}"), None),
            0,
            "words between"
        );
        assert_eq!(user(block, Some("human")), 0);
        assert_eq!(user(block, Some("coordinator")), 0);
        assert_eq!(user(block, Some("task-notification")), 1);
        assert_eq!(
            user("<task-notification><task-id>t1</task-id>", None),
            0,
            "unclosed"
        );
    }

    /// The calls of a single turn, for driving the fold by hand.
    struct OneTurn {
        calls: Vec<ToolInvocation>,
        at: Option<DateTime<Utc>>,
        touched: Vec<String>,
    }

    impl Calls for OneTurn {
        fn call_mut(&mut self, id: &str) -> Option<(&mut ToolInvocation, Option<DateTime<Utc>>)> {
            let at = self.at;
            self.calls.iter_mut().find(|c| c.id == id).map(|c| (c, at))
        }

        fn seen(&self, id: &str) -> bool {
            self.calls.iter().any(|c| c.id == id)
        }

        fn touched(&mut self, id: &str) {
            self.touched.push(id.to_string());
        }

        fn awaiting(&self) -> Vec<String> {
            self.calls
                .iter()
                .filter(|c| c.result.is_none())
                .map(|c| c.id.clone())
                .collect()
        }
    }

    fn notification(at: &str, task: &str) -> ConversationEntry {
        entry(serde_json::json!({
            "type": "user", "uuid": format!("n-{at}"), "timestamp": at,
            "origin": {"kind": "task-notification"},
            "message": {"role": "user", "content": format!(
                "<task-notification><task-id>{task}</task-id><status>completed</status></task-notification>")},
        }))
    }

    fn receipt(at: &str) -> ConversationEntry {
        entry(serde_json::json!({
            "type": "user", "uuid": format!("r-{at}"), "timestamp": at,
            "toolUseResult": {"isAsync": true, "agentId": "a1"},
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "c1", "content": "Async agent launched successfully."}]},
        }))
    }

    /// An `Agent` call `c1` made at `called_at`, its result not read yet.
    fn agent_call(called_at: &str) -> OneTurn {
        let mut c = call(
            "Agent",
            serde_json::json!({}),
            "Async agent launched successfully.",
        );
        c.category = Some(ToolCategory::Delegation);
        c.result = None;
        OneTurn {
            calls: vec![c],
            at: time(called_at),
            touched: vec![],
        }
    }

    /// Merge `c1`'s receipt, written at `at`, and read it.
    fn receive(tracker: &mut Tracker, turn: &mut OneTurn, at: &str) {
        turn.calls[0].result.get_or_insert(ToolResult {
            content: "Async agent launched successfully.".into(),
            is_error: false,
        });
        tracker.result(turn, "c1", &receipt(at), true);
    }

    #[test]
    fn an_end_read_before_its_receipt_ends_the_launch_but_a_stale_one_does_not() {
        // Written between the call and its receipt: the end of this run.
        let mut turn = agent_call("2026-01-01T00:00:10Z");
        let mut tracker = Tracker::default();
        tracker.entry(&mut turn, &notification("2026-01-01T00:00:11Z", "a1"));
        assert!(turn.touched.is_empty());
        receive(&mut tracker, &mut turn, "2026-01-01T00:00:12Z");
        let work = turn.calls[0].background.as_ref().unwrap();
        assert_eq!(
            work.finished.as_ref().unwrap().at,
            time("2026-01-01T00:00:11Z")
        );
        assert_eq!(turn.touched, ["c1"]);

        // Written before the call: a repeat for an earlier run, not this one.
        let mut turn = agent_call("2026-01-01T00:00:10Z");
        let mut tracker = Tracker::default();
        tracker.entry(&mut turn, &notification("2026-01-01T00:00:05Z", "a1"));
        receive(&mut tracker, &mut turn, "2026-01-01T00:00:12Z");
        assert!(turn.calls[0].background.as_ref().unwrap().is_running());

        // A result is read once: a second does not launch again.
        tracker.entry(&mut turn, &notification("2026-01-01T00:00:20Z", "a1"));
        assert!(!turn.calls[0].background.as_ref().unwrap().is_running());
        receive(&mut tracker, &mut turn, "2026-01-01T00:00:21Z");
        assert!(!turn.calls[0].background.as_ref().unwrap().is_running());
    }

    /// An end is held only while a call awaiting its result, the one
    /// place a launch can still come from, was awaiting when the end was
    /// read and still is.
    #[test]
    fn an_early_end_is_held_only_while_a_call_awaiting_its_result_could_launch_it() {
        // No call awaits a result: a repeat, or the end of a run launched
        // before this transcript. Not held.
        let mut turn = agent_call("2026-01-01T00:00:10Z");
        turn.calls[0].result = Some(ToolResult {
            content: "done".into(),
            is_error: false,
        });
        let mut tracker = Tracker::default();
        tracker.entry(&mut turn, &notification("2026-01-01T00:00:11Z", "zz"));
        assert!(tracker.early.is_empty());

        // c1 awaits its result: held until it comes, then let go of when
        // it launched other work.
        let mut turn = agent_call("2026-01-01T00:00:10Z");
        let mut tracker = Tracker::default();
        tracker.entry(&mut turn, &notification("2026-01-01T00:00:11Z", "zz"));
        assert_eq!(tracker.early.len(), 1);
        receive(&mut tracker, &mut turn, "2026-01-01T00:00:12Z");
        assert!(tracker.early.is_empty());
        assert!(turn.calls[0].background.as_ref().unwrap().is_running());

        // Held through another call's result, and still met by its own.
        let mut turn = agent_call("2026-01-01T00:00:10Z");
        let mut other = call("Read", serde_json::json!({}), "");
        other.id = "c2".into();
        other.result = None;
        turn.calls.push(other);
        let mut tracker = Tracker::default();
        tracker.entry(&mut turn, &notification("2026-01-01T00:00:11Z", "a1"));
        turn.calls[1].result = Some(ToolResult {
            content: "text".into(),
            is_error: false,
        });
        tracker.result(&mut turn, "c2", &receipt("2026-01-01T00:00:11Z"), false);
        assert_eq!(tracker.early.len(), 1);
        receive(&mut tracker, &mut turn, "2026-01-01T00:00:12Z");
        assert!(tracker.early.is_empty());
        assert!(turn.calls[0].background.as_ref().unwrap().has_ended());

        // A call read after an end is not its launch: the end is let go of
        // when the calls read before it are answered, while a later end,
        // read when the later call awaited, is held. Each call is noted
        // once, however many ends are held.
        let mut turn = agent_call("2026-01-01T00:00:10Z");
        let mut tracker = Tracker::default();
        tracker.entry(&mut turn, &notification("2026-01-01T00:00:11Z", "zz"));
        let mut later = call("Read", serde_json::json!({}), "");
        later.id = "c2".into();
        later.result = None;
        turn.calls.push(later);
        tracker.entry(&mut turn, &notification("2026-01-01T00:00:12Z", "zy"));
        tracker.entry(&mut turn, &notification("2026-01-01T00:00:13Z", "zx"));
        assert_eq!(tracker.early.len(), 3);
        assert_eq!(tracker.awaited.len(), 2);
        receive(&mut tracker, &mut turn, "2026-01-01T00:00:14Z");
        let held: Vec<usize> = tracker.early.iter().map(|e| e.since).collect();
        assert_eq!(held, [1, 2], "the first end, read before c2, is let go of");
        turn.calls[1].result = Some(ToolResult {
            content: "text".into(),
            is_error: false,
        });
        tracker.result(&mut turn, "c2", &receipt("2026-01-01T00:00:15Z"), false);
        assert!(tracker.early.is_empty());
        assert!(tracker.awaited.is_empty());
    }

    #[test]
    fn a_task_s_end_picks_its_run_by_the_call_it_names_else_the_oldest_a_stop_the_newest() {
        let run = |id: &str| {
            let mut c = call(
                "Agent",
                serde_json::json!({}),
                "Async agent launched successfully.",
            );
            c.id = id.into();
            c
        };
        let mut turn = OneTurn {
            calls: vec![run("c1"), run("c2"), run("c3")],
            at: time("2026-01-01T00:00:00Z"),
            touched: vec![],
        };
        let receipt_for = |call: &str| {
            entry(serde_json::json!({
                "type": "user", "uuid": format!("r-{call}"), "timestamp": "2026-01-01T00:00:01Z",
                "toolUseResult": {"isAsync": true, "agentId": "a1"},
                "message": {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": call, "content": "Async agent launched successfully."}]},
            }))
        };
        let mut tracker = Tracker::default();
        for c in ["c1", "c2", "c3"] {
            tracker.result(&mut turn, c, &receipt_for(c), true);
        }
        let running = |turn: &OneTurn| -> Vec<String> {
            turn.calls
                .iter()
                .filter(|c| c.background.as_ref().unwrap().is_running())
                .map(|c| c.id.clone())
                .collect()
        };
        let note = |inner: &str| {
            entry(serde_json::json!({
                "type": "user", "uuid": "n", "timestamp": "2026-01-01T00:00:02Z",
                "origin": {"kind": "task-notification"},
                "message": {"role": "user", "content": format!(
                    "<task-notification>{inner}<status>completed</status></task-notification>")},
            }))
        };
        tracker.entry(
            &mut turn,
            &note("<task-id>a1</task-id><tool-use-id>c2</tool-use-id>"),
        );
        assert_eq!(running(&turn), ["c1", "c3"]);
        tracker.entry(&mut turn, &note("<task-id>a1</task-id>"));
        assert_eq!(running(&turn), ["c3"]);
        // The news of c2's end again ends nothing more.
        tracker.entry(
            &mut turn,
            &note("<task-id>a1</task-id><tool-use-id>c2</tool-use-id>"),
        );
        assert_eq!(running(&turn), ["c3"]);

        let mut stop = call("TaskStop", serde_json::json!({"task_id": "a1"}), "stopped");
        stop.id = "s1".into();
        turn.calls.push(run("c4"));
        turn.calls.push(stop);
        tracker.result(&mut turn, "c4", &receipt_for("c4"), true);
        tracker.result(&mut turn, "s1", &receipt_for("s1"), false);
        let stopped: Vec<&str> = turn
            .calls
            .iter()
            .filter(|c| {
                c.background
                    .as_ref()
                    .and_then(|w| w.finished.as_ref())
                    .is_some_and(|f| f.status == BackgroundStatus::Stopped)
            })
            .map(|c| c.id.as_str())
            .collect();
        assert_eq!(stopped, ["c4"]);
    }

    #[test]
    fn a_run_a_resume_ended_learns_how_only_until_a_later_run_has_finished() {
        let entry_at = |at: &str, json: Value| {
            let mut json = json;
            json["timestamp"] = at.into();
            entry(json)
        };
        let launch_of = |call: &str, structured: Value| {
            serde_json::json!({
                "type": "user", "uuid": format!("r-{call}"),
                "toolUseResult": structured,
                "message": {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": call, "content": "ok"}]},
            })
        };
        let note = |inner: &str| {
            serde_json::json!({
                "type": "user", "uuid": "n", "origin": {"kind": "task-notification"},
                "message": {"role": "user", "content": format!(
                    "<task-notification>{inner}<status>completed</status></task-notification>")},
            })
        };
        let mut agent = call(
            "Agent",
            serde_json::json!({}),
            "Async agent launched successfully.",
        );
        agent.id = "c1".into();
        let mut resume = call("SendMessage", serde_json::json!({}), "{}");
        resume.id = "c2".into();
        let mut turn = OneTurn {
            calls: vec![agent, resume],
            at: time("2026-01-01T00:00:00Z"),
            touched: vec![],
        };
        let status = |turn: &OneTurn, k: usize| {
            turn.calls[k]
                .background
                .as_ref()
                .unwrap()
                .finished
                .as_ref()
                .map(|f| f.status.clone())
        };
        let mut tracker = Tracker::default();
        tracker.result(
            &mut turn,
            "c1",
            &entry_at(
                "2026-01-01T00:00:01Z",
                launch_of("c1", serde_json::json!({"isAsync": true, "agentId": "a1"})),
            ),
            true,
        );
        let made_final = tracker.result(
            &mut turn,
            "c2",
            &entry_at(
                "2026-01-01T00:01:01Z",
                launch_of("c2", serde_json::json!({"resumedAgentId": "a1"})),
            ),
            true,
        );
        assert_eq!(status(&turn, 0), Some(BackgroundStatus::Ended));
        assert!(tracker.is_refinable("c1"));
        assert!(made_final.is_empty());

        // The resumed run finishes: the first run's end would have come.
        let made_final = tracker.entry(
            &mut turn,
            &entry_at("2026-01-01T00:02:00Z", note("<task-id>a1</task-id>")),
        );
        assert_eq!(status(&turn, 1), Some(BackgroundStatus::Completed));
        assert!(!tracker.is_refinable("c1"));
        assert_eq!(made_final, ["c1"]);

        // A notification naming the first run's call after that says nothing.
        tracker.entry(
            &mut turn,
            &entry_at(
                "2026-01-01T00:03:00Z",
                note("<task-id>a1</task-id><tool-use-id>c1</tool-use-id>"),
            ),
        );
        assert_eq!(status(&turn, 0), Some(BackgroundStatus::Ended));
    }

    #[test]
    fn the_structured_result_is_read_only_when_it_is_the_entry_s_one_result() {
        let mut turn = agent_call("2026-01-01T00:00:10Z");
        turn.calls[0].result = Some(ToolResult {
            content: "Some answer".into(),
            is_error: false,
        });
        let mut tracker = Tracker::default();
        tracker.result(&mut turn, "c1", &receipt("2026-01-01T00:00:12Z"), false);
        assert!(turn.calls[0].background.is_none());
        receive(&mut tracker, &mut turn, "2026-01-01T00:00:12Z");
        assert!(turn.calls[0].background.is_some());
    }
}
