//! Read-only SQLite + protobuf reader for Antigravity CLI conversation databases.

use crate::error::{AntigravityError, Result};
use crate::paths::{db_stem, read_annotation_title_from_path};
use crate::proto;
use crate::types::{
    CheckpointBody, Conversation, DEFAULT_TRAJECTORY_SOURCE, DEFAULT_TRAJECTORY_TYPE, DiffLine,
    FileEditResult, GenMetadata, InvokeSubagentResult, ModelUsage, SessionMetadata, Step, StepBody,
    StepMetadata, ToolCall, ToolStepResult, TrajectoryMetadata, TypedToolResult, step_type,
    strip_file_uri, type_url,
};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

/// Read-only reader for `~/.gemini/antigravity-cli/conversations/<uuid>.db`.
pub struct ConversationReader;

impl ConversationReader {
    /// Open `db_path` read-only with a short busy timeout so live WAL writes
    /// from a running `agy` process do not cause transient failures.
    fn open_ro(db_path: &Path) -> Result<Connection> {
        if !db_path.exists() {
            return Err(AntigravityError::SessionNotFound(
                db_path.display().to_string(),
            ));
        }
        let conn = Connection::open_with_flags(
            db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(Duration::from_secs(2))?;
        Ok(conn)
    }

    /// Read a single conversation database without loading child sub-agent databases.
    pub fn read_db(db_path: &Path) -> Result<Conversation> {
        let conn = Self::open_ro(db_path)?;
        let stem = db_stem(db_path).unwrap_or("unknown").to_string();

        let (trajectory_id, cascade_id, trajectory_type, source) = conn
            .query_row(
                "SELECT trajectory_id, cascade_id, trajectory_type, source FROM trajectory_meta LIMIT 1",
                [],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, i64>(3)?,
                    ))
                },
            )
            .optional()?
            .unwrap_or_else(|| {
                (
                    String::new(),
                    stem.clone(),
                    DEFAULT_TRAJECTORY_TYPE,
                    DEFAULT_TRAJECTORY_SOURCE,
                )
            });

        let id = if cascade_id.is_empty() {
            stem
        } else {
            cascade_id
        };

        let metadata = read_trajectory_metadata(&conn)?;
        let gen_metadata = read_gen_metadata(&conn)?;
        let steps = read_steps(&conn, db_path)?;
        let title = find_sibling_annotation_title(db_path, &id);

        Ok(Conversation {
            id,
            trajectory_id,
            trajectory_type,
            source,
            metadata,
            steps,
            gen_metadata,
            title,
            subagents: Vec::new(),
            db_path: Some(db_path.to_path_buf()),
        })
    }

    /// Read a conversation database and recursively fold any referenced child
    /// sub-agent databases found in `conversations_dir` (defaulting to `db_path`'s parent).
    pub fn read_db_with_subagents(
        db_path: &Path,
        conversations_dir: Option<&Path>,
    ) -> Result<Conversation> {
        let dir = conversations_dir.or_else(|| db_path.parent());
        let mut visited = HashSet::new();
        Self::read_recursive(db_path, dir, &mut visited)
    }

    fn read_recursive(
        db_path: &Path,
        conversations_dir: Option<&Path>,
        visited: &mut HashSet<String>,
    ) -> Result<Conversation> {
        let mut convo = Self::read_db(db_path)?;
        visited.insert(convo.id.clone());

        let Some(dir) = conversations_dir else {
            return Ok(convo);
        };

        let child_ids = collect_subagent_ids(&convo.steps);
        for child_id in child_ids {
            if visited.contains(&child_id) {
                continue;
            }
            let child_path = dir.join(format!("{child_id}.db"));
            if child_path.is_file() {
                match Self::read_recursive(&child_path, Some(dir), visited) {
                    Ok(child) => convo.subagents.push(child),
                    Err(e) => {
                        eprintln!(
                            "Warning: failed to read sub-agent {}: {}",
                            child_path.display(),
                            e
                        );
                    }
                }
            }
        }
        Ok(convo)
    }

    /// Lightweight metadata scan for listing and pickers.
    pub fn read_metadata(db_path: &Path) -> Result<SessionMetadata> {
        let conn = Self::open_ro(db_path)?;
        let stem = db_stem(db_path).unwrap_or("unknown").to_string();

        let id = conn
            .query_row(
                "SELECT cascade_id FROM trajectory_meta LIMIT 1",
                [],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .filter(|s| !s.is_empty())
            .unwrap_or(stem);

        let metadata = read_trajectory_metadata(&conn)?;
        let working_dir = metadata.workspace_uris.first().map(|u| strip_file_uri(u));
        let is_subagent = metadata.parent_conversation_id.is_some() || metadata.nesting_depth > 0;

        let step_count: usize = conn
            .query_row("SELECT COUNT(*) FROM steps", [], |r| r.get::<_, i64>(0))
            .unwrap_or(0)
            .max(0) as usize;

        // Grab first user input step text (type 14) without decoding tool/planner payloads.
        let first_user_message = conn
            .query_row(
                "SELECT step_payload FROM steps WHERE step_type = ?1 ORDER BY idx ASC LIMIT 1",
                [step_type::USER_INPUT],
                |r| r.get::<_, Option<Vec<u8>>>(0),
            )
            .optional()?
            .flatten()
            .and_then(|bytes| {
                let f = proto::fields(&bytes).ok()?;
                let body = proto::last_bytes(&f, 19)?;
                decode_user_input(body).ok()
            })
            .filter(|s| !s.trim().is_empty());

        // Read first and last step timestamps from the small `metadata` column.
        let first_step_ts = read_step_timestamp(&conn, "ASC")?;
        let last_step_ts = read_step_timestamp(&conn, "DESC")?;
        let started_at = metadata.created_at.or(first_step_ts);
        let last_activity = last_step_ts.or(started_at);
        let title = find_sibling_annotation_title(db_path, &id);

        Ok(SessionMetadata {
            id,
            db_path: db_path.to_path_buf(),
            started_at,
            last_activity,
            working_dir,
            title,
            first_user_message,
            step_count,
            is_subagent,
            parent_conversation_id: metadata.parent_conversation_id,
        })
    }

    /// Cheap single-row peek of the working directory for `--project-under` filtering.
    pub fn peek_working_dir(db_path: &Path) -> Result<Option<String>> {
        let conn = Self::open_ro(db_path)?;
        let metadata = read_trajectory_metadata(&conn)?;
        Ok(metadata.workspace_uris.first().map(|u| strip_file_uri(u)))
    }

    /// Cheap single-row check whether `db_path` is a sub-agent child database.
    pub fn is_subagent(db_path: &Path) -> Result<bool> {
        let conn = Self::open_ro(db_path)?;
        let metadata = read_trajectory_metadata(&conn)?;
        Ok(metadata.parent_conversation_id.is_some() || metadata.nesting_depth > 0)
    }
}

