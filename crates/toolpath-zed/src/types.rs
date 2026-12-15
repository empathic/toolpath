//! Zed's stored thread format, read leniently.
//!
//! Each `threads` row holds one `DbThread` (Zed `crates/agent/src/db.rs`)
//! serialized as JSON with a top-level `"version": "0.3.0"` field, either
//! as is (`data_type = "json"`) or zstd-compressed (`data_type = "zstd"`,
//! what Zed writes). Messages are Zed's `Message` enum
//! (`crates/agent/src/thread.rs`) in serde's default externally tagged
//! form:
//!
//! ```json
//! {"User": {"id": "…", "content": [{"Text": "…"}, {"Mention": {"uri": {…}, "content": "…"}}]}}
//! {"Agent": {"content": [{"Text": "…"}, {"Thinking": {"text": "…", "signature": null}},
//!                        {"ToolUse": {"id": "…", "name": "read_file", "raw_input": "…",
//!                                     "input": {"type": "json", "value": {…}},
//!                                     "is_input_complete": true, "thought_signature": null}}],
//!            "tool_results": {"<tool_use_id>": {"tool_use_id": "…", "tool_name": "…",
//!                                               "is_error": false, "content": […], "output": …}},
//!            "reasoning_details": null}}
//! "Resume"
//! {"Compaction": {"Summary": "…"}}
//! ```
//!
//! Everything is parsed from [`serde_json::Value`] by hand so a field
//! Zed adds later, or a content variant this crate does not know, is
//! skipped rather than failing the whole thread.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde_json::Value;

/// The blob format version this crate reads (`DbThread::VERSION`).
pub const SUPPORTED_VERSION: &str = "0.3.0";

/// One Zed agent thread: the row's columns plus its decoded blob.
#[derive(Debug, Clone)]
pub struct ZedThread {
    /// Row id (Zed's ACP session id).
    pub id: String,
    /// Parent thread id, for subagent threads.
    pub parent_id: Option<String>,
    /// Thread title (`summary` column; the blob's `title`).
    pub title: String,
    /// Workspace folders the thread was created against.
    pub folder_paths: Vec<String>,
    /// `created_at` column (absent on rows written by older Zed).
    pub created_at: Option<DateTime<Utc>>,
    /// `updated_at` column.
    pub updated_at: Option<DateTime<Utc>>,
    /// Blob `version`.
    pub version: String,
    /// Messages in order.
    pub messages: Vec<Message>,
    /// The thread's model, when recorded.
    pub model: Option<ModelRef>,
    /// Token usage per request, keyed by the id of the user message that
    /// started the request.
    pub request_token_usage: HashMap<String, ZedTokenUsage>,
    /// Token usage for the whole thread.
    pub cumulative_token_usage: Option<ZedTokenUsage>,
}

/// `SerializedLanguageModel`: `{provider, model}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelRef {
    /// Provider id, e.g. `zed.dev`, `anthropic`, `mistral`.
    pub provider: String,
    /// Model id.
    pub model: String,
}

/// Zed's `language_model::TokenUsage`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ZedTokenUsage {
    /// `input_tokens`.
    pub input_tokens: u64,
    /// `output_tokens`.
    pub output_tokens: u64,
    /// `cache_creation_input_tokens`.
    pub cache_creation_input_tokens: u64,
    /// `cache_read_input_tokens`.
    pub cache_read_input_tokens: u64,
}

/// One entry of a thread's `messages`.
#[derive(Debug, Clone)]
pub enum Message {
    /// A user message.
    User(UserMessage),
    /// One model response, with the results of the tools it called.
    Agent(AgentMessage),
    /// The user pressed "resume" after a stop.
    Resume,
    /// The conversation was compacted here; the summary text when Zed
    /// wrote one.
    Compaction(Option<String>),
    /// A variant this crate does not know; carries its tag.
    Unknown(String),
}

