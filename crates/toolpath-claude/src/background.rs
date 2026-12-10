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
//! News of the work arrives later as `<task-notification>` blocks naming
//! the `<task-id>`. Claude Code writes one as a user entry when the agent
//! was idle, and as a `queued_command` attachment entry when it was busy.
//! Both carry `origin.kind: "task-notification"`.
//!
//! Only the head of a block is read: its tags up to its `<result>`. The
//! result is the work's own words and can quote any tag, or a whole
//! block, so a block with a result runs to the last closing tag of the
//! entry's text and nothing is looked for inside it or after it ([`heads`];
//! Claude Code joins several notifications into one entry only when none
//! has a result). Within a head only a tag at its own level counts: a
//! `<status>` inside the text of an `<event>` or a `<summary>` is text
//! ([`tags`]). A block is one of three things:
//!
//! - **An end**: it has a `<status>` (`completed`, `failed`, `killed`,
//!   `stopped`) and is neither of the reports below; or it has none and
//!   its `<event>` is `[Monitor expired …]`. A successful `TaskStop` (or
//!   the older `KillShell`, not seen in the transcripts sampled) also ends
//!   the task it names, whether or not a notification follows.
//! - **A waiting report** ([`BackgroundReportKind::Waiting`]): a subagent
//!   stopped with background work of its own still running. Claude Code
//!   writes it with `<status>completed</status>` like an end, and the end
//!   comes later under the same task id. Nothing structured tells the two
//!   apart (the entry's `resultEndsInWaitingNote: true` is on a quarter of
//!   them, and on one end), so the words do, the narrowest that were on
//!   all 1474 sampled: a `<note>` that opens [`WAITING_NOTE`]. A
//!   `<summary>` that closes [`WAITING_SUMMARY`], on 1473 of them, is read
//!   the same for a block with no such note. Both only with the status
//!   `completed`, the only one such a block had.
//! - **An event report** ([`BackgroundReportKind::Event`]): a monitor's
//!   event, a block with no `<status>` whose `<event>` is anything but the
//!   expiry, the report's summary the event's first line; and an end the
//!   harness takes back in the same breath, a `completed` block whose
//!   `<note>` says messages arrived too late for the result and
//!   [`RESUMING_NOTE`] (10 sampled, every one followed by another
//!   notification of the task).
//!
//! A report is recorded on the run ([`BackgroundWork::report`]: the last
//! one and a count) and leaves it running. In 356 sampled subagent tasks
//! that waited, as many as 37 waiting reports came before the end, and 40
//! had no end by the last line: such a run stays waiting.
//!
//! Which run a block is news of ([`Run`]): it usually names the
//! `<tool-use-id>` of the call that started the run (the `Agent` call, or
//! the `SendMessage` that resumed it), and a run's news can be written
//! after the next run's launch, so the call decides. Where notifications
//! name calls, only a run's first does: what follows a waiting report
//! names the task alone, the end too. So news naming only the task is
//! for ([`Tracker::of_task`]), of the runs begun when the news was
//! recorded:
//!
//! 1. the latest run of the task still running that has reported; else
//! 2. the latest run a resume ended **if news of that run named its
//!    call** (so it has reported): its news was queued past the resume,
//!    and the resumed run's first will name its own call; else
//! 3. the run still running that started first (a background command, a
//!    monitor's first event, a subagent no news of which named a call);
//!    else
//! 4. the latest run a resume ended, whatever its news said.
//!
//! A run has begun when the call that started it was made: news recorded
//! before that is an earlier run's. A notification Claude Code queued
//! while the agent was busy carries the time it was queued, and can be
//! written after a resume that was called later than that: such news
//! passes over the resumed run, which has not begun, and so reaches rule
//! 4 when nothing else has begun (2 sampled transcripts; before this rule
//! the queued end of a run that never reported ended the resumed run,
//! which was running, and the resumed run's own end, naming its call,
//! was then ignored).
//!
//! The condition in 2 is the evidence that this transcript's
//! notifications name calls at all. Older Claude Code names none, so
//! there a resumed run's first news names only the task too, and without
//! the condition it would all land on the first run that had reported,
//! leaving the resumed run running for ever. Of 43 sampled cases where a
//! run a resume ended was preferred to a running one, 41 were that run's
//! queued news and 2 were this; with the condition the 41 stand and the 2
//! go to the running run.
//!
//! One block can name several tasks: resuming a conversation, Claude Code
//! writes one `stopped` block for the commands its earlier process left
//! behind, with a `<task-id>` for each of up to twenty and a last one,
//! `__orphan_summary__:shell`, that is a marker and no task. It ends
//! every task it names (5 sampled). The summary says how many more there
//! were; nothing names them, and they read as running.
//!
//! Claude Code resumes only a subagent that has stopped, so a resume
//! ends every earlier run of that agent still open here, a waiting one
//! too, as [`BackgroundStatus::Ended`]: some runs' ends are never
//! written, or are queued past the resume. Later news of such a run (it
//! names the run's call, or the task alone when the run had reported)
//! says how it ended, until a later run of the same work has finished: by
//! then a queued end would have been written, and `Ended` is final. An
//! end naming a call the transcript never shows (one sampled resumed
//! run's end does) is read as one naming the task alone.
//!
//! Not read:
//!
//! - A subagent the person resumes from its transcript view. Its
//!   notification says so with no status, no event and no call, and no
//!   call starts the run, so there is nothing to record it on; its end,
//!   when it comes, ends nothing.
//! - A second notification in an entry after one that has a `<result>`:
//!   it cannot be told from a block the result quotes. None was sampled.
//! - A monitor's event after its end (2 sampled monitors wrote events
//!   after their expiry): the end stands.
//! - The last line a monitor's end carries in its own `<event>`
//!   (`Monitor "…" stream ended`): part of the end, not a report.
//!
//! [`Tracker`] folds these into [`ToolInvocation::background`] in file
//! order. A whole read and the watcher run the same fold, so a watcher's
//! updates (a report sends one, as an end does) come to what a whole
//! read of the same lines shows.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde_json::Value;
use toolpath_convo::{
    BackgroundFinish, BackgroundKind, BackgroundReport, BackgroundReportKind, BackgroundStatus,
    BackgroundWork, EndRecording, ToolInvocation,
};

use crate::types::ConversationEntry;

/// The most of a label taken from a call's input, and of a report's
/// summary taken from a monitor's event.
const LABEL_CHARS: usize = 120;

/// How the `<note>` of a waiting report opens: the subagent stopped with
/// background work of its own still running, and the result is interim.
const WAITING_NOTE: &str = "This agent stopped with background work of its own still running";

/// How the `<summary>` of a waiting report closes, after the agent's
/// quoted name.
const WAITING_SUMMARY: &str = "\" is waiting on its own background work";