fn find_sibling_annotation_title(db_path: &Path, session_id: &str) -> Option<String> {
    let conv_dir = db_path.parent()?;
    let root = conv_dir.parent()?;
    let ann = root.join("annotations").join(format!("{session_id}.pbtxt"));
    read_annotation_title_from_path(&ann)
}

fn read_step_timestamp(conn: &Connection, order: &str) -> Result<Option<DateTime<Utc>>> {
    let sql = format!("SELECT metadata FROM steps ORDER BY idx {order} LIMIT 1");
    let blob: Option<Vec<u8>> = conn
        .query_row(&sql, [], |r| r.get::<_, Option<Vec<u8>>>(0))
        .optional()?
        .flatten();
    let Some(blob) = blob else {
        return Ok(None);
    };
    let f = proto::fields(&blob)?;
    match proto::last_bytes(&f, 1) {
        Some(ts) => proto::decode_timestamp(ts),
        None => Ok(None),
    }
}

fn read_trajectory_metadata(conn: &Connection) -> Result<TrajectoryMetadata> {
    let blob: Option<Vec<u8>> = conn
        .query_row(
            "SELECT data FROM trajectory_metadata_blob WHERE id = 'main' LIMIT 1",
            [],
            |row| row.get::<_, Option<Vec<u8>>>(0),
        )
        .optional()?
        .flatten();
    let Some(blob) = blob else {
        return Ok(TrajectoryMetadata::default());
    };
    decode_trajectory_metadata(&blob)
}

