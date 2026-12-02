//! Project a [`ConversationView`] into an Antigravity CLI [`Conversation`] and
//! serialize it into `agy`-compatible SQLite conversation databases.
//!
//! Follows the write contract verified on `agy` 1.5.18 / 1.5.19
//! (see `docs/agents/formats/antigravity.md`):
//! - All seven tables created with verbatim DDL + `PRAGMA user_version = 1`.
//! - `trajectory_meta.cascade_id` equals the `.db` filename stem.
//! - `steps.step_type` and `steps.metadata` mirror payload fields 1 and 5.
//! - A [`CHECKPOINT_EVENT_TYPE`] event is written as a checkpoint step (type 23);
//!   no other event is written.
//! - Sub-agent delegations with turns are projected as child [`Conversation`]s
//!   with `parent_conversation_id`, `root_conversation_id`, and `nesting_depth`,
//!   written alongside the parent by [`write_conversation_tree`].
//! - [`write_conversation_db`] never overwrites an existing database file.

use crate::error::{AntigravityError, Result};
use crate::proto;
use crate::provider::{CHECKPOINT_EVENT_TYPE, CHECKPOINT_SUMMARY_KEY, native_name, tool_category};
use crate::types::{
    CheckpointBody, Conversation, DEFAULT_PROJECT_ID, DEFAULT_TRAJECTORY_SOURCE,
    DEFAULT_TRAJECTORY_TYPE, DiffLine, FileEditResult, GenMetadata, InvokeSubagentResult,
    ModelUsage, Step, StepBody, StepMetadata, ToolCall, ToolStepResult, TrajectoryMetadata,
    TypedToolResult, diff_line_tag, file_edit_kind, step_source, step_status, step_type,
    to_file_uri, type_url,
};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, params};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use toolpath_convo::{
    ConversationEvent, ConversationProjector, ConversationView, DelegatedWork, FileMutation, Item,
    Role, TokenUsage, ToolCategory, Turn,
};

/// Verbatim seven-table DDL created by `agy` 1.5.18 / 1.5.19.
pub const SCHEMA_SQL: &str = r#"
CREATE TABLE `trajectory_meta` (`trajectory_id` text,`cascade_id` text,`trajectory_type` integer,`source` integer,PRIMARY KEY (`trajectory_id`));
CREATE TABLE `steps` (`idx` integer,`step_type` integer NOT NULL DEFAULT 0,`status` integer NOT NULL DEFAULT 0,`has_subtrajectory` numeric NOT NULL DEFAULT false,`metadata` blob,`error_details` blob,`permissions` blob,`task_details` blob,`render_info` blob,`step_payload` blob,`step_format` integer NOT NULL DEFAULT 0,PRIMARY KEY (`idx`));
CREATE INDEX `idx_steps_status` ON `steps`(`status`);
CREATE INDEX `idx_steps_step_type` ON `steps`(`step_type`);
CREATE TABLE `gen_metadata` (`idx` integer,`data` blob,`size` integer NOT NULL DEFAULT 0,PRIMARY KEY (`idx`));
CREATE TABLE `executor_metadata` (`idx` integer,`data` blob,PRIMARY KEY (`idx`));
CREATE TABLE `parent_references` (`idx` integer,`data` blob,PRIMARY KEY (`idx`));
CREATE TABLE `trajectory_metadata_blob` (`id` text DEFAULT "main",`data` blob,PRIMARY KEY (`id`));
CREATE TABLE `battle_mode_infos` (`idx` integer,`data` blob,PRIMARY KEY (`idx`));
PRAGMA user_version = 1;
"#;

