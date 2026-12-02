//! Native Rust types for Google Antigravity CLI (`agy`) conversations.
//!
//! Mirrors the on-disk SQLite + protobuf schema verified on `agy` 1.5.18 / 1.5.19
//! (see `docs/agents/formats/antigravity.md`).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Step type constants observed in `steps.step_type` and `Step` field 1.
pub mod step_type {
    pub const USER_INPUT: i64 = 14;
    pub const PLANNER_RESPONSE: i64 = 15;
    pub const CHECKPOINT: i64 = 23;
    pub const SYSTEM_MESSAGE: i64 = 101;
    pub const TOOL: i64 = 132;
}

/// Step status constants observed in `steps.status` and `Step` field 4.
pub mod step_status {
    pub const PENDING: i64 = 1;
    pub const RUNNING: i64 = 2;
    pub const DONE: i64 = 3;
    pub const CANCELED: i64 = 6;
    pub const ERROR: i64 = 7;
}

/// Step source constants observed in `CortexStepMetadata` field 3.
pub mod step_source {
    pub const MODEL: i64 = 2;
    pub const USER: i64 = 4;
    pub const SYSTEM: i64 = 5;
    pub const SYSTEM_HOOK: i64 = 6;
}

/// `exa.cortex.core.tools.FileEdit.Kind` (field 1); the binary names 3 `EDIT`.
pub mod file_edit_kind {
    pub const CREATE: u64 = 1;
    pub const OVERWRITE: u64 = 2;
    pub const MODIFY: u64 = 3;
}

/// `FileEdit` diff line tags observed in `FileEdit` field 3.3.3.2.
pub mod diff_line_tag {
    pub const ADDED: u64 = 1;
    pub const REMOVED: u64 = 2;
    pub const UNCHANGED: u64 = 3;
}

/// Typed result `google.protobuf.Any` type URLs.
pub mod type_url {
    pub const FILE_EDIT: &str = "type.googleapis.com/exa.cortex.core.tools.FileEdit";
    pub const INVOKE_SUBAGENT: &str = "type.googleapis.com/exa.cortex.core.tools.InvokeSubagent";
}

/// Default trajectory constants observed across all CLI conversations.
pub const DEFAULT_TRAJECTORY_TYPE: i64 = 4;
pub const DEFAULT_TRAJECTORY_SOURCE: i64 = 17;
pub const DEFAULT_PROJECT_ID: &str = "default-cli-project";

/// A complete Antigravity CLI conversation read from `conversations/<uuid>.db`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Conversation {
    /// Conversation UUID (`trajectory_meta.cascade_id`, equals the `.db` stem).
    pub id: String,
    /// Separate trajectory UUID (`trajectory_meta.trajectory_id`).
    pub trajectory_id: String,
    /// `trajectory_meta.trajectory_type` (4 on CLI).
    pub trajectory_type: i64,
    /// `trajectory_meta.source` (17 on CLI).
    pub source: i64,
    /// Decoded `trajectory_metadata_blob` row (`id = 'main'`).
    pub metadata: TrajectoryMetadata,
    /// Ordered steps from `steps` (`ORDER BY idx ASC`).
    pub steps: Vec<Step>,
    /// Generation metadata rows from `gen_metadata` (`ORDER BY idx ASC`).
    pub gen_metadata: Vec<GenMetadata>,
    /// Optional generated title from `annotations/<uuid>.pbtxt`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Folded child sub-agent conversations loaded from sibling `<child-id>.db` files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subagents: Vec<Conversation>,
    /// Path to the backing `.db` file, if loaded from disk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db_path: Option<PathBuf>,
}

impl Conversation {
    /// Primary working directory, with `file://` stripped.
    pub fn working_dir(&self) -> Option<String> {
        self.metadata
            .workspace_uris
            .first()
            .map(|u| strip_file_uri(u))
    }

