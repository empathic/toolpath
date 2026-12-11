//! Implementation of `toolpath-convo` traits for Claude conversations.
//!
//! Handles cross-entry tool result assembly: Claude's JSONL format writes
//! tool invocations and their results as separate entries. This module
//! pairs them by `tool_use_id` so consumers get complete `Turn` values
//! with `ToolInvocation.result` populated.

use std::collections::HashMap;

use crate::ClaudeConvo;
use crate::background;
use crate::types::{Conversation, ConversationEntry, Line, Message, MessageContent, MessageRole};
#[cfg(any(feature = "watcher", test))]
use toolpath_convo::WatcherEvent;
use toolpath_convo::{
    ConversationMeta, ConversationProvider, ConversationView, ConvoError, DelegatedWork,
    EnvironmentSnapshot, Item, Role, TokenUsage, ToolCategory, ToolInvocation, ToolResult, Turn,
};

// ── Conversion helpers ───────────────────────────────────────────────

fn claude_role_to_role(role: &MessageRole) -> Role {
    match role {
        MessageRole::User => Role::User,
        MessageRole::Assistant => Role::Assistant,
        MessageRole::System => Role::System,
    }
}

/// Classify a Claude Code tool into toolpath's category ontology.
///
/// Returns `None` for unrecognized tools. When Claude Code adds or
/// renames tools, update this map.
pub fn tool_category(name: &str) -> Option<ToolCategory> {
    match name {
        "Read" => Some(ToolCategory::FileRead),
        "Glob" | "Grep" => Some(ToolCategory::FileSearch),
        "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => Some(ToolCategory::FileWrite),
        "Bash" => Some(ToolCategory::Shell),
        "WebFetch" | "WebSearch" => Some(ToolCategory::Network),
        "Task" | "Agent" => Some(ToolCategory::Delegation),
        _ => None,
    }
}

/// Reverse of [`tool_category`]: pick Claude's native tool name for a
/// given [`ToolCategory`], disambiguating by `args` shape where needed
/// (e.g. `Edit` vs `Write`, `Glob` vs `Grep`).
///
/// Returns `None` when no Claude-canonical equivalent exists. Mirrors
/// the `provider::native_name` helpers on opencode / codex / gemini /
/// pi — projectors call it to surface cross-harness tool calls under
/// the names Claude Code's UI knows how to render.
pub fn native_name(category: ToolCategory, args: &serde_json::Value) -> Option<&'static str> {
    let has = |k: &str| args.get(k).is_some();
    match category {
        ToolCategory::Shell => Some("Bash"),
        ToolCategory::FileRead => Some("Read"),
        ToolCategory::FileWrite => Some(if has("old_string") || has("oldString") {
            "Edit"
        } else {
            "Write"
        }),
        ToolCategory::FileSearch => Some(
            // Grep takes a regex `pattern` and often has output_mode/type
            // hints; Glob takes a glob pattern. When ambiguous, default to
            // Glob — its file-list rendering at least shows results.
            if has("output_mode") || has("path_pattern") || has("type") {
                "Grep"
            } else {
                "Glob"
            },
        ),
        ToolCategory::Network => Some(if has("url") { "WebFetch" } else { "WebSearch" }),
        ToolCategory::Delegation => Some("Task"),
    }
}

/// Convert a single entry to a Turn without cross-entry assembly.
/// Tool results within the same message are still matched.
fn message_to_turn(entry: &ConversationEntry, msg: &Message) -> Turn {
    let mut turn = bare_message_to_turn(entry, msg);
    fill_file_mutations(&mut turn, entry.cwd.as_deref());
    turn
}

/// The turn's file mutations, which [`bare_message_to_turn`] leaves out:
/// they can ask git for a file's prior contents, which a turn that may
/// never be shown should not cost.
fn fill_file_mutations(turn: &mut Turn, cwd: Option<&str>) {
    turn.file_mutations = compute_file_mutations(&turn.tool_uses, cwd);
}

/// [`message_to_turn`] without the file mutations.
fn bare_message_to_turn(entry: &ConversationEntry, msg: &Message) -> Turn {
    let text = msg.text();

    let thinking = msg.thinking().map(|parts| parts.join("\n"));

    let tool_uses: Vec<ToolInvocation> = msg
        .tool_uses()
        .into_iter()
        .map(|tu| {
            let result = find_tool_result_in_parts(msg, tu.id);
            let category = tool_category(tu.name);
            ToolInvocation {
                id: tu.id.to_string(),
                name: tu.name.to_string(),
                input: tu.input.clone(),
                result,
                category,
                background: None,
            }
        })
        .collect();

    let token_usage = msg.usage.as_ref().map(|u| TokenUsage {
        input_tokens: u.input_tokens,
        output_tokens: u.output_tokens,
        cache_read_tokens: u.cache_read_input_tokens,
        cache_write_tokens: u.cache_creation_input_tokens,
        ..Default::default()
    });

    let environment = if entry.cwd.is_some() || entry.git_branch.is_some() {
        Some(EnvironmentSnapshot {
            working_dir: entry.cwd.clone(),
            vcs_branch: entry.git_branch.clone(),
            vcs_revision: None,
        })
    } else {
        None
    };

    let delegations = extract_delegations(&tool_uses);

    Turn {
        provider: None,
        id: entry.uuid.clone(),
        parent_id: entry.parent_uuid.clone(),
        // The API message ID (`msg_…`). Claude Code writes one JSONL line
        // per content block, so several turns can share one group_id —
        // and each repeats the message-level `usage`. Downstream accounting
        // (sum_usage, derive_path) counts a message group once.
        group_id: msg.id.clone(),
        role: claude_role_to_role(&msg.role),
        timestamp: entry.timestamp.clone(),
        text,
        thinking_signature: thinking
            .as_deref()
            .zip(msg.thinking_signature())
            .map(|(text, sig)| {
                toolpath_convo::ThinkingSignature::new(
                    toolpath_convo::ThinkingSignature::ANTHROPIC,
                    sig,
                    text,
                )
            }),
        thinking,
        tool_uses,
        model: msg.model.clone(),
        stop_reason: msg.stop_reason.clone(),
        token_usage,
        attributed_token_usage: None,
        environment,
        delegations,
        file_mutations: Vec::new(),
    }
}

/// For each file-write tool invocation in the turn, synthesize a unified
/// diff via [`toolpath_convo::file_write_diff`] and pre-resolve the
/// before-state for `Write` via `git show HEAD:<path>` (best-effort).
/// Each mutation links back to its tool via `tool_id`.
fn compute_file_mutations(
    tool_uses: &[ToolInvocation],
    cwd: Option<&str>,
) -> Vec<toolpath_convo::FileMutation> {
    let mut out = Vec::new();
    for tu in tool_uses {
        if tu.category != Some(ToolCategory::FileWrite) {
            continue;
        }
        let Some(path) = extract_file_path_for_tool(&tu.input) else {
            continue;
        };
        // Only `Write` carries whole-file content; consult git HEAD for
        // its pre-image so the diff isn't addition-only. Other tools
        // (Edit / MultiEdit / NotebookEdit) carry old_string/new_string
        // pairs and don't need a before-state lookup.
        let before_state = if tu.name == "Write" {
            cwd.and_then(|c| git_head_content(c, &path))
        } else {
            None
        };
        let raw_diff =
            toolpath_convo::file_write_diff(&tu.name, &tu.input, &path, before_state.as_deref());
        let operation = match tu.name.as_str() {
            "Write" => Some("add".to_string()),
            "Edit" | "MultiEdit" | "NotebookEdit" => Some("update".to_string()),
            _ => None,
        };
        let after = match tu.name.as_str() {
            "Write" => tu
                .input
                .get("content")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            _ => None,
        };
        out.push(toolpath_convo::FileMutation {
            path,
            tool_id: Some(tu.id.clone()),
            operation,
            raw_diff,
            before: before_state,
            after,
            rename_to: None,
        });
    }
    out
}

