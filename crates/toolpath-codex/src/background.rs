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
//!   output's header has `Process running with session ID <n>`. Its end
//!   is a later `write_stdin` with `session_id: <n>` whose output has
//!   `Process exited with code <c>` and no `Process running …` line, or
//!   the process's `CommandExecution` item (below), whichever is read
//!   first.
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
//! # A process a script left running
//!
//! In code mode the model runs commands from inside an `exec` script
//! (`tools.exec_command({...})`), and a script can complete while a
//! process it started runs on: the nested call yielded, the script
//! returned. The script's output says so only if the script prints it.
//! What Codex writes itself is one record per unified-exec process, when
//! the process ends: an `item_completed` event whose `item` is a
//! `CommandExecution` (`process_id`, the session id `exec_command` and
//! `write_stdin` use; `status`, `exit_code`, `duration`), with the
//! `turn_id` of the round that started the process and `started_at_ms` /
//! `completed_at_ms`. It is written for every command, also one that ended
//! inside its call, and whenever the process ends, also after its round's
//! `task_complete`. A rollout whose `session_meta` has `history_mode:
//! "paginated"` keeps these items; a `legacy` one keeps none. Nothing is
//! written when a process starts (`item_started` and `exec_command_begin`
//! are not persisted), and the item's `id` (`exec-<uuid>`, made per nested
//! call) names neither the script nor its call.
//!
//! So such a process is read in two ways:
//!
//! - At its end, from its `CommandExecution` item: the `exec` call whose
//!   script names `exec_command`, was called in the item's round, and
//!   whose time from its call to its output (to its cell's end, for a
//!   script that yielded) holds the process's start. A process whose item
//!   is written before that script's output (before the `wait` output
//!   that says its cell ended, for a script that yielded) ended inside
//!   the script and is no background work. One written after it outlived
//!   the script: the call gets the launch (started at the process's
//!   start) and the end together. No such call, or more than one: nothing
//!   is recorded. The
//!   start is `started_at_ms`, or the end less the `duration` if that is
//!   earlier; Codex writes the end's time as `started_at_ms` when it has
//!   lost the start, and an item with that and no duration is given to no
//!   call.
//! - Before that, only when the script's whole output is the result
//!   object `exec_command` returned (`text(await tools.exec_command(…))`,
//!   the usual script): `{"chunk_id", "wall_time_seconds", "session_id",
//!   "output"}` with no `exit_code` is a process still running under that
//!   session id. The launch is then read from the script's output, at the
//!   output's time, and the item ends it later. Not when that process's
//!   item was read while the script ran (the script printed the result
//!   and then waited the process out): the id names nothing running. A
//!   script that prints
//!   anything else (only the id, or several results) shows nothing until
//!   the process ends: **a reader following a rollout cannot see such a
//!   process while it runs**, and never sees one that outlives Codex
//!   without an item being written.
//!
//! What a script prints is its own word, and the item corrects it. A
//! script that names `exec_command` but prints the result of a
//! `write_stdin` poll of a process another call started reads as
//! launching that process. When the item's start is earlier than the
//! script's call, the work is taken back ([`Effect::Retract`]: that piece
//! of the call's background work is removed, by its id, and a reader
//! following the rollout gets the turn again without it) and the process
//! goes to the call whose script held its start, as above. Also when a
//! `write_stdin` reported the exit before the item came, so that the
//! piece taken back has an end: a piece read from a script called after
//! the process started, while the process ran, was that process. Codex gives
//! an id to a new process once its
//! last has ended, so an item ends work only if its process started no
//! later than the launch was read; work left with no end (a printed
//! launch whose item never came) is not ended by a later process of the
//! same id.
//!
//! Two limits follow from a script being known only by its times. A
//! script that yielded and is never waited on stays running as far as
//! the rollout says, holds the start of every later process of its
//! round, and so keeps a later script's left-running process of that
//! round unrecorded (two calls hold it). And nothing in a rollout says
//! that every process of a script has ended, so a script stays a
//! candidate for the rollout's life, however short its `Wall time`:
//! `exec_command` waits at least 250 ms (`MIN_YIELD_TIME_MS`) before it
//! returns with its process running, but a script need not await it.
//! When a script ends, Codex aborts the nested calls still pending, and a
//! nested `exec_command` has by then stored its process and started the
//! watcher that writes its item; the abort kills nothing. So
//! `tools.exec_command({cmd: "npm run dev"}); text("started")` completes
//! in 0.0 s with the server running (Codex source at `rust-v0.164.0`:
//! `code-mode-runtime/src/cell_actor/mod.rs` drops a finished cell's tool
//! tasks; `core/src/unified_exec/process_manager.rs` stores the process
//! before the yield wait, and the guard dropped with the call kills
//! nothing).
//!
//! # More than one piece of work
//!
//! A call holds every piece of work it left running
//! (`ToolInvocation::background`, a list), in the order their launches
//! are read, and a piece is named by its call and its id together
//! ([`Effect`] carries both); for good, a consumer names it by its
//! ordinal too, which the provider counts at launch and never gives
//! again ([`toolpath_convo::BackgroundKey`]). Only an `exec` script can
//! leave more than one:
//!
//! - A script that yielded is its cell, and a process it started that
//!   outlives the cell is work beside it: launched and ended by its
//!   item, read after the `wait` output that ended the cell. The cell's
//!   end is known only from that `wait`, so a process whose item is read
//!   before it counts as ended inside the script, though the cell may
//!   have ended first; and with no `wait` no process of the script is
//!   ever recorded.
//! - A completed script can leave several processes running: each is
//!   launched and ended by its own item, and one of them earlier where
//!   the script's whole output is its result object, as above.
//!
//! Every other call starts one piece: a top-level `exec_command` is one
//! process, a script yields as one cell and prints one result, and a
//! spawning call starts one agent, though two records can say so (the
//! started activity and the call's output). A second launch of the same
//! sort from a call's own records is the first again.
//!
//! Codex gives a spent process id to a new process, so one script can
//! hold two pieces of work under one id, one after the other; they are
//! told apart by when they started. A process item under an id the call
//! holds already is a new piece of work only if the process started
//! after that piece's launch was read; otherwise it is that piece, whose
//! end was read before. An end or a taking back is for the piece of that
//! id launched last that has no end. A `CommandExecution` item is read
//! once, by its `id`.
//!
//! Nothing here is read from a script's source but that it names
//! `exec_command`: a process is recorded only where the rollout wrote
//! it, at its item or in a printed result.
//!
//! `process_id` is Codex's own handle (a random number from 1000 to
//! 99999, free for reuse once its process has ended), not an operating
//! system pid: [`BackgroundWork::pid`] is never set from it.
//!
//! # Whether an end is recorded
//!
//! A cell's end is written only if the model waits for it, and a v1
//! agent's only if it waits for it or closes it:
//! [`EndRecording::Unknown`]. A v2 agent's (launched under a path) is
//! written when it ends: [`EndRecording::Recorded`]. A process's is
//! written when it ends in a rollout that keeps `CommandExecution` items
//! (one whose first `session_meta` says `history_mode: "paginated"`, or
//! that has had one already; a later `session_meta` can be history a
//! fork copied): `Recorded`; in any other, only if the model asks
//! with `write_stdin`: `Unknown`. A process whose launch is read from
//! what a script printed is `Unknown` in every rollout: the text is the
//! script's, and work that was never started must not read as running.
//!
//! An end ends every run of its work still running: Codex starts a new
//! run of an agent only once its last one has ended, and a cell or a
//! process runs once. An end read when nothing of its work is running
//! (written before the launch it belongs to, a second record of an end
//! already read, or for work launched before the rollout) ends nothing.
//!
//! The subagent records follow the Codex source (`codex-rs/core/src/agent/
//! control/completion.rs`, `tools/handlers/multi_agents*/`, `rollout/src/
//! policy.rs`); no rollout on the machine this was written on spawned an
//! agent, so they are checked against fixtures only. The `exec` cell
//! records are checked against real rollouts. The `CommandExecution`
//! records follow the source at `rust-v0.164.0` (`core/src/tools/
//! events.rs`, `core/src/unified_exec/{process_manager,async_watcher}.rs`,
//! `core/src/tools/code_mode/delegate.rs`, `rollout/src/policy.rs`) and
//! two real rollouts of that version: 73 items, 2 of them for a process
//! that outlived its script. A top-level `exec_command` in a paginated
//! rollout (the item's `id` is then the call's id) is read from the
//! source alone.
//!
//! [`Tracker`] reads these in rollout order and says what to set on which
//! call ([`Effect`]); the provider's fold applies them, the same for a
//! whole read and for the watcher.

use std::collections::{HashMap, HashSet};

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

/// A change the fold makes to a call's background work. Each names a
/// piece of work by its call and its id: a call can hold several.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Effect {
    /// The call `call` started `work`, added after any work it holds.
    /// Its label is filled in from the call's input when the record that
    /// says so has none.
    Launch { call: String, work: BackgroundWork },
    /// The work `id` the call `call` started has ended: the piece of
    /// that id launched last that has no end.
    Finish {
        call: String,
        id: String,
        finish: BackgroundFinish,
    },
    /// The work `id` is not the call `call`'s after all: the launch was
    /// read from what its script printed, and the process's own record
    /// says it started before the script was called. That piece is
    /// removed; the call's other work stays. `ended` says which piece:
    /// the one of that id launched last that has an end (a `write_stdin`
    /// reported the exit before the record came), or, when `false`, the
    /// one launched last that has none.
    Retract {
        call: String,
        id: String,
        ended: bool,
    },
}