/// What the `<note>` of an end says when the harness is resuming the
/// agent itself, with messages that came too late for the result: the
/// run goes on, and notifies again.
const RESUMING_NOTE: &str = "The agent is being resumed with them and will notify again";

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
    /// News (ends and reports) read before the launch it is news of,
    /// oldest first. A launch is a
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
    /// The runs, running or refinable, some news of which named their
    /// call: evidence that this transcript's notifications name calls,
    /// and so that news naming only the task is not a run's first. A run
    /// leaves when it becomes final.
    named: std::collections::HashSet<String>,
}

/// News read before any run it could be news of, numbered in the order
/// such news was held: the calls in [`Tracker::awaited`] numbered at most
/// `since` are the ones that could still be the launch it is for.
#[derive(Debug)]
struct Early {
    end: End,
    since: usize,
}

/// News of a run the transcript recorded: its end, or a report that
/// leaves it running.
#[derive(Debug, Clone, PartialEq)]
struct End {
    run: Run,
    what: What,
}

/// What a piece of news says of its run.
#[derive(Debug, Clone, PartialEq)]
enum What {
    /// The run ended.
    Finish(BackgroundFinish),
    /// The run said something and goes on (or waits).
    Report(BackgroundReport),
}

impl End {
    /// When the transcript recorded it.
    fn at(&self) -> Option<DateTime<Utc>> {
        match &self.what {
            What::Finish(finish) => finish.at,
            What::Report(report) => report.at,
        }
    }
}

/// Which run a piece of news is news of.
///
/// The same work can run more than once (a subagent resumed), and a run's
/// news can be written after the next run's launch, when it was queued.
/// A notification names the call that started its run, when it names
/// one; one that names only the task is for the run [`Tracker::of_task`]
/// picks. A stop stops what runs now: the run started last.
#[derive(Debug, Clone, PartialEq)]
enum Run {
    /// The run the call `call` started. `task` is the work's id, for a
    /// call the transcript never shows (a run started from somewhere the
    /// transcript does not record): that news is read as naming the
    /// task alone.
    Call { call: String, task: Option<String> },
    /// The run of this task that news naming only the task is for
    /// ([`Tracker::of_task`]): of the runs begun when the news was
    /// recorded, the latest that has reported, else the earliest still
    /// running, else the latest a resume ended.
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
        if !call.background.is_empty() {
            // Read already: a result is read once, and a receipt names
            // one task, so a call starts one piece of work.
            return Vec::new();
        }
        if let Some(task) = stopped(call, structured) {
            return self.end(
                calls,
                End {
                    run: Run::Newest(task),
                    what: What::Finish(
                        BackgroundFinish::new(BackgroundStatus::Stopped).with_at(at),
                    ),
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
                    && let Some(work) = earlier_call.background_work_mut(&id)
                {
                    work.finished =
                        Some(BackgroundFinish::new(BackgroundStatus::Ended).with_at(at));
                    calls.touched(&earlier);
                    self.refinable.entry(id.clone()).or_default().push(earlier);
                }
            }
        }
        // News written between the call and its receipt is this run's;
        // news written before the call is an earlier run's. Its reports
        // are this run's up to its end, when that was written early too.
        let mut reports = Vec::new();
        let mut finished = None;
        let mut named = false;
        let mut k = 0;
        while k < self.early.len() && finished.is_none() {
            let end = &self.early[k].end;
            named |= matches!(&end.run, Run::Call { call, .. } if call == call_id);
            let this_run = match &end.run {
                Run::Call { call, .. } => call == call_id,
                Run::Oldest(task) | Run::Newest(task) => {
                    *task == id
                        && match (end.at(), called_at) {
                            (Some(written), Some(called)) => written >= called,
                            _ => true,
                        }
                }
            };
            if !this_run {
                k += 1;
                continue;
            }
            match self.early.remove(k).end.what {
                What::Finish(finish) => finished = Some(finish),
                What::Report(report) => reports.push(report),
            }
        }
        if finished.is_none() {
            self.running
                .entry(id.clone())
                .or_default()
                .push(call_id.to_string());
            // News naming this call that is not its end is a report,
            // recorded below: a named run has reported.
            if named {
                self.named.insert(call_id.to_string());
            }
        }
        let Some((call, _)) = calls.call_mut(call_id) else {
            return Vec::new();
        };
        let mut work = BackgroundWork::new(id, kind)
            .with_label(label)
            .with_started_at(at)
            // Claude Code's task notifier writes every end: a subagent's,
            // a background command's, a monitor's expiry.
            .with_end_recording(EndRecording::Recorded);
        for report in reports {
            work.report(report);
        }
        call.background.push(work.with_finished(finished));
        calls.touched(call_id);
        Vec::new()
    }

    /// Read the news `entry` records, if it is a task notification: ends
    /// and reports. Returns the calls whose runs they made final, as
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

    /// The run of `task` that news naming only the task, recorded at
    /// `at`, is for.
    ///
    /// Where notifications name calls, only a run's first does: later
    /// news of it (what follows a waiting report, the end too) names the
    /// task alone. So such news is for the latest run of the task that
    /// has reported. That can be a run a resume ended: its news may be
    /// queued past the resume, and the resumed run's first will name its
    /// own call. But only when that run's own news named its call, which
    /// is the evidence that this transcript's notifications do. Where
    /// none ever names a call (older Claude Code), the resumed run's
    /// first names none either, and the news is the running run's.
    ///
    /// News recorded before the call that started a run is not that
    /// run's: a queued notification carries the time it was queued,
    /// which can be before a resume written ahead of it. Such a run is
    /// passed over by every rule.
    ///
    /// So, of the runs begun by `at`: the latest still running that has
    /// reported; else the latest a resume ended after news of it named
    /// its call (such a run has reported: news that names a call is
    /// recorded on it); else the earliest still running (a background
    /// command, a monitor's first event, a subagent no news of which
    /// named a call); else the latest a resume ended, whatever its news
    /// said (every running run began after the news was recorded, so the
    /// news is an earlier run's, queued).
    fn of_task(
        &self,
        calls: &mut impl Calls,
        task: &str,
        at: Option<DateTime<Utc>>,
    ) -> Option<String> {
        // Each run with whether it had begun by `at` and has reported.
        let mut facts = |runs: Option<&Vec<String>>| -> Vec<(String, bool, bool)> {
            runs.map(Vec::as_slice)
                .unwrap_or_default()
                .iter()
                .map(|id| {
                    let (begun, reported) = calls
                        .call_mut(id)
                        .map(|(call, called)| {
                            let begun = at.zip(called).is_none_or(|(at, called)| at >= called);
                            let reported =
                                call.background_work(task).is_some_and(|w| w.reports > 0);
                            (begun, reported)
                        })
                        .unwrap_or((true, false));
                    (id.clone(), begun, reported)
                })
                .collect()
        };
        let running = facts(self.running.get(task));
        let ended = facts(self.refinable.get(task));
        // Latest first: a resume ends every run before the one it starts,
        // so every running run is later than every run a resume ended.
        running
            .iter()
            .rev()
            .find(|(_, begun, reported)| *begun && *reported)
            .or_else(|| {
                ended
                    .iter()
                    .rev()
                    .find(|(id, begun, _)| *begun && self.named.contains(id))
            })
            .or_else(|| running.iter().find(|(_, begun, _)| *begun))
            .or_else(|| ended.iter().rev().find(|(_, begun, _)| *begun))
            .map(|(id, _, _)| id.clone())
    }