pub(crate) fn decode_trajectory_metadata(buf: &[u8]) -> Result<TrajectoryMetadata> {
    let f = proto::fields(buf)?;
    let mut workspace_uris: Vec<String> = proto::repeated_str(&f, 7)
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect();
    if workspace_uris.is_empty() {
        for ws in proto::repeated_bytes(&f, 1) {
            let wf = proto::fields(ws)?;
            if let Some(u) = proto::last_str(&wf, 1).filter(|s| !s.is_empty()) {
                workspace_uris.push(u);
            }
        }
    }
    let created_at = match proto::last_bytes(&f, 2) {
        Some(ts) => proto::decode_timestamp(ts)?,
        None => None,
    };
    let parent_conversation_id = proto::last_str(&f, 5).filter(|s| !s.is_empty());
    let root_conversation_id = proto::last_str(&f, 6).filter(|s| !s.is_empty());
    let nesting_depth = proto::last_varint(&f, 17).unwrap_or(0) as u32;
    let project_id = proto::last_str(&f, 18).filter(|s| !s.is_empty());

    Ok(TrajectoryMetadata {
        workspace_uris,
        created_at,
        parent_conversation_id,
        root_conversation_id,
        nesting_depth,
        project_id,
    })
}

fn read_gen_metadata(conn: &Connection) -> Result<Vec<GenMetadata>> {
    let mut stmt = conn.prepare("SELECT idx, data FROM gen_metadata ORDER BY idx ASC")?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let idx: i64 = row.get(0)?;
        let data: Option<Vec<u8>> = row.get(1)?;
        if let Some(bytes) = data {
            out.push(decode_gen_metadata(idx, &bytes)?);
        }
    }
    Ok(out)
}

pub(crate) fn decode_gen_metadata(idx: i64, buf: &[u8]) -> Result<GenMetadata> {
    let f = proto::fields(buf)?;
    let step_indices = match proto::last_bytes(&f, 2) {
        Some(packed) => proto::decode_packed_varints(packed)?,
        None => Vec::new(),
    };
    let mut model_enum = None;
    let mut model_id = None;
    let mut model_display_name = None;
    let mut usage = None;

    if let Some(cm_bytes) = proto::last_bytes(&f, 1) {
        let cm = proto::fields(cm_bytes)?;
        model_enum = proto::last_varint(&cm, 3);
        model_id = proto::last_str(&cm, 19).filter(|s| !s.is_empty());
        model_display_name = proto::last_str(&cm, 21).filter(|s| !s.is_empty());
        if let Some(u_bytes) = proto::last_bytes(&cm, 4) {
            let u = decode_model_usage(u_bytes)?;
            if !u.is_empty() {
                usage = Some(u);
            }
        }
    }

    Ok(GenMetadata {
        idx,
        step_indices,
        model_enum,
        model_id,
        model_display_name,
        usage,
    })
}