    /// True if this conversation is a child sub-agent (has a parent id or nesting depth > 0).
    pub fn is_subagent(&self) -> bool {
        self.metadata.parent_conversation_id.is_some() || self.metadata.nesting_depth > 0
    }

    /// Earliest timestamp recorded (trajectory `created_at`, else first step `created_at`).
    pub fn started_at(&self) -> Option<DateTime<Utc>> {
        self.metadata
            .created_at
            .or_else(|| self.steps.iter().find_map(|s| s.metadata.created_at))
    }

    /// Latest timestamp recorded across steps (falling back to `started_at`).
    pub fn last_activity(&self) -> Option<DateTime<Utc>> {
        self.steps
            .iter()
            .filter_map(|s| s.metadata.created_at)
            .max()
            .or_else(|| self.started_at())
    }

    /// First non-empty user message text, if any.
    pub fn first_user_text(&self) -> Option<String> {
        self.steps.iter().find_map(|s| match &s.body {
            StepBody::UserInput { text } if !text.trim().is_empty() => Some(text.clone()),
            _ => None,
        })
    }
}

/// Decoded `trajectory_metadata_blob` (`CortexTrajectoryMetadata`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TrajectoryMetadata {
    /// Workspace URIs (`file://…`) from field 7 (or fallback field 1.1).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workspace_uris: Vec<String>,
    /// Trajectory creation timestamp (field 2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<DateTime<Utc>>,
    /// Parent conversation UUID for sub-agents (field 5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_conversation_id: Option<String>,
    /// Root conversation UUID (field 6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_conversation_id: Option<String>,
    /// Nesting depth: 0 for top-level, 1+ for sub-agents (field 17).
    #[serde(default)]
    pub nesting_depth: u32,
    /// Project id, e.g. `"default-cli-project"` (field 18).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
}

/// One row from `steps` decoded from `step_payload`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Step {
    pub idx: i64,
    pub step_type: i64,
    pub status: i64,
    pub metadata: StepMetadata,
    /// Error text from payload field 31 / `error_details` column.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_details: Option<String>,
    pub body: StepBody,
}

/// Decoded `CortexStepMetadata` (payload field 5 / `metadata` column).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StepMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call: Option<ToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_usage: Option<ModelUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generator_model: Option<u64>,
}

/// Decoded `ChatToolCall` (planner field 7, or tool step metadata field 4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments_json: String,
}

/// Decoded `ModelUsageStats` (step metadata field 9, or `gen_metadata` chat model field 4).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelUsage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_output_tokens: Option<u64>,
}

impl ModelUsage {
    pub fn is_empty(&self) -> bool {
        self.input_tokens.is_none()
            && self.output_tokens.is_none()
            && self.cache_write_tokens.is_none()
            && self.cache_read_tokens.is_none()
            && self.thinking_output_tokens.is_none()
            && self.response_output_tokens.is_none()
    }
}

/// Decoded body of a `Step` message.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StepBody {
    /// Type 14, payload field 19 (`CortexStepUserInput`).
    UserInput { text: String },
    /// Type 15, payload field 20 (`CortexStepPlannerResponse`).
    PlannerResponse {
        response: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thinking: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tool_calls: Vec<ToolCall>,
    },
    /// Type 101, payload field 114 (`CortexStepSystemMessage`).
    SystemMessage {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message_kind: Option<String>,
    },
    /// Type 132, payload field 140 (generic tool step).
    Tool {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<(String, String)>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<ToolStepResult>,
    },
    /// Type 23, payload field 30 (`CortexStepCheckpoint`): a context compaction.
    Checkpoint(CheckpointBody),
    /// Any step type the reader does not decode; its body is not kept.
    Unknown { step_type: i64 },
    /// A step whose payload or side columns failed to parse; `error` is the
    /// decoder's message. Its body is not kept.
    Undecodable { step_type: i64, error: String },
}

