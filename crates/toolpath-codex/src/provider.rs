//! Implementation of `toolpath-convo` traits for Codex sessions.
//!
//! The hard part is mapping Codex's **streaming** event model onto
//! `toolpath_convo::Turn`, which is message-shaped. The approach:
//!
//! 1. Walk the rollout lines in order.
//! 2. `response_item.message` creates a new `Turn`. Role/content are
//!    mapped straightforwardly; `developer` becomes `Role::System`.
//! 3. `response_item.reasoning` is buffered and attached to the next
//!    assistant turn's `thinking` field.
//! 4. `response_item.function_call` / `custom_tool_call` attach to the
//!    **current turn** (or a synthetic carrier if no message preceded
//!    them) as `ToolInvocation` entries. Output is back-filled when we
//!    see the matching `*_output` by `call_id`.
//! 5. `event_msg.exec_command_end` enriches the already-emitted tool
//!    invocation with the exit code / stdout / stderr.
//! 6. `event_msg.patch_apply_end` is captured on the current turn's
//!    `extra["codex"]["patch_changes"]` — the derive layer consumes it
//!    for file-artifact sibling changes.
//! 7. Token accounting. `turn_context` / `task_started` open an API round
//!    (`turn_id`); assistant turns in it share that ID as `Turn.group_id`.
//!    `event_msg.token_count` carries the SESSION-cumulative
//!    `total_token_usage`; each step's spend is the increase since the
//!    previous count — differencing the cumulative is dedup-safe (Codex
//!    emits each count twice; a repeated total is a 0 delta) where summing
//!    `last_token_usage` would double. Each delta is attributed to the step
//!    it follows (`Turn.attributed_token_usage`); `finalize_usage` then
//!    sets each group's total `Turn.token_usage` to the sum of its
//!    attributions, on the group's final turn — one source of truth, so
//!    `Σ token_usage == Σ attributed ==` session total.
//! 8. Everything else (`task_started`, `task_complete`, `turn_context`,
//!    `user_message`/`agent_message` duplicates, unknown events) lands
//!    in `ConversationView.items` as a typed [`ConversationEvent`], at
//!    its rollout position among the turns.

use std::collections::HashMap;

use crate::io::ConvoIO;
use crate::types::{
    EventMsg, ExecCommandEnd, Message, PatchApplyEnd, PatchChange, ResponseItem, RolloutItem,
    Session, TokenCountInfo,
};
use serde_json::Value;
use toolpath_convo::{
    ConversationEvent, ConversationMeta, ConversationProvider, ConversationView, ConvoError,
    EnvironmentSnapshot, FileMutation, Item, ProducerInfo, Role, SessionBase, TokenUsage,
    ToolCategory, ToolInvocation, ToolResult, Turn,
};

/// Provider for Codex sessions.
#[derive(Debug, Clone, Default)]
pub struct CodexConvo {
    io: ConvoIO,
}

impl CodexConvo {
    pub fn new() -> Self {
        Self { io: ConvoIO::new() }
    }

    pub fn with_resolver(resolver: crate::paths::PathResolver) -> Self {
        Self {
            io: ConvoIO::with_resolver(resolver),
        }
    }

    pub fn io(&self) -> &ConvoIO {
        &self.io
    }

    pub fn resolver(&self) -> &crate::paths::PathResolver {
        self.io.resolver()
    }

    /// Read one session into a [`Session`] struct (raw lines).
    pub fn read_session(&self, session_id: &str) -> crate::Result<Session> {
        self.io.read_session(session_id)
    }

    /// List all sessions, newest first.
    pub fn list_sessions(&self) -> crate::Result<Vec<crate::types::SessionMetadata>> {
        self.io.list_sessions()
    }

    /// List every session id, newest first, without reading any files.
    pub fn list_session_ids(&self) -> crate::Result<Vec<String>> {
        self.io.list_session_ids()
    }

    /// Most recent session (by last activity), if any.
    pub fn most_recent_session(&self) -> crate::Result<Option<Session>> {
        let metas = self.list_sessions()?;
        match metas.first() {
            Some(m) => Ok(Some(self.read_session(&m.id)?)),
            None => Ok(None),
        }
    }

    /// Read all sessions into memory (expensive on large histories).
    pub fn read_all_sessions(&self) -> crate::Result<Vec<Session>> {
        let metas = self.list_sessions()?;
        let mut out = Vec::with_capacity(metas.len());
        for m in metas {
            match self.read_session(&m.id) {
                Ok(s) => out.push(s),
                Err(e) => eprintln!("Warning: could not read session {}: {}", m.id, e),
            }
        }
        Ok(out)
    }
}

// ── Tool classification ─────────────────────────────────────────────

/// Classify a Codex tool name into toolpath's category ontology.
pub fn tool_category(name: &str) -> Option<ToolCategory> {
    match name {
        "read_file" | "read_many_files" | "list_dir" | "view_image" | "mcp_resource" => {
            Some(ToolCategory::FileRead)
        }
        "glob" | "grep_search" | "search_file_content" | "tool_search" | "tool_suggest" => {
            Some(ToolCategory::FileSearch)
        }
        "write_file" | "apply_patch" | "replace" | "edit" => Some(ToolCategory::FileWrite),
        "shell" | "exec_command" | "unified_exec" | "write_stdin" | "js_repl" => {
            Some(ToolCategory::Shell)
        }
        "web_fetch" | "web_search" | "google_web_search" => Some(ToolCategory::Network),
        "spawn_agent" | "close_agent" | "wait_agent" | "resume_agent" | "send_message"
        | "followup_task" | "list_agents" | "agent_jobs" | "task" => Some(ToolCategory::Delegation),
        _ => None,
    }
}

/// Reverse of [`tool_category`]: pick Codex's preferred native tool name
/// for a generic [`ToolCategory`], using call args to disambiguate.
///
/// Used by [`crate::project::CodexProjector`] when projecting tool calls
/// from foreign harnesses. Notably, FileWrite always maps to `write_file`
/// (not `apply_patch`) — `apply_patch` takes a free-form V4A patch
/// string rather than JSON args, so projecting JSON-shape edits as
/// `apply_patch` would emit a malformed CustomToolCall. Same-harness
/// round-trips preserve the source name verbatim before reaching this
/// fallback.
pub fn native_name(category: ToolCategory, args: &Value) -> Option<&'static str> {
    match category {
        ToolCategory::Shell => Some("exec_command"),
        ToolCategory::FileRead => Some(if args.get("file_paths").is_some() {
            "read_many_files"
        } else if args.get("path").is_some() && args.get("file_path").is_none() {
            "list_dir"
        } else {
            "read_file"
        }),
        ToolCategory::FileSearch => Some(if args.get("pattern").is_some() {
            "grep_search"
        } else {
            "glob"
        }),
        ToolCategory::FileWrite => Some("write_file"),
        ToolCategory::Network => Some(if args.get("url").is_some() {
            "web_fetch"
        } else {
            "web_search"
        }),
        ToolCategory::Delegation => Some("spawn_agent"),
    }
}

// ── Session → ConversationView ─────────────────────────────────────

/// Convert a parsed Codex [`Session`] to the provider-agnostic
/// [`ConversationView`] shape.
pub fn to_view(session: &Session) -> ConversationView {
    let mut builder = Builder::default();
    builder.set_session(&session.id);
    let mut events = Vec::new();
    for line in &session.lines {
        if let Some(Pushed::Event { after, event }) = builder.line(line) {
            events.push((after, event));
        }
    }
    builder.finish(session, events)
}

/// Convert one rollout line to a "best-effort" `Turn`, if it carries
/// one. Used by consumers who want per-line processing without the
/// cross-line assembly that [`to_view`] does.
pub fn to_turn(line_payload: &ResponseItem) -> Option<Turn> {
    if let ResponseItem::Message(m) = line_payload {
        Some(message_to_turn(m, "", None, None))
    } else {
        None
    }
}

/// The fold from rollout lines to a view, one line at a time. Each line
/// returns what it pushed ([`Pushed`]): a whole read keeps the events and
/// [`finish`](Self::finish)es the builder with them; the watcher sends what
/// each poll's lines pushed and [`render`](Self::render)s the turns that
/// changed, which come to what `finish` would give for them.
/// Everything a turn's place decides (its id, its parent, an event's id)
/// is fixed when it is pushed.
#[derive(Debug, Default)]
pub(crate) struct Builder {
    turns: Vec<Turn>,
    /// Whether each turn of `turns` reaches the view, decided when it is
    /// pushed (see `push_turn`).
    kept: Vec<bool>,
    /// Plaintext reasoning summaries (rare — only in configurations where
    /// OpenAI exposes public reasoning). These land on `Turn.thinking`.
    pending_reasoning_plaintext: Vec<String>,
    /// The current API round (Codex "turn"), from `turn_context` /
    /// `task_started`. Assistant turns emitted during a round share it as
    /// their `group_id`.
    current_round_id: Option<String>,
    /// Per-step spend awaiting an assistant turn to attach to (a token_count
    /// arriving before this round's first assistant turn exists).
    pending_attributed: Option<TokenUsage>,
    working_dir: Option<String>,
    current_model: Option<String>,
    call_index: HashMap<String, (usize, usize)>,
    total_usage: TokenUsage,
    total_usage_set: bool,
    files_changed_order: Vec<String>,
    files_changed_seen: std::collections::HashSet<String>,
    /// Kept turns so far, for the synthetic ids of turns with none.
    surviving: usize,
    /// Every item id given so far, for telling events apart.
    item_ids: std::collections::HashSet<String>,
    /// The id of the last item pushed: the next one's parent (Codex records
    /// no linkage, so the chain is the rollout order).
    last_item_id: Option<String>,
    /// Calls whose output line has been read: only the first is read for
    /// background work.
    answered: std::collections::HashSet<String>,
    tracker: crate::background::Tracker,
    /// Rounds begun or ended so far, and the round each turn was pushed in
    /// or last had background work end in: a turn of an earlier round gets
    /// no more exec or patch ends.
    epoch: usize,
    turn_epoch: Vec<usize>,
    /// Turn indices of assistant turns, in order.
    assistants: Vec<usize>,
    /// Events pushed so far.
    event_count: usize,
    /// Turns whose background work a line changed, since
    /// [`Self::take_touched`] was last called.
    touched: Vec<usize>,
    /// The session's id, as [`crate::RolloutReader`] reads it: the first
    /// line's `session_meta` id, else what the caller set from the file
    /// name. Every turn carries it ([`Turn::session_id`]).
    session: Option<String>,
    /// Lines read so far.
    lines: usize,
    /// The ordinal the next piece of work each call launches under each
    /// id gets ([`toolpath_convo::BackgroundWork::ordinal`]): counted at
    /// launch, never lowered, so a piece taken back leaves its ordinal
    /// spent.
    ordinals: HashMap<(String, String), u32>,
}