/// A user message.
#[derive(Debug, Clone)]
pub struct UserMessage {
    /// `ClientUserMessageId`.
    pub id: String,
    /// Content blocks.
    pub content: Vec<UserContent>,
}

/// One block of a user message.
#[derive(Debug, Clone)]
pub enum UserContent {
    /// Plain text.
    Text(String),
    /// An `@`-mention: `uri` names what was mentioned, `content` is the
    /// text Zed attached for the model.
    Mention {
        /// Short rendering of the mention's `MentionUri`.
        label: String,
        /// The attached text.
        content: String,
    },
    /// An image.
    Image,
    /// An unknown block.
    Unknown,
}

/// One model response.
#[derive(Debug, Clone, Default)]
pub struct AgentMessage {
    /// Content blocks in order.
    pub content: Vec<AgentContent>,
    /// Tool results by tool-use id.
    pub tool_results: HashMap<String, ToolResultRecord>,
}

/// One block of a model response.
#[derive(Debug, Clone)]
pub enum AgentContent {
    /// Visible text.
    Text(String),
    /// Reasoning text, with the provider's signature when one was sent.
    Thinking {
        /// Reasoning text.
        text: String,
        /// Provider signature.
        signature: Option<String>,
    },
    /// Redacted reasoning (opaque provider data).
    RedactedThinking,
    /// A tool call.
    ToolUse(ToolUse),
    /// An unknown block.
    Unknown,
}

/// `LanguageModelToolUse`.
#[derive(Debug, Clone)]
pub struct ToolUse {
    /// Tool-use id.
    pub id: String,
    /// Tool name (`read_file`, `edit_file`, `terminal`, …, or an MCP tool).
    pub name: String,
    /// Parsed input; `Value::String` when the model sent non-JSON text.
    pub input: Value,
    /// Whether streaming of the input finished.
    pub is_input_complete: bool,
}

/// `LanguageModelToolResult`.
#[derive(Debug, Clone)]
pub struct ToolResultRecord {
    /// Name of the tool that produced it.
    pub tool_name: String,
    /// Whether the tool failed.
    pub is_error: bool,
    /// Text content (images rendered as `[image]`).
    pub content: String,
}

// ── Parsing ──────────────────────────────────────────────────────────

fn s(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string)
}

fn u(v: &Value, key: &str) -> u64 {
    v.get(key).and_then(Value::as_u64).unwrap_or(0)
}

/// The single `(tag, body)` of an externally tagged enum value, or
/// `(tag, Null)` for a unit variant serialized as a bare string.
fn tagged(v: &Value) -> Option<(&str, &Value)> {
    static NULL: Value = Value::Null;
    match v {
        Value::String(tag) => Some((tag.as_str(), &NULL)),
        Value::Object(map) if map.len() == 1 => map.iter().next().map(|(k, b)| (k.as_str(), b)),
        _ => None,
    }
}

pub(crate) fn parse_token_usage(v: &Value) -> Option<ZedTokenUsage> {
    v.as_object()?;
    Some(ZedTokenUsage {
        input_tokens: u(v, "input_tokens"),
        output_tokens: u(v, "output_tokens"),
        cache_creation_input_tokens: u(v, "cache_creation_input_tokens"),
        cache_read_input_tokens: u(v, "cache_read_input_tokens"),
    })
}

/// Render a `MentionUri` (`{"File": {"abs_path": …}}`, `{"Fetch": {"url": …}}`, …).
fn mention_label(uri: &Value) -> String {
    let Some((kind, body)) = tagged(uri) else {
        return "mention".to_string();
    };
    let target = ["abs_path", "url", "name", "id"]
        .iter()
        .find_map(|k| body.get(*k).and_then(Value::as_str));
    match target {
        Some(t) => format!("{}:{}", kind.to_lowercase(), t),
        None => kind.to_lowercase(),
    }
}

