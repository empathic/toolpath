//! Build a provider-agnostic [`ConversationView`] from a Copilot [`Session`].
//!
//! ⚠️ The mapping below follows the *inferred* `events.jsonl` semantics in
//! `docs/agents/formats/copilot-cli/events.md`. Tool-name classification and
//! file-mutation extraction are best-effort and should be tightened once a
//! real session is captured.

use crate::io::ConvoIO;
use crate::paths::PathResolver;
use crate::types::{CopilotEvent, EventLine, Session};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use toolpath_convo::{
    ConversationEvent, ConversationView, DelegatedWork, FileMutation, Item, ProducerInfo, Role,
    SessionBase, TokenUsage, ToolCategory, ToolInvocation, ToolResult, Turn,
};

/// Provider identity used for `path-<provider>-…` ids and dispatch.
pub const PROVIDER_ID: &str = "copilot";
/// Producer name recorded on the derived `Path`.
pub const PRODUCER_NAME: &str = "copilot-cli";

/// Classify a Copilot tool name into toolpath's [`ToolCategory`] ontology.
///
/// ⚠️ The Copilot CLI's tool vocabulary is **not yet verified against a real
/// session**; this errs toward broad, case-insensitive matching and returns
/// `None` for anything unrecognized (the raw `name`/`input` are still carried
/// on the [`ToolInvocation`]). Tighten with observed names later.
pub fn tool_category(name: &str) -> Option<ToolCategory> {
    let n = name.to_ascii_lowercase();
    // Exact-ish matches first.
    match n.as_str() {
        "shell" | "bash" | "sh" | "run" | "exec" | "execute" | "terminal" | "run_in_terminal"
        | "run_command" | "run_shell" | "command" => return Some(ToolCategory::Shell),
        "read" | "read_file" | "readfile" | "view" | "view_file" | "cat" | "open" | "get_file" => {
            return Some(ToolCategory::FileRead);
        }
        "write"
        | "write_file"
        | "writefile"
        | "create"
        | "create_file"
        | "edit"
        | "edit_file"
        | "apply_patch"
        | "patch"
        | "str_replace"
        | "str_replace_editor"
        | "replace"
        | "replace_string_in_file"
        | "insert"
        | "delete_file" => {
            return Some(ToolCategory::FileWrite);
        }
        "glob" | "list" | "list_dir" | "list_directory" | "ls" | "find" | "find_files" | "grep"
        | "search" | "ripgrep" | "rg" | "file_search" | "grep_search" | "semantic_search"
        | "codebase_search" => return Some(ToolCategory::FileSearch),
        "fetch" | "web_fetch" | "fetch_url" | "web_search" | "search_web" | "browser"
        | "open_url" | "http" => return Some(ToolCategory::Network),
        "subagent" | "delegate" | "spawn_agent" | "task" | "agent" | "dispatch_agent" => {
            return Some(ToolCategory::Delegation);
        }
        _ => {}
    }
    // Substring fallbacks for compound / namespaced names.
    if n.contains("shell") || n.contains("terminal") || n.contains("command") {
        Some(ToolCategory::Shell)
    } else if n.contains("search") || n.contains("grep") || n.contains("glob") {
        Some(ToolCategory::FileSearch)
    } else if n.contains("write")
        || n.contains("edit")
        || n.contains("patch")
        || n.contains("replace")
    {
        Some(ToolCategory::FileWrite)
    } else if n.contains("read") || n.contains("view") || n.contains("file") {
        Some(ToolCategory::FileRead)
    } else if n.contains("web") || n.contains("fetch") || n.contains("http") {
        Some(ToolCategory::Network)
    } else {
        None
    }
}

/// Reverse of [`tool_category`]: the Copilot-native tool name for a category.
///
/// Used by the projector to remap a foreign harness's tool name (e.g. Claude's
/// `Bash`, codex's `shell`) into Copilot's vocabulary. `FileWrite`/`FileSearch`
/// are too coarse alone, so the arg shape disambiguates. Every returned name
/// re-classifies back to the same category via [`tool_category`], so a
/// Copilot→Copilot round-trip is stable.
pub fn native_name(category: ToolCategory, input: &serde_json::Value) -> &'static str {
    match category {
        ToolCategory::Shell => "bash",
        ToolCategory::FileRead => "view",
        ToolCategory::FileWrite => {
            // Copilot's real file tools are `edit` (partial replace) and
            // `create` (new file), disambiguated by the presence of an
            // old-string arg.
            if input.get("old_string").is_some() || input.get("old_str").is_some() {
                "edit"
            } else {
                "create"
            }
        }
        ToolCategory::FileSearch => {
            if input.get("query").is_some()
                || input.get("pattern").is_some()
                || input.get("regex").is_some()
            {
                "grep"
            } else {
                "glob"
            }
        }
        ToolCategory::Network => "fetch",
        ToolCategory::Delegation => "task",
    }
}

/// Fold `add` into `slot` field-wise (summing counts). Used to merge several
/// assistant messages into one turn's usage, and to sum per-turn usage into the
/// session total.
pub(crate) fn merge_turn_usage(slot: &mut Option<TokenUsage>, add: Option<TokenUsage>) {
    let Some(add) = add else { return };
    let sum = |a: Option<u32>, b: Option<u32>| match (a, b) {
        (None, None) => None,
        (x, y) => Some(x.unwrap_or(0) + y.unwrap_or(0)),
    };
    let s = slot.get_or_insert_with(TokenUsage::default);
    s.input_tokens = sum(s.input_tokens, add.input_tokens);
    s.output_tokens = sum(s.output_tokens, add.output_tokens);
    s.cache_read_tokens = sum(s.cache_read_tokens, add.cache_read_tokens);
    s.cache_write_tokens = sum(s.cache_write_tokens, add.cache_write_tokens);
}

/// Convert a parsed Copilot [`Session`] into a [`ConversationView`].
///
/// A whole read is the same fold the
/// [`ConversationWatcher`](crate::watcher::ConversationWatcher) runs a poll
/// at a time, so a watcher's turns come to what this gives for the same
/// lines.
pub fn to_view(session: &Session) -> ConversationView {
    let start = session.start();
    let mut fold = Fold::whole(start.as_ref().and_then(|s| s.model.clone()));
    for line in &session.lines {
        fold.line(line);
    }
    fold.finish(session)
}

