//! Vibe's stored session format, read leniently.
//!
//! A session is a folder holding two files
//! (`vibe/core/session/session_index.py`: `METADATA_FILENAME`,
//! `MESSAGES_FILENAME`):
//!
//! - `meta.json`, one JSON object (`SessionMetadata`,
//!   `vibe/core/types.py`): `session_id`, `parent_session_id`,
//!   `start_time`, `end_time`, `git_commit`, `git_branch`, `environment`
//!   (with `working_directory`), `origin_directory`, `username`,
//!   `child_sessions`, `title`, `config` (with `active_model`,
//!   `model_name`) and more.
//! - `messages.jsonl`, one JSON object per line, each an `LLMMessage`
//!   (`vibe/core/types.py`): `role` (`system`, `user`, `assistant`,
//!   `tool`), `content`, `reasoning_content`, `tool_calls`, `name`,
//!   `tool_call_id`, `tool_result`, `message_id`, `input_text`,
//!   `images`, `injected`, `manual_shell`, `context_boundary`.
//!
//! Everything is parsed from [`serde_json::Value`] by hand so a field
//! Vibe adds later is skipped rather than failing the whole session.

use chrono::{DateTime, Local, NaiveDateTime, TimeZone, Utc};
use serde_json::Value;

/// One Vibe session: `meta.json` plus its decoded `messages.jsonl`.
#[derive(Debug, Clone, Default)]
pub struct VibeSession {
    /// `session_id` from `meta.json`.
    pub id: String,
    /// Parent session id (subagent sessions).
    pub parent_session_id: Option<String>,
    /// Session title, when one was set.
    pub title: Option<String>,
    /// `start_time`.
    pub start_time: Option<DateTime<Utc>>,
    /// `end_time`.
    pub end_time: Option<DateTime<Utc>>,
    /// `environment.working_directory`: where the session works now.
    pub working_dir: Option<String>,
    /// `origin_directory`: where the session began, when it moved.
    pub origin_directory: Option<String>,
    /// `git_commit`.
    pub git_commit: Option<String>,
    /// `git_branch`.
    pub git_branch: Option<String>,
    /// `username`.
    pub username: Option<String>,
    /// The model: `config.active_model` (an alias) when recorded, else
    /// `config.model_name`.
    pub model: Option<String>,
    /// Subagent sessions this one spawned (`child_sessions`).
    pub child_sessions: Vec<ChildSession>,
    /// Messages in order, system messages excluded.
    pub messages: Vec<Message>,
    /// Lines of `messages.jsonl` that were not JSON objects and were
    /// skipped.
    pub skipped_lines: usize,
}

/// `ChildSessionLink`: a subagent session spawned by a tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildSession {
    /// The child's session id.
    pub session_id: String,
    /// Id of the `task` tool call that spawned it.
    pub tool_call_id: String,
    /// Agent name.
    pub agent: String,
}

/// A message role (`Role`, `vibe/core/types.py`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// `system` (never kept: Vibe's loader drops these).
    System,
    /// `user`.
    User,
    /// `assistant`.
    Assistant,
    /// `tool`: the result of one tool call.
    Tool,
    /// Any other string.
    Unknown,
}

/// One `messages.jsonl` line.
#[derive(Debug, Clone)]
pub struct Message {
    /// `role` (a missing role is `assistant`, as Vibe reads it).
    pub role: Role,
    /// `content`, a string or the joined `text` of a list of parts.
    pub content: String,
    /// `input_text`: the user's own words, when `content` carries more.
    pub input_text: Option<String>,
    /// `reasoning_content`.
    pub reasoning: Option<String>,
    /// `tool_calls`.
    pub tool_calls: Vec<ToolCall>,
    /// `name` (on tool messages: the tool's name).
    pub name: Option<String>,
    /// `tool_call_id` (on tool messages).
    pub tool_call_id: Option<String>,
    /// `tool_result`, when present.
    pub tool_result: Option<ToolResultInfo>,
    /// `message_id`.
    pub message_id: Option<String>,
    /// Number of `images` attached.
    pub image_count: usize,
    /// `injected`: the harness, not the model or the user, wrote it.
    pub injected: bool,
    /// `manual_shell`: a command the user ran with `!`.
    pub manual_shell: Option<ManualShell>,
    /// `context_boundary` (only `"compaction"` exists).
    pub context_boundary: Option<String>,
}