#[derive(Clone, Copy)]
enum Entry<'a> {
    Turn(&'a Turn),
    Event(&'a ConversationEvent),
}

/// Projects a [`ConversationView`] into a native Antigravity [`Conversation`]
/// (including any folded child sub-agent conversations).
#[derive(Debug, Clone, Default)]
pub struct AntigravityProjector {
    /// Override working directory baked into `trajectory_metadata_blob`.
    pub working_dir: Option<String>,
    /// When true, assign fresh UUIDs to projected sub-agent child databases
    /// instead of reusing `DelegatedWork.agent_id` (used when writing into the
    /// real `~/.gemini/antigravity-cli/conversations/` store so no existing
    /// child database is ever collided with).
    pub fresh_subagent_ids: bool,
}

impl AntigravityProjector {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_working_dir(mut self, dir: impl Into<String>) -> Self {
        self.working_dir = Some(dir.into());
        self
    }

    pub fn with_fresh_subagent_ids(mut self, fresh: bool) -> Self {
        self.fresh_subagent_ids = fresh;
        self
    }

    #[allow(clippy::too_many_arguments)]
    fn project_turns(
        &self,
        convo_id: String,
        root_id: String,
        parent_id: Option<String>,
        nesting_depth: u32,
        working_dir: Option<String>,
        started_at: Option<DateTime<Utc>>,
        entries: &[Entry<'_>],
    ) -> Conversation {
        let mut steps: Vec<Step> = Vec::new();
        let mut gen_metadata: Vec<GenMetadata> = Vec::new();
        let mut subagents: Vec<Conversation> = Vec::new();

        let workspace_uris = working_dir
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|wd| vec![to_file_uri(wd)])
            .unwrap_or_default();

        let first_ts = started_at
            .or_else(|| {
                entries.iter().find_map(|e| match e {
                    Entry::Turn(t) => parse_ts(&t.timestamp),
                    Entry::Event(ev) => parse_ts(&ev.timestamp),
                })
            })
            .or_else(|| Some(Utc::now()));

        for entry in entries {
            let turn = match entry {
                Entry::Turn(turn) => *turn,
                Entry::Event(event) => {
                    let ts = parse_ts(&event.timestamp).or(first_ts);
                    if let Some(step) = checkpoint_step(event, &steps, ts) {
                        steps.push(step);
                    }
                    continue;
                }
            };
            let ts = parse_ts(&turn.timestamp).or(first_ts);
            match &turn.role {
                Role::User => {
                    let idx = steps.len() as i64;
                    steps.push(Step {
                        idx,
                        step_type: step_type::USER_INPUT,
                        status: step_status::DONE,
                        metadata: StepMetadata {
                            created_at: ts,
                            source: Some(step_source::USER),
                            tool_call: None,
                            model_usage: None,
                            generator_model: None,
                        },
                        error_details: None,
                        body: StepBody::UserInput {
                            text: turn.text.clone(),
                        },
                    });
                }
                Role::System => {
                    let idx = steps.len() as i64;
                    steps.push(Step {
                        idx,
                        step_type: step_type::SYSTEM_MESSAGE,
                        status: step_status::DONE,
                        metadata: StepMetadata {
                            created_at: ts,
                            source: Some(step_source::SYSTEM),
                            tool_call: None,
                            model_usage: None,
                            generator_model: None,
                        },
                        error_details: None,
                        body: StepBody::SystemMessage {
                            text: turn.text.clone(),
                            message_kind: None,
                        },
                    });
                }
                Role::Assistant | Role::Other(_) => {
                    let mut mutations_by_tool: HashMap<&str, &FileMutation> = HashMap::new();
                    for fm in &turn.file_mutations {
                        if let Some(tid) = fm.tool_id.as_deref() {
                            mutations_by_tool.insert(tid, fm);
                        }
                    }

                    // Pair delegations with delegation-category tool calls (or synthesize calls).
                    let mut used_delegations: Vec<bool> = vec![false; turn.delegations.len()];
                    let mut planned_calls: Vec<ToolCall> = Vec::new();
                    let mut pending_tool_steps: Vec<Step> = Vec::new();

                    for tu in &turn.tool_uses {
                        let mapped_name = remap_tool_name(&tu.name, tu.category, &tu.input);
                        let args_json = match &tu.input {
                            Value::String(s) => s.clone(),
                            Value::Null => "{}".to_string(),
                            v => serde_json::to_string(v).unwrap_or_else(|_| "{}".to_string()),
                        };
                        let call = ToolCall {
                            id: tu.id.clone(),
                            name: mapped_name.clone(),
                            arguments_json: args_json.clone(),
                        };
                        planned_calls.push(call.clone());

                        // Match a delegation if this is a delegation call.
                        let matched_delegation = if tu.category == Some(ToolCategory::Delegation)
                            || mapped_name == "invoke_subagent"
                        {
                            find_matching_delegation(
                                &turn.delegations,
                                &mut used_delegations,
                                &tu.id,
                            )
                        } else {
                            None
                        };

                        let matched_mutation = mutations_by_tool.get(tu.id.as_str()).copied();

                        if tu.result.is_some()
                            || matched_mutation.is_some()
                            || matched_delegation.is_some()
                        {
                            let mut typed = None;
                            if let Some(fm) = matched_mutation
                                && let Some(fe) = mutation_to_file_edit(fm, working_dir.as_deref())
                            {
                                typed = Some(TypedToolResult::FileEdit(fe));
                            } else if let Some(d) = matched_delegation {
                                let child_id = self.child_id_for(d);
                                typed =
                                    Some(TypedToolResult::InvokeSubagent(InvokeSubagentResult {
                                        agent_type: Some("subagent".to_string()),
                                        role: None,
                                        prompt: if d.prompt.is_empty() {
                                            None
                                        } else {
                                            Some(d.prompt.clone())
                                        },
                                        child_conversation_id: child_id.clone(),
                                    }));
                                if !d.turns.is_empty() {
                                    let child = self.project_turns(
                                        child_id,
                                        root_id.clone(),
                                        Some(convo_id.clone()),
                                        nesting_depth + 1,
                                        working_dir.clone(),
                                        ts,
                                        &turn_entries(&d.turns),
                                    );
                                    subagents.push(child);
                                }
                            }

                            let (status, result_text, error_details) = match &tu.result {
                                Some(r) if r.is_error => {
                                    (step_status::ERROR, None, Some(r.content.clone()))
                                }
                                Some(r) => (step_status::DONE, Some(r.content.clone()), None),
                                None => {
                                    let text = matched_delegation.and_then(|d| d.result.clone());
                                    (step_status::DONE, text, None)
                                }
                            };

                            let result = if result_text.is_some() || typed.is_some() {
                                Some(ToolStepResult {
                                    text: result_text,
                                    typed,
                                })
                            } else {
                                None
                            };

                            pending_tool_steps.push(Step {
                                idx: 0, // assigned below
                                step_type: step_type::TOOL,
                                status,
                                metadata: StepMetadata {
                                    created_at: ts,
                                    source: Some(step_source::MODEL),
                                    tool_call: Some(call),
                                    model_usage: None,
                                    generator_model: None,
                                },
                                error_details,
                                body: StepBody::Tool {
                                    args: json_to_kv_args(&tu.input),
                                    result,
                                },
                            });
                        }
                    }

                    // Synthesize `invoke_subagent` calls for any delegations that had no
                    // matching ToolInvocation on the turn (e.g. from harnesses that record
                    // delegations separately from tool_uses).
                    for (i, d) in turn.delegations.iter().enumerate() {
                        if used_delegations[i] {
                            continue;
                        }
                        let child_id = self.child_id_for(d);
                        let call_id = format!("call_subagent_{}", i + 1);
                        let args_val = serde_json::json!({
                            "Prompt": d.prompt,
                        });
                        let args_json =
                            serde_json::to_string(&args_val).unwrap_or_else(|_| "{}".into());
                        let call = ToolCall {
                            id: call_id,
                            name: "invoke_subagent".to_string(),
                            arguments_json: args_json,
                        };
                        planned_calls.push(call.clone());

                        let typed = TypedToolResult::InvokeSubagent(InvokeSubagentResult {
                            agent_type: Some("subagent".to_string()),
                            role: None,
                            prompt: if d.prompt.is_empty() {
                                None
                            } else {
                                Some(d.prompt.clone())
                            },
                            child_conversation_id: child_id.clone(),
                        });
                        if !d.turns.is_empty() {
                            let child = self.project_turns(
                                child_id,
                                root_id.clone(),
                                Some(convo_id.clone()),
                                nesting_depth + 1,
                                working_dir.clone(),
                                ts,
                                &turn_entries(&d.turns),
                            );
                            subagents.push(child);
                        }
                        pending_tool_steps.push(Step {
                            idx: 0,
                            step_type: step_type::TOOL,
                            status: step_status::DONE,
                            metadata: StepMetadata {
                                created_at: ts,
                                source: Some(step_source::MODEL),
                                tool_call: Some(call),
                                model_usage: None,
                                generator_model: None,
                            },
                            error_details: None,
                            body: StepBody::Tool {
                                args: json_to_kv_args(&args_val),
                                result: Some(ToolStepResult {
                                    text: d.result.clone(),
                                    typed: Some(typed),
                                }),
                            },
                        });
                    }

                    let planner_idx = steps.len() as i64;
                    let model_usage = turn.token_usage.as_ref().and_then(token_usage_to_native);

                    steps.push(Step {
                        idx: planner_idx,
                        step_type: step_type::PLANNER_RESPONSE,
                        status: step_status::DONE,
                        metadata: StepMetadata {
                            created_at: ts,
                            source: Some(step_source::MODEL),
                            tool_call: None,
                            model_usage: model_usage.clone(),
                            generator_model: None,
                        },
                        error_details: None,
                        body: StepBody::PlannerResponse {
                            response: turn.text.clone(),
                            thinking: turn.thinking.clone().filter(|s| !s.is_empty()),
                            tool_calls: planned_calls,
                        },
                    });

                    // Emit one `gen_metadata` row when model or usage is present,
                    // linking it to `planner_idx` via field 2 so `Turn.model` round-trips
                    // without shipping a closed model-enum table.
                    if turn.model.is_some() || model_usage.is_some() {
                        let gm_idx = gen_metadata.len() as i64;
                        gen_metadata.push(GenMetadata {
                            idx: gm_idx,
                            step_indices: vec![planner_idx as u64],
                            model_enum: None,
                            model_id: turn.model.clone(),
                            model_display_name: turn.model.clone(),
                            usage: model_usage,
                        });
                    }

                    for mut ts_step in pending_tool_steps {
                        ts_step.idx = steps.len() as i64;
                        steps.push(ts_step);
                    }
                }
            }
        }

        Conversation {
            id: convo_id,
            trajectory_id: uuid::Uuid::new_v4().to_string(),
            trajectory_type: DEFAULT_TRAJECTORY_TYPE,
            source: DEFAULT_TRAJECTORY_SOURCE,
            metadata: TrajectoryMetadata {
                workspace_uris,
                created_at: first_ts,
                parent_conversation_id: parent_id,
                root_conversation_id: Some(root_id),
                nesting_depth,
                project_id: Some(DEFAULT_PROJECT_ID.to_string()),
            },
            steps,
            gen_metadata,
            title: None,
            subagents,
            db_path: None,
        }
    }

    fn child_id_for(&self, d: &DelegatedWork) -> String {
        if self.fresh_subagent_ids || d.agent_id.is_empty() {
            uuid::Uuid::new_v4().to_string()
        } else {
            d.agent_id.clone()
        }
    }
}

impl ConversationProjector for AntigravityProjector {
    type Output = Conversation;

    fn project(&self, view: &ConversationView) -> toolpath_convo::Result<Self::Output> {
        let id = if view.id.is_empty() {
            uuid::Uuid::new_v4().to_string()
        } else {
            view.id.clone()
        };
        let working_dir = self
            .working_dir
            .clone()
            .or_else(|| view.base.as_ref().and_then(|b| b.working_dir.clone()));
        let entries: Vec<Entry<'_>> = view
            .items
            .iter()
            .map(|item| match item {
                Item::Turn(t) => Entry::Turn(t),
                Item::Event(e) => Entry::Event(e),
            })
            .collect();
        Ok(self.project_turns(
            id.clone(),
            id,
            None,
            0,
            working_dir,
            view.started_at,
            &entries,
        ))
    }
}

/// Write `convo` to a brand-new SQLite database at `db_path` (mode `0600` on Unix).
/// Refuses to overwrite an existing file so an existing Antigravity conversation
/// is never clobbered.
pub fn write_conversation_db(convo: &Conversation, db_path: &Path) -> Result<()> {
    if db_path.exists() {
        return Err(AntigravityError::DatabaseAlreadyExists(
            db_path.to_path_buf(),
        ));
    }
    write_db_inner(convo, db_path)
}

/// Write `convo` to `db_path`, replacing any existing file at that explicit output path.
/// Intended for `p export antigravity --output FILE` and tests.
pub fn write_conversation_db_overwrite(convo: &Conversation, db_path: &Path) -> Result<()> {
    if db_path.exists() {
        std::fs::remove_file(db_path)?;
    }
    write_db_inner(convo, db_path)
}

/// Write `convo` and all folded child sub-agents into `conversations_dir` as
/// `<id>.db` files (refusing to overwrite any existing file). Returns every written path.
pub fn write_conversation_tree(
    convo: &Conversation,
    conversations_dir: &Path,
) -> Result<Vec<PathBuf>> {
    std::fs::create_dir_all(conversations_dir)?;
    let mut written = Vec::new();
    write_tree_recursive(convo, conversations_dir, &mut written)?;
    Ok(written)
}

fn write_tree_recursive(
    convo: &Conversation,
    conversations_dir: &Path,
    written: &mut Vec<PathBuf>,
) -> Result<()> {
    let path = conversations_dir.join(format!("{}.db", convo.id));
    write_conversation_db(convo, &path)?;
    written.push(path);
    for child in &convo.subagents {
        write_tree_recursive(child, conversations_dir, written)?;
    }
    Ok(())
}

fn write_db_inner(convo: &Conversation, db_path: &Path) -> Result<()> {
    if let Some(parent) = db_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let conn = Connection::open(db_path)?;
    conn.execute_batch(SCHEMA_SQL)?;

    let trajectory_id = if convo.trajectory_id.is_empty() {
        uuid::Uuid::new_v4().to_string()
    } else {
        convo.trajectory_id.clone()
    };
    let ttype = if convo.trajectory_type == 0 {
        DEFAULT_TRAJECTORY_TYPE
    } else {
        convo.trajectory_type
    };
    let tsrc = if convo.source == 0 {
        DEFAULT_TRAJECTORY_SOURCE
    } else {
        convo.source
    };

    conn.execute(
        "INSERT INTO trajectory_meta (trajectory_id, cascade_id, trajectory_type, source)
         VALUES (?1, ?2, ?3, ?4)",
        params![trajectory_id, convo.id, ttype, tsrc],
    )?;

    let meta_blob = encode_trajectory_metadata(&convo.metadata);
    if !meta_blob.is_empty() {
        conn.execute(
            "INSERT INTO trajectory_metadata_blob (id, data) VALUES ('main', ?1)",
            params![meta_blob],
        )?;
    }

    for (pos, step) in convo.steps.iter().enumerate() {
        let idx = pos as i64;
        let meta_bytes = encode_step_metadata(&step.metadata);
        let err_bytes = step.error_details.as_deref().map(encode_error_details);
        let payload_bytes = encode_step(step, &meta_bytes, err_bytes.as_deref());
        conn.execute(
            "INSERT INTO steps (idx, step_type, status, metadata, error_details, step_payload)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                idx,
                step.step_type,
                step.status,
                meta_bytes,
                err_bytes,
                payload_bytes
            ],
        )?;
    }

    for (pos, gm) in convo.gen_metadata.iter().enumerate() {
        let data = encode_gen_metadata(gm);
        let size = data.len() as i64;
        conn.execute(
            "INSERT INTO gen_metadata (idx, data, size) VALUES (?1, ?2, ?3)",
            params![pos as i64, data, size],
        )?;
    }

    drop(conn);
    set_mode_0600(db_path)?;
    Ok(())
}

