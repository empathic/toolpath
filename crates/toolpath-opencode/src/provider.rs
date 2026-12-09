//! Implementation of `toolpath-convo` traits for opencode sessions.
//!
//! Unlike Codex's streaming event model, opencode's parts are
//! self-contained: each [`crate::types::ToolPart`] already carries both
//! the tool input and the tool output/error in its [`ToolState`]. So the
//! mapping is mostly a direct translation per part, with minimal
//! cross-part assembly:
//!
//! 1. For each user [`Message`], emit a [`Turn`] with `role: User`
//!    whose `text` is the concatenation of the message's text parts.
//! 2. For each assistant [`Message`], emit a [`Turn`] with
//!    `role: Assistant`:
//!    - `text` ← concatenation of its `text` parts.
//!    - `thinking` ← concatenation of its `reasoning` parts.
//!    - `tool_uses` ← one [`ToolInvocation`] per `tool` part.
//!    - `token_usage` ← summed across all `step-finish` parts (each
//!      is a per-step delta). Falls back to the message-level
//!      `tokens` field if no step-finish parts exist.
//!    - `extra["opencode"]["snapshots"]` ← ordered list of snapshot
//!      SHAs from `step-start`/`step-finish`/`snapshot` parts, used
//!      by the derive layer to fetch file diffs.
//!    - `extra["opencode"]["patches"]` ← any `patch` parts (their
//!      `{hash, files}` records).
//! 3. Non-turn parts land in `ConversationView.items` as events, after
//!    the turns:
//!    `compaction`, `retry`, unknown types.
//! 4. `subtask` parts are captured on the turn's `delegations`
//!    (empty-turn list — the sub-agent's own session lives under
//!    its own id, linked by `session.parent_id`).
//! 5. Background work: a `task` call run with `background: true` (or a
//!    foreground one moved to the background) completes at once with a
//!    receipt; the subagent's end comes later as a synthetic user
//!    message in the parent session. See [`background_launch`] and
//!    [`background_ends`].

use chrono::{TimeZone, Utc};
use serde_json::Value;
use std::collections::HashMap;

use crate::error::Result;
use crate::io::ConvoIO;
use crate::paths::PathResolver;
use crate::types::{
    AssistantMessage, Message, MessageData, Part, PartData, Session, SessionMetadata, Tokens,
    ToolState, UserMessage,
};
use toolpath_convo::{
    BackgroundFinish, BackgroundKind, BackgroundStatus, BackgroundWork, ConversationEvent,
    ConversationMeta, ConversationProvider, ConversationView, ConvoError as ConvoTraitError,
    DelegatedWork, EnvironmentSnapshot, FileMutation, Item, ProducerInfo, Role, SessionBase,
    TokenUsage, ToolCategory, ToolInvocation, ToolResult, Turn,
};

/// Provider for opencode sessions.
#[derive(Default)]
pub struct OpencodeConvo {
    io: ConvoIO,
}

impl OpencodeConvo {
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

    /// Read one session from the older `session`/`message`/`part` tables
    /// into the typed [`Session`]. A session only the current schema
    /// (`session_v2`) has is not found here: read it with
    /// [`Self::load_view`].
    pub fn read_session(&self, session_id: &str) -> Result<Session> {
        self.io.read_session(session_id)
    }

    /// The whole read of one session as a view, from whichever schema has
    /// it (the current one first).
    pub fn load_view(&self, session_id: &str) -> Result<ConversationView> {
        self.io.load_view(session_id)
    }

    pub fn list_sessions(&self) -> Result<Vec<SessionMetadata>> {
        self.io.list_session_metadata(None)
    }

    /// The most recent session of the older tables, typed. A store with
    /// only the current schema has none; the most recent session of either
    /// schema is the first of [`Self::list_sessions`], read with
    /// [`Self::load_view`].
    pub fn most_recent_session(&self) -> Result<Option<Session>> {
        match self.io.list_sessions(None)?.first() {
            Some(s) => Ok(Some(self.read_session(&s.id)?)),
            None => Ok(None),
        }
    }

    /// Read every session the older tables hold, typed. Expensive on large
    /// histories.
    pub fn read_all_sessions(&self) -> Result<Vec<Session>> {
        let metas = self.io.list_sessions(None)?;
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

/// Map an opencode tool name to toolpath's category ontology.
pub fn tool_category(name: &str) -> Option<ToolCategory> {
    match name {
        "read" | "list" | "view" | "ls" => Some(ToolCategory::FileRead),
        "glob" | "grep" | "search" => Some(ToolCategory::FileSearch),
        "write" | "edit" | "multiedit" | "patch" | "delete" => Some(ToolCategory::FileWrite),
        "bash" | "shell" | "exec" | "terminal" => Some(ToolCategory::Shell),
        "webfetch" | "websearch" | "web_fetch" | "web_search" | "fetch" => {
            Some(ToolCategory::Network)
        }
        "task" | "agent" | "subagent" | "spawn_agent" => Some(ToolCategory::Delegation),
        _ => {
            // MCP tools use "mcp__<server>__<tool>" convention. We don't
            // have enough info to categorize those; leave as None.
            None
        }
    }
}

/// Reverse of `tool_category`: pick opencode's native tool name for a
/// given category, disambiguating by `args` shape where needed
/// (e.g. `edit` vs `write`, `glob` vs `grep`).
pub fn native_name(category: ToolCategory, args: &Value) -> Option<&'static str> {
    match category {
        ToolCategory::Shell => Some("bash"),
        ToolCategory::FileRead => Some("read"),
        ToolCategory::FileSearch => Some(if args.get("pattern").is_some() {
            "grep"
        } else {
            "glob"
        }),
        ToolCategory::FileWrite => Some(if args.get("old_string").is_some() {
            "edit"
        } else {
            "write"
        }),
        ToolCategory::Network => Some(if args.get("url").is_some() {
            "webfetch"
        } else {
            "websearch"
        }),
        ToolCategory::Delegation => Some("task"),
    }
}

// ── Session → ConversationView ─────────────────────────────────────

/// Convert a parsed opencode [`Session`] to the provider-agnostic
/// [`ConversationView`] shape. File mutations from the snapshot git repo
/// are not populated; use [`to_view_with_resolver`] when you have one.
pub fn to_view(session: &Session) -> ConversationView {
    to_view_with_resolver(session, &PathResolver::new())
}

/// Like [`to_view`] but opens opencode's snapshot git repository via the
/// resolver and pre-resolves each turn's file mutations against the
/// snapshot pair. Falls back silently when the repo isn't present.
pub fn to_view_with_resolver(session: &Session, resolver: &PathResolver) -> ConversationView {
    let repo = open_snapshot_repo(session, resolver);
    Builder::new(session, repo.as_ref()).build_view()
}

/// opencode's snapshot git repository for `session`, when there is one.
pub(crate) fn open_snapshot_repo(
    session: &Session,
    resolver: &PathResolver,
) -> Option<git2::Repository> {
    resolver
        .snapshot_gitdir(&session.project_id, &session.directory)
        .ok()
        .and_then(|gd| git2::Repository::open(gd).ok())
}

/// One message as a whole read renders it, given what it takes from the
/// messages before it: the last snapshot an earlier assistant turn
/// ended on (`prev_snapshot`, the `before` of this turn's snapshot
/// diff). The turn's background work is launched but never finished
/// here: its ends are in later messages ([`background_ends`]).
pub(crate) fn render_message(
    session: &Session,
    repo: Option<&git2::Repository>,
    prev_snapshot: Option<String>,
    msg: &Message,
) -> (Option<Turn>, Vec<ConversationEvent>) {
    let mut builder = Builder::new(session, repo);
    builder.prev_snapshot_after = prev_snapshot;
    builder.message(msg);
    (builder.turns.pop(), builder.events)
}

/// The last snapshot a message's parts name, which the next assistant
/// turn's snapshot diff starts from. `None` when it names none.
pub(crate) fn last_snapshot(parts: &[Part]) -> Option<String> {
    parts.iter().rev().find_map(|p| match &p.data {
        PartData::StepStart(s) => s.snapshot.clone(),
        PartData::StepFinish(sf) => sf.snapshot.clone(),
        PartData::Snapshot(s) => Some(s.snapshot.clone()),
        _ => None,
    })
}

/// The background work a `task` call left running, read from its
/// completed state: opencode answers a background task (`background:
/// true`, or a foreground one the person moved to the background) at
/// once, with `metadata.background: true`, the subagent session's id as
/// `metadata.jobId`/`sessionId`, and a `<task id=… state="running">`
/// receipt as its output. A foreground task returns only when its
/// subagent has finished, and starts nothing that outlives it.
pub fn background_launch(tp: &crate::types::ToolPart) -> Option<BackgroundWork> {
    if tp.tool != "task" {
        return None;
    }
    let ToolState::Completed(c) = &tp.state else {
        return None;
    };
    if c.metadata.get("background").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let id = ["jobId", "sessionId"]
        .iter()
        .find_map(|k| c.metadata.get(*k).and_then(Value::as_str))
        .map(str::to_string)
        .or_else(|| task_block(&c.output).map(|(id, _)| id))?;
    let label = Some(c.title.clone()).filter(|t| !t.is_empty()).or_else(|| {
        c.input
            .get("description")
            .and_then(Value::as_str)
            .map(str::to_string)
    });
    Some(BackgroundWork {
        id,
        kind: BackgroundKind::Delegation,
        label,
        started_at: Utc.timestamp_millis_opt(c.time.end).single(),
        finished: None,
        // opencode prompts the parent only when the task completes or
        // fails (`notifyBackgroundResult` in `tool/task.ts`); a cancelled
        // one ends with nothing written, so no end says nothing.
        end_recording: toolpath_convo::EndRecording::Unknown,
    })
}

/// The ends of background tasks a message records: opencode tells the
/// parent session a background task finished by prompting it with a
/// synthetic user text part, `<task id="<session>" state="completed">`
/// (or `state="error"`) with a `<summary>`. Each names the task's id;
/// it ends every run of that task still running. A task that was
/// cancelled gets no such message, and reads as running.
pub fn background_ends(msg: &Message) -> Vec<(String, BackgroundFinish)> {
    if !matches!(msg.data, MessageData::User(_)) {
        return Vec::new();
    }
    msg.parts
        .iter()
        .filter_map(|p| match &p.data {
            PartData::Text(t) if t.synthetic == Some(true) => {
                let (id, state) = task_block(&t.text)?;
                let status = match state.as_str() {
                    "completed" => BackgroundStatus::Completed,
                    "error" => BackgroundStatus::Failed,
                    _ => return None,
                };
                Some((
                    id,
                    BackgroundFinish {
                        at: Utc.timestamp_millis_opt(msg.time_created).single(),
                        status,
                        summary: between(&t.text, "<summary>", "</summary>"),
                    },
                ))
            }
            _ => None,
        })
        .collect()
}

/// The id and state of a `<task id="…" state="…">` block that `text`
/// opens with.
fn task_block(text: &str) -> Option<(String, String)> {
    let head = text.trim_start().strip_prefix("<task ")?;
    let head = &head[..head.find('>')?];
    let attr = |name: &str| between(head, &format!("{name}=\""), "\"");
    Some((attr("id")?, attr("state")?))
}

/// The trimmed, non-empty text between `open` and the next `close`.
fn between(text: &str, open: &str, close: &str) -> Option<String> {
    let from = text.find(open)? + open.len();
    let len = text[from..].find(close)?;
    Some(text[from..from + len].trim().to_string()).filter(|s| !s.is_empty())
}

struct Builder<'a> {
    session: &'a Session,
    turns: Vec<Turn>,
    events: Vec<ConversationEvent>,
    files_changed_order: Vec<String>,
    files_changed_seen: std::collections::HashSet<String>,
    total_usage: TokenUsage,
    total_usage_set: bool,
    /// Snapshot git repo, when there is one. Used inline by
    /// `handle_assistant_message` to compute per-turn `file_mutations`
    /// from snapshot tree↔tree diffs.
    snapshot_repo: Option<&'a git2::Repository>,
    /// The previous assistant turn's ending snapshot SHA. Used as the
    /// `before` of the next turn's snapshot pair so intermediate state
    /// captures correctly.
    prev_snapshot_after: Option<String>,
    /// Background runs with no end yet, by task id: (turn index, call
    /// index) of the call that launched each, in launch order.
    running: HashMap<String, Vec<(usize, usize)>>,
}