/// An `exec` call whose script names `exec_command`: the time a process
/// it started can have started in.
#[derive(Debug)]
struct Script {
    call: String,
    /// The round the call was made in.
    round: Option<String>,
    /// When the call was written, in Unix milliseconds.
    from: i64,
    /// When the script ended: its output's time, or its cell's end. `None`
    /// while it runs.
    to: Option<i64>,
    /// The script yielded: it runs on as this cell.
    cell: Option<String>,
    /// Processes whose end was read while the script ran: an id the
    /// script prints after that names nothing running. Kept by script,
    /// since Codex gives an id to a new process once its last has ended.
    ended: Vec<String>,
}

/// The fold over a rollout's background work.
#[derive(Debug, Default)]
pub(crate) struct Tracker {
    /// Calls whose work is running, by the work, in launch order, each
    /// with the time its launch was read, in Unix milliseconds.
    running: HashMap<Key, Vec<(String, Option<i64>)>>,
    /// The agents launched, by the id their launch gave: a canonical path
    /// (`/root/task_1`) or a thread id, with the thread id an activity
    /// record gave for it.
    agents: Vec<(String, Option<String>)>,
    /// The work each call has launched, in launch order, each with the
    /// time its launch was read, in Unix milliseconds (a process read
    /// from its item: its start). A call starts at most one cell and one
    /// agent, and a top-level command one process; a script can start
    /// any number of processes.
    launched: HashMap<String, Vec<(Key, Option<i64>)>>,
    /// The `exec` calls a process can be read back to, in call order.
    scripts: Vec<Script>,
    /// Top-level `exec_command` calls: a `CommandExecution` item with one
    /// of these ids is no script's process.
    commands: HashSet<String>,
    /// The ids of the `CommandExecution` items read (`exec-<uuid>`, made
    /// for each nested call, or a top-level call's id): an item is read
    /// once, so one written twice launches and ends nothing the second
    /// time.
    items: HashSet<String>,
    /// Whether the rollout writes a `CommandExecution` item when a
    /// process ends.
    command_ends: bool,
    /// Whether the rollout's first `session_meta` has been read.
    described: bool,
}

impl Tracker {
    /// Read a `session_meta` payload: a rollout with paginated history
    /// keeps every `item_completed` event, so a process's end is written.
    ///
    /// Only the rollout's first `session_meta` is its own: a later one can
    /// be a line of the history a fork copied from its parent.
    pub(crate) fn session(&mut self, meta: &Value) {
        if std::mem::replace(&mut self.described, true) {
            return;
        }
        if meta.get("history_mode").and_then(Value::as_str) == Some("paginated") {
            self.command_ends = true;
        }
    }

    /// Read the call `call` (`name`, `input`), made in the round `round`
    /// at `at`.
    pub(crate) fn call(
        &mut self,
        call: &str,
        name: &str,
        input: &Value,
        round: Option<&str>,
        at: &str,
    ) {
        match name {
            "exec" => {
                let names_command = input.as_str().is_some_and(|s| s.contains("exec_command"));
                if let (true, Some(from)) = (names_command, millis(at)) {
                    self.scripts.push(Script {
                        call: call.to_string(),
                        round: round.map(str::to_string),
                        from,
                        to: None,
                        cell: None,
                        ended: Vec::new(),
                    });
                }
            }
            "exec_command" | "unified_exec" => {
                self.commands.insert(call.to_string());
            }
            _ => {}
        }
    }

