//! Background work in a Codex rollout: what a call left running, and what
//! says it ended.
//!
//! Codex answers three kinds of call before their work is done, and says
//! so in the call's output or in a record written beside it:
//!
//! - An `exec` cell (code mode) that outran its `yield_time_ms`: the
//!   output starts `Script running with cell ID <n>`. The script runs on;
//!   a later `wait` call with `cell_id: <n>` collects it, and its output
//!   starts `Script completed`, `Script failed` or `Script terminated`
//!   once the cell has ended (`Script running …` again while it has not).
//! - An `exec_command` (unified exec) whose process outran its yield: the
//!   output's header has `Process running with session ID <n>`. A later
//!   `write_stdin` with `session_id: <n>` whose output has `Process exited
//!   with code <c>` and no `Process running …` line is its end.
//! - A subagent: `spawn_agent` returns as soon as the agent has started.
//!   Multi-agent v2 writes an `item_completed` event whose item is a
//!   `SubAgentActivity` of kind `started` (its `id` is the spawning call's
//!   id, with the agent's `agent_path`) before the call's output, and the
//!   output names the agent (`task_name`, the canonical path; v1:
//!   `agent_id`, the agent's thread id). The agent's end is recorded as a
//!   `SubAgentActivity` of kind `completed` (or `interrupted`, from
//!   `interrupt_agent`), and as an `inter_agent_communication` line whose
//!   `author` is the agent and whose `content` starts `Message Type:
//!   FINAL_ANSWER`, carrying its final answer or `Agent errored: …`,
//!   `Agent shut down.`, `Agent was not found.`. v1 reports ends only in
//!   the outputs of `wait_agent` (`{"status": {<id>: <status>}}`) and
//!   `close_agent`. `followup_task` (v2) and `resume_agent` (v1) give an
//!   idle agent a new run under the same id; a follow-up to an agent still
//!   running joins its run and starts nothing.
//!
//! An end ends every run of its work still running: Codex starts a new
//! run of an agent only once its last one has ended, and a cell or a
//! process runs once. An end read when nothing of its work is running
//! (written before the launch it belongs to, or for work launched before
//! the rollout) ends nothing.
//!
//! The subagent records follow the Codex source (`codex-rs/core/src/agent/
//! control/completion.rs`, `tools/handlers/multi_agents*/`, `rollout/src/
//! policy.rs`); no rollout on the machine this was written on spawned an
//! agent, so they are checked against fixtures only. The `exec` cell
//! records are checked against real rollouts.
//!
//! [`Tracker`] reads these in rollout order and says what to set on which
//! call ([`Effect`]); the provider's fold applies them, the same for a
//! whole read and for the watcher.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde_json::Value;
use toolpath_convo::{
    BackgroundFinish, BackgroundKind, BackgroundStatus, BackgroundWork, EndRecording,
};

/// The most of a label taken from a call's input.
const LABEL_CHARS: usize = 120;

/// What a call's work is, as Codex names it: the same number can be a cell
/// and a process.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Key {
    Cell(String),
    Process(String),
    Agent(String),
}

/// A change the fold makes to a call.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Effect {
    /// The call `call` started `work`. Its label is filled in from the
    /// call's input when the record that says so has none.
    Launch { call: String, work: BackgroundWork },
    /// The work the call `call` started has ended.
    Finish {
        call: String,
        finish: BackgroundFinish,
    },
}

/// The fold over a rollout's background work.
#[derive(Debug, Default)]
pub(crate) struct Tracker {
    /// Calls whose work is running, by the work, in launch order.
    running: HashMap<Key, Vec<String>>,
    /// The agents launched, by the id their launch gave: a canonical path
    /// (`/root/task_1`) or a thread id, with the thread id an activity
    /// record gave for it.
    agents: Vec<(String, Option<String>)>,
}