#[cfg(unix)]
fn set_mode_0600(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(())
}

#[cfg(not(unix))]
fn set_mode_0600(_path: &Path) -> Result<()> {
    Ok(())
}

// ── Protobuf encoders ────────────────────────────────────────────────

fn encode_trajectory_metadata(m: &TrajectoryMetadata) -> Vec<u8> {
    let mut out = Vec::new();
    for uri in &m.workspace_uris {
        let mut ws = Vec::new();
        proto::put_string(&mut ws, 1, uri);
        proto::put_string(&mut ws, 2, uri);
        proto::put_bytes(&mut out, 1, &ws);
    }
    if let Some(dt) = m.created_at {
        proto::put_bytes(&mut out, 2, &proto::encode_timestamp(dt));
    }
    if let Some(parent) = &m.parent_conversation_id {
        proto::put_string(&mut out, 5, parent);
    }
    if let Some(root) = &m.root_conversation_id {
        proto::put_string(&mut out, 6, root);
    }
    for uri in &m.workspace_uris {
        proto::put_string(&mut out, 7, uri);
    }
    if m.nesting_depth > 0 {
        proto::put_varint_field(&mut out, 17, u64::from(m.nesting_depth));
    }
    if let Some(pid) = &m.project_id {
        proto::put_string(&mut out, 18, pid);
    }
    out
}