fn read_steps(conn: &Connection, db_path: &Path) -> Result<Vec<Step>> {
    let mut stmt = conn.prepare(
        "SELECT idx, step_type, status, metadata, error_details, step_payload
         FROM steps
         ORDER BY idx ASC",
    )?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let idx: i64 = row.get(0)?;
        let col_type: i64 = row.get(1)?;
        let col_status: i64 = row.get(2)?;
        let col_meta: Option<Vec<u8>> = row.get(3)?;
        let col_err: Option<Vec<u8>> = row.get(4)?;
        let payload: Option<Vec<u8>> = row.get(5)?;

        let step = decode_step_row(
            idx,
            col_type,
            col_status,
            col_meta.as_deref(),
            col_err.as_deref(),
            payload.as_deref(),
        )
        .unwrap_or_else(|e| {
            eprintln!(
                "Warning: step {idx} in {} could not be decoded: {e}",
                db_path.display()
            );
            undecodable_step(idx, col_type, col_status, col_meta.as_deref(), &e)
        });
        out.push(step);
    }
    Ok(out)
}

fn decode_step_row(
    idx: i64,
    col_type: i64,
    col_status: i64,
    col_meta: Option<&[u8]>,
    col_err: Option<&[u8]>,
    payload: Option<&[u8]>,
) -> Result<Step> {
    if let Some(bytes) = payload {
        return decode_step(idx, col_type, col_status, col_meta, col_err, bytes);
    }
    let metadata = match col_meta {
        Some(m) => decode_step_metadata(m)?,
        None => StepMetadata::default(),
    };
    let error_details = match col_err {
        Some(e) => decode_error_details(e)?,
        None => None,
    };
    Ok(Step {
        idx,
        step_type: col_type,
        status: col_status,
        metadata,
        error_details,
        body: StepBody::Unknown {
            step_type: col_type,
        },
    })
}

/// The `metadata` column is a copy of payload field 5, so it can still give
/// the step its timestamp when the payload itself does not parse.
fn undecodable_step(
    idx: i64,
    col_type: i64,
    col_status: i64,
    col_meta: Option<&[u8]>,
    error: &AntigravityError,
) -> Step {
    let metadata = col_meta
        .and_then(|m| decode_step_metadata(m).ok())
        .unwrap_or_default();
    Step {
        idx,
        step_type: col_type,
        status: col_status,
        metadata,
        error_details: None,
        body: StepBody::Undecodable {
            step_type: col_type,
            error: error.to_string(),
        },
    }
}

pub(crate) fn decode_step(
    idx: i64,
    col_type: i64,
    col_status: i64,
    col_meta: Option<&[u8]>,
    col_err: Option<&[u8]>,
    payload: &[u8],
) -> Result<Step> {
    let f = proto::fields(payload)?;
    let stype = proto::last_varint(&f, 1)
        .map(|v| v as i64)
        .unwrap_or(col_type);
    let status = proto::last_varint(&f, 4)
        .map(|v| v as i64)
        .unwrap_or(col_status);
    let metadata = match proto::last_bytes(&f, 5).or(col_meta) {
        Some(m) => decode_step_metadata(m)?,
        None => StepMetadata::default(),
    };
    let error_details = match proto::last_bytes(&f, 31).or(col_err) {
        Some(e) => decode_error_details(e)?,
        None => None,
    };

    let body = match stype {
        step_type::USER_INPUT => {
            let text = match proto::last_bytes(&f, 19) {
                Some(b) => decode_user_input(b)?,
                None => String::new(),
            };
            StepBody::UserInput { text }
        }
        step_type::PLANNER_RESPONSE => match proto::last_bytes(&f, 20) {
            Some(b) => decode_planner_response(b)?,
            None => StepBody::PlannerResponse {
                response: String::new(),
                thinking: None,
                tool_calls: Vec::new(),
            },
        },
        step_type::CHECKPOINT => match proto::last_bytes(&f, 30) {
            Some(b) => StepBody::Checkpoint(decode_checkpoint(b)?),
            None => StepBody::Checkpoint(CheckpointBody::default()),
        },
        step_type::SYSTEM_MESSAGE => match proto::last_bytes(&f, 114) {
            Some(b) => decode_system_message(b)?,
            None => StepBody::SystemMessage {
                text: String::new(),
                message_kind: None,
            },
        },
        step_type::TOOL => match proto::last_bytes(&f, 140) {
            Some(b) => decode_tool_step(b)?,
            None => StepBody::Tool {
                args: Vec::new(),
                result: None,
            },
        },
        other => StepBody::Unknown { step_type: other },
    };

    Ok(Step {
        idx,
        step_type: stype,
        status,
        metadata,
        error_details,
        body,
    })
}

