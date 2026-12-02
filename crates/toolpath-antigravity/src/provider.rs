//! Build a provider-agnostic [`ConversationView`] from an Antigravity [`Conversation`],
//! and expose [`AntigravityConvo`] implementing [`ConversationProvider`].

use crate::io::ConvoIO;
use crate::paths::PathResolver;
use crate::step_types::step_event_type;
use crate::types::{
    Conversation, DiffLine, FileEditResult, ModelUsage, SessionMetadata, Step, StepBody,
    TypedToolResult, diff_line_tag, file_edit_kind, step_status, step_type,
};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use toolpath_convo::{
    ConversationEvent, ConversationMeta, ConversationProvider, ConversationView, DelegatedWork,
    FileMutation, Item, ProducerInfo, Role, SessionBase, TokenUsage, ToolCategory, ToolInvocation,
    ToolResult, Turn,
};

/// Provider identity used for `path-<provider>-…` ids and dispatch.
pub const PROVIDER_ID: &str = "antigravity";

/// Producer name recorded on the derived `Path`.
pub const PRODUCER_NAME: &str = "antigravity-cli";

/// `event_type` of the event a checkpoint step (type 23) becomes.
pub const CHECKPOINT_EVENT_TYPE: &str = "step.checkpoint";

/// Key of the checkpoint event's summary in `ConversationEvent::data`.
pub const CHECKPOINT_SUMMARY_KEY: &str = "session_summary";

/// Key of the decoder's message in the data of the event an undecodable
/// step becomes. An event for a step type the reader does not decode has no
/// data, so this key is what tells the two apart.
pub const DECODE_ERROR_KEY: &str = "decode_error";

/// Classify an Antigravity tool name into Toolpath's [`ToolCategory`] ontology.
///
/// Covers the tools observed in `agy` 1.5.18 / 1.5.19 (`read_file`, `write_file`,
/// `edit_file`, `run_command`, `invoke_subagent`) plus standard search/web names.
/// Unrecognized tools (such as `update_steps`, `manage_task`, `send_message`, or
/// MCP tools `call_mcp_tool` / `mcp_<server>_<tool>`) return `None`.
pub fn tool_category(name: &str) -> Option<ToolCategory> {
    match name {
        "read_file" => Some(ToolCategory::FileRead),
        "write_file" | "edit_file" => Some(ToolCategory::FileWrite),
        "run_command" => Some(ToolCategory::Shell),
        "invoke_subagent" => Some(ToolCategory::Delegation),
        "grep_search" | "find_by_name" | "list_dir" => Some(ToolCategory::FileSearch),
        "search_web" | "read_url_content" => Some(ToolCategory::Network),
        _ => None,
    }
}

/// Reverse of [`tool_category`]: the Antigravity-native tool name for a category.
///
/// Used by the projector to remap a foreign harness's tool name into Antigravity's
/// vocabulary. Every returned name re-classifies to the same category under
/// [`tool_category`].
pub fn native_name(category: ToolCategory, input: &Value) -> &'static str {
    match category {
        ToolCategory::Shell => "run_command",
        ToolCategory::FileRead => "read_file",
        ToolCategory::FileWrite => {
            if input.get("Target").is_some()
                || input.get("old_string").is_some()
                || input.get("old_str").is_some()
            {
                "edit_file"
            } else {
                "write_file"
            }
        }
        ToolCategory::FileSearch => {
            if input.get("query").is_some() || input.get("pattern").is_some() {
                "grep_search"
            } else {
                "find_by_name"
            }
        }
        ToolCategory::Network => {
            if input.get("url").is_some() || input.get("Url").is_some() {
                "read_url_content"
            } else {
                "search_web"
            }
        }
        ToolCategory::Delegation => "invoke_subagent",
    }
}