impl Tracker {
    /// Read the first output of the call `call` (`name`, `input`): a
    /// launch, or an end of work another call started. `at` is the
    /// output's time.
    pub(crate) fn result(
        &mut self,
        call: &str,
        name: &str,
        input: &Value,
        output: &str,
        is_error: bool,
        at: &str,
    ) -> Vec<Effect> {
        if is_error {
            return Vec::new();
        }
        let at_time = time(at);
        match name {
            "exec" => match header_id(output, "Script running with cell ID ") {
                Some(cell) if first_line(output).starts_with("Script running") => self.launch(
                    call,
                    Key::Cell(cell.clone()),
                    cell,
                    BackgroundKind::Task,
                    at_time,
                ),
                _ => Vec::new(),
            },
            "wait" => {
                let Some(cell) = arg(input, "cell_id") else {
                    return Vec::new();
                };
                let status = match first_line(output) {
                    "Script completed" => BackgroundStatus::Completed,
                    "Script failed" => BackgroundStatus::Failed,
                    "Script terminated" => BackgroundStatus::Stopped,
                    _ => return Vec::new(),
                };
                self.end(&Key::Cell(cell), status, at_time, None)
            }
            "exec_command" | "unified_exec" => {
                match header_id(output, "Process running with session ID ") {
                    Some(id) => self.launch(
                        call,
                        Key::Process(id.clone()),
                        id,
                        BackgroundKind::Task,
                        at_time,
                    ),
                    None => Vec::new(),
                }
            }
            "write_stdin" => {
                let Some(session) = arg(input, "session_id") else {
                    return Vec::new();
                };
                if header_id(output, "Process running with session ID ").is_some() {
                    return Vec::new();
                }
                let Some(code) = header_id(output, "Process exited with code ") else {
                    return Vec::new();
                };
                let status = if code == "0" {
                    BackgroundStatus::Completed
                } else {
                    BackgroundStatus::Failed
                };
                let summary = Some(format!("Process exited with code {code}"));
                self.end(&Key::Process(session), status, at_time, summary)
            }
            "spawn_agent" => {
                let Ok(Value::Object(out)) = serde_json::from_str::<Value>(output) else {
                    return Vec::new();
                };
                let Some(id) = ["task_name", "agent_id"]
                    .iter()
                    .find_map(|k| out.get(*k).and_then(Value::as_str))
                else {
                    return Vec::new();
                };
                let id = id.to_string();
                self.agent(&id, None);
                self.launch(
                    call,
                    Key::Agent(id.clone()),
                    id,
                    BackgroundKind::Delegation,
                    at_time,
                )
            }
            "followup_task" | "resume_agent" => {
                let Some(target) = arg(input, "target").or_else(|| arg(input, "id")) else {
                    return Vec::new();
                };
                let id = self.resolve(&target);
                let key = Key::Agent(id.clone());
                if self
                    .running
                    .get(&key)
                    .is_some_and(|calls| !calls.is_empty())
                {
                    // The agent is busy: the task joins its run.
                    return Vec::new();
                }
                self.launch(call, key, id, BackgroundKind::Delegation, at_time)
            }
            "wait_agent" => {
                let Ok(out) = serde_json::from_str::<Value>(output) else {
                    return Vec::new();
                };
                let Some(statuses) = out.get("status").and_then(Value::as_object) else {
                    return Vec::new();
                };
                let mut effects = Vec::new();
                for (target, status) in statuses {
                    let Some((status, summary)) = agent_status(status) else {
                        continue;
                    };
                    let id = self.resolve(target);
                    effects.extend(self.end(&Key::Agent(id), status, at_time, summary));
                }
                effects
            }
            "close_agent" => {
                let Some(target) = arg(input, "target") else {
                    return Vec::new();
                };
                let id = self.resolve(&target);
                self.end(&Key::Agent(id), BackgroundStatus::Stopped, at_time, None)
            }
            _ => Vec::new(),
        }
    }