/// The fold over a session's `events.jsonl`, one line at a time.
///
/// A whole read ([`to_view`]) keeps every turn and event and assembles the
/// view at the end ([`Fold::finish`]). A watcher keeps only the turns a
/// later line can still change, and renders each as a whole read of the
/// lines so far would show it ([`Fold::visible`]).
#[derive(Debug, Default)]
pub(crate) struct Fold {
    /// The model `session.start` names, for turns that name none. A whole
    /// read takes it from the session's first `session.start` up front; a
    /// watcher when it reads that line, and when lines before it made
    /// turns, it notes the model in `late_start` and folds the lines again
    /// with it up front ([`Fold::live_known`]).
    default_model: Option<String>,
    saw_start: bool,
    late_start: Option<String>,
    /// Flushed turns still kept, by their position among every turn
    /// flushed, which is their final id (`t<position>`).
    turns: BTreeMap<usize, Turn>,
    /// How many turns have been flushed: the position of the next one.
    flushed: usize,
    /// The assistant turn still being written.
    current: Option<Turn>,
    /// Usage of the turns a watcher let go of, for the session total the
    /// shutdown remainder is measured against.
    released_usage: Option<TokenUsage>,
    /// Delegations a `subagent.completed` closed, by agent id.
    closed: HashSet<String>,
    /// Copilot reports per-message tokens (`outputTokens`, and — on a
    /// projected session — `inputTokens`/cache). We set them per-turn and
    /// sum for the session total; `session.shutdown` (when present) is the
    /// fallback total.
    shutdown_usage: Option<TokenUsage>,
    /// `seq` numbers turns (stable across re-derivation); `aux_seq` numbers
    /// fallback tool/sub-agent ids so a turn's id never depends on how many
    /// tools preceded it (which would break parent-graph idempotency).
    seq: usize,
    aux_seq: usize,
    /// Lines read, for event ids.
    lines: usize,
    /// Events, kept by a whole read only.
    events: Vec<ConversationEvent>,
    keep_events: bool,
}

impl Fold {
    /// A fold for a whole read, whose default model is known up front.
    fn whole(default_model: Option<String>) -> Self {
        Self {
            default_model,
            saw_start: true,
            keep_events: true,
            ..Self::default()
        }
    }

    /// A fold for a watcher: it keeps no events.
    pub(crate) fn live() -> Self {
        Self::default()
    }

    /// A fold for a watcher that knows the session's default model up
    /// front, as a whole read does: for folding again the lines read
    /// before a late `session.start`.
    pub(crate) fn live_known(default_model: Option<String>) -> Self {
        Self {
            default_model,
            saw_start: true,
            ..Self::default()
        }
    }

    /// The model of a first `session.start` read after lines that made
    /// turns, which a whole read gives those turns up front: the lines are
    /// to be folded again with it ([`Self::live_known`]).
    pub(crate) fn take_late_start(&mut self) -> Option<String> {
        self.late_start.take()
    }

    /// Read one line. Returns the event it is, when it is one (a whole read
    /// keeps it too).
    pub(crate) fn line(&mut self, line: &EventLine) -> Option<ConversationEvent> {
        let i = self.lines;
        self.lines += 1;
        let ts = line.timestamp.clone().unwrap_or_default();
        let default_model = self.default_model.clone();
        let event = match line.event() {
            CopilotEvent::SessionStart(s) => {
                if !self.saw_start {
                    self.saw_start = true;
                    if self.seq > 0
                        && let Some(model) = &s.model
                    {
                        self.late_start = Some(model.clone());
                    }
                    self.default_model = s.model;
                }
                None
            }
            CopilotEvent::SessionShutdown(s) => {
                if s.input_tokens.is_some() || s.output_tokens.is_some() {
                    self.shutdown_usage = Some(TokenUsage {
                        input_tokens: s.input_tokens,
                        output_tokens: s.output_tokens,
                        cache_read_tokens: s.cache_read_tokens,
                        cache_write_tokens: s.cache_write_tokens,
                        breakdowns: Default::default(),
                    });
                }
                None
            }
            CopilotEvent::UserMessage(m) => {
                self.flush();
                self.seq += 1;
                let mut t = empty_turn(format!("u{}", self.seq), Role::User, ts);
                t.text = m.text;
                self.push(t);
                None
            }
            CopilotEvent::SystemMessage(m) => {
                self.flush();
                self.seq += 1;
                let mut t = empty_turn(format!("s{}", self.seq), Role::System, ts);
                t.text = m.text;
                self.push(t);
                None
            }
            CopilotEvent::AssistantTurnStart => {
                self.flush();
                self.seq += 1;
                let mut t = empty_turn(format!("a{}", self.seq), Role::Assistant, ts);
                t.model = default_model;
                self.current = Some(t);
                None
            }
            CopilotEvent::AssistantMessage(m) => {
                let usage = m.token_usage();
                // A sub-agent's own message belongs to its delegation, not to the parent turn.
                // Its tokens stay in the dispatching turn's usage too (a step's usage is what the
                // session spent while that step ran, so steps still sum to the total); the
                // delegation turn keeps its own figure and the writer subtracts it again.
                if let Some(pid) = m.parent_tool_call_id.as_deref()
                    && let Some(parent) = self
                        .open_turns()
                        .find(|t| t.delegations.iter().any(|d| d.agent_id == pid))
                {
                    merge_turn_usage(&mut parent.token_usage, usage.clone());
                    let d = parent
                        .delegations
                        .iter_mut()
                        .rev()
                        .find(|d| d.agent_id == pid)
                        .expect("found above");
                    let mut t = empty_turn(
                        format!("{}-{}", d.agent_id, d.turns.len()),
                        Role::Assistant,
                        ts,
                    );
                    t.text = m.text;
                    t.thinking = m.reasoning;
                    t.model = m.model.or(default_model);
                    t.token_usage = usage;
                    d.turns.push(t);
                    return None;
                }
                let cur = self.assistant(&ts);
                merge_turn_usage(&mut cur.token_usage, usage);
                append_text(&mut cur.text, &m.text);
                if let Some(r) = &m.reasoning {
                    match &mut cur.thinking {
                        Some(t) => {
                            t.push_str("\n\n");
                            t.push_str(r);
                        }
                        None => cur.thinking = Some(r.clone()),
                    }
                }
                if cur.model.is_none() {
                    cur.model = m.model.clone().or(default_model);
                }
                None
            }
            CopilotEvent::AssistantTurnEnd => {
                self.flush();
                None
            }
            CopilotEvent::ToolStart(te) => {
                self.aux_seq += 1;
                let tool_id = te
                    .id
                    .clone()
                    .unwrap_or_else(|| format!("tool{}", self.aux_seq));
                let cur = self.assistant(&ts);
                if let Some(fm) = file_mutation_for(&tool_id, &te.name, &te.args) {
                    cur.file_mutations.push(fm);
                }
                cur.tool_uses.push(ToolInvocation {
                    id: tool_id,
                    name: te.name.clone(),
                    input: te.args,
                    result: None,
                    category: tool_category(&te.name),
                    background: None,
                });
                None
            }
            CopilotEvent::ToolComplete(te) => {
                // Native edit/create completes carry the REAL file-state diff
                // inline (`result.detailedContent`, git-style) — better
                // fidelity than the arg-derived reconstruction from ToolStart;
                // upgrade the matching mutation's raw perspective with it.
                if let (Some(id), Some(det)) = (te.id.as_deref(), te.detailed.as_deref())
                    && det.contains("@@")
                {
                    upgrade_mutation_diff(self.open_turns(), id, det);
                }
                // A failed call carries no `result`, only `error.message`;
                // that message is what the model saw, so it is the result.
                // (An errored result with empty content is also rejected by
                // the Anthropic Messages API when a projection replays it.)
                let is_error = te.success == Some(false);
                let content = match (te.output.clone(), is_error) {
                    (Some(out), _) if !out.is_empty() => out,
                    (_, true) => te.error.clone().unwrap_or_default(),
                    (out, false) => out.unwrap_or_default(),
                };
                let result = ToolResult { content, is_error };
                if !attach_tool_result(
                    &mut self.current,
                    &mut self.turns,
                    te.id.as_deref(),
                    &te.name,
                    result.clone(),
                ) {
                    // No matching start seen — synthesize a carrier invocation.
                    self.aux_seq += 1;
                    let tool_id = te
                        .id
                        .clone()
                        .unwrap_or_else(|| format!("tool{}", self.aux_seq));
                    let cur = self.assistant(&ts);
                    if let Some(fm) = file_mutation_for(&tool_id, &te.name, &te.args) {
                        cur.file_mutations.push(fm);
                    }
                    cur.tool_uses.push(ToolInvocation {
                        id: tool_id,
                        name: te.name.clone(),
                        input: te.args,
                        result: Some(result),
                        category: tool_category(&te.name),
                        background: None,
                    });
                }
                None
            }
            CopilotEvent::SubagentStarted(s) => {
                self.aux_seq += 1;
                let agent_id =
                    s.id.clone()
                        .unwrap_or_else(|| format!("sub{}", self.aux_seq));
                let cur = self.assistant(&ts);
                cur.delegations.push(DelegatedWork {
                    agent_id,
                    prompt: s.prompt.unwrap_or_default(),
                    turns: Vec::new(),
                    result: s.result,
                });
                None
            }
            CopilotEvent::SubagentCompleted(s) => {
                // Closed only while a turn holds the delegation: a
                // completion repeated after a watcher let its turn go would
                // otherwise stay in `closed` for good.
                if let Some(id) = s.id.as_deref()
                    && self
                        .open_turns()
                        .any(|t| t.delegations.iter().any(|d| d.agent_id == id))
                {
                    self.closed.insert(id.to_string());
                }
                backfill_delegation_result(self.open_turns(), s.id.as_deref(), s.result);
                None
            }
            CopilotEvent::SkillInvoked(p) => Some(make_event(i, "skill.invoked", &ts, p)),
            CopilotEvent::Hook { kind, payload } => Some(make_event(i, &kind, &ts, payload)),
            CopilotEvent::Abort(p) => Some(make_event(i, "abort", &ts, p)),
            CopilotEvent::CompactionComplete(p) => {
                Some(make_event(i, "session.compaction_complete", &ts, p))
            }
            CopilotEvent::SessionOther { kind, payload } => {
                Some(make_event(i, &kind, &ts, payload))
            }
            CopilotEvent::Unknown { kind, payload } => Some(make_event(i, &kind, &ts, payload)),
        };
        if self.keep_events
            && let Some(e) = &event
        {
            self.events.push(e.clone());
        }
        event
    }