fn encode_step(step: &Step, meta_bytes: &[u8], err_bytes: Option<&[u8]>) -> Vec<u8> {
    let mut out = Vec::new();
    proto::put_varint_field(&mut out, 1, step.step_type as u64);
    proto::put_varint_field(&mut out, 4, step.status as u64);
    if !meta_bytes.is_empty() {
        proto::put_bytes(&mut out, 5, meta_bytes);
    }
    if let Some(err) = err_bytes {
        proto::put_bytes(&mut out, 31, err);
    }
    match &step.body {
        StepBody::UserInput { text } => {
            let mut body = Vec::new();
            proto::put_string(&mut body, 2, text);
            let mut item = Vec::new();
            proto::put_string(&mut item, 1, text);
            proto::put_bytes(&mut body, 3, &item);
            proto::put_bytes(&mut out, 19, &body);
        }
        StepBody::PlannerResponse {
            response,
            thinking,
            tool_calls,
        } => {
            let mut body = Vec::new();
            if !response.is_empty() {
                proto::put_string(&mut body, 1, response);
            }
            if let Some(th) = thinking
                && !th.is_empty()
            {
                proto::put_string(&mut body, 3, th);
            }
            for tc in tool_calls {
                proto::put_bytes(&mut body, 7, &encode_tool_call(tc));
            }
            if !response.is_empty() {
                proto::put_string(&mut body, 8, response);
            }
            proto::put_bytes(&mut out, 20, &body);
        }
        StepBody::SystemMessage { text, message_kind } => {
            let mut body = Vec::new();
            proto::put_string(&mut body, 1, text);
            if let Some(k) = message_kind
                && !k.is_empty()
            {
                proto::put_string(&mut body, 3, k);
            }
            proto::put_bytes(&mut out, 114, &body);
        }
        StepBody::Tool { args, result } => {
            let mut body = Vec::new();
            for (k, v) in args {
                let mut kv = Vec::new();
                proto::put_string(&mut kv, 1, k);
                proto::put_string(&mut kv, 2, v);
                proto::put_bytes(&mut body, 1, &kv);
            }
            if let Some(res) = result {
                let mut rb = Vec::new();
                if let Some(text) = &res.text {
                    proto::put_string(&mut rb, 1, text);
                }
                if let Some(typed) = &res.typed
                    && let Some(any_bytes) = encode_typed_any(typed)
                {
                    proto::put_bytes(&mut rb, 6, &any_bytes);
                }
                if !rb.is_empty() {
                    proto::put_bytes(&mut body, 2, &rb);
                }
            }
            proto::put_bytes(&mut out, 140, &body);
        }
        StepBody::Checkpoint(cp) => {
            let mut body = Vec::new();
            if !cp.session_summary.is_empty() {
                proto::put_string(&mut body, 5, &cp.session_summary);
            }
            if let Some(n) = cp.included_step_index_start.filter(|&n| n > 0) {
                proto::put_varint_field(&mut body, 11, u64::from(n));
            }
            if let Some(n) = cp.included_step_index_end.filter(|&n| n > 0) {
                proto::put_varint_field(&mut body, 12, u64::from(n));
            }
            if cp.render_latest_checkpoint {
                proto::put_varint_field(&mut body, 24, 1);
            }
            if let Some(n) = cp.total_subagent_count {
                proto::put_varint_field(&mut body, 27, u64::from(n));
            }
            for text in &cp.captured_user_requests {
                let mut req = Vec::new();
                proto::put_string(&mut req, 1, text);
                proto::put_bytes(&mut body, 30, &req);
            }
            proto::put_bytes(&mut out, 30, &body);
        }
        StepBody::Unknown { .. } | StepBody::Undecodable { .. } => {}
    }
    out
}

