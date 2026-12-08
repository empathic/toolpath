//! [`OpencodeProjector`] — maps a [`ConversationView`] back to an
//! opencode [`Session`] (with messages and parts populated).

use std::collections::HashMap;
use std::path::PathBuf;

use serde_json::{Map, Value};
use toolpath_convo::{
    ConversationProjector, ConversationView, ConvoError, Result, Role, ToolInvocation, Turn,
};

use crate::types::{
    AssistantMessage, Message, MessageData, MessagePath, MessageTime, ModelRef, Part, PartData,
    ReasoningPart, Session, StepFinishPart, StepStartPart, TextPart, TimeRange, Tokens, ToolPart,
    ToolRunTime, ToolState, ToolStateCompleted, ToolStateError, UserMessage,
};

const DEFAULT_AGENT: &str = "build";
const DEFAULT_MODEL_PROVIDER: &str = "anthropic";
const DEFAULT_MODEL_ID: &str = "unknown";
const DEFAULT_VERSION: &str = "0.0.0-projected";
/// The step-finish `reason` for a turn with no stop reason that ended on text, and on tool calls.
const DEFAULT_FINISH: &str = "stop";
const DEFAULT_FINISH_TOOL_CALLS: &str = "tool-calls";

/// Values this writer invents because opencode needs them and the view does not carry them,
/// as `(key, value)` in the written session (provider and model only when the turn has none).
/// The step-finish `reason` of a turn with no stop reason is `stop`, or `tool-calls` when the
/// turn ended in tool calls; that value depends on the turn, so it is not in this table. The
/// baseline checks each entry is really written (`crates/toolpath-goldens/tests/contract.rs`).
pub const SYNTHESIZED: &[(&str, &str)] = &[
    ("providerID", DEFAULT_MODEL_PROVIDER),
    ("modelID", DEFAULT_MODEL_ID),
    ("version", DEFAULT_VERSION),
];

#[derive(Debug, Clone, Default)]
pub struct OpencodeProjector {
    pub project_id: Option<String>,
    pub directory: Option<PathBuf>,
    pub workspace_id: Option<String>,
    pub agent: Option<String>,
    pub default_model_provider: Option<String>,
    pub default_model_id: Option<String>,
    pub version: Option<String>,
    pub slug: Option<String>,
    pub title: Option<String>,
}

impl OpencodeProjector {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_project_id(mut self, id: impl Into<String>) -> Self {
        self.project_id = Some(id.into());
        self
    }

    pub fn with_directory(mut self, dir: impl Into<PathBuf>) -> Self {
        self.directory = Some(dir.into());
        self
    }

    pub fn with_workspace_id(mut self, id: impl Into<String>) -> Self {
        self.workspace_id = Some(id.into());
        self
    }

    pub fn with_agent(mut self, agent: impl Into<String>) -> Self {
        self.agent = Some(agent.into());
        self
    }

    pub fn with_version(mut self, v: impl Into<String>) -> Self {
        self.version = Some(v.into());
        self
    }

    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }
}

impl ConversationProjector for OpencodeProjector {
    type Output = Session;

    fn project(&self, view: &ConversationView) -> Result<Session> {
        project_view(self, view).map_err(ConvoError::Provider)
    }
}