    /// The open turn, then the kept turns newest first: the order every
    /// lookup by id walks.
    fn open_turns(&mut self) -> impl Iterator<Item = &mut Turn> {
        self.current.iter_mut().chain(self.turns.values_mut().rev())
    }

    /// The open assistant turn, opened if there is none.
    fn assistant(&mut self, ts: &str) -> &mut Turn {
        if self.current.is_none() {
            self.seq += 1;
            let mut t = empty_turn(format!("a{}", self.seq), Role::Assistant, ts.to_string());
            t.model = self.default_model.clone();
            self.current = Some(t);
        }
        self.current.as_mut().unwrap()
    }

    fn push(&mut self, turn: Turn) {
        self.turns.insert(self.flushed, turn);
        self.flushed += 1;
    }

    /// Close the open turn: kept if it says anything, dropped if not.
    fn flush(&mut self) {
        if let Some(t) = self.current.take()
            && turn_has_content(&t)
        {
            self.push(t);
        }
    }

    /// The positions of the flushed turns still kept.
    #[cfg(test)]
    pub(crate) fn kept_positions(&self) -> Vec<usize> {
        self.turns.keys().copied().collect()
    }

    /// How many delegations are marked closed.
    #[cfg(test)]
    pub(crate) fn closed_count(&self) -> usize {
        self.closed.len()
    }

    /// How many turns a whole read of the lines so far shows.
    pub(crate) fn turn_count(&self) -> usize {
        self.flushed + usize::from(self.current.as_ref().is_some_and(turn_has_content))
    }

    /// The kept turns and the open one (when it says anything), by
    /// position, before renumbering and the shutdown remainder.
    fn shown(&self) -> impl Iterator<Item = (usize, &Turn)> {
        self.turns.iter().map(|(&k, t)| (k, t)).chain(
            self.current
                .as_ref()
                .filter(|t| turn_has_content(t))
                .map(|t| (self.flushed, t)),
        )
    }

    /// The position of the turn the shutdown remainder lands on: the last
    /// assistant turn shown.
    fn last_assistant(&self) -> Option<usize> {
        self.shown()
            .filter(|(_, t)| t.role == Role::Assistant)
            .map(|(k, _)| k)
            .last()
    }

    /// Every counter no turn reports, taken from the shutdown: the session
    /// total's part that no message owns. See [`Fold::finish`].
    fn remainder(&self) -> Option<TokenUsage> {
        let sd = self.shutdown_usage.as_ref()?;
        let mut summed = self.released_usage.clone();
        for (_, t) in self.shown() {
            if let Some(u) = &t.token_usage {
                merge_turn_usage(&mut summed, Some(u.clone()));
            }
        }
        let unreported = |own: fn(&TokenUsage) -> Option<u32>, from_shutdown: Option<u32>| {
            from_shutdown.filter(|_| summed.as_ref().and_then(own).is_none())
        };
        let remainder = TokenUsage {
            input_tokens: unreported(|u| u.input_tokens, sd.input_tokens),
            output_tokens: unreported(|u| u.output_tokens, sd.output_tokens),
            cache_read_tokens: unreported(|u| u.cache_read_tokens, sd.cache_read_tokens),
            cache_write_tokens: unreported(|u| u.cache_write_tokens, sd.cache_write_tokens),
            breakdowns: Default::default(),
        };
        (remainder != TokenUsage::default()).then_some(remainder)
    }