/// Convert a parsed Antigravity [`Conversation`] into a [`ConversationView`].
///
/// User, planner and system steps become turns; tool steps join their planner
/// turn. A checkpoint step becomes a [`CHECKPOINT_EVENT_TYPE`] event carrying
/// its summary, and any other step type becomes an event named by
/// [`step_event_type`] with no data. A step that failed to decode becomes an
/// event of the same name carrying only [`DECODE_ERROR_KEY`]. Every item is
/// chained to the one before it.
pub fn to_view(convo: &Conversation) -> ConversationView {
    // Build step-index -> model name and model-enum -> model name lookup tables
    // from `gen_metadata`. Preference: API-style model id (field 19) over display name (field 21).
    let mut model_by_step: HashMap<i64, String> = HashMap::new();
    let mut model_by_enum: HashMap<u64, String> = HashMap::new();
    for gm in &convo.gen_metadata {
        let name = gm
            .model_id
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| gm.model_display_name.as_deref().filter(|s| !s.is_empty()));
        if let Some(name) = name {
            for &sidx in &gm.step_indices {
                model_by_step.insert(sidx as i64, name.to_string());
            }
            if let Some(e) = gm.model_enum {
                model_by_enum.insert(e, name.to_string());
            }
        }
    }

    // Index tool steps (type 132) by the `metadata.tool_call.id` they answer.
    let mut tool_steps_by_call_id: HashMap<&str, &Step> = HashMap::new();
    for step in &convo.steps {
        if matches!(step.body, StepBody::Tool { .. })
            && let Some(tc) = &step.metadata.tool_call
            && !tc.id.is_empty()
        {
            tool_steps_by_call_id.insert(tc.id.as_str(), step);
        }
    }

    // Index folded child sub-agent conversations by their conversation id.
    let subagents_by_id: HashMap<&str, &Conversation> = convo
        .subagents
        .iter()
        .map(|sub| (sub.id.as_str(), sub))
        .collect();

    let mut items: Vec<Item> = Vec::new();
    for step in &convo.steps {
        let ts = step
            .metadata
            .created_at
            .map(|dt| dt.to_rfc3339())
            .unwrap_or_default();
        let turn_id = format!("step-{}", step.idx);

        match &step.body {
            StepBody::UserInput { text } => {
                items.push(Item::Turn(Turn {
                    id: turn_id,
                    parent_id: None,
                    group_id: None,
                    role: Role::User,
                    timestamp: ts,
                    text: text.clone(),
                    thinking: None,
                    thinking_signature: None,
                    tool_uses: Vec::new(),
                    model: None,
                    provider: None,
                    stop_reason: None,
                    token_usage: None,
                    attributed_token_usage: None,
                    environment: None,
                    delegations: Vec::new(),
                    file_mutations: Vec::new(),
                }));
            }
            StepBody::SystemMessage { text, .. } => {
                items.push(Item::Turn(Turn {
                    id: turn_id,
                    parent_id: None,
                    group_id: None,
                    role: Role::System,
                    timestamp: ts,
                    text: text.clone(),
                    thinking: None,
                    thinking_signature: None,
                    tool_uses: Vec::new(),
                    model: None,
                    provider: None,
                    stop_reason: None,
                    token_usage: None,
                    attributed_token_usage: None,
                    environment: None,
                    delegations: Vec::new(),
                    file_mutations: Vec::new(),
                }));
            }
            StepBody::PlannerResponse {
                response,
                thinking,
                tool_calls,
            } => {
                let model = model_by_step
                    .get(&step.idx)
                    .cloned()
                    .or_else(|| {
                        step.metadata
                            .generator_model
                            .and_then(|e| model_by_enum.get(&e).cloned())
                    })
                    .or_else(|| {
                        step.metadata
                            .model_usage
                            .as_ref()
                            .and_then(|u| u.model)
                            .and_then(|e| model_by_enum.get(&e).cloned())
                    });

                let token_usage = step
                    .metadata
                    .model_usage
                    .as_ref()
                    .and_then(convert_model_usage);

                let mut tool_uses = Vec::with_capacity(tool_calls.len());
                let mut file_mutations = Vec::new();
                let mut delegations = Vec::new();

                for call in tool_calls {
                    let input: Value = if call.arguments_json.trim().is_empty() {
                        Value::Object(serde_json::Map::new())
                    } else {
                        serde_json::from_str(&call.arguments_json)
                            .unwrap_or_else(|_| Value::String(call.arguments_json.clone()))
                    };
                    let category = tool_category(&call.name);
                    let result_step = tool_steps_by_call_id.get(call.id.as_str()).copied();

                    let (tool_result, typed_result) = match result_step {
                        Some(rs) => extract_tool_result(rs),
                        None => (None, None),
                    };

                    if let Some(TypedToolResult::FileEdit(fe)) = typed_result {
                        file_mutations.push(file_edit_to_mutation(fe, &call.id));
                    }

                    if category == Some(ToolCategory::Delegation)
                        || matches!(typed_result, Some(TypedToolResult::InvokeSubagent(_)))
                    {
                        let (agent_id, prompt) = match typed_result {
                            Some(TypedToolResult::InvokeSubagent(inv)) => {
                                let aid = if inv.child_conversation_id.is_empty() {
                                    call.id.clone()
                                } else {
                                    inv.child_conversation_id.clone()
                                };
                                let p = inv
                                    .prompt
                                    .clone()
                                    .or_else(|| extract_prompt_arg(&input))
                                    .unwrap_or_default();
                                (aid, p)
                            }
                            _ => (
                                call.id.clone(),
                                extract_prompt_arg(&input).unwrap_or_default(),
                            ),
                        };

                        let child_turns = subagents_by_id
                            .get(agent_id.as_str())
                            .map(|child| to_view(child).turns().cloned().collect())
                            .unwrap_or_default();

                        delegations.push(DelegatedWork {
                            agent_id,
                            prompt,
                            turns: child_turns,
                            result: tool_result.as_ref().map(|r| r.content.clone()),
                        });
                    }

                    tool_uses.push(ToolInvocation {
                        id: call.id.clone(),
                        name: call.name.clone(),
                        input,
                        result: tool_result,
                        category,
                    });
                }

                items.push(Item::Turn(Turn {
                    id: turn_id,
                    parent_id: None,
                    group_id: None,
                    role: Role::Assistant,
                    timestamp: ts,
                    text: response.clone(),
                    thinking: thinking.clone(),
                    // Dropped in 0.1 (documented known loss).
                    thinking_signature: None,
                    tool_uses,
                    model,
                    provider: None,
                    stop_reason: None,
                    token_usage,
                    attributed_token_usage: None,
                    environment: None,
                    delegations,
                    file_mutations,
                }));
            }
            StepBody::Checkpoint(cp) => {
                let mut data = HashMap::new();
                data.insert(
                    CHECKPOINT_SUMMARY_KEY.to_string(),
                    Value::String(cp.session_summary.clone()),
                );
                items.push(Item::Event(ConversationEvent {
                    id: turn_id,
                    timestamp: ts,
                    parent_id: None,
                    event_type: step_event_type(step_type::CHECKPOINT),
                    data,
                }));
            }
            StepBody::Unknown { step_type } => {
                items.push(Item::Event(ConversationEvent {
                    id: turn_id,
                    timestamp: ts,
                    parent_id: None,
                    event_type: step_event_type(*step_type),
                    data: HashMap::new(),
                }));
            }
            StepBody::Undecodable { step_type, error } => {
                let mut data = HashMap::new();
                data.insert(DECODE_ERROR_KEY.to_string(), Value::String(error.clone()));
                items.push(Item::Event(ConversationEvent {
                    id: turn_id,
                    timestamp: ts,
                    parent_id: None,
                    event_type: step_event_type(*step_type),
                    data,
                }));
            }
            // Joined onto the originating planner turn by call id.
            StepBody::Tool { .. } => {}
        }
    }

    let mut prev: Option<String> = None;
    for item in &mut items {
        let (id, parent_id) = match item {
            Item::Turn(t) => (&t.id, &mut t.parent_id),
            Item::Event(e) => (&e.id, &mut e.parent_id),
        };
        *parent_id = prev.replace(id.clone());
    }

    let turns: Vec<&Turn> = items
        .iter()
        .filter_map(|item| match item {
            Item::Turn(t) => Some(t),
            Item::Event(_) => None,
        })
        .collect();
    let total_usage = sum_usage(&turns);
    let files_changed = extract_files_changed(&turns);
    let base = convo.working_dir().map(|wd| SessionBase {
        working_dir: Some(wd),
        vcs_revision: None,
        vcs_branch: None,
        vcs_remote: None,
    });

    ConversationView {
        id: convo.id.clone(),
        started_at: convo.started_at(),
        last_activity: convo.last_activity(),
        items,
        total_usage,
        provider_id: Some(PROVIDER_ID.to_string()),
        files_changed,
        session_ids: vec![convo.id.clone()],
        base,
        producer: Some(ProducerInfo {
            name: PRODUCER_NAME.to_string(),
            version: None,
        }),
    }
}