fn project_view(
    cfg: &OpencodeProjector,
    view: &ConversationView,
) -> std::result::Result<Session, String> {
    let directory = cfg
        .directory
        .clone()
        .or_else(|| {
            view.turns()
                .find_map(|t| t.environment.as_ref()?.working_dir.clone())
                .map(PathBuf::from)
        })
        .unwrap_or_else(|| PathBuf::from("/"));

    let project_id = cfg
        .project_id
        .clone()
        .unwrap_or_else(|| derive_project_id(&directory));

    let agent = cfg
        .agent
        .clone()
        .unwrap_or_else(|| DEFAULT_AGENT.to_string());
    let version = cfg
        .version
        .clone()
        .unwrap_or_else(|| DEFAULT_VERSION.to_string());

    let time_created = view
        .started_at
        .map(|t| t.timestamp_millis())
        .or_else(|| {
            view.turns()
                .next()
                .and_then(|t| parse_timestamp_ms(&t.timestamp))
        })
        .unwrap_or(0);

    let session_id = if view.id.starts_with("ses_") {
        view.id.clone()
    } else {
        mint_session_id(&view.id, time_created)
    };
    let time_updated = view
        .last_activity
        .map(|t| t.timestamp_millis())
        .or_else(|| {
            view.turns()
                .last()
                .and_then(|t| parse_timestamp_ms(&t.timestamp))
        })
        .unwrap_or(time_created);

    let title = cfg
        .title
        .clone()
        .or_else(|| {
            view.turns()
                .filter(|t| matches!(t.role, Role::User))
                .map(|t| t.text.as_str())
                .find(|t| !t.is_empty() && !is_system_envelope(t))
                .map(truncate_title)
        })
        .unwrap_or_else(|| "Projected session".to_string());

    let slug = cfg.slug.clone().unwrap_or_else(|| slugify(&title));

    let mut messages: Vec<Message> = Vec::new();
    let mut prev_msg_id: Option<String> = None;
    let mut counter: u32 = 0;

    let default_provider = cfg
        .default_model_provider
        .clone()
        .unwrap_or_else(|| DEFAULT_MODEL_PROVIDER.to_string());
    let default_model = cfg
        .default_model_id
        .clone()
        .unwrap_or_else(|| DEFAULT_MODEL_ID.to_string());

    // opencode has no system-role message; its place for system text is `UserMessage.system`, on
    // the user message the text precedes. Consecutive system turns join with a blank line.
    let mut pending_system: Option<String> = None;
    // Walk the ordered item stream. Only turns project to messages;
    // events (including `part.compaction` boundaries) have no opencode
    // message form on the return path and are dropped.
    for turn in view.turns() {
        match turn.role {
            Role::User => {
                let mut msg = build_user_message(
                    turn,
                    &session_id,
                    &mut counter,
                    &agent,
                    &default_provider,
                    &default_model,
                );
                if let MessageData::User(u) = &mut msg.data {
                    u.system = pending_system.take();
                }
                prev_msg_id = Some(msg.id.clone());
                messages.push(msg);
            }
            Role::Assistant => {
                let parent = prev_msg_id.clone().unwrap_or_else(|| {
                    mint_message_id(
                        &session_id,
                        counter,
                        parse_timestamp_ms(&turn.timestamp).unwrap_or(0),
                    )
                });
                let msg = build_assistant_message(
                    turn,
                    &session_id,
                    &mut counter,
                    parent,
                    &directory,
                    &agent,
                    &default_provider,
                    &default_model,
                );
                prev_msg_id = Some(msg.id.clone());
                messages.push(msg);
            }
            Role::System => {
                if !turn.text.is_empty() {
                    match &mut pending_system {
                        Some(s) => {
                            s.push_str("\n\n");
                            s.push_str(&turn.text);
                        }
                        None => pending_system = Some(turn.text.clone()),
                    }
                }
            }
            Role::Other(_) => {}
        }
    }
    // System text with no user message after it rides on the last user message instead.
    if let Some(s) = pending_system
        && let Some(u) = messages.iter_mut().rev().find_map(|m| match &mut m.data {
            MessageData::User(u) => Some(u),
            _ => None,
        })
    {
        u.system = Some(match u.system.take() {
            Some(prev) => format!("{prev}\n\n{s}"),
            None => s,
        });
    }

    Ok(Session {
        id: session_id,
        project_id,
        workspace_id: cfg.workspace_id.clone(),
        parent_id: None,
        slug,
        directory,
        title,
        version,
        share_url: None,
        summary_additions: None,
        summary_deletions: None,
        summary_files: None,
        time_created,
        time_updated,
        time_compacting: None,
        time_archived: None,
        messages,
    })
}