    /// Read an `item_completed` event's `item`: a subagent's start, or its
    /// end.
    pub(crate) fn item_completed(&mut self, item: &Value, at: &str) -> Vec<Effect> {
        if item.get("type").and_then(Value::as_str) != Some("SubAgentActivity") {
            return Vec::new();
        }
        let Some(path) = item.get("agent_path").and_then(Value::as_str) else {
            return Vec::new();
        };
        let thread = item.get("agent_thread_id").and_then(Value::as_str);
        let at = time(at);
        match item.get("kind").and_then(Value::as_str) {
            Some("started") => {
                let Some(call) = item.get("id").and_then(Value::as_str) else {
                    return Vec::new();
                };
                self.agent(path, thread);
                let key = Key::Agent(path.to_string());
                self.launch(call, key, path.to_string(), BackgroundKind::Delegation, at)
            }
            Some("completed") => {
                let id = self.agent_by_record(path, thread);
                self.end(&Key::Agent(id), BackgroundStatus::Completed, at, None)
            }
            Some("interrupted") => {
                let id = self.agent_by_record(path, thread);
                self.end(&Key::Agent(id), BackgroundStatus::Stopped, at, None)
            }
            _ => Vec::new(),
        }
    }

    /// Read an `inter_agent_communication` line's payload: a subagent's
    /// final answer is its end.
    pub(crate) fn communication(&mut self, payload: &Value, at: &str) -> Vec<Effect> {
        let Some(author) = payload.get("author").and_then(Value::as_str) else {
            return Vec::new();
        };
        let Some(content) = payload.get("content").and_then(Value::as_str) else {
            return Vec::new();
        };
        if !content.starts_with("Message Type: FINAL_ANSWER") {
            return Vec::new();
        }
        let answer = content
            .split_once("\nPayload:\n")
            .map(|(_, rest)| rest)
            .unwrap_or("");
        let status = if answer.starts_with("Agent errored:") {
            BackgroundStatus::Failed
        } else if answer.starts_with("Agent interrupted by Guardian:")
            || answer == "Agent shut down."
        {
            BackgroundStatus::Stopped
        } else if answer == "Agent was not found." {
            BackgroundStatus::Other("not_found".into())
        } else {
            BackgroundStatus::Completed
        };
        let id = self.agent_by_record(author, None);
        self.end(&Key::Agent(id), status, time(at), label(Some(answer)))
    }

    fn launch(
        &mut self,
        call: &str,
        key: Key,
        id: String,
        kind: BackgroundKind,
        started_at: Option<DateTime<Utc>>,
    ) -> Vec<Effect> {
        // A cell's or a process's end is written only if the model asks
        // again (`wait`, `write_stdin`), and a v1 agent's only if it waits
        // for it or closes it. A v2 agent's (launched under a path) is
        // written when it ends.
        let end_recording = match &key {
            Key::Agent(id) if id.starts_with('/') => EndRecording::Recorded,
            _ => EndRecording::Unknown,
        };
        let calls = self.running.entry(key).or_default();
        if calls.iter().any(|c| c == call) {
            // Launched already, by an earlier record of the same call.
            return Vec::new();
        }
        calls.push(call.to_string());
        vec![Effect::Launch {
            call: call.to_string(),
            work: BackgroundWork {
                id,
                kind,
                label: None,
                started_at,
                finished: None,
                end_recording,
            },
        }]
    }

    fn end(
        &mut self,
        key: &Key,
        status: BackgroundStatus,
        at: Option<DateTime<Utc>>,
        summary: Option<String>,
    ) -> Vec<Effect> {
        let calls = self.running.remove(key).unwrap_or_default();
        calls
            .into_iter()
            .map(|call| Effect::Finish {
                call,
                finish: BackgroundFinish {
                    at,
                    status: status.clone(),
                    summary: summary.clone(),
                },
            })
            .collect()
    }