/// Best-effort lookup of a file's contents at `HEAD` in the git repo
/// rooted at `repo_dir` (or one of its ancestors). Shells out to `git
/// show HEAD:<relative-path>`. Returns `None` when any of these hold:
/// `repo_dir` isn't inside a git repo, `path` isn't tracked at `HEAD`,
/// `git` isn't on `PATH`, or the command otherwise fails.
fn git_head_content(repo_dir: &str, path: &str) -> Option<String> {
    use std::path::Path as FsPath;
    use std::process::Command;
    let repo = FsPath::new(repo_dir);
    let file = FsPath::new(path);
    let rel = if file.is_absolute() {
        file.strip_prefix(repo).ok()?.to_path_buf()
    } else {
        file.to_path_buf()
    };
    let rel_str = rel.to_string_lossy().replace('\\', "/");
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .arg("show")
        .arg(format!("HEAD:{rel_str}"))
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

fn extract_file_path_for_tool(input: &serde_json::Value) -> Option<String> {
    for k in ["file_path", "path", "filename", "file"] {
        if let Some(s) = input.get(k).and_then(|v| v.as_str()) {
            return Some(s.to_string());
        }
    }
    None
}

/// Extract delegation info from Task tool invocations.
fn extract_delegations(tool_uses: &[ToolInvocation]) -> Vec<DelegatedWork> {
    tool_uses
        .iter()
        .filter_map(ToolInvocation::as_delegation)
        .collect()
}

fn find_tool_result_in_parts(msg: &Message, tool_use_id: &str) -> Option<ToolResult> {
    let parts = match &msg.content {
        Some(MessageContent::Parts(parts)) => parts,
        _ => return None,
    };
    parts.iter().find_map(|p| match p {
        crate::types::ContentPart::ToolResult {
            tool_use_id: id,
            content,
            is_error,
        } if id == tool_use_id => Some(ToolResult {
            content: content.text(),
            is_error: *is_error,
        }),
        _ => None,
    })
}

/// Returns true if this entry is a tool-result-only user message
/// (no human-authored text, only tool_result parts).
fn is_tool_result_only(entry: &ConversationEntry) -> bool {
    let Some(msg) = &entry.message else {
        return false;
    };
    msg.role == MessageRole::User && msg.text().is_empty() && !msg.tool_results().is_empty()
}

/// Mutable accessor for the turn inside an [`Item`], if it is one.
fn item_turn_mut(item: &mut Item) -> Option<&mut Turn> {
    match item {
        Item::Turn(t) => Some(t),
        _ => None,
    }
}

/// Merge a tool-result-only message into the turns already pushed onto
/// `items`, matching by `tool_use_id` — a single carrier may answer calls
/// from different assistant turns. Non-turn items (events, compaction) are
/// skipped. Each result walks the items backwards and stops at the first
/// turn with a matching open tool use, so a carrier normally touches one
/// or two turns. Returns true if any results were merged.
fn merge_tool_results_into_items(items: &mut [Item], msg: &Message) -> Vec<String> {
    let mut merged = Vec::new();
    for tr in msg.tool_results() {
        for turn in items.iter_mut().rev().filter_map(item_turn_mut) {
            if let Some(invocation) = turn
                .tool_uses
                .iter_mut()
                .find(|tu| tu.id == tr.tool_use_id && tu.result.is_none())
            {
                invocation.result = Some(ToolResult {
                    content: tr.content.text(),
                    is_error: tr.is_error,
                });
                merged.push(tr.tool_use_id.to_string());
                break;
            }
        }
    }
    merged
}

fn entry_to_turn(entry: &ConversationEntry) -> Option<Turn> {
    entry
        .message
        .as_ref()
        .map(|msg| message_to_turn(entry, msg))
}

/// Returns true if this entry is Claude's inline compaction boundary marker.
///
/// Claude writes the boundary either as a top-level `type: "compact_boundary"`
/// entry or as `type: "system"` with `subtype: "compact_boundary"`. The
/// `subtype` field isn't in [`ConversationEntry`]'s typed fields, so it lands
/// in `extra`.
pub(crate) fn is_compact_boundary(entry: &ConversationEntry) -> bool {
    entry.entry_type == "compact_boundary"
        || entry
            .extra
            .get("subtype")
            .and_then(|v| v.as_str())
            .map(|s| s == "compact_boundary")
            .unwrap_or(false)
}

/// Convert a full conversation to a view with cross-entry tool result assembly.
///
/// Tool-result-only user entries are absorbed into the preceding assistant
/// turn's `ToolInvocation.result` fields rather than emitted as separate turns.
///
fn conversation_to_view(convo: &Conversation) -> ConversationView {
    // Items are built in file order, so a compaction boundary or a
    // headerless line lands at its true position between the entries it
    // separates.
    let mut items: Vec<Item> = Vec::new();

    // Headerless lines (ai-title, last-prompt, queue-operation,
    // permission-mode, file-history-snapshot, etc.) become events so they
    // round-trip back to JSONL. They carry no uuid, so nothing on the wire
    // chains through them; here each one chains onto the item before it,
    // and the uuid-bearing entry that follows a run chains onto the run's
    // last event when its wire parent is the item the run hangs from (the
    // projector resolves that link back past the run). A run that a
    // rewind branches away from stays a dead end, like the entries it
    // followed. Nothing already emitted is ever re-parented: each item's
    // linkage is fixed when it is read, so a derived step list only grows
    // as the session file does.
    let mut headerless_idx = 0usize;
    let mut last_item_id: Option<String> = None;
    // `Some(anchor)` while a headerless run is open: the id of the item
    // before the run, `None` when the run opens the file.
    let mut run_anchor: Option<Option<String>> = None;

    // Map from "absorbed entry UUID" → "the previous turn's UUID". A
    // tool-result-only entry is folded into the assistant turn before it,
    // so any later entry whose wire parentUuid names the absorbed entry gets
    // a `parent_id` that still maps onto a real Item. Every other entry
    // becomes an item under its own uuid, so the wire chain through it
    // stands as recorded.
    let mut parent_rewrites: HashMap<String, String> = HashMap::new();
    // The UUID of the last turn emitted into `items`.
    let mut last_turn_uuid: Option<String> = None;
    // Background work, folded in file order, and where each call's turn
    // sits in `items` for the fold to reach it.
    let mut tracker = background::Tracker::default();
    let mut call_items: HashMap<String, usize> = HashMap::new();

    for line in convo.lines() {
        let entry = match line {
            Line::Headerless(raw) => {
                let mut event = headerless_to_event(headerless_idx, raw);
                headerless_idx += 1;
                if run_anchor.is_none() {
                    run_anchor = Some(last_item_id.clone());
                }
                event.parent_id = last_item_id.replace(event.id.clone());
                items.push(Item::Event(event));
                continue;
            }
            Line::Entry(entry) => entry,
        };
        tracker.entry(
            &mut ItemCalls {
                items: &mut items,
                index: &call_items,
            },
            entry,
        );

        let Some(msg) = &entry.message else {
            // Message-less entries (attachments, snapshots, compaction
            // boundaries) survive as events so the projector can re-emit
            // them. A compact_boundary writes `parentUuid: null` and names
            // the real prior entry in `logicalParentUuid`; the projector
            // restores the null on the way out.
            let mut event = entry_to_event(entry);
            if event.parent_id.is_none() && is_compact_boundary(entry) {
                event.parent_id = entry
                    .extra
                    .get("logicalParentUuid")
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
            }
            if let Some(pid) = event.parent_id.as_ref()
                && let Some(real) = parent_rewrites.get(pid)
            {
                event.parent_id = Some(real.clone());
            }
            chain_past_headerless(&mut event.parent_id, &mut run_anchor, &last_item_id);
            last_item_id = Some(event.id.clone());
            items.push(Item::Event(event));
            continue;
        };

        // Tool-result-only user entries get merged into the preceding
        // assistant's tool_uses[i].result and dropped from the turn
        // stream. The next entry's wire parentUuid points at this entry;
        // we record a rewrite so the IR's chain stays connected. (The
        // projector re-synthesizes the wire-level tool-result entries on
        // the way out from tool_uses[i].result — their original UUIDs
        // aren't preserved across the roundtrip, but the Claude UI walks
        // the chain by parentUuid, not by specific UUIDs, so that's fine.)
        if is_tool_result_only(entry) {
            let merged = merge_tool_results_into_items(&mut items, msg);
            let results = msg.tool_results();
            // Only a result that filled its call is read: a repeat of one
            // already merged (a stop written twice) is not read again.
            for tr in results
                .iter()
                .filter(|tr| merged.iter().any(|m| m == tr.tool_use_id))
            {
                tracker.result(
                    &mut ItemCalls {
                        items: &mut items,
                        index: &call_items,
                    },
                    tr.tool_use_id,
                    entry,
                    results.len() == 1,
                );
            }
            if let Some(prev) = &last_turn_uuid {
                parent_rewrites.insert(entry.uuid.clone(), prev.clone());
            }
            continue;
        }

        let mut turn = message_to_turn(entry, msg);
        if let Some(pid) = turn.parent_id.as_ref()
            && let Some(real) = parent_rewrites.get(pid)
        {
            turn.parent_id = Some(real.clone());
        }
        chain_past_headerless(&mut turn.parent_id, &mut run_anchor, &last_item_id);
        last_turn_uuid = Some(turn.id.clone());
        last_item_id = Some(turn.id.clone());
        for call in &turn.tool_uses {
            call_items.insert(call.id.clone(), items.len());
        }
        items.push(Item::Turn(turn));
    }

    let mut turn_refs: Vec<&mut Turn> = items.iter_mut().filter_map(item_turn_mut).collect();
    canonicalize_message_usage(&mut turn_refs);
    drop(turn_refs);

    // Re-derive delegation results now that tool results are merged
    for turn in items.iter_mut().filter_map(item_turn_mut) {
        for delegation in &mut turn.delegations {
            if delegation.result.is_none()
                && let Some(tu) = turn
                    .tool_uses
                    .iter()
                    .find(|tu| tu.id == delegation.agent_id)
            {
                delegation.result = tu.result.as_ref().map(|r| r.content.clone());
            }
        }
    }

    let total_usage = sum_usage(items.iter().filter_map(Item::as_turn));
    let files_changed = extract_files_changed(items.iter().filter_map(Item::as_turn));

    // Pull path-level base/producer from the first entry that carries the
    // metadata (Claude records cwd / git_branch / version on every
    // conversational entry; the first one is the canonical "this is where
    // we started").
    let mut base = toolpath_convo::SessionBase::default();
    let mut producer_version: Option<String> = None;
    for entry in &convo.entries {
        if base.working_dir.is_none()
            && let Some(cwd) = &entry.cwd
        {
            base.working_dir = Some(cwd.clone());
        }
        if base.vcs_branch.is_none()
            && let Some(b) = &entry.git_branch
        {
            base.vcs_branch = Some(b.clone());
        }
        if producer_version.is_none()
            && let Some(v) = &entry.version
        {
            producer_version = Some(v.clone());
        }
        if base.working_dir.is_some() && base.vcs_branch.is_some() && producer_version.is_some() {
            break;
        }
    }
    let view_base = if base.working_dir.is_some()
        || base.vcs_branch.is_some()
        || base.vcs_revision.is_some()
        || base.vcs_remote.is_some()
    {
        Some(base)
    } else {
        None
    };
    let producer = producer_version.map(|v| toolpath_convo::ProducerInfo {
        name: "claude-code".into(),
        version: Some(v),
    });

    ConversationView {
        id: convo.session_id.clone(),
        started_at: convo.started_at,
        last_activity: convo.last_activity,
        items,
        total_usage,
        provider_id: Some("claude-code".into()),
        files_changed,
        session_ids: vec![],
        base: view_base,
        producer,
    }
}

/// The calls of a view under construction, by the index of their turn's
/// item.
struct ItemCalls<'a> {
    items: &'a mut [Item],
    index: &'a HashMap<String, usize>,
}

impl background::Calls for ItemCalls<'_> {
    fn call_mut(
        &mut self,
        id: &str,
    ) -> Option<(&mut ToolInvocation, Option<chrono::DateTime<chrono::Utc>>)> {
        let turn = item_turn_mut(self.items.get_mut(*self.index.get(id)?)?)?;
        let at = background::time(&turn.timestamp);
        let call = turn.tool_uses.iter_mut().find(|c| c.id == id)?;
        Some((call, at))
    }

    fn seen(&self, id: &str) -> bool {
        self.index.contains_key(id)
    }

    fn touched(&mut self, _: &str) {}

    fn awaiting(&self) -> Vec<String> {
        self.index
            .iter()
            .filter(|(id, k)| {
                self.items
                    .get(**k)
                    .and_then(Item::as_turn)
                    .and_then(|t| t.tool_uses.iter().find(|c| c.id == **id))
                    .is_some_and(|c| c.result.is_none())
            })
            .map(|(id, _)| id.clone())
            .collect()
    }
}

/// Closes an open headerless run at a uuid-bearing item: when the item's
/// wire parent is the item the run hangs from, the item chains onto the
/// run's last event instead, so the run sits on the head's ancestry.
fn chain_past_headerless(
    parent_id: &mut Option<String>,
    run_anchor: &mut Option<Option<String>>,
    last_item_id: &Option<String>,
) {
    if let Some(anchor) = run_anchor.take()
        && *parent_id == anchor
    {
        *parent_id = last_item_id.clone();
    }
}

/// Build an event from a headerless JSON line (`ai-title`, `last-prompt`,
/// `queue-operation`, `permission-mode`, `file-history-snapshot`, or
/// anything else without a `uuid` in Claude's JSONL).
///
/// The whole line is preserved verbatim under `data["raw"]`; the projector
/// writes it back at the event's item position. We don't model the shape —
/// a headerless line is identified by the presence of `data["raw"]`, not by
/// an enumerated `type` list. `event_type` carries the line's `type`, purely
/// informational.
fn headerless_to_event(idx: usize, raw: &serde_json::Value) -> toolpath_convo::ConversationEvent {
    let event_type = raw
        .get("type")
        .and_then(|v| v.as_str())
        .unwrap_or("headerless")
        .to_string();
    let timestamp = raw
        .get("timestamp")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let mut data: HashMap<String, serde_json::Value> = HashMap::new();
    data.insert("raw".to_string(), raw.clone());
    toolpath_convo::ConversationEvent {
        id: format!("claude-headerless-{idx}"),
        timestamp,
        parent_id: None,
        event_type,
        data,
    }
}

/// Build an event from a message-less ConversationEntry (attachment, snapshot).
///
/// Captures the entry's typed fields in `event.data` so the projector can
/// reconstruct an equivalent entry. The flatten extras (e.g. an attachment's
/// `attachment` payload) come along for the ride under `entry_extra`.
fn entry_to_event(entry: &ConversationEntry) -> toolpath_convo::ConversationEvent {
    let mut data = HashMap::new();
    if let Some(v) = &entry.cwd {
        data.insert(
            crate::constants::CWD.into(),
            serde_json::Value::String(v.clone()),
        );
    }
    if let Some(v) = &entry.git_branch {
        data.insert("git_branch".into(), serde_json::Value::String(v.clone()));
    }
    if let Some(v) = &entry.version {
        data.insert("version".into(), serde_json::Value::String(v.clone()));
    }
    if let Some(v) = &entry.user_type {
        data.insert("user_type".into(), serde_json::Value::String(v.clone()));
    }
    if let Some(v) = &entry.message_id {
        data.insert("message_id".into(), serde_json::Value::String(v.clone()));
    }
    if let Some(v) = &entry.tool_use_result {
        data.insert("tool_use_result".into(), v.clone());
    }
    if let Some(v) = &entry.snapshot {
        data.insert("snapshot".into(), v.clone());
    }
    if !entry.extra.is_empty()
        && let Ok(value) = serde_json::to_value(&entry.extra)
    {
        data.insert("entry_extra".into(), value);
    }
    toolpath_convo::ConversationEvent {
        id: entry.uuid.clone(),
        timestamp: entry.timestamp.clone(),
        parent_id: entry.parent_uuid.clone(),
        event_type: entry.entry_type.clone(),
        data,
    }
}

/// Field-wise maximum of two usage tuples. `None` is "absent", not 0, so a
/// field present in only one operand survives.
pub(crate) fn max_usage(a: &TokenUsage, b: &TokenUsage) -> TokenUsage {
    fn m(x: Option<u32>, y: Option<u32>) -> Option<u32> {
        match (x, y) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(v), None) | (None, Some(v)) => Some(v),
            (None, None) => None,
        }
    }
    TokenUsage {
        input_tokens: m(a.input_tokens, b.input_tokens),
        output_tokens: m(a.output_tokens, b.output_tokens),
        cache_read_tokens: m(a.cache_read_tokens, b.cache_read_tokens),
        cache_write_tokens: m(a.cache_write_tokens, b.cache_write_tokens),
        ..Default::default()
    }
}

/// Canonicalize message-level accounting for split messages.
///
/// Claude Code writes one JSONL line per content block of an assistant API
/// message, each stamped with `message.usage`. That `usage` is a **streaming
/// snapshot**, not a per-line bill: per the Anthropic streaming API,
/// `message_start` seeds `output_tokens` near zero and each `message_delta`
/// reports the running **cumulative** total, with the final value being the
/// message total. So across a split message's lines, `input`/`cache` are
/// constant and `output_tokens` climbs to the total on the final line —
/// confirmed across every session sampled (~27% of multi-line messages vary;
/// the rest repeat one value stamped after generation). The intermediate
/// values are flush-time snapshots, **not** per-content-block costs (a real
/// prose block routinely shows `output_tokens: 1`), so we do not derive
/// per-step attribution from them, and — the format being undocumented — we
/// do not trust line order.
///
/// For each consecutive `group_id` run this sets `token_usage` on the run's
/// **final** turn to the field-wise **maximum** across the run (the message
/// total — never under-counts whatever the stream order) and clears it from
/// the others, so summing `token_usage` over turns yields session totals.
fn canonicalize_message_usage(turns: &mut [&mut Turn]) {
    let mut i = 0;
    while i < turns.len() {
        let Some(mid) = turns[i].group_id.clone() else {
            i += 1;
            continue;
        };
        let mut j = i;
        while j < turns.len() && turns[j].group_id.as_deref() == Some(mid.as_str()) {
            j += 1;
        }

        // Message total = field-wise max across the run (the final streaming
        // snapshot, found without trusting line order).
        let mut total: Option<TokenUsage> = None;
        for t in &turns[i..j] {
            if let Some(u) = &t.token_usage {
                total = Some(match total {
                    Some(acc) => max_usage(&acc, u),
                    None => u.clone(),
                });
            }
        }

        for t in &mut turns[i..j] {
            t.token_usage = None;
        }
        if let Some(total) = total {
            turns[j - 1].token_usage = Some(total);
        }
        i = j;
    }
}