    /// The turns a watcher still holds, each as a whole read of the lines
    /// so far shows it, by position.
    pub(crate) fn visible(&self) -> Vec<(usize, Turn)> {
        let remainder = self.remainder();
        let last = self.last_assistant();
        self.shown()
            .map(|(k, t)| {
                let mut t = t.clone();
                t.id = turn_id(k);
                t.parent_id = k.checked_sub(1).map(turn_id);
                if Some(k) == last
                    && let Some(r) = &remainder
                {
                    merge_turn_usage(&mut t.token_usage, Some(r.clone()));
                }
                (k, t)
            })
            .collect()
    }

    /// Let go of the kept turns no later line can change: every call has
    /// its result, every delegation has closed, and the turn is not the
    /// last assistant turn (a shutdown's remainder lands there). A turn
    /// whose call never completes is held for as long as the fold lives.
    /// Returns the positions let go of.
    pub(crate) fn release_settled(&mut self) -> Vec<usize> {
        let last = self.last_assistant();
        let done: Vec<usize> = self
            .turns
            .iter()
            .filter(|&(&k, t)| {
                Some(k) != last
                    && t.tool_uses.iter().all(|c| c.result.is_some())
                    && t.delegations
                        .iter()
                        .all(|d| self.closed.contains(&d.agent_id))
            })
            .map(|(&k, _)| k)
            .collect();
        for k in &done {
            if let Some(t) = self.turns.remove(k) {
                merge_turn_usage(&mut self.released_usage, t.token_usage);
                for d in &t.delegations {
                    self.closed.remove(&d.agent_id);
                }
            }
        }
        done
    }

    /// Assemble the view of a whole read.
    fn finish(mut self, session: &Session) -> ConversationView {
        self.flush();
        let start = session.start();
        // Renumber turns by final position so ids don't depend on how many
        // turns were created-then-dropped as empty (which differs across
        // re-derivation and would break parent-graph idempotency). Turn ids
        // are only used for the step DAG; tool/delegation pairing keys off
        // tool/agent ids, not turn ids. Parents are stitched during `items`
        // assembly below.
        //
        // Session total = field-wise sum of per-turn usage (Σ turns = session
        // total, the agent-coding-session accounting contract). Copilot's
        // `assistant.message` reports only `outputTokens`; the session's input
        // and cache totals exist only on `session.shutdown`, settled once for
        // the whole session and attributable to no message. Every counter no
        // turn reports is taken from the shutdown and put on the session's LAST
        // assistant turn, where the session settles (as Codex puts a round's
        // total on the round's final turn), so the document's steps sum to the
        // session total and every projection carries it. The value is verbatim
        // from the shutdown; it is the session's, not that message's own spend.
        // A counter any turn reports stays the per-turn sum (the shutdown's is
        // ignored, never added twice). Without an assistant turn there is no
        // step to carry it, and the total alone keeps it.
        let remainder = self.remainder();
        let turns: Vec<Turn> = self.visible().into_iter().map(|(_, t)| t).collect();
        let mut total_usage: Option<TokenUsage> = None;
        for t in &turns {
            if let Some(u) = &t.token_usage {
                merge_turn_usage(&mut total_usage, Some(u.clone()));
            }
        }
        if remainder.is_some() && !turns.iter().any(|t| t.role == Role::Assistant) {
            merge_turn_usage(&mut total_usage, remainder);
        }

        // Files changed, in first-touch order, deduped.
        let mut files_changed: Vec<String> = Vec::new();
        for t in &turns {
            for fm in &t.file_mutations {
                if !files_changed.contains(&fm.path) {
                    files_changed.push(fm.path.clone());
                }
            }
        }

        // Base: `session.start`'s `context` is primary; `workspace.yaml` is the
        // fallback for anything it lacks.
        let ws = session.workspace.as_ref();
        let s = start.as_ref();
        let working_dir = s
            .and_then(|s| s.cwd.clone())
            .or_else(|| s.and_then(|s| s.git_root.clone()))
            .or_else(|| ws.and_then(|w| w.git_root.clone()));
        let vcs_branch = s
            .and_then(|s| s.branch.clone())
            .or_else(|| ws.and_then(|w| w.branch.clone()));
        let vcs_revision = s
            .and_then(|s| s.revision.clone())
            .or_else(|| ws.and_then(|w| w.revision.clone()));
        let vcs_remote = s
            .and_then(|s| s.repository.clone())
            .or_else(|| ws.and_then(|w| w.repository.clone()));
        let base = if working_dir.is_some()
            || vcs_branch.is_some()
            || vcs_revision.is_some()
            || vcs_remote.is_some()
        {
            Some(SessionBase {
                working_dir,
                vcs_revision,
                vcs_branch,
                vcs_remote,
            })
        } else {
            None
        };

        // Copilot records no linkage on the wire, so the chain is the event
        // log order: each item parents on the one emitted before it. The
        // turns already chain (`visible`); the events follow the last turn.
        let mut prev: Option<String> = turns.last().map(|t| t.id.clone());
        let mut events = std::mem::take(&mut self.events);
        for e in &mut events {
            e.parent_id = prev.take();
            prev = Some(e.id.clone());
        }
        let items: Vec<Item> = turns
            .into_iter()
            .map(Item::Turn)
            .chain(events.into_iter().map(Item::Event))
            .collect();

        ConversationView {
            id: session.id.clone(),
            started_at: session.started_at(),
            last_activity: session.last_activity(),
            items,
            total_usage,
            provider_id: Some(PROVIDER_ID.to_string()),
            files_changed,
            session_ids: Vec::new(),
            base,
            producer: Some(ProducerInfo {
                name: PRODUCER_NAME.to_string(),
                version: session.version(),
            }),
        }
    }
}

/// A turn's id: its position among the turns a whole read shows.
pub(crate) fn turn_id(position: usize) -> String {
    format!("t{position}")
}

// ── Helpers ──────────────────────────────────────────────────────────

fn empty_turn(id: String, role: Role, timestamp: String) -> Turn {
    Turn {
        provider: None,
        id,
        parent_id: None,
        group_id: None,
        role,
        timestamp,
        text: String::new(),
        thinking: None,
        thinking_signature: None,
        tool_uses: Vec::new(),
        model: None,
        stop_reason: None,
        token_usage: None,
        attributed_token_usage: None,
        environment: None,
        delegations: Vec::new(),
        file_mutations: Vec::new(),
    }
}