fn encode_step_metadata(m: &StepMetadata) -> Vec<u8> {
    let mut out = Vec::new();
    if let Some(dt) = m.created_at {
        proto::put_bytes(&mut out, 1, &proto::encode_timestamp(dt));
    }
    if let Some(src) = m.source {
        proto::put_varint_field(&mut out, 3, src as u64);
    }
    if let Some(tc) = &m.tool_call {
        proto::put_bytes(&mut out, 4, &encode_tool_call(tc));
    }
    if let Some(u) = &m.model_usage {
        let ub = encode_model_usage(u);
        if !ub.is_empty() {
            proto::put_bytes(&mut out, 9, &ub);
        }
    }
    if let Some(gm) = m.generator_model {
        proto::put_varint_field(&mut out, 11, gm);
    }
    out
}

fn encode_tool_call(tc: &ToolCall) -> Vec<u8> {
    let mut out = Vec::new();
    if !tc.id.is_empty() {
        proto::put_string(&mut out, 1, &tc.id);
    }
    if !tc.name.is_empty() {
        proto::put_string(&mut out, 2, &tc.name);
    }
    if !tc.arguments_json.is_empty() {
        proto::put_string(&mut out, 3, &tc.arguments_json);
    }
    out
}

fn encode_model_usage(u: &ModelUsage) -> Vec<u8> {
    let mut out = Vec::new();
    if let Some(m) = u.model {
        proto::put_varint_field(&mut out, 1, m);
    }
    if let Some(n) = u.input_tokens.filter(|&n| n > 0) {
        proto::put_varint_field(&mut out, 2, n);
    }
    if let Some(n) = u.output_tokens.filter(|&n| n > 0) {
        proto::put_varint_field(&mut out, 3, n);
    }
    if let Some(n) = u.cache_write_tokens.filter(|&n| n > 0) {
        proto::put_varint_field(&mut out, 4, n);
    }
    if let Some(n) = u.cache_read_tokens.filter(|&n| n > 0) {
        proto::put_varint_field(&mut out, 5, n);
    }
    if let Some(n) = u.thinking_output_tokens.filter(|&n| n > 0) {
        proto::put_varint_field(&mut out, 9, n);
    }
    if let Some(n) = u.response_output_tokens.filter(|&n| n > 0) {
        proto::put_varint_field(&mut out, 10, n);
    }
    out
}