fn build_user_message(
    turn: &Turn,
    session_id: &str,
    counter: &mut u32,
    agent: &str,
    default_provider: &str,
    default_model: &str,
) -> Message {
    *counter += 1;
    let time_created = parse_timestamp_ms(&turn.timestamp).unwrap_or(0);
    let msg_id = mint_message_id(session_id, *counter, time_created);

    let opencode_extras = opencode_extras(turn);
    let model = opencode_extras
        .as_ref()
        .and_then(|m| m.get("model"))
        .and_then(|v| serde_json::from_value::<ModelRef>(v.clone()).ok())
        .unwrap_or_else(|| ModelRef {
            provider_id: default_provider.to_string(),
            model_id: default_model.to_string(),
            variant: None,
        });

    let user = UserMessage {
        time: MessageTime {
            created: time_created,
            completed: None,
        },
        agent: agent.to_string(),
        model,
        format: None,
        summary: Some(crate::types::UserSummary {
            title: None,
            body: None,
            diffs: vec![],
            extra: HashMap::new(),
        }),
        system: None,
        tools: None,
        extra: HashMap::new(),
    };

    let mut parts: Vec<Part> = Vec::new();
    if !turn.text.is_empty() {
        *counter += 1;
        parts.push(Part {
            id: mint_part_id(session_id, *counter, time_created),
            message_id: msg_id.clone(),
            session_id: session_id.to_string(),
            time_created,
            time_updated: time_created,
            data: PartData::Text(TextPart {
                text: turn.text.clone(),
                synthetic: None,
                ignored: None,
                time: None,
                metadata: None,
                extra: HashMap::new(),
            }),
        });
    }

    Message {
        id: msg_id,
        session_id: session_id.to_string(),
        time_created,
        time_updated: time_created,
        data: MessageData::User(user),
        parts,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_assistant_message(
    turn: &Turn,
    session_id: &str,
    counter: &mut u32,
    parent_id: String,
    cwd: &std::path::Path,
    agent: &str,
    default_provider: &str,
    default_model: &str,
) -> Message {
    *counter += 1;
    let time_created = parse_timestamp_ms(&turn.timestamp).unwrap_or(0);
    let msg_id = mint_message_id(session_id, *counter, time_created);

    let extras = opencode_extras(turn);
    let provider_id = extras
        .as_ref()
        .and_then(|m| m.get("providerID"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| default_provider.to_string());
    let model_id = turn
        .model
        .clone()
        .or_else(|| {
            extras
                .as_ref()
                .and_then(|m| m.get("modelID"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| default_model.to_string());

    let tokens = turn
        .token_usage
        .as_ref()
        .map(|u| {
            let input = u.input_tokens.unwrap_or(0) as u64;
            let output = u.output_tokens.unwrap_or(0) as u64;
            let cache_read = u.cache_read_tokens.unwrap_or(0) as u64;
            let cache_write = u.cache_write_tokens.unwrap_or(0) as u64;
            Tokens {
                total: Some(input + output + cache_read + cache_write),
                input,
                output,
                reasoning: 0,
                cache: crate::types::TokenCache {
                    read: cache_read,
                    write: cache_write,
                },
            }
        })
        .unwrap_or_default();

    let assistant = AssistantMessage {
        parent_id,
        time: MessageTime {
            created: time_created,
            completed: Some(time_created),
        },
        error: None,
        agent: agent.to_string(),
        // Required by opencode's schema (deprecated but still validated).
        mode: Some(agent.to_string()),
        model_id: model_id.clone(),
        provider_id: provider_id.clone(),
        path: MessagePath {
            cwd: cwd.to_path_buf(),
            root: cwd.to_path_buf(),
        },
        summary: None,
        cost: 0.0,
        tokens: tokens.clone(),
        structured: None,
        variant: None,
        finish: turn.stop_reason.clone(),
        extra: HashMap::new(),
    };

    let mut parts: Vec<Part> = Vec::new();
    let snapshot = extras
        .as_ref()
        .and_then(|m| m.get("snapshots"))
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_str)
        .map(str::to_string);

    *counter += 1;
    parts.push(Part {
        id: mint_part_id(session_id, *counter, time_created),
        message_id: msg_id.clone(),
        session_id: session_id.to_string(),
        time_created,
        time_updated: time_created,
        data: PartData::StepStart(StepStartPart {
            snapshot: snapshot.clone(),
            extra: HashMap::new(),
        }),
    });

    if let Some(thinking) = &turn.thinking
        && !thinking.is_empty()
    {
        *counter += 1;
        parts.push(Part {
            id: mint_part_id(session_id, *counter, time_created),
            message_id: msg_id.clone(),
            session_id: session_id.to_string(),
            time_created,
            time_updated: time_created,
            data: PartData::Reasoning(ReasoningPart {
                text: thinking.clone(),
                time: Some(TimeRange {
                    start: time_created,
                    end: Some(time_created),
                }),
                metadata: None,
                extra: HashMap::new(),
            }),
        });
    }

    if !turn.text.is_empty() {
        *counter += 1;
        parts.push(Part {
            id: mint_part_id(session_id, *counter, time_created),
            message_id: msg_id.clone(),
            session_id: session_id.to_string(),
            time_created,
            time_updated: time_created,
            data: PartData::Text(TextPart {
                text: turn.text.clone(),
                synthetic: None,
                ignored: None,
                time: Some(TimeRange {
                    start: time_created,
                    end: Some(time_created),
                }),
                metadata: None,
                extra: HashMap::new(),
            }),
        });
    }

    for tu in &turn.tool_uses {
        *counter += 1;
        let part_id = mint_part_id(session_id, *counter, time_created);
        parts.push(Part {
            id: part_id,
            message_id: msg_id.clone(),
            session_id: session_id.to_string(),
            time_created,
            time_updated: time_created,
            data: PartData::Tool(build_tool_part(tu, time_created)),
        });
    }

    *counter += 1;
    parts.push(Part {
        id: mint_part_id(session_id, *counter, time_created),
        message_id: msg_id.clone(),
        session_id: session_id.to_string(),
        time_created,
        time_updated: time_created,
        data: PartData::StepFinish(StepFinishPart {
            // The turn's own reason; else what opencode itself writes: `tool-calls` when the
            // turn ended in tool calls, `stop` when it ended on text.
            reason: turn.stop_reason.clone().unwrap_or_else(|| {
                if turn.tool_uses.is_empty() {
                    DEFAULT_FINISH.to_string()
                } else {
                    DEFAULT_FINISH_TOOL_CALLS.to_string()
                }
            }),
            snapshot,
            cost: 0.0,
            tokens,
            extra: HashMap::new(),
        }),
    });

    Message {
        id: msg_id,
        session_id: session_id.to_string(),
        time_created,
        time_updated: time_created,
        data: MessageData::Assistant(assistant),
        parts,
    }
}

fn build_tool_part(tu: &ToolInvocation, time_created: i64) -> ToolPart {
    let tool_name = native_tool_name(tu);
    let input = normalize_tool_input(&tool_name, &tu.input);
    let title = synthesize_title(&tool_name, &input);

    let state = match &tu.result {
        Some(r) if r.is_error => ToolState::Error(ToolStateError {
            input,
            error: r.content.clone(),
            metadata: None,
            time: ToolRunTime {
                start: time_created,
                end: time_created,
                compacted: None,
            },
        }),
        Some(r) => {
            let metadata = synthesize_metadata(&tool_name, &r.content, &input);
            ToolState::Completed(ToolStateCompleted {
                input,
                output: r.content.clone(),
                title: title.clone(),
                metadata,
                time: ToolRunTime {
                    start: time_created,
                    end: time_created,
                    compacted: None,
                },
                attachments: None,
            })
        }
        None => ToolState::Completed(ToolStateCompleted {
            input,
            output: String::new(),
            title: title.clone(),
            metadata: Value::Object(Map::new()),
            time: ToolRunTime {
                start: time_created,
                end: time_created,
                compacted: None,
            },
            attachments: None,
        }),
    };

    ToolPart {
        tool: tool_name,
        call_id: tu.id.clone(),
        state,
        metadata: None,
        extra: HashMap::new(),
    }
}

fn native_tool_name(tu: &ToolInvocation) -> String {
    if crate::provider::tool_category(&tu.name).is_some() {
        return tu.name.clone();
    }
    if let Some(cat) = tu.category
        && let Some(remap) = crate::provider::native_name(cat, &tu.input)
    {
        return remap.to_string();
    }
    tu.name.clone()
}

fn synthesize_title(tool: &str, input: &Value) -> String {
    match tool {
        "bash" => input
            .get("description")
            .and_then(Value::as_str)
            .or_else(|| input.get("command").and_then(Value::as_str))
            .unwrap_or("")
            .to_string(),
        "read" | "edit" | "write" => input
            .get("filePath")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        "grep" => input
            .get("pattern")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        "glob" => input
            .get("pattern")
            .or_else(|| input.get("path"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        _ => String::new(),
    }
}

/// Map Claude/Codex-shape arg keys onto opencode's camelCase vocabulary
/// — opencode's TUI reads `filePath`, `oldString`, `newString` and shows
/// "preparing edit..." when those are missing.
fn normalize_tool_input(tool: &str, input: &Value) -> Value {
    let Some(obj) = input.as_object() else {
        return input.clone();
    };
    let rename = |obj: &mut Map<String, Value>, from: &str, to: &str| {
        if obj.contains_key(to) {
            return;
        }
        if let Some(v) = obj.remove(from) {
            obj.insert(to.to_string(), v);
        }
    };
    let mut out = obj.clone();
    match tool {
        "read" => {
            rename(&mut out, "file_path", "filePath");
        }
        "write" => {
            rename(&mut out, "file_path", "filePath");
        }
        "edit" => {
            rename(&mut out, "file_path", "filePath");
            rename(&mut out, "old_string", "oldString");
            rename(&mut out, "new_string", "newString");
        }
        _ => {}
    }
    Value::Object(out)
}

fn synthesize_metadata(tool: &str, output: &str, input: &Value) -> Value {
    let mut m = Map::new();
    match tool {
        "bash" => {
            m.insert("output".to_string(), Value::String(output.to_string()));
            m.insert("exit".to_string(), Value::Number(0.into()));
            m.insert("truncated".to_string(), Value::Bool(false));
        }
        "edit" => {
            m.insert("diagnostics".to_string(), Value::Object(Map::new()));
            if let Some(diff) = synthesize_edit_diff(input) {
                m.insert("diff".to_string(), Value::String(diff));
            }
        }
        "write" => {
            m.insert("diagnostics".to_string(), Value::Object(Map::new()));
        }
        "read" => {
            m.insert("diagnostics".to_string(), Value::Object(Map::new()));
        }
        _ => {}
    }
    Value::Object(m)
}

fn synthesize_edit_diff(input: &Value) -> Option<String> {
    let path = input.get("filePath").and_then(Value::as_str)?;
    let old = input.get("oldString").and_then(Value::as_str)?;
    let new_s = input.get("newString").and_then(Value::as_str)?;
    let old_lines: Vec<&str> = if old.is_empty() {
        vec![]
    } else {
        old.split('\n').collect()
    };
    let new_lines: Vec<&str> = if new_s.is_empty() {
        vec![]
    } else {
        new_s.split('\n').collect()
    };
    let old_count = old_lines.len();
    let new_count = new_lines.len();
    let old_start = if old_count == 0 { 0 } else { 1 };
    let new_start = if new_count == 0 { 0 } else { 1 };
    let mut out = String::new();
    out.push_str(&format!("Index: {}\n", path));
    out.push_str("===================================================================\n");
    out.push_str(&format!("--- {}\n", path));
    out.push_str(&format!("+++ {}\n", path));
    out.push_str(&format!(
        "@@ -{},{} +{},{} @@\n",
        old_start, old_count, new_start, new_count
    ));
    for line in &old_lines {
        out.push_str(&format!("-{}\n", line));
    }
    for line in &new_lines {
        out.push_str(&format!("+{}\n", line));
    }
    Some(out)
}

fn opencode_extras(_turn: &Turn) -> Option<&'static Map<String, Value>> {
    None
}

/// Session ids sort newest-first in opencode (`Identifier.descending`).
fn mint_session_id(seed: &str, time_ms: i64) -> String {
    mint_id("ses", true, time_ms, 1, seed)
}

fn mint_message_id(session_id: &str, n: u32, time_ms: i64) -> String {
    mint_id(
        "msg",
        false,
        time_ms,
        n,
        &format!("{}-msg-{}", session_id, n),
    )
}

fn mint_part_id(session_id: &str, n: u32, time_ms: i64) -> String {
    mint_id(
        "prt",
        false,
        time_ms,
        n,
        &format!("{}-prt-{}", session_id, n),
    )
}

const ID_TAIL_LEN: usize = 14;
const BASE62: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// Mint an id in opencode's own shape (`packages/opencode/src/id/id.ts`):
/// `<prefix>_` + 12 hex chars of the 48-bit value `time_ms * 4096 +
/// counter` (bit-inverted when `descending`) + 14 base62 chars.
/// opencode draws the tail from `randomBytes`; we draw it from the
/// SHA-1 of `seed` so projections stay deterministic.
///
/// The shape matters beyond cosmetics: OpenCode Zen's free tier rejects
/// requests whose `x-opencode-session` header is not an opencode-shaped
/// id (`403 FreeTierError`, "can only be used from within OpenCode"),
/// and opencode sends the session id — and a message id as
/// `x-opencode-request` — on every Zen call. Using the real counter
/// also makes ids monotonic within one millisecond, which is how
/// opencode orders parts within a message.
fn mint_id(prefix: &str, descending: bool, time_ms: i64, counter: u32, seed: &str) -> String {
    use sha1::{Digest, Sha1};
    const MASK48: u64 = (1 << 48) - 1;
    let mut value = (time_ms.max(0) as u64)
        .wrapping_mul(4096)
        .wrapping_add(u64::from(counter) & 0xfff)
        & MASK48;
    if descending {
        value = !value & MASK48;
    }
    let mut h = Sha1::new();
    h.update(seed.as_bytes());
    let digest = h.finalize();
    let tail: String = digest[..ID_TAIL_LEN]
        .iter()
        .map(|b| BASE62[usize::from(*b) % BASE62.len()] as char)
        .collect();
    format!("{}_{:012x}{}", prefix, value, tail)
}

fn parse_timestamp_ms(ts: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(ts)
        .ok()
        .map(|dt| dt.timestamp_millis())
}

fn truncate_title(text: &str) -> String {
    let trimmed = text.trim();
    let first_line = trimmed.lines().next().unwrap_or("").trim();
    first_line.chars().take(120).collect()
}

fn is_system_envelope(text: &str) -> bool {
    let trimmed = text.trim_start();
    trimmed.starts_with('<') && trimmed.contains('>')
}

fn slugify(title: &str) -> String {
    let mut out = String::new();
    let mut last_dash = true;
    for c in title.chars().take(60) {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "session".to_string()
    } else {
        trimmed
    }
}

/// Best-effort fallback when the caller hasn't supplied a project_id.
/// Real opencode keys this off the first-root-commit SHA; for projected
/// sessions we use the SHA-1 of the worktree path as a stable
/// substitute.
fn derive_project_id(directory: &std::path::Path) -> String {
    stable_hex40(directory.to_string_lossy().as_bytes())
}

fn stable_hex40(seed: &[u8]) -> String {
    use sha1::{Digest, Sha1};
    let mut h = Sha1::new();
    h.update(seed);
    hex::encode(h.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use toolpath_convo::{ToolCategory, ToolInvocation, ToolResult};

    fn user_turn(text: &str) -> Turn {
        Turn {
            provider: None,
            id: "u1".into(),
            parent_id: None,
            group_id: None,
            role: Role::User,
            timestamp: "2026-04-21T12:00:00.000Z".into(),
            text: text.into(),
            thinking: None,
            thinking_signature: None,
            tool_uses: vec![],
            model: None,
            stop_reason: None,
            token_usage: None,
            attributed_token_usage: None,
            environment: None,
            delegations: vec![],
            file_mutations: Vec::new(),
        }
    }

    fn assistant_turn(text: &str) -> Turn {
        Turn {
            provider: None,
            id: "a1".into(),
            parent_id: None,
            group_id: None,
            role: Role::Assistant,
            timestamp: "2026-04-21T12:00:01.000Z".into(),
            text: text.into(),
            thinking: None,
            thinking_signature: None,
            tool_uses: vec![],
            model: Some("claude-sonnet-4-6".into()),
            stop_reason: Some("stop".into()),
            token_usage: None,
            attributed_token_usage: None,
            environment: None,
            delegations: vec![],
            file_mutations: Vec::new(),
        }
    }

    fn view_with(turns: Vec<Turn>) -> ConversationView {
        ConversationView {
            id: "session-uuid".into(),
            started_at: None,
            last_activity: None,
            items: turns.into_iter().map(toolpath_convo::Item::Turn).collect(),
            total_usage: None,
            provider_id: Some("opencode".into()),
            files_changed: vec![],
            session_ids: vec![],
            ..Default::default()
        }
    }

    #[test]
    fn empty_view_yields_session_with_no_messages() {
        let s = OpencodeProjector::default()
            .project(&view_with(vec![]))
            .unwrap();
        assert!(s.id.starts_with("ses_"));
        assert!(s.messages.is_empty());
    }

    #[test]
    fn user_turn_becomes_user_message_with_text_part() {
        let s = OpencodeProjector::default()
            .project(&view_with(vec![user_turn("hello")]))
            .unwrap();
        assert_eq!(s.messages.len(), 1);
        let m = &s.messages[0];
        assert!(m.id.starts_with("msg_"));
        assert!(matches!(m.data, MessageData::User(_)));
        assert_eq!(m.parts.len(), 1);
        match &m.parts[0].data {
            PartData::Text(t) => assert_eq!(t.text, "hello"),
            _ => panic!("expected Text"),
        }
    }

    #[test]
    fn assistant_turn_emits_step_start_text_step_finish() {
        let s = OpencodeProjector::default()
            .project(&view_with(vec![assistant_turn("done")]))
            .unwrap();
        assert_eq!(s.messages.len(), 1);
        let kinds: Vec<&str> = s.messages[0].parts.iter().map(|p| p.data.kind()).collect();
        assert_eq!(kinds, vec!["step-start", "text", "step-finish"]);
    }

    #[test]
    fn tool_call_lands_as_tool_part() {
        let mut t = assistant_turn("");
        t.tool_uses = vec![ToolInvocation {
            id: "call_x".into(),
            name: "Bash".into(),
            input: json!({"command": "ls"}),
            result: Some(ToolResult {
                content: "out\n".into(),
                is_error: false,
            }),
            category: Some(ToolCategory::Shell),
            background: None,
        }];
        let s = OpencodeProjector::default()
            .project(&view_with(vec![t]))
            .unwrap();
        let parts = &s.messages[0].parts;
        let tool_part = parts
            .iter()
            .find(|p| matches!(p.data, PartData::Tool(_)))
            .expect("tool part");
        match &tool_part.data {
            PartData::Tool(tp) => {
                assert_eq!(tp.tool, "bash");
                assert_eq!(tp.call_id, "call_x");
                match &tp.state {
                    ToolState::Completed(c) => {
                        assert_eq!(c.output, "out\n");
                        assert_eq!(c.input["command"], "ls");
                        assert_eq!(c.metadata["exit"], 0);
                    }
                    _ => panic!("expected completed state"),
                }
            }
            _ => panic!("expected tool part"),
        }
    }

    #[test]
    fn errored_tool_use_produces_error_state() {
        let mut t = assistant_turn("");
        t.tool_uses = vec![ToolInvocation {
            id: "c".into(),
            name: "bash".into(),
            input: json!({"command": "false"}),
            result: Some(ToolResult {
                content: "exit 1".into(),
                is_error: true,
            }),
            category: Some(ToolCategory::Shell),
            background: None,
        }];
        let s = OpencodeProjector::default()
            .project(&view_with(vec![t]))
            .unwrap();
        let tp = s.messages[0]
            .parts
            .iter()
            .find_map(|p| match &p.data {
                PartData::Tool(tp) => Some(tp),
                _ => None,
            })
            .unwrap();
        assert!(matches!(tp.state, ToolState::Error(_)));
    }

    #[test]
    fn foreign_tool_name_remaps_via_category() {
        let mut t = assistant_turn("");
        t.tool_uses = vec![ToolInvocation {
            id: "c".into(),
            name: "Edit".into(),
            input: json!({"file_path": "x.rs", "old_string": "a", "new_string": "b"}),
            result: None,
            category: Some(ToolCategory::FileWrite),
            background: None,
        }];
        let s = OpencodeProjector::default()
            .project(&view_with(vec![t]))
            .unwrap();
        let tp = s.messages[0]
            .parts
            .iter()
            .find_map(|p| match &p.data {
                PartData::Tool(tp) => Some(tp),
                _ => None,
            })
            .unwrap();
        assert_eq!(tp.tool, "edit");
    }

    #[test]
    fn assistant_thinking_emits_reasoning_part() {
        let mut t = assistant_turn("ok");
        t.thinking = Some("considering options".into());
        let s = OpencodeProjector::default()
            .project(&view_with(vec![t]))
            .unwrap();
        let kinds: Vec<&str> = s.messages[0].parts.iter().map(|p| p.data.kind()).collect();
        assert_eq!(
            kinds,
            vec!["step-start", "reasoning", "text", "step-finish"]
        );
    }

    /// Decode the 48-bit time field of an opencode id back to millis
    /// (`Identifier.timestamp`), inverting first for descending ids.
    fn id_millis(id: &str, descending: bool) -> i64 {
        let hex = &id[id.find('_').unwrap() + 1..][..12];
        let mut v = u64::from_str_radix(hex, 16).unwrap();
        if descending {
            v = !v & ((1 << 48) - 1);
        }
        (v / 4096) as i64
    }

    fn assert_opencode_shape(id: &str, prefix: &str) {
        let body = id.strip_prefix(&format!("{prefix}_")).expect("prefix");
        assert_eq!(body.len(), 26, "{id}: opencode ids are prefix + 26 chars");
        assert!(
            body[..12].bytes().all(|b| b.is_ascii_hexdigit()),
            "{id}: 12-hex time field"
        );
        assert!(
            body[12..].bytes().all(|b| b.is_ascii_alphanumeric()),
            "{id}: 14 base62 chars"
        );
    }

    #[test]
    fn minted_ids_have_opencode_shape_and_encode_time() {
        let mut a = assistant_turn("ok");
        a.thinking = Some("hm".into());
        let s = OpencodeProjector::default()
            .project(&view_with(vec![user_turn("hi"), a]))
            .unwrap();
        let user_ms = parse_timestamp_ms("2026-04-21T12:00:00.000Z").unwrap();
        let asst_ms = parse_timestamp_ms("2026-04-21T12:00:01.000Z").unwrap();
        assert_eq!(s.time_created, user_ms);
        // `ms * 4096 + counter` is kept to 48 bits, so the recoverable
        // time is `ms mod 2^36` — exactly as for opencode's own ids.
        let user_ms = user_ms & ((1 << 36) - 1);
        let asst_ms = asst_ms & ((1 << 36) - 1);

        assert_opencode_shape(&s.id, "ses");
        assert_eq!(id_millis(&s.id, true), user_ms, "session time = first turn");

        assert_opencode_shape(&s.messages[0].id, "msg");
        assert_eq!(id_millis(&s.messages[0].id, false), user_ms);
        assert_opencode_shape(&s.messages[1].id, "msg");
        assert_eq!(id_millis(&s.messages[1].id, false), asst_ms);
        assert!(
            s.messages[0].id < s.messages[1].id,
            "message ids sort by time"
        );

        // Parts of one message share a timestamp; the counter keeps their
        // ids in creation order, which is how opencode orders parts.
        let part_ids: Vec<&str> = s.messages[1].parts.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(part_ids.len(), 4);
        for p in &part_ids {
            assert_opencode_shape(p, "prt");
            assert_eq!(id_millis(p, false), asst_ms);
        }
        assert!(part_ids.windows(2).all(|w| w[0] < w[1]), "{part_ids:?}");
    }

    #[test]
    fn minted_ids_are_deterministic_and_distinct() {
        let view = view_with(vec![user_turn("hi"), assistant_turn("ok")]);
        let a = OpencodeProjector::default().project(&view).unwrap();
        let b = OpencodeProjector::default().project(&view).unwrap();
        assert_eq!(a.id, b.id);
        let ids_a: Vec<String> = a
            .messages
            .iter()
            .flat_map(|m| std::iter::once(m.id.clone()).chain(m.parts.iter().map(|p| p.id.clone())))
            .collect();
        let ids_b: Vec<String> = b
            .messages
            .iter()
            .flat_map(|m| std::iter::once(m.id.clone()).chain(m.parts.iter().map(|p| p.id.clone())))
            .collect();
        assert_eq!(ids_a, ids_b);
        let mut dedup = ids_a.clone();
        dedup.sort();
        dedup.dedup();
        assert_eq!(dedup.len(), ids_a.len(), "ids are distinct");
    }

    #[test]
    fn ses_prefixed_view_id_is_kept_verbatim() {
        let mut view = view_with(vec![user_turn("hi")]);
        view.id = "ses_ebf0d2752ffeyUbSD2NMGoLbai".into();
        let s = OpencodeProjector::default().project(&view).unwrap();
        assert_eq!(s.id, "ses_ebf0d2752ffeyUbSD2NMGoLbai");
    }

    #[test]
    fn assistant_parent_id_chains_to_prior_user_message() {
        let s = OpencodeProjector::default()
            .project(&view_with(vec![user_turn("hi"), assistant_turn("ok")]))
            .unwrap();
        let user_id = s.messages[0].id.clone();
        match &s.messages[1].data {
            MessageData::Assistant(a) => assert_eq!(a.parent_id, user_id),
            _ => panic!("expected assistant"),
        }
    }
}