fn append_text(buf: &mut String, more: &str) {
    if more.is_empty() {
        return;
    }
    if !buf.is_empty() {
        buf.push_str("\n\n");
    }
    buf.push_str(more);
}

fn turn_has_content(t: &Turn) -> bool {
    !t.text.trim().is_empty()
        || !t.tool_uses.is_empty()
        || !t.delegations.is_empty()
        || !t.file_mutations.is_empty()
        || t.thinking.is_some()
}

/// Attach a `tool.execution_complete` result to its matching invocation.
///
/// The Copilot `events.jsonl` schema is unverified, and the reverse-engineering
/// sources never confirmed that tool events carry a correlation id. So:
///
/// - **If an `id` is present** it is treated as authoritative: match it in the
///   open turn, then in earlier turns. A present-but-unmatched id returns
///   `false` (the caller makes a standalone carrier) rather than guessing.
/// - **If there is no `id`** (the likely real case), pair with the most-recent
///   result-less invocation in the *current open turn*, preferring the same
///   tool `name`. `start`/`complete` bracket within a turn, so this matches the
///   sequential common case without double-counting.
///
/// Returns whether a match was found.
fn attach_tool_result(
    current: &mut Option<Turn>,
    turns: &mut BTreeMap<usize, Turn>,
    id: Option<&str>,
    name: &str,
    result: ToolResult,
) -> bool {
    if let Some(id) = id {
        if let Some(cur) = current.as_mut()
            && let Some(inv) = cur.tool_uses.iter_mut().rev().find(|t| t.id == id)
        {
            inv.result = Some(result);
            return true;
        }
        for t in turns.values_mut().rev() {
            if let Some(inv) = t.tool_uses.iter_mut().rev().find(|t| t.id == id) {
                inv.result = Some(result);
                return true;
            }
        }
        return false;
    }
    // No id: positional pairing within the current open turn.
    if let Some(cur) = current.as_mut() {
        if let Some(inv) = cur
            .tool_uses
            .iter_mut()
            .rev()
            .find(|t| t.result.is_none() && t.name == name)
        {
            inv.result = Some(result);
            return true;
        }
        if let Some(inv) = cur.tool_uses.iter_mut().rev().find(|t| t.result.is_none()) {
            inv.result = Some(result);
            return true;
        }
    }
    false
}

/// Replace the arg-derived `raw_diff` on the mutation created by tool call
/// `id` with the native file-state diff from `result.detailedContent`.
fn upgrade_mutation_diff<'a>(open: impl Iterator<Item = &'a mut Turn>, id: &str, diff: &str) {
    for t in open {
        if let Some(m) = t
            .file_mutations
            .iter_mut()
            .rev()
            .find(|m| m.tool_id.as_deref() == Some(id))
        {
            m.raw_diff = Some(diff.to_string());
            return;
        }
    }
}

/// Fill in the result of the delegation `id` (the open turn's first, then
/// the kept turns', newest first), if it has none yet.
fn backfill_delegation_result<'a>(
    open: impl Iterator<Item = &'a mut Turn>,
    id: Option<&str>,
    result: Option<String>,
) {
    let Some(id) = id else { return };
    for t in open {
        if let Some(d) = t.delegations.iter_mut().rev().find(|d| d.agent_id == id) {
            if d.result.is_none() {
                d.result = result;
            }
            return;
        }
    }
}

fn make_event(idx: usize, event_type: &str, ts: &str, payload: Value) -> ConversationEvent {
    let data: HashMap<String, Value> = match payload {
        Value::Object(map) => map.into_iter().collect(),
        Value::Null => HashMap::new(),
        other => {
            let mut m = HashMap::new();
            m.insert("value".to_string(), other);
            m
        }
    };
    ConversationEvent {
        id: format!("evt-{idx:04}"),
        timestamp: ts.to_string(),
        parent_id: None,
        event_type: event_type.to_string(),
        data,
    }
}

/// Best-effort file-mutation extraction for a `FileWrite`-category tool call.
///
/// Returns `None` for non-file-write tools or when no path is present. When
/// the args carry full content (a create/write), a `raw` unified-diff
/// perspective is synthesized; edit-shaped calls (old/new string) without the
/// full file yield a structural-only mutation (no `raw_diff`). See
/// `docs/agents/formats/copilot-cli/file-fidelity.md`.
fn file_mutation_for(tool_id: &str, name: &str, args: &Value) -> Option<FileMutation> {
    if tool_category(name) != Some(ToolCategory::FileWrite) {
        return None;
    }
    let path = str_arg(
        args,
        &[
            "path",
            "file_path",
            "filePath",
            "filename",
            "file",
            "target_file",
        ],
    )?;

    let n = name.to_ascii_lowercase();
    let is_delete = n.contains("delete");
    let looks_add = n.contains("create") || n.contains("add") || n.contains("new");
    let content = str_arg(
        args,
        &[
            "content",
            "contents",
            "new_content",
            "text",
            "file_text",
            "new_str",
            "newstring",
            "newString",
        ],
    );
    let old = str_arg(args, &["old_string", "old_str", "oldstring", "oldString"]);

    let operation = if is_delete {
        "delete"
    } else if looks_add || (content.is_some() && old.is_none()) {
        "add"
    } else {
        "update"
    };

    // A `raw` perspective requires a full after-content (and a known before).
    // We only have that for full-write/add shapes.
    let (raw_diff, after) = match (&content, old.is_some()) {
        (Some(c), false) if !is_delete => (
            Some(toolpath_convo::unified_diff(&path, "", c)),
            Some(c.clone()),
        ),
        _ => (None, content.clone()),
    };

    Some(FileMutation {
        path,
        tool_id: Some(tool_id.to_string()),
        operation: Some(operation.to_string()),
        raw_diff,
        before: None,
        after: if is_delete { None } else { after },
        rename_to: None,
    })
}

fn str_arg(args: &Value, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(s) = args.get(*k).and_then(|v| v.as_str()) {
            return Some(s.to_string());
        }
    }
    None
}

// ── Manager facade ───────────────────────────────────────────────────

/// Reads Copilot CLI sessions and converts them to [`ConversationView`]s.
#[derive(Debug, Clone, Default)]
pub struct CopilotConvo {
    io: ConvoIO,
}

impl CopilotConvo {
    pub fn new() -> Self {
        Self { io: ConvoIO::new() }
    }

    pub fn with_resolver(resolver: PathResolver) -> Self {
        Self {
            io: ConvoIO::with_resolver(resolver),
        }
    }

    pub fn io(&self) -> &ConvoIO {
        &self.io
    }

    pub fn resolver(&self) -> &PathResolver {
        self.io.resolver()
    }