fn decode_step_metadata(buf: &[u8]) -> Result<StepMetadata> {
    let f = proto::fields(buf)?;
    let created_at = match proto::last_bytes(&f, 1) {
        Some(ts) => proto::decode_timestamp(ts)?,
        None => None,
    };
    let source = proto::last_varint(&f, 3).map(|v| v as i64);
    let tool_call = match proto::last_bytes(&f, 4) {
        Some(tc) => Some(decode_tool_call(tc)?),
        None => None,
    };
    let model_usage = match proto::last_bytes(&f, 9) {
        Some(u) => {
            let parsed = decode_model_usage(u)?;
            if parsed.is_empty() {
                None
            } else {
                Some(parsed)
            }
        }
        None => None,
    };
    let generator_model = proto::last_varint(&f, 11);

    Ok(StepMetadata {
        created_at,
        source,
        tool_call,
        model_usage,
        generator_model,
    })
}

fn decode_tool_call(buf: &[u8]) -> Result<ToolCall> {
    let f = proto::fields(buf)?;
    Ok(ToolCall {
        id: proto::last_str(&f, 1).unwrap_or_default(),
        name: proto::last_str(&f, 2).unwrap_or_default(),
        arguments_json: proto::last_str(&f, 3).unwrap_or_default(),
    })
}

fn decode_model_usage(buf: &[u8]) -> Result<ModelUsage> {
    let f = proto::fields(buf)?;
    Ok(ModelUsage {
        model: proto::last_varint(&f, 1),
        input_tokens: proto::last_varint(&f, 2),
        output_tokens: proto::last_varint(&f, 3),
        cache_write_tokens: proto::last_varint(&f, 4),
        cache_read_tokens: proto::last_varint(&f, 5),
        thinking_output_tokens: proto::last_varint(&f, 9),
        response_output_tokens: proto::last_varint(&f, 10),
    })
}

fn decode_error_details(buf: &[u8]) -> Result<Option<String>> {
    let f = proto::fields(buf)?;
    Ok(proto::last_str(&f, 2)
        .filter(|s| !s.is_empty())
        .or_else(|| proto::last_str(&f, 3).filter(|s| !s.is_empty())))
}

fn decode_user_input(buf: &[u8]) -> Result<String> {
    let f = proto::fields(buf)?;
    if let Some(resp) = proto::last_str(&f, 2)
        && !resp.is_empty()
    {
        return Ok(resp);
    }
    let mut parts = Vec::new();
    for item in proto::repeated_bytes(&f, 3) {
        let it = proto::fields(item)?;
        if let Some(t) = proto::last_str(&it, 1) {
            parts.push(t);
        }
    }
    if !parts.is_empty() {
        return Ok(parts.join(""));
    }
    Ok(proto::last_str(&f, 1).unwrap_or_default())
}

fn decode_planner_response(buf: &[u8]) -> Result<StepBody> {
    let f = proto::fields(buf)?;
    let response = proto::last_str(&f, 1)
        .filter(|s| !s.is_empty())
        .or_else(|| proto::last_str(&f, 8))
        .unwrap_or_default();
    let thinking = proto::last_str(&f, 3).filter(|s| !s.is_empty());
    let mut tool_calls = Vec::new();
    for tc_bytes in proto::repeated_bytes(&f, 7) {
        tool_calls.push(decode_tool_call(tc_bytes)?);
    }
    Ok(StepBody::PlannerResponse {
        response,
        thinking,
        tool_calls,
    })
}