/// Decoded `CortexStepCheckpoint` (payload field 30). Field names are from the
/// descriptor embedded in the `agy` 1.5.20 binary.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointBody {
    /// `session_summary` (5): the model-written summary that replaces the
    /// covered steps in later prompts.
    pub session_summary: String,
    /// `included_step_index_start` (11).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub included_step_index_start: Option<u32>,
    /// `included_step_index_end` (12); equal to the checkpoint's own `idx` in
    /// the one observed sample.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub included_step_index_end: Option<u32>,
    /// Text of each `captured_user_requests` entry (30); every user input
    /// before the checkpoint, in order, in the one observed sample.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub captured_user_requests: Vec<String>,
    /// `render_latest_checkpoint` (24).
    #[serde(default)]
    pub render_latest_checkpoint: bool,
    /// `total_subagent_count` (27), a proto3 `optional` with explicit presence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_subagent_count: Option<u32>,
}

/// Decoded generic tool result (`Step` field 140.2).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ToolStepResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub typed: Option<TypedToolResult>,
}

/// Decoded `google.protobuf.Any` inside `Step` field 140.2.6.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TypedToolResult {
    FileEdit(FileEditResult),
    InvokeSubagent(InvokeSubagentResult),
    Other { type_url: String },
}

/// Decoded `type.googleapis.com/exa.cortex.core.tools.FileEdit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEditResult {
    /// `1` = create, `3` = modify.
    pub kind: u64,
    pub path: String,
    pub lines: Vec<DiffLine>,
}

/// One tagged line inside a `FileEdit` diff (`{1: text, 2: tag}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffLine {
    pub text: String,
    /// `1` = added, `2` = removed, `3` = unchanged.
    pub tag: u64,
}

/// Decoded `type.googleapis.com/exa.cortex.core.tools.InvokeSubagent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvokeSubagentResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    pub child_conversation_id: String,
}

/// Decoded row from `gen_metadata`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GenMetadata {
    pub idx: i64,
    /// Packed step indices produced by this generation (field 2).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub step_indices: Vec<u64>,
    /// Model enum number (`chat_model` field 3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_enum: Option<u64>,
    /// API-style model id (`chat_model` field 19, e.g. `"gemini-3.8-flash-n"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    /// Display name (`chat_model` field 21, e.g. `"Gemini 3.8 Flash (Low)"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_display_name: Option<String>,
    /// Per-generation token usage (`chat_model` field 4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<ModelUsage>,
}

/// Lightweight per-session summary for listing and pickers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionMetadata {
    pub id: String,
    pub db_path: PathBuf,
    pub started_at: Option<DateTime<Utc>>,
    pub last_activity: Option<DateTime<Utc>>,
    pub working_dir: Option<String>,
    pub title: Option<String>,
    pub first_user_message: Option<String>,
    pub step_count: usize,
    pub is_subagent: bool,
    pub parent_conversation_id: Option<String>,
}

/// Strip a `file://` prefix from a workspace URI (decoding `%20` etc. if present).
pub fn strip_file_uri(uri: &str) -> String {
    let raw = uri.strip_prefix("file://").unwrap_or(uri);
    percent_decode_path(raw)
}

/// Turn a filesystem path into a `file://` URI suitable for `trajectory_metadata_blob`.
pub fn to_file_uri(path: &str) -> String {
    if path.starts_with("file://") {
        path.to_string()
    } else if path.starts_with('/') {
        format!("file://{path}")
    } else {
        format!("file:///{path}")
    }
}

fn percent_decode_path(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_and_build_file_uri() {
        assert_eq!(strip_file_uri("file:///Users/ben/proj"), "/Users/ben/proj");
        assert_eq!(
            strip_file_uri("file:///Users/ben/my%20proj"),
            "/Users/ben/my proj"
        );
        assert_eq!(strip_file_uri("/already/path"), "/already/path");
        assert_eq!(to_file_uri("/Users/ben/proj"), "file:///Users/ben/proj");
        assert_eq!(
            to_file_uri("file:///Users/ben/proj"),
            "file:///Users/ben/proj"
        );
    }
}