/// Sum token usage across all turns.
fn sum_usage<'a>(turns: impl IntoIterator<Item = &'a Turn>) -> Option<TokenUsage> {
    let turns: Vec<&Turn> = turns.into_iter().collect();
    let mut total = TokenUsage::default();
    let mut any = false;
    for (idx, turn) in turns.iter().enumerate() {
        // Turns split from one provider message all repeat that message's
        // usage; count it once, on the run's last turn.
        if let Some(mid) = &turn.group_id
            && turns
                .get(idx + 1)
                .is_some_and(|next| next.group_id.as_ref() == Some(mid))
        {
            continue;
        }
        if let Some(u) = &turn.token_usage {
            any = true;
            total.input_tokens =
                Some(total.input_tokens.unwrap_or(0) + u.input_tokens.unwrap_or(0));
            total.output_tokens =
                Some(total.output_tokens.unwrap_or(0) + u.output_tokens.unwrap_or(0));
            total.cache_read_tokens = match (total.cache_read_tokens, u.cache_read_tokens) {
                (Some(a), Some(b)) => Some(a + b),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            };
            total.cache_write_tokens = match (total.cache_write_tokens, u.cache_write_tokens) {
                (Some(a), Some(b)) => Some(a + b),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            };
        }
    }
    if any { Some(total) } else { None }
}

/// Extract deduplicated file paths from file-write tool invocations.
fn extract_files_changed<'a>(turns: impl IntoIterator<Item = &'a Turn>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut files = Vec::new();
    for turn in turns {
        for tool_use in &turn.tool_uses {
            if tool_use.category == Some(ToolCategory::FileWrite)
                && let Some(path) = tool_use.input.get("file_path").and_then(|v| v.as_str())
                && seen.insert(path.to_string())
            {
                files.push(path.to_string());
            }
        }
    }
    files
}

#[cfg(any(feature = "watcher", test))]
fn entry_to_watcher_event(entry: &ConversationEntry) -> WatcherEvent {
    match entry_to_turn(entry) {
        Some(turn) => WatcherEvent::Turn(Box::new(turn)),
        None => {
            let mut data = serde_json::json!({
                "uuid": entry.uuid,
                "timestamp": entry.timestamp,
            });
            if !entry.extra.is_empty() {
                data["claude"] = serde_json::to_value(&entry.extra).unwrap_or_default();
            }
            WatcherEvent::Progress {
                kind: entry.entry_type.clone(),
                data,
            }
        }
    }
}

// ── ConversationProvider for ClaudeConvo ──────────────────────────────

impl ConversationProvider for ClaudeConvo {
    fn list_conversations(&self, project: &str) -> toolpath_convo::Result<Vec<String>> {
        crate::ClaudeConvo::list_conversations(self, project)
            .map_err(|e| ConvoError::Provider(e.to_string()))
    }

    fn load_conversation(
        &self,
        project: &str,
        conversation_id: &str,
    ) -> toolpath_convo::Result<ConversationView> {
        let convo = self
            .read_conversation(project, conversation_id)
            .map_err(|e| ConvoError::Provider(e.to_string()))?;
        let mut view = conversation_to_view(&convo);
        view.session_ids = convo.segment_ids.clone();
        Ok(view)
    }

    fn load_metadata(
        &self,
        project: &str,
        conversation_id: &str,
    ) -> toolpath_convo::Result<ConversationMeta> {
        let meta = self
            .read_conversation_metadata(project, conversation_id)
            .map_err(|e| ConvoError::Provider(e.to_string()))?;

        Ok(ConversationMeta {
            id: meta.session_id,
            started_at: meta.started_at,
            last_activity: meta.last_activity,
            message_count: meta.message_count,
            file_path: Some(meta.file_path),
            predecessor: None,
            successor: None,
        })
    }

    /// Claude Code launches subagents, background commands, monitors and
    /// slow MCP calls as background work, and records their ends; see
    /// [`ToolInvocation::background`].
    fn reports_background_work(&self) -> bool {
        true
    }

    fn list_metadata(&self, project: &str) -> toolpath_convo::Result<Vec<ConversationMeta>> {
        let metas = self
            .list_conversation_metadata(project)
            .map_err(|e| ConvoError::Provider(e.to_string()))?;

        Ok(metas
            .into_iter()
            .map(|m| ConversationMeta {
                id: m.session_id,
                started_at: m.started_at,
                last_activity: m.last_activity,
                message_count: m.message_count,
                file_path: Some(m.file_path),
                predecessor: None,
                successor: None,
            })
            .collect())
    }
}

// ── ConversationWatcher with eager emit + TurnUpdated ────────────────

#[cfg(feature = "watcher")]
impl toolpath_convo::ConversationWatcher for crate::watcher::ConversationWatcher {
    fn poll(&mut self) -> toolpath_convo::Result<Vec<WatcherEvent>> {
        let entries = crate::watcher::ConversationWatcher::poll(self)
            .map_err(|e| ConvoError::Provider(e.to_string()))?;

        let mut events: Vec<WatcherEvent> = Vec::new();

        // Check for session rotations and prepend Progress events
        for (from, to) in self.take_pending_rotations() {
            events.push(WatcherEvent::Progress {
                kind: "session_rotated".into(),
                data: serde_json::json!({
                    "from": from,
                    "to": to,
                }),
            });
        }

        self.live.read(&entries, Some(&mut events));
        if self.is_filtered() {
            // A filtered watcher is not shown the entries that would let
            // its held turns go (a role filter drops the other side's), so
            // it holds nothing from one poll to the next.
            self.live.clear();
        }

        Ok(events)
    }

    fn seen_count(&self) -> usize {
        crate::watcher::ConversationWatcher::seen_count(self)
    }

    /// See [`ConversationProvider::reports_background_work`] for
    /// [`ClaudeConvo`]. A watcher with a role filter still fills in
    /// `background` where a call and its result reach it in one poll.
    fn reports_background_work(&self) -> bool {
        true
    }
}

/// What a watcher holds between polls: the turns that can still change,
/// and the fold over the transcript's background work.
///
/// A turn is held while one of its calls has no result, or has background
/// work with no end recorded (or only that it ended, see [`settled`]). A
/// result or an end that arrives in a later poll updates the held turn,
/// which is emitted again as
/// [`WatcherEvent::TurnUpdated`], so a consumer that replaces its copy
/// ends up with the turn a whole read gives. A turn is let go of once
/// nothing on it can change; one whose call never gets a result (a
/// session that ended mid-call) is held for as long as the watcher lives.
#[cfg(feature = "watcher")]
#[derive(Debug, Default)]
pub(crate) struct LiveTurns {
    held: HashMap<String, Held>,
    /// The id of the held turn each of its calls is on.
    calls: HashMap<String, String>,
    /// Every call read, held or let go of: an end naming a call outside
    /// this set names one the transcript never showed.
    seen: std::collections::HashSet<String>,
    tracker: background::Tracker,
}

#[cfg(feature = "watcher")]
#[derive(Debug)]
struct Held {
    turn: Turn,
    /// The entry's working directory, and whether the turn's file
    /// mutations are still to be computed: a turn read only to be held
    /// leaves them until it is first emitted.
    cwd: Option<String>,
    mutations_pending: bool,
}

#[cfg(feature = "watcher")]
impl LiveTurns {
    /// Read `entries`, new since the last read, in file order. With
    /// `events`, push what they say onto it; without, only take in what
    /// later entries may change (a watcher skipping what is already
    /// written).
    pub(crate) fn read<'e>(
        &mut self,
        entries: impl IntoIterator<Item = &'e ConversationEntry>,
        mut events: Option<&mut Vec<WatcherEvent>>,
    ) {
        // Where this read's own `Turn` events are, to bring them up to date.
        let mut emitted: HashMap<String, usize> = HashMap::new();
        for entry in entries {
            let mut touched: Vec<String> = Vec::new();
            let mut made_final = self.tracker.entry(
                &mut LiveCalls {
                    held: &mut self.held,
                    calls: &self.calls,
                    seen: &self.seen,
                    touched: &mut touched,
                },
                entry,
            );
            match &entry.message {
                None => {
                    if let Some(events) = events.as_deref_mut() {
                        events.push(entry_to_watcher_event(entry));
                    }
                }
                Some(msg) if is_tool_result_only(entry) => {
                    let results = msg.tool_results();
                    for tr in &results {
                        let Some(held) = self
                            .calls
                            .get(tr.tool_use_id)
                            .and_then(|turn| self.held.get_mut(turn))
                        else {
                            continue;
                        };
                        if !merge_result(&mut held.turn, tr.tool_use_id, tr) {
                            continue;
                        }
                        touched.push(held.turn.id.clone());
                        made_final.extend(self.tracker.result(
                            &mut LiveCalls {
                                held: &mut self.held,
                                calls: &self.calls,
                                seen: &self.seen,
                                touched: &mut touched,
                            },
                            tr.tool_use_id,
                            entry,
                            results.len() == 1,
                        ));
                    }
                }
                Some(msg) => {
                    let turn = match events.as_deref_mut() {
                        Some(events) => {
                            let turn = message_to_turn(entry, msg);
                            emitted.insert(turn.id.clone(), events.len());
                            events.push(WatcherEvent::Turn(Box::new(turn.clone())));
                            Held {
                                turn,
                                cwd: None,
                                mutations_pending: false,
                            }
                        }
                        None => Held {
                            turn: bare_message_to_turn(entry, msg),
                            cwd: entry.cwd.clone(),
                            mutations_pending: true,
                        },
                    };
                    self.seen
                        .extend(turn.turn.tool_uses.iter().map(|c| c.id.clone()));
                    if !settled(&turn.turn, &self.tracker) {
                        for call in &turn.turn.tool_uses {
                            self.calls.insert(call.id.clone(), turn.turn.id.clone());
                        }
                        self.held.insert(turn.turn.id.clone(), turn);
                    }
                }
            }
            let mut seen = std::collections::HashSet::new();
            touched.retain(|id| seen.insert(id.clone()));
            for id in touched {
                if let Some(events) = events.as_deref_mut() {
                    self.emit_update(&id, events, &emitted);
                }
                self.release_if_settled(&id);
            }
            // Runs that can no longer change though nothing on their turn
            // did: let go of their turns, with no update to send.
            for call in made_final {
                if let Some(turn) = self.calls.get(&call).cloned() {
                    self.release_if_settled(&turn);
                }
            }
        }
    }

    /// How many turns are held.
    #[cfg(test)]
    pub(crate) fn held_count(&self) -> usize {
        self.held.len()
    }

    /// Forget everything held: the watcher will read the file again from
    /// its start.
    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }

    /// Push the held turn `id` as updated, and bring this read's own
    /// [`WatcherEvent::Turn`] for it (at `emitted[id]`) up to date too.
    fn emit_update(
        &mut self,
        id: &str,
        events: &mut Vec<WatcherEvent>,
        emitted: &HashMap<String, usize>,
    ) {
        let Some(held) = self.held.get_mut(id) else {
            return;
        };
        if held.mutations_pending {
            fill_file_mutations(&mut held.turn, held.cwd.as_deref());
            held.mutations_pending = false;
            held.cwd = None;
        }
        if let Some(WatcherEvent::Turn(turn)) = emitted.get(id).and_then(|&k| events.get_mut(k)) {
            **turn = held.turn.clone();
        }
        events.push(WatcherEvent::TurnUpdated(Box::new(held.turn.clone())));
    }

    fn release_if_settled(&mut self, id: &str) {
        if self
            .held
            .get(id)
            .is_some_and(|h| settled(&h.turn, &self.tracker))
            && let Some(held) = self.held.remove(id)
        {
            for call in &held.turn.tool_uses {
                if self.calls.get(&call.id).map(String::as_str) == Some(id) {
                    self.calls.remove(&call.id);
                }
            }
        }
    }
}