    /// Record the news `end` on the run it names, or hold it for a launch
    /// not read yet. An end ends the run; a report is recorded on it and
    /// leaves it as it was. News of a run already ended (the news
    /// repeated, a monitor's event after its expiry) changes nothing,
    /// except for a run known only to have ended
    /// ([`BackgroundStatus::Ended`]): an end says how, a report is still
    /// recorded as what the run last said. Returns the calls whose runs
    /// became final.
    fn end(&mut self, calls: &mut impl Calls, end: End) -> Vec<String> {
        let (seen, refinable) = match &end.run {
            Run::Call { call, .. } => (calls.seen(call), self.is_refinable(call)),
            _ => (false, false),
        };
        let by_call = matches!(end.run, Run::Call { .. });
        let named_task = match &end.run {
            Run::Call { task, .. } => task.clone(),
            Run::Oldest(task) | Run::Newest(task) => Some(task.clone()),
        };
        let call_id = match &end.run {
            Run::Call {
                call: call_id,
                task,
            } => match calls.call_mut(call_id) {
                Some((call, _)) => match run(call, task.as_deref()) {
                    // Launched, and running; or ended, how not known yet.
                    Some(work) if work.finished.is_none() || refinable => Some(call_id.clone()),
                    // Its result not read yet: the news came first.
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
                                what: end.what,
                            },
                        );
                    }
                    None => return Vec::new(),
                },
            },
            Run::Oldest(task) => self.of_task(calls, task, end.at()),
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
        let Some(work) = run_mut(call, named_task.as_deref()) else {
            return Vec::new();
        };
        let finish = match end.what {
            What::Report(report) => {
                // The run goes on, or (ended by a resume) stays ended.
                work.report(report);
                calls.touched(&call_id);
                if by_call {
                    self.named.insert(call_id);
                }
                return Vec::new();
            }
            What::Finish(finish) => finish,
        };
        let refined = work.finished.is_some();
        work.finished = Some(finish);
        let task = work.id.clone();
        calls.touched(&call_id);
        self.named.remove(&call_id);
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
        let made_final = self.refinable.remove(&task).unwrap_or_default();
        for call in &made_final {
            self.named.remove(call);
        }
        made_final
    }

    /// Whether the call `id`'s run ended by a resume can still learn how.
    pub(crate) fn is_refinable(&self, id: &str) -> bool {
        self.refinable
            .values()
            .any(|calls| calls.iter().any(|c| c == id))
    }
}

/// The run the call `call` started, for news that names the call, the
/// task (`task`), or both.
///
/// A piece of work is named by its call and its id together. News that
/// names a task is for the call's work under that id. News that names
/// only the call, or a task id the call's work does not go by, is for
/// the run the call started, and a Claude Code call starts at most one:
/// its receipt names one task (see [`launch`]).
fn run<'a>(call: &'a ToolInvocation, task: Option<&str>) -> Option<&'a BackgroundWork> {
    task.and_then(|task| call.background_work(task))
        .or(call.background.last())
}