fn extract_tool_result(step: &Step) -> (Option<ToolResult>, Option<&TypedToolResult>) {
    let is_error = step.status == step_status::ERROR;
    let StepBody::Tool { result, .. } = &step.body else {
        return (None, None);
    };
    let typed = result.as_ref().and_then(|r| r.typed.as_ref());
    let text = result.as_ref().and_then(|r| r.text.as_deref());

    let tool_result = if is_error {
        let content = text
            .filter(|s| !s.is_empty())
            .or(step.error_details.as_deref())
            .unwrap_or("")
            .to_string();
        Some(ToolResult {
            content,
            is_error: true,
        })
    } else {
        text.map(|t| ToolResult {
            content: t.to_string(),
            is_error: false,
        })
    };

    (tool_result, typed)
}

fn extract_prompt_arg(input: &Value) -> Option<String> {
    input
        .get("Prompt")
        .or_else(|| input.get("prompt"))
        .and_then(|v| v.as_str())
        .map(String::from)
}

fn convert_model_usage(u: &ModelUsage) -> Option<TokenUsage> {
    if u.is_empty() {
        return None;
    }
    let input_tokens = u.input_tokens.map(|n| n as u32);
    let output_tokens = u.output_tokens.map(|n| n as u32);
    let cache_read_tokens = u.cache_read_tokens.filter(|&n| n > 0).map(|n| n as u32);
    let cache_write_tokens = u.cache_write_tokens.filter(|&n| n > 0).map(|n| n as u32);
    let mut breakdowns: BTreeMap<String, BTreeMap<String, u32>> = BTreeMap::new();
    if let Some(thinking) = u.thinking_output_tokens.filter(|&n| n > 0) {
        let mut inner = BTreeMap::new();
        inner.insert("reasoning".to_string(), thinking as u32);
        breakdowns.insert("output".to_string(), inner);
    }

    if input_tokens.is_none()
        && output_tokens.is_none()
        && cache_read_tokens.is_none()
        && cache_write_tokens.is_none()
        && breakdowns.is_empty()
    {
        return None;
    }

    Some(TokenUsage {
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_write_tokens,
        breakdowns,
    })
}