/// The item a rollout line pushed, when it pushed one: at most one per
/// line.
#[derive(Debug)]
pub(crate) enum Pushed {
    /// The kept turn at this index.
    Turn(usize),
    /// An event, after the first `after` turns pushed (kept or not): where
    /// [`Builder::finish`] merges it back among the turns, so the view
    /// keeps the rollout's interleaving.
    Event {
        after: usize,
        event: ConversationEvent,
    },
}

impl Builder {
    /// Set the session's id as the file names it, for a rollout whose
    /// first line is no `session_meta` naming it; the first line's id
    /// wins.
    pub(crate) fn set_session(&mut self, id: &str) {
        if self.lines == 0 {
            self.session = Some(id.to_string());
        }
    }

    /// Give an event its id and parent, as the next item.
    ///
    /// `<event_type>-<timestamp>` collides when codex emits two events of
    /// the same type at the same timestamp (rare but real): a repeat is
    /// suffixed with its position among the events.
    fn push_event(&mut self, mut event: ConversationEvent) -> Pushed {
        if !self.item_ids.insert(event.id.clone()) {
            event.id = format!("{}-{:04}", event.id, self.event_count);
            self.item_ids.insert(event.id.clone());
        }
        self.event_count += 1;
        event.parent_id = self.last_item_id.replace(event.id.clone());
        Pushed::Event {
            after: self.turns.len(),
            event,
        }
    }

    /// Read one rollout line; what it pushed, if anything.
    pub(crate) fn line(&mut self, line: &crate::types::RolloutLine) -> Option<Pushed> {
        self.lines += 1;
        if self.lines == 1
            && line.kind == "session_meta"
            && let Some(id) = line.payload.get("id").and_then(|v| v.as_str())
        {
            self.session = Some(id.to_string());
        }
        let pushed = match line.item() {
            RolloutItem::SessionMeta(m) => {
                self.working_dir = Some(m.cwd.to_string_lossy().to_string());
                self.tracker.session(&line.payload);
                self.push_event(event_from_raw(
                    &line.timestamp,
                    "session_meta",
                    &line.payload,
                ))
            }
            RolloutItem::TurnContext(tc) => {
                self.start_round(&tc.turn_id);
                if let Some(m) = &tc.model {
                    self.current_model = Some(m.clone());
                }
                let wd = tc.cwd.to_string_lossy().to_string();
                if !wd.is_empty() {
                    self.working_dir = Some(wd);
                }
                self.push_event(event_from_raw(
                    &line.timestamp,
                    "turn_context",
                    &line.payload,
                ))
            }
            RolloutItem::ResponseItem(ri) => {
                return self.handle_response_item(&line.timestamp, ri);
            }
            RolloutItem::EventMsg(ev) => self.handle_event_msg(&line.timestamp, ev, &line.payload),
            RolloutItem::SessionState(payload) => {
                self.push_event(event_from_raw(&line.timestamp, "session_state", &payload))
            }
            RolloutItem::Compacted(payload) => {
                // Context-compaction markers ride as generic events for
                // now; typed boundary support builds on this in the
                // compaction-provenance work.
                self.push_event(event_from_raw(&line.timestamp, "compacted", &payload))
            }
            RolloutItem::Unknown { kind, payload } => {
                if kind == "inter_agent_communication" {
                    let effects = self.tracker.communication(&payload, &line.timestamp);
                    self.apply(effects);
                }
                self.push_event(event_from_raw(&line.timestamp, &kind, &payload))
            }
        };
        Some(pushed)
    }

    /// The view of every line read.
    /// `events` are the events [`Self::line`] pushed, with their `after`.
    pub(crate) fn finish(
        mut self,
        session: &Session,
        events: Vec<(usize, ConversationEvent)>,
    ) -> ConversationView {
        // Compute message-group totals from per-step attributions.
        self.finalize_usage();

        // Path-level base context from session_meta (cwd + git).
        let meta = session.meta();
        let base = {
            let wd = meta
                .as_ref()
                .map(|m| m.cwd.to_string_lossy().to_string())
                .filter(|s| !s.is_empty())
                .or_else(|| self.working_dir.clone());
            let git = meta.as_ref().and_then(|m| m.git.as_ref());
            let revision = git.and_then(|g| g.commit_hash.clone());
            let branch = git.and_then(|g| g.branch.clone());
            let remote = git.and_then(|g| g.repository_url.clone());
            if wd.is_some() || revision.is_some() || branch.is_some() || remote.is_some() {
                Some(SessionBase {
                    working_dir: wd,
                    vcs_revision: revision,
                    vcs_branch: branch,
                    vcs_remote: remote,
                })
            } else {
                None
            }
        };

        // Producer (originator + cli_version) lifts onto the typed view
        // field. `model_provider` already lives on each assistant
        // `ActorDefinition.provider`. Codex's `source` and `forked_from_id`
        // are wire-level fields with no cross-harness analog — the codex
        // projector hard-codes defaults on the return path, so we let them
        // drop on this side.
        let producer = meta.as_ref().map(|m| ProducerInfo {
            name: m.originator.clone(),
            version: Some(m.cli_version.clone()),
        });

        // Empty turns are dropped through the keep-mask fixed at push time
        // rather than `retain`-ed, so the event watermarks (which index the
        // unfiltered turn stream) stay valid.
        let keep = std::mem::take(&mut self.kept);

        // A delegation-type tool call (`spawn_agent`) is the turn's delegation. Built here, after
        // every output has been attached, so the delegation carries its result.
        for t in self.turns.iter_mut() {
            t.delegations = t
                .tool_uses
                .iter()
                .filter_map(ToolInvocation::as_delegation)
                .collect();
        }

        // Merge the two streams back into rollout order. An event's
        // watermark `w` means it arrived after turn `w - 1` and before
        // turn `w`, so it flushes ahead of turn `w`; events past the last
        // turn drain at the end. Watermarks are nondecreasing (both vecs
        // are append-only), so a single forward pass suffices.
        let mut items: Vec<Item> = Vec::with_capacity(self.turns.len() + events.len());
        let mut events = events.into_iter().peekable();
        for (idx, turn) in self.turns.into_iter().enumerate() {
            while events.peek().is_some_and(|(w, _)| *w <= idx) {
                items.push(Item::Event(events.next().unwrap().1));
            }
            if !keep[idx] {
                continue;
            }
            items.push(Item::Turn(turn));
        }
        items.extend(events.map(|(_, e)| Item::Event(e)));

        ConversationView {
            id: session.id.clone(),
            started_at: session.started_at(),
            last_activity: session.last_activity(),
            items,
            total_usage: if self.total_usage_set {
                Some(self.total_usage)
            } else {
                None
            },
            provider_id: Some("codex".into()),
            files_changed: self.files_changed_order,
            session_ids: vec![],
            base,
            producer,
        }
    }

    fn handle_response_item(&mut self, timestamp: &str, ri: ResponseItem) -> Option<Pushed> {
        match ri {
            ResponseItem::Message(msg) => {
                let turn = message_to_turn(
                    &msg,
                    timestamp,
                    self.working_dir.as_deref(),
                    self.current_model.as_deref(),
                );
                self.push_turn(turn)
            }
            ResponseItem::Reasoning(r) => {
                // Plaintext content (rare) → Turn.thinking.
                if let Some(Value::Array(arr)) = r.content.as_ref() {
                    for v in arr {
                        if let Some(s) = v.get("text").and_then(|t| t.as_str()) {
                            self.pending_reasoning_plaintext.push(s.to_string());
                        }
                    }
                }
                // Plaintext summary items — same treatment.
                for v in &r.summary {
                    if let Some(s) = v.get("text").and_then(|t| t.as_str()) {
                        self.pending_reasoning_plaintext.push(s.to_string());
                    }
                }
                None
            }
            ResponseItem::FunctionCall(fc) => {
                let name = fc.name.clone();
                let input = fc.arguments_as_json();
                let input = if input.is_null() {
                    Value::String(fc.arguments.clone())
                } else {
                    input
                };
                self.attach_tool_call(timestamp, fc.call_id, name, input)
            }
            ResponseItem::FunctionCallOutput(out) => {
                let is_error = out
                    .extra
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.attach_tool_output(timestamp, &out.call_id, &out.output, is_error);
                None
            }
            ResponseItem::CustomToolCall(ct) => {
                let input = Value::String(ct.input.clone());
                self.attach_tool_call(timestamp, ct.call_id, ct.name, input)
            }
            ResponseItem::CustomToolCallOutput(out) => {
                let is_error = out
                    .extra
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.attach_tool_output(timestamp, &out.call_id, &out.output, is_error);
                None
            }
            ResponseItem::Other { kind, payload } => Some(self.push_event(ConversationEvent {
                id: synthetic_event_id(timestamp, &kind),
                timestamp: timestamp.to_string(),
                parent_id: None,
                event_type: format!("response_item.{}", kind),
                data: data_from_value(&payload),
            })),
        }
    }