fn parse_user(body: &Value) -> UserMessage {
    let content = body
        .get("content")
        .and_then(Value::as_array)
        .map(|blocks| {
            blocks
                .iter()
                .map(|b| match tagged(b) {
                    Some(("Text", Value::String(t))) => UserContent::Text(t.clone()),
                    Some(("Mention", m)) => UserContent::Mention {
                        label: m.get("uri").map(mention_label).unwrap_or_default(),
                        content: s(m, "content").unwrap_or_default(),
                    },
                    Some(("Image", _)) => UserContent::Image,
                    _ => UserContent::Unknown,
                })
                .collect()
        })
        .unwrap_or_default();
    UserMessage {
        id: s(body, "id").unwrap_or_default(),
        content,
    }
}

/// Decode `LanguageModelToolUseInput`: `{"type":"json","value":…}`,
/// `{"type":"text","value":"…"}`, or (older rows) the bare value.
fn tool_input(v: &Value) -> Value {
    if let Some(obj) = v.as_object()
        && obj.len() == 2
        && let (Some(ty), Some(value)) = (obj.get("type").and_then(Value::as_str), obj.get("value"))
        && (ty == "json" || ty == "text")
    {
        return value.clone();
    }
    v.clone()
}

/// Text of one `LanguageModelToolResultContent`: a plain string,
/// `{"Text": "…"}` / `{"text": "…"}` / `{"type":"text","text":"…"}`,
/// or an image.
fn result_item_text(v: &Value) -> String {
    if let Some(t) = v.as_str() {
        return t.to_string();
    }
    if let Some(obj) = v.as_object() {
        if let Some(t) = obj
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("text"))
            .and_then(|(_, t)| t.as_str())
        {
            return t.to_string();
        }
        if obj.keys().any(|k| k.eq_ignore_ascii_case("image")) || obj.contains_key("source") {
            return "[image]".to_string();
        }
    }
    String::new()
}

fn result_text(v: &Value) -> String {
    match v {
        Value::Array(items) => items
            .iter()
            .map(result_item_text)
            .collect::<Vec<_>>()
            .join("\n"),
        other => result_item_text(other),
    }
}