fn decode_system_message(buf: &[u8]) -> Result<StepBody> {
    let f = proto::fields(buf)?;
    let text = proto::last_str(&f, 1).unwrap_or_default();
    let message_kind = proto::last_str(&f, 3).filter(|s| !s.is_empty());
    Ok(StepBody::SystemMessage { text, message_kind })
}

pub(crate) fn decode_checkpoint(buf: &[u8]) -> Result<CheckpointBody> {
    let f = proto::fields(buf)?;
    let mut captured_user_requests = Vec::new();
    for req in proto::repeated_bytes(&f, 30) {
        let rf = proto::fields(req)?;
        captured_user_requests.push(proto::last_str(&rf, 1).unwrap_or_default());
    }
    Ok(CheckpointBody {
        session_summary: proto::last_str(&f, 5).unwrap_or_default(),
        included_step_index_start: proto::last_varint(&f, 11).map(|v| v as u32),
        included_step_index_end: proto::last_varint(&f, 12).map(|v| v as u32),
        captured_user_requests,
        render_latest_checkpoint: proto::last_varint(&f, 24).is_some_and(|v| v != 0),
        total_subagent_count: proto::last_varint(&f, 27).map(|v| v as u32),
    })
}

fn decode_tool_step(buf: &[u8]) -> Result<StepBody> {
    let f = proto::fields(buf)?;
    let mut args = Vec::new();
    for kv_bytes in proto::repeated_bytes(&f, 1) {
        let kv = proto::fields(kv_bytes)?;
        let k = proto::last_str(&kv, 1).unwrap_or_default();
        let v = proto::last_str(&kv, 2).unwrap_or_default();
        args.push((k, v));
    }
    let result = match proto::last_bytes(&f, 2) {
        Some(res_bytes) => Some(decode_tool_step_result(res_bytes)?),
        None => None,
    };
    Ok(StepBody::Tool { args, result })
}

fn decode_tool_step_result(buf: &[u8]) -> Result<ToolStepResult> {
    let f = proto::fields(buf)?;
    let text = proto::last_str(&f, 1);
    let typed = match proto::last_bytes(&f, 6) {
        Some(any_bytes) => Some(decode_typed_any(any_bytes)?),
        None => None,
    };
    Ok(ToolStepResult { text, typed })
}

fn decode_typed_any(buf: &[u8]) -> Result<TypedToolResult> {
    let f = proto::fields(buf)?;
    let url = proto::last_str(&f, 1).unwrap_or_default();
    let value = proto::last_bytes(&f, 2).unwrap_or(&[]);
    match url.as_str() {
        type_url::FILE_EDIT => Ok(TypedToolResult::FileEdit(decode_file_edit(value)?)),
        type_url::INVOKE_SUBAGENT => Ok(TypedToolResult::InvokeSubagent(decode_invoke_subagent(
            value,
        )?)),
        _ => Ok(TypedToolResult::Other { type_url: url }),
    }
}

fn decode_file_edit(buf: &[u8]) -> Result<FileEditResult> {
    let f = proto::fields(buf)?;
    let kind = proto::last_varint(&f, 1).unwrap_or(0);
    let path = proto::last_str(&f, 2).unwrap_or_default();
    let mut lines = Vec::new();
    if let Some(diff_outer) = proto::last_bytes(&f, 3) {
        let df = proto::fields(diff_outer)?;
        if let Some(diff_inner) = proto::last_bytes(&df, 3) {
            let dif = proto::fields(diff_inner)?;
            for line_bytes in proto::repeated_bytes(&dif, 3) {
                let lf = proto::fields(line_bytes)?;
                let text = proto::last_str(&lf, 1).unwrap_or_default();
                let tag = proto::last_varint(&lf, 2).unwrap_or(0);
                lines.push(DiffLine { text, tag });
            }
        }
    }
    Ok(FileEditResult { kind, path, lines })
}