impl<'a> Builder<'a> {
    fn new(session: &'a Session, snapshot_repo: Option<&'a git2::Repository>) -> Self {
        Self {
            session,
            turns: Vec::new(),
            events: Vec::new(),
            files_changed_order: Vec::new(),
            files_changed_seen: std::collections::HashSet::new(),
            total_usage: TokenUsage::default(),
            total_usage_set: false,
            snapshot_repo,
            prev_snapshot_after: None,
            running: HashMap::new(),
        }
    }

    fn build_view(self) -> ConversationView {
        let session_version = self.session.version.clone();
        let session_directory = self.session.directory.to_string_lossy().to_string();
        let session_project_id = self.session.project_id.clone();

        let mut view = self.build();

        // Producer + base.
        view.producer = Some(ProducerInfo {
            name: "opencode".into(),
            version: Some(session_version),
        });
        view.base = Some(SessionBase {
            working_dir: Some(session_directory),
            vcs_revision: Some(session_project_id),
            vcs_branch: None,
            vcs_remote: None,
        });

        // opencode's wire format carries `parentID` on assistant messages
        // pointing back at the previous user message — that's the natural
        // chain. User messages legitimately have no parent. Don't
        // synthesize anything here (would break the matrix idempotence:
        // user turns would gain a synthetic parent that the projector
        // can't preserve, causing parent_id graphs to diverge across
        // iterations).

        // Refresh files_changed so it matches what landed on turns.
        let mut seen = std::collections::HashSet::new();
        let mut ordered = Vec::new();
        for turn in view.turns() {
            for fm in &turn.file_mutations {
                if seen.insert(fm.path.clone()) {
                    ordered.push(fm.path.clone());
                }
            }
        }
        view.files_changed = ordered;
        view
    }

    /// Fold one message into the turns and events.
    fn message(&mut self, msg: &Message) {
        match &msg.data {
            MessageData::User(u) => self.handle_user_message(msg, u),
            MessageData::Assistant(a) => self.handle_assistant_message(msg, a),
            MessageData::Other => {
                self.events.push(ConversationEvent {
                    id: format!("msg-other-{}", msg.id),
                    timestamp: millis_to_iso(msg.time_created),
                    parent_id: None,
                    event_type: "message.other".into(),
                    data: HashMap::new(),
                });
            }
        }
    }

    fn build(mut self) -> ConversationView {
        let session = self.session;
        for msg in &session.messages {
            self.message(msg);
        }

        ConversationView {
            id: self.session.id.clone(),
            started_at: Utc.timestamp_millis_opt(self.session.time_created).single(),
            last_activity: Utc.timestamp_millis_opt(self.session.time_updated).single(),
            items: self
                .turns
                .into_iter()
                .map(Item::Turn)
                .chain(self.events.into_iter().map(Item::Event))
                .collect(),
            total_usage: if self.total_usage_set {
                Some(self.total_usage)
            } else {
                None
            },
            provider_id: Some("opencode".into()),
            files_changed: self.files_changed_order,
            session_ids: vec![self.session.id.clone()],
            ..Default::default()
        }
    }

    fn handle_user_message(&mut self, msg: &Message, u: &UserMessage) {
        // A background task's end ends every run of it still running.
        for (id, finish) in background_ends(msg) {
            for (turn, call) in self.running.remove(&id).unwrap_or_default() {
                if let Some(work) = self.turns[turn].tool_uses[call].background.as_mut() {
                    work.finished = Some(finish.clone());
                }
            }
        }
        // `system` is the system text that preceded this user message: its own turn, before it.
        if let Some(sys) = u.system.as_deref().filter(|s| !s.is_empty()) {
            self.turns.push(Turn {
                provider: None,
                id: format!("{}-system", msg.id),
                parent_id: None,
                group_id: None,
                role: Role::System,
                timestamp: millis_to_iso(msg.time_created),
                text: sys.to_string(),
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
            });
        }
        let text = concat_text_parts(&msg.parts);
        let environment = Some(EnvironmentSnapshot {
            working_dir: Some(self.session.directory.to_string_lossy().to_string()),
            vcs_branch: None,
            vcs_revision: None,
        });

        self.turns.push(Turn {
            provider: None,
            id: msg.id.clone(),
            parent_id: None,
            group_id: None,
            role: Role::User,
            timestamp: millis_to_iso(msg.time_created),
            text,
            thinking: None,
            thinking_signature: None,
            tool_uses: Vec::new(),
            model: None,
            stop_reason: None,
            token_usage: None,
            attributed_token_usage: None,
            environment,
            delegations: Vec::new(),
            file_mutations: Vec::new(),
        });
    }