fn parse_agent(body: &Value) -> AgentMessage {
    let content = body
        .get("content")
        .and_then(Value::as_array)
        .map(|blocks| {
            blocks
                .iter()
                .map(|b| match tagged(b) {
                    Some(("Text", Value::String(t))) => AgentContent::Text(t.clone()),
                    Some(("Thinking", t)) => AgentContent::Thinking {
                        text: s(t, "text").unwrap_or_default(),
                        signature: s(t, "signature"),
                    },
                    Some(("RedactedThinking", _)) => AgentContent::RedactedThinking,
                    Some(("ToolUse", t)) => AgentContent::ToolUse(ToolUse {
                        id: s(t, "id").unwrap_or_default(),
                        name: s(t, "name").unwrap_or_default(),
                        input: t.get("input").map(tool_input).unwrap_or(Value::Null),
                        is_input_complete: t
                            .get("is_input_complete")
                            .and_then(Value::as_bool)
                            .unwrap_or(true),
                    }),
                    _ => AgentContent::Unknown,
                })
                .collect()
        })
        .unwrap_or_default();
    let tool_results = body
        .get("tool_results")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .map(|(id, r)| {
                    (
                        s(r, "tool_use_id").unwrap_or_else(|| id.clone()),
                        ToolResultRecord {
                            tool_name: s(r, "tool_name").unwrap_or_default(),
                            is_error: r.get("is_error").and_then(Value::as_bool).unwrap_or(false),
                            content: r.get("content").map(result_text).unwrap_or_default(),
                        },
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    AgentMessage {
        content,
        tool_results,
    }
}

/// Parse one `Message`.
pub fn parse_message(v: &Value) -> Message {
    match tagged(v) {
        Some(("User", body)) => Message::User(parse_user(body)),
        Some(("Agent", body)) => Message::Agent(parse_agent(body)),
        Some(("Resume", _)) => Message::Resume,
        Some(("Compaction", body)) => Message::Compaction(match tagged(body) {
            Some(("Summary", Value::String(t))) => Some(t.clone()),
            _ => None,
        }),
        Some((tag, _)) => Message::Unknown(tag.to_string()),
        None => Message::Unknown(String::new()),
    }
}

/// The parts of a decoded blob a [`ZedThread`] keeps.
pub(crate) struct Blob {
    pub version: Option<String>,
    pub title: Option<String>,
    pub messages: Vec<Message>,
    pub model: Option<ModelRef>,
    pub request_token_usage: HashMap<String, ZedTokenUsage>,
    pub cumulative_token_usage: Option<ZedTokenUsage>,
}

pub(crate) fn parse_blob(v: &Value) -> Blob {
    Blob {
        version: s(v, "version"),
        title: s(v, "title"),
        messages: v
            .get("messages")
            .and_then(Value::as_array)
            .map(|ms| ms.iter().map(parse_message).collect())
            .unwrap_or_default(),
        model: v.get("model").and_then(|m| {
            Some(ModelRef {
                provider: s(m, "provider")?,
                model: s(m, "model")?,
            })
        }),
        request_token_usage: v
            .get("request_token_usage")
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .filter_map(|(k, u)| Some((k.clone(), parse_token_usage(u)?)))
                    .collect()
            })
            .unwrap_or_default(),
        cumulative_token_usage: v.get("cumulative_token_usage").and_then(parse_token_usage),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_each_message_variant() {
        let u = parse_message(&json!({"User": {"id": "m1", "content": [
            {"Text": "hi"},
            {"Mention": {"uri": {"File": {"abs_path": "/p/a.rs"}}, "content": "fn a() {}"}}
        ]}}));
        let Message::User(u) = u else { panic!() };
        assert_eq!(u.id, "m1");
        assert!(
            matches!(&u.content[1], UserContent::Mention { label, .. } if label == "file:/p/a.rs")
        );

        assert!(matches!(parse_message(&json!("Resume")), Message::Resume));
        assert!(matches!(
            parse_message(&json!({"Compaction": {"Summary": "s"}})),
            Message::Compaction(Some(t)) if t == "s"
        ));
        assert!(matches!(
            parse_message(&json!({"Later": {}})),
            Message::Unknown(t) if t == "Later"
        ));
    }

    #[test]
    fn tool_input_and_result_shapes() {
        let a = parse_message(&json!({"Agent": {
            "content": [
                {"ToolUse": {"id": "t1", "name": "read_file", "raw_input": "{}",
                             "input": {"type": "json", "value": {"path": "a.rs"}},
                             "is_input_complete": true, "thought_signature": null}},
                {"ToolUse": {"id": "t2", "name": "x", "raw_input": "",
                             "input": {"path": "b.rs"}, "is_input_complete": true}}
            ],
            "tool_results": {
                "t1": {"tool_use_id": "t1", "tool_name": "read_file", "is_error": false,
                       "content": [{"Text": "one"}, "two", {"type": "text", "text": "three"}],
                       "output": null},
                "t2": {"tool_use_id": "t2", "tool_name": "x", "is_error": true,
                       "content": "plain", "output": null}
            }
        }}));
        let Message::Agent(a) = a else { panic!() };
        let AgentContent::ToolUse(t1) = &a.content[0] else {
            panic!()
        };
        assert_eq!(t1.input, json!({"path": "a.rs"}));
        let AgentContent::ToolUse(t2) = &a.content[1] else {
            panic!()
        };
        assert_eq!(t2.input, json!({"path": "b.rs"}));
        assert_eq!(a.tool_results["t1"].content, "one\ntwo\nthree");
        assert!(a.tool_results["t2"].is_error);
        assert_eq!(a.tool_results["t2"].content, "plain");
    }
}