fn sum_usage(turns: &[&Turn]) -> Option<TokenUsage> {
    let mut total = TokenUsage::default();
    let mut any = false;
    for turn in turns {
        if let Some(u) = &turn.token_usage {
            any = true;
            add_usage(&mut total, u);
        }
        for sub_u in turn
            .delegations
            .iter()
            .flat_map(|d| d.turns.iter())
            .filter_map(|t| t.token_usage.as_ref())
        {
            any = true;
            add_usage(&mut total, sub_u);
        }
    }
    if any { Some(total) } else { None }
}

fn add_usage(total: &mut TokenUsage, u: &TokenUsage) {
    let sum = |a: Option<u32>, b: Option<u32>| match (a, b) {
        (None, None) => None,
        (x, y) => Some(x.unwrap_or(0) + y.unwrap_or(0)),
    };
    total.input_tokens = sum(total.input_tokens, u.input_tokens);
    total.output_tokens = sum(total.output_tokens, u.output_tokens);
    total.cache_read_tokens = sum(total.cache_read_tokens, u.cache_read_tokens);
    total.cache_write_tokens = sum(total.cache_write_tokens, u.cache_write_tokens);
    for (class, inner) in &u.breakdowns {
        let target = total.breakdowns.entry(class.clone()).or_default();
        for (sub, n) in inner {
            *target.entry(sub.clone()).or_insert(0) += n;
        }
    }
}