    fn handle_assistant_message(&mut self, msg: &Message, a: &AssistantMessage) {
        let mut text_chunks: Vec<String> = Vec::new();
        let mut thinking_chunks: Vec<String> = Vec::new();
        let mut tool_uses: Vec<ToolInvocation> = Vec::new();
        let mut snapshots: Vec<String> = Vec::new();
        let mut delegations: Vec<DelegatedWork> = Vec::new();
        let mut step_usage = TokenUsage::default();
        let mut step_usage_set = false;
        let mut stop_reason: Option<String> = None;

        for p in &msg.parts {
            match &p.data {
                PartData::Text(t) => {
                    if !t.text.is_empty() {
                        text_chunks.push(t.text.clone());
                    }
                }
                PartData::Reasoning(r) => {
                    if !r.text.is_empty() {
                        thinking_chunks.push(r.text.clone());
                    }
                }
                PartData::Tool(tp) => {
                    let mut call = to_invocation(
                        tp,
                        &mut self.files_changed_order,
                        &mut self.files_changed_seen,
                    );
                    call.background = background_launch(tp);
                    if let Some(work) = &call.background {
                        self.running
                            .entry(work.id.clone())
                            .or_default()
                            .push((self.turns.len(), tool_uses.len()));
                    }
                    tool_uses.push(call);
                }
                PartData::StepStart(s) => {
                    if let Some(sh) = &s.snapshot
                        && snapshots.last().is_none_or(|l| l != sh)
                    {
                        snapshots.push(sh.clone());
                    }
                }
                PartData::StepFinish(sf) => {
                    if let Some(sh) = &sf.snapshot
                        && snapshots.last().is_none_or(|l| l != sh)
                    {
                        snapshots.push(sh.clone());
                    }
                    accumulate_tokens(&mut step_usage, &sf.tokens);
                    step_usage_set = true;
                    stop_reason = Some(sf.reason.clone());
                }
                PartData::Snapshot(s) => {
                    if snapshots.last().is_none_or(|l| l != &s.snapshot) {
                        snapshots.push(s.snapshot.clone());
                    }
                }
                PartData::Patch(pp) => {
                    for f in &pp.files {
                        if self.files_changed_seen.insert(f.clone()) {
                            self.files_changed_order.push(f.clone());
                        }
                    }
                }
                PartData::Subtask(st) => {
                    delegations.push(DelegatedWork {
                        agent_id: st.agent.clone(),
                        prompt: st.prompt.clone(),
                        turns: Vec::new(),
                        result: None,
                    });
                }
                PartData::File(f) => {
                    self.events.push(ConversationEvent {
                        id: format!("file-{}", p.id),
                        timestamp: millis_to_iso(p.time_created),
                        parent_id: Some(msg.id.clone()),
                        event_type: "part.file".into(),
                        data: to_data_map(&serde_json::to_value(f).unwrap_or(Value::Null)),
                    });
                }
                PartData::Agent(ag) => {
                    self.events.push(ConversationEvent {
                        id: format!("agent-{}", p.id),
                        timestamp: millis_to_iso(p.time_created),
                        parent_id: Some(msg.id.clone()),
                        event_type: "part.agent".into(),
                        data: to_data_map(&serde_json::to_value(ag).unwrap_or(Value::Null)),
                    });
                }
                PartData::Retry(r) => {
                    self.events.push(ConversationEvent {
                        id: format!("retry-{}", p.id),
                        timestamp: millis_to_iso(p.time_created),
                        parent_id: Some(msg.id.clone()),
                        event_type: "part.retry".into(),
                        data: to_data_map(&serde_json::to_value(r).unwrap_or(Value::Null)),
                    });
                }
                PartData::Compaction(c) => {
                    self.events.push(ConversationEvent {
                        id: format!("compaction-{}", p.id),
                        timestamp: millis_to_iso(p.time_created),
                        parent_id: Some(msg.id.clone()),
                        event_type: "part.compaction".into(),
                        data: to_data_map(&serde_json::to_value(c).unwrap_or(Value::Null)),
                    });
                }
                PartData::Unknown => {
                    self.events.push(ConversationEvent {
                        id: format!("unknown-{}", p.id),
                        timestamp: millis_to_iso(p.time_created),
                        parent_id: Some(msg.id.clone()),
                        event_type: "part.unknown".into(),
                        data: HashMap::new(),
                    });
                }
            }
        }

        // Prefer step-summed tokens over the message-level snapshot —
        // the step deltas capture the real per-step work. Absent or
        // all-zero counters mean "spend unknown", not "a zero-cost API
        // call": decode to None, never Some(zeros) (foreign-source
        // projections write zero placeholders into required fields).
        let token_usage = if step_usage_set && !is_usage_zero(&step_usage) {
            Some(step_usage.clone())
        } else {
            let u = tokens_to_convo(&a.tokens);
            if is_usage_zero(&u) { None } else { Some(u) }
        };

        if let Some(u) = token_usage.as_ref() {
            accumulate_total(&mut self.total_usage, u);
            self.total_usage_set = true;
        }

        let environment = Some(EnvironmentSnapshot {
            working_dir: Some(a.path.cwd.to_string_lossy().to_string()),
            vcs_branch: None,
            vcs_revision: None,
        });

        // Compute `file_mutations` for this turn inline:
        //   1. If we have a snapshot repo AND a snapshot pair (prev_after,
        //      this turn's last snapshot), walk the git2 tree↔tree diff
        //      and add a FileMutation per touched file.
        //   2. For any file-write tool whose path wasn't covered by the
        //      snapshot diff, add a tool-input-derived FileMutation
        //      (catches gitignored paths and the no-repo case).
        // A delegation-type tool call (`task`) is a delegation too, beside the `subtask` parts.
        delegations.extend(tool_uses.iter().filter_map(ToolInvocation::as_delegation));
        let file_mutations =
            self.compute_turn_mutations(&snapshots, &tool_uses, &a.path.cwd.to_string_lossy());

        self.turns.push(Turn {
            provider: None,
            id: msg.id.clone(),
            parent_id: if a.parent_id.is_empty() {
                None
            } else {
                Some(a.parent_id.clone())
            },
            group_id: None,
            role: Role::Assistant,
            timestamp: millis_to_iso(msg.time_created),
            text: text_chunks.join("\n\n"),
            thinking: if thinking_chunks.is_empty() {
                None
            } else {
                Some(thinking_chunks.join("\n\n"))
            },
            thinking_signature: None,
            tool_uses,
            model: if a.model_id.is_empty() {
                None
            } else {
                Some(a.model_id.clone())
            },
            stop_reason: stop_reason.or_else(|| a.finish.clone()),
            token_usage,
            attributed_token_usage: None,
            environment,
            delegations,
            file_mutations,
        });
    }

    fn compute_turn_mutations(
        &mut self,
        snapshots: &[String],
        tool_uses: &[ToolInvocation],
        working_dir: &str,
    ) -> Vec<FileMutation> {
        turn_mutations(
            self.snapshot_repo,
            &mut self.prev_snapshot_after,
            snapshots,
            tool_uses,
            Some(working_dir),
        )
    }
}