/// Whether nothing on `turn` can change: every call has its result, and
/// none has background work still running, or ended in a way a later
/// record can still say ([`toolpath_convo::BackgroundStatus::Ended`], a
/// run a resume ended; such a turn is held until that record comes, or
/// until a later run of the same work finishes, by when it would have).
#[cfg(feature = "watcher")]
fn settled(turn: &Turn, tracker: &background::Tracker) -> bool {
    turn.tool_uses.iter().all(|c| {
        c.result.is_some()
            && c.background.as_ref().is_none_or(|w| {
                w.finished.as_ref().is_some_and(|f| {
                    f.status != toolpath_convo::BackgroundStatus::Ended
                        || !tracker.is_refinable(&c.id)
                })
            })
    })
}

/// Merge the result `tr` into the call `call_id` of `turn`, and into the
/// delegation that call stands for, as a whole read does. Whether the
/// call was waiting for it.
#[cfg(feature = "watcher")]
fn merge_result(turn: &mut Turn, call_id: &str, tr: &crate::types::ToolResultRef<'_>) -> bool {
    let Some(call) = turn
        .tool_uses
        .iter_mut()
        .find(|c| c.id == call_id && c.result.is_none())
    else {
        return false;
    };
    let result = ToolResult {
        content: tr.content.text(),
        is_error: tr.is_error,
    };
    if let Some(delegation) = turn
        .delegations
        .iter_mut()
        .find(|d| d.agent_id == call_id && d.result.is_none())
    {
        delegation.result = Some(result.content.clone());
    }
    call.result = Some(result);
    true
}

/// The calls on a watcher's held turns, noting which turns change.
#[cfg(feature = "watcher")]
struct LiveCalls<'a> {
    held: &'a mut HashMap<String, Held>,
    calls: &'a HashMap<String, String>,
    seen: &'a std::collections::HashSet<String>,
    touched: &'a mut Vec<String>,
}

#[cfg(feature = "watcher")]
impl background::Calls for LiveCalls<'_> {
    fn call_mut(
        &mut self,
        id: &str,
    ) -> Option<(&mut ToolInvocation, Option<chrono::DateTime<chrono::Utc>>)> {
        let turn = &mut self.held.get_mut(self.calls.get(id)?)?.turn;
        let at = background::time(&turn.timestamp);
        let call = turn.tool_uses.iter_mut().find(|c| c.id == id)?;
        Some((call, at))
    }

    fn seen(&self, id: &str) -> bool {
        self.seen.contains(id)
    }

    fn touched(&mut self, id: &str) {
        if let Some(turn) = self.calls.get(id) {
            self.touched.push(turn.clone());
        }
    }

    /// A call awaiting its result is on a held turn: a turn is let go of
    /// only once every call on it has one.
    fn awaiting(&self) -> Vec<String> {
        self.held
            .values()
            .flat_map(|h| &h.turn.tool_uses)
            .filter(|c| c.result.is_none())
            .map(|c| c.id.clone())
            .collect()
    }
}

// ── Public re-exports for convenience ────────────────────────────────

/// Convert a Claude [`Conversation`] directly into a [`ConversationView`].
///
/// This performs cross-entry tool result assembly: tool-result-only user
/// entries are merged into the preceding assistant turn rather than emitted
/// as separate turns.
pub fn to_view(convo: &Conversation) -> ConversationView {
    conversation_to_view(convo)
}

/// Convert a single Claude [`ConversationEntry`] into a [`Turn`], if it
/// contains a message.
///
/// Note: this does *not* perform cross-entry assembly. For assembled
/// results, use [`to_view`] instead.
pub fn to_turn(entry: &ConversationEntry) -> Option<Turn> {
    entry_to_turn(entry)
}