    fn handle_event_msg(&mut self, timestamp: &str, ev: EventMsg, raw_payload: &Value) -> Pushed {
        match ev {
            EventMsg::TokenCount(tc) => {
                if let Some(info) = tc.info.as_ref() {
                    // `total_token_usage` is the SESSION-cumulative counter;
                    // the spend of the step that just completed is the
                    // increase since the previous count. Differencing the
                    // cumulative (not summing `last_token_usage`) is
                    // dedup-safe: Codex emits each token_count twice, so a
                    // repeated total contributes a 0 delta instead of
                    // double-counting. The delta accrues to the round total
                    // (a per-step `token_usage` sum can't exceed it) and is
                    // attributed to the step it follows — for Codex every
                    // field is per-step, since each call re-sends context.
                    let prev_total = self.total_usage.clone();
                    apply_token_count(&mut self.total_usage, info);
                    self.total_usage_set = true;
                    let delta = usage_delta(&self.total_usage, &prev_total);
                    if !is_usage_zero(&delta) {
                        self.attribute_delta(delta);
                    }
                }
                self.push_event(event_from_raw(timestamp, "token_count", raw_payload))
            }
            EventMsg::ExecCommandEnd(exec) => {
                self.apply_exec_command_end(&exec);
                self.push_event(event_from_raw(timestamp, "exec_command_end", raw_payload))
            }
            EventMsg::PatchApplyEnd(patch) => {
                self.apply_patch_apply_end(&patch);
                self.push_event(event_from_raw(timestamp, "patch_apply_end", raw_payload))
            }
            EventMsg::TaskStarted(payload) => {
                if let Some(tid) = payload.get("turn_id").and_then(|v| v.as_str()) {
                    self.start_round(tid);
                }
                self.push_event(event_from_raw(timestamp, "task_started", raw_payload))
            }
            EventMsg::TaskComplete(_) => {
                // Round over: anything after the boundary is outside the
                // round, so the grouping key resets. Totals are computed
                // once in `finalize_usage`.
                self.current_round_id = None;
                self.epoch += 1;
                self.push_event(event_from_raw(timestamp, "task_complete", raw_payload))
            }
            EventMsg::AgentMessage(_) | EventMsg::UserMessage(_) => {
                self.push_event(event_from_raw(timestamp, ev.kind(), raw_payload))
            }
            EventMsg::Other { kind, payload } => {
                if kind == "item_completed" {
                    let effects = self.tracker.item_completed(&payload, timestamp);
                    self.apply(effects);
                }
                self.push_event(event_from_raw(timestamp, &kind, &payload))
            }
        }
    }

    /// Set what the background fold says on the calls it names. A piece
    /// of work is named by its call and its id; where a call holds two
    /// under one id (Codex gives a spent process id to a new process),
    /// an end is for the one launched last that has no end, and a taking
    /// back for the one launched last that has an end or has none, as the
    /// effect says.
    fn apply(&mut self, effects: Vec<crate::background::Effect>) {
        use crate::background::Effect;
        for effect in effects {
            let call = match &effect {
                Effect::Launch { call, .. }
                | Effect::Finish { call, .. }
                | Effect::Retract { call, .. } => call,
            };
            let Some((turn_idx, tool_idx)) = self.call_index.get(call).copied() else {
                continue;
            };
            let Some(inv) = self.turns[turn_idx].tool_uses.get_mut(tool_idx) else {
                continue;
            };
            match effect {
                Effect::Launch { call, mut work } => {
                    let next = self.ordinals.entry((call, work.id.clone())).or_insert(0);
                    work.ordinal = *next;
                    *next += 1;
                    work.label = work
                        .label
                        .or_else(|| crate::background::label_for(&inv.name, &inv.input));
                    inv.background.push(work);
                    self.touched.push(turn_idx);
                }
                Effect::Finish { id, finish, .. } => {
                    if let Some(work) = inv
                        .background
                        .iter_mut()
                        .rev()
                        .find(|work| work.id == id && work.finished.is_none())
                    {
                        work.finished = Some(finish);
                        self.touched.push(turn_idx);
                        // Codex writes a process's `exec_command_end` at
                        // its exit, which the record read now may have
                        // beaten: the turn is held through this round.
                        self.turn_epoch[turn_idx] = self.epoch;
                    }
                }
                Effect::Retract { id, ended, .. } => {
                    if let Some(at) = inv
                        .background
                        .iter()
                        .rposition(|work| work.id == id && work.finished.is_some() == ended)
                    {
                        inv.background.remove(at);
                        self.touched.push(turn_idx);
                    }
                }
            }
        }
    }

    /// Attach a call to the latest assistant turn, or to a turn of its own,
    /// which it returns as pushed.
    fn attach_tool_call(
        &mut self,
        timestamp: &str,
        call_id: String,
        name: String,
        input: Value,
    ) -> Option<Pushed> {
        let category = tool_category(&name);
        self.tracker.call(
            &call_id,
            &name,
            &input,
            self.current_round_id.as_deref(),
            timestamp,
        );
        let invocation = ToolInvocation::new(call_id.clone(), name, input).with_category(category);

        let (turn_idx, tool_idx, pushed) = match self.last_assistant_turn_index() {
            Some(idx) if self.kept[idx] => {
                self.turns[idx].tool_uses.push(invocation);
                (idx, self.turns[idx].tool_uses.len() - 1, None)
            }
            // No turn yet, or the latest one was dropped as empty when it was
            // pushed: the call opens a synthetic assistant turn of its own.
            _ => {
                let mut t = synthetic_assistant_turn(
                    timestamp,
                    self.working_dir.as_deref(),
                    self.current_model.as_deref(),
                );
                t.tool_uses.push(invocation);
                let pushed = self.push_turn(t);
                (self.turns.len() - 1, 0, pushed)
            }
        };
        self.call_index.insert(call_id, (turn_idx, tool_idx));
        pushed
    }

    fn attach_tool_output(&mut self, timestamp: &str, call_id: &str, output: &str, is_error: bool) {
        if self.answered.insert(call_id.to_string())
            && let Some((turn_idx, tool_idx)) = self.call_index.get(call_id).copied()
            && let Some(inv) = self.turns[turn_idx].tool_uses.get(tool_idx)
        {
            let effects = self.tracker.result(
                call_id,
                &inv.name,
                &inv.input.clone(),
                output,
                is_error,
                timestamp,
            );
            self.apply(effects);
        }
        if let Some((turn_idx, tool_idx)) = self.call_index.get(call_id).copied() {
            let turn = &mut self.turns[turn_idx];
            if let Some(inv) = turn.tool_uses.get_mut(tool_idx) {
                let prior_error = inv.result.as_ref().map(|r| r.is_error).unwrap_or(false);
                let merged = match inv.result.as_ref() {
                    Some(existing) => format!("{}\n{}", existing.content, output),
                    None => output.to_string(),
                };
                inv.result = Some(ToolResult::new(merged).with_is_error(is_error || prior_error));
            }
        }
    }

    fn apply_exec_command_end(&mut self, exec: &ExecCommandEnd) {
        if let Some((turn_idx, tool_idx)) = self.call_index.get(&exec.call_id).copied() {
            let turn = &mut self.turns[turn_idx];
            if let Some(inv) = turn.tool_uses.get_mut(tool_idx) {
                let is_error = exec.exit_code.map(|c| c != 0).unwrap_or(false);
                if inv.result.is_none() {
                    let body = if !exec.aggregated_output.is_empty() {
                        exec.aggregated_output.clone()
                    } else if !exec.stdout.is_empty() || !exec.stderr.is_empty() {
                        let mut s = String::new();
                        if !exec.stdout.is_empty() {
                            s.push_str(&exec.stdout);
                        }
                        if !exec.stderr.is_empty() {
                            if !s.is_empty() {
                                s.push('\n');
                            }
                            s.push_str(&exec.stderr);
                        }
                        s
                    } else {
                        format!("(exit {})", exec.exit_code.unwrap_or_default())
                    };
                    inv.result = Some(ToolResult::new(body).with_is_error(is_error));
                } else if is_error && let Some(r) = inv.result.as_mut() {
                    r.is_error = true;
                }
            }
        }
    }

    fn apply_patch_apply_end(&mut self, patch: &PatchApplyEnd) {
        let loc = self.call_index.get(&patch.call_id).copied();

        // `patch.changes` is a HashMap — iterate in sorted order so the
        // derived order is deterministic across runs.
        let mut paths: Vec<&String> = patch.changes.keys().collect();
        paths.sort();

        // Populate `turn.file_mutations` on the matching turn, with
        // `tool_id` set to the `call_id` so `derive_path` can link the
        // sibling `file.write` change back to this specific tool call.
        if let Some((turn_idx, _tool_idx)) = loc {
            let turn = &mut self.turns[turn_idx];
            for path in &paths {
                if let Some(change) = patch.changes.get(*path) {
                    let mut fm = patch_change_to_file_mutation(path, change);
                    fm.tool_id = Some(patch.call_id.clone());
                    turn.file_mutations.push(fm);
                }
            }
        }

        for path in paths {
            if self.files_changed_seen.insert(path.clone()) {
                self.files_changed_order.push(path.clone());
            }
        }
    }