    /// Whether a line still to come can launch work on the call `call`,
    /// whose output has been read: it is a script that may have left a
    /// process running, which only the process's end says. Work the call
    /// holds already does not settle it: a script can leave several
    /// processes running, and nothing says it has no more.
    pub(crate) fn may_launch(&self, call: &str) -> bool {
        self.scripts.iter().any(|s| s.call == call)
    }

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
        let yielded = (name == "exec" && !is_error)
            .then(|| header_id(output, "Script running with cell ID "))
            .flatten()
            .filter(|_| first_line(output).starts_with("Script running"));
        let mut named_ended = Vec::new();
        if name == "exec"
            && let Some(at_script) = self.scripts.iter().rposition(|s| s.call == call)
        {
            let script = &mut self.scripts[at_script];
            match &yielded {
                Some(cell) => script.cell = Some(cell.clone()),
                None => {
                    script.to = millis(at);
                    named_ended = std::mem::take(&mut script.ended);
                }
            }
        }
        if is_error {
            return Vec::new();
        }
        let at_time = time(at);
        match name {
            "exec" => match yielded {
                Some(cell) => self.launch(
                    call,
                    Key::Cell(cell.clone()),
                    cell,
                    BackgroundKind::Task,
                    at_time,
                ),
                None => {
                    // The script's own account of a process it left
                    // running: its word, so the end is not promised.
                    let Some(process) = printed_session(output) else {
                        return Vec::new();
                    };
                    let key = Key::Process(process.clone());
                    if self.is_running(&key)
                        || named_ended.contains(&process)
                        || !self.scripts.iter().any(|s| s.call == call)
                    {
                        return Vec::new();
                    }
                    let mut effects =
                        self.launch(call, key, process, BackgroundKind::Task, at_time);
                    if let Some(Effect::Launch { work, .. }) = effects.first_mut() {
                        work.end_recording = EndRecording::Unknown;
                    }
                    effects
                }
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
                if let Some(script) = self
                    .scripts
                    .iter_mut()
                    .rev()
                    .find(|s| s.to.is_none() && s.cell.as_deref() == Some(cell.as_str()))
                {
                    script.to = millis(at);
                }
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
                if self.is_running(&key) {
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

    /// Read an `item_completed` event's payload: a subagent's start or
    /// end, or a process's end.
    pub(crate) fn item_completed(&mut self, payload: &Value, at: &str) -> Vec<Effect> {
        let Some(item) = payload.get("item") else {
            return Vec::new();
        };
        match item.get("type").and_then(Value::as_str) {
            Some("SubAgentActivity") => self.activity(item, at),
            Some("CommandExecution") => self.command(payload, item, at),
            _ => Vec::new(),
        }
    }

    /// Read a `CommandExecution` item: the end of a unified-exec process,
    /// and, for one a completed script left running, its launch too.
    fn command(&mut self, payload: &Value, item: &Value, at: &str) -> Vec<Effect> {
        self.command_ends = true;
        let Some(process) = arg(item, "process_id") else {
            return Vec::new();
        };
        let status = match item.get("status").and_then(Value::as_str) {
            Some("completed") => BackgroundStatus::Completed,
            Some("failed") => BackgroundStatus::Failed,
            // `declined` never ran; `in_progress` is no end.
            _ => return Vec::new(),
        };
        if let Some(id) = item.get("id").and_then(Value::as_str)
            && !self.items.insert(id.to_string())
        {
            return Vec::new();
        }
        let ended_ms = payload
            .get("completed_at_ms")
            .and_then(Value::as_i64)
            .or_else(|| millis(at));
        let ended = ended_ms
            .and_then(DateTime::from_timestamp_millis)
            .or_else(|| time(at));
        let summary = item
            .get("exit_code")
            .and_then(Value::as_i64)
            .map(|code| format!("Process exited with code {code}"));
        let key = Key::Process(process.clone());
        // `started_at_ms` is the end's time when Codex has lost the start;
        // the duration is measured by the process's own clock. With
        // neither, when the process started is not known.
        let by_duration = ended_ms.zip(item.get("duration")).and_then(|(ended, d)| {
            let secs = d.get("secs")?.as_i64()?;
            let nanos = d.get("nanos").and_then(Value::as_i64).unwrap_or(0);
            ended
                .checked_sub(secs.checked_mul(1000)?)?
                .checked_sub(nanos / 1_000_000)
        });
        let recorded = payload
            .get("started_at_ms")
            .and_then(Value::as_i64)
            .filter(|start| Some(*start) != ended_ms);
        let started_ms = recorded.into_iter().chain(by_duration).min();
        let finish = BackgroundFinish::new(status)
            .with_at(ended)
            .with_summary(summary);

        // What runs under the id. Not this process: work whose launch was
        // read before the process started (the id is another process's
        // now), which stays as it is; and work read from a script that
        // was called after the process started (it printed a poll's
        // result), which is taken back.
        let mut effects = Vec::new();
        let mut ended_some = false;
        let mut stale = Vec::new();
        for (call, read) in self.running.remove(&key).unwrap_or_default() {
            if started_ms
                .zip(read)
                .is_some_and(|(start, read)| start > read)
            {
                stale.push((call, read));
                continue;
            }
            let called = self
                .scripts
                .iter()
                .rev()
                .find(|s| s.call == call)
                .map(|s| s.from);
            if started_ms
                .zip(called)
                .is_some_and(|(start, called)| start < called)
            {
                // Taken back by its id: what else the call holds stays.
                if let Some(held) = self.launched.get_mut(&call)
                    && let Some(at) = held.iter().rposition(|(k, _)| *k == key)
                {
                    held.remove(at);
                }
                effects.push(Effect::Retract {
                    call,
                    id: process.clone(),
                    ended: false,
                });
                continue;
            }
            ended_some = true;
            effects.push(Effect::Finish {
                call,
                id: process.clone(),
                finish: finish.clone(),
            });
        }
        if !stale.is_empty() {
            self.running.insert(key.clone(), stale);
        }
        if ended_some {
            return effects;
        }

        // Nothing of it was running: a command that ended in its call, one
        // whose exit `write_stdin` reported already, or a process a
        // script started.
        let own_call = item
            .get("id")
            .and_then(Value::as_str)
            .is_some_and(|id| self.commands.contains(id));
        if own_call {
            return effects;
        }
        // A launch read from a script's print whose end a `write_stdin`
        // reported before this item: it ran under this id from a script
        // called after this process started, while this process still
        // ran, so it was this process all along, and it is taken back
        // like a running one.
        if let Some(started_ms) = started_ms {
            effects.extend(self.retract_ended(&key, &process, started_ms, ended_ms));
        }
        let round = payload.get("turn_id").and_then(Value::as_str);
        let in_round =
            |s: &Script| round.is_none() || s.round.is_none() || s.round.as_deref() == round;
        let Some(started_ms) = started_ms else {
            // Any script still running may be the one that started it,
            // and may yet print its id.
            for script in &mut self.scripts {
                if script.to.is_none() && in_round(script) {
                    script.ended.push(process.clone());
                }
            }
            return effects;
        };
        let holding: Vec<usize> = (0..self.scripts.len())
            .filter(|&i| {
                let s = &self.scripts[i];
                s.from <= started_ms && s.to.is_none_or(|to| started_ms <= to) && in_round(s)
            })
            .collect();
        for &i in &holding {
            if self.scripts[i].to.is_none() {
                self.scripts[i].ended.push(process.clone());
            }
        }
        let &[one] = holding.as_slice() else {
            return effects;
        };
        // Still running: the process ended inside its script. A script
        // that yielded runs until its cell's end is read, so a process
        // read after that outlived the cell, and is the call's work
        // beside the cell.
        let script = &self.scripts[one];
        if script.to.is_none() {
            return effects;
        }
        let call = script.call.clone();
        // A process of this id the call holds already whose launch was
        // read no earlier than this one started is this process: its end
        // was read before (a `write_stdin` said so, or this item is
        // written twice). One launched earlier than this one started is
        // another process, which Codex gave the id to first.
        let held = self.launched.entry(call.clone()).or_default();
        if held
            .iter()
            .any(|(k, read)| *k == key && read.is_none_or(|read| started_ms <= read))
        {
            return effects;
        }
        held.push((key, Some(started_ms)));
        // Launched and ended at once: it was never running, as read.
        effects.push(Effect::Launch {
            call: call.clone(),
            work: BackgroundWork::new(process.clone(), BackgroundKind::Task)
                .with_label(command_label(item))
                .with_started_at(DateTime::from_timestamp_millis(started_ms))
                .with_end_recording(EndRecording::Recorded),
        });
        effects.push(Effect::Finish {
            call,
            id: process,
            finish,
        });
        effects
    }

    /// Take back each ended piece of work under `key` (the process
    /// `process`, which ran from `started_ms` to `ended_ms`) that a script
    /// called after the process started holds, whose launch was read
    /// while the process ran: in script order, the latest such piece of
    /// each call. Nothing of the key runs (a running piece is the
    /// caller's), so every piece left under it has an end.
    fn retract_ended(
        &mut self,
        key: &Key,
        process: &str,
        started_ms: i64,
        ended_ms: Option<i64>,
    ) -> Vec<Effect> {
        let mut effects = Vec::new();
        for script in &self.scripts {
            if script.from <= started_ms {
                continue;
            }
            let Some(held) = self.launched.get_mut(&script.call) else {
                continue;
            };
            let Some(at) = held.iter().rposition(|(k, read)| {
                k == key
                    && read.is_some_and(|read| {
                        read >= script.from && ended_ms.is_none_or(|ended| read <= ended)
                    })
            }) else {
                continue;
            };
            held.remove(at);
            effects.push(Effect::Retract {
                call: script.call.clone(),
                id: process.to_string(),
                ended: true,
            });
        }
        effects
    }

    /// Read a `SubAgentActivity` item: a subagent's start, or its end.
    fn activity(&mut self, item: &Value, at: &str) -> Vec<Effect> {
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
        // A cell's end is written only if the model asks again (`wait`),
        // and a v1 agent's only if it waits for it or closes it. A v2
        // agent's (launched under a path) is written when it ends, and a
        // process's in a rollout that keeps `CommandExecution` items.
        let end_recording = match &key {
            Key::Agent(id) if id.starts_with('/') => EndRecording::Recorded,
            Key::Process(_) if self.command_ends => EndRecording::Recorded,
            _ => EndRecording::Unknown,
        };
        // A call's own records launch one piece of work of each sort: a
        // script yields as one cell and prints one result, a command is
        // one process, and a spawning call starts one agent, though two
        // records say so (its started activity and its output, which can
        // name the agent differently). A second is the first again.
        let read = started_at.map(|t| t.timestamp_millis());
        let held = self.launched.entry(call.to_string()).or_default();
        if held
            .iter()
            .any(|(k, _)| std::mem::discriminant(k) == std::mem::discriminant(&key))
        {
            return Vec::new();
        }
        held.push((key.clone(), read));
        self.running
            .entry(key)
            .or_default()
            .push((call.to_string(), read));
        vec![Effect::Launch {
            call: call.to_string(),
            work: BackgroundWork::new(id, kind)
                .with_started_at(started_at)
                .with_end_recording(end_recording),
        }]
    }

    fn end(
        &mut self,
        key: &Key,
        status: BackgroundStatus,
        at: Option<DateTime<Utc>>,
        summary: Option<String>,
    ) -> Vec<Effect> {
        let (Key::Cell(id) | Key::Process(id) | Key::Agent(id)) = key;
        let calls = self.running.remove(key).unwrap_or_default();
        calls
            .into_iter()
            .map(|(call, _)| Effect::Finish {
                call,
                id: id.clone(),
                finish: BackgroundFinish::new(status.clone())
                    .with_at(at)
                    .with_summary(summary.clone()),
            })
            .collect()
    }

    fn is_running(&self, key: &Key) -> bool {
        self.running.get(key).is_some_and(|calls| !calls.is_empty())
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

/// The process a completed script's whole output says is still running:
/// the result object `exec_command` gave it, with a `session_id` and no
/// `exit_code`.
fn printed_session(output: &str) -> Option<String> {
    if first_line(output) != "Script completed" {
        return None;
    }
    let (_, printed) = output.split_once("\nOutput:\n")?;
    let Value::Object(result) = serde_json::from_str::<Value>(printed.trim()).ok()? else {
        return None;
    };
    let shaped = result
        .get("wall_time_seconds")
        .is_some_and(Value::is_number)
        && result.get("output").is_some_and(Value::is_string)
        && !result.contains_key("exit_code");
    match result.get("session_id") {
        Some(Value::Number(id)) if shaped && id.is_u64() => Some(id.to_string()),
        _ => None,
    }
}

/// A `CommandExecution` item's command, in a few words: what the shell
/// was given (`["/bin/zsh", "-lc", <command>]`), or the words joined.
fn command_label(item: &Value) -> Option<String> {
    let words: Vec<&str> = item
        .get("command")?
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    match words.as_slice() {
        [_, flag, command] if flag.starts_with('-') => label(Some(command)),
        _ => label(Some(&words.join(" "))),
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

/// An RFC 3339 time in Unix milliseconds.
fn millis(timestamp: &str) -> Option<i64> {
    time(timestamp).map(|t| t.timestamp_millis())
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
                Effect::Finish { call, finish, .. } => Some((call.as_str(), finish.status.clone())),
                _ => None,
            })
            .collect()
    }

    /// The ids of the work the effects end.
    fn ended_ids(effects: &[Effect]) -> Vec<&str> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::Finish { id, .. } => Some(id.as_str()),
                _ => None,
            })
            .collect()
    }

    fn retracted(effects: &[Effect]) -> Vec<(&str, &str)> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::Retract { call, id, .. } => Some((call.as_str(), id.as_str())),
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

    /// 2026-12-09T21:36:40Z, the time the script tests count from.
    const T0: i64 = 1_796_852_200_000;

    fn at(ms: i64) -> String {
        DateTime::from_timestamp_millis(T0 + ms)
            .unwrap()
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    }

    const SCRIPT: &str = "const r = await tools.exec_command({cmd:\"sleep 40\",yield_time_ms:1000}); text(r.session_id);";

    /// A `CommandExecution` event for the process `process`, which ran
    /// from `from` to `to` (milliseconds after [`T0`]) in the round `r1`.
    fn command(process: &str, from: i64, to: i64, status: &str, code: i64) -> Value {
        json!({
            "type": "item_completed",
            "thread_id": "th-root",
            "turn_id": "r1",
            "started_at_ms": T0 + from,
            "completed_at_ms": T0 + to,
            "item": {
                "type": "CommandExecution",
                // An id of its own, as Codex makes one for each nested call.
                "id": format!("exec-00000000-0000-4000-8000-{process}-{from}"),
                "process_id": process,
                "command": ["/bin/zsh", "-lc", "sleep 40"],
                "cwd": "file:///tmp/proj",
                "parsed_cmd": [{"type": "unknown", "cmd": "sleep 40"}],
                "source": "unified_exec_startup",
                "status": status,
                "exit_code": code,
                "duration": {"secs": (to - from) / 1000, "nanos": ((to - from) % 1000) * 1_000_000},
                "aggregated_output": "",
            },
        })
    }

    /// A tracker that has read the script `source` called as `c1` at 2.5 s
    /// in the round `r1`.
    fn script(source: &str) -> Tracker {
        let mut t = Tracker::default();
        t.call("c1", "exec", &json!(source), Some("r1"), &at(2_500));
        t
    }

    fn work(effects: &[Effect]) -> &BackgroundWork {
        effects
            .iter()
            .find_map(|e| match e {
                Effect::Launch { work, .. } => Some(work),
                _ => None,
            })
            .expect("a launch")
    }

    fn finish(effects: &[Effect]) -> &BackgroundFinish {
        effects
            .iter()
            .find_map(|e| match e {
                Effect::Finish { finish, .. } => Some(finish),
                _ => None,
            })
            .expect("an end")
    }

    /// The gap, pinned: a script that prints only the session id (or
    /// nothing) returns with its process running, and the rollout names
    /// the process only when it ends. Nothing is read until then.
    #[test]
    fn a_process_a_completed_script_left_running_is_read_only_at_its_end() {
        let mut t = script(SCRIPT);
        let out = "Script completed\nWall time 1.2 seconds\nOutput:\n4100";
        assert!(
            t.result("c1", "exec", &json!(SCRIPT), out, false, &at(3_767))
                .is_empty(),
            "nothing at the script's output says a process runs on"
        );
        assert!(
            t.may_launch("c1"),
            "the call can still be given the process"
        );

        // 39.9 s on, after the round is over, the process's end.
        let e = t.item_completed(&command("4100", 2_763, 42_645, "completed", 0), &at(42_646));
        assert_eq!(launched(&e), [("c1", "4100", BackgroundKind::Task)]);
        assert_eq!(finished(&e), [("c1", BackgroundStatus::Completed)]);
        let w = work(&e);
        assert_eq!(w.started_at, DateTime::from_timestamp_millis(T0 + 2_763));
        assert_eq!(w.label.as_deref(), Some("sleep 40"));
        assert_eq!(w.end_recording, EndRecording::Recorded);
        assert_eq!(w.pid, None, "a session id is no operating system pid");
        let f = finish(&e);
        assert_eq!(f.at, DateTime::from_timestamp_millis(T0 + 42_645));
        assert_eq!(f.summary.as_deref(), Some("Process exited with code 0"));
        assert!(
            t.may_launch("c1"),
            "the script may have left another process running"
        );
        // Read once.
        assert!(
            t.item_completed(&command("4100", 2_763, 42_645, "completed", 0), &at(42_646))
                .is_empty()
        );
    }

    #[test]
    fn a_process_that_ended_inside_its_script_is_no_background_work() {
        let mut t = script(SCRIPT);
        // Its item is written before the script's output.
        assert!(
            t.item_completed(&command("7133", 2_763, 2_900, "completed", 0), &at(2_900))
                .is_empty()
        );
        let out = "Script completed\nWall time 0.5 seconds\nOutput:\nok";
        assert!(
            t.result("c1", "exec", &json!(SCRIPT), out, false, &at(3_000))
                .is_empty()
        );
    }

    #[test]
    fn a_script_that_prints_exec_command_s_result_shows_its_process_at_once() {
        let source = "text(await tools.exec_command({cmd:\"make\",yield_time_ms:1000}));";
        let mut t = script(source);
        let out = "Script completed\nWall time 22.5 seconds\nOutput:\n{\"chunk_id\":\"eb5993\",\"wall_time_seconds\":1.002155959,\"session_id\":61895,\"original_token_count\":0,\"output\":\"\"}";
        let e = t.result("c1", "exec", &json!(source), out, false, &at(25_000));
        assert_eq!(launched(&e), [("c1", "61895", BackgroundKind::Task)]);
        let w = work(&e);
        assert_eq!(w.started_at, time(&at(25_000)));
        assert_eq!(
            w.end_recording,
            EndRecording::Unknown,
            "the launch is the script's word"
        );

        // A script polling the process prints the same object: no launch.
        let poll = "text(await tools.write_stdin({session_id:61895,chars:\"\"}));";
        t.call("c2", "exec", &json!(poll), Some("r1"), &at(27_000));
        assert!(
            t.result("c2", "exec", &json!(poll), out, false, &at(32_000))
                .is_empty()
        );

        // The process's item ends it, once, and launches nothing more.
        let e = t.item_completed(&command("61895", 24_000, 39_500, "failed", 2), &at(39_501));
        assert!(launched(&e).is_empty());
        assert_eq!(finished(&e), [("c1", BackgroundStatus::Failed)]);
        assert_eq!(
            finish(&e).summary.as_deref(),
            Some("Process exited with code 2")
        );
        assert!(
            t.item_completed(&command("61895", 24_000, 39_500, "failed", 2), &at(39_501))
                .is_empty()
        );
    }

    #[test]
    fn only_a_whole_result_with_a_session_and_no_exit_is_a_printed_launch() {
        let source = "text(await tools.exec_command({cmd:\"make\"}));";
        let head = "Script completed\nWall time 1.0 seconds\nOutput:\n";
        let running = r#"{"chunk_id":"aa","wall_time_seconds":1.0,"session_id":5001,"output":""}"#;
        for (source, printed) in [
            // Exited in its call.
            (
                source,
                r#"{"chunk_id":"aa","wall_time_seconds":0.1,"exit_code":0,"output":"ok"}"#
                    .to_string(),
            ),
            // Not the whole output.
            (source, format!("started\n{running}")),
            (source, format!("{running}\n{running}")),
            // Not a result object.
            (source, r#"{"session_id":5001}"#.to_string()),
            (source, "5001".to_string()),
            // A script that never names `exec_command` started nothing.
            (
                "text(await tools.write_stdin({session_id:5001}));",
                running.to_string(),
            ),
        ] {
            let mut t = script(source);
            let out = format!("{head}{printed}");
            assert!(
                t.result("c1", "exec", &json!(source), &out, false, &at(3_500))
                    .is_empty(),
                "{printed}"
            );
        }
        // A script that failed, whatever it printed first.
        let mut t = script(source);
        let out = format!("Script failed\nWall time 1.0 seconds\nOutput:\n{running}");
        assert!(
            t.result("c1", "exec", &json!(source), &out, false, &at(3_500))
                .is_empty()
        );
    }

    #[test]
    fn a_process_ends_once_whichever_record_is_read_first() {
        let running = "Chunk ID: ab12\nWall time: 1.0000 seconds\nProcess running with session ID 4100\nOutput:\n";
        let exited =
            "Chunk ID: ab13\nWall time: 0.1000 seconds\nProcess exited with code 0\nOutput:\n";
        // A top-level command's item carries the call's id.
        let mut item = command("4100", 2_600, 42_000, "completed", 0);
        item["item"]["id"] = json!("c1");
        for item_first in [true, false] {
            let mut t = Tracker::default();
            let input = json!({"cmd": "sleep 40", "yield_time_ms": 1000});
            t.call("c1", "exec_command", &input, Some("r1"), &at(2_500));
            let e = t.result("c1", "exec_command", &input, running, false, &at(3_600));
            assert_eq!(launched(&e), [("c1", "4100", BackgroundKind::Task)]);
            let stdin = json!({"session_id": 4100, "chars": ""});
            let (first, second) = if item_first {
                let a = t.item_completed(&item, &at(42_001));
                let b = t.result("s1", "write_stdin", &stdin, exited, false, &at(42_002));
                (a, b)
            } else {
                let a = t.result("s1", "write_stdin", &stdin, exited, false, &at(42_002));
                let b = t.item_completed(&item, &at(42_003));
                (a, b)
            };
            assert_eq!(finished(&first), [("c1", BackgroundStatus::Completed)]);
            assert_eq!(
                finish(&first).summary.as_deref(),
                Some("Process exited with code 0")
            );
            assert!(second.is_empty(), "item first: {item_first}");
        }
    }

    #[test]
    fn a_top_level_command_s_item_is_no_script_s_process() {
        // A script and a command in one round; the command exits in its
        // call, and its item is read after the script's output.
        let mut t = script(SCRIPT);
        let input = json!({"cmd": "true"});
        t.call("c2", "exec_command", &input, Some("r1"), &at(2_600));
        let out = "Script completed\nWall time 0.2 seconds\nOutput:\n";
        t.result("c1", "exec", &json!(SCRIPT), out, false, &at(2_900));
        let mut item = command("5000", 2_700, 3_000, "completed", 0);
        item["item"]["id"] = json!("c2");
        assert!(t.item_completed(&item, &at(3_000)).is_empty());
    }

    #[test]
    fn a_process_s_end_is_recorded_where_the_rollout_keeps_command_items() {
        let running = "Wall time: 1.0000 seconds\nProcess running with session ID 7\nOutput:\n";
        let launch = |t: &mut Tracker| {
            let input = json!({"cmd": "cargo watch"});
            t.call("c1", "exec_command", &input, None, AT);
            let e = t.result("c1", "exec_command", &input, running, false, AT);
            work(&e).end_recording
        };
        // Nothing says so: an older rollout, where only a poll tells.
        assert_eq!(launch(&mut Tracker::default()), EndRecording::Unknown);
        let mut legacy = Tracker::default();
        legacy.session(&json!({"history_mode": "legacy"}));
        assert_eq!(launch(&mut legacy), EndRecording::Unknown);
        // Paginated history keeps every completed item.
        let mut paginated = Tracker::default();
        paginated.session(&json!({"history_mode": "paginated"}));
        assert_eq!(launch(&mut paginated), EndRecording::Recorded);
        // So does a rollout that has written one.
        let mut shown = Tracker::default();
        shown.item_completed(&command("9000", 0, 10, "completed", 0), AT);
        assert_eq!(launch(&mut shown), EndRecording::Recorded);
        // A cell's end is still the model's to ask for.
        let mut t = Tracker::default();
        t.session(&json!({"history_mode": "paginated"}));
        let e = t.result(
            "c1",
            "exec",
            &json!("1"),
            "Script running with cell ID 3\n",
            false,
            AT,
        );
        assert_eq!(work(&e).end_recording, EndRecording::Unknown);
    }

    #[test]
    fn a_process_no_one_call_holds_is_not_recorded() {
        let out = "Script completed\nWall time 1.2 seconds\nOutput:\n";
        // Started before the call was written, or after its output.
        for (from, to) in [(2_000, 50_000), (4_000, 50_000)] {
            let mut t = script(SCRIPT);
            t.result("c1", "exec", &json!(SCRIPT), out, false, &at(3_767));
            assert!(
                t.item_completed(&command("4100", from, to, "completed", 0), &at(to))
                    .is_empty(),
                "{from}"
            );
        }
        // Another round's.
        let mut t = script(SCRIPT);
        t.result("c1", "exec", &json!(SCRIPT), out, false, &at(3_767));
        let mut other = command("4100", 2_763, 42_645, "completed", 0);
        other["turn_id"] = json!("r0");
        assert!(t.item_completed(&other, &at(42_646)).is_empty());
        // Two scripts running at its start.
        let mut t = script(SCRIPT);
        t.call("c2", "exec", &json!(SCRIPT), Some("r1"), &at(2_600));
        t.result("c1", "exec", &json!(SCRIPT), out, false, &at(3_767));
        t.result("c2", "exec", &json!(SCRIPT), out, false, &at(3_800));
        assert!(
            t.item_completed(&command("4100", 2_763, 42_645, "completed", 0), &at(42_646))
                .is_empty()
        );
        // A script that names no `exec_command`.
        let mut t = script("text(await tools.view_image({path:\"a.png\"}))");
        t.result("c1", "exec", &json!("1"), out, false, &at(3_767));
        assert!(
            t.item_completed(&command("4100", 2_763, 42_645, "completed", 0), &at(42_646))
                .is_empty()
        );
    }

    /// A script that yielded is its cell, and a process it started that
    /// outlives the cell is work of the same call beside it. One that
    /// ended inside the cell is the cell's own doing and no work.
    #[test]
    fn a_process_that_outlives_its_script_s_cell_is_work_beside_the_cell() {
        let mut t = script(SCRIPT);
        t.session(&json!({"history_mode": "paginated"}));
        let yielded = "Script running with cell ID 5\nWall time 6.5 seconds\nOutput:\n";
        let e = t.result("c1", "exec", &json!(SCRIPT), yielded, false, &at(9_000));
        assert_eq!(launched(&e), [("c1", "5", BackgroundKind::Task)]);
        assert_eq!(work(&e).end_recording, EndRecording::Unknown);
        // Started after the yield, ended inside the cell.
        assert!(
            t.item_completed(&command("3706", 9_150, 9_200, "completed", 0), &at(9_200))
                .is_empty()
        );
        let done = "Script completed\nWall time 0.0 seconds\nOutput:\n";
        let e = t.result(
            "w1",
            "wait",
            &json!({"cell_id": "5"}),
            done,
            false,
            &at(11_500),
        );
        assert_eq!(finished(&e), [("c1", BackgroundStatus::Completed)]);
        assert_eq!(ended_ids(&e), ["5"]);
        // Started inside the cell, ended after it: launched and ended by
        // its item, on the script's call.
        let e = t.item_completed(&command("3707", 9_300, 60_000, "failed", 3), &at(60_000));
        assert_eq!(launched(&e), [("c1", "3707", BackgroundKind::Task)]);
        assert_eq!(finished(&e), [("c1", BackgroundStatus::Failed)]);
        assert_eq!(ended_ids(&e), ["3707"], "the process's end, not the cell's");
        let w = work(&e);
        assert_eq!(w.started_at, DateTime::from_timestamp_millis(T0 + 9_300));
        assert_eq!(w.end_recording, EndRecording::Recorded);
        assert_eq!(w.pid, None);
        // Read once.
        assert!(
            t.item_completed(&command("3707", 9_300, 60_000, "failed", 3), &at(60_000))
                .is_empty()
        );
        // Started before the script's call, or after the cell's end: not
        // this script's.
        for start in [2_000, 12_000] {
            assert!(
                t.item_completed(&command("3708", start, 70_000, "completed", 0), &at(70_000))
                    .is_empty(),
                "{start}"
            );
        }
    }

    /// A process whose item is read while the cell still runs, as far as
    /// the rollout says, ended inside its script: the cell's end is known
    /// only from the `wait` that collects it.
    #[test]
    fn a_process_read_before_its_cell_s_end_is_no_work() {
        let mut t = script(SCRIPT);
        let yielded = "Script running with cell ID 5\nWall time 6.5 seconds\nOutput:\n";
        t.result("c1", "exec", &json!(SCRIPT), yielded, false, &at(9_000));
        assert!(
            t.item_completed(&command("3707", 9_300, 10_000, "completed", 0), &at(10_000))
                .is_empty()
        );
        let done = "Script completed\nWall time 0.0 seconds\nOutput:\n";
        t.result(
            "w1",
            "wait",
            &json!({"cell_id": "5"}),
            done,
            false,
            &at(11_500),
        );
        assert!(
            t.item_completed(&command("3707", 9_300, 10_000, "completed", 0), &at(11_600))
                .is_empty(),
            "nor when its item is read again after the cell's end"
        );
    }

    /// A completed script can leave several processes running: each is
    /// work of the script's call, in the order their launches are read.
    #[test]
    fn a_script_can_leave_several_processes_running() {
        let source =
            "text(await tools.exec_command({cmd:\"a\"})); await tools.exec_command({cmd:\"b\"});";
        let mut t = script(source);
        t.session(&json!({"history_mode": "paginated"}));
        let out = "Script completed\nWall time 1.0 seconds\nOutput:\n{\"chunk_id\":\"aa\",\"wall_time_seconds\":1.0,\"session_id\":5001,\"output\":\"\"}";
        let e = t.result("c1", "exec", &json!(source), out, false, &at(3_500));
        assert_eq!(launched(&e), [("c1", "5001", BackgroundKind::Task)]);
        assert_eq!(
            work(&e).end_recording,
            EndRecording::Unknown,
            "a printed launch is the script's word, in any rollout"
        );
        // A second process of the script ends: launched and ended by its
        // item, and not the first one's end.
        let e = t.item_completed(&command("5002", 3_000, 9_000, "completed", 0), &at(9_000));
        assert_eq!(launched(&e), [("c1", "5002", BackgroundKind::Task)]);
        assert_eq!(ended_ids(&e), ["5002"]);
        assert_eq!(work(&e).end_recording, EndRecording::Recorded);
        // A third.
        let e = t.item_completed(&command("5003", 3_100, 10_000, "failed", 1), &at(10_000));
        assert_eq!(launched(&e), [("c1", "5003", BackgroundKind::Task)]);
        assert_eq!(finished(&e), [("c1", BackgroundStatus::Failed)]);
        // The first one's item ends it and launches nothing.
        let e = t.item_completed(&command("5001", 2_700, 12_000, "completed", 0), &at(12_000));
        assert!(launched(&e).is_empty());
        assert_eq!(finished(&e), [("c1", BackgroundStatus::Completed)]);
        assert_eq!(ended_ids(&e), ["5001"]);
        // Each item is read once.
        for (process, from, to, status, code) in [
            ("5002", 3_000, 9_000, "completed", 0),
            ("5003", 3_100, 10_000, "failed", 1),
            ("5001", 2_700, 12_000, "completed", 0),
        ] {
            assert!(
                t.item_completed(&command(process, from, to, status, code), &at(13_000))
                    .is_empty(),
                "{process}"
            );
        }
        assert!(
            t.may_launch("c1"),
            "nothing says all of the script's processes have ended"
        );
    }

    /// Neither printed: both are read at their ends.
    #[test]
    fn two_processes_a_script_left_running_unprinted_are_both_read_at_their_ends() {
        let mut t = script(SCRIPT);
        let out = "Script completed\nWall time 2.2 seconds\nOutput:\nboth started";
        assert!(
            t.result("c1", "exec", &json!(SCRIPT), out, false, &at(4_700))
                .is_empty()
        );
        let e = t.item_completed(&command("9401", 2_600, 22_600, "completed", 0), &at(22_600));
        assert_eq!(launched(&e), [("c1", "9401", BackgroundKind::Task)]);
        let e = t.item_completed(&command("9402", 3_650, 33_650, "completed", 0), &at(33_650));
        assert_eq!(launched(&e), [("c1", "9402", BackgroundKind::Task)]);
        assert_eq!(finished(&e), [("c1", BackgroundStatus::Completed)]);
    }

    /// Codex gives a spent process id to a new process, so one script
    /// can leave two processes under one id, one after the other: two
    /// pieces of work, told apart by their starts.
    #[test]
    fn two_processes_of_one_script_under_one_id_are_two_pieces_of_work() {
        let mut t = script(SCRIPT);
        let out = "Script completed\nWall time 2.2 seconds\nOutput:\nok";
        t.result("c1", "exec", &json!(SCRIPT), out, false, &at(4_700));
        let e = t.item_completed(&command("4100", 2_600, 5_000, "completed", 0), &at(5_000));
        assert_eq!(launched(&e), [("c1", "4100", BackgroundKind::Task)]);
        let mut second = command("4100", 4_000, 9_000, "failed", 1);
        second["item"]["id"] = json!("exec-00000000-0000-4000-8000-000000000002");
        let e = t.item_completed(&second, &at(9_000));
        assert_eq!(launched(&e), [("c1", "4100", BackgroundKind::Task)]);
        assert_eq!(finished(&e), [("c1", BackgroundStatus::Failed)]);
        // The first process's item, written again under an id of its
        // own, is the process the call holds already.
        let mut again = command("4100", 2_600, 5_000, "completed", 0);
        again["item"]["id"] = json!("exec-00000000-0000-4000-8000-000000000003");
        assert!(t.item_completed(&again, &at(9_100)).is_empty());
        assert_eq!(
            work(&e).started_at,
            DateTime::from_timestamp_millis(T0 + 4_000)
        );
    }

    /// A taking back names one piece of work: the call's other work
    /// stays.
    #[test]
    fn a_launch_taken_back_leaves_the_call_s_other_work() {
        let mut t = script(SCRIPT);
        let out = "Script completed\nWall time 1.2 seconds\nOutput:\n4100";
        t.result("c1", "exec", &json!(SCRIPT), out, false, &at(3_767));
        // A script that starts a process of its own and prints a poll of
        // the first script's.
        let poll = "await tools.exec_command({cmd:\"next\"}); text(await tools.write_stdin({session_id:4100,chars:\"\"}));";
        t.call("c2", "exec", &json!(poll), Some("r1"), &at(10_000));
        let printed = "Script completed\nWall time 5.0 seconds\nOutput:\n{\"chunk_id\":\"aa\",\"wall_time_seconds\":5.0,\"session_id\":4100,\"output\":\"\"}";
        let e = t.result("c2", "exec", &json!(poll), printed, false, &at(15_000));
        assert_eq!(launched(&e), [("c2", "4100", BackgroundKind::Task)]);
        // Its own process ends: work of the same call, beside the poll.
        let e = t.item_completed(
            &command("4200", 10_100, 20_000, "completed", 0),
            &at(20_000),
        );
        assert_eq!(launched(&e), [("c2", "4200", BackgroundKind::Task)]);
        assert!(retracted(&e).is_empty());
        // The polled process's item: the poll is taken back, by its id.
        let e = t.item_completed(&command("4100", 2_763, 42_645, "completed", 0), &at(42_646));
        assert_eq!(retracted(&e), [("c2", "4100")]);
        assert_eq!(launched(&e), [("c1", "4100", BackgroundKind::Task)]);
        assert_eq!(finished(&e), [("c1", BackgroundStatus::Completed)]);
    }

    /// An agent's launch is recorded twice, by its started activity and
    /// by the call's output, under a path and (v1 output) a thread id: a
    /// spawning call starts one agent.
    #[test]
    fn a_call_starts_one_agent_however_many_records_say_so() {
        let mut t = Tracker::default();
        let started = json!({"type": "SubAgentActivity", "id": "call_s", "kind": "started", "agent_thread_id": "th-1", "agent_path": "/root/review"});
        let e = t.item_completed(&json!({"item": started}), AT);
        assert_eq!(
            launched(&e),
            [("call_s", "/root/review", BackgroundKind::Delegation)]
        );
        for output in [r#"{"task_name":"/root/review"}"#, r#"{"agent_id":"th-1"}"#] {
            assert!(
                t.result("call_s", "spawn_agent", &json!({}), output, false, AT)
                    .is_empty(),
                "{output}"
            );
        }
    }

    #[test]
    fn a_command_item_says_how_and_when_its_process_ran() {
        let out = "Script completed\nWall time 1.2 seconds\nOutput:\n";
        // A failure, with its code.
        let mut t = script(SCRIPT);
        t.result("c1", "exec", &json!(SCRIPT), out, false, &at(3_767));
        let e = t.item_completed(&command("4100", 2_763, 9_000, "failed", -1), &at(9_000));
        assert_eq!(finished(&e), [("c1", BackgroundStatus::Failed)]);
        assert_eq!(
            finish(&e).summary.as_deref(),
            Some("Process exited with code -1")
        );
        // A command the user declined never ran.
        let mut t = script(SCRIPT);
        t.result("c1", "exec", &json!(SCRIPT), out, false, &at(3_767));
        assert!(
            t.item_completed(&command("4100", 2_763, 9_000, "declined", -1), &at(9_000))
                .is_empty()
        );
        // Codex gives the end's time as the start when it has lost the
        // start: the duration still tells.
        let mut t = script(SCRIPT);
        t.result("c1", "exec", &json!(SCRIPT), out, false, &at(3_767));
        let mut lost = command("4100", 2_763, 42_645, "completed", 0);
        lost["started_at_ms"] = lost["completed_at_ms"].clone();
        let e = t.item_completed(&lost, &at(42_646));
        assert_eq!(
            work(&e).started_at,
            DateTime::from_timestamp_millis(T0 + 2_763)
        );
        // A command given as words is labelled by them.
        let mut t = script(SCRIPT);
        t.result("c1", "exec", &json!(SCRIPT), out, false, &at(3_767));
        let mut words = command("4100", 2_763, 9_000, "completed", 0);
        words["item"]["command"] = json!(["cargo", "watch"]);
        let e = t.item_completed(&words, &at(9_000));
        assert_eq!(work(&e).label.as_deref(), Some("cargo watch"));
    }

    const RESULT_5001: &str = "Script completed\nWall time 1.0 seconds\nOutput:\n{\"chunk_id\":\"aa\",\"wall_time_seconds\":1.0,\"session_id\":5001,\"output\":\"\"}";

    /// A script can print the result of a command and then wait the
    /// process out: the item is read first, and the id the script printed
    /// is of a process that has ended.
    #[test]
    fn a_printed_session_whose_process_ended_inside_the_script_launches_nothing() {
        let source = "const r = await tools.exec_command({cmd:\"make\",yield_time_ms:1000}); text(r); await tools.write_stdin({session_id:r.session_id,chars:\"\",yield_time_ms:30000});";
        let mut t = script(source);
        assert!(
            t.item_completed(&command("5001", 2_700, 9_000, "completed", 0), &at(9_000))
                .is_empty()
        );
        assert!(
            t.result("c1", "exec", &json!(source), RESULT_5001, false, &at(9_100))
                .is_empty(),
            "the process the script names has ended already"
        );
        // The id is free again: a later script's process under it is its own.
        t.call("c2", "exec", &json!(source), Some("r1"), &at(20_000));
        let e = t.result(
            "c2",
            "exec",
            &json!(source),
            RESULT_5001,
            false,
            &at(21_500),
        );
        assert_eq!(launched(&e), [("c2", "5001", BackgroundKind::Task)]);
    }

    #[test]
    fn a_duration_or_time_out_of_range_is_no_start() {
        let out = "Script completed\nWall time 1.2 seconds\nOutput:\n";
        for (field, value) in [
            ("duration", json!({"secs": i64::MAX, "nanos": 0})),
            ("duration", json!({"secs": i64::MIN, "nanos": i64::MIN})),
            ("completed_at_ms", json!(i64::MIN)),
            ("completed_at_ms", json!(i64::MAX)),
            ("started_at_ms", json!(i64::MIN)),
        ] {
            let mut t = script(SCRIPT);
            t.result("c1", "exec", &json!(SCRIPT), out, false, &at(3_767));
            let mut item = command("4100", 2_763, 42_645, "completed", 0);
            if field == "duration" {
                item["item"][field] = value;
            } else {
                item[field] = value;
            }
            // No panic; what it launches, if anything, is not the point.
            t.item_completed(&item, &at(42_646));
        }
        // A duration that cannot be subtracted leaves the recorded start.
        let mut t = script(SCRIPT);
        t.result("c1", "exec", &json!(SCRIPT), out, false, &at(3_767));
        let mut item = command("4100", 2_763, 42_645, "completed", 0);
        item["item"]["duration"] = json!({"secs": i64::MAX, "nanos": 0});
        let e = t.item_completed(&item, &at(42_646));
        assert_eq!(
            work(&e).started_at,
            DateTime::from_timestamp_millis(T0 + 2_763)
        );
    }

    /// A script that polls a process another call started, and prints the
    /// poll's result, reads as launching it when it also names
    /// `exec_command`. The process's item says when it started: before the
    /// script was called, so the work is taken back and given to the call
    /// whose script was running then.
    #[test]
    fn a_poll_read_as_a_launch_is_taken_back_when_the_item_names_the_start() {
        let mut t = script(SCRIPT);
        let out = "Script completed\nWall time 1.2 seconds\nOutput:\n4100";
        t.result("c1", "exec", &json!(SCRIPT), out, false, &at(3_767));
        let poll = "const r = await tools.write_stdin({session_id:4100,chars:\"\"}); if (r.exit_code===0) await tools.exec_command({cmd:\"next\"}); text(r);";
        t.call("c2", "exec", &json!(poll), Some("r1"), &at(10_000));
        let printed = "Script completed\nWall time 5.0 seconds\nOutput:\n{\"chunk_id\":\"aa\",\"wall_time_seconds\":5.0,\"session_id\":4100,\"output\":\"\"}";
        let e = t.result("c2", "exec", &json!(poll), printed, false, &at(15_000));
        assert_eq!(launched(&e), [("c2", "4100", BackgroundKind::Task)]);

        let e = t.item_completed(&command("4100", 2_763, 42_645, "completed", 0), &at(42_646));
        assert_eq!(retracted(&e), [("c2", "4100")]);
        assert_eq!(launched(&e), [("c1", "4100", BackgroundKind::Task)]);
        assert_eq!(finished(&e), [("c1", BackgroundStatus::Completed)]);
        assert_eq!(
            work(&e).started_at,
            DateTime::from_timestamp_millis(T0 + 2_763)
        );
        assert!(t.may_launch("c2"), "the call holds nothing again");
    }

    /// Codex gives the end's time as the start when it has lost the start.
    /// With no duration either, when the process started is not known, and
    /// no call is given it.
    #[test]
    fn a_process_with_no_known_start_is_given_to_no_call() {
        let mut t = script(SCRIPT);
        let out = "Script completed\nWall time 1.2 seconds\nOutput:\n4100";
        t.result("c1", "exec", &json!(SCRIPT), out, false, &at(3_767));
        // A later script is running when the item is written.
        t.call("c2", "exec", &json!(SCRIPT), Some("r1"), &at(40_000));
        t.result("c2", "exec", &json!(SCRIPT), out, false, &at(41_300));
        let mut lost = command("4100", 2_763, 41_000, "completed", 0);
        lost["started_at_ms"] = lost["completed_at_ms"].clone();
        lost["item"].as_object_mut().unwrap().remove("duration");
        assert!(t.item_completed(&lost, &at(41_001)).is_empty());
        // It still ends work that is running under its id.
        let mut t = script("text(await tools.exec_command({cmd:\"make\"}));");
        t.result("c1", "exec", &json!("x"), RESULT_5001, false, &at(3_700));
        let mut lost = command("5001", 2_763, 41_000, "failed", 1);
        lost["started_at_ms"] = lost["completed_at_ms"].clone();
        lost["item"].as_object_mut().unwrap().remove("duration");
        assert_eq!(
            finished(&t.item_completed(&lost, &at(41_001))),
            [("c1", BackgroundStatus::Failed)]
        );
    }

    /// Codex gives a process's id to a new one once it has ended. Work
    /// whose end was never read (a launch read from printed text) is not
    /// ended by a later process of the same id.
    #[test]
    fn a_later_process_of_the_same_id_does_not_end_stale_work() {
        let source = "text(await tools.exec_command({cmd:\"make\"}));";
        let mut t = script(source);
        let e = t.result("c1", "exec", &json!(source), RESULT_5001, false, &at(3_700));
        assert_eq!(launched(&e), [("c1", "5001", BackgroundKind::Task)]);
        // A process started after that launch was read: another one, which
        // ran inside a later script.
        t.call("c2", "exec", &json!(SCRIPT), Some("r1"), &at(50_000));
        assert!(
            t.item_completed(
                &command("5001", 50_200, 50_300, "completed", 0),
                &at(50_300)
            )
            .is_empty()
        );
        // One that a later script left running is that script's.
        let out = "Script completed\nWall time 1.2 seconds\nOutput:\n";
        t.result("c2", "exec", &json!(SCRIPT), out, false, &at(51_200));
        t.call("c3", "exec", &json!(SCRIPT), Some("r1"), &at(60_000));
        t.result("c3", "exec", &json!(SCRIPT), out, false, &at(61_200));
        let e = t.item_completed(
            &command("5001", 60_300, 90_000, "completed", 0),
            &at(90_000),
        );
        assert_eq!(launched(&e), [("c3", "5001", BackgroundKind::Task)]);
        assert_eq!(finished(&e), [("c3", BackgroundStatus::Completed)]);
    }

    #[test]
    fn only_the_first_session_meta_says_what_the_rollout_keeps() {
        let running = "Wall time: 1.0000 seconds\nProcess running with session ID 7\nOutput:\n";
        let mut t = Tracker::default();
        t.session(&json!({"id": "this"}));
        // A fork's history copies its parent's lines, `session_meta` too.
        t.session(&json!({"id": "parent", "history_mode": "paginated"}));
        let input = json!({"cmd": "cargo watch"});
        t.call("c1", "exec_command", &input, None, AT);
        let e = t.result("c1", "exec_command", &input, running, false, AT);
        assert_eq!(work(&e).end_recording, EndRecording::Unknown);
    }

    /// However short Codex timed a script, it may have left a process
    /// running: a nested `exec_command` it did not await stores its
    /// process before the script's end aborts the call (the test
    /// `an_unawaited_command_outlives_a_script_shorter_than_its_least_yield`).
    /// So every script that names `exec_command` stays a call a process
    /// can be given to, and a process whose start it held is its work.
    #[test]
    fn a_script_of_any_length_may_have_left_a_process_running() {
        for wall in ["0.0", "0.2", "0.3", "1.2"] {
            let mut t = script(SCRIPT);
            let out = format!("Script completed\nWall time {wall} seconds\nOutput:\nok");
            t.result("c1", "exec", &json!(SCRIPT), &out, false, &at(3_000));
            assert!(t.may_launch("c1"), "{wall}");
        }
        let mut t = script(SCRIPT);
        let out = "Script completed\nWall time 0.2 seconds\nOutput:\n";
        t.result("c1", "exec", &json!(SCRIPT), out, false, &at(2_700));
        let e = t.item_completed(&command("4100", 2_600, 9_000, "completed", 0), &at(9_000));
        assert_eq!(launched(&e), [("c1", "4100", BackgroundKind::Task)]);
    }

    /// A limit, pinned: a script that yielded and is never waited on is
    /// still running as far as the rollout says, so it holds the start of
    /// every later process of its round, and a later script of that round
    /// that left one running is not given it.
    #[test]
    fn a_cell_never_waited_on_keeps_later_processes_of_its_round_unread() {
        let mut t = script(SCRIPT);
        let yielded = "Script running with cell ID 5\nWall time 6.5 seconds\nOutput:\n";
        t.result("c1", "exec", &json!(SCRIPT), yielded, false, &at(9_000));
        t.call("c2", "exec", &json!(SCRIPT), Some("r1"), &at(20_000));
        let out = "Script completed\nWall time 1.2 seconds\nOutput:\n4100";
        t.result("c2", "exec", &json!(SCRIPT), out, false, &at(21_200));
        assert!(
            t.item_completed(
                &command("4100", 20_300, 60_000, "completed", 0),
                &at(60_000)
            )
            .is_empty()
        );
    }

    #[test]
    fn a_v2_agent_launches_on_its_started_activity_and_ends_on_its_completion() {
        let mut t = Tracker::default();
        let started = json!({"type": "SubAgentActivity", "id": "call_s", "kind": "started", "agent_thread_id": "th-1", "agent_path": "/root/review"});
        let e = t.item_completed(&json!({"item": started}), AT);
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
        let e = t.item_completed(&json!({"item": done}), LATER);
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
            finished(&t.item_completed(&json!({"item": done}), LATER)),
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
            &json!({"item": {"type": "SubAgentActivity", "kind": "interrupted", "agent_path": "/root/a"}}),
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

    /// A launch read from a poll can be ended before its process's item
    /// comes: a top-level `write_stdin` reports the exit first. The item
    /// still shows the process started before the script was called, so
    /// the ended piece is taken back too, and the process goes to the
    /// script that held its start.
    #[test]
    fn a_false_launch_ended_by_write_stdin_is_still_taken_back() {
        let mut t = script(SCRIPT);
        let out = "Script completed\nWall time 1.2 seconds\nOutput:\n4100";
        t.result("c1", "exec", &json!(SCRIPT), out, false, &at(3_767));
        let poll = "const r = await tools.write_stdin({session_id:4100,chars:\"\"}); if (r.exit_code===0) await tools.exec_command({cmd:\"next\"}); text(r);";
        t.call("c2", "exec", &json!(poll), Some("r1"), &at(10_000));
        let printed = "Script completed\nWall time 5.0 seconds\nOutput:\n{\"chunk_id\":\"aa\",\"wall_time_seconds\":5.0,\"session_id\":4100,\"output\":\"\"}";
        let e = t.result("c2", "exec", &json!(poll), printed, false, &at(15_000));
        assert_eq!(launched(&e), [("c2", "4100", BackgroundKind::Task)]);
        let input = json!({"session_id": 4100, "chars": ""});
        t.call("w1", "write_stdin", &input, Some("r1"), &at(42_000));
        let exited =
            "Chunk ID: x\nWall time: 0.1000 seconds\nProcess exited with code 0\nOutput:\n";
        let e = t.result("w1", "write_stdin", &input, exited, false, &at(42_700));
        assert_eq!(finished(&e), [("c2", BackgroundStatus::Completed)]);
        let e = t.item_completed(&command("4100", 2_763, 42_645, "completed", 0), &at(42_746));
        assert_eq!(
            e.iter()
                .filter_map(|e| match e {
                    Effect::Retract { call, id, ended } =>
                        Some((call.as_str(), id.as_str(), *ended)),
                    _ => None,
                })
                .collect::<Vec<_>>(),
            [("c2", "4100", true)],
            "the ended piece is taken back"
        );
        assert_eq!(launched(&e), [("c1", "4100", BackgroundKind::Task)]);
        assert_eq!(finished(&e), [("c1", BackgroundStatus::Completed)]);
        assert!(t.may_launch("c2"), "the call holds nothing again");
        // Read once: the item again changes nothing, and the same process
        // under another item id takes back nothing more: the call holds
        // no piece of it now.
        let e = t.item_completed(&command("4100", 2_763, 42_645, "completed", 0), &at(42_800));
        assert!(e.is_empty(), "{e:?}");
        let mut again = command("4100", 2_763, 42_645, "completed", 0);
        again["item"]["id"] = json!("exec-again");
        let e = t.item_completed(&again, &at(42_900));
        assert!(retracted(&e).is_empty(), "{e:?}");
    }

    /// A piece of the same id whose launch was read after the process
    /// ended is another process's, which Codex gave the id to next: an
    /// item written late does not take it back.
    #[test]
    fn an_ended_piece_read_after_the_process_ended_is_not_taken_back() {
        let mut t = script(SCRIPT);
        let out = "Script completed\nWall time 1.2 seconds\nOutput:\n4100";
        t.result("c1", "exec", &json!(SCRIPT), out, false, &at(3_767));
        let input = json!({"session_id": 4100, "chars": ""});
        let exited = "Wall time: 0.1000 seconds\nProcess exited with code 0\nOutput:\n";
        // The process exits at 42.6 s; a later script prints the result
        // of a new process under its id, which a poll reports ended.
        let next = "text(await tools.exec_command({cmd:\"make\"}));";
        t.call("c3", "exec", &json!(next), Some("r1"), &at(50_000));
        let printed = "Script completed\nWall time 1.0 seconds\nOutput:\n{\"chunk_id\":\"aa\",\"wall_time_seconds\":1.0,\"session_id\":4100,\"output\":\"\"}";
        let e = t.result("c3", "exec", &json!(next), printed, false, &at(51_000));
        assert_eq!(launched(&e), [("c3", "4100", BackgroundKind::Task)]);
        t.call("w1", "write_stdin", &input, Some("r1"), &at(60_000));
        let e = t.result("w1", "write_stdin", &input, exited, false, &at(60_100));
        assert_eq!(finished(&e), [("c3", BackgroundStatus::Completed)]);
        // The first process's item, written late.
        let e = t.item_completed(&command("4100", 2_763, 42_645, "completed", 0), &at(61_000));
        assert!(retracted(&e).is_empty(), "{e:?}");
        assert_eq!(launched(&e), [("c1", "4100", BackgroundKind::Task)]);
    }

    /// An ended piece is taken back only where the item shows it was
    /// never the call's: a script called before the process started, or
    /// a launch read after the process ended, keeps its piece.
    #[test]
    fn an_ended_piece_is_taken_back_only_when_its_script_came_after_the_start() {
        let source = "text(await tools.exec_command({cmd:\"make\"}));";
        let mut t = script(source);
        let e = t.result("c1", "exec", &json!(source), RESULT_5001, false, &at(3_700));
        assert_eq!(launched(&e), [("c1", "5001", BackgroundKind::Task)]);
        let input = json!({"session_id": 5001, "chars": ""});
        let exited = "Wall time: 0.1000 seconds\nProcess exited with code 0\nOutput:\n";
        t.call("w1", "write_stdin", &input, Some("r1"), &at(9_000));
        t.result("w1", "write_stdin", &input, exited, false, &at(9_100));
        // Its own process: started inside the script, after its call.
        let e = t.item_completed(&command("5001", 2_600, 9_050, "completed", 0), &at(9_150));
        assert!(retracted(&e).is_empty() && launched(&e).is_empty(), "{e:?}");
    }

    /// A taking back names one piece of work by its id: another piece of
    /// the call, under another id, stays whether it runs or has ended.
    #[test]
    fn a_taking_back_removes_only_the_piece_of_its_id() {
        let mut t = script(SCRIPT);
        let out = "Script completed\nWall time 1.2 seconds\nOutput:\n4100";
        t.result("c1", "exec", &json!(SCRIPT), out, false, &at(3_767));
        let poll = "await tools.exec_command({cmd:\"next\"}); text(await tools.write_stdin({session_id:4100,chars:\"\"}));";
        t.call("c2", "exec", &json!(poll), Some("r1"), &at(10_000));
        let printed = "Script completed\nWall time 5.0 seconds\nOutput:\n{\"chunk_id\":\"aa\",\"wall_time_seconds\":5.0,\"session_id\":4100,\"output\":\"\"}";
        t.result("c2", "exec", &json!(poll), printed, false, &at(15_000));
        let e = t.item_completed(
            &command("4200", 10_100, 20_000, "completed", 0),
            &at(20_000),
        );
        assert_eq!(launched(&e), [("c2", "4200", BackgroundKind::Task)]);
        let e = t.item_completed(&command("4100", 2_763, 42_645, "completed", 0), &at(42_646));
        assert_eq!(retracted(&e), [("c2", "4100")]);
        // The tracker still knows c2 holds 4200: a second item for it is
        // the same process, not a new piece.
        let mut again = command("4200", 10_100, 20_000, "completed", 0);
        again["item"]["id"] = json!("exec-other");
        assert!(t.item_completed(&again, &at(43_000)).is_empty());
    }

    /// A top-level command's own item is no script's process, even when
    /// a script held its start: the item's id is the command's call id.
    #[test]
    fn a_top_level_command_s_item_is_never_given_to_a_script() {
        let mut t = script(SCRIPT);
        t.call(
            "x1",
            "exec_command",
            &json!({"cmd": "ls"}),
            Some("r1"),
            &at(2_600),
        );
        let out = "Script completed\nWall time 1.2 seconds\nOutput:\n";
        t.result("c1", "exec", &json!(SCRIPT), out, false, &at(3_700));
        let mut own = command("4300", 2_700, 9_000, "completed", 0);
        own["item"]["id"] = json!("x1");
        assert!(t.item_completed(&own, &at(9_000)).is_empty());
    }

    /// From the Codex source (`rust-v0.164.0`): when a script finishes,
    /// the nested calls it did not await are aborted, but a nested
    /// `exec_command` stores its process and starts its exit watcher
    /// before it waits out its yield, and the abort kills nothing. So a
    /// script timed at 0.0 s can leave a process running, and its item
    /// is that script's.
    #[test]
    fn an_unawaited_command_outlives_a_script_shorter_than_its_least_yield() {
        let source = "tools.exec_command({cmd:\"npm run dev\"}); text(\"started\");";
        let mut t = script(source);
        let out = "Script completed\nWall time 0.0 seconds\nOutput:\nstarted";
        t.result("c1", "exec", &json!(source), out, false, &at(2_540));
        assert!(t.may_launch("c1"));
        let e = t.item_completed(&command("4100", 2_520, 90_000, "completed", 0), &at(90_000));
        assert_eq!(launched(&e), [("c1", "4100", BackgroundKind::Task)]);
        assert_eq!(finished(&e), [("c1", BackgroundStatus::Completed)]);
    }
}