    /// Note an agent launched under `id`, and its thread id when known.
    fn agent(&mut self, id: &str, thread: Option<&str>) {
        match self.agents.iter_mut().find(|(known, _)| known == id) {
            Some((_, known_thread)) => {
                if known_thread.is_none() {
                    *known_thread = thread.map(str::to_string);
                }
            }
            None => self
                .agents
                .push((id.to_string(), thread.map(str::to_string))),
        }
    }

    /// The id an agent was launched under, from a record naming its path
    /// and thread id: the path, or the thread id a v1 launch gave.
    fn agent_by_record(&self, path: &str, thread: Option<&str>) -> String {
        if self.agents.iter().any(|(id, _)| id == path) {
            return path.to_string();
        }
        thread
            .filter(|t| {
                self.agents
                    .iter()
                    .any(|(id, known)| id == t || known.as_deref() == Some(t))
            })
            .map(|t| {
                self.agents
                    .iter()
                    .find(|(id, known)| id == t || known.as_deref() == Some(t))
                    .map(|(id, _)| id.clone())
                    .unwrap_or_else(|| t.to_string())
            })
            .unwrap_or_else(|| path.to_string())
    }

    /// The id an agent was launched under, from a name the model gave: a
    /// canonical path, a thread id, or a path relative to the caller
    /// (`task_1` for `/root/task_1`), the latest agent it names.
    fn resolve(&self, target: &str) -> String {
        if self
            .agents
            .iter()
            .any(|(id, thread)| id == target || thread.as_deref() == Some(target))
        {
            return self
                .agents
                .iter()
                .find(|(id, thread)| id == target || thread.as_deref() == Some(target))
                .map(|(id, _)| id.clone())
                .unwrap_or_else(|| target.to_string());
        }
        let suffix = format!("/{}", target.trim_start_matches('/'));
        self.agents
            .iter()
            .rev()
            .find(|(id, _)| id.ends_with(&suffix))
            .map(|(id, _)| id.clone())
            .unwrap_or_else(|| target.to_string())
    }
}

/// What a call's work is, in a few words, from its input: an `exec`
/// script's first line of code, a command, a subagent's task name or the
/// first line of its task.
pub(crate) fn label_for(name: &str, input: &Value) -> Option<String> {
    match name {
        "exec" => {
            let source = input.as_str()?;
            label(
                source
                    .lines()
                    .find(|l| !l.trim().is_empty() && !l.trim_start().starts_with("// @exec:")),
            )
        }
        "exec_command" | "unified_exec" => {
            match input.get("cmd").or_else(|| input.get("command")) {
                Some(Value::String(cmd)) => label(Some(cmd)),
                Some(Value::Array(parts)) => label(Some(
                    &parts
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(" "),
                )),
                _ => None,
            }
        }
        "spawn_agent" => arg(input, "task_name")
            .or_else(|| arg(input, "agent_type"))
            .and_then(|s| label(Some(&s)))
            .or_else(|| label(input.get("message").and_then(Value::as_str))),
        "followup_task" | "resume_agent" => label(input.get("message").and_then(Value::as_str))
            .or_else(|| arg(input, "target").or_else(|| arg(input, "id"))),
        _ => None,
    }
}

/// A v1 `AgentStatus` that is final, as an end: `{"completed": <answer>}`,
/// `{"errored": <error>}`, `"shutdown"`, `"not_found"`.
fn agent_status(status: &Value) -> Option<(BackgroundStatus, Option<String>)> {
    match status {
        Value::String(s) => match s.as_str() {
            "shutdown" => Some((BackgroundStatus::Stopped, None)),
            "not_found" => Some((BackgroundStatus::Other("not_found".into()), None)),
            _ => None,
        },
        Value::Object(m) => {
            if let Some(answer) = m.get("completed") {
                Some((BackgroundStatus::Completed, label(answer.as_str())))
            } else {
                m.get("errored")
                    .map(|e| (BackgroundStatus::Failed, label(e.as_str())))
            }
        }
        _ => None,
    }
}