    /// Push a turn and decide, from what it carries now, whether it reaches
    /// the view: a turn with no text, thinking or tool calls is dropped.
    /// Nothing read later revives a dropped turn (a tool call opens its own
    /// turn instead), so deriving a growing rollout yields a prefix of the
    /// later derive. Returns it as pushed when it is kept.
    fn push_turn(&mut self, mut turn: Turn) -> Option<Pushed> {
        self.drain_pending_onto(&mut turn);
        turn.session_id = self.session.clone();
        if turn.role == Role::Assistant && turn.group_id.is_none() {
            turn.group_id = self.current_round_id.clone();
        }
        let kept = !(turn.text.is_empty() && turn.thinking.is_none() && turn.tool_uses.is_empty());
        if kept {
            // A turn whose source message carried no id is numbered by its
            // position among the kept turns.
            self.surviving += 1;
            if turn.id.is_empty() {
                turn.id = format!("codex-turn-{:04}", self.surviving);
            }
            self.item_ids.insert(turn.id.clone());
            turn.parent_id = self.last_item_id.replace(turn.id.clone());
        }
        let idx = self.turns.len();
        if turn.role == Role::Assistant {
            self.assistants.push(idx);
        }
        self.kept.push(kept);
        self.turn_epoch.push(self.epoch);
        self.turns.push(turn);
        kept.then_some(Pushed::Turn(idx))
    }

    /// The turn at `idx` as [`Self::finish`] would give it now.
    pub(crate) fn render(&self, idx: usize) -> Turn {
        let mut turn = self.turns[idx].clone();
        turn.delegations = turn
            .tool_uses
            .iter()
            .filter_map(ToolInvocation::as_delegation)
            .collect();
        if turn.role != Role::Assistant {
            return turn;
        }
        // `finalize_usage`, for this turn: spend still waiting for an
        // assistant turn lands on the last one, and a run of assistant
        // turns sharing a group carries its total on its last turn.
        let last = self.assistants.last().copied();
        let attributed = |i: usize| {
            let mut a = self.turns[i].attributed_token_usage.clone();
            if Some(i) == last
                && let Some(pending) = &self.pending_attributed
            {
                add_usage(a.get_or_insert_with(TokenUsage::default), pending);
            }
            a
        };
        turn.attributed_token_usage = attributed(idx);
        let Ok(at) = self.assistants.binary_search(&idx) else {
            return turn;
        };
        let group = &self.turns[idx].group_id;
        if group.is_some()
            && self
                .assistants
                .get(at + 1)
                .is_some_and(|&next| &self.turns[next].group_id == group)
        {
            return turn;
        }
        let mut start = at;
        if group.is_some() {
            while start > 0 && &self.turns[self.assistants[start - 1]].group_id == group {
                start -= 1;
            }
        }
        let mut total: Option<TokenUsage> = None;
        for &i in &self.assistants[start..=at] {
            if let Some(a) = attributed(i) {
                add_usage(total.get_or_insert_with(TokenUsage::default), &a);
            }
        }
        if total.is_some() {
            turn.token_usage = total;
        }
        turn
    }

    /// Whether a line still to come can change the turn at `idx`: it is
    /// the last assistant turn (spend and calls land there) or the last
    /// turn, its round is still on (a command's or a patch's end comes
    /// after its output) or background work of it ended in this round (a
    /// process's `exec_command_end` comes at its exit, which a
    /// `write_stdin` can report first), or a call on it has no output yet
    /// or background work still running.
    pub(crate) fn can_change(&self, idx: usize) -> bool {
        if self.assistants.last() == Some(&idx)
            || idx + 1 == self.turns.len()
            || self.turn_epoch[idx] == self.epoch
        {
            return true;
        }
        self.turns[idx]
            .tool_uses
            .iter()
            .any(|call| call.result.is_none() || call.may_have_running_background())
    }

    /// Whether the turn at `idx`, which [`Self::can_change`] says is
    /// settled, can still be given background work: a call on it is a
    /// script that may have left a process running, which is read only
    /// from the process's end (see the `background` module). Such a turn
    /// is kept, not released.
    pub(crate) fn may_gain_work(&self, idx: usize) -> bool {
        self.turns[idx]
            .tool_uses
            .iter()
            .any(|call| self.tracker.may_launch(&call.id))
    }

    /// The turns whose background work changed since the last call.
    pub(crate) fn take_touched(&mut self) -> Vec<usize> {
        std::mem::take(&mut self.touched)
    }

    /// Let go of the turn at `idx`, which no line in its round or a later
    /// one is expected to change: keep only what the turns after it are
    /// folded with (its role, group and spend), and forget its calls, so a
    /// record for one written late (a command's or patch's end after its
    /// round, which Codex writes within it) is not read. A whole read
    /// releases nothing and takes such a record.
    pub(crate) fn release(&mut self, idx: usize) {
        let turn = &mut self.turns[idx];
        for call in turn.tool_uses.drain(..) {
            self.call_index.remove(&call.id);
            self.ordinals
                .retain(|(launched_by, _), _| *launched_by != call.id);
        }
        turn.text = String::new();
        turn.thinking = None;
        turn.environment = None;
        turn.file_mutations = Vec::new();
        turn.delegations = Vec::new();
    }

    fn drain_pending_onto(&mut self, turn: &mut Turn) {
        if turn.role != Role::Assistant {
            return;
        }
        // Plaintext reasoning summaries are safe to render as thinking.
        if !self.pending_reasoning_plaintext.is_empty() {
            turn.thinking = Some(self.pending_reasoning_plaintext.join("\n\n"));
            self.pending_reasoning_plaintext.clear();
        }
        // A step's spend that arrived before any assistant turn existed
        // attaches to this, the first one.
        if let Some(pending) = self.pending_attributed.take() {
            add_usage(
                turn.attributed_token_usage
                    .get_or_insert_with(TokenUsage::default),
                &pending,
            );
        }
    }

    /// Attribute one step's spend to the most recent assistant turn **of the
    /// current round** (the step the `token_count` followed). If this round
    /// has no assistant turn yet, buffer it for the round's first one —
    /// never leak a round's spend onto a prior round's turn.
    fn attribute_delta(&mut self, delta: TokenUsage) {
        let target = self
            .turns
            .iter()
            .enumerate()
            .rev()
            .find(|(_, t)| t.role == Role::Assistant)
            .filter(|(_, t)| t.group_id == self.current_round_id)
            .map(|(i, _)| i);
        match target {
            Some(idx) => add_usage(
                self.turns[idx]
                    .attributed_token_usage
                    .get_or_insert_with(TokenUsage::default),
                &delta,
            ),
            None => match &mut self.pending_attributed {
                Some(acc) => add_usage(acc, &delta),
                None => self.pending_attributed = Some(delta),
            },
        }
    }

    /// Begin a new API round; later assistant turns share `round_id` as
    /// their `group_id`. Totals are computed once in [`Self::finalize_usage`].
    fn start_round(&mut self, round_id: &str) {
        if round_id.is_empty() || self.current_round_id.as_deref() == Some(round_id) {
            return;
        }
        self.current_round_id = Some(round_id.to_string());
        self.epoch += 1;
    }

    /// Set each message group's total `token_usage` to the sum of its
    /// turns' per-step attributions, on the group's final turn (the kind's
    /// once-per-group rule). One source of truth — the group total and its
    /// per-step shares can't drift, and `Σ token_usage == Σ attributed ==`
    /// session total. A run of assistant turns sharing a `group_id` is one
    /// round; an assistant turn without one is its own group.
    fn finalize_usage(&mut self) {
        // A step's spend that arrived after the last assistant turn (no
        // later turn to drain onto) still belongs to that turn.
        if let Some(pending) = self.pending_attributed.take()
            && let Some(idx) = self.turns.iter().rposition(|t| t.role == Role::Assistant)
        {
            add_usage(
                self.turns[idx]
                    .attributed_token_usage
                    .get_or_insert_with(TokenUsage::default),
                &pending,
            );
        }

        let assistants: Vec<usize> = (0..self.turns.len())
            .filter(|&i| self.turns[i].role == Role::Assistant)
            .collect();
        let mut k = 0;
        while k < assistants.len() {
            let start = k;
            let mid = self.turns[assistants[k]].group_id.clone();
            if mid.is_some() {
                while k + 1 < assistants.len() && self.turns[assistants[k + 1]].group_id == mid {
                    k += 1;
                }
            }
            let mut total: Option<TokenUsage> = None;
            for &gi in &assistants[start..=k] {
                if let Some(a) = &self.turns[gi].attributed_token_usage {
                    add_usage(total.get_or_insert_with(TokenUsage::default), a);
                }
            }
            if let Some(total) = total {
                self.turns[assistants[k]].token_usage = Some(total);
            }
            k += 1;
        }
    }

    fn last_assistant_turn_index(&self) -> Option<usize> {
        self.turns
            .iter()
            .rposition(|t| t.role == Role::Assistant)
            .or_else(|| self.turns.len().checked_sub(1))
    }
}

// ── Patch → FileMutation conversion ─────────────────────────────────

fn patch_change_to_file_mutation(path: &str, change: &PatchChange) -> FileMutation {
    let mut fm = FileMutation {
        path: path.to_string(),
        ..Default::default()
    };
    match change {
        PatchChange::Add { content, .. } => {
            fm.operation = Some("add".into());
            fm.after = Some(content.clone());
            fm.raw_diff = Some(synth_add_diff(content));
        }
        PatchChange::Update {
            unified_diff,
            move_path,
            ..
        } => {
            fm.operation = Some("update".into());
            fm.raw_diff = Some(unified_diff.clone());
            fm.rename_to = move_path.clone();
        }
        PatchChange::Delete {
            original_content, ..
        } => {
            fm.operation = Some("delete".into());
            fm.before = original_content.clone();
            fm.raw_diff = original_content.as_deref().map(synth_delete_diff);
        }
        PatchChange::Unknown => {
            fm.operation = Some("unknown".into());
        }
    }
    fm
}