fn encode_error_details(msg: &str) -> Vec<u8> {
    let mut out = Vec::new();
    proto::put_string(&mut out, 2, msg);
    proto::put_string(&mut out, 3, msg);
    out
}

fn encode_typed_any(typed: &TypedToolResult) -> Option<Vec<u8>> {
    let (url, val) = match typed {
        TypedToolResult::FileEdit(fe) => (type_url::FILE_EDIT, encode_file_edit(fe)),
        TypedToolResult::InvokeSubagent(inv) => {
            (type_url::INVOKE_SUBAGENT, encode_invoke_subagent(inv))
        }
        TypedToolResult::Other { .. } => return None,
    };
    let mut out = Vec::new();
    proto::put_string(&mut out, 1, url);
    proto::put_bytes(&mut out, 2, &val);
    Some(out)
}

fn encode_file_edit(fe: &FileEditResult) -> Vec<u8> {
    let mut out = Vec::new();
    proto::put_varint_field(&mut out, 1, fe.kind);
    proto::put_string(&mut out, 2, &fe.path);
    if !fe.lines.is_empty() {
        let mut lines_buf = Vec::new();
        for l in &fe.lines {
            let mut lb = Vec::new();
            if !l.text.is_empty() {
                proto::put_string(&mut lb, 1, &l.text);
            }
            proto::put_varint_field(&mut lb, 2, l.tag);
            proto::put_bytes(&mut lines_buf, 3, &lb);
        }
        let mut outer = Vec::new();
        proto::put_bytes(&mut outer, 3, &lines_buf);
        proto::put_bytes(&mut out, 3, &outer);
    }
    out
}