/// [`run`], to change it.
fn run_mut<'a>(call: &'a mut ToolInvocation, task: Option<&str>) -> Option<&'a mut BackgroundWork> {
    match task {
        Some(task) if call.background_work(task).is_some() => call.background_work_mut(task),
        _ => call.background.last_mut(),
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

/// The news a task-notification entry records: a user entry, or a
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

const CLOSE: &str = "</task-notification>";

/// The head of each `<task-notification>` block in `text`: what is
/// between its opening tag and its `<result>`, or its closing tag when
/// it has no result.
///
/// A result is the work's own words and can quote anything, a whole
/// notification block too, so a block with a result runs to the last
/// closing tag in `text` and nothing after its `<result>` is read: no
/// block is looked for inside it or after it. (Claude Code joins several
/// notifications into one entry only when none has a result: 31 such
/// entries sampled, of 2 to 8 blocks.)
fn heads(text: &str) -> Vec<&str> {
    let mut heads = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find(BLOCK) {
        let body = &rest[open + BLOCK.len()..];
        let Some(close) = body.find(CLOSE) else {
            break;
        };
        match body.find("<result>") {
            Some(result) if result < close => {
                heads.push(&body[..result]);
                break;
            }
            _ => {
                heads.push(&body[..close]);
                rest = &body[close + CLOSE.len()..];
            }
        }
    }
    heads
}

/// The tags of a block's head, in order, each with its trimmed text.
///
/// Only a tag at the head's own level is one: the text of a tag is not
/// searched, so a `<status>` a monitor's event quotes, or a command a
/// summary names, is text. A tag's text ends at its first closing tag,
/// but an `<event>`'s, which is the last thing in a head and whatever
/// the monitored command printed, ends at the last.
fn tags(head: &str) -> Vec<(&str, &str)> {
    let mut tags = Vec::new();
    let mut rest = head;
    while let Some(open) = rest.find('<') {
        let after = &rest[open + 1..];
        let Some(name_len) = after.find('>') else {
            break;
        };
        let name = &after[..name_len];
        let body = &after[name_len + 1..];
        let is_name = !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        let close = format!("</{name}>");
        let end = if !is_name {
            None
        } else if name == "event" {
            body.rfind(&close)
        } else {
            body.find(&close)
        };
        match end {
            Some(end) => {
                tags.push((name, body[..end].trim()));
                rest = &body[end + close.len()..];
            }
            // Not a tag, or one never closed: text.
            None => rest = after,
        }
    }
    tags
}

/// How a task id opens when it is no task: a marker Claude Code puts in
/// the summary it writes, on resuming a conversation, of the work its
/// earlier process left behind.
const MARKER_TASK: &str = "__orphan_summary";

/// An [`End`] for each run a `<task-notification>` block in `text`
/// records an end or a report of. A block names one task, but for the
/// summary of the work an earlier process left behind, which names up to
/// twenty (and says how many more there were, which nothing names): it
/// ends every one it names.
fn ends(text: &str, at: Option<DateTime<Utc>>) -> Vec<End> {
    heads(text)
        .into_iter()
        .flat_map(|head| block_ends(head, at))
        .collect()
}

/// The [`End`]s the block with the head `head` records.
fn block_ends(head: &str, at: Option<DateTime<Utc>>) -> Vec<End> {
    let tags = tags(head);
    let tag = |name: &str| {
        tags.iter()
            .find(|(n, text)| *n == name && !text.is_empty())
            .map(|(_, text)| text.to_string())
    };
    let summary = tag("summary");
    let event = tag("event");
    let finish = |status| {
        What::Finish(
            BackgroundFinish::new(status)
                .with_at(at)
                .with_summary(summary.clone()),
        )
    };
    let report = |kind, summary| {
        What::Report(
            BackgroundReport::new(kind)
                .with_at(at)
                .with_summary(summary),
        )
    };
    let what = match tag("status").as_deref() {
        Some("completed") => {
            let note = tag("note").unwrap_or_default();
            if note.starts_with(WAITING_NOTE)
                || summary
                    .as_deref()
                    .is_some_and(|s| s.ends_with(WAITING_SUMMARY))
            {
                report(BackgroundReportKind::Waiting, summary.clone())
            } else if note.contains(RESUMING_NOTE) {
                report(BackgroundReportKind::Event, summary.clone())
            } else {
                finish(BackgroundStatus::Completed)
            }
        }
        Some("failed") => finish(BackgroundStatus::Failed),
        Some("killed" | "stopped") => finish(BackgroundStatus::Stopped),
        Some(other) => finish(BackgroundStatus::Other(other.to_string())),
        None => match event.as_deref() {
            Some(event) if event.starts_with("[Monitor expired") => {
                finish(BackgroundStatus::Expired)
            }
            // What a monitor saw: it watches on.
            Some(event) => report(BackgroundReportKind::Event, label(Some(event))),
            // A word that the work runs again: not read.
            None => return Vec::new(),
        },
    };
    let tasks: Vec<String> = tags
        .iter()
        .filter(|(name, id)| *name == "task-id" && !id.is_empty() && !id.starts_with(MARKER_TASK))
        .map(|(_, id)| id.to_string())
        .collect();
    match tag("tool-use-id") {
        Some(call) => vec![End {
            run: Run::Call {
                call,
                task: tasks.into_iter().next(),
            },
            what,
        }],
        None => tasks
            .into_iter()
            .map(|task| End {
                run: Run::Oldest(task),
                what: what.clone(),
            })
            .collect(),
    }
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
        ToolInvocation::new("c1", name, input).with_result(ToolResult::new(result))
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

    /// What a block says, flattened for comparing.
    #[derive(Debug, PartialEq)]
    enum Said {
        Ended(BackgroundStatus, Option<String>),
        Reported(BackgroundReportKind, Option<String>),
    }

    fn said(text: &str) -> Vec<(Run, Said)> {
        ends(text, None)
            .into_iter()
            .map(|e| {
                let said = match e.what {
                    What::Finish(f) => Said::Ended(f.status, f.summary),
                    What::Report(r) => Said::Reported(r.kind, r.summary),
                };
                (e.run, said)
            })
            .collect()
    }

    #[test]
    fn a_status_or_an_expiry_is_an_end_and_any_other_event_a_report() {
        let text = "<task-notification>\n<task-id>t1</task-id>\n<status>killed</status>\n</task-notification>\
            <task-notification><task-id>t2</task-id><tool-use-id>c2</tool-use-id><status>exploded</status><summary> it blew up </summary></task-notification>\
            <task-notification><task-id>t3</task-id><summary>Monitor event: \"the build\"</summary><event>build passed\nin 4s</event></task-notification>\
            <task-notification><task-id>t4</task-id><event>[Monitor expired after 30m with no events delivered.]</event></task-notification>\
            <task-notification><task-id>t5</task-id><summary>Agent was resumed by the user</summary></task-notification>\
            <task-notification><status>completed</status></task-notification>";
        assert_eq!(
            said(text),
            [
                (
                    Run::Oldest("t1".into()),
                    Said::Ended(BackgroundStatus::Stopped, None)
                ),
                (
                    Run::Call {
                        call: "c2".into(),
                        task: Some("t2".into())
                    },
                    Said::Ended(
                        BackgroundStatus::Other("exploded".into()),
                        Some("it blew up".into())
                    )
                ),
                // A monitor's event: its first line, not the monitor's name.
                (
                    Run::Oldest("t3".into()),
                    Said::Reported(BackgroundReportKind::Event, Some("build passed".into()))
                ),
                (
                    Run::Oldest("t4".into()),
                    Said::Ended(BackgroundStatus::Expired, None)
                ),
            ]
        );
    }

    #[test]
    fn a_block_s_result_is_opaque_and_only_its_own_tags_are_read() {
        // Joined notifications, none with a result: each is read.
        let joined = "<task-notification>\n<task-id>t1</task-id>\n<status>completed</status>\n</task-notification>\n<task-notification>\n<task-id>t2</task-id>\n<status>failed</status>\n</task-notification>";
        assert_eq!(heads(joined).len(), 2);
        assert_eq!(said(joined).len(), 2);

        // A result that quotes a whole block, closing tag and all, and
        // tags after it: one block, read up to its result.
        let quoting = "<task-notification>\n<task-id>t1</task-id>\n<status>completed</status>\n<result>like <task-notification><task-id>t9</task-id><status>failed</status></task-notification> so</result>\n<usage><status>killed</status></usage>\n</task-notification>";
        assert_eq!(
            heads(quoting),
            ["\n<task-id>t1</task-id>\n<status>completed</status>\n"]
        );
        assert_eq!(
            said(quoting),
            [(
                Run::Oldest("t1".into()),
                Said::Ended(BackgroundStatus::Completed, None)
            )]
        );
        // A block never closed is not one.
        assert!(
            heads("<task-notification><task-id>t1</task-id><status>failed</status>").is_empty()
        );

        // Tags at the head's own level only: an event's text, to its last
        // closing tag, and a summary's are text.
        let head = "<task-id>m1</task-id>\n<summary>Monitor event: \"grep <status>x</status>\"</summary>\n<event>saw <status>failed</status> and </event> and <task-id>zz</task-id></event>";
        assert_eq!(
            tags(head),
            [
                ("task-id", "m1"),
                ("summary", "Monitor event: \"grep <status>x</status>\""),
                (
                    "event",
                    "saw <status>failed</status> and </event> and <task-id>zz</task-id>"
                ),
            ]
        );
        assert_eq!(
            said(&format!("<task-notification>{head}</task-notification>")),
            [(
                Run::Oldest("m1".into()),
                Said::Reported(
                    BackgroundReportKind::Event,
                    Some(
                        "saw <status>failed</status> and </event> and <task-id>zz</task-id>".into()
                    )
                )
            )]
        );
        // Text that only looks like a tag.
        assert_eq!(
            tags("a < b > c <task-id>t1</task-id> <open> <status>failed</status>"),
            [("task-id", "t1"), ("status", "failed")]
        );
    }

    /// The edges of a head: a result's quotes are never looked into, a
    /// result of a later block does not cut an earlier one, a `<` that
    /// opens no name is text, and an empty tag says nothing.
    #[test]
    fn a_head_ends_at_its_own_result_and_reads_only_named_tags_with_text() {
        // A result quoting two blocks: nothing after it is read, the
        // second quoted block neither.
        let two = "<task-notification><task-id>t1</task-id><status>completed</status><result>a <task-notification><task-id>t2</task-id><status>failed</status></task-notification> b <task-notification><task-id>t3</task-id><status>killed</status></task-notification></result></task-notification>";
        assert_eq!(
            said(two),
            [(
                Run::Oldest("t1".into()),
                Said::Ended(BackgroundStatus::Completed, None)
            )]
        );
        // A block with no result, then one with a result: the first ends
        // at its own closing tag, not at the second's result.
        let mixed = "<task-notification><task-id>t1</task-id><status>killed</status></task-notification><task-notification><task-id>t2</task-id><status>completed</status><result>x</result></task-notification>";
        assert_eq!(
            said(mixed),
            [
                (
                    Run::Oldest("t1".into()),
                    Said::Ended(BackgroundStatus::Stopped, None)
                ),
                (
                    Run::Oldest("t2".into()),
                    Said::Ended(BackgroundStatus::Completed, None)
                ),
            ]
        );
        // A `<` that opens no name is text, even with a "closing tag" to
        // match: the tags after it are the head's.
        assert_eq!(
            tags("<x y><status>failed</status></x y><task-id>t1</task-id>"),
            [("status", "failed"), ("task-id", "t1")]
        );
        // An empty call id names no call: the news is for the task.
        let empty = "<task-notification><task-id>t1</task-id><tool-use-id></tool-use-id><status>failed</status></task-notification>";
        assert_eq!(
            said(empty),
            [(
                Run::Oldest("t1".into()),
                Said::Ended(BackgroundStatus::Failed, None)
            )]
        );
    }

    #[test]
    fn a_block_naming_several_tasks_ends_each_but_the_marker() {
        let text = "<task-notification>\n<task-id>b1</task-id>\n<task-id>b2</task-id>\n<task-id>__orphan_summary__:shell</task-id>\n<status>stopped</status>\n<summary>2 background shell command tasks didn't finish before the previous session ended. Task ids: b1, b2.</summary>\n</task-notification>";
        let got = said(text);
        let runs: Vec<&Run> = got.iter().map(|(run, _)| run).collect();
        assert_eq!(runs, [&Run::Oldest("b1".into()), &Run::Oldest("b2".into())]);
        assert!(
            got.iter()
                .all(|(_, said)| matches!(said, Said::Ended(BackgroundStatus::Stopped, Some(_))))
        );
        // Only the marker: nothing to end.
        assert!(
            said("<task-notification><task-id>__orphan_summary__:shell</task-id><status>stopped</status></task-notification>")
                .is_empty()
        );
    }

    const WAITING: &str = "This agent stopped with background work of its own still running. It may resume on its own when that work completes or reports, and the same task-id notifies again if it does; the result below may be interim.";
    const FINISHED: &str = "A task-notification fires each time this agent stops with no live background children of its own. The user can send it another message and resume it, so the same task-id may notify more than once.";
    const LATE: &str = "One or more messages sent to this agent arrived after this run's last step, too late for the result below. The agent is being resumed with them and will notify again. Wait for that notification before resending.";

    fn block(inner: &str) -> String {
        format!("<task-notification>\n<task-id>a1</task-id>\n{inner}\n</task-notification>")
    }

    #[test]
    fn a_completed_block_that_says_the_agent_waits_or_is_resumed_is_a_report() {
        let waiting = Said::Reported(
            BackgroundReportKind::Waiting,
            Some("Agent \"nap\" is waiting on its own background work".into()),
        );
        let summary = "<summary>Agent \"nap\" is waiting on its own background work</summary>";
        let run = Run::Call {
            call: "c1".into(),
            task: Some("a1".into()),
        };
        // As Claude Code writes it: the note and the summary both say so.
        let both = block(&format!(
            "<tool-use-id>c1</tool-use-id>\n<status>completed</status>\n{summary}\n<note>{WAITING}</note>\n<result>napping</result>"
        ));
        assert_eq!(said(&both), [(run.clone(), waiting)]);
        // Either alone says so too.
        let note_only = block(&format!(
            "<status>completed</status>\n<summary>Agent \"nap\" stopped</summary>\n<note>{WAITING} {LATE}</note>"
        ));
        assert_eq!(
            said(&note_only),
            [(
                Run::Oldest("a1".into()),
                Said::Reported(
                    BackgroundReportKind::Waiting,
                    Some("Agent \"nap\" stopped".into())
                )
            )]
        );
        let summary_only = block(&format!("<status>completed</status>\n{summary}"));
        assert!(matches!(
            said(&summary_only)[0].1,
            Said::Reported(BackgroundReportKind::Waiting, _)
        ));

        // The end of a run: the note every subagent's end carries.
        let finished = block(&format!(
            "<status>completed</status>\n<summary>Agent \"nap\" finished</summary>\n<note>{FINISHED}</note>\n<result>done</result>"
        ));
        assert_eq!(
            said(&finished),
            [(
                Run::Oldest("a1".into()),
                Said::Ended(
                    BackgroundStatus::Completed,
                    Some("Agent \"nap\" finished".into())
                )
            )]
        );
        // An end the harness takes back: it resumes the agent itself.
        let late = block(&format!(
            "<status>completed</status>\n<summary>Agent \"nap\" finished</summary>\n<note>{FINISHED} {LATE}</note>"
        ));
        assert_eq!(
            said(&late),
            [(
                Run::Oldest("a1".into()),
                Said::Reported(
                    BackgroundReportKind::Event,
                    Some("Agent \"nap\" finished".into())
                )
            )]
        );

        // Not a report: the words in the work's own result, or in the
        // name the agent was given; and any status but `completed`.
        let quoted = block(&format!(
            "<status>completed</status>\n<summary>Agent \"nap\" finished</summary>\n<result><note>{WAITING}</note><status>failed</status></result>"
        ));
        assert!(matches!(
            said(&quoted)[0].1,
            Said::Ended(BackgroundStatus::Completed, _)
        ));
        let named = block(
            "<status>completed</status>\n<summary>Agent \"x is waiting on its own background work\" finished</summary>",
        );
        assert!(matches!(
            said(&named)[0].1,
            Said::Ended(BackgroundStatus::Completed, _)
        ));
        let failed = block(&format!(
            "<status>failed</status>\n{summary}\n<note>{WAITING}</note>"
        ));
        assert!(matches!(
            said(&failed)[0].1,
            Said::Ended(BackgroundStatus::Failed, _)
        ));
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
        /// Calls made at another time than `at`.
        made: HashMap<String, Option<DateTime<Utc>>>,
    }

    impl Calls for OneTurn {
        fn call_mut(&mut self, id: &str) -> Option<(&mut ToolInvocation, Option<DateTime<Utc>>)> {
            let at = self.made.get(id).copied().unwrap_or(self.at);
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
            made: HashMap::new(),
        }
    }

    /// Merge `c1`'s receipt, written at `at`, and read it.
    fn receive(tracker: &mut Tracker, turn: &mut OneTurn, at: &str) {
        turn.calls[0]
            .result
            .get_or_insert(ToolResult::new("Async agent launched successfully."));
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
        let work = turn.calls[0].background.first().unwrap();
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
        assert!(turn.calls[0].background.first().unwrap().is_running());

        // A result is read once: a second does not launch again.
        tracker.entry(&mut turn, &notification("2026-01-01T00:00:20Z", "a1"));
        assert!(!turn.calls[0].background.first().unwrap().is_running());
        receive(&mut tracker, &mut turn, "2026-01-01T00:00:21Z");
        assert!(!turn.calls[0].background.first().unwrap().is_running());
    }

    /// An end is held only while a call awaiting its result, the one
    /// place a launch can still come from, was awaiting when the end was
    /// read and still is.
    #[test]
    fn an_early_end_is_held_only_while_a_call_awaiting_its_result_could_launch_it() {
        // No call awaits a result: a repeat, or the end of a run launched
        // before this transcript. Not held.
        let mut turn = agent_call("2026-01-01T00:00:10Z");
        turn.calls[0].result = Some(ToolResult::new("done"));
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
        assert!(turn.calls[0].background.first().unwrap().is_running());

        // Held through another call's result, and still met by its own.
        let mut turn = agent_call("2026-01-01T00:00:10Z");
        let mut other = call("Read", serde_json::json!({}), "");
        other.id = "c2".into();
        other.result = None;
        turn.calls.push(other);
        let mut tracker = Tracker::default();
        tracker.entry(&mut turn, &notification("2026-01-01T00:00:11Z", "a1"));
        turn.calls[1].result = Some(ToolResult::new("text"));
        tracker.result(&mut turn, "c2", &receipt("2026-01-01T00:00:11Z"), false);
        assert_eq!(tracker.early.len(), 1);
        receive(&mut tracker, &mut turn, "2026-01-01T00:00:12Z");
        assert!(tracker.early.is_empty());
        assert!(turn.calls[0].background.first().unwrap().has_ended());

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
        turn.calls[1].result = Some(ToolResult::new("text"));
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
            made: HashMap::new(),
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
                .filter(|c| c.background.first().unwrap().is_running())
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
                    .first()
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
            made: HashMap::new(),
        };
        let status = |turn: &OneTurn, k: usize| {
            turn.calls[k]
                .background
                .first()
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

    /// A notification of the agent `a1` written at second `at`, naming
    /// `call` when given: `said` is `waiting`, `late`, or a status.
    fn agent_news(at: u32, call: Option<&str>, said: &str) -> ConversationEntry {
        let call = call
            .map(|c| format!("<tool-use-id>{c}</tool-use-id>"))
            .unwrap_or_default();
        let inner = match said {
            "waiting" => format!(
                "<status>completed</status><summary>Agent \"nap\" is waiting on its own background work</summary><note>{WAITING}</note>"
            ),
            "late" => format!(
                "<status>completed</status><summary>Agent \"nap\" finished</summary><note>{FINISHED} {LATE}</note>"
            ),
            status => format!(
                "<status>{status}</status><summary>Agent \"nap\" finished</summary><note>{FINISHED}</note>"
            ),
        };
        entry(serde_json::json!({
            "type": "user", "uuid": format!("n{at}"),
            "timestamp": format!("2026-01-01T00:00:{at:02}Z"),
            "origin": {"kind": "task-notification"},
            "message": {"role": "user", "content": format!(
                "<task-notification><task-id>a1</task-id>{call}{inner}</task-notification>")},
        }))
    }

    /// Runs of the agent `a1`, launched in order by the calls `ids`: the
    /// first by an `Agent` call, the rest by `SendMessage` resumes.
    fn runs(tracker: &mut Tracker, ids: &[&str]) -> OneTurn {
        let mut turn = OneTurn {
            calls: vec![],
            at: time("2026-01-01T00:00:00Z"),
            touched: vec![],
            made: HashMap::new(),
        };
        for id in ids {
            resume(tracker, &mut turn, id);
        }
        turn
    }

    /// Launch the next run of `a1` from the call `id`: the first run by
    /// an `Agent` call, a later one by a `SendMessage` that resumes it.
    fn resume(tracker: &mut Tracker, turn: &mut OneTurn, id: &str) {
        let first = turn.calls.is_empty();
        let mut c = call(
            if first { "Agent" } else { "SendMessage" },
            serde_json::json!({}),
            "Async agent launched successfully.",
        );
        c.id = id.into();
        turn.calls.push(c);
        let structured = if first {
            serde_json::json!({"isAsync": true, "agentId": "a1"})
        } else {
            serde_json::json!({"resumedAgentId": "a1"})
        };
        let receipt = entry(serde_json::json!({
            "type": "user", "uuid": format!("r-{id}"), "timestamp": "2026-01-01T00:00:01Z",
            "toolUseResult": structured,
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": id, "content": "ok"}]},
        }));
        tracker.result(turn, id, &receipt, true);
    }

    fn work<'a>(turn: &'a OneTurn, id: &str) -> &'a BackgroundWork {
        turn.calls
            .iter()
            .find(|c| c.id == id)
            .and_then(|c| c.background.first())
            .unwrap()
    }

    #[test]
    fn a_waiting_report_leaves_the_run_open_for_the_end_that_names_only_the_task() {
        let mut tracker = Tracker::default();
        let mut turn = runs(&mut tracker, &["c1"]);
        turn.touched.clear();

        tracker.entry(&mut turn, &agent_news(10, Some("c1"), "waiting"));
        let run = work(&turn, "c1");
        assert!(run.is_running() && run.is_waiting());
        assert_eq!(run.reports, 1);
        let report = run.last_report.as_ref().unwrap();
        assert_eq!(report.kind, BackgroundReportKind::Waiting);
        assert_eq!(report.at, time("2026-01-01T00:00:10Z"));
        assert_eq!(
            report.summary.as_deref(),
            Some("Agent \"nap\" is waiting on its own background work")
        );
        assert_eq!(turn.touched, ["c1"], "a report is a change to the turn");

        // It may wait more than once, each later word naming only the task.
        tracker.entry(&mut turn, &agent_news(20, None, "waiting"));
        assert_eq!(work(&turn, "c1").reports, 2);
        assert!(work(&turn, "c1").is_waiting());

        let made_final = tracker.entry(&mut turn, &agent_news(30, None, "completed"));
        assert!(made_final.is_empty());
        let run = work(&turn, "c1");
        let finish = run.finished.as_ref().unwrap();
        assert_eq!(finish.status, BackgroundStatus::Completed);
        assert_eq!(finish.at, time("2026-01-01T00:00:30Z"));
        assert_eq!(finish.summary.as_deref(), Some("Agent \"nap\" finished"));
        // What it last said before it ended stays.
        assert_eq!(run.reports, 2);
        assert!(run.last_report.as_ref().unwrap().is_waiting());
        assert!(!run.is_waiting());
        assert!(tracker.running.is_empty());

        // Word of it after its end changes nothing.
        tracker.entry(&mut turn, &agent_news(40, None, "waiting"));
        tracker.entry(&mut turn, &agent_news(41, Some("c1"), "waiting"));
        assert_eq!(work(&turn, "c1").reports, 2);
        assert!(work(&turn, "c1").has_ended());
    }

    #[test]
    fn an_end_the_harness_takes_back_is_a_report_and_the_next_one_the_end() {
        let mut tracker = Tracker::default();
        let mut turn = runs(&mut tracker, &["c1"]);
        tracker.entry(&mut turn, &agent_news(10, Some("c1"), "late"));
        let run = work(&turn, "c1");
        assert!(run.is_running() && !run.is_waiting());
        assert_eq!(
            run.last_report.as_ref().unwrap().kind,
            BackgroundReportKind::Event
        );
        tracker.entry(&mut turn, &agent_news(20, None, "failed"));
        assert_eq!(
            work(&turn, "c1").finished.as_ref().unwrap().status,
            BackgroundStatus::Failed
        );
    }

    /// Only a run's first notification names its call. After a resume,
    /// news naming only the task is the waiting run's, queued past the
    /// resume: the resumed run's first will name its own call.
    #[test]
    fn news_naming_only_the_task_is_for_the_latest_run_that_has_reported() {
        // The waiting run's end, written after the resume.
        let mut tracker = Tracker::default();
        let mut turn = runs(&mut tracker, &["c1"]);
        tracker.entry(&mut turn, &agent_news(10, Some("c1"), "waiting"));
        resume(&mut tracker, &mut turn, "c2");
        // The resume ended the waiting run, how not known.
        assert_eq!(
            work(&turn, "c1").finished.as_ref().unwrap().status,
            BackgroundStatus::Ended
        );
        assert!(work(&turn, "c2").is_running());
        let made_final = tracker.entry(&mut turn, &agent_news(20, None, "completed"));
        assert_eq!(made_final, ["c1"]);
        assert_eq!(
            work(&turn, "c1").finished.as_ref().unwrap().status,
            BackgroundStatus::Completed
        );
        assert!(work(&turn, "c2").is_running(), "the resumed run runs on");
        // The resumed run's own news names its call, then only the task.
        tracker.entry(&mut turn, &agent_news(30, Some("c2"), "waiting"));
        assert!(work(&turn, "c2").is_waiting());
        tracker.entry(&mut turn, &agent_news(40, None, "completed"));
        assert!(work(&turn, "c2").has_ended());
        assert_eq!(work(&turn, "c1").reports, 1);

        // A waiting report queued past the resume is recorded on the run
        // it is of, which stays ended; the resumed run is not waiting.
        let mut tracker = Tracker::default();
        let mut turn = runs(&mut tracker, &["c1"]);
        tracker.entry(&mut turn, &agent_news(10, Some("c1"), "waiting"));
        resume(&mut tracker, &mut turn, "c2");
        tracker.entry(&mut turn, &agent_news(20, None, "waiting"));
        assert_eq!(work(&turn, "c1").reports, 2);
        assert_eq!(
            work(&turn, "c1").finished.as_ref().unwrap().status,
            BackgroundStatus::Ended
        );
        assert_eq!(work(&turn, "c2").reports, 0);
        assert!(!work(&turn, "c2").is_waiting());

        // Both runs have reported: the later one's.
        tracker.entry(&mut turn, &agent_news(30, Some("c2"), "waiting"));
        tracker.entry(&mut turn, &agent_news(40, None, "completed"));
        assert!(work(&turn, "c2").has_ended());
        assert_eq!(
            work(&turn, "c1").finished.as_ref().unwrap().status,
            BackgroundStatus::Ended,
            "final, how never said"
        );

        // No run has reported (notifications that never name a call):
        // the run that started first, as before.
        let mut tracker = Tracker::default();
        let mut turn = runs(&mut tracker, &["c1"]);
        tracker.entry(&mut turn, &agent_news(10, None, "waiting"));
        assert!(work(&turn, "c1").is_waiting());
        tracker.entry(&mut turn, &agent_news(20, None, "completed"));
        assert!(work(&turn, "c1").has_ended());
    }

    /// The rules of [`Tracker::of_task`] each take the latest run they
    /// allow, but the third, which takes the earliest.
    #[test]
    fn each_rule_for_news_naming_only_the_task_takes_its_latest_run() {
        // Rule 1: two runs of one task running (two launches under one
        // id, no resume between), both reported: the later one's.
        let mut tracker = Tracker::default();
        let mut turn = runs(&mut tracker, &["c1"]);
        let mut again = call(
            "Agent",
            serde_json::json!({}),
            "Async agent launched successfully.",
        );
        again.id = "c2".into();
        turn.calls.push(again);
        let receipt = entry(serde_json::json!({
            "type": "user", "uuid": "r-c2", "timestamp": "2026-01-01T00:00:02Z",
            "toolUseResult": {"isAsync": true, "agentId": "a1"},
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "c2", "content": "ok"}]},
        }));
        tracker.result(&mut turn, "c2", &receipt, true);
        assert_eq!(tracker.running["a1"], ["c1", "c2"]);
        tracker.entry(&mut turn, &agent_news(10, Some("c1"), "waiting"));
        tracker.entry(&mut turn, &agent_news(11, Some("c2"), "waiting"));
        tracker.entry(&mut turn, &agent_news(12, None, "completed"));
        assert!(work(&turn, "c2").has_ended());
        assert!(work(&turn, "c1").is_waiting());

        // Rule 2: two runs a resume ended whose news named their calls:
        // the later one's.
        let mut tracker = Tracker::default();
        let mut turn = runs(&mut tracker, &["c1"]);
        tracker.entry(&mut turn, &agent_news(10, Some("c1"), "waiting"));
        resume(&mut tracker, &mut turn, "c2");
        tracker.entry(&mut turn, &agent_news(20, Some("c2"), "waiting"));
        resume(&mut tracker, &mut turn, "c3");
        assert_eq!(tracker.refinable["a1"], ["c1", "c2"]);
        let made_final = tracker.entry(&mut turn, &agent_news(30, None, "failed"));
        assert_eq!(made_final, ["c2"]);
        let status = |turn: &OneTurn, id| work(turn, id).finished.as_ref().unwrap().status.clone();
        assert_eq!(status(&turn, "c2"), BackgroundStatus::Failed);
        assert_eq!(status(&turn, "c1"), BackgroundStatus::Ended);
        assert!(work(&turn, "c3").is_running());
        // The resumed run's end makes the rest final, and a final run is
        // no longer held as one whose news named its call.
        let made_final = tracker.entry(&mut turn, &agent_news(40, Some("c3"), "completed"));
        assert_eq!(made_final, ["c1"]);
        assert!(tracker.named.is_empty(), "{:?}", tracker.named);
        assert!(tracker.refinable.is_empty());

        // Rule 4: nothing running had begun when the news was recorded,
        // and no news named a call: the latest run a resume ended.
        let mut tracker = Tracker::default();
        let mut turn = runs(&mut tracker, &["c1", "c2"]);
        turn.made.insert("c3".into(), time("2026-01-01T00:00:30Z"));
        resume(&mut tracker, &mut turn, "c3");
        assert_eq!(tracker.refinable["a1"], ["c1", "c2"]);
        tracker.entry(&mut turn, &agent_news(20, None, "completed"));
        assert_eq!(status(&turn, "c2"), BackgroundStatus::Completed);
        assert_eq!(status(&turn, "c1"), BackgroundStatus::Ended);
        assert!(work(&turn, "c3").is_running());
    }

    /// News naming a run's call that is read before the run's receipt is
    /// recorded on the run at its launch, and counts as news that named
    /// its call: news naming only the task, queued past a resume, is
    /// still that run's.
    #[test]
    fn early_news_naming_a_call_marks_its_run_as_named() {
        let mut turn = agent_call("2026-01-01T00:00:10Z");
        let mut tracker = Tracker::default();
        tracker.entry(&mut turn, &agent_news(11, Some("c1"), "waiting"));
        receive(&mut tracker, &mut turn, "2026-01-01T00:00:12Z");
        assert!(work(&turn, "c1").is_waiting());
        assert!(tracker.named.contains("c1"));
        resume(&mut tracker, &mut turn, "c2");
        tracker.entry(&mut turn, &agent_news(20, None, "completed"));
        assert_eq!(
            work(&turn, "c1").finished.as_ref().unwrap().status,
            BackgroundStatus::Completed
        );
        assert!(work(&turn, "c2").is_running());
    }

    #[test]
    fn a_report_read_before_its_receipt_is_the_launch_s_and_an_end_after_it_ends_it() {
        // The waiting report and the end both written before the receipt.
        let mut turn = agent_call("2026-01-01T00:00:10Z");
        let mut tracker = Tracker::default();
        tracker.entry(&mut turn, &agent_news(11, Some("c1"), "waiting"));
        tracker.entry(&mut turn, &agent_news(12, None, "waiting"));
        assert_eq!(tracker.early.len(), 2);
        receive(&mut tracker, &mut turn, "2026-01-01T00:00:13Z");
        assert!(tracker.early.is_empty());
        let run = work(&turn, "c1");
        assert_eq!(run.reports, 2);
        assert!(run.is_waiting());
        assert_eq!(
            run.last_report.as_ref().unwrap().at,
            time("2026-01-01T00:00:12Z")
        );
        assert_eq!(tracker.running["a1"], ["c1"]);

        let mut turn = agent_call("2026-01-01T00:00:10Z");
        let mut tracker = Tracker::default();
        tracker.entry(&mut turn, &agent_news(11, Some("c1"), "waiting"));
        tracker.entry(&mut turn, &agent_news(12, None, "completed"));
        // A repeat after the end is not this launch's.
        tracker.entry(&mut turn, &agent_news(13, None, "waiting"));
        receive(&mut tracker, &mut turn, "2026-01-01T00:00:14Z");
        let run = work(&turn, "c1");
        assert_eq!(run.reports, 1);
        assert_eq!(
            run.finished.as_ref().unwrap().at,
            time("2026-01-01T00:00:12Z")
        );
        assert!(tracker.running.is_empty());
    }

    #[test]
    fn a_monitor_s_events_are_reports_and_its_expiry_the_end() {
        let mut monitor = call(
            "Monitor",
            serde_json::json!({"description": "the build"}),
            "Monitor started (task m1, expires in 30m).",
        );
        monitor.id = "c1".into();
        let mut turn = OneTurn {
            calls: vec![monitor],
            at: time("2026-01-01T00:00:00Z"),
            touched: vec![],
            made: HashMap::new(),
        };
        let mut tracker = Tracker::default();
        let started = entry(serde_json::json!({
            "type": "user", "uuid": "r", "timestamp": "2026-01-01T00:00:01Z",
            "toolUseResult": {"taskId": "m1"},
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "c1", "content": "Monitor started (task m1"}]},
        }));
        tracker.result(&mut turn, "c1", &started, true);
        let event = |at: u32, event: &str| {
            entry(serde_json::json!({
                "type": "user", "uuid": format!("e{at}"),
                "timestamp": format!("2026-01-01T00:00:{at:02}Z"),
                "origin": {"kind": "task-notification"},
                "message": {"role": "user", "content": format!(
                    "<task-notification>\n<task-id>m1</task-id>\n<summary>Monitor event: \"the build\"</summary>\n<event>{event}</event>\n</task-notification>")},
            }))
        };
        turn.touched.clear();
        tracker.entry(&mut turn, &event(10, "compiling"));
        tracker.entry(&mut turn, &event(20, "tests: 3 passed"));
        let run = work(&turn, "c1");
        assert!(run.is_running() && !run.is_waiting());
        assert_eq!(run.reports, 2);
        let report = run.last_report.as_ref().unwrap();
        assert_eq!(report.kind, BackgroundReportKind::Event);
        assert_eq!(report.summary.as_deref(), Some("tests: 3 passed"));
        assert_eq!(report.at, time("2026-01-01T00:00:20Z"));
        assert_eq!(turn.touched, ["c1", "c1"]);

        tracker.entry(
            &mut turn,
            &event(
                30,
                "[Monitor expired after 30m. Re-arm it if you still need the watch.]",
            ),
        );
        let run = work(&turn, "c1");
        assert_eq!(
            run.finished.as_ref().unwrap().status,
            BackgroundStatus::Expired
        );
        assert_eq!(run.reports, 2);
        // An event written after the expiry: the end stands.
        tracker.entry(&mut turn, &event(40, "late"));
        assert_eq!(work(&turn, "c1").reports, 2);
        assert!(tracker.early.is_empty());
    }

    #[test]
    fn the_structured_result_is_read_only_when_it_is_the_entry_s_one_result() {
        let mut turn = agent_call("2026-01-01T00:00:10Z");
        turn.calls[0].result = Some(ToolResult::new("Some answer"));
        let mut tracker = Tracker::default();
        tracker.result(&mut turn, "c1", &receipt("2026-01-01T00:00:12Z"), false);
        assert!(turn.calls[0].background.is_empty());
        receive(&mut tracker, &mut turn, "2026-01-01T00:00:12Z");
        assert!(!turn.calls[0].background.is_empty());
    }
}