fn file_edit_to_mutation(fe: &FileEditResult, tool_id: &str) -> FileMutation {
    let operation = match fe.kind {
        file_edit_kind::CREATE => "add",
        file_edit_kind::OVERWRITE | file_edit_kind::MODIFY => "update",
        _ => "update",
    };
    let raw_diff = build_unified_diff(&fe.path, fe.kind, &fe.lines);
    FileMutation {
        path: fe.path.clone(),
        tool_id: Some(tool_id.to_string()),
        operation: Some(operation.to_string()),
        raw_diff: if raw_diff.is_empty() {
            None
        } else {
            Some(raw_diff)
        },
        before: None,
        after: None,
        rename_to: None,
    }
}

/// Build a standard 3-line-context unified diff from Antigravity's tagged `FileEdit` lines.
pub fn build_unified_diff(path: &str, kind: u64, lines: &[DiffLine]) -> String {
    if lines.is_empty() {
        return String::new();
    }
    const CONTEXT: usize = 3;

    // Pure create: emit a single hunk adding all lines.
    if kind == file_edit_kind::CREATE && lines.iter().all(|l| l.tag == diff_line_tag::ADDED) {
        let mut out = format!(
            "--- /dev/null\n+++ b/{path}\n@@ -0,0 +1,{} @@\n",
            lines.len()
        );
        for line in lines {
            out.push('+');
            out.push_str(&line.text);
            out.push('\n');
        }
        return out;
    }

    // Track 1-based old/new line numbers for every index in `lines`.
    let mut old_ln = 1usize;
    let mut new_ln = 1usize;
    let mut positions = Vec::with_capacity(lines.len());
    let mut changed = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        positions.push((old_ln, new_ln));
        match line.tag {
            diff_line_tag::ADDED => {
                changed.push(i);
                new_ln += 1;
            }
            diff_line_tag::REMOVED => {
                changed.push(i);
                old_ln += 1;
            }
            _ => {
                old_ln += 1;
                new_ln += 1;
            }
        }
    }

    if changed.is_empty() {
        return String::new();
    }

    // Group changed indices into overlapping [start..end] hunk ranges with 3 lines of context.
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for idx in changed {
        let start = idx.saturating_sub(CONTEXT);
        let end = (idx + CONTEXT + 1).min(lines.len());
        if let Some(last) = ranges.last_mut()
            && start <= last.1
        {
            last.1 = last.1.max(end);
        } else {
            ranges.push((start, end));
        }
    }

    let mut out = format!("--- a/{path}\n+++ b/{path}\n");
    for (start, end) in ranges {
        let (old_start, new_start) = positions[start];
        let mut old_count = 0usize;
        let mut new_count = 0usize;
        let mut body = String::new();
        for line in &lines[start..end] {
            match line.tag {
                diff_line_tag::ADDED => {
                    new_count += 1;
                    body.push('+');
                    body.push_str(&line.text);
                    body.push('\n');
                }
                diff_line_tag::REMOVED => {
                    old_count += 1;
                    body.push('-');
                    body.push_str(&line.text);
                    body.push('\n');
                }
                _ => {
                    old_count += 1;
                    new_count += 1;
                    body.push(' ');
                    body.push_str(&line.text);
                    body.push('\n');
                }
            }
        }
        let header_old_start = if old_count == 0 {
            old_start.saturating_sub(1)
        } else {
            old_start
        };
        let header_new_start = if new_count == 0 {
            new_start.saturating_sub(1)
        } else {
            new_start
        };
        out.push_str(&format!(
            "@@ -{header_old_start},{old_count} +{header_new_start},{new_count} @@\n"
        ));
        out.push_str(&body);
    }
    out
}