/// An assistant turn's file mutations, for either schema: the snapshot
/// repository's diff from the snapshot the previous assistant turn ended
/// on (`prev_snapshot`; this turn's first snapshot when there is none, or
/// when the repository does not hold it) to the last one this turn names.
/// Each file-writing call (`ToolCategory::FileWrite`) is matched to the
/// diff's change of the file it names (its path taken relative to
/// `working_dir`, as the derived document keys it) and attributed to it;
/// a file it names that the diff does not cover (a gitignored path, no
/// repository) gets a change from the call alone. Reads, searches and
/// other calls make none. Advances `prev_snapshot` to this turn's last
/// snapshot.
pub(crate) fn turn_mutations(
    repo: Option<&git2::Repository>,
    prev_snapshot: &mut Option<String>,
    snapshots: &[String],
    tool_uses: &[ToolInvocation],
    working_dir: Option<&str>,
) -> Vec<FileMutation> {
    let mut out: Vec<FileMutation> = Vec::new();

    // Snapshot diff (when repo + pair available).
    if let (Some(repo), Some(first), Some(last)) = (repo, snapshots.first(), snapshots.last()) {
        let mut before = prev_snapshot.clone().unwrap_or_else(|| first.clone());
        // The snapshot an earlier turn ended on may live in another
        // repository (a session moved, a migrated session re-homed):
        // this turn's own first snapshot is then where it starts.
        if before != *first && repo.revparse_single(&before).is_err() {
            before = first.clone();
        }
        let after = last.clone();
        *prev_snapshot = Some(after.clone());
        if before != after {
            match diff_trees(repo, &before, &after) {
                Ok(mutations) => out.extend(mutations),
                Err(e) => {
                    eprintln!(
                        "Warning: snapshot diff {}..{} failed: {}",
                        &before[..before.len().min(8)],
                        &after[..after.len().min(8)],
                        e
                    );
                }
            }
        }
    } else if let Some(last) = snapshots.last() {
        // Track even when we can't diff, so subsequent turns still
        // chain off the right `before`.
        *prev_snapshot = Some(last.clone());
    }

    // Each file-writing call: the diff's change of its file, attributed
    // to it, or a change from its input when the diff has none.
    for tu in tool_uses {
        if tu.category != Some(ToolCategory::FileWrite) {
            continue;
        }
        let Some(path) = tool_input_file_path(tu) else {
            continue;
        };
        let path = toolpath_convo::derive::normalize_artifact_path(&path, working_dir);
        match out.iter_mut().find(|m| m.path == path) {
            Some(m) => {
                if m.tool_id.is_none() {
                    m.tool_id = Some(tu.id.clone());
                }
            }
            None => out.push(FileMutation {
                path,
                tool_id: Some(tu.id.clone()),
                operation: Some(tool_to_operation(&tu.name).to_string()),
                ..Default::default()
            }),
        }
    }

    out
}

fn concat_text_parts(parts: &[Part]) -> String {
    let mut chunks = Vec::new();
    for p in parts {
        if let PartData::Text(t) = &p.data
            && !t.text.is_empty()
            && !t.ignored.unwrap_or(false)
        {
            chunks.push(t.text.clone());
        }
    }
    chunks.join("\n\n")
}

fn to_invocation(
    tp: &crate::types::ToolPart,
    files_changed_order: &mut Vec<String>,
    files_changed_seen: &mut std::collections::HashSet<String>,
) -> ToolInvocation {
    let input = tp.state.input().cloned().unwrap_or(Value::Null);
    let result = match &tp.state {
        ToolState::Completed(c) => Some(ToolResult {
            content: c.output.clone(),
            is_error: false,
        }),
        ToolState::Error(e) => Some(ToolResult {
            content: e.error.clone(),
            is_error: true,
        }),
        _ => None,
    };

    // Opportunistically collect files-changed from tool inputs.
    if matches!(tp.tool.as_str(), "edit" | "write" | "multiedit" | "patch")
        && let Some(path) = input
            .get("filePath")
            .or_else(|| input.get("file_path"))
            .or_else(|| input.get("path"))
            .and_then(|v| v.as_str())
        && files_changed_seen.insert(path.to_string())
    {
        files_changed_order.push(path.to_string());
    }

    ToolInvocation {
        id: tp.call_id.clone(),
        name: tp.tool.clone(),
        input,
        result,
        category: tool_category(&tp.tool),
        background: None,
    }
}

fn accumulate_tokens(total: &mut TokenUsage, step: &Tokens) {
    add_u32(&mut total.input_tokens, step.input as u32);
    // opencode reports `reasoning` as a SEPARATE additive category
    // (`total == input + output + reasoning + cache`), unlike Claude/OpenAI
    // where reasoning is already inside `output`. Fold it into output_tokens
    // so the IR's `output` means "all generated tokens" consistently and the
    // session total isn't under-counted.
    add_u32(
        &mut total.output_tokens,
        (step.output + step.reasoning) as u32,
    );
    add_u32(&mut total.cache_read_tokens, step.cache.read as u32);
    add_u32(&mut total.cache_write_tokens, step.cache.write as u32);
    // Memoize the reasoning slice we just folded into output. It's
    // INFORMATIONAL (never summed into the total — output already counts
    // it); the invariant is Σ(inner) = reasoning ≤ output. Accumulates
    // across step-finish parts exactly like output does.
    add_reasoning_breakdown(total, step.reasoning as u32);
}

/// Add `reasoning` to `breakdowns["output"]["reasoning"]`, creating the
/// nested maps as needed. No-op when `reasoning` is 0 so a zero-reasoning
/// turn keeps an empty `breakdowns` map (omitted from serialization).
fn add_reasoning_breakdown(usage: &mut TokenUsage, reasoning: u32) {
    if reasoning == 0 {
        return;
    }
    let slot = usage
        .breakdowns
        .entry("output".to_string())
        .or_default()
        .entry("reasoning".to_string())
        .or_insert(0);
    *slot = slot.saturating_add(reasoning);
}

fn add_u32(slot: &mut Option<u32>, delta: u32) {
    if delta == 0 {
        return;
    }
    *slot = Some(slot.unwrap_or(0).saturating_add(delta));
}

fn tokens_to_convo(t: &Tokens) -> TokenUsage {
    let mut usage = TokenUsage {
        input_tokens: if t.input == 0 {
            None
        } else {
            Some(t.input as u32)
        },
        // Fold reasoning into output (additive in opencode — see
        // `accumulate_tokens`).
        output_tokens: if t.output + t.reasoning == 0 {
            None
        } else {
            Some((t.output + t.reasoning) as u32)
        },
        cache_read_tokens: if t.cache.read == 0 {
            None
        } else {
            Some(t.cache.read as u32)
        },
        cache_write_tokens: if t.cache.write == 0 {
            None
        } else {
            Some(t.cache.write as u32)
        },
        ..Default::default()
    };
    // Memoize the reasoning slice folded into output (no-op when 0).
    add_reasoning_breakdown(&mut usage, t.reasoning as u32);
    usage
}

fn is_usage_zero(u: &TokenUsage) -> bool {
    u.input_tokens.is_none()
        && u.output_tokens.is_none()
        && u.cache_read_tokens.is_none()
        && u.cache_write_tokens.is_none()
}

fn accumulate_total(total: &mut TokenUsage, delta: &TokenUsage) {
    if let Some(v) = delta.input_tokens {
        add_u32(&mut total.input_tokens, v);
    }
    if let Some(v) = delta.output_tokens {
        add_u32(&mut total.output_tokens, v);
    }
    if let Some(v) = delta.cache_read_tokens {
        add_u32(&mut total.cache_read_tokens, v);
    }
    if let Some(v) = delta.cache_write_tokens {
        add_u32(&mut total.cache_write_tokens, v);
    }
    // Breakdowns add class by class like the counters they decompose, so
    // the session total carries the turns' `output.reasoning` (as
    // `toolpath_convo::extract_conversation` rebuilds it from a document).
    for (class, inner) in &delta.breakdowns {
        let target = total.breakdowns.entry(class.clone()).or_default();
        for (sub, n) in inner {
            let slot = target.entry(sub.clone()).or_insert(0);
            *slot = slot.saturating_add(*n);
        }
    }
}

fn millis_to_iso(ms: i64) -> String {
    Utc.timestamp_millis_opt(ms)
        .single()
        .map(|t| t.to_rfc3339())
        .unwrap_or_else(|| ms.to_string())
}

fn to_data_map(v: &Value) -> HashMap<String, Value> {
    match v {
        Value::Object(m) => m.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        _ => {
            let mut m = HashMap::new();
            m.insert("value".into(), v.clone());
            m
        }
    }
}

// ── ConversationProvider trait impl ─────────────────────────────────

impl ConversationProvider for OpencodeConvo {
    fn list_conversations(&self, _project: &str) -> toolpath_convo::Result<Vec<String>> {
        let metas = self
            .list_sessions()
            .map_err(|e| ConvoTraitError::Provider(e.to_string()))?;
        Ok(metas.into_iter().map(|m| m.id).collect())
    }

    fn load_conversation(
        &self,
        _project: &str,
        conversation_id: &str,
    ) -> toolpath_convo::Result<ConversationView> {
        self.load_view(conversation_id)
            .map_err(|e| ConvoTraitError::Provider(e.to_string()))
    }

    /// opencode leaves a `task` run in the background running past its
    /// call and records its end in the parent session
    /// ([`background_launch`], [`background_ends`]); every other call,
    /// a foreground `task` included, has done its work when it returns.
    fn reports_background_work(&self) -> bool {
        true
    }