fn encode_invoke_subagent(inv: &InvokeSubagentResult) -> Vec<u8> {
    let mut out = Vec::new();
    let mut spec = Vec::new();
    if let Some(at) = &inv.agent_type {
        proto::put_string(&mut spec, 1, at);
    }
    if let Some(role) = &inv.role {
        proto::put_string(&mut spec, 2, role);
    }
    if let Some(prompt) = &inv.prompt {
        proto::put_string(&mut spec, 3, prompt);
    }
    if !spec.is_empty() {
        proto::put_bytes(&mut out, 1, &spec);
    }
    if !inv.child_conversation_id.is_empty() {
        let mut res = Vec::new();
        proto::put_string(&mut res, 1, &inv.child_conversation_id);
        proto::put_bytes(&mut out, 2, &res);
    }
    out
}

fn encode_gen_metadata(gm: &GenMetadata) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cm = Vec::new();
    if let Some(e) = gm.model_enum {
        proto::put_varint_field(&mut cm, 3, e);
    }
    if let Some(u) = &gm.usage {
        let ub = encode_model_usage(u);
        if !ub.is_empty() {
            proto::put_bytes(&mut cm, 4, &ub);
        }
    }
    if let Some(id) = &gm.model_id {
        proto::put_string(&mut cm, 19, id);
    }
    if let Some(disp) = &gm.model_display_name {
        proto::put_string(&mut cm, 21, disp);
    }
    if !cm.is_empty() {
        proto::put_bytes(&mut out, 1, &cm);
    }
    if !gm.step_indices.is_empty() {
        proto::put_packed_varints(&mut out, 2, &gm.step_indices);
    }
    out
}

// ── Helpers ──────────────────────────────────────────────────────────

fn turn_entries(turns: &[Turn]) -> Vec<Entry<'_>> {
    turns.iter().map(Entry::Turn).collect()
}

/// The checkpoint step for a [`CHECKPOINT_EVENT_TYPE`] event, placed after `steps`.
fn checkpoint_step(
    event: &ConversationEvent,
    steps: &[Step],
    ts: Option<DateTime<Utc>>,
) -> Option<Step> {
    if event.event_type != CHECKPOINT_EVENT_TYPE {
        return None;
    }
    let summary = event.data.get(CHECKPOINT_SUMMARY_KEY)?.as_str()?;
    let idx = steps.len() as i64;
    let captured_user_requests = steps
        .iter()
        .filter_map(|s| match &s.body {
            StepBody::UserInput { text } => Some(text.clone()),
            _ => None,
        })
        .collect();
    Some(Step {
        idx,
        step_type: step_type::CHECKPOINT,
        status: step_status::DONE,
        metadata: StepMetadata {
            created_at: ts,
            source: Some(step_source::SYSTEM),
            tool_call: None,
            model_usage: None,
            generator_model: None,
        },
        error_details: None,
        body: StepBody::Checkpoint(CheckpointBody {
            session_summary: summary.to_string(),
            included_step_index_start: None,
            included_step_index_end: Some(idx as u32),
            captured_user_requests,
            render_latest_checkpoint: true,
            total_subagent_count: None,
        }),
    })
}