    pub fn read_session(&self, session_id: &str) -> crate::Result<Session> {
        self.io.read_session(session_id)
    }

    pub fn list_sessions(&self) -> crate::Result<Vec<crate::types::SessionMetadata>> {
        self.io.list_sessions()
    }

    pub fn most_recent_session(&self) -> crate::Result<Option<Session>> {
        let dirs = self.io.list_session_dirs()?;
        match dirs.first() {
            Some(dir) => Ok(Some(self.io.read_session_dir(dir)?)),
            None => Ok(None),
        }
    }

    pub fn read_all_sessions(&self) -> crate::Result<Vec<Session>> {
        let dirs = self.io.list_session_dirs()?;
        let mut out = Vec::with_capacity(dirs.len());
        for dir in dirs {
            match self.io.read_session_dir(&dir) {
                Ok(s) => out.push(s),
                Err(e) => eprintln!("Warning: failed to read {}: {}", dir.display(), e),
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::EventLine;

    fn parse(body: &str) -> Session {
        let lines: Vec<EventLine> = body
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        Session {
            id: "sess-test".to_string(),
            dir_path: std::path::PathBuf::from("/tmp/sess-test"),
            lines,
            workspace: None,
        }
    }

    // Shaped after a real session (copilotVersion 1.0.67): nested `context`,
    // `toolName`/`toolCallId`, `result.content`, `reasoningText`, `outputTokens`.
    fn body() -> String {
        [
            r#"{"type":"session.start","timestamp":"2026-06-30T10:00:00.000Z","data":{"copilotVersion":"1.0.66","producer":"copilot-agent","context":{"cwd":"/tmp/proj"}}}"#,
            r#"{"type":"user.message","timestamp":"2026-06-30T10:00:01.000Z","data":{"content":"build a thing"}}"#,
            r#"{"type":"assistant.turn_start","timestamp":"2026-06-30T10:00:02.000Z","data":{}}"#,
            r#"{"type":"assistant.message","timestamp":"2026-06-30T10:00:03.000Z","data":{"content":"Listing files.","model":"claude-haiku-4.5","reasoningText":"Let me look at the files."}}"#,
            r#"{"type":"tool.execution_start","timestamp":"2026-06-30T10:00:04.000Z","data":{"toolCallId":"c1","toolName":"bash","arguments":{"command":"ls"}}}"#,
            r#"{"type":"tool.execution_complete","timestamp":"2026-06-30T10:00:05.000Z","data":{"toolCallId":"c1","success":true,"result":{"content":"a.rs","detailedContent":"a.rs"}}}"#,
            r#"{"type":"tool.execution_start","timestamp":"2026-06-30T10:00:06.000Z","data":{"toolCallId":"c2","toolName":"create_file","arguments":{"path":"a.rs","content":"fn main() {}\n"}}}"#,
            r#"{"type":"tool.execution_complete","timestamp":"2026-06-30T10:00:07.000Z","data":{"toolCallId":"c2","success":true}}"#,
            r#"{"type":"assistant.message","timestamp":"2026-06-30T10:00:08.000Z","data":{"content":"Done."}}"#,
            r#"{"type":"assistant.turn_end","timestamp":"2026-06-30T10:00:09.000Z","data":{}}"#,
            r#"{"type":"session.shutdown","timestamp":"2026-06-30T10:00:10.000Z","data":{"modelMetrics":{"model":"claude-haiku-4.5"},"usage":{"inputTokens":1200,"outputTokens":340}}}"#,
        ]
        .join("\n")
    }

    #[test]
    fn failed_tool_call_keeps_its_error_message_as_the_result() {
        // Shaped after copilot 1.0.68: a failed `view` has no `result`, only
        // `error.message`. That text is the result the model saw; an errored
        // result with empty content is also rejected by the Anthropic API
        // when a projection replays it.
        let body = [
            r#"{"type":"session.start","timestamp":"2026-06-30T10:00:00.000Z","data":{"copilotVersion":"1.0.68","producer":"copilot-agent","context":{"cwd":"/tmp/proj"}}}"#,
            r#"{"type":"user.message","timestamp":"2026-06-30T10:00:01.000Z","data":{"content":"read a missing file"}}"#,
            r#"{"type":"assistant.message","timestamp":"2026-06-30T10:00:03.000Z","data":{"content":"Reading.","model":"claude-haiku-4.5"}}"#,
            r#"{"type":"tool.execution_start","timestamp":"2026-06-30T10:00:04.000Z","data":{"toolCallId":"c1","toolName":"view","arguments":{"path":"/tmp/proj/does-not-exist.txt"}}}"#,
            r#"{"type":"tool.execution_complete","timestamp":"2026-06-30T10:00:05.000Z","data":{"toolCallId":"c1","success":false,"error":{"message":"Path does not exist","code":"failure"}}}"#,
        ]
        .join("\n");
        let view = to_view(&parse(&body));
        let result = view.turns().nth(1).unwrap().tool_uses[0]
            .result
            .as_ref()
            .unwrap();
        assert!(result.is_error);
        assert_eq!(result.content, "Path does not exist");
    }

    #[test]
    fn builds_user_and_assistant_turns() {
        let view = to_view(&parse(&body()));
        assert_eq!(view.turns().count(), 2);
        assert_eq!(view.turns().next().unwrap().role, Role::User);
        assert_eq!(view.turns().next().unwrap().text, "build a thing");
        assert_eq!(view.turns().nth(1).unwrap().role, Role::Assistant);
        // Two assistant messages collapsed into one turn.
        assert!(view.turns().nth(1).unwrap().text.contains("Listing files."));
        assert!(view.turns().nth(1).unwrap().text.contains("Done."));
    }

    #[test]
    fn assistant_turn_chains_to_user() {
        let view = to_view(&parse(&body()));
        assert_eq!(
            view.turns().nth(1).unwrap().parent_id.as_deref(),
            Some(view.turns().next().unwrap().id.as_str())
        );
    }

    #[test]
    fn tool_calls_paired_with_results() {
        let view = to_view(&parse(&body()));
        let tools = &view.turns().nth(1).unwrap().tool_uses;
        assert_eq!(tools.len(), 2);
        let shell = tools.iter().find(|t| t.name == "bash").unwrap();
        assert_eq!(shell.category, Some(ToolCategory::Shell));
        // Result content comes from the nested `result.content` object.
        assert_eq!(shell.result.as_ref().unwrap().content, "a.rs");
        assert!(!shell.result.as_ref().unwrap().is_error);
    }

    #[test]
    fn assistant_reasoning_becomes_thinking() {
        let view = to_view(&parse(&body()));
        assert_eq!(
            view.turns().nth(1).unwrap().thinking.as_deref(),
            Some("Let me look at the files.")
        );
    }

    #[test]
    fn output_tokens_summed_when_no_shutdown() {
        // Same as body() but without session.shutdown: total falls back to the
        // sum of per-message outputTokens (50 + 20).
        let body = [
            r#"{"type":"assistant.turn_start","data":{}}"#,
            r#"{"type":"assistant.message","timestamp":"2026-06-30T10:00:03.000Z","data":{"content":"a","outputTokens":50}}"#,
            r#"{"type":"assistant.message","timestamp":"2026-06-30T10:00:08.000Z","data":{"content":"b","outputTokens":20}}"#,
            r#"{"type":"assistant.turn_end","data":{}}"#,
        ]
        .join("\n");
        let u = to_view(&parse(&body)).total_usage.unwrap();
        assert_eq!(u.output_tokens, Some(70));
        assert_eq!(u.input_tokens, None);
    }

    #[test]
    fn session_start_context_git_is_primary_over_workspace() {
        let body = [
            r#"{"type":"session.start","data":{"copilotVersion":"1.0.67","context":{"cwd":"/ctx/dir","gitRoot":"/ctx/dir","repository":"acme/demo","branch":"ctx-branch","headCommit":"ctxsha"}}}"#,
            r#"{"type":"user.message","data":{"content":"hi"}}"#,
        ]
        .join("\n");
        let mut session = parse(&body);
        // Conflicting workspace.yaml — session.start context must win.
        session.workspace = Some(crate::types::Workspace {
            git_root: Some("/ws/dir".into()),
            repository: Some("other/repo".into()),
            branch: Some("ws-branch".into()),
            revision: Some("wssha".into()),
        });
        let base = to_view(&session).base.unwrap();
        assert_eq!(base.working_dir.as_deref(), Some("/ctx/dir"));
        assert_eq!(base.vcs_branch.as_deref(), Some("ctx-branch"));
        assert_eq!(base.vcs_revision.as_deref(), Some("ctxsha"));
        assert_eq!(base.vcs_remote.as_deref(), Some("acme/demo"));
    }

    #[test]
    fn file_write_produces_mutation_with_raw_diff() {
        let view = to_view(&parse(&body()));
        let fm = view
            .turns()
            .nth(1)
            .unwrap()
            .file_mutations
            .iter()
            .find(|f| f.path == "a.rs")
            .expect("file mutation for a.rs");
        assert_eq!(fm.operation.as_deref(), Some("add"));
        assert_eq!(fm.tool_id.as_deref(), Some("c2"));
        assert!(fm.raw_diff.as_ref().unwrap().contains("+fn main() {}"));
        assert_eq!(view.files_changed, vec!["a.rs".to_string()]);
    }

    #[test]
    fn total_usage_from_shutdown() {
        let view = to_view(&parse(&body()));
        let u = view.total_usage.unwrap();
        assert_eq!(u.input_tokens, Some(1200));
        assert_eq!(u.output_tokens, Some(340));
    }

    #[test]
    fn shutdown_totals_settle_on_the_last_assistant_turn() {
        // The accounting contract: the turns' usage sums to the session
        // total. Input/cache are reported only by session.shutdown, so they
        // sit on the last assistant turn (verbatim); each turn keeps its own
        // output, and the shutdown's output (already reported per message)
        // is not added again.
        let body = [
            r#"{"type":"user.message","timestamp":"2026-06-30T10:00:01.000Z","data":{"content":"go"}}"#,
            r#"{"type":"assistant.turn_start","data":{}}"#,
            r#"{"type":"assistant.message","timestamp":"2026-06-30T10:00:03.000Z","data":{"content":"a","outputTokens":50}}"#,
            r#"{"type":"assistant.turn_end","data":{}}"#,
            r#"{"type":"user.message","timestamp":"2026-06-30T10:00:05.000Z","data":{"content":"more"}}"#,
            r#"{"type":"assistant.turn_start","data":{}}"#,
            r#"{"type":"assistant.message","timestamp":"2026-06-30T10:00:08.000Z","data":{"content":"b","outputTokens":20}}"#,
            r#"{"type":"assistant.turn_end","data":{}}"#,
            r#"{"type":"user.message","timestamp":"2026-06-30T10:00:09.000Z","data":{"content":"thanks"}}"#,
            r#"{"type":"session.shutdown","timestamp":"2026-06-30T10:00:10.000Z","data":{"tokenDetails":{"input":{"tokenCount":800},"cache_read":{"tokenCount":9000},"cache_write":{"tokenCount":1500},"output":{"tokenCount":70}}}}"#,
        ]
        .join("\n");
        let view = to_view(&parse(&body));
        let usage: Vec<_> = view.turns().map(|t| t.token_usage.clone()).collect();
        let first = usage[1].as_ref().expect("first assistant turn");
        assert_eq!(
            (
                first.output_tokens,
                first.input_tokens,
                first.cache_read_tokens
            ),
            (Some(50), None, None)
        );
        let last = usage[3].as_ref().expect("last assistant turn");
        assert_eq!(last.output_tokens, Some(20));
        assert_eq!(last.input_tokens, Some(800));
        assert_eq!(last.cache_read_tokens, Some(9000));
        assert_eq!(last.cache_write_tokens, Some(1500));
        assert!(usage[4].is_none(), "the trailing user turn carries none");

        let mut summed = None;
        for u in usage.into_iter().flatten() {
            merge_turn_usage(&mut summed, Some(u));
        }
        assert_eq!(summed, view.total_usage);
        assert_eq!(view.total_usage.unwrap().output_tokens, Some(70));
    }

    #[test]
    fn shutdown_fills_input_cache_when_per_message_output_present() {
        // Per-message `outputTokens` sum to a session output, but the real
        // input/cache totals only exist on `session.shutdown.tokenDetails`.
        // The total must keep the summed output AND pick up input/cache from
        // the shutdown (not drop them because `summed` is Some).
        let body = [
            r#"{"type":"assistant.turn_start","data":{}}"#,
            r#"{"type":"assistant.message","timestamp":"2026-06-30T10:00:03.000Z","data":{"content":"a","outputTokens":50}}"#,
            r#"{"type":"assistant.message","timestamp":"2026-06-30T10:00:08.000Z","data":{"content":"b","outputTokens":20}}"#,
            r#"{"type":"assistant.turn_end","data":{}}"#,
            r#"{"type":"session.shutdown","timestamp":"2026-06-30T10:00:10.000Z","data":{"tokenDetails":{"input":{"tokenCount":800},"cache_read":{"tokenCount":9000},"cache_write":{"tokenCount":1500},"output":{"tokenCount":70}}}}"#,
        ]
        .join("\n");
        let u = to_view(&parse(&body)).total_usage.unwrap();
        assert_eq!(u.output_tokens, Some(70), "output from per-message sum");
        assert_eq!(u.input_tokens, Some(800), "input from shutdown");
        assert_eq!(u.cache_read_tokens, Some(9000), "cache_read from shutdown");
        assert_eq!(
            u.cache_write_tokens,
            Some(1500),
            "cache_write from shutdown"
        );
    }

    #[test]
    fn view_metadata_populated() {
        let view = to_view(&parse(&body()));
        assert_eq!(view.provider_id.as_deref(), Some("copilot"));
        assert_eq!(
            view.base.as_ref().unwrap().working_dir.as_deref(),
            Some("/tmp/proj")
        );
        let p = view.producer.as_ref().unwrap();
        assert_eq!(p.name, "copilot-cli");
        assert_eq!(p.version.as_deref(), Some("1.0.66"));
    }

    #[test]
    fn workspace_yaml_populates_base_git_context() {
        let mut session = parse(&body());
        session.workspace = Some(crate::types::Workspace {
            git_root: Some("/tmp/proj".into()),
            repository: Some("git@github.com:o/r.git".into()),
            branch: Some("feature/x".into()),
            revision: Some("abc123".into()),
        });
        let view = to_view(&session);
        let base = view.base.as_ref().unwrap();
        // cwd from session.start still wins for working_dir.
        assert_eq!(base.working_dir.as_deref(), Some("/tmp/proj"));
        assert_eq!(base.vcs_branch.as_deref(), Some("feature/x"));
        assert_eq!(base.vcs_remote.as_deref(), Some("git@github.com:o/r.git"));
        assert_eq!(base.vcs_revision.as_deref(), Some("abc123"));
    }

    #[test]
    fn base_uses_git_root_when_no_cwd() {
        // A session with no session.start (no cwd) but a workspace git root.
        let mut session = parse("{\"type\":\"user.message\",\"data\":{\"text\":\"hi\"}}");
        session.workspace = Some(crate::types::Workspace {
            git_root: Some("/repo/root".into()),
            branch: Some("main".into()),
            ..Default::default()
        });
        let view = to_view(&session);
        let base = view.base.as_ref().unwrap();
        assert_eq!(base.working_dir.as_deref(), Some("/repo/root"));
        assert_eq!(base.vcs_branch.as_deref(), Some("main"));
    }

    #[test]
    fn subagent_becomes_delegation() {
        let body = [
            r#"{"type":"assistant.turn_start","data":{}}"#,
            r#"{"type":"subagent.started","timestamp":"2026-06-30T10:00:02.000Z","data":{"id":"sub-1","prompt":"do research"}}"#,
            r#"{"type":"subagent.completed","timestamp":"2026-06-30T10:00:09.000Z","data":{"id":"sub-1","result":"found it"}}"#,
            r#"{"type":"assistant.turn_end","data":{}}"#,
        ]
        .join("\n");
        let view = to_view(&parse(&body));
        let d = &view.turns().next().unwrap().delegations[0];
        assert_eq!(d.agent_id, "sub-1");
        assert_eq!(d.prompt, "do research");
        assert_eq!(d.result.as_deref(), Some("found it"));
    }

    #[test]
    fn hooks_and_skills_become_events() {
        let body = [
            r#"{"type":"hook.start","timestamp":"2026-06-30T10:00:00.000Z","data":{"name":"fmt"}}"#,
            r#"{"type":"skill.invoked","timestamp":"2026-06-30T10:00:01.000Z","data":{"skill":"x"}}"#,
        ]
        .join("\n");
        let view = to_view(&parse(&body));
        assert_eq!(view.events().count(), 2);
        assert_eq!(view.events().next().unwrap().event_type, "hook.start");
        assert_eq!(view.events().nth(1).unwrap().event_type, "skill.invoked");
    }

    #[test]
    fn category_classifies_common_names() {
        assert_eq!(tool_category("run_in_terminal"), Some(ToolCategory::Shell));
        assert_eq!(tool_category("read_file"), Some(ToolCategory::FileRead));
        assert_eq!(tool_category("create_file"), Some(ToolCategory::FileWrite));
        assert_eq!(tool_category("grep_search"), Some(ToolCategory::FileSearch));
        assert_eq!(tool_category("web_fetch"), Some(ToolCategory::Network));
        assert_eq!(tool_category("totally_unknown_xyz"), None);
    }

    #[test]
    fn tool_pairing_without_ids_does_not_double_count() {
        // The reverse-engineered schema may omit a correlation id on tool
        // events; start/complete must still collapse to ONE invocation.
        let body = [
            r#"{"type":"assistant.turn_start","data":{}}"#,
            r#"{"type":"tool.execution_start","data":{"name":"shell","args":{"command":"ls"}}}"#,
            r#"{"type":"tool.execution_complete","data":{"name":"shell","args":{"command":"ls"},"success":true,"output":"a.rs"}}"#,
            r#"{"type":"assistant.turn_end","data":{}}"#,
        ]
        .join("\n");
        let view = to_view(&parse(&body));
        let tools = &view.turns().next().unwrap().tool_uses;
        assert_eq!(
            tools.len(),
            1,
            "id-less start/complete must not double-count"
        );
        assert_eq!(tools[0].result.as_ref().unwrap().content, "a.rs");
    }

    #[test]
    fn file_write_without_id_has_single_mutation() {
        let body = [
            r#"{"type":"assistant.turn_start","data":{}}"#,
            r#"{"type":"tool.execution_start","data":{"name":"create_file","args":{"path":"a.rs","content":"fn main() {}\n"}}}"#,
            r#"{"type":"tool.execution_complete","data":{"name":"create_file","args":{"path":"a.rs","content":"fn main() {}\n"},"success":true}}"#,
            r#"{"type":"assistant.turn_end","data":{}}"#,
        ]
        .join("\n");
        let view = to_view(&parse(&body));
        assert_eq!(view.turns().next().unwrap().tool_uses.len(), 1);
        assert_eq!(
            view.turns().next().unwrap().file_mutations.len(),
            1,
            "id-less file write must not duplicate the mutation"
        );
        assert_eq!(view.files_changed, vec!["a.rs".to_string()]);
    }

    #[test]
    fn tool_pairing_with_ids_still_works() {
        // Regression guard: explicit ids remain authoritative.
        let view = to_view(&parse(&body()));
        let shell = view
            .turns()
            .nth(1)
            .unwrap()
            .tool_uses
            .iter()
            .find(|t| t.name == "bash")
            .unwrap();
        assert_eq!(shell.result.as_ref().unwrap().content, "a.rs");
        // body() has two id-bearing tool calls: bash + create_file.
        assert_eq!(view.turns().nth(1).unwrap().tool_uses.len(), 2);
    }
}