    fn load_metadata(
        &self,
        _project: &str,
        conversation_id: &str,
    ) -> toolpath_convo::Result<ConversationMeta> {
        let m = self
            .io
            .read_metadata(conversation_id)
            .map_err(|e| ConvoTraitError::Provider(e.to_string()))?;
        Ok(ConversationMeta {
            id: m.id,
            started_at: m.started_at,
            last_activity: m.last_activity,
            message_count: m.message_count,
            file_path: Some(m.directory),
            predecessor: None,
            successor: None,
        })
    }

    fn list_metadata(&self, _project: &str) -> toolpath_convo::Result<Vec<ConversationMeta>> {
        let metas = self
            .list_sessions()
            .map_err(|e| ConvoTraitError::Provider(e.to_string()))?;
        Ok(metas
            .into_iter()
            .map(|m| ConversationMeta {
                id: m.id,
                started_at: m.started_at,
                last_activity: m.last_activity,
                message_count: m.message_count,
                file_path: Some(m.directory),
                predecessor: None,
                successor: None,
            })
            .collect())
    }
}

// ── Snapshot diff helpers ──────────────────────────────────────────────

fn tool_input_file_path(tu: &ToolInvocation) -> Option<String> {
    tu.input
        .get("filePath")
        .or_else(|| tu.input.get("file_path"))
        .or_else(|| tu.input.get("path"))
        .and_then(|v| v.as_str())
        .map(str::to_string)
}

fn tool_to_operation(name: &str) -> &'static str {
    match name {
        "write" => "add",
        "edit" | "multiedit" | "patch" => "update",
        "delete" | "rm" => "delete",
        _ => "touch",
    }
}