fn extract_files_changed(turns: &[&Turn]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut visit = |turn: &Turn| {
        for fm in &turn.file_mutations {
            if !fm.path.is_empty() && seen.insert(fm.path.clone()) {
                out.push(fm.path.clone());
            }
        }
        for tu in &turn.tool_uses {
            if tu.category == Some(ToolCategory::FileWrite)
                && let Some(p) = file_path_from_args(&tu.input)
                && seen.insert(p.clone())
            {
                out.push(p);
            }
        }
    };
    for turn in turns {
        visit(turn);
        for d in &turn.delegations {
            for sub in &d.turns {
                visit(sub);
            }
        }
    }
    out
}

fn file_path_from_args(args: &Value) -> Option<String> {
    for key in ["Path", "path", "file_path", "absolute_path"] {
        if let Some(s) = args.get(key).and_then(|v| v.as_str())
            && !s.is_empty()
        {
            return Some(s.to_string());
        }
    }
    None
}

// ── Manager facade ───────────────────────────────────────────────────

/// High-level manager for reading Antigravity CLI conversations and converting
/// them into [`ConversationView`]s.
#[derive(Debug, Clone, Default)]
pub struct AntigravityConvo {
    io: ConvoIO,
}

impl AntigravityConvo {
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

    pub fn exists(&self) -> bool {
        self.io.exists()
    }

    pub fn list_sessions(&self) -> crate::Result<Vec<SessionMetadata>> {
        self.io.list_sessions()
    }

    pub fn read_session(&self, session_id: &str) -> crate::Result<Conversation> {
        self.io.read_session(session_id)
    }

    pub fn most_recent_session(&self) -> crate::Result<Option<Conversation>> {
        let sessions = self.io.list_sessions()?;
        match sessions.first() {
            Some(m) => Ok(Some(self.io.read_session_db(&m.db_path)?)),
            None => Ok(None),
        }
    }

    pub fn read_all_sessions(&self) -> crate::Result<Vec<Conversation>> {
        let sessions = self.io.list_sessions()?;
        let mut out = Vec::with_capacity(sessions.len());
        for m in sessions {
            match self.io.read_session_db(&m.db_path) {
                Ok(c) => out.push(c),
                Err(e) => eprintln!("Warning: failed to read {}: {}", m.db_path.display(), e),
            }
        }
        Ok(out)
    }
}

impl ConversationProvider for AntigravityConvo {
    fn list_conversations(&self, project: &str) -> toolpath_convo::Result<Vec<String>> {
        let metas = self.list_sessions()?;
        Ok(metas
            .into_iter()
            .filter(|m| project.is_empty() || m.working_dir.as_deref() == Some(project))
            .map(|m| m.id)
            .collect())
    }

    fn load_conversation(
        &self,
        _project: &str,
        conversation_id: &str,
    ) -> toolpath_convo::Result<ConversationView> {
        let convo = self.read_session(conversation_id)?;
        Ok(to_view(&convo))
    }

    fn load_metadata(
        &self,
        _project: &str,
        conversation_id: &str,
    ) -> toolpath_convo::Result<ConversationMeta> {
        let path = self.resolver().find_db_file(conversation_id)?;
        let m = self.io.read_metadata(&path)?;
        Ok(to_convo_meta(m))
    }

    fn list_metadata(&self, project: &str) -> toolpath_convo::Result<Vec<ConversationMeta>> {
        let metas = self.list_sessions()?;
        Ok(metas
            .into_iter()
            .filter(|m| project.is_empty() || m.working_dir.as_deref() == Some(project))
            .map(to_convo_meta)
            .collect())
    }
}