/// An argument of a call's input as text, whether it was written as a
/// string or a number.
fn arg(input: &Value, key: &str) -> Option<String> {
    match input.get(key)? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// The id after `marker` at the start of one of `text`'s lines.
fn header_id(text: &str, marker: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let rest = line.trim().strip_prefix(marker)?;
        let id: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        Some(id).filter(|id| !id.is_empty())
    })
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or("").trim()
}

/// The first line of `text` with anything on it, cut to [`LABEL_CHARS`].
fn label(text: Option<&str>) -> Option<String> {
    let line = text?.lines().map(str::trim).find(|l| !l.is_empty())?;
    Some(line.chars().take(LABEL_CHARS).collect())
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
    use serde_json::json;

    const AT: &str = "2026-10-23T19:24:00Z";
    const LATER: &str = "2026-10-23T19:25:00Z";

    fn launched(effects: &[Effect]) -> Vec<(&str, &str, BackgroundKind)> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::Launch { call, work } => Some((call.as_str(), work.id.as_str(), work.kind)),
                _ => None,
            })
            .collect()
    }

    fn finished(effects: &[Effect]) -> Vec<(&str, BackgroundStatus)> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::Finish { call, finish } => Some((call.as_str(), finish.status.clone())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_yielded_cell_runs_until_a_wait_reports_its_end() {
        let mut t = Tracker::default();
        let yielded = "Script running with cell ID 23\nWall time 31.0 seconds\nOutput:\n";
        let e = t.result("c1", "exec", &json!("text(1)"), yielded, false, AT);
        assert_eq!(launched(&e), [("c1", "23", BackgroundKind::Task)]);
        // A wait that yields again ends nothing; another cell's end neither.
        let again = "Script running with cell ID 23\nWall time 10.0 seconds\n";
        assert!(
            t.result("w1", "wait", &json!({"cell_id": "23"}), again, false, LATER)
                .is_empty()
        );
        let done = "Script completed\nWall time 0.1 seconds\nOutput:\n";
        assert!(
            t.result("w2", "wait", &json!({"cell_id": "24"}), done, false, LATER)
                .is_empty()
        );
        let e = t.result("w3", "wait", &json!({"cell_id": "23"}), done, false, LATER);
        assert_eq!(finished(&e), [("c1", BackgroundStatus::Completed)]);
        // Read once: a second end of the same cell ends nothing.
        assert!(
            t.result("w4", "wait", &json!({"cell_id": "23"}), done, false, LATER)
                .is_empty()
        );
    }

    #[test]
    fn a_cell_that_finished_in_its_call_is_no_background_work() {
        let mut t = Tracker::default();
        let done = "Script completed\nWall time 0.1 seconds\nOutput:\n";
        assert!(
            t.result("c1", "exec", &json!("1"), done, false, AT)
                .is_empty()
        );
        let failed = "Script failed\nWall time 0.1 seconds\nOutput:\n";
        assert!(
            t.result("c2", "exec", &json!("1"), failed, false, AT)
                .is_empty()
        );
    }

    #[test]
    fn a_cell_s_end_says_how() {
        for (head, status) in [
            ("Script failed", BackgroundStatus::Failed),
            ("Script terminated", BackgroundStatus::Stopped),
        ] {
            let mut t = Tracker::default();
            t.result(
                "c1",
                "exec",
                &json!("1"),
                "Script running with cell ID 5\n",
                false,
                AT,
            );
            let e = t.result(
                "w",
                "wait",
                &json!({"cell_id": "5", "terminate": true}),
                head,
                false,
                LATER,
            );
            assert_eq!(finished(&e), [("c1", status)]);
        }
    }

    #[test]
    fn a_process_runs_until_write_stdin_reports_its_exit() {
        let mut t = Tracker::default();
        let running = "Chunk ID: ab12\nWall time: 10.0000 seconds\nProcess running with session ID 7\nOutput:\nwatching\n";
        let e = t.result(
            "c1",
            "exec_command",
            &json!({"cmd": "cargo watch"}),
            running,
            false,
            AT,
        );
        assert_eq!(launched(&e), [("c1", "7", BackgroundKind::Task)]);
        assert!(
            t.result(
                "s1",
                "write_stdin",
                &json!({"session_id": 7, "chars": ""}),
                running,
                false,
                LATER
            )
            .is_empty()
        );
        let exited =
            "Chunk ID: ab13\nWall time: 0.1000 seconds\nProcess exited with code 2\nOutput:\n";
        let e = t.result(
            "s2",
            "write_stdin",
            &json!({"session_id": 7}),
            exited,
            false,
            LATER,
        );
        assert_eq!(finished(&e), [("c1", BackgroundStatus::Failed)]);
        // A command that exits in its call left nothing running.
        let quick = "Wall time: 0.1000 seconds\nProcess exited with code 0\nOutput:\nok\n";
        assert!(
            t.result(
                "c2",
                "exec_command",
                &json!({"cmd": "ls"}),
                quick,
                false,
                AT
            )
            .is_empty()
        );
    }

    #[test]
    fn a_v2_agent_launches_on_its_started_activity_and_ends_on_its_completion() {
        let mut t = Tracker::default();
        let started = json!({"type": "SubAgentActivity", "id": "call_s", "kind": "started", "agent_thread_id": "th-1", "agent_path": "/root/review"});
        let e = t.item_completed(&started, AT);
        assert_eq!(
            launched(&e),
            [("call_s", "/root/review", BackgroundKind::Delegation)]
        );
        // The output names the same agent: read once.
        let out = r#"{"task_name":"/root/review","nickname":"Ada"}"#;
        assert!(
            t.result(
                "call_s",
                "spawn_agent",
                &json!({"task_name": "review", "message": "go"}),
                out,
                false,
                AT
            )
            .is_empty()
        );
        let done = json!({"type": "SubAgentActivity", "id": "subagent-completed-t9", "kind": "completed", "agent_thread_id": "th-1", "agent_path": "/root/review"});
        let e = t.item_completed(&done, LATER);
        assert_eq!(finished(&e), [("call_s", BackgroundStatus::Completed)]);
        // The final-answer message that follows ends nothing more.
        let msg = json!({"author": "/root/review", "recipient": "/root", "content": "Message Type: FINAL_ANSWER\nTask name: /root\nSender: /root/review\nPayload:\nAll good."});
        assert!(t.communication(&msg, LATER).is_empty());
    }

    #[test]
    fn a_final_answer_says_how_an_agent_ended() {
        for (answer, status) in [
            ("Looks fine.", BackgroundStatus::Completed),
            (
                "Agent errored: boom\n\nTry again.",
                BackgroundStatus::Failed,
            ),
            ("Agent shut down.", BackgroundStatus::Stopped),
            (
                "Agent was not found.",
                BackgroundStatus::Other("not_found".into()),
            ),
        ] {
            let mut t = Tracker::default();
            t.result(
                "c1",
                "spawn_agent",
                &json!({}),
                r#"{"task_name":"/root/a"}"#,
                false,
                AT,
            );
            let content = format!(
                "Message Type: FINAL_ANSWER\nTask name: /root\nSender: /root/a\nPayload:\n{answer}"
            );
            let e = t.communication(&json!({"author": "/root/a", "content": content}), LATER);
            assert_eq!(finished(&e), [("c1", status)], "{answer}");
        }
        // An ordinary message is not an end.
        let mut t = Tracker::default();
        t.result(
            "c1",
            "spawn_agent",
            &json!({}),
            r#"{"task_name":"/root/a"}"#,
            false,
            AT,
        );
        let note =
            json!({"author": "/root/a", "content": "Message Type: MESSAGE\nPayload:\nhalfway"});
        assert!(t.communication(&note, LATER).is_empty());
    }

    #[test]
    fn a_follow_up_starts_a_run_only_of_an_idle_agent() {
        let mut t = Tracker::default();
        t.result(
            "c1",
            "spawn_agent",
            &json!({}),
            r#"{"task_name":"/root/a"}"#,
            false,
            AT,
        );
        // Busy: the follow-up joins the run.
        assert!(
            t.result(
                "f1",
                "followup_task",
                &json!({"target": "a", "message": "also"}),
                "{}",
                false,
                AT
            )
            .is_empty()
        );
        let done =
            json!({"type": "SubAgentActivity", "kind": "completed", "agent_path": "/root/a"});
        assert_eq!(
            finished(&t.item_completed(&done, LATER)),
            [("c1", BackgroundStatus::Completed)]
        );
        // Idle: a new run under the same id, by its relative name.
        let e = t.result(
            "f2",
            "followup_task",
            &json!({"target": "a", "message": "next"}),
            "{}",
            false,
            LATER,
        );
        assert_eq!(
            launched(&e),
            [("f2", "/root/a", BackgroundKind::Delegation)]
        );
        let e = t.item_completed(
            &json!({"type": "SubAgentActivity", "kind": "interrupted", "agent_path": "/root/a"}),
            LATER,
        );
        assert_eq!(finished(&e), [("f2", BackgroundStatus::Stopped)]);
    }

    #[test]
    fn a_v1_agent_ends_in_a_wait_or_a_close() {
        let mut t = Tracker::default();
        t.result(
            "c1",
            "spawn_agent",
            &json!({"message": "look"}),
            r#"{"agent_id":"th-1","nickname":null}"#,
            false,
            AT,
        );
        t.result(
            "c2",
            "spawn_agent",
            &json!({"message": "look"}),
            r#"{"agent_id":"th-2"}"#,
            false,
            AT,
        );
        let waited =
            r#"{"status":{"th-1":{"completed":"Done.\nmore"},"th-2":"running"},"timed_out":false}"#;
        let e = t.result(
            "w",
            "wait_agent",
            &json!({"targets": ["th-1", "th-2"]}),
            waited,
            false,
            LATER,
        );
        assert_eq!(finished(&e), [("c1", BackgroundStatus::Completed)]);
        let e = t.result(
            "x",
            "close_agent",
            &json!({"target": "th-2"}),
            r#"{"previous_status":"running"}"#,
            false,
            LATER,
        );
        assert_eq!(finished(&e), [("c2", BackgroundStatus::Stopped)]);
    }

    #[test]
    fn an_error_launches_and_ends_nothing() {
        let mut t = Tracker::default();
        assert!(
            t.result(
                "c1",
                "exec",
                &json!("1"),
                "Script running with cell ID 1",
                true,
                AT
            )
            .is_empty()
        );
        assert!(
            t.result("c2", "spawn_agent", &json!({}), "no slots", false, AT)
                .is_empty()
        );
    }

    #[test]
    fn labels_come_from_the_input() {
        assert_eq!(
            label_for(
                "exec",
                &json!("// @exec: {\"yield_time_ms\": 1000}\n\ntext(await tools.ls())")
            )
            .as_deref(),
            Some("text(await tools.ls())")
        );
        assert_eq!(
            label_for("exec_command", &json!({"cmd": "cargo test"})).as_deref(),
            Some("cargo test")
        );
        assert_eq!(
            label_for(
                "spawn_agent",
                &json!({"task_name": "review", "message": "x"})
            )
            .as_deref(),
            Some("review")
        );
        assert_eq!(
            label_for("spawn_agent", &json!({"message": "Look at\nthe parser"})).as_deref(),
            Some("Look at")
        );
    }
}