fn parse_ts(s: &str) -> Option<DateTime<Utc>> {
    if s.is_empty() {
        return None;
    }
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

fn remap_tool_name(name: &str, category: Option<ToolCategory>, input: &Value) -> String {
    if tool_category(name).is_some() {
        return name.to_string();
    }
    match category {
        Some(cat) => native_name(cat, input).to_string(),
        None => name.to_string(),
    }
}

fn json_to_kv_args(input: &Value) -> Vec<(String, String)> {
    let Some(obj) = input.as_object() else {
        return Vec::new();
    };
    obj.iter()
        .map(|(k, v)| {
            let s = match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            (k.clone(), s)
        })
        .collect()
}

fn token_usage_to_native(u: &TokenUsage) -> Option<ModelUsage> {
    let input_tokens = u.input_tokens.filter(|&n| n > 0).map(u64::from);
    let output_tokens = u.output_tokens.filter(|&n| n > 0).map(u64::from);
    let cache_read_tokens = u.cache_read_tokens.filter(|&n| n > 0).map(u64::from);
    let cache_write_tokens = u.cache_write_tokens.filter(|&n| n > 0).map(u64::from);
    let thinking_output_tokens = u
        .breakdowns
        .get("output")
        .and_then(|m| m.get("reasoning"))
        .copied()
        .filter(|&n| n > 0)
        .map(u64::from);
    let response_output_tokens = output_tokens
        .map(|o| o.saturating_sub(thinking_output_tokens.unwrap_or(0)))
        .filter(|&n| n > 0);

    let mu = ModelUsage {
        model: None,
        input_tokens,
        output_tokens,
        cache_write_tokens,
        cache_read_tokens,
        thinking_output_tokens,
        response_output_tokens,
    };
    if mu.is_empty() { None } else { Some(mu) }
}

fn find_matching_delegation<'a>(
    delegations: &'a [DelegatedWork],
    used: &mut [bool],
    call_id: &str,
) -> Option<&'a DelegatedWork> {
    if let Some(pos) = delegations
        .iter()
        .enumerate()
        .position(|(i, d)| !used[i] && d.agent_id == call_id)
    {
        used[pos] = true;
        return Some(&delegations[pos]);
    }
    if let Some(pos) = used.iter().position(|&u| !u) {
        used[pos] = true;
        return Some(&delegations[pos]);
    }
    None
}

fn mutation_to_file_edit(fm: &FileMutation, working_dir: Option<&str>) -> Option<FileEditResult> {
    let diff = fm.raw_diff.as_deref()?;
    let kind = if fm.operation.as_deref() == Some("add") {
        file_edit_kind::CREATE
    } else {
        file_edit_kind::MODIFY
    };
    let mut lines = Vec::new();
    for raw in diff.lines() {
        if raw.starts_with("--- ")
            || raw.starts_with("+++ ")
            || raw.starts_with("@@ ")
            || raw.starts_with("\\ No newline")
        {
            continue;
        }
        if let Some(rest) = raw.strip_prefix('+') {
            lines.push(DiffLine {
                text: rest.to_string(),
                tag: diff_line_tag::ADDED,
            });
        } else if let Some(rest) = raw.strip_prefix('-') {
            lines.push(DiffLine {
                text: rest.to_string(),
                tag: diff_line_tag::REMOVED,
            });
        } else if let Some(rest) = raw.strip_prefix(' ') {
            lines.push(DiffLine {
                text: rest.to_string(),
                tag: diff_line_tag::UNCHANGED,
            });
        }
    }
    if lines.is_empty() {
        return None;
    }
    let path = if fm.path.starts_with('/') {
        fm.path.clone()
    } else if let Some(wd) = working_dir.filter(|s| !s.is_empty()) {
        format!("{}/{}", wd.trim_end_matches('/'), fm.path)
    } else {
        fm.path.clone()
    };
    Some(FileEditResult { kind, path, lines })
}