fn synth_add_diff(content: &str) -> String {
    let lines: Vec<&str> = content.split('\n').collect();
    let effective: &[&str] = if lines.last() == Some(&"") {
        &lines[..lines.len().saturating_sub(1)]
    } else {
        &lines[..]
    };
    let mut buf = format!("@@ -0,0 +1,{} @@\n", effective.len());
    for l in effective {
        buf.push('+');
        buf.push_str(l);
        buf.push('\n');
    }
    buf
}

fn synth_delete_diff(original: &str) -> String {
    let lines: Vec<&str> = original.split('\n').collect();
    let effective: &[&str] = if lines.last() == Some(&"") {
        &lines[..lines.len().saturating_sub(1)]
    } else {
        &lines[..]
    };
    let mut buf = format!("@@ -1,{} +0,0 @@\n", effective.len());
    for l in effective {
        buf.push('-');
        buf.push_str(l);
        buf.push('\n');
    }
    buf
}

fn message_to_turn(
    msg: &Message,
    timestamp: &str,
    working_dir: Option<&str>,
    model: Option<&str>,
) -> Turn {
    let role = match msg.role.as_str() {
        "user" => Role::User,
        "assistant" => Role::Assistant,
        "developer" | "system" => Role::System,
        other => Role::Other(other.to_string()),
    };

    let text = msg.text();

    let environment = working_dir.map(|wd| EnvironmentSnapshot {
        working_dir: Some(wd.to_string()),
        vcs_branch: None,
        vcs_revision: None,
    });

    Turn::new(
        msg.id.clone().unwrap_or_default(),
        role.clone(),
        timestamp.to_string(),
    )
    .with_text(text)
    .with_model(if role == Role::Assistant {
        model.map(str::to_string)
    } else {
        None
    })
    .with_environment(environment)
}

fn synthetic_assistant_turn(
    timestamp: &str,
    working_dir: Option<&str>,
    model: Option<&str>,
) -> Turn {
    Turn::new(
        format!("synth-{}", timestamp),
        Role::Assistant,
        timestamp.to_string(),
    )
    .with_model(model.map(str::to_string))
    .with_environment(working_dir.map(|wd| EnvironmentSnapshot {
        working_dir: Some(wd.to_string()),
        vcs_branch: None,
        vcs_revision: None,
    }))
}

/// Component-wise `acc += delta`, treating `None` as 0 on the addend.
/// Breakdowns merge key-wise (inner values add) rather than overwrite, so a
/// round's per-call reasoning slices accumulate into the group total.
fn add_usage(acc: &mut TokenUsage, delta: &TokenUsage) {
    let add = |a: &mut Option<u32>, b: Option<u32>| {
        if let Some(b) = b {
            *a = Some(a.unwrap_or(0) + b);
        }
    };
    add(&mut acc.input_tokens, delta.input_tokens);
    add(&mut acc.output_tokens, delta.output_tokens);
    add(&mut acc.cache_read_tokens, delta.cache_read_tokens);
    add(&mut acc.cache_write_tokens, delta.cache_write_tokens);
    for (class, inner) in &delta.breakdowns {
        let target = acc.breakdowns.entry(class.clone()).or_default();
        for (sub, n) in inner {
            *target.entry(sub.clone()).or_insert(0) += *n;
        }
    }
}

/// True when every counter is absent or zero (no real spend to record).
fn is_usage_zero(u: &TokenUsage) -> bool {
    [
        u.input_tokens,
        u.output_tokens,
        u.cache_read_tokens,
        u.cache_write_tokens,
    ]
    .iter()
    .all(|f| f.unwrap_or(0) == 0)
}

/// Component-wise `current - prev`, for recovering a round's spend from
/// successive cumulative totals. Saturating: a counter reset (e.g. after
/// compaction) yields 0 rather than wrapping.
fn usage_delta(current: &TokenUsage, prev: &TokenUsage) -> TokenUsage {
    let sub = |c: Option<u32>, p: Option<u32>| c.map(|c| c.saturating_sub(p.unwrap_or(0)));
    let mut delta = TokenUsage {
        input_tokens: sub(current.input_tokens, prev.input_tokens),
        output_tokens: sub(current.output_tokens, prev.output_tokens),
        cache_read_tokens: sub(current.cache_read_tokens, prev.cache_read_tokens),
        cache_write_tokens: sub(current.cache_write_tokens, prev.cache_write_tokens),
        ..Default::default()
    };
    // Breakdowns (e.g. output→reasoning) are cumulative subsets of their
    // parent class, so difference them the same saturating way. Only retain
    // sub-classes whose delta is > 0 so a flat round stays breakdown-free.
    for (class, inner) in &current.breakdowns {
        let prev_inner = prev.breakdowns.get(class);
        let mut diffed: std::collections::BTreeMap<String, u32> = Default::default();
        for (sub, cur) in inner {
            let p = prev_inner.and_then(|m| m.get(sub)).copied().unwrap_or(0);
            let d = cur.saturating_sub(p);
            if d > 0 {
                diffed.insert(sub.clone(), d);
            }
        }
        if !diffed.is_empty() {
            delta.breakdowns.insert(class.clone(), diffed);
        }
    }
    delta
}

fn apply_token_count(total: &mut TokenUsage, info: &TokenCountInfo) {
    if let Some(t) = info.total_token_usage.as_ref() {
        total.input_tokens = t.input_tokens.or(total.input_tokens);
        total.output_tokens = t.output_tokens.or(total.output_tokens);
        total.cache_read_tokens = t.cached_input_tokens.or(total.cache_read_tokens);
        // `reasoning_output_tokens` ⊆ `output_tokens` (informational); carry the
        // cumulative reasoning counter under breakdowns["output"]["reasoning"]
        // so `usage_delta` differences it per call just like the others. Only
        // record it when present and > 0 to keep zero-reasoning rounds clean.
        if let Some(r) = t.reasoning_output_tokens.filter(|&r| r > 0) {
            total
                .breakdowns
                .entry("output".to_string())
                .or_default()
                .insert("reasoning".to_string(), r);
        }
    }
}

fn event_from_raw(timestamp: &str, event_type: &str, payload: &Value) -> ConversationEvent {
    ConversationEvent {
        id: synthetic_event_id(timestamp, event_type),
        timestamp: timestamp.to_string(),
        parent_id: None,
        event_type: event_type.to_string(),
        data: data_from_value(payload),
    }
}

fn synthetic_event_id(timestamp: &str, kind: &str) -> String {
    format!("{}-{}", kind, timestamp)
}

fn data_from_value(v: &Value) -> HashMap<String, Value> {
    match v {
        Value::Object(m) => m.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        _ => {
            let mut m = HashMap::new();
            m.insert("value".into(), v.clone());
            m
        }
    }
}

// ── ConversationProvider trait impl ────────────────────────────────

impl ConversationProvider for CodexConvo {
    /// Codex leaves `exec` cells, unified-exec processes and subagents
    /// running past their calls, and records their ends; see
    /// [`ToolInvocation::background`] and the crate's `background` module.
    fn reports_background_work(&self) -> bool {
        true
    }

    fn list_conversations(&self, _project: &str) -> toolpath_convo::Result<Vec<String>> {
        let metas = self
            .list_sessions()
            .map_err(|e| ConvoError::Provider(e.to_string()))?;
        Ok(metas.into_iter().map(|m| m.id).collect())
    }

    fn load_conversation(
        &self,
        _project: &str,
        conversation_id: &str,
    ) -> toolpath_convo::Result<ConversationView> {
        let session = self
            .read_session(conversation_id)
            .map_err(|e| ConvoError::Provider(e.to_string()))?;
        Ok(to_view(&session))
    }

    fn load_metadata(
        &self,
        _project: &str,
        conversation_id: &str,
    ) -> toolpath_convo::Result<ConversationMeta> {
        let path = self
            .io
            .resolver()
            .find_rollout_file(conversation_id)
            .map_err(|e| ConvoError::Provider(e.to_string()))?;
        let meta = self
            .io
            .read_metadata(path)
            .map_err(|e| ConvoError::Provider(e.to_string()))?;
        Ok(ConversationMeta::new(meta.id)
            .with_started_at(meta.started_at)
            .with_last_activity(meta.last_activity)
            .with_message_count(meta.line_count)
            .with_file_path(Some(meta.file_path)))
    }