/// One entry of `tool_calls`.
#[derive(Debug, Clone)]
pub struct ToolCall {
    /// `id`.
    pub id: Option<String>,
    /// `function.name`.
    pub name: String,
    /// `function.arguments`, a JSON string, parsed. `Value::String` when
    /// it was not valid JSON, `Value::Null` when absent.
    pub arguments: Value,
}

/// The parts of `PersistedToolResult` this crate uses.
#[derive(Debug, Clone, Default)]
pub struct ToolResultInfo {
    /// `cancelled`.
    pub cancelled: bool,
    /// `presentation.display.success`, when recorded.
    pub success: Option<bool>,
}

/// `ManualShellContext`.
#[derive(Debug, Clone)]
pub struct ManualShell {
    /// The command the user ran.
    pub command: String,
    /// Exit code.
    pub exit_code: Option<i64>,
    /// Combined output.
    pub output_text: String,
}

// ── Parsing ──────────────────────────────────────────────────────────

fn s(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string)
}

/// Parse a Vibe timestamp. RFC 3339 is read as is; a value with no
/// offset is local time, as `_convert_to_utc_iso` in
/// `vibe/core/session/session_index.py` treats it.
pub fn parse_time(text: &str) -> Option<DateTime<Utc>> {
    if let Ok(t) = DateTime::parse_from_rfc3339(text) {
        return Some(t.with_timezone(&Utc));
    }
    let naive = NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f")
        .or_else(|_| NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S%.f"))
        .ok()?;
    Local
        .from_local_datetime(&naive)
        .earliest()
        .map(|t| t.with_timezone(&Utc))
}

fn time(v: &Value, key: &str) -> Option<DateTime<Utc>> {
    v.get(key).and_then(Value::as_str).and_then(parse_time)
}

/// `Content` (`vibe/core/types.py`): a string, or a list of parts whose
/// `text` strings are joined with newlines.
fn content_text(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(t)) => t.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn parse_role(v: &Value) -> Role {
    match v.get("role") {
        None | Some(Value::Null) => Role::Assistant,
        Some(Value::String(r)) => match r.as_str() {
            "system" => Role::System,
            "user" => Role::User,
            "assistant" => Role::Assistant,
            "tool" => Role::Tool,
            _ => Role::Unknown,
        },
        Some(_) => Role::Unknown,
    }
}

fn parse_tool_call(v: &Value) -> ToolCall {
    let function = v.get("function");
    let arguments = match function.and_then(|f| f.get("arguments")) {
        Some(Value::String(a)) => {
            serde_json::from_str(a).unwrap_or_else(|_| Value::String(a.clone()))
        }
        Some(other) => other.clone(),
        None => Value::Null,
    };
    ToolCall {
        id: s(v, "id"),
        name: function.and_then(|f| s(f, "name")).unwrap_or_default(),
        arguments,
    }
}

fn parse_manual_shell(v: &Value) -> Option<ManualShell> {
    v.as_object()?;
    Some(ManualShell {
        command: s(v, "command")?,
        exit_code: v.get("exit_code").and_then(Value::as_i64),
        output_text: s(v, "output_text").unwrap_or_default(),
    })
}

/// Parse one `messages.jsonl` line already decoded to JSON. `None` when
/// it is not an object.
pub fn parse_message(v: &Value) -> Option<Message> {
    v.as_object()?;
    let tool_result = v
        .get("tool_result")
        .filter(|t| t.is_object())
        .map(|t| ToolResultInfo {
            cancelled: t.get("cancelled").and_then(Value::as_bool).unwrap_or(false),
            success: t
                .get("presentation")
                .and_then(|p| p.get("display"))
                .and_then(|d| d.get("success"))
                .and_then(Value::as_bool),
        });
    Some(Message {
        role: parse_role(v),
        content: content_text(v.get("content")),
        input_text: s(v, "input_text"),
        reasoning: v
            .get("reasoning_content")
            .map(|r| content_text(Some(r)))
            .filter(|r| !r.is_empty()),
        tool_calls: v
            .get("tool_calls")
            .and_then(Value::as_array)
            .map(|calls| calls.iter().map(parse_tool_call).collect())
            .unwrap_or_default(),
        name: s(v, "name"),
        tool_call_id: s(v, "tool_call_id"),
        tool_result,
        message_id: s(v, "message_id"),
        image_count: v
            .get("images")
            .and_then(Value::as_array)
            .map_or(0, Vec::len),
        injected: v.get("injected").and_then(Value::as_bool).unwrap_or(false),
        manual_shell: v.get("manual_shell").and_then(parse_manual_shell),
        context_boundary: s(v, "context_boundary"),
    })
}

/// Listing fields of a `meta.json` object, `None` when it has no
/// `session_id` (Vibe's listing skips those, `_build_info`).
pub(crate) struct Meta {
    pub id: String,
    pub parent_session_id: Option<String>,
    pub title: Option<String>,
    pub start_time: Option<DateTime<Utc>>,
    pub end_time: Option<DateTime<Utc>>,
    pub working_dir: Option<String>,
    pub origin_directory: Option<String>,
    pub git_commit: Option<String>,
    pub git_branch: Option<String>,
    pub username: Option<String>,
    pub model: Option<String>,
    pub child_sessions: Vec<ChildSession>,
}

pub(crate) fn parse_meta(v: &Value) -> Option<Meta> {
    v.as_object()?;
    let id = s(v, "session_id").filter(|i| !i.is_empty())?;
    let config = v.get("config");
    let model = config
        .and_then(|c| s(c, "active_model"))
        .or_else(|| config.and_then(|c| s(c, "model_name")))
        .filter(|m| !m.is_empty());
    Some(Meta {
        id,
        parent_session_id: s(v, "parent_session_id"),
        title: s(v, "title").filter(|t| !t.is_empty()),
        start_time: time(v, "start_time"),
        end_time: time(v, "end_time"),
        working_dir: v
            .get("environment")
            .and_then(|e| s(e, "working_directory"))
            .filter(|w| !w.is_empty()),
        origin_directory: s(v, "origin_directory"),
        git_commit: s(v, "git_commit"),
        git_branch: s(v, "git_branch"),
        username: s(v, "username"),
        model,
        child_sessions: v
            .get("child_sessions")
            .and_then(Value::as_array)
            .map(|links| {
                links
                    .iter()
                    .filter_map(|l| {
                        Some(ChildSession {
                            session_id: s(l, "session_id")?,
                            tool_call_id: s(l, "tool_call_id")?,
                            agent: s(l, "agent").unwrap_or_default(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_user_assistant_and_tool_lines() {
        let u = parse_message(&json!({
            "role": "user",
            "content": [{"text": "a"}, {"text": "b"}],
            "input_text": "typed",
            "message_id": "m1"
        }))
        .unwrap();
        assert_eq!(u.role, Role::User);
        assert_eq!(u.content, "a\nb");
        assert_eq!(u.input_text.as_deref(), Some("typed"));

        let a = parse_message(&json!({
            "content": "hi",
            "reasoning_content": "hmm",
            "tool_calls": [
                {"id": "c1", "type": "function",
                 "function": {"name": "edit", "arguments": "{\"file_path\":\"a.rs\"}"}},
                {"id": "c2", "function": {"name": "bash", "arguments": "not json"}}
            ]
        }))
        .unwrap();
        assert_eq!(a.role, Role::Assistant, "a missing role is assistant");
        assert_eq!(a.reasoning.as_deref(), Some("hmm"));
        assert_eq!(a.tool_calls[0].arguments, json!({"file_path": "a.rs"}));
        assert_eq!(a.tool_calls[1].arguments, json!("not json"));

        let t = parse_message(&json!({
            "role": "tool", "name": "edit", "tool_call_id": "c1", "content": "ok",
            "tool_result": {"output": {}, "cancelled": false,
                "presentation": {"kind": "file_edit", "display": {"success": false}}}
        }))
        .unwrap();
        assert_eq!(t.role, Role::Tool);
        assert_eq!(t.tool_result.unwrap().success, Some(false));

        assert!(parse_message(&json!([1])).is_none());
    }

    #[test]
    fn meta_needs_a_session_id() {
        assert!(parse_meta(&json!({"title": "x"})).is_none());
        let m = parse_meta(&json!({
            "session_id": "abc12345-0000",
            "start_time": "2026-12-15T10:00:00Z",
            "environment": {"working_directory": "/proj"},
            "config": {"model_name": "devstral"},
            "child_sessions": [{"session_id": "c", "tool_call_id": "t", "agent": "explore"}]
        }))
        .unwrap();
        assert_eq!(m.working_dir.as_deref(), Some("/proj"));
        assert_eq!(m.model.as_deref(), Some("devstral"));
        assert_eq!(m.child_sessions.len(), 1);
        assert!(m.start_time.is_some());
    }

    #[test]
    fn parses_offset_and_naive_times() {
        assert_eq!(
            parse_time("2026-12-15T10:00:00Z").unwrap().to_rfc3339(),
            "2026-12-15T10:00:00+00:00"
        );
        assert!(parse_time("2026-12-15T10:00:00.123456").is_some());
        assert!(parse_time("garbage").is_none());
    }
}