fn to_convo_meta(m: SessionMetadata) -> ConversationMeta {
    ConversationMeta {
        id: m.id,
        started_at: m.started_at,
        last_activity: m.last_activity,
        message_count: m.step_count,
        file_path: Some(m.db_path),
        predecessor: None,
        successor: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{CheckpointBody, StepMetadata};

    fn step(idx: i64, step_type: i64, body: StepBody) -> Step {
        Step {
            idx,
            step_type,
            status: step_status::DONE,
            metadata: StepMetadata::default(),
            error_details: None,
            body,
        }
    }

    fn planner(text: &str) -> StepBody {
        StepBody::PlannerResponse {
            response: text.into(),
            thinking: None,
            tool_calls: Vec::new(),
        }
    }

    fn conversation(steps: Vec<Step>) -> Conversation {
        Conversation {
            id: "c".into(),
            steps,
            ..Default::default()
        }
    }

    #[test]
    fn checkpoint_becomes_event_in_place_and_chained() {
        let convo = conversation(vec![
            step(
                0,
                step_type::USER_INPUT,
                StepBody::UserInput { text: "a".into() },
            ),
            step(1, step_type::PLANNER_RESPONSE, planner("b")),
            step(
                2,
                step_type::CHECKPOINT,
                StepBody::Checkpoint(CheckpointBody {
                    session_summary: "<summary>s</summary>".into(),
                    included_step_index_end: Some(2),
                    captured_user_requests: vec!["a".into()],
                    render_latest_checkpoint: true,
                    ..Default::default()
                }),
            ),
            step(
                3,
                step_type::USER_INPUT,
                StepBody::UserInput { text: "c".into() },
            ),
            step(4, step_type::PLANNER_RESPONSE, planner("d")),
        ]);
        let view = to_view(&convo);

        let ids: Vec<&str> = view
            .items
            .iter()
            .map(|item| match item {
                Item::Turn(t) => t.id.as_str(),
                Item::Event(e) => e.id.as_str(),
            })
            .collect();
        assert_eq!(ids, ["step-0", "step-1", "step-2", "step-3", "step-4"]);

        let Item::Event(event) = &view.items[2] else {
            panic!("item 2 must be the checkpoint event");
        };
        assert_eq!(event.event_type, CHECKPOINT_EVENT_TYPE);
        assert_eq!(event.parent_id.as_deref(), Some("step-1"));
        assert_eq!(event.data.len(), 1);
        assert_eq!(
            event.data[CHECKPOINT_SUMMARY_KEY],
            Value::String("<summary>s</summary>".into())
        );
        let Item::Turn(after) = &view.items[3] else {
            panic!("item 3 must be a turn");
        };
        assert_eq!(after.parent_id.as_deref(), Some("step-2"));
        assert_eq!(view.turns().count(), 4);
    }

    #[test]
    fn undecoded_step_types_become_named_events_without_data() {
        let convo = conversation(vec![
            step(
                0,
                step_type::USER_INPUT,
                StepBody::UserInput { text: "a".into() },
            ),
            step(1, 33, StepBody::Unknown { step_type: 33 }),
            step(2, 999, StepBody::Unknown { step_type: 999 }),
            step(3, step_type::PLANNER_RESPONSE, planner("b")),
        ]);
        let view = to_view(&convo);
        let events: Vec<_> = view.events().collect();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].event_type, "step.search_web");
        assert_eq!(events[0].parent_id.as_deref(), Some("step-0"));
        assert!(events[0].data.is_empty());
        assert_eq!(events[1].event_type, "step.type_999");
        assert_eq!(events[1].parent_id.as_deref(), Some("step-1"));
        assert!(events[1].data.is_empty());
        let last = view.turns().last().unwrap();
        assert_eq!(last.parent_id.as_deref(), Some("step-2"));
    }

    #[test]
    fn undecodable_step_is_told_apart_from_an_undecoded_type_by_its_data() {
        let convo = conversation(vec![
            step(17, 17, StepBody::Unknown { step_type: 17 }),
            step(
                18,
                step_type::TOOL,
                StepBody::Undecodable {
                    step_type: step_type::TOOL,
                    error: "malformed protobuf: truncated or invalid varint".into(),
                },
            ),
        ]);
        let view = to_view(&convo);
        let events: Vec<_> = view.events().collect();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].event_type, "step.error_message");
        assert!(events[0].data.is_empty());
        assert_eq!(events[1].event_type, "step.generic");
        assert_eq!(events[1].data.len(), 1);
        assert_eq!(
            events[1].data[DECODE_ERROR_KEY],
            Value::String("malformed protobuf: truncated or invalid varint".into())
        );
    }

    #[test]
    fn checkpoint_event_type_is_the_step_type_name() {
        assert_eq!(
            step_event_type(step_type::CHECKPOINT),
            CHECKPOINT_EVENT_TYPE
        );
    }

    #[test]
    fn file_edit_overwrite_is_an_update() {
        let fe = FileEditResult {
            kind: file_edit_kind::OVERWRITE,
            path: "/w/a.txt".into(),
            lines: vec![
                DiffLine {
                    text: "old".into(),
                    tag: diff_line_tag::REMOVED,
                },
                DiffLine {
                    text: "new".into(),
                    tag: diff_line_tag::ADDED,
                },
            ],
        };
        let m = file_edit_to_mutation(&fe, "call_1");
        assert_eq!(m.operation.as_deref(), Some("update"));
        assert!(m.raw_diff.unwrap().contains("-old\n+new\n"));
    }

    #[test]
    fn tool_category_and_native_name_round_trip() {
        for (cat, input) in [
            (ToolCategory::Shell, serde_json::json!({})),
            (ToolCategory::FileRead, serde_json::json!({})),
            (ToolCategory::FileWrite, serde_json::json!({"Content": "x"})),
            (ToolCategory::FileWrite, serde_json::json!({"Target": "a"})),
            (ToolCategory::FileSearch, serde_json::json!({"query": "x"})),
            (ToolCategory::FileSearch, serde_json::json!({})),
            (
                ToolCategory::Network,
                serde_json::json!({"url": "https://a"}),
            ),
            (ToolCategory::Network, serde_json::json!({})),
            (ToolCategory::Delegation, serde_json::json!({})),
        ] {
            let name = native_name(cat, &input);
            assert_eq!(tool_category(name), Some(cat), "for {name}");
        }
        assert_eq!(tool_category("update_steps"), None);
        assert_eq!(tool_category("mcp_clax_publish"), None);
    }

    #[test]
    fn unified_diff_from_file_edit_create_and_modify() {
        let created = build_unified_diff(
            "/tmp/a.rs",
            file_edit_kind::CREATE,
            &[
                DiffLine {
                    text: "fn main() {}".into(),
                    tag: diff_line_tag::ADDED,
                },
                DiffLine {
                    text: "// ok".into(),
                    tag: diff_line_tag::ADDED,
                },
            ],
        );
        assert!(created.contains("--- /dev/null"));
        assert!(created.contains("+++ b//tmp/a.rs"));
        assert!(created.contains("+fn main() {}"));

        let modified = build_unified_diff(
            "/tmp/a.rs",
            file_edit_kind::MODIFY,
            &[
                DiffLine {
                    text: "l1".into(),
                    tag: diff_line_tag::UNCHANGED,
                },
                DiffLine {
                    text: "l2".into(),
                    tag: diff_line_tag::UNCHANGED,
                },
                DiffLine {
                    text: "old".into(),
                    tag: diff_line_tag::REMOVED,
                },
                DiffLine {
                    text: "new".into(),
                    tag: diff_line_tag::ADDED,
                },
                DiffLine {
                    text: "l4".into(),
                    tag: diff_line_tag::UNCHANGED,
                },
            ],
        );
        assert!(modified.contains("--- a//tmp/a.rs"));
        assert!(modified.contains("-old\n+new\n"));
    }
}