    fn list_metadata(&self, _project: &str) -> toolpath_convo::Result<Vec<ConversationMeta>> {
        let metas = self
            .list_sessions()
            .map_err(|e| ConvoError::Provider(e.to_string()))?;
        Ok(metas
            .into_iter()
            .map(|m| {
                ConversationMeta::new(m.id)
                    .with_started_at(m.started_at)
                    .with_last_activity(m.last_activity)
                    .with_message_count(m.line_count)
                    .with_file_path(Some(m.file_path))
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn setup_session_fixture(body: &str) -> (TempDir, CodexConvo, String) {
        let temp = TempDir::new().unwrap();
        let codex = temp.path().join(".codex");
        let day = codex.join("sessions/2026/04/20");
        fs::create_dir_all(&day).unwrap();
        let name = "rollout-2026-04-20T10-00-00-019dabc6-8fef-7681-a054-b5bb75fcb97d";
        fs::write(day.join(format!("{}.jsonl", name)), body).unwrap();
        let resolver = crate::paths::PathResolver::new().with_codex_dir(&codex);
        (temp, CodexConvo::with_resolver(resolver), name.to_string())
    }

    fn minimal_session() -> String {
        [
            r#"{"timestamp":"2026-04-20T16:44:37.772Z","type":"session_meta","payload":{"id":"019dabc6-8fef-7681-a054-b5bb75fcb97d","timestamp":"2026-04-20T16:43:30.171Z","cwd":"/tmp/proj","originator":"codex-tui","cli_version":"0.118.0","source":"cli","git":{"commit_hash":"abc","branch":"main"}}}"#,
            r#"{"timestamp":"2026-04-20T16:44:37.773Z","type":"turn_context","payload":{"turn_id":"t1","cwd":"/tmp/proj","model":"gpt-5.4"}}"#,
            r#"{"timestamp":"2026-04-20T16:44:37.775Z","type":"event_msg","payload":{"type":"task_started","turn_id":"t1"}}"#,
            r#"{"timestamp":"2026-04-20T16:44:37.800Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"please do a thing"}]}}"#,
            r#"{"timestamp":"2026-04-20T16:44:38.000Z","type":"response_item","payload":{"type":"reasoning","summary":[],"content":null,"encrypted_content":"encrypted-blob-1"}}"#,
            r#"{"timestamp":"2026-04-20T16:44:38.100Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"working on it"}],"phase":"commentary"}}"#,
            r#"{"timestamp":"2026-04-20T16:44:38.200Z","type":"response_item","payload":{"type":"function_call","name":"exec_command","arguments":"{\"cmd\":\"pwd\"}","call_id":"call_1"}}"#,
            r#"{"timestamp":"2026-04-20T16:44:38.300Z","type":"response_item","payload":{"type":"function_call_output","call_id":"call_1","output":"Command: pwd\nOutput:\n/tmp/proj\n"}}"#,
            r#"{"timestamp":"2026-04-20T16:44:38.400Z","type":"event_msg","payload":{"type":"exec_command_end","call_id":"call_1","command":["/bin/bash","-lc","pwd"],"stdout":"/tmp/proj\n","exit_code":0,"aggregated_output":"/tmp/proj\n"}}"#,
            r#"{"timestamp":"2026-04-20T16:44:38.500Z","type":"response_item","payload":{"type":"custom_tool_call","status":"completed","call_id":"call_2","name":"apply_patch","input":"*** Begin Patch\n*** Add File: /tmp/proj/a.rs\n+fn main() {}\n*** End Patch"}}"#,
            r#"{"timestamp":"2026-04-20T16:44:38.600Z","type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"call_2","output":"{\"output\":\"ok\"}"}}"#,
            r#"{"timestamp":"2026-04-20T16:44:38.700Z","type":"event_msg","payload":{"type":"patch_apply_end","call_id":"call_2","success":true,"changes":{"/tmp/proj/a.rs":{"type":"add","content":"fn main() {}\n"}}}}"#,
            r#"{"timestamp":"2026-04-20T16:44:38.800Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"output_tokens":20,"cached_input_tokens":10,"total_tokens":130}}}}"#,
            r#"{"timestamp":"2026-04-20T16:44:38.900Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"done"}],"phase":"final","end_turn":true}}"#,
            r#"{"timestamp":"2026-04-20T16:44:39.000Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"t1","last_agent_message":"done"}}"#,
        ]
        .join("\n")
    }

    #[test]
    fn build_view_basic() {
        let (_t, mgr, id) = setup_session_fixture(&minimal_session());
        let session = mgr.read_session(&id).unwrap();
        let view = to_view(&session);

        assert_eq!(view.id, "019dabc6-8fef-7681-a054-b5bb75fcb97d");
        assert_eq!(view.provider_id.as_deref(), Some("codex"));
        assert_eq!(view.turns().count(), 3);
        assert_eq!(view.turns().next().unwrap().role, Role::User);
        assert_eq!(view.turns().next().unwrap().text, "please do a thing");
        assert_eq!(view.turns().nth(1).unwrap().role, Role::Assistant);
        assert_eq!(view.turns().nth(1).unwrap().text, "working on it");
        assert_eq!(
            view.turns().nth(1).unwrap().model.as_deref(),
            Some("gpt-5.4")
        );
    }

    /// Two API rounds. Codex's `token_count` events carry cumulative
    /// session totals in `total_token_usage` and the round's own spend in
    /// `last_token_usage`; per-turn accounting must use the latter.
    fn two_round_session(with_last: bool) -> String {
        let last1 = r#","last_token_usage":{"input_tokens":100,"output_tokens":20,"cached_input_tokens":10,"total_tokens":130}"#;
        let last2 = r#","last_token_usage":{"input_tokens":200,"output_tokens":30,"cached_input_tokens":30,"total_tokens":260}"#;
        [
            r#"{"timestamp":"2026-04-20T16:44:37.772Z","type":"session_meta","payload":{"id":"019dabc6-8fef-7681-a054-b5bb75fcb97d","timestamp":"2026-04-20T16:43:30.171Z","cwd":"/tmp/proj","originator":"codex-tui","cli_version":"0.118.0","source":"cli"}}"#.to_string(),
            r#"{"timestamp":"2026-04-20T16:44:37.773Z","type":"turn_context","payload":{"turn_id":"t1","cwd":"/tmp/proj","model":"gpt-5.4"}}"#.to_string(),
            r#"{"timestamp":"2026-04-20T16:44:37.800Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"round one"}]}}"#.to_string(),
            format!(
                r#"{{"timestamp":"2026-04-20T16:44:38.800Z","type":"event_msg","payload":{{"type":"token_count","info":{{"total_token_usage":{{"input_tokens":100,"output_tokens":20,"cached_input_tokens":10,"total_tokens":130}}{}}}}}}}"#,
                if with_last { last1 } else { "" }
            ),
            r#"{"timestamp":"2026-04-20T16:44:38.900Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"first"}],"phase":"final","end_turn":true}}"#.to_string(),
            r#"{"timestamp":"2026-04-20T16:44:39.700Z","type":"turn_context","payload":{"turn_id":"t2","cwd":"/tmp/proj","model":"gpt-5.4"}}"#.to_string(),
            r#"{"timestamp":"2026-04-20T16:44:39.800Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"round two"}]}}"#.to_string(),
            format!(
                r#"{{"timestamp":"2026-04-20T16:44:40.800Z","type":"event_msg","payload":{{"type":"token_count","info":{{"total_token_usage":{{"input_tokens":300,"output_tokens":50,"cached_input_tokens":40,"total_tokens":390}}{}}}}}}}"#,
                if with_last { last2 } else { "" }
            ),
            r#"{"timestamp":"2026-04-20T16:44:40.900Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"second"}],"phase":"final","end_turn":true}}"#.to_string(),
        ]
        .join("\n")
    }

    #[test]
    fn turn_usage_is_per_round_delta_from_last_token_usage() {
        let (_t, mgr, id) = setup_session_fixture(&two_round_session(true));
        let view = to_view(&mgr.read_session(&id).unwrap());

        let first = view.turns().nth(1).unwrap().token_usage.as_ref().unwrap();
        assert_eq!(first.input_tokens, Some(100));
        assert_eq!(first.output_tokens, Some(20));
        assert_eq!(first.cache_read_tokens, Some(10));

        let second = view.turns().nth(3).unwrap().token_usage.as_ref().unwrap();
        assert_eq!(second.input_tokens, Some(200));
        assert_eq!(second.output_tokens, Some(30));
        assert_eq!(second.cache_read_tokens, Some(30));

        // Session total stays the final cumulative counter.
        let total = view.total_usage.as_ref().unwrap();
        assert_eq!(total.input_tokens, Some(300));
        assert_eq!(total.output_tokens, Some(50));
    }

    #[test]
    fn per_step_attribution_from_deduped_cumulative_deltas() {
        // Real Codex emits each token_count TWICE (identical values). Per-step
        // spend must come from differencing the cumulative total — a repeated
        // total yields a 0 delta — never from summing, which would double.
        // Two tool calls in one round: cumulative output 0->40->100, so the
        // steps cost 40 and 60; the round total is 100.
        let dup = |total_out: u32, total_in: u32| {
            format!(
                r#"{{"timestamp":"2026-04-20T16:44:38.800Z","type":"event_msg","payload":{{"type":"token_count","info":{{"total_token_usage":{{"input_tokens":{total_in},"output_tokens":{total_out},"cached_input_tokens":0,"total_tokens":{}}}}}}}}}"#,
                total_in + total_out
            )
        };
        let body = [
            r#"{"timestamp":"2026-04-20T16:44:37.772Z","type":"session_meta","payload":{"id":"019dabc6-8fef-7681-a054-b5bb75fcb97d","timestamp":"2026-04-20T16:43:30.171Z","cwd":"/tmp/proj","originator":"codex-tui","cli_version":"0.118.0","source":"cli"}}"#.to_string(),
            r#"{"timestamp":"2026-04-20T16:44:37.773Z","type":"turn_context","payload":{"turn_id":"r1","cwd":"/tmp/proj","model":"gpt-5.4"}}"#.to_string(),
            r#"{"timestamp":"2026-04-20T16:44:37.800Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"go"}]}}"#.to_string(),
            r#"{"timestamp":"2026-04-20T16:44:38.100Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"step one"}],"phase":"commentary"}}"#.to_string(),
            dup(40, 10), dup(40, 10),       // step 1: out 40 (emitted twice)
            r#"{"timestamp":"2026-04-20T16:44:38.900Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"step two"}],"phase":"final","end_turn":true}}"#.to_string(),
            dup(100, 20), dup(100, 20),     // step 2: out 100-40=60 (emitted twice)
            r#"{"timestamp":"2026-04-20T16:44:39.000Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"r1"}}"#.to_string(),
        ].join("\n");
        let (_t, mgr, id) = setup_session_fixture(&body);
        let view = to_view(&mgr.read_session(&id).unwrap());

        let assistants: Vec<&Turn> = view.turns().filter(|t| t.role == Role::Assistant).collect();
        assert_eq!(assistants.len(), 2);
        // Per-step attribution: 40 then 60 — NOT 80/120 (which doubling gives).
        assert_eq!(
            assistants[0]
                .attributed_token_usage
                .as_ref()
                .unwrap()
                .output_tokens,
            Some(40)
        );
        assert_eq!(
            assistants[1]
                .attributed_token_usage
                .as_ref()
                .unwrap()
                .output_tokens,
            Some(60)
        );
        // Σ attributed == round total on the final turn.
        assert_eq!(
            assistants[1].token_usage.as_ref().unwrap().output_tokens,
            Some(100)
        );
        let sum: u32 = assistants
            .iter()
            .filter_map(|t| t.attributed_token_usage.as_ref()?.output_tokens)
            .sum();
        assert_eq!(sum, 100);
    }

    /// Read the `breakdowns["output"]["reasoning"]` slice off a usage, or None.
    fn reasoning_of(u: Option<&TokenUsage>) -> Option<u32> {
        u?.breakdowns.get("output")?.get("reasoning").copied()
    }

    #[test]
    fn reasoning_breakdown_is_per_step_delta_and_round_sum() {
        // `reasoning_output_tokens` is a SUBSET of output and rides on the
        // cumulative `total_token_usage`. It must be differenced exactly like
        // output: cumulative reasoning 0->100->260 ⇒ step deltas 100 then 160,
        // and the round total carries their sum (260) under
        // breakdowns["output"]["reasoning"]. Each token_count is emitted twice
        // (dedup-safe: a repeated total yields a 0 delta).
        let dup = |total_out: u32, total_reason: u32| {
            format!(
                r#"{{"timestamp":"2026-04-20T16:44:38.800Z","type":"event_msg","payload":{{"type":"token_count","info":{{"total_token_usage":{{"input_tokens":10,"output_tokens":{total_out},"reasoning_output_tokens":{total_reason},"cached_input_tokens":0,"total_tokens":{}}}}}}}}}"#,
                10 + total_out
            )
        };
        let body = [
            r#"{"timestamp":"2026-04-20T16:44:37.772Z","type":"session_meta","payload":{"id":"019dabc6-8fef-7681-a054-b5bb75fcb97d","timestamp":"2026-04-20T16:43:30.171Z","cwd":"/tmp/proj","originator":"codex-tui","cli_version":"0.118.0","source":"cli"}}"#.to_string(),
            r#"{"timestamp":"2026-04-20T16:44:37.773Z","type":"turn_context","payload":{"turn_id":"r1","cwd":"/tmp/proj","model":"gpt-5.4"}}"#.to_string(),
            r#"{"timestamp":"2026-04-20T16:44:37.800Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"go"}]}}"#.to_string(),
            r#"{"timestamp":"2026-04-20T16:44:38.100Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"step one"}],"phase":"commentary"}}"#.to_string(),
            dup(200, 100), dup(200, 100),   // step 1: output 200, reasoning 100
            r#"{"timestamp":"2026-04-20T16:44:38.900Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"step two"}],"phase":"final","end_turn":true}}"#.to_string(),
            dup(500, 260), dup(500, 260),   // step 2: output 300, reasoning 160
            r#"{"timestamp":"2026-04-20T16:44:39.000Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"r1"}}"#.to_string(),
        ].join("\n");
        let (_t, mgr, id) = setup_session_fixture(&body);
        let view = to_view(&mgr.read_session(&id).unwrap());

        let assistants: Vec<&Turn> = view.turns().filter(|t| t.role == Role::Assistant).collect();
        assert_eq!(assistants.len(), 2);
        // Per-step reasoning deltas, NOT cumulative (100/260) and NOT doubled.
        assert_eq!(
            reasoning_of(assistants[0].attributed_token_usage.as_ref()),
            Some(100)
        );
        assert_eq!(
            reasoning_of(assistants[1].attributed_token_usage.as_ref()),
            Some(160)
        );
        // Round total breakdown is the sum of attributions.
        let round = assistants[1].token_usage.as_ref().unwrap();
        assert_eq!(reasoning_of(Some(round)), Some(260));
        // Invariant: Σ(reasoning) ≤ output.
        assert!(260 <= round.output_tokens.unwrap());
    }

    #[test]
    fn zero_reasoning_produces_no_breakdown_entry() {
        // A round whose cumulative reasoning never rises (absent or 0) must
        // leave breakdowns empty so the field is omitted on the wire.
        let dup = |total_out: u32| {
            format!(
                r#"{{"timestamp":"2026-04-20T16:44:38.800Z","type":"event_msg","payload":{{"type":"token_count","info":{{"total_token_usage":{{"input_tokens":10,"output_tokens":{total_out},"reasoning_output_tokens":0,"cached_input_tokens":0,"total_tokens":{}}}}}}}}}"#,
                10 + total_out
            )
        };
        let body = [
            r#"{"timestamp":"2026-04-20T16:44:37.772Z","type":"session_meta","payload":{"id":"019dabc6-8fef-7681-a054-b5bb75fcb97d","timestamp":"2026-04-20T16:43:30.171Z","cwd":"/tmp/proj","originator":"codex-tui","cli_version":"0.118.0","source":"cli"}}"#.to_string(),
            r#"{"timestamp":"2026-04-20T16:44:37.773Z","type":"turn_context","payload":{"turn_id":"r1","cwd":"/tmp/proj","model":"gpt-5.4"}}"#.to_string(),
            r#"{"timestamp":"2026-04-20T16:44:37.800Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"go"}]}}"#.to_string(),
            r#"{"timestamp":"2026-04-20T16:44:38.100Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"answer"}],"phase":"final","end_turn":true}}"#.to_string(),
            dup(40), dup(40),
            r#"{"timestamp":"2026-04-20T16:44:39.000Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"r1"}}"#.to_string(),
        ].join("\n");
        let (_t, mgr, id) = setup_session_fixture(&body);
        let view = to_view(&mgr.read_session(&id).unwrap());
        let a = view.turns().find(|t| t.role == Role::Assistant).unwrap();
        assert!(
            a.attributed_token_usage
                .as_ref()
                .unwrap()
                .breakdowns
                .is_empty()
        );
        assert!(a.token_usage.as_ref().unwrap().breakdowns.is_empty());
    }

    #[test]
    fn round_turns_share_group_id_and_usage_lands_on_round_final_turn() {
        // One round emitting two assistant messages (commentary + final).
        // Both belong to one API round, so they share a group_id (the
        // round's turn_id) and the round total sits on the round's final
        // assistant turn only — never on an interior turn, and never as a
        // singleton claim on a turn whose siblings shared the spend.
        let body = [
            r#"{"timestamp":"2026-04-20T16:44:37.772Z","type":"session_meta","payload":{"id":"019dabc6-8fef-7681-a054-b5bb75fcb97d","timestamp":"2026-04-20T16:43:30.171Z","cwd":"/tmp/proj","originator":"codex-tui","cli_version":"0.118.0","source":"cli"}}"#,
            r#"{"timestamp":"2026-04-20T16:44:37.773Z","type":"turn_context","payload":{"turn_id":"round-1","cwd":"/tmp/proj","model":"gpt-5.4"}}"#,
            r#"{"timestamp":"2026-04-20T16:44:37.775Z","type":"event_msg","payload":{"type":"task_started","turn_id":"round-1"}}"#,
            r#"{"timestamp":"2026-04-20T16:44:37.800Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"go"}]}}"#,
            r#"{"timestamp":"2026-04-20T16:44:38.100Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"working on it"}],"phase":"commentary"}}"#,
            r#"{"timestamp":"2026-04-20T16:44:38.800Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"output_tokens":20,"cached_input_tokens":10,"total_tokens":130},"last_token_usage":{"input_tokens":100,"output_tokens":20,"cached_input_tokens":10,"total_tokens":130}}}}"#,
            r#"{"timestamp":"2026-04-20T16:44:38.900Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"done"}],"phase":"final","end_turn":true}}"#,
            r#"{"timestamp":"2026-04-20T16:44:39.000Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"round-1","last_agent_message":"done"}}"#,
        ]
        .join("\n");
        let (_t, mgr, id) = setup_session_fixture(&body);
        let view = to_view(&mgr.read_session(&id).unwrap());

        let turns: Vec<&Turn> = view.turns().collect();
        assert_eq!(turns.len(), 3);
        assert!(turns[0].group_id.is_none(), "user turn ungrouped");
        assert_eq!(turns[1].group_id.as_deref(), Some("round-1"));
        assert_eq!(turns[2].group_id.as_deref(), Some("round-1"));
        assert!(
            turns[1].token_usage.is_none(),
            "interior turn of the round must not carry usage"
        );
        let total = turns[2].token_usage.as_ref().unwrap();
        assert_eq!(total.output_tokens, Some(20));
        assert_eq!(total.input_tokens, Some(100));
    }

    #[test]
    fn turn_usage_delta_is_computed_when_last_token_usage_missing() {
        // Older rollouts carry only cumulative totals; the per-turn value
        // must be the difference between successive totals, not the total.
        let (_t, mgr, id) = setup_session_fixture(&two_round_session(false));
        let view = to_view(&mgr.read_session(&id).unwrap());

        let second = view.turns().nth(3).unwrap().token_usage.as_ref().unwrap();
        assert_eq!(second.input_tokens, Some(200));
        assert_eq!(second.output_tokens, Some(30));
        assert_eq!(second.cache_read_tokens, Some(30));
    }

    #[test]
    fn encrypted_reasoning_does_not_land_on_thinking() {
        // The fixture only has encrypted_content. That must NOT be rendered
        // as `Turn.thinking` (which would be opaque ciphertext). Since
        // Turn.extra was removed, encrypted ciphertext is simply dropped.
        let (_t, mgr, id) = setup_session_fixture(&minimal_session());
        let view = to_view(&mgr.read_session(&id).unwrap());
        let assistant = view.turns().nth(1).unwrap();
        assert!(
            assistant.thinking.is_none(),
            "encrypted ciphertext must not appear as thinking"
        );
    }

    #[test]
    fn plaintext_reasoning_lands_on_thinking() {
        // Craft a session with a `content[*].text` reasoning item — this
        // is the rare public-reasoning case.
        let body = [
            r#"{"timestamp":"t","type":"session_meta","payload":{"id":"s","timestamp":"t","cwd":"/p","originator":"x","cli_version":"1","source":"cli"}}"#,
            r#"{"timestamp":"t","type":"response_item","payload":{"type":"reasoning","summary":[],"content":[{"type":"text","text":"I should check the file"}]}}"#,
            r#"{"timestamp":"t","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"checking"}]}}"#,
        ]
        .join("\n");
        let (_t, mgr, id) = setup_session_fixture(&body);
        let view = to_view(&mgr.read_session(&id).unwrap());
        assert_eq!(
            view.turns().next().unwrap().thinking.as_deref(),
            Some("I should check the file")
        );
    }

    #[test]
    fn function_call_pairs_with_output() {
        let (_t, mgr, id) = setup_session_fixture(&minimal_session());
        let view = to_view(&mgr.read_session(&id).unwrap());
        let assistant = view.turns().nth(1).unwrap();
        assert_eq!(assistant.tool_uses.len(), 2);
        let exec = &assistant.tool_uses[0];
        assert_eq!(exec.name, "exec_command");
        assert_eq!(exec.category, Some(ToolCategory::Shell));
        assert!(exec.result.is_some());
        assert!(exec.result.as_ref().unwrap().content.contains("/tmp/proj"));
    }

    #[test]
    fn custom_tool_call_preserves_raw_input() {
        let (_t, mgr, id) = setup_session_fixture(&minimal_session());
        let view = to_view(&mgr.read_session(&id).unwrap());
        let assistant = view.turns().nth(1).unwrap();
        let apply = &assistant.tool_uses[1];
        assert_eq!(apply.name, "apply_patch");
        assert_eq!(apply.category, Some(ToolCategory::FileWrite));
        let input_str = apply.input.as_str().unwrap();
        assert!(input_str.contains("*** Begin Patch"));
    }

    #[test]
    fn patch_apply_end_aggregates_files_changed() {
        let (_t, mgr, id) = setup_session_fixture(&minimal_session());
        let view = to_view(&mgr.read_session(&id).unwrap());
        assert_eq!(view.files_changed, vec!["/tmp/proj/a.rs".to_string()]);
    }

    #[test]
    fn files_changed_order_is_deterministic() {
        // patch.changes is a HashMap; iteration order in Rust is
        // randomized. Derive must still produce a stable ordering.
        let body = [
            r#"{"timestamp":"t","type":"session_meta","payload":{"id":"s","timestamp":"t","cwd":"/p","originator":"x","cli_version":"1","source":"cli"}}"#,
            r#"{"timestamp":"t","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"go"}]}}"#,
            r#"{"timestamp":"t","type":"response_item","payload":{"type":"custom_tool_call","call_id":"c","name":"apply_patch","input":""}}"#,
            r#"{"timestamp":"t","type":"event_msg","payload":{"type":"patch_apply_end","call_id":"c","success":true,"changes":{"/p/z.rs":{"type":"add","content":"z"},"/p/a.rs":{"type":"add","content":"a"},"/p/m.rs":{"type":"add","content":"m"}}}}"#,
        ]
        .join("\n");
        let (_t, mgr, id) = setup_session_fixture(&body);
        let view = to_view(&mgr.read_session(&id).unwrap());
        assert_eq!(
            view.files_changed,
            vec![
                "/p/a.rs".to_string(),
                "/p/m.rs".to_string(),
                "/p/z.rs".to_string(),
            ]
        );
    }

    #[test]
    fn patch_apply_end_populates_turn_file_mutations() {
        let (_t, mgr, id) = setup_session_fixture(&minimal_session());
        let view = to_view(&mgr.read_session(&id).unwrap());
        // Find the turn that hosts the `apply_patch` file mutation. The
        // mutation's `tool_id` should link back to the apply_patch tool.
        let apply_patch_id = view
            .turns()
            .flat_map(|t| t.tool_uses.iter())
            .find(|tu| tu.name == "apply_patch")
            .map(|tu| tu.id.clone())
            .expect("apply_patch tool invocation present");
        let fm = view
            .turns()
            .flat_map(|t| t.file_mutations.iter())
            .find(|fm| fm.path == "/tmp/proj/a.rs")
            .expect("file mutation present");
        assert_eq!(fm.tool_id.as_ref(), Some(&apply_patch_id));
        assert_eq!(fm.operation.as_deref(), Some("add"));
        assert!(fm.raw_diff.is_some());
    }

    #[test]
    fn total_usage_populated() {
        let (_t, mgr, id) = setup_session_fixture(&minimal_session());
        let view = to_view(&mgr.read_session(&id).unwrap());
        let u = view.total_usage.as_ref().unwrap();
        assert_eq!(u.input_tokens, Some(100));
        assert_eq!(u.output_tokens, Some(20));
        assert_eq!(u.cache_read_tokens, Some(10));
    }

    #[test]
    fn events_preserve_non_turn_content() {
        let (_t, mgr, id) = setup_session_fixture(&minimal_session());
        let view = to_view(&mgr.read_session(&id).unwrap());
        let kinds: Vec<&str> = view.events().map(|e| e.event_type.as_str()).collect();
        assert!(kinds.contains(&"session_meta"));
        assert!(kinds.contains(&"turn_context"));
        assert!(kinds.contains(&"task_started"));
        assert!(kinds.contains(&"task_complete"));
        assert!(kinds.contains(&"exec_command_end"));
        assert!(kinds.contains(&"patch_apply_end"));
        assert!(kinds.contains(&"token_count"));
    }

    #[test]
    fn tool_category_mapping() {
        assert_eq!(tool_category("exec_command"), Some(ToolCategory::Shell));
        assert_eq!(tool_category("apply_patch"), Some(ToolCategory::FileWrite));
        assert_eq!(tool_category("read_file"), Some(ToolCategory::FileRead));
        assert_eq!(tool_category("grep_search"), Some(ToolCategory::FileSearch));
        assert_eq!(tool_category("web_fetch"), Some(ToolCategory::Network));
        assert_eq!(tool_category("spawn_agent"), Some(ToolCategory::Delegation));
        assert_eq!(tool_category("unknown_xyz"), None);
    }

    #[test]
    fn provider_trait_list_load() {
        let (_t, mgr, _name) = setup_session_fixture(&minimal_session());
        let ids = ConversationProvider::list_conversations(&mgr, "").unwrap();
        // `list_conversations` returns inner session_meta.id, not filename stems.
        assert_eq!(
            ids,
            vec!["019dabc6-8fef-7681-a054-b5bb75fcb97d".to_string()]
        );
        let view = ConversationProvider::load_conversation(
            &mgr,
            "",
            "019dabc6-8fef-7681-a054-b5bb75fcb97d",
        )
        .unwrap();
        assert_eq!(view.turns().count(), 3);
    }

    #[test]
    fn developer_role_becomes_system() {
        let body = [
            r#"{"timestamp":"t","type":"session_meta","payload":{"id":"s","timestamp":"t","cwd":"/","originator":"x","cli_version":"1","source":"cli"}}"#,
            r#"{"timestamp":"t","type":"response_item","payload":{"type":"message","role":"developer","content":[{"type":"input_text","text":"system instructions"}]}}"#,
        ]
        .join("\n");
        let (_t, mgr, id) = setup_session_fixture(&body);
        let view = to_view(&mgr.read_session(&id).unwrap());
        assert_eq!(view.turns().next().unwrap().role, Role::System);
    }
}

#[cfg(test)]
mod ordinal_tests {
    use super::*;
    use crate::background::Effect;
    use toolpath_convo::{BackgroundKind, BackgroundWork};

    /// An ordinal is given at launch and never again on that call: a
    /// piece taken back leaves its ordinal spent, so the next piece under
    /// the id has a key no piece had before.
    #[test]
    fn an_ordinal_taken_back_is_not_given_again() {
        let mut b = Builder::default();
        b.attach_tool_call(
            "2026-01-01T00:00:00Z",
            "c1".into(),
            "exec".into(),
            Value::Null,
        );
        let launch = || Effect::Launch {
            call: "c1".into(),
            work: BackgroundWork::new("4100", BackgroundKind::Task),
        };
        b.apply(vec![launch()]);
        b.apply(vec![Effect::Retract {
            call: "c1".into(),
            id: "4100".into(),
            ended: false,
        }]);
        b.apply(vec![launch(), launch()]);
        let call = &b.turns[0].tool_uses[0];
        let ordinals: Vec<u32> = call.background.iter().map(|w| w.ordinal).collect();
        assert_eq!(ordinals, [1, 2]);
        // Another call, or another id, counts from 0.
        b.apply(vec![Effect::Launch {
            call: "c1".into(),
            work: BackgroundWork::new("4200", BackgroundKind::Task),
        }]);
        assert_eq!(b.turns[0].tool_uses[0].background[2].ordinal, 0);
    }
}