fn decode_invoke_subagent(buf: &[u8]) -> Result<InvokeSubagentResult> {
    let f = proto::fields(buf)?;
    let (agent_type, role, prompt) = match proto::last_bytes(&f, 1) {
        Some(spec) => {
            let sf = proto::fields(spec)?;
            (
                proto::last_str(&sf, 1).filter(|s| !s.is_empty()),
                proto::last_str(&sf, 2).filter(|s| !s.is_empty()),
                proto::last_str(&sf, 3).filter(|s| !s.is_empty()),
            )
        }
        None => (None, None, None),
    };
    let child_conversation_id = match proto::last_bytes(&f, 2) {
        Some(res) => {
            let rf = proto::fields(res)?;
            proto::last_str(&rf, 1).unwrap_or_default()
        }
        None => String::new(),
    };
    Ok(InvokeSubagentResult {
        agent_type,
        role,
        prompt,
        child_conversation_id,
    })
}

fn collect_subagent_ids(steps: &[Step]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for step in steps {
        if let StepBody::Tool {
            result:
                Some(ToolStepResult {
                    typed: Some(TypedToolResult::InvokeSubagent(inv)),
                    ..
                }),
            ..
        } = &step.body
            && !inv.child_conversation_id.is_empty()
            && seen.insert(inv.child_conversation_id.clone())
        {
            out.push(inv.child_conversation_id.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checkpoint_payload() -> Vec<u8> {
        let mut body = Vec::new();
        proto::put_string(&mut body, 5, "<summary>\n### 1. Task Overview\n</summary>");
        proto::put_varint_field(&mut body, 12, 7);
        proto::put_varint_field(&mut body, 24, 1);
        let mut section = Vec::new();
        proto::put_string(&mut section, 1, "background_tasks");
        proto::put_bytes(&mut body, 26, &section);
        proto::put_varint_field(&mut body, 27, 0);
        proto::put_string(&mut body, 28, "2dbe93195fef45faa1bd38a524f1b04c");
        proto::put_string(&mut body, 29, "e70e0a82dfd2431cbf05314bee236969");
        for text in ["first request", "second request"] {
            let mut req = Vec::new();
            proto::put_string(&mut req, 1, text);
            proto::put_bytes(&mut body, 30, &req);
        }

        let mut meta = Vec::new();
        let mut ts = Vec::new();
        proto::put_varint_field(&mut ts, 1, 1_796_058_261);
        proto::put_bytes(&mut meta, 1, &ts);
        proto::put_varint_field(&mut meta, 3, 5);

        let mut payload = Vec::new();
        proto::put_varint_field(&mut payload, 1, 23);
        proto::put_varint_field(&mut payload, 4, 3);
        proto::put_bytes(&mut payload, 5, &meta);
        proto::put_bytes(&mut payload, 30, &body);
        payload
    }

    #[test]
    fn decodes_checkpoint_step() {
        let step = decode_step(7, 23, 3, None, None, &checkpoint_payload()).unwrap();
        assert_eq!(step.step_type, step_type::CHECKPOINT);
        assert_eq!(step.metadata.source, Some(5));
        let StepBody::Checkpoint(cp) = step.body else {
            panic!("expected a checkpoint body, got {:?}", step.body);
        };
        assert_eq!(
            cp,
            CheckpointBody {
                session_summary: "<summary>\n### 1. Task Overview\n</summary>".into(),
                included_step_index_start: None,
                included_step_index_end: Some(7),
                captured_user_requests: vec!["first request".into(), "second request".into()],
                render_latest_checkpoint: true,
                total_subagent_count: Some(0),
            }
        );
    }

    #[test]
    fn undecoded_step_type_keeps_only_its_number() {
        let mut payload = Vec::new();
        proto::put_varint_field(&mut payload, 1, 33);
        proto::put_varint_field(&mut payload, 4, 3);
        proto::put_bytes(&mut payload, 42, b"\x0a\x05query");
        let step = decode_step(0, 33, 3, None, None, &payload).unwrap();
        assert!(matches!(step.body, StepBody::Unknown { step_type: 33 }));
    }
}