// ── Tests ────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PathResolver;
    use std::fs;
    use tempfile::TempDir;

    /// One assistant turn carrying a cumulative usage snapshot (only
    /// output varies across a split, so input/cache are fixed here).
    fn grp_turn(id: &str, mid: &str, output: u32) -> Turn {
        let mut t = message_turn_stub(id);
        t.group_id = Some(mid.into());
        t.token_usage = Some(TokenUsage {
            input_tokens: Some(6),
            output_tokens: Some(output),
            cache_read_tokens: Some(14_842),
            cache_write_tokens: Some(429_831),
            ..Default::default()
        });
        t
    }

    fn message_turn_stub(id: &str) -> Turn {
        Turn {
            provider: None,
            id: id.into(),
            parent_id: None,
            group_id: None,
            role: Role::Assistant,
            timestamp: "2024-01-01T00:00:00Z".into(),
            text: String::new(),
            thinking: None,
            thinking_signature: None,
            tool_uses: vec![],
            model: None,
            stop_reason: None,
            token_usage: None,
            attributed_token_usage: None,
            environment: None,
            delegations: vec![],
            file_mutations: vec![],
        }
    }

    #[test]
    fn canonicalize_streamed_group_keeps_total_only_on_final_turn() {
        // Streaming snapshots climb 55 -> 164 across two lines of one
        // message. The final turn carries the message total (the final
        // snapshot); earlier turns carry nothing. The intermediate snapshot
        // (55) is NOT per-block attribution — it's where generation happened
        // to be when the line was flushed — so we never record it.
        let mut turns = vec![grp_turn("t1", "msg_A", 55), grp_turn("t2", "msg_A", 164)];
        let mut refs: Vec<&mut Turn> = turns.iter_mut().collect();
        canonicalize_message_usage(&mut refs);

        assert!(turns[0].token_usage.is_none(), "total only on final turn");
        assert_eq!(
            turns[1].token_usage.as_ref().unwrap().output_tokens,
            Some(164)
        );
        assert_eq!(turns[1].token_usage.as_ref().unwrap().input_tokens, Some(6));
        for t in &turns {
            assert!(
                t.attributed_token_usage.is_none(),
                "Claude per-line snapshots are not per-step attribution"
            );
        }
    }

    #[test]
    fn canonicalize_does_not_trust_line_order() {
        // Defensive: the complete total arrives FIRST (out of order). We
        // must still report 164 as the message total — the field-wise max,
        // not the last line's snapshot.
        let mut turns = [grp_turn("t1", "msg_A", 164), grp_turn("t2", "msg_A", 55)];
        let mut refs: Vec<&mut Turn> = turns.iter_mut().collect();
        canonicalize_message_usage(&mut refs);

        assert_eq!(
            turns[1].token_usage.as_ref().unwrap().output_tokens,
            Some(164),
            "field-wise max, not the last line"
        );
    }

    #[test]
    fn canonicalize_collapses_repeated_total_to_one_turn() {
        // Byte-identical lines (the ~73% case): the total lands once, on the
        // final turn; no attribution either way.
        let mut turns = vec![
            grp_turn("t1", "msg_A", 997),
            grp_turn("t2", "msg_A", 997),
            grp_turn("t3", "msg_A", 997),
        ];
        let mut refs: Vec<&mut Turn> = turns.iter_mut().collect();
        canonicalize_message_usage(&mut refs);

        assert!(turns[0].token_usage.is_none());
        assert!(turns[1].token_usage.is_none());
        assert_eq!(
            turns[2].token_usage.as_ref().unwrap().output_tokens,
            Some(997)
        );
        for t in &turns {
            assert!(t.attributed_token_usage.is_none());
        }
    }

    fn setup_provider() -> (TempDir, ClaudeConvo) {
        let temp = TempDir::new().unwrap();
        let claude_dir = temp.path().join(".claude");
        let project_dir = claude_dir.join("projects/-test-project");
        fs::create_dir_all(&project_dir).unwrap();

        let entries = [
            r#"{"uuid":"uuid-1","type":"user","timestamp":"2024-01-01T00:00:00Z","message":{"role":"user","content":"Fix the bug"}}"#,
            r#"{"uuid":"uuid-2","type":"assistant","parentUuid":"uuid-1","timestamp":"2024-01-01T00:00:01Z","message":{"role":"assistant","content":[{"type":"text","text":"I'll fix that."},{"type":"thinking","thinking":"The bug is in auth"},{"type":"tool_use","id":"t1","name":"Read","input":{"file_path":"src/main.rs"}}],"model":"claude-opus-4-6","stop_reason":"tool_use","usage":{"input_tokens":100,"output_tokens":50}}}"#,
            r#"{"uuid":"uuid-3","type":"user","parentUuid":"uuid-2","timestamp":"2024-01-01T00:00:02Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"fn main() { println!(\"hello\"); }","is_error":false}]}}"#,
            r#"{"uuid":"uuid-4","type":"assistant","parentUuid":"uuid-3","timestamp":"2024-01-01T00:00:03Z","message":{"role":"assistant","content":[{"type":"text","text":"I see the issue. Let me fix it."},{"type":"tool_use","id":"t2","name":"Edit","input":{"file_path":"src/main.rs","old_string":"hello","new_string":"fixed"}}],"model":"claude-opus-4-6","stop_reason":"tool_use","usage":{"input_tokens":200,"output_tokens":100}}}"#,
            r#"{"uuid":"uuid-5","type":"user","parentUuid":"uuid-4","timestamp":"2024-01-01T00:00:04Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t2","content":"File written successfully","is_error":false}]}}"#,
            r#"{"uuid":"uuid-6","type":"assistant","parentUuid":"uuid-5","timestamp":"2024-01-01T00:00:05Z","message":{"role":"assistant","content":"Done! The bug is fixed.","model":"claude-opus-4-6","stop_reason":"end_turn"}}"#,
            r#"{"uuid":"uuid-7","type":"user","parentUuid":"uuid-6","timestamp":"2024-01-01T00:00:06Z","message":{"role":"user","content":"Thanks!"}}"#,
        ];
        fs::write(project_dir.join("session-1.jsonl"), entries.join("\n")).unwrap();

        let resolver = PathResolver::new().with_claude_dir(&claude_dir);
        (temp, ClaudeConvo::with_resolver(resolver))
    }

    /// A session whose first assistant API message is split across three
    /// JSONL lines (text, then one per tool_use) — the on-disk shape Claude
    /// Code writes. Each line repeats the same `message.id` and the full
    /// message-level `usage`, followed by a singleton assistant message.
    fn setup_split_message_provider() -> (TempDir, ClaudeConvo) {
        let temp = TempDir::new().unwrap();
        let claude_dir = temp.path().join(".claude");
        let project_dir = claude_dir.join("projects/-test-project");
        fs::create_dir_all(&project_dir).unwrap();

        let usage_a = r#"{"input_tokens":6,"output_tokens":997,"cache_read_input_tokens":14842,"cache_creation_input_tokens":429831}"#;
        let entries = [
            r#"{"uuid":"uuid-1","type":"user","timestamp":"2024-01-01T00:00:00Z","message":{"role":"user","content":"Fix the bug"}}"#.to_string(),
            format!(
                r#"{{"uuid":"uuid-2","type":"assistant","parentUuid":"uuid-1","timestamp":"2024-01-01T00:00:01Z","message":{{"id":"msg_A","role":"assistant","content":[{{"type":"text","text":"Working on it."}}],"model":"claude-opus-4-7","stop_reason":null,"usage":{usage_a}}}}}"#
            ),
            format!(
                r#"{{"uuid":"uuid-3","type":"assistant","parentUuid":"uuid-2","timestamp":"2024-01-01T00:00:02Z","message":{{"id":"msg_A","role":"assistant","content":[{{"type":"tool_use","id":"t1","name":"Read","input":{{"file_path":"a.rs"}}}}],"model":"claude-opus-4-7","stop_reason":null,"usage":{usage_a}}}}}"#
            ),
            format!(
                r#"{{"uuid":"uuid-4","type":"assistant","parentUuid":"uuid-3","timestamp":"2024-01-01T00:00:03Z","message":{{"id":"msg_A","role":"assistant","content":[{{"type":"tool_use","id":"t2","name":"Read","input":{{"file_path":"b.rs"}}}}],"model":"claude-opus-4-7","stop_reason":"tool_use","usage":{usage_a}}}}}"#
            ),
            r#"{"uuid":"uuid-5","type":"assistant","parentUuid":"uuid-4","timestamp":"2024-01-01T00:00:04Z","message":{"id":"msg_B","role":"assistant","content":[{"type":"text","text":"Done."}],"model":"claude-opus-4-7","stop_reason":"end_turn","usage":{"input_tokens":5,"output_tokens":11}}}"#.to_string(),
        ];
        fs::write(project_dir.join("session-2.jsonl"), entries.join("\n")).unwrap();

        let resolver = PathResolver::new().with_claude_dir(&claude_dir);
        (temp, ClaudeConvo::with_resolver(resolver))
    }

    #[test]
    fn test_split_message_turns_share_group_id() {
        let (_temp, provider) = setup_split_message_provider();
        let view = ConversationProvider::load_conversation(&provider, "/test/project", "session-2")
            .unwrap();

        let turns: Vec<&Turn> = view.turns().collect();
        assert_eq!(turns.len(), 5);
        assert!(turns[0].group_id.is_none(), "user lines carry no ID");
        for turn in &turns[1..=3] {
            assert_eq!(turn.group_id.as_deref(), Some("msg_A"));
        }
        assert_eq!(turns[4].group_id.as_deref(), Some("msg_B"));
    }

    #[test]
    fn test_view_usage_is_canonical_total_on_group_final_turn() {
        // IR contract: `Turn.token_usage` always means "the message's
        // total" and appears only on the message's final turn. The wire
        // repeats the total on every line of a split; the view must not.
        let (_temp, provider) = setup_split_message_provider();
        let view = ConversationProvider::load_conversation(&provider, "/test/project", "session-2")
            .unwrap();

        let turns: Vec<&Turn> = view.turns().collect();
        assert!(turns[1].token_usage.is_none());
        assert!(turns[2].token_usage.is_none());
        assert_eq!(
            turns[3].token_usage.as_ref().unwrap().output_tokens,
            Some(997)
        );
        assert_eq!(
            turns[4].token_usage.as_ref().unwrap().output_tokens,
            Some(11)
        );
    }

    #[test]
    fn test_total_usage_counts_each_message_once() {
        let (_temp, provider) = setup_split_message_provider();
        let view = ConversationProvider::load_conversation(&provider, "/test/project", "session-2")
            .unwrap();

        // msg_A's usage appears on three lines but is one API message;
        // totals must be msg_A + msg_B, not 3×msg_A + msg_B.
        let total = view.total_usage.as_ref().unwrap();
        assert_eq!(total.output_tokens, Some(997 + 11));
        assert_eq!(total.input_tokens, Some(6 + 5));
        assert_eq!(total.cache_read_tokens, Some(14_842));
        assert_eq!(total.cache_write_tokens, Some(429_831));
    }

    #[test]
    fn test_load_conversation_assembles_tool_results() {
        let (_temp, provider) = setup_provider();
        let view = ConversationProvider::load_conversation(&provider, "/test/project", "session-1")
            .unwrap();

        assert_eq!(view.id, "session-1");
        let turns: Vec<&Turn> = view.turns().collect();
        // 7 entries collapse to 5 turns (2 tool-result-only entries absorbed)
        assert_eq!(turns.len(), 5);

        // Turn 0: user "Fix the bug"
        assert_eq!(turns[0].role, Role::User);
        assert_eq!(turns[0].text, "Fix the bug");
        assert!(turns[0].parent_id.is_none());

        // Turn 1: assistant with tool use + assembled result
        assert_eq!(turns[1].role, Role::Assistant);
        assert_eq!(turns[1].text, "I'll fix that.");
        assert_eq!(turns[1].thinking.as_deref(), Some("The bug is in auth"));
        assert_eq!(turns[1].tool_uses.len(), 1);
        assert_eq!(turns[1].tool_uses[0].name, "Read");
        assert_eq!(turns[1].tool_uses[0].id, "t1");
        // Key assertion: result is populated from the next entry
        let result = turns[1].tool_uses[0].result.as_ref().unwrap();
        assert!(!result.is_error);
        assert!(result.content.contains("fn main()"));
        assert_eq!(turns[1].model.as_deref(), Some("claude-opus-4-6"));
        assert_eq!(turns[1].stop_reason.as_deref(), Some("tool_use"));
        assert_eq!(turns[1].parent_id.as_deref(), Some("uuid-1"));

        // Token usage
        let usage = turns[1].token_usage.as_ref().unwrap();
        assert_eq!(usage.input_tokens, Some(100));
        assert_eq!(usage.output_tokens, Some(50));

        // Turn 2: second assistant with tool use + assembled result
        assert_eq!(turns[2].role, Role::Assistant);
        assert_eq!(turns[2].text, "I see the issue. Let me fix it.");
        assert_eq!(turns[2].tool_uses[0].name, "Edit");
        let result2 = turns[2].tool_uses[0].result.as_ref().unwrap();
        assert_eq!(result2.content, "File written successfully");

        // Turn 3: final assistant (no tools)
        assert_eq!(turns[3].role, Role::Assistant);
        assert_eq!(turns[3].text, "Done! The bug is fixed.");
        assert!(turns[3].tool_uses.is_empty());

        // Turn 4: user "Thanks!"
        assert_eq!(turns[4].role, Role::User);
        assert_eq!(turns[4].text, "Thanks!");
    }

    #[test]
    fn test_no_phantom_empty_turns() {
        let (_temp, provider) = setup_provider();
        let view = ConversationProvider::load_conversation(&provider, "/test/project", "session-1")
            .unwrap();

        // No turns should have empty text with User role (phantom turns)
        for turn in view.turns() {
            if turn.role == Role::User {
                assert!(
                    !turn.text.is_empty(),
                    "Found phantom empty user turn: {:?}",
                    turn.id
                );
            }
        }
    }

    #[test]
    fn test_tool_result_error_flag() {
        let temp = TempDir::new().unwrap();
        let claude_dir = temp.path().join(".claude");
        let project_dir = claude_dir.join("projects/-test-project");
        fs::create_dir_all(&project_dir).unwrap();

        let entries = [
            r#"{"uuid":"u1","type":"user","timestamp":"2024-01-01T00:00:00Z","message":{"role":"user","content":"Read a file"}}"#,
            r#"{"uuid":"u2","type":"assistant","timestamp":"2024-01-01T00:00:01Z","message":{"role":"assistant","content":[{"type":"text","text":"Reading..."},{"type":"tool_use","id":"t1","name":"Read","input":{"path":"/nonexistent"}}],"stop_reason":"tool_use"}}"#,
            r#"{"uuid":"u3","type":"user","timestamp":"2024-01-01T00:00:02Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"File not found","is_error":true}]}}"#,
        ];
        fs::write(project_dir.join("s1.jsonl"), entries.join("\n")).unwrap();

        let resolver = PathResolver::new().with_claude_dir(&claude_dir);
        let provider = ClaudeConvo::with_resolver(resolver);
        let view =
            ConversationProvider::load_conversation(&provider, "/test/project", "s1").unwrap();

        let turns: Vec<&Turn> = view.turns().collect();
        assert_eq!(turns.len(), 2); // user + assistant (tool-result absorbed)
        let result = turns[1].tool_uses[0].result.as_ref().unwrap();
        assert!(result.is_error);
        assert_eq!(result.content, "File not found");
    }

    #[test]
    fn test_multiple_tool_uses_single_result_entry() {
        let temp = TempDir::new().unwrap();
        let claude_dir = temp.path().join(".claude");
        let project_dir = claude_dir.join("projects/-test-project");
        fs::create_dir_all(&project_dir).unwrap();

        let entries = [
            r#"{"uuid":"u1","type":"user","timestamp":"2024-01-01T00:00:00Z","message":{"role":"user","content":"Check two files"}}"#,
            r#"{"uuid":"u2","type":"assistant","timestamp":"2024-01-01T00:00:01Z","message":{"role":"assistant","content":[{"type":"text","text":"Reading both..."},{"type":"tool_use","id":"t1","name":"Read","input":{"path":"a.rs"}},{"type":"tool_use","id":"t2","name":"Read","input":{"path":"b.rs"}}]}}"#,
            r#"{"uuid":"u3","type":"user","timestamp":"2024-01-01T00:00:02Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"file a contents","is_error":false},{"type":"tool_result","tool_use_id":"t2","content":"file b contents","is_error":false}]}}"#,
        ];
        fs::write(project_dir.join("s1.jsonl"), entries.join("\n")).unwrap();

        let resolver = PathResolver::new().with_claude_dir(&claude_dir);
        let provider = ClaudeConvo::with_resolver(resolver);
        let view =
            ConversationProvider::load_conversation(&provider, "/test/project", "s1").unwrap();

        let turns: Vec<&Turn> = view.turns().collect();
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[1].tool_uses.len(), 2);

        let r1 = turns[1].tool_uses[0].result.as_ref().unwrap();
        assert_eq!(r1.content, "file a contents");

        let r2 = turns[1].tool_uses[1].result.as_ref().unwrap();
        assert_eq!(r2.content, "file b contents");
    }

    #[test]
    fn test_conversation_without_tool_use_unchanged() {
        let temp = TempDir::new().unwrap();
        let claude_dir = temp.path().join(".claude");
        let project_dir = claude_dir.join("projects/-test-project");
        fs::create_dir_all(&project_dir).unwrap();

        let entries = [
            r#"{"uuid":"u1","type":"user","timestamp":"2024-01-01T00:00:00Z","message":{"role":"user","content":"Hello"}}"#,
            r#"{"uuid":"u2","type":"assistant","timestamp":"2024-01-01T00:00:01Z","message":{"role":"assistant","content":"Hi there!"}}"#,
        ];
        fs::write(project_dir.join("s1.jsonl"), entries.join("\n")).unwrap();

        let resolver = PathResolver::new().with_claude_dir(&claude_dir);
        let provider = ClaudeConvo::with_resolver(resolver);
        let view =
            ConversationProvider::load_conversation(&provider, "/test/project", "s1").unwrap();

        let turns: Vec<&Turn> = view.turns().collect();
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].text, "Hello");
        assert_eq!(turns[1].text, "Hi there!");
    }

    #[test]
    fn test_assistant_turn_without_result_has_none() {
        // Tool use at end of conversation with no result entry
        let temp = TempDir::new().unwrap();
        let claude_dir = temp.path().join(".claude");
        let project_dir = claude_dir.join("projects/-test-project");
        fs::create_dir_all(&project_dir).unwrap();

        let entries = [
            r#"{"uuid":"u1","type":"user","timestamp":"2024-01-01T00:00:00Z","message":{"role":"user","content":"Read a file"}}"#,
            r#"{"uuid":"u2","type":"assistant","timestamp":"2024-01-01T00:00:01Z","message":{"role":"assistant","content":[{"type":"text","text":"Reading..."},{"type":"tool_use","id":"t1","name":"Read","input":{"path":"test.rs"}}]}}"#,
        ];
        fs::write(project_dir.join("s1.jsonl"), entries.join("\n")).unwrap();

        let resolver = PathResolver::new().with_claude_dir(&claude_dir);
        let provider = ClaudeConvo::with_resolver(resolver);
        let view =
            ConversationProvider::load_conversation(&provider, "/test/project", "s1").unwrap();

        let turns: Vec<&Turn> = view.turns().collect();
        assert_eq!(turns.len(), 2);
        assert!(turns[1].tool_uses[0].result.is_none());
    }

    #[test]
    fn test_list_conversations() {
        let (_temp, provider) = setup_provider();
        let ids = ConversationProvider::list_conversations(&provider, "/test/project").unwrap();
        assert_eq!(ids, vec!["session-1"]);
    }

    #[test]
    fn test_load_metadata() {
        let (_temp, provider) = setup_provider();
        let meta =
            ConversationProvider::load_metadata(&provider, "/test/project", "session-1").unwrap();
        assert_eq!(meta.id, "session-1");
        assert_eq!(meta.message_count, 7);
        assert!(meta.file_path.is_some());
    }

    #[test]
    fn test_list_metadata() {
        let (_temp, provider) = setup_provider();
        let metas = ConversationProvider::list_metadata(&provider, "/test/project").unwrap();
        assert_eq!(metas.len(), 1);
        assert_eq!(metas[0].id, "session-1");
    }

    #[test]
    fn test_to_view() {
        let (_temp, manager) = setup_provider();
        let convo = manager
            .read_conversation("/test/project", "session-1")
            .unwrap();
        let view = to_view(&convo);
        assert_eq!(view.turns().count(), 5);
        assert_eq!(view.title(20).unwrap(), "Fix the bug");
    }

    #[test]
    fn test_to_turn_with_message() {
        let entry: ConversationEntry = serde_json::from_str(
            r#"{"uuid":"u1","type":"user","timestamp":"2024-01-01T00:00:00Z","message":{"role":"user","content":"hello"}}"#,
        )
        .unwrap();
        let turn = to_turn(&entry).unwrap();
        assert_eq!(turn.id, "u1");
        assert_eq!(turn.text, "hello");
        assert_eq!(turn.role, Role::User);
    }

    #[test]
    fn test_to_turn_without_message() {
        let entry: ConversationEntry = serde_json::from_str(
            r#"{"uuid":"u1","type":"progress","timestamp":"2024-01-01T00:00:00Z"}"#,
        )
        .unwrap();
        assert!(to_turn(&entry).is_none());
    }

    #[test]
    fn test_entry_to_watcher_event_turn() {
        let entry: ConversationEntry = serde_json::from_str(
            r#"{"uuid":"u1","type":"user","timestamp":"2024-01-01T00:00:00Z","message":{"role":"user","content":"hi"}}"#,
        )
        .unwrap();
        let event = entry_to_watcher_event(&entry);
        assert!(matches!(event, WatcherEvent::Turn(_)));
    }

    #[test]
    fn test_entry_to_watcher_event_progress() {
        let entry: ConversationEntry = serde_json::from_str(
            r#"{"uuid":"u1","type":"progress","timestamp":"2024-01-01T00:00:00Z"}"#,
        )
        .unwrap();
        let event = entry_to_watcher_event(&entry);
        assert!(matches!(event, WatcherEvent::Progress { .. }));
    }

    #[cfg(feature = "watcher")]
    #[test]
    fn test_watcher_trait_basic() {
        let temp = TempDir::new().unwrap();
        let claude_dir = temp.path().join(".claude");
        let project_dir = claude_dir.join("projects/-test-project");
        fs::create_dir_all(&project_dir).unwrap();

        let entries = [
            r#"{"uuid":"uuid-1","type":"user","timestamp":"2024-01-01T00:00:00Z","message":{"role":"user","content":"Hello"}}"#,
            r#"{"uuid":"uuid-2","type":"assistant","timestamp":"2024-01-01T00:00:01Z","message":{"role":"assistant","content":"Hi"}}"#,
        ];
        fs::write(project_dir.join("session-1.jsonl"), entries.join("\n")).unwrap();

        let resolver = PathResolver::new().with_claude_dir(&claude_dir);
        let manager = ClaudeConvo::with_resolver(resolver);

        let mut watcher = crate::watcher::ConversationWatcher::new(
            manager,
            "/test/project".to_string(),
            "session-1".to_string(),
        );

        // Use the trait explicitly (inherent poll returns ConversationEntry)
        let events = toolpath_convo::ConversationWatcher::poll(&mut watcher).unwrap();
        assert_eq!(events.len(), 2);
        assert!(matches!(&events[0], WatcherEvent::Turn(t) if t.role == Role::User));
        assert!(matches!(&events[1], WatcherEvent::Turn(t) if t.role == Role::Assistant));
        assert_eq!(toolpath_convo::ConversationWatcher::seen_count(&watcher), 2);

        // Second poll returns nothing
        let events = toolpath_convo::ConversationWatcher::poll(&mut watcher).unwrap();
        assert!(events.is_empty());
    }

    #[cfg(feature = "watcher")]
    #[test]
    fn test_watcher_trait_assembles_tool_results() {
        let temp = TempDir::new().unwrap();
        let claude_dir = temp.path().join(".claude");
        let project_dir = claude_dir.join("projects/-test-project");
        fs::create_dir_all(&project_dir).unwrap();

        let entries = [
            r#"{"uuid":"u1","type":"user","timestamp":"2024-01-01T00:00:00Z","message":{"role":"user","content":"Read the file"}}"#,
            r#"{"uuid":"u2","type":"assistant","timestamp":"2024-01-01T00:00:01Z","message":{"role":"assistant","content":[{"type":"text","text":"Reading..."},{"type":"tool_use","id":"t1","name":"Read","input":{"path":"test.rs"}}]}}"#,
            r#"{"uuid":"u3","type":"user","timestamp":"2024-01-01T00:00:02Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"fn main() {}","is_error":false}]}}"#,
            r#"{"uuid":"u4","type":"assistant","timestamp":"2024-01-01T00:00:03Z","message":{"role":"assistant","content":"Done!"}}"#,
        ];
        fs::write(project_dir.join("s1.jsonl"), entries.join("\n")).unwrap();

        let resolver = PathResolver::new().with_claude_dir(&claude_dir);
        let manager = ClaudeConvo::with_resolver(resolver);

        let mut watcher = crate::watcher::ConversationWatcher::new(
            manager,
            "/test/project".to_string(),
            "s1".to_string(),
        );

        let events = toolpath_convo::ConversationWatcher::poll(&mut watcher).unwrap();

        // Should get: Turn(user), Turn(assistant), TurnUpdated(assistant), Turn(assistant)
        assert_eq!(events.len(), 4);

        // First: user turn
        assert!(matches!(&events[0], WatcherEvent::Turn(t) if t.role == Role::User));

        // Second: assistant turn emitted eagerly (result may not be populated yet in the event)
        assert!(matches!(&events[1], WatcherEvent::Turn(t) if t.role == Role::Assistant));

        // Third: TurnUpdated with results merged
        match &events[2] {
            WatcherEvent::TurnUpdated(turn) => {
                assert_eq!(turn.id, "u2");
                assert_eq!(turn.tool_uses.len(), 1);
                let result = turn.tool_uses[0].result.as_ref().unwrap();
                assert_eq!(result.content, "fn main() {}");
                assert!(!result.is_error);
            }
            other => panic!("Expected TurnUpdated, got {:?}", other),
        }

        // Fourth: final assistant turn
        assert!(matches!(&events[3], WatcherEvent::Turn(t) if t.text == "Done!"));
    }

    #[cfg(feature = "watcher")]
    #[test]
    fn test_watcher_trait_incremental_tool_results() {
        // Simulate tool results arriving in a different poll cycle than the tool use
        let temp = TempDir::new().unwrap();
        let claude_dir = temp.path().join(".claude");
        let project_dir = claude_dir.join("projects/-test-project");
        fs::create_dir_all(&project_dir).unwrap();

        // Start with just the user message and assistant tool use
        let entries_phase1 = [
            r#"{"uuid":"u1","type":"user","timestamp":"2024-01-01T00:00:00Z","message":{"role":"user","content":"Read file"}}"#,
            r#"{"uuid":"u2","type":"assistant","timestamp":"2024-01-01T00:00:01Z","message":{"role":"assistant","content":[{"type":"text","text":"Reading..."},{"type":"tool_use","id":"t1","name":"Read","input":{"path":"test.rs"}}]}}"#,
        ];
        fs::write(
            project_dir.join("s1.jsonl"),
            entries_phase1.join("\n") + "\n",
        )
        .unwrap();

        let resolver = PathResolver::new().with_claude_dir(&claude_dir);
        let manager = ClaudeConvo::with_resolver(resolver);

        let mut watcher = crate::watcher::ConversationWatcher::new(
            manager,
            "/test/project".to_string(),
            "s1".to_string(),
        );

        // First poll: get user + assistant turns
        let events1 = toolpath_convo::ConversationWatcher::poll(&mut watcher).unwrap();
        assert_eq!(events1.len(), 2);
        // Assistant turn emitted eagerly with result: None
        if let WatcherEvent::Turn(t) = &events1[1] {
            assert!(t.tool_uses[0].result.is_none());
        } else {
            panic!("Expected Turn");
        }

        // Now append the tool result entry
        use std::io::Write;
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(project_dir.join("s1.jsonl"))
            .unwrap();
        writeln!(file, r#"{{"uuid":"u3","type":"user","timestamp":"2024-01-01T00:00:02Z","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"t1","content":"fn main() {{}}","is_error":false}}]}}}}"#).unwrap();

        // Second poll: the result, written after the poll that emitted its
        // call, updates the turn the call is on.
        let events2 = toolpath_convo::ConversationWatcher::poll(&mut watcher).unwrap();
        let [WatcherEvent::TurnUpdated(turn)] = events2.as_slice() else {
            panic!("one update, got {events2:?}");
        };
        assert_eq!(turn.id, "u2");
        assert_eq!(
            turn.tool_uses[0]
                .result
                .as_ref()
                .map(|r| r.content.as_str()),
            Some("fn main() {}")
        );

        // Nothing on the turn can change any more: a repeat of the result
        // updates nothing.
        writeln!(file, r#"{{"uuid":"u3b","type":"user","timestamp":"2024-01-01T00:00:03Z","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"t1","content":"again","is_error":false}}]}}}}"#).unwrap();
        let events3 = toolpath_convo::ConversationWatcher::poll(&mut watcher).unwrap();
        assert!(events3.is_empty(), "{events3:?}");
    }

    #[cfg(feature = "watcher")]
    #[test]
    fn a_role_filtered_watcher_holds_no_turn_between_polls() {
        let temp = TempDir::new().unwrap();
        let claude_dir = temp.path().join(".claude");
        let project_dir = claude_dir.join("projects/-test-project");
        fs::create_dir_all(&project_dir).unwrap();
        // A call whose result (a user entry) the filter keeps from the
        // watcher: held, it would never be let go of.
        let lines = [
            r#"{"uuid":"u1","type":"assistant","timestamp":"2024-01-01T00:00:01Z","message":{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Agent","input":{"prompt":"go"}}]}}"#,
            r#"{"uuid":"u2","type":"user","timestamp":"2024-01-01T00:00:02Z","toolUseResult":{"isAsync":true,"agentId":"a1"},"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"Async agent launched successfully.","is_error":false}]}}"#,
        ];
        fs::write(project_dir.join("s1.jsonl"), lines.join("\n") + "\n").unwrap();
        let manager = ClaudeConvo::with_resolver(PathResolver::new().with_claude_dir(&claude_dir));
        let mut watcher =
            crate::watcher::ConversationWatcher::new(manager, "/test/project".into(), "s1".into())
                .with_role_filter(MessageRole::Assistant);
        let events = toolpath_convo::ConversationWatcher::poll(&mut watcher).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(watcher.live.held_count(), 0);

        let manager = ClaudeConvo::with_resolver(PathResolver::new().with_claude_dir(&claude_dir));
        let mut skipping =
            crate::watcher::ConversationWatcher::new(manager, "/test/project".into(), "s1".into())
                .with_role_filter(MessageRole::Assistant);
        skipping.skip_existing().unwrap();
        assert_eq!(skipping.live.held_count(), 0);

        // Unfiltered, the same call is held until its result comes.
        let manager = ClaudeConvo::with_resolver(PathResolver::new().with_claude_dir(&claude_dir));
        let mut whole =
            crate::watcher::ConversationWatcher::new(manager, "/test/project".into(), "s1".into());
        toolpath_convo::ConversationWatcher::poll(&mut whole).unwrap();
        assert_eq!(
            whole.live.held_count(),
            1,
            "launched work keeps its turn held"
        );
        assert!(toolpath_convo::ConversationWatcher::reports_background_work(&whole));
    }

    #[cfg(feature = "watcher")]
    #[test]
    fn a_watcher_lets_go_of_a_resumed_over_run_once_a_later_run_has_finished() {
        let temp = TempDir::new().unwrap();
        let claude_dir = temp.path().join(".claude");
        let project_dir = claude_dir.join("projects/-test-project");
        fs::create_dir_all(&project_dir).unwrap();
        let lines = [
            r#"{"uuid":"u1","type":"assistant","timestamp":"2024-01-01T00:00:01Z","message":{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Agent","input":{"prompt":"go"}}]}}"#,
            r#"{"uuid":"u2","type":"user","timestamp":"2024-01-01T00:00:02Z","toolUseResult":{"isAsync":true,"agentId":"a1"},"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"Async agent launched successfully.","is_error":false}]}}"#,
            r#"{"uuid":"u3","type":"assistant","timestamp":"2024-01-01T00:01:00Z","message":{"role":"assistant","content":[{"type":"tool_use","id":"t2","name":"SendMessage","input":{"to":"a1"}}]}}"#,
            r#"{"uuid":"u4","type":"user","timestamp":"2024-01-01T00:01:01Z","toolUseResult":{"resumedAgentId":"a1"},"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t2","content":"resumed","is_error":false}]}}"#,
        ];
        let path = project_dir.join("s1.jsonl");
        fs::write(&path, lines.join("\n") + "\n").unwrap();
        let manager = ClaudeConvo::with_resolver(PathResolver::new().with_claude_dir(&claude_dir));
        let mut watcher =
            crate::watcher::ConversationWatcher::new(manager, "/test/project".into(), "s1".into());
        toolpath_convo::ConversationWatcher::poll(&mut watcher).unwrap();
        // The first run, ended by the resume, waits to learn how; the
        // resumed run is running.
        assert_eq!(watcher.live.held_count(), 2);

        use std::io::Write;
        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(file, r#"{{"uuid":"u5","type":"user","timestamp":"2024-01-01T00:02:00Z","origin":{{"kind":"task-notification"}},"message":{{"role":"user","content":"<task-notification><task-id>a1</task-id><status>completed</status></task-notification>"}}}}"#).unwrap();
        toolpath_convo::ConversationWatcher::poll(&mut watcher).unwrap();
        assert_eq!(watcher.live.held_count(), 0);
    }

    #[test]
    fn test_merge_tool_results_by_id() {
        // Verify that merge matches by tool_use_id, not position
        let mut turns = vec![Item::Turn(Turn {
            provider: None,
            id: "t1".into(),
            parent_id: None,
            group_id: None,
            role: Role::Assistant,
            timestamp: "2024-01-01T00:00:00Z".into(),
            text: "test".into(),
            thinking: None,
            thinking_signature: None,
            tool_uses: vec![
                ToolInvocation {
                    id: "tool-a".into(),
                    name: "Read".into(),
                    input: serde_json::json!({}),
                    result: None,
                    category: Some(ToolCategory::FileRead),
                    background: None,
                },
                ToolInvocation {
                    id: "tool-b".into(),
                    name: "Write".into(),
                    input: serde_json::json!({}),
                    result: None,
                    category: Some(ToolCategory::FileWrite),
                    background: None,
                },
            ],
            model: None,
            stop_reason: None,
            token_usage: None,
            attributed_token_usage: None,
            environment: None,
            delegations: vec![],
            file_mutations: Vec::new(),
        })];

        // Create a message with results in reversed order
        let msg: Message = serde_json::from_str(
            r#"{"role":"user","content":[{"type":"tool_result","tool_use_id":"tool-b","content":"write result","is_error":false},{"type":"tool_result","tool_use_id":"tool-a","content":"read result","is_error":true}]}"#,
        )
        .unwrap();

        let merged = merge_tool_results_into_items(&mut turns, &msg);
        let turns: Vec<&Turn> = turns.iter().filter_map(Item::as_turn).collect();
        assert_eq!(merged, ["tool-b", "tool-a"]);

        // Results should match by ID regardless of order
        assert_eq!(
            turns[0].tool_uses[0].result.as_ref().unwrap().content,
            "read result"
        );
        assert!(turns[0].tool_uses[0].result.as_ref().unwrap().is_error);

        assert_eq!(
            turns[0].tool_uses[1].result.as_ref().unwrap().content,
            "write result"
        );
        assert!(!turns[0].tool_uses[1].result.as_ref().unwrap().is_error);
    }

    #[test]
    fn test_is_tool_result_only() {
        // Tool-result-only entry
        let entry: ConversationEntry = serde_json::from_str(
            r#"{"uuid":"u1","type":"user","timestamp":"2024-01-01T00:00:00Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"ok","is_error":false}]}}"#,
        )
        .unwrap();
        assert!(is_tool_result_only(&entry));

        // Regular user entry with text
        let entry: ConversationEntry = serde_json::from_str(
            r#"{"uuid":"u2","type":"user","timestamp":"2024-01-01T00:00:00Z","message":{"role":"user","content":"hello"}}"#,
        )
        .unwrap();
        assert!(!is_tool_result_only(&entry));

        // Entry without message
        let entry: ConversationEntry = serde_json::from_str(
            r#"{"uuid":"u3","type":"progress","timestamp":"2024-01-01T00:00:00Z"}"#,
        )
        .unwrap();
        assert!(!is_tool_result_only(&entry));

        // Assistant entry (never tool-result-only)
        let entry: ConversationEntry = serde_json::from_str(
            r#"{"uuid":"u4","type":"assistant","timestamp":"2024-01-01T00:00:00Z","message":{"role":"assistant","content":"hi"}}"#,
        )
        .unwrap();
        assert!(!is_tool_result_only(&entry));
    }

    // ── New enrichment tests ─────────────────────────────────────────

    #[test]
    fn test_tool_category_mapping() {
        assert_eq!(tool_category("Read"), Some(ToolCategory::FileRead));
        assert_eq!(tool_category("Glob"), Some(ToolCategory::FileSearch));
        assert_eq!(tool_category("Grep"), Some(ToolCategory::FileSearch));
        assert_eq!(tool_category("Write"), Some(ToolCategory::FileWrite));
        assert_eq!(tool_category("Edit"), Some(ToolCategory::FileWrite));
        assert_eq!(tool_category("NotebookEdit"), Some(ToolCategory::FileWrite));
        assert_eq!(tool_category("Bash"), Some(ToolCategory::Shell));
        assert_eq!(tool_category("WebFetch"), Some(ToolCategory::Network));
        assert_eq!(tool_category("WebSearch"), Some(ToolCategory::Network));
        assert_eq!(tool_category("Task"), Some(ToolCategory::Delegation));
        assert_eq!(tool_category("UnknownTool"), None);
    }

    #[test]
    fn test_turn_has_tool_category() {
        let (_temp, provider) = setup_provider();
        let view = ConversationProvider::load_conversation(&provider, "/test/project", "session-1")
            .unwrap();

        let turns: Vec<&Turn> = view.turns().collect();
        // Turn 1 (assistant) has a Read tool
        assert_eq!(turns[1].tool_uses[0].category, Some(ToolCategory::FileRead));
        // Turn 2 (assistant) has an Edit tool
        assert_eq!(
            turns[2].tool_uses[0].category,
            Some(ToolCategory::FileWrite)
        );
    }

    #[test]
    fn test_environment_populated_from_entry() {
        let temp = TempDir::new().unwrap();
        let claude_dir = temp.path().join(".claude");
        let project_dir = claude_dir.join("projects/-test-project");
        fs::create_dir_all(&project_dir).unwrap();

        let entries = [
            r#"{"uuid":"u1","type":"user","timestamp":"2024-01-01T00:00:00Z","cwd":"/project/path","gitBranch":"feat/auth","message":{"role":"user","content":"Hello"}}"#,
            r#"{"uuid":"u2","type":"assistant","timestamp":"2024-01-01T00:00:01Z","message":{"role":"assistant","content":"Hi"}}"#,
        ];
        fs::write(project_dir.join("s1.jsonl"), entries.join("\n")).unwrap();

        let resolver = PathResolver::new().with_claude_dir(&claude_dir);
        let provider = ClaudeConvo::with_resolver(resolver);
        let view =
            ConversationProvider::load_conversation(&provider, "/test/project", "s1").unwrap();

        let turns: Vec<&Turn> = view.turns().collect();
        // User turn has environment (entry has cwd and gitBranch)
        let env = turns[0].environment.as_ref().unwrap();
        assert_eq!(env.working_dir.as_deref(), Some("/project/path"));
        assert_eq!(env.vcs_branch.as_deref(), Some("feat/auth"));
        assert!(env.vcs_revision.is_none());

        // Assistant turn has no environment (entry has no cwd/gitBranch)
        assert!(turns[1].environment.is_none());
    }

    #[test]
    fn test_cache_tokens_populated() {
        let temp = TempDir::new().unwrap();
        let claude_dir = temp.path().join(".claude");
        let project_dir = claude_dir.join("projects/-test-project");
        fs::create_dir_all(&project_dir).unwrap();

        let entries = [
            r#"{"uuid":"u1","type":"user","timestamp":"2024-01-01T00:00:00Z","message":{"role":"user","content":"Hello"}}"#,
            r#"{"uuid":"u2","type":"assistant","timestamp":"2024-01-01T00:00:01Z","message":{"role":"assistant","content":"Hi","usage":{"input_tokens":100,"output_tokens":50,"cache_creation_input_tokens":200,"cache_read_input_tokens":500}}}"#,
        ];
        fs::write(project_dir.join("s1.jsonl"), entries.join("\n")).unwrap();

        let resolver = PathResolver::new().with_claude_dir(&claude_dir);
        let provider = ClaudeConvo::with_resolver(resolver);
        let view =
            ConversationProvider::load_conversation(&provider, "/test/project", "s1").unwrap();

        let usage = view.turns().nth(1).unwrap().token_usage.as_ref().unwrap();
        assert_eq!(usage.cache_read_tokens, Some(500));
        assert_eq!(usage.cache_write_tokens, Some(200));
    }

    #[test]
    fn test_total_usage_aggregated() {
        let (_temp, provider) = setup_provider();
        let view = ConversationProvider::load_conversation(&provider, "/test/project", "session-1")
            .unwrap();

        let total = view.total_usage.as_ref().unwrap();
        // Two assistant turns with usage: (100, 50) and (200, 100)
        assert_eq!(total.input_tokens, Some(300));
        assert_eq!(total.output_tokens, Some(150));
    }

    #[test]
    fn test_provider_id_set() {
        let (_temp, provider) = setup_provider();
        let view = ConversationProvider::load_conversation(&provider, "/test/project", "session-1")
            .unwrap();

        assert_eq!(view.provider_id.as_deref(), Some("claude-code"));
    }

    #[test]
    fn test_files_changed_populated() {
        let temp = TempDir::new().unwrap();
        let claude_dir = temp.path().join(".claude");
        let project_dir = claude_dir.join("projects/-test-project");
        fs::create_dir_all(&project_dir).unwrap();

        let entries = [
            r#"{"uuid":"u1","type":"user","timestamp":"2024-01-01T00:00:00Z","message":{"role":"user","content":"Edit files"}}"#,
            r#"{"uuid":"u2","type":"assistant","timestamp":"2024-01-01T00:00:01Z","message":{"role":"assistant","content":[{"type":"text","text":"Editing..."},{"type":"tool_use","id":"t1","name":"Write","input":{"file_path":"src/main.rs","content":"fn main() {}"}},{"type":"tool_use","id":"t2","name":"Edit","input":{"file_path":"src/lib.rs","old_string":"a","new_string":"b"}}]}}"#,
            r#"{"uuid":"u3","type":"user","timestamp":"2024-01-01T00:00:02Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"ok","is_error":false},{"type":"tool_result","tool_use_id":"t2","content":"ok","is_error":false}]}}"#,
            r#"{"uuid":"u4","type":"assistant","timestamp":"2024-01-01T00:00:03Z","message":{"role":"assistant","content":[{"type":"text","text":"More edits..."},{"type":"tool_use","id":"t3","name":"Write","input":{"file_path":"src/main.rs","content":"updated"}}]}}"#,
        ];
        fs::write(project_dir.join("s1.jsonl"), entries.join("\n")).unwrap();

        let resolver = PathResolver::new().with_claude_dir(&claude_dir);
        let provider = ClaudeConvo::with_resolver(resolver);
        let view =
            ConversationProvider::load_conversation(&provider, "/test/project", "s1").unwrap();

        // Deduplicated, first-touch order: src/main.rs first, then src/lib.rs
        assert_eq!(view.files_changed, vec!["src/main.rs", "src/lib.rs"]);
    }

    #[test]
    fn test_delegations_extracted() {
        let temp = TempDir::new().unwrap();
        let claude_dir = temp.path().join(".claude");
        let project_dir = claude_dir.join("projects/-test-project");
        fs::create_dir_all(&project_dir).unwrap();

        let entries = [
            r#"{"uuid":"u1","type":"user","timestamp":"2024-01-01T00:00:00Z","message":{"role":"user","content":"Search for bugs"}}"#,
            r#"{"uuid":"u2","type":"assistant","timestamp":"2024-01-01T00:00:01Z","message":{"role":"assistant","content":[{"type":"text","text":"Delegating..."},{"type":"tool_use","id":"task-1","name":"Task","input":{"prompt":"Find the authentication bug","subagent_type":"Explore"}}]}}"#,
            r#"{"uuid":"u3","type":"user","timestamp":"2024-01-01T00:00:02Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"task-1","content":"Found the bug in auth.rs line 42","is_error":false}]}}"#,
        ];
        fs::write(project_dir.join("s1.jsonl"), entries.join("\n")).unwrap();

        let resolver = PathResolver::new().with_claude_dir(&claude_dir);
        let provider = ClaudeConvo::with_resolver(resolver);
        let view =
            ConversationProvider::load_conversation(&provider, "/test/project", "s1").unwrap();

        // Assistant turn should have one delegation
        let turn1 = view.turns().nth(1).unwrap();
        assert_eq!(turn1.delegations.len(), 1);
        let d = &turn1.delegations[0];
        assert_eq!(d.agent_id, "task-1");
        assert_eq!(d.prompt, "Find the authentication bug");
        assert!(d.turns.is_empty()); // Sub-agent turns are in separate files
        // Result gets populated from tool result assembly
        assert_eq!(
            d.result.as_deref(),
            Some("Found the bug in auth.rs line 42")
        );
    }

    #[test]
    fn test_progress_data_enriched_with_extras() {
        let entry: ConversationEntry = serde_json::from_str(
            r#"{"uuid":"u1","type":"progress","timestamp":"2024-01-01T00:00:00Z","data":{"type":"hook_progress","hookName":"pre-commit"}}"#,
        )
        .unwrap();
        let event = entry_to_watcher_event(&entry);
        match event {
            WatcherEvent::Progress { kind, data } => {
                assert_eq!(kind, "progress");
                assert_eq!(data["uuid"], "u1");
                assert_eq!(data["timestamp"], "2024-01-01T00:00:00Z");
                let claude = &data["claude"];
                assert_eq!(claude["data"]["type"], "hook_progress");
                assert_eq!(claude["data"]["hookName"], "pre-commit");
            }
            other => panic!(
                "Expected Progress, got {:?}",
                std::mem::discriminant(&other)
            ),
        }
    }

    #[test]
    fn test_progress_data_no_claude_key_when_no_extras() {
        let entry: ConversationEntry = serde_json::from_str(
            r#"{"uuid":"u1","type":"progress","timestamp":"2024-01-01T00:00:00Z"}"#,
        )
        .unwrap();
        let event = entry_to_watcher_event(&entry);
        match event {
            WatcherEvent::Progress { data, .. } => {
                assert!(data.get("claude").is_none());
            }
            other => panic!(
                "Expected Progress, got {:?}",
                std::mem::discriminant(&other)
            ),
        }
    }

    #[test]
    fn test_no_delegations_for_non_task_tools() {
        let (_temp, provider) = setup_provider();
        let view = ConversationProvider::load_conversation(&provider, "/test/project", "session-1")
            .unwrap();

        // No turns should have delegations (none use Task tool)
        for turn in view.turns() {
            assert!(turn.delegations.is_empty());
        }
    }

    // ── Session chain tests ─────────────────────────────────────────

    fn setup_chained_provider() -> (TempDir, ClaudeConvo) {
        let temp = TempDir::new().unwrap();
        let claude_dir = temp.path().join(".claude");
        let project_dir = claude_dir.join("projects/-test-project");
        fs::create_dir_all(&project_dir).unwrap();

        // Session A: original conversation
        let entries_a = [
            r#"{"uuid":"a1","type":"user","timestamp":"2024-01-01T00:00:00Z","sessionId":"session-a","message":{"role":"user","content":"Fix the bug"}}"#,
            r#"{"uuid":"a2","type":"assistant","timestamp":"2024-01-01T00:00:01Z","sessionId":"session-a","message":{"role":"assistant","content":"I'll fix that.","model":"claude-opus-4-6","usage":{"input_tokens":100,"output_tokens":50}}}"#,
        ];
        fs::write(project_dir.join("session-a.jsonl"), entries_a.join("\n")).unwrap();

        // Session B: continuation with bridge entry
        let entries_b = [
            // Bridge entry: session_id points back to session-a
            r#"{"uuid":"b0","type":"user","timestamp":"2024-01-01T01:00:00Z","sessionId":"session-a","message":{"role":"user","content":"Continue the fix"}}"#,
            // Real entries in session-b
            r#"{"uuid":"b1","type":"user","timestamp":"2024-01-01T01:00:01Z","sessionId":"session-b","message":{"role":"user","content":"What about the tests?"}}"#,
            r#"{"uuid":"b2","type":"assistant","timestamp":"2024-01-01T01:00:02Z","sessionId":"session-b","message":{"role":"assistant","content":"Tests pass now.","model":"claude-opus-4-6","usage":{"input_tokens":200,"output_tokens":100}}}"#,
        ];
        fs::write(project_dir.join("session-b.jsonl"), entries_b.join("\n")).unwrap();

        let resolver = PathResolver::new().with_claude_dir(&claude_dir);
        (temp, ClaudeConvo::with_resolver(resolver))
    }

    #[test]
    fn test_load_conversation_merges_chain() {
        let (_temp, provider) = setup_chained_provider();

        // Load from session-a — should merge with session-b
        let view = ConversationProvider::load_conversation(&provider, "/test/project", "session-a")
            .unwrap();

        // Should have turns from both segments (minus the bridge entry)
        // session-a: a1 (user), a2 (assistant)
        // session-b: b1 (user), b2 (assistant) — b0 is bridge, filtered
        let turns: Vec<&Turn> = view.turns().collect();
        assert_eq!(turns.len(), 4);
        assert_eq!(turns[0].text, "Fix the bug");
        assert_eq!(turns[1].text, "I'll fix that.");
        assert_eq!(turns[2].text, "What about the tests?");
        assert_eq!(turns[3].text, "Tests pass now.");

        // Session IDs should be set
        assert_eq!(view.session_ids, vec!["session-a", "session-b"]);
    }

    #[test]
    fn test_load_conversation_skips_bridge_entries() {
        let (_temp, provider) = setup_chained_provider();

        let view = ConversationProvider::load_conversation(&provider, "/test/project", "session-a")
            .unwrap();

        // Bridge entry text "Continue the fix" should NOT appear
        for turn in view.turns() {
            assert_ne!(turn.text, "Continue the fix");
        }
    }

    #[test]
    fn test_load_conversation_single_segment_unchanged() {
        let temp = TempDir::new().unwrap();
        let claude_dir = temp.path().join(".claude");
        let project_dir = claude_dir.join("projects/-test-project");
        fs::create_dir_all(&project_dir).unwrap();

        let entries = [
            r#"{"uuid":"u1","type":"user","timestamp":"2024-01-01T00:00:00Z","sessionId":"solo","message":{"role":"user","content":"Hello"}}"#,
            r#"{"uuid":"u2","type":"assistant","timestamp":"2024-01-01T00:00:01Z","sessionId":"solo","message":{"role":"assistant","content":"Hi there!"}}"#,
        ];
        fs::write(project_dir.join("solo.jsonl"), entries.join("\n")).unwrap();

        let resolver = PathResolver::new().with_claude_dir(&claude_dir);
        let provider = ClaudeConvo::with_resolver(resolver);
        let view =
            ConversationProvider::load_conversation(&provider, "/test/project", "solo").unwrap();

        let turns: Vec<&Turn> = view.turns().collect();
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].text, "Hello");
        assert_eq!(turns[1].text, "Hi there!");
        // Single segment — session_ids should be empty
        assert!(view.session_ids.is_empty());
    }

    #[test]
    fn test_list_metadata_chain_transparent() {
        let (_temp, provider) = setup_chained_provider();

        let metas = ConversationProvider::list_metadata(&provider, "/test/project").unwrap();

        // Chain-default: only the chain head is returned
        assert_eq!(metas.len(), 1);
        assert_eq!(metas[0].id, "session-a");

        // Chains are transparent — no predecessor/successor links
        assert!(metas[0].predecessor.is_none());
        assert!(metas[0].successor.is_none());
    }

    #[cfg(feature = "watcher")]
    #[test]
    fn test_watcher_emits_rotation_progress() {
        let temp = TempDir::new().unwrap();
        let claude_dir = temp.path().join(".claude");
        let project_dir = claude_dir.join("projects/-test-project");
        fs::create_dir_all(&project_dir).unwrap();

        // Session A
        let entry_a = r#"{"uuid":"a1","type":"user","timestamp":"2024-01-01T00:00:00Z","sessionId":"session-a","message":{"role":"user","content":"Hello"}}"#;
        fs::write(
            project_dir.join("session-a.jsonl"),
            format!("{}\n", entry_a),
        )
        .unwrap();

        let resolver = PathResolver::new().with_claude_dir(&claude_dir);
        let manager = ClaudeConvo::with_resolver(resolver);

        let mut watcher = crate::watcher::ConversationWatcher::new(
            manager,
            "/test/project".to_string(),
            "session-a".to_string(),
        );

        // First poll via trait: consume session-a entries
        let events = toolpath_convo::ConversationWatcher::poll(&mut watcher).unwrap();
        assert_eq!(events.len(), 1);
        assert!(matches!(&events[0], WatcherEvent::Turn(_)));

        // Create successor session-b
        let entries_b = [
            r#"{"uuid":"b0","type":"user","timestamp":"2024-01-01T01:00:00Z","sessionId":"session-a","message":{"role":"user","content":"Bridge"}}"#,
            r#"{"uuid":"b1","type":"user","timestamp":"2024-01-01T01:00:01Z","sessionId":"session-b","message":{"role":"user","content":"New"}}"#,
        ];
        fs::write(project_dir.join("session-b.jsonl"), entries_b.join("\n")).unwrap();

        // Second poll via trait: should include rotation Progress event
        let events = toolpath_convo::ConversationWatcher::poll(&mut watcher).unwrap();

        // First event: Progress(session_rotated) with from/to
        assert!(
            events.len() >= 2,
            "Expected Progress + Turn, got {} events",
            events.len()
        );
        match &events[0] {
            WatcherEvent::Progress { kind, data } => {
                assert_eq!(kind, "session_rotated");
                assert_eq!(data["from"], "session-a");
                assert_eq!(data["to"], "session-b");
            }
            other => panic!("Expected Progress, got {:?}", std::mem::discriminant(other)),
        }

        // Second event: Turn for b1 (bridge entry b0 filtered out)
        match &events[1] {
            WatcherEvent::Turn(turn) => {
                assert_eq!(turn.id, "b1");
                assert_eq!(turn.text, "New");
            }
            other => panic!("Expected Turn(b1), got {:?}", std::mem::discriminant(other)),
        }

        // No bridge entry should appear as a Turn
        for event in &events {
            if let WatcherEvent::Turn(t) = event {
                assert_ne!(t.id, "b0", "Bridge entry should not appear as a Turn");
            }
        }
    }

    #[test]
    fn test_headerless_line_between_turns_keeps_its_position_and_chains() {
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("sess-h.jsonl");
        fs::write(
            &file,
            concat!(
                r#"{"uuid":"u1","type":"user","parentUuid":null,"timestamp":"2024-01-01T00:00:00Z","message":{"role":"user","content":"hi"}}"#,
                "\n",
                r#"{"type":"last-prompt","lastPrompt":"hi","sessionId":"sess-h"}"#,
                "\n",
                r#"{"uuid":"a1","type":"assistant","parentUuid":"u1","timestamp":"2024-01-01T00:00:01Z","message":{"role":"assistant","content":[{"type":"text","text":"yo"}]}}"#,
                "\n",
            ),
        )
        .unwrap();
        let convo = crate::ConversationReader::read_conversation(&file).unwrap();
        let view = to_view(&convo);

        let shape: Vec<String> = view
            .items
            .iter()
            .map(|item| match item {
                Item::Turn(t) => {
                    format!("turn:{}<-{}", t.id, t.parent_id.as_deref().unwrap_or("-"))
                }
                Item::Event(e) => format!(
                    "event:{}<-{}",
                    e.event_type,
                    e.parent_id.as_deref().unwrap_or("-")
                ),
            })
            .collect();
        assert_eq!(
            shape,
            vec![
                "turn:u1<--",
                "event:last-prompt<-u1",
                "turn:a1<-claude-headerless-0"
            ]
        );
        let event = view.events().next().unwrap();
        assert_eq!(event.data["raw"]["type"], "last-prompt");

        let path = toolpath_convo::derive_path(&view, &toolpath_convo::DeriveConfig::default());
        let dead: Vec<&str> = toolpath::v1::query::dead_ends(&path.steps, &path.path.head)
            .iter()
            .map(|s| s.step.id.as_str())
            .collect();
        assert!(dead.is_empty(), "unexpected dead ends: {dead:?}");

        let projected =
            toolpath_convo::ConversationProjector::project(&crate::ClaudeProjector, &view).unwrap();
        let lines: Vec<String> = projected
            .lines()
            .map(|line| match line {
                Line::Headerless(raw) => raw["type"].as_str().unwrap().to_string(),
                Line::Entry(e) => {
                    format!("{}<-{}", e.uuid, e.parent_uuid.as_deref().unwrap_or("-"))
                }
            })
            .collect();
        assert_eq!(lines, vec!["u1<--", "last-prompt", "a1<-u1"]);
    }

    #[test]
    fn test_headerless_run_a_rewind_branches_from_stays_off_the_chain() {
        let temp = TempDir::new().unwrap();
        let file = temp.path().join("sess-r.jsonl");
        fs::write(
            &file,
            concat!(
                r#"{"uuid":"u1","type":"user","parentUuid":null,"timestamp":"2024-01-01T00:00:00Z","message":{"role":"user","content":"hi"}}"#,
                "\n",
                r#"{"uuid":"a1","type":"assistant","parentUuid":"u1","timestamp":"2024-01-01T00:00:01Z","message":{"role":"assistant","content":[{"type":"text","text":"yo"}]}}"#,
                "\n",
                r#"{"type":"last-prompt","lastPrompt":"again","sessionId":"sess-r"}"#,
                "\n",
                r#"{"uuid":"u2","type":"user","parentUuid":"u1","timestamp":"2024-01-01T00:00:02Z","message":{"role":"user","content":"again"}}"#,
                "\n",
            ),
        )
        .unwrap();
        let convo = crate::ConversationReader::read_conversation(&file).unwrap();
        let view = to_view(&convo);

        let event = view.events().next().unwrap();
        assert_eq!(event.parent_id.as_deref(), Some("a1"));
        let u2 = view.turns().find(|t| t.id == "u2").unwrap();
        assert_eq!(u2.parent_id.as_deref(), Some("u1"));

        let path = toolpath_convo::derive_path(&view, &toolpath_convo::DeriveConfig::default());
        let dead: Vec<&str> = toolpath::v1::query::dead_ends(&path.steps, &path.path.head)
            .iter()
            .map(|s| s.step.id.as_str())
            .collect();
        assert_eq!(dead, vec!["a1", "claude-headerless-0"]);

        let projected =
            toolpath_convo::ConversationProjector::project(&crate::ClaudeProjector, &view).unwrap();
        let u2 = projected.entries.iter().find(|e| e.uuid == "u2").unwrap();
        assert_eq!(u2.parent_uuid.as_deref(), Some("u1"));
    }

    #[test]
    fn test_load_metadata_chain_transparent() {
        let (_temp, provider) = setup_chained_provider();

        // Load from chain head — aggregated metadata
        let meta_a =
            ConversationProvider::load_metadata(&provider, "/test/project", "session-a").unwrap();
        assert_eq!(meta_a.id, "session-a");
        // Aggregated message count across both segments (2 + 3 = 5)
        assert_eq!(meta_a.message_count, 5);
        // Chains are transparent — no predecessor/successor links
        assert!(meta_a.predecessor.is_none());
        assert!(meta_a.successor.is_none());

        // Load from a successor — still resolves the full chain
        let meta_b =
            ConversationProvider::load_metadata(&provider, "/test/project", "session-b").unwrap();
        assert_eq!(meta_b.id, "session-a"); // head of chain
        assert_eq!(meta_b.message_count, 5);
        assert!(meta_b.predecessor.is_none());
        assert!(meta_b.successor.is_none());
    }
}