fn diff_trees(
    repo: &git2::Repository,
    before: &str,
    after: &str,
) -> std::result::Result<Vec<FileMutation>, git2::Error> {
    let before_obj = repo.revparse_single(before)?;
    let after_obj = repo.revparse_single(after)?;
    let before_tree = before_obj.peel_to_tree()?;
    let after_tree = after_obj.peel_to_tree()?;

    let mut opts = git2::DiffOptions::new();
    opts.context_lines(3);
    opts.include_ignored(false);
    opts.ignore_submodules(true);
    let diff = repo.diff_tree_to_tree(Some(&before_tree), Some(&after_tree), Some(&mut opts))?;

    use std::path::PathBuf;
    let mut by_path: HashMap<PathBuf, (String, &'static str, Option<PathBuf>)> = HashMap::new();

    diff.print(git2::DiffFormat::Patch, |delta, _hunk, line| {
        let Some(new_path) = delta.new_file().path() else {
            if let Some(old) = delta.old_file().path() {
                let buf = by_path
                    .entry(old.to_path_buf())
                    .or_insert_with(|| (String::new(), "delete", None));
                append_diff_line(&mut buf.0, line);
            }
            return true;
        };
        let op = classify_delta(&delta);
        let entry = by_path.entry(new_path.to_path_buf()).or_insert_with(|| {
            (
                String::new(),
                op,
                delta.old_file().path().map(|p| p.to_path_buf()),
            )
        });
        append_diff_line(&mut entry.0, line);
        true
    })?;

    let mut out: Vec<FileMutation> = by_path
        .into_iter()
        .map(|(path, (raw_diff, op, old_path))| FileMutation {
            path: path.to_string_lossy().into_owned(),
            tool_id: None,
            operation: Some(op.to_string()),
            raw_diff: if raw_diff.is_empty() {
                None
            } else {
                Some(raw_diff)
            },
            before: None,
            after: None,
            rename_to: if op == "rename" {
                old_path.map(|p| p.to_string_lossy().into_owned())
            } else {
                None
            },
        })
        .collect();
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

fn classify_delta(delta: &git2::DiffDelta) -> &'static str {
    use git2::Delta;
    match delta.status() {
        Delta::Added => "add",
        Delta::Deleted => "delete",
        Delta::Modified => "update",
        Delta::Renamed => "rename",
        Delta::Copied => "copy",
        Delta::Typechange => "update",
        _ => "update",
    }
}

fn append_diff_line(buf: &mut String, line: git2::DiffLine<'_>) {
    use git2::DiffLineType;
    let prefix = match line.origin_value() {
        DiffLineType::Context => " ",
        DiffLineType::Addition => "+",
        DiffLineType::Deletion => "-",
        DiffLineType::ContextEOFNL | DiffLineType::AddEOFNL | DiffLineType::DeleteEOFNL => "",
        _ => "",
    };
    buf.push_str(prefix);
    if let Ok(s) = std::str::from_utf8(line.content()) {
        buf.push_str(s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;
    use std::fs;
    use tempfile::TempDir;

    fn setup(body_sql: &str) -> (TempDir, OpencodeConvo) {
        let temp = TempDir::new().unwrap();
        let data = temp.path().join(".local/share/opencode");
        fs::create_dir_all(&data).unwrap();
        let conn = Connection::open(data.join("opencode.db")).unwrap();
        conn.execute_batch(&format!(
            r#"
            CREATE TABLE project (
              id text PRIMARY KEY, worktree text NOT NULL, vcs text, name text,
              icon_url text, icon_color text,
              time_created integer NOT NULL, time_updated integer NOT NULL,
              time_initialized integer, sandboxes text NOT NULL, commands text
            );
            CREATE TABLE session (
              id text PRIMARY KEY, project_id text NOT NULL, parent_id text,
              slug text NOT NULL, directory text NOT NULL, title text NOT NULL,
              version text NOT NULL, share_url text,
              summary_additions integer, summary_deletions integer,
              summary_files integer, summary_diffs text, revert text, permission text,
              time_created integer NOT NULL, time_updated integer NOT NULL,
              time_compacting integer, time_archived integer, workspace_id text
            );
            CREATE TABLE message (
              id text PRIMARY KEY, session_id text NOT NULL,
              time_created integer NOT NULL, time_updated integer NOT NULL,
              data text NOT NULL
            );
            CREATE TABLE part (
              id text PRIMARY KEY, message_id text NOT NULL, session_id text NOT NULL,
              time_created integer NOT NULL, time_updated integer NOT NULL,
              data text NOT NULL
            );
            {body_sql}
        "#
        ))
        .unwrap();
        drop(conn);
        let resolver = PathResolver::new()
            .with_home(temp.path())
            .with_data_dir(&data);
        (temp, OpencodeConvo::with_resolver(resolver))
    }

    const BASIC_SQL: &str = r#"
        INSERT INTO project (id, worktree, time_created, time_updated, sandboxes)
          VALUES ('proj', '/tmp/proj', 1000, 3000, '[]');
        INSERT INTO session (id, project_id, slug, directory, title, version,
                             time_created, time_updated)
          VALUES ('ses_x', 'proj', 'slug', '/tmp/proj', 'T', '1.3.10', 1000, 3000);
        INSERT INTO message (id, session_id, time_created, time_updated, data) VALUES
          ('m1','ses_x',1001,1001,
           '{"role":"user","time":{"created":1001},"agent":"build","model":{"providerID":"opencode","modelID":"big-pickle"}}'),
          ('m2','ses_x',1002,1100,
           '{"parentID":"m1","role":"assistant","mode":"build","agent":"build","path":{"cwd":"/tmp/proj","root":"/tmp/proj"},"cost":0.01,"tokens":{"input":100,"output":20,"reasoning":5,"cache":{"read":10,"write":0}},"modelID":"claude","providerID":"anthropic","time":{"created":1002,"completed":1100},"finish":"stop"}');
        INSERT INTO part (id, message_id, session_id, time_created, time_updated, data) VALUES
          ('p1','m1','ses_x',1001,1001,'{"type":"text","text":"make a pickle"}'),
          ('p2','m2','ses_x',1002,1002,'{"type":"step-start","snapshot":"snap_a"}'),
          ('p3','m2','ses_x',1003,1003,'{"type":"reasoning","text":"I should write main.cpp","time":{"start":1003,"end":1004}}'),
          ('p4','m2','ses_x',1005,1005,'{"type":"tool","tool":"bash","callID":"call_1","state":{"status":"completed","input":{"command":"ls"},"output":"files\n","title":"List","metadata":{"exit":0},"time":{"start":1005,"end":1006}}}'),
          ('p5','m2','ses_x',1007,1007,'{"type":"tool","tool":"write","callID":"call_2","state":{"status":"completed","input":{"filePath":"/tmp/proj/main.cpp","content":"int main(){}\n"},"output":"wrote","title":"Write","metadata":{"bytes":13},"time":{"start":1007,"end":1008}}}'),
          ('p6','m2','ses_x',1009,1009,'{"type":"text","text":"done!"}'),
          ('p7','m2','ses_x',1010,1010,'{"type":"step-finish","reason":"stop","snapshot":"snap_b","tokens":{"input":100,"output":20,"reasoning":5,"cache":{"read":10,"write":0}},"cost":0.01}');
    "#;

    #[test]
    fn basic_view_shape() {
        let (_t, mgr) = setup(BASIC_SQL);
        let s = mgr.read_session("ses_x").unwrap();
        let view = to_view(&s);

        assert_eq!(view.id, "ses_x");
        assert_eq!(view.provider_id.as_deref(), Some("opencode"));
        let turns: Vec<_> = view.turns().collect();
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].role, Role::User);
        assert_eq!(turns[0].text, "make a pickle");
        assert_eq!(turns[1].role, Role::Assistant);
        assert_eq!(turns[1].text, "done!");
        assert_eq!(
            turns[1].thinking.as_deref(),
            Some("I should write main.cpp")
        );
    }

    #[test]
    fn tool_invocations_paired() {
        let (_t, mgr) = setup(BASIC_SQL);
        let view = to_view(&mgr.read_session("ses_x").unwrap());
        let assistant = view.turns().nth(1).unwrap();
        assert_eq!(assistant.tool_uses.len(), 2);
        let bash = &assistant.tool_uses[0];
        assert_eq!(bash.name, "bash");
        assert_eq!(bash.category, Some(ToolCategory::Shell));
        assert_eq!(bash.result.as_ref().unwrap().content, "files\n");
        let write = &assistant.tool_uses[1];
        assert_eq!(write.name, "write");
        assert_eq!(write.category, Some(ToolCategory::FileWrite));
    }

    #[test]
    fn files_changed_from_tool_input() {
        let (_t, mgr) = setup(BASIC_SQL);
        let view = to_view(&mgr.read_session("ses_x").unwrap());
        // Relative to the turn's working directory, as the document keys it.
        assert_eq!(view.files_changed, vec!["main.cpp".to_string()]);
    }

    #[test]
    fn only_write_tools_become_file_mutations() {
        // read, list and grep carry a path-shaped input too (a directory even), but change
        // nothing; only the write tool is a file mutation.
        let body = r#"
            INSERT INTO project (id, worktree, time_created, time_updated, sandboxes)
              VALUES ('p','/p',1,2,'[]');
            INSERT INTO session (id, project_id, slug, directory, title, version, time_created, time_updated)
              VALUES ('s','p','slug','/p','T','1.0.0',1,2);
            INSERT INTO message (id, session_id, time_created, time_updated, data) VALUES
              ('m','s',1,1,'{"parentID":"","role":"assistant","mode":"b","agent":"b","path":{"cwd":"/p","root":"/p"},"cost":0,"tokens":{"input":1,"output":1,"reasoning":0,"cache":{"read":0,"write":0}},"modelID":"m","providerID":"p","time":{"created":1}}');
            INSERT INTO part (id, message_id, session_id, time_created, time_updated, data) VALUES
              ('p1','m','s',1,1,'{"type":"tool","tool":"read","callID":"c1","state":{"status":"completed","input":{"filePath":"/p/src"},"output":"dir","title":"r","metadata":{},"time":{"start":1,"end":2}}}'),
              ('p2','m','s',2,2,'{"type":"tool","tool":"grep","callID":"c2","state":{"status":"completed","input":{"path":"/p/lib","pattern":"x"},"output":"","title":"g","metadata":{},"time":{"start":2,"end":3}}}'),
              ('p3','m','s',3,3,'{"type":"tool","tool":"write","callID":"c3","state":{"status":"completed","input":{"filePath":"/p/out.txt","content":"x"},"output":"ok","title":"w","metadata":{},"time":{"start":3,"end":4}}}'),
              ('p4','m','s',4,4,'{"type":"step-finish","reason":"stop","tokens":{"input":1,"output":1,"reasoning":0,"cache":{"read":0,"write":0}}}');
        "#;
        let (_t, mgr) = setup(body);
        let view = to_view(&mgr.read_session("s").unwrap());
        let paths: Vec<_> = view
            .turns()
            .next()
            .unwrap()
            .file_mutations
            .iter()
            .map(|m| (m.path.as_str(), m.operation.as_deref()))
            .collect();
        // Normalised against the session directory, as every mutation path is.
        assert_eq!(paths, vec![("out.txt", Some("add"))]);
    }

    #[test]
    fn step_finish_drives_token_usage() {
        let (_t, mgr) = setup(BASIC_SQL);
        let view = to_view(&mgr.read_session("ses_x").unwrap());
        let u = view.turns().nth(1).unwrap().token_usage.as_ref().unwrap();
        assert_eq!(u.input_tokens, Some(100));
        // output (20) + reasoning (5): opencode reports reasoning as a
        // separate additive category, folded into output here.
        assert_eq!(u.output_tokens, Some(25));
        assert_eq!(u.cache_read_tokens, Some(10));

        // The reasoning slice (5) is also memoized under
        // breakdowns["output"]["reasoning"] — it's the SAME number folded
        // into output, so Σ(inner) = 5 ≤ output (25).
        assert_eq!(
            u.breakdowns.get("output").and_then(|m| m.get("reasoning")),
            Some(&5u32)
        );

        let total = view.total_usage.as_ref().unwrap();
        assert_eq!(total.input_tokens, Some(100));
        assert_eq!(total.output_tokens, Some(25));
    }

    #[test]
    fn zero_reasoning_yields_no_breakdowns() {
        // output present but reasoning 0 → token_usage exists, but no
        // breakdowns entry (empty map, omitted from serialization).
        let body = r#"
            INSERT INTO project (id, worktree, time_created, time_updated, sandboxes)
              VALUES ('p','/p',1,2,'[]');
            INSERT INTO session (id, project_id, slug, directory, title, version, time_created, time_updated)
              VALUES ('s','p','slug','/p','T','1.0.0',1,2);
            INSERT INTO message (id, session_id, time_created, time_updated, data) VALUES
              ('m','s',1,1,'{"parentID":"","role":"assistant","mode":"b","agent":"b","path":{"cwd":"/p","root":"/p"},"cost":0,"tokens":{"input":10,"output":20,"reasoning":0,"cache":{"read":0,"write":0}},"modelID":"m","providerID":"p","time":{"created":1}}');
            INSERT INTO part (id, message_id, session_id, time_created, time_updated, data) VALUES
              ('p1','m','s',1,1,'{"type":"step-finish","reason":"stop","tokens":{"input":10,"output":20,"reasoning":0,"cache":{"read":0,"write":0}}}');
        "#;
        let (_t, mgr) = setup(body);
        let view = to_view(&mgr.read_session("s").unwrap());
        let u = view.turns().next().unwrap().token_usage.as_ref().unwrap();
        assert_eq!(u.output_tokens, Some(20));
        assert!(u.breakdowns.is_empty());
    }

    #[test]
    fn reasoning_accumulates_across_step_finishes() {
        // Two step-finish parts in one turn: reasoning 5 then 7 → output
        // total folds 12, and breakdowns["output"]["reasoning"] == 12.
        let body = r#"
            INSERT INTO project (id, worktree, time_created, time_updated, sandboxes)
              VALUES ('p','/p',1,2,'[]');
            INSERT INTO session (id, project_id, slug, directory, title, version, time_created, time_updated)
              VALUES ('s','p','slug','/p','T','1.0.0',1,2);
            INSERT INTO message (id, session_id, time_created, time_updated, data) VALUES
              ('m','s',1,1,'{"parentID":"","role":"assistant","mode":"b","agent":"b","path":{"cwd":"/p","root":"/p"},"cost":0,"tokens":{"input":0,"output":0,"reasoning":0,"cache":{"read":0,"write":0}},"modelID":"m","providerID":"p","time":{"created":1}}');
            INSERT INTO part (id, message_id, session_id, time_created, time_updated, data) VALUES
              ('p1','m','s',1,1,'{"type":"step-finish","reason":"tool-calls","tokens":{"input":10,"output":20,"reasoning":5,"cache":{"read":0,"write":0}}}'),
              ('p2','m','s',2,2,'{"type":"step-finish","reason":"stop","tokens":{"input":3,"output":4,"reasoning":7,"cache":{"read":0,"write":0}}}');
        "#;
        let (_t, mgr) = setup(body);
        let view = to_view(&mgr.read_session("s").unwrap());
        let u = view.turns().next().unwrap().token_usage.as_ref().unwrap();
        // output total: (20+5) + (4+7) = 36; reasoning slice: 5+7 = 12.
        assert_eq!(u.output_tokens, Some(36));
        assert_eq!(
            u.breakdowns.get("output").and_then(|m| m.get("reasoning")),
            Some(&12u32)
        );
    }

    #[test]
    fn total_usage_sums_breakdowns_across_messages() {
        // Two assistant messages with reasoning 5 and 7: each turn keeps its
        // own output.reasoning, and the session total carries their sum,
        // like the counters.
        let body = r#"
            INSERT INTO project (id, worktree, time_created, time_updated, sandboxes)
              VALUES ('p','/p',1,2,'[]');
            INSERT INTO session (id, project_id, slug, directory, title, version, time_created, time_updated)
              VALUES ('s','p','slug','/p','T','1.0.0',1,2);
            INSERT INTO message (id, session_id, time_created, time_updated, data) VALUES
              ('m1','s',1,1,'{"parentID":"","role":"assistant","mode":"b","agent":"b","path":{"cwd":"/p","root":"/p"},"cost":0,"tokens":{"input":10,"output":20,"reasoning":5,"cache":{"read":0,"write":0}},"modelID":"m","providerID":"p","time":{"created":1}}'),
              ('m2','s',2,2,'{"parentID":"m1","role":"assistant","mode":"b","agent":"b","path":{"cwd":"/p","root":"/p"},"cost":0,"tokens":{"input":3,"output":4,"reasoning":7,"cache":{"read":0,"write":0}},"modelID":"m","providerID":"p","time":{"created":2}}');
        "#;
        let (_t, mgr) = setup(body);
        let view = to_view(&mgr.read_session("s").unwrap());
        let reasoning = |u: &TokenUsage| u.breakdowns.get("output")?.get("reasoning").copied();
        let per_turn: Vec<_> = view
            .turns()
            .filter_map(|t| t.token_usage.as_ref().and_then(reasoning))
            .collect();
        assert_eq!(per_turn, [5, 7]);
        let total = view.total_usage.as_ref().unwrap();
        assert_eq!(total.output_tokens, Some(36));
        assert_eq!(reasoning(total), Some(12));
    }

    #[test]
    fn all_zero_usage_yields_none_and_no_breakdowns() {
        let body = r#"
            INSERT INTO project (id, worktree, time_created, time_updated, sandboxes)
              VALUES ('p','/p',1,2,'[]');
            INSERT INTO session (id, project_id, slug, directory, title, version, time_created, time_updated)
              VALUES ('s','p','slug','/p','T','1.0.0',1,2);
            INSERT INTO message (id, session_id, time_created, time_updated, data) VALUES
              ('m','s',1,1,'{"parentID":"","role":"assistant","mode":"b","agent":"b","path":{"cwd":"/p","root":"/p"},"cost":0,"tokens":{"input":0,"output":0,"reasoning":0,"cache":{"read":0,"write":0}},"modelID":"m","providerID":"p","time":{"created":1}}');
            INSERT INTO part (id, message_id, session_id, time_created, time_updated, data) VALUES
              ('p1','m','s',1,1,'{"type":"step-finish","reason":"stop","tokens":{"input":0,"output":0,"reasoning":0,"cache":{"read":0,"write":0}}}');
        "#;
        let (_t, mgr) = setup(body);
        let view = to_view(&mgr.read_session("s").unwrap());
        assert!(view.turns().next().unwrap().token_usage.is_none());
    }

    #[test]
    fn tool_error_becomes_tool_result_error() {
        let body = r#"
            INSERT INTO project (id, worktree, time_created, time_updated, sandboxes)
              VALUES ('p', '/p', 1, 2, '[]');
            INSERT INTO session (id, project_id, slug, directory, title, version, time_created, time_updated)
              VALUES ('s','p','slug','/p','T','1.0.0',1,2);
            INSERT INTO message (id, session_id, time_created, time_updated, data) VALUES
              ('m','s',1,1,'{"parentID":"","role":"assistant","mode":"b","agent":"b","path":{"cwd":"/p","root":"/p"},"cost":0,"tokens":{"input":0,"output":0,"reasoning":0,"cache":{"read":0,"write":0}},"modelID":"m","providerID":"p","time":{"created":1}}');
            INSERT INTO part (id, message_id, session_id, time_created, time_updated, data) VALUES
              ('p1','m','s',1,1,'{"type":"tool","tool":"bash","callID":"c","state":{"status":"error","input":{"command":"false"},"error":"exit 1","time":{"start":1,"end":2}}}');
        "#;
        let (_t, mgr) = setup(body);
        let view = to_view(&mgr.read_session("s").unwrap());
        let tool = &view.turns().next().unwrap().tool_uses[0];
        let r = tool.result.as_ref().unwrap();
        assert!(r.is_error);
        assert_eq!(r.content, "exit 1");
    }

    #[test]
    fn compaction_becomes_event() {
        let body = r#"
            INSERT INTO project (id, worktree, time_created, time_updated, sandboxes)
              VALUES ('p','/p',1,2,'[]');
            INSERT INTO session (id, project_id, slug, directory, title, version, time_created, time_updated)
              VALUES ('s','p','slug','/p','T','1.0.0',1,2);
            INSERT INTO message (id, session_id, time_created, time_updated, data) VALUES
              ('m','s',1,1,'{"parentID":"","role":"assistant","mode":"b","agent":"b","path":{"cwd":"/p","root":"/p"},"cost":0,"tokens":{"input":0,"output":0,"reasoning":0,"cache":{"read":0,"write":0}},"modelID":"m","providerID":"p","time":{"created":1}}');
            INSERT INTO part (id, message_id, session_id, time_created, time_updated, data) VALUES
              ('p1','m','s',1,1,'{"type":"compaction","auto":true,"overflow":false}');
        "#;
        let (_t, mgr) = setup(body);
        let view = to_view(&mgr.read_session("s").unwrap());
        assert!(view.events().any(|e| e.event_type == "part.compaction"));
    }

    #[test]
    fn attachment_only_user_message_still_emits_turn() {
        let body = r#"
            INSERT INTO project (id, worktree, time_created, time_updated, sandboxes)
              VALUES ('p','/p',1,2,'[]');
            INSERT INTO session (id, project_id, slug, directory, title, version, time_created, time_updated)
              VALUES ('s','p','slug','/p','T','1.0.0',1,2);
            INSERT INTO message (id, session_id, time_created, time_updated, data) VALUES
              ('m1','s',1,1,'{"role":"user","time":{"created":1},"agent":"b","model":{"providerID":"o","modelID":"m"}}');
            INSERT INTO part (id, message_id, session_id, time_created, time_updated, data) VALUES
              ('p1','m1','s',1,1,'{"type":"file","mime":"image/png","url":"file:///tmp/shot.png"}');
        "#;
        let (_t, mgr) = setup(body);
        let view = to_view(&mgr.read_session("s").unwrap());
        let turns: Vec<_> = view.turns().collect();
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].role, Role::User);
        assert_eq!(turns[0].text, "");
    }

    #[test]
    fn unknown_part_type_becomes_event() {
        let body = r#"
            INSERT INTO project (id, worktree, time_created, time_updated, sandboxes) VALUES ('p','/p',1,2,'[]');
            INSERT INTO session (id, project_id, slug, directory, title, version, time_created, time_updated)
              VALUES ('s','p','slug','/p','T','1.0.0',1,2);
            INSERT INTO message (id, session_id, time_created, time_updated, data) VALUES
              ('m','s',1,1,'{"parentID":"","role":"assistant","mode":"b","agent":"b","path":{"cwd":"/p","root":"/p"},"cost":0,"tokens":{"input":0,"output":0,"reasoning":0,"cache":{"read":0,"write":0}},"modelID":"m","providerID":"p","time":{"created":1}}');
            INSERT INTO part (id, message_id, session_id, time_created, time_updated, data) VALUES
              ('p1','m','s',1,1,'{"type":"future-thing","foo":"bar"}');
        "#;
        let (_t, mgr) = setup(body);
        let view = to_view(&mgr.read_session("s").unwrap());
        assert!(view.events().any(|e| e.event_type == "part.unknown"));
    }

    #[test]
    fn tool_category_mapping() {
        assert_eq!(tool_category("bash"), Some(ToolCategory::Shell));
        assert_eq!(tool_category("edit"), Some(ToolCategory::FileWrite));
        assert_eq!(tool_category("write"), Some(ToolCategory::FileWrite));
        assert_eq!(tool_category("read"), Some(ToolCategory::FileRead));
        assert_eq!(tool_category("grep"), Some(ToolCategory::FileSearch));
        assert_eq!(tool_category("webfetch"), Some(ToolCategory::Network));
        assert_eq!(tool_category("task"), Some(ToolCategory::Delegation));
        assert_eq!(tool_category("mcp__x__y"), None);
    }

    #[test]
    fn provider_trait_list_and_load() {
        let (_t, mgr) = setup(BASIC_SQL);
        let ids = ConversationProvider::list_conversations(&mgr, "").unwrap();
        assert_eq!(ids, vec!["ses_x".to_string()]);
        let v = ConversationProvider::load_conversation(&mgr, "", "ses_x").unwrap();
        assert_eq!(v.turns().count(), 2);
    }

    fn tool_part(json: &str) -> crate::types::ToolPart {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn only_a_background_task_receipt_is_a_launch() {
        let receipt = tool_part(
            r#"{"tool":"task","callID":"c1","state":{"status":"completed","input":{"description":"scan"},
              "output":"<task id=\"ses_c\" state=\"running\">\n<summary>Background task started</summary>\n</task>",
              "title":"scan","metadata":{"background":true,"jobId":"ses_c","sessionId":"ses_c"},
              "time":{"start":1000,"end":1500}}}"#,
        );
        let work = background_launch(&receipt).expect("a launch");
        assert_eq!(work.id, "ses_c");
        assert_eq!(work.kind, BackgroundKind::Delegation);
        assert_eq!(work.label.as_deref(), Some("scan"));
        assert_eq!(work.started_at.map(|t| t.timestamp_millis()), Some(1500));
        assert!(work.finished.is_none());
        // A cancelled task's end is never written: no end is not "running".
        assert_eq!(work.end_recording, toolpath_convo::EndRecording::Unknown);
        assert_eq!(work.state(), toolpath_convo::BackgroundState::Unknown);

        // The id falls back to the receipt's own block.
        let bare = tool_part(
            r#"{"tool":"task","callID":"c1","state":{"status":"completed","input":{"description":"scan"},
              "output":"<task id=\"ses_d\" state=\"running\">\n</task>","title":"",
              "metadata":{"background":true},"time":{"start":1,"end":2}}}"#,
        );
        let work = background_launch(&bare).unwrap();
        assert_eq!(
            (work.id.as_str(), work.label.as_deref()),
            ("ses_d", Some("scan"))
        );

        // A foreground task has finished its work when it returns.
        let foreground = tool_part(
            r#"{"tool":"task","callID":"c2","state":{"status":"completed","input":{},
              "output":"<task id=\"ses_c\" state=\"completed\">\n<task_result>\nok\n</task_result>\n</task>",
              "title":"scan","metadata":{"sessionId":"ses_c"},"time":{"start":1,"end":2}}}"#,
        );
        assert!(background_launch(&foreground).is_none());
        let running = tool_part(
            r#"{"tool":"task","callID":"c3","state":{"status":"running","input":{},"time":{"start":1}}}"#,
        );
        assert!(background_launch(&running).is_none());
        let other = tool_part(
            r#"{"tool":"bash","callID":"c4","state":{"status":"completed","input":{},"output":"",
              "title":"","metadata":{"background":true},"time":{"start":1,"end":2}}}"#,
        );
        assert!(background_launch(&other).is_none());
    }

    fn user_with(parts: &[&str]) -> Message {
        Message {
            id: "m".into(),
            session_id: "s".into(),
            time_created: 3000,
            time_updated: 3000,
            data: serde_json::from_str(r#"{"role":"user","time":{"created":3000},"agent":"build","model":{"providerID":"p","modelID":"m"}}"#).unwrap(),
            parts: parts
                .iter()
                .map(|d| Part {
                    id: "p".into(),
                    message_id: "m".into(),
                    session_id: "s".into(),
                    time_created: 3000,
                    time_updated: 3000,
                    data: serde_json::from_str(d).unwrap(),
                })
                .collect(),
        }
    }

    #[test]
    fn only_a_synthetic_task_result_is_an_end() {
        let ends = background_ends(&user_with(&[
            r#"{"type":"text","synthetic":true,"text":"<task id=\"ses_c\" state=\"completed\">\n<summary>Background task completed: scan</summary>\n<task_result>\nok\n</task_result>\n</task>"}"#,
            r#"{"type":"text","synthetic":true,"text":"<task id=\"ses_e\" state=\"error\">\n<task_error>\nboom\n</task_error>\n</task>"}"#,
        ]));
        assert_eq!(ends.len(), 2);
        assert_eq!(ends[0].0, "ses_c");
        assert_eq!(ends[0].1.status, BackgroundStatus::Completed);
        assert_eq!(
            ends[0].1.summary.as_deref(),
            Some("Background task completed: scan")
        );
        assert_eq!(ends[0].1.at.map(|t| t.timestamp_millis()), Some(3000));
        assert_eq!(
            (ends[1].0.as_str(), &ends[1].1.status),
            ("ses_e", &BackgroundStatus::Failed)
        );
        assert!(ends[1].1.summary.is_none());

        // A person typing the same text, or a block that is still running,
        // ends nothing.
        assert!(
            background_ends(&user_with(&[
                r#"{"type":"text","text":"<task id=\"ses_c\" state=\"completed\"></task>"}"#,
                r#"{"type":"text","synthetic":true,"text":"<task id=\"ses_c\" state=\"running\"></task>"}"#,
                r#"{"type":"text","synthetic":true,"text":"see <task id=\"ses_c\" state=\"completed\">"}"#,
            ]))
            .is_empty()
        );
    }

    #[test]
    fn an_end_finishes_every_earlier_run_of_its_task_and_no_later_one() {
        let (_t, mgr) = setup(
            r#"
            INSERT INTO session (id, project_id, slug, directory, title, version, time_created, time_updated)
              VALUES ('s1','p','slug','/p','t','1.0.0',1,1);
            INSERT INTO message (id, session_id, time_created, time_updated, data) VALUES
              ('m1','s1',10,10,'{"role":"assistant","parentID":"","mode":"build","agent":"build","path":{"cwd":"/p","root":"/p"},"cost":0,"tokens":{"input":0,"output":0,"reasoning":0,"cache":{"read":0,"write":0}},"modelID":"m","providerID":"p","time":{"created":10}}'),
              ('m2','s1',20,20,'{"role":"user","time":{"created":20},"agent":"build","model":{"providerID":"p","modelID":"m"}}'),
              ('m3','s1',30,30,'{"role":"assistant","parentID":"m2","mode":"build","agent":"build","path":{"cwd":"/p","root":"/p"},"cost":0,"tokens":{"input":0,"output":0,"reasoning":0,"cache":{"read":0,"write":0}},"modelID":"m","providerID":"p","time":{"created":30}}');
            INSERT INTO part (id, message_id, session_id, time_created, time_updated, data) VALUES
              ('a','m1','s1',11,11,'{"type":"tool","tool":"task","callID":"c1","state":{"status":"completed","input":{},"output":"","title":"one","metadata":{"background":true,"jobId":"ses_c"},"time":{"start":11,"end":12}}}'),
              ('b','m1','s1',13,13,'{"type":"tool","tool":"task","callID":"c2","state":{"status":"completed","input":{},"output":"","title":"again","metadata":{"background":true,"jobId":"ses_c"},"time":{"start":13,"end":14}}}'),
              ('c','m2','s1',20,20,'{"type":"text","synthetic":true,"text":"<task id=\"ses_c\" state=\"completed\">\n</task>"}'),
              ('d','m3','s1',31,31,'{"type":"tool","tool":"task","callID":"c3","state":{"status":"completed","input":{},"output":"","title":"later","metadata":{"background":true,"jobId":"ses_c"},"time":{"start":31,"end":32}}}');
            "#,
        );
        assert!(mgr.reports_background_work());
        let view = ConversationProvider::load_conversation(&mgr, "", "s1").unwrap();
        let runs: Vec<(&str, bool)> = view
            .background_work()
            .map(|(c, w)| (c.id.as_str(), w.may_be_running()))
            .collect();
        assert_eq!(runs, [("c1", false), ("c2", false), ("c3", true)]);
    }
}
