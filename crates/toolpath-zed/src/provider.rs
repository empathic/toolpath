//! [`ZedThread`] → [`ConversationView`], and the
//! [`ConversationProvider`] implementation for [`ZedConvo`].
//!
//! Mapping:
//!
//! - each `User` message becomes a user turn (mentions render as
//!   `@kind:target`; the attached file text is not repeated);
//! - each `Agent` message becomes one assistant turn carrying its text,
//!   thinking, tool calls and, inline, the results Zed stored with it;
//! - `Resume` and `Compaction` become conversation events.
//!
//! Zed records no per-message time, so every item carries the thread's
//! `created_at` (falling back to `updated_at`). Token usage is recorded
//! per user prompt (`request_token_usage`) and lands on the first
//! assistant turn after that prompt.

use std::collections::{HashMap, HashSet};

use serde_json::Value;
use toolpath_convo::{
    ConversationEvent, ConversationMeta, ConversationProvider, ConversationView, ConvoError,
    DelegatedWork, EnvironmentSnapshot, FileMutation, Item, ProducerInfo, Role, SessionBase,
    ThinkingSignature, TokenUsage, ToolCategory, ToolInvocation, ToolResult, Turn, unified_diff,
};

use crate::ZedConvo;
use crate::reader::ThreadMeta;
use crate::types::{
    AgentContent, AgentMessage, Message, UserContent, UserMessage, ZedThread, ZedTokenUsage,
};

/// Provider id used in derived documents.
pub const PROVIDER_ID: &str = "zed";

/// Classify one of Zed's built-in agent tools (`crates/agent/src/tools/`).
/// MCP and unknown tools return `None`.
pub fn classify_tool(name: &str) -> Option<ToolCategory> {
    match name {
        "read_file" => Some(ToolCategory::FileRead),
        "edit_file" | "write_file" | "delete_path" | "move_path" | "copy_path"
        | "create_directory" | "rename_symbol" | "apply_code_action" => {
            Some(ToolCategory::FileWrite)
        }
        "grep" | "find_path" | "list_directory" | "find_references" | "go_to_definition"
        | "diagnostics" | "get_code_actions" => Some(ToolCategory::FileSearch),
        "terminal" | "sandboxed_terminal" => Some(ToolCategory::Shell),
        "fetch" | "search_web" => Some(ToolCategory::Network),
        "spawn_agent" | "create_thread" => Some(ToolCategory::Delegation),
        _ => None,
    }
}

fn str_field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

/// Resolve a path as Zed's tools take it to an absolute one. Zed's
/// file tools name files by project path: the worktree root's name,
/// then the path inside it (`web/src/app.js` for `/work/web/src/app.js`).
/// Left relative, such a path would be read against `base.working_dir`
/// (the worktree itself) and double the root name, so a path whose
/// first component names one of the thread's folders is joined onto
/// that folder. Absolute paths, and paths that name no folder, are
/// kept as given.
fn resolve_path(path: &str, folders: &[String]) -> String {
    if path.starts_with('/') {
        return path.to_string();
    }
    let (root, rest) = path.split_once('/').unwrap_or((path, ""));
    folders
        .iter()
        .find(|f| f.trim_end_matches('/').rsplit('/').next() == Some(root))
        .map(|f| {
            let f = f.trim_end_matches('/');
            if rest.is_empty() {
                f.to_string()
            } else {
                format!("{f}/{rest}")
            }
        })
        .unwrap_or_else(|| path.to_string())
}

/// `edit_file`'s `edits`: an array, or the same array as a JSON string
/// (Zed's `EditFileToolInput` accepts both).
fn edit_list(input: &Value) -> Option<Vec<Value>> {
    match input.get("edits")? {
        Value::Array(a) => Some(a.clone()),
        Value::String(s) => serde_json::from_str::<Vec<Value>>(s).ok(),
        _ => None,
    }
}

fn to_token_usage(u: &ZedTokenUsage) -> Option<TokenUsage> {
    if *u == ZedTokenUsage::default() {
        return None;
    }
    let c = |n: u64| Some(u32::try_from(n).unwrap_or(u32::MAX));
    Some(TokenUsage {
        input_tokens: c(u.input_tokens),
        output_tokens: c(u.output_tokens),
        cache_read_tokens: (u.cache_read_input_tokens > 0)
            .then(|| c(u.cache_read_input_tokens))
            .flatten(),
        cache_write_tokens: (u.cache_creation_input_tokens > 0)
            .then(|| c(u.cache_creation_input_tokens))
            .flatten(),
        ..Default::default()
    })
}

fn user_text(m: &UserMessage) -> String {
    m.content
        .iter()
        .filter_map(|c| match c {
            UserContent::Text(t) => Some(t.clone()),
            UserContent::Mention { label, .. } => Some(format!("@{label}")),
            UserContent::Image => Some("[image]".to_string()),
            UserContent::Unknown => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The file mutation an `edit_file` / `write_file` / `delete_path` /
/// `move_path` call stands for, with its paths resolved against the
/// thread's folders (see [`resolve_path`]).
fn mutation_for(call: &ToolInvocation, folders: &[String]) -> Option<FileMutation> {
    let input = &call.input;
    let path_of = |k: &str| str_field(input, k).map(|p| resolve_path(p, folders));
    match call.name.as_str() {
        "edit_file" => {
            let path = path_of("path")?;
            let edits = edit_list(input)?;
            let diffs: Vec<String> = edits
                .iter()
                .map(|e| {
                    unified_diff(
                        &path,
                        str_field(e, "old_text").unwrap_or(""),
                        str_field(e, "new_text").unwrap_or(""),
                    )
                })
                .collect();
            Some(FileMutation {
                path,
                tool_id: Some(call.id.clone()),
                operation: Some("update".to_string()),
                raw_diff: (!diffs.is_empty()).then(|| diffs.join("\n")),
                ..Default::default()
            })
        }
        // Without the prior contents, a whole-file write diffs from empty,
        // as the shared derivation does for content-only writes.
        "write_file" => {
            let path = path_of("path")?;
            let content = str_field(input, "content")?;
            Some(FileMutation {
                raw_diff: Some(unified_diff(&path, "", content)),
                after: Some(content.to_string()),
                path,
                tool_id: Some(call.id.clone()),
                ..Default::default()
            })
        }
        "delete_path" => Some(FileMutation {
            path: path_of("path")?,
            tool_id: Some(call.id.clone()),
            operation: Some("delete".to_string()),
            ..Default::default()
        }),
        "move_path" => Some(FileMutation {
            path: path_of("source_path")?,
            tool_id: Some(call.id.clone()),
            operation: Some("rename".to_string()),
            rename_to: path_of("destination_path"),
            ..Default::default()
        }),
        _ => None,
    }
}

fn agent_turn(m: &AgentMessage, id: String, thread: &ZedThread) -> Turn {
    let mut text = Vec::new();
    let mut thinking = Vec::new();
    let mut signature = None;
    let mut tool_uses = Vec::new();
    for block in &m.content {
        match block {
            AgentContent::Text(t) => text.push(t.clone()),
            AgentContent::Thinking {
                text: t,
                signature: sig,
            } => {
                thinking.push(t.clone());
                if sig.is_some() {
                    signature = sig.clone();
                }
            }
            AgentContent::ToolUse(t) => {
                let result = m.tool_results.get(&t.id).map(|r| ToolResult {
                    content: r.content.clone(),
                    is_error: r.is_error,
                });
                tool_uses.push(ToolInvocation {
                    id: t.id.clone(),
                    name: t.name.clone(),
                    input: t.input.clone(),
                    result,
                    category: classify_tool(&t.name),
                    ..Default::default()
                });
            }
            AgentContent::RedactedThinking | AgentContent::Unknown => {}
        }
    }
    let delegations = tool_uses
        .iter()
        .filter(|c| c.category == Some(ToolCategory::Delegation))
        .map(|c| DelegatedWork {
            agent_id: c.id.clone(),
            prompt: str_field(&c.input, "message")
                .or_else(|| str_field(&c.input, "prompt"))
                .unwrap_or("")
                .to_string(),
            turns: vec![],
            result: c.result.as_ref().map(|r| r.content.clone()),
        })
        .collect();
    let file_mutations = tool_uses
        .iter()
        .filter_map(|c| mutation_for(c, &thread.folder_paths))
        .collect();
    let provider = thread.model.as_ref().map(|m| m.provider.clone());
    // A signature covers one block's text; with several blocks joined
    // there is no text it is valid over, so it is dropped.
    let thinking_signature = match (thinking.as_slice(), signature) {
        ([only], Some(value)) => Some(ThinkingSignature::new(
            provider.as_deref().unwrap_or(PROVIDER_ID),
            &value,
            only,
        )),
        _ => None,
    };
    Turn {
        id,
        parent_id: None,
        group_id: None,
        role: Role::Assistant,
        timestamp: String::new(),
        text: text.join("\n\n"),
        thinking: (!thinking.is_empty()).then(|| thinking.join("\n\n")),
        thinking_signature,
        tool_uses,
        model: thread.model.as_ref().map(|m| m.model.clone()),
        provider,
        stop_reason: None,
        token_usage: None,
        attributed_token_usage: None,
        environment: None,
        delegations,
        file_mutations,
    }
}

fn user_turn(m: &UserMessage, id: String) -> Turn {
    Turn {
        id,
        parent_id: None,
        group_id: None,
        role: Role::User,
        timestamp: String::new(),
        text: user_text(m),
        thinking: None,
        thinking_signature: None,
        tool_uses: vec![],
        model: None,
        provider: None,
        stop_reason: None,
        token_usage: None,
        attributed_token_usage: None,
        environment: None,
        delegations: vec![],
        file_mutations: vec![],
    }
}

/// Convert a thread into a provider-agnostic view.
pub fn thread_to_view(thread: &ZedThread) -> ConversationView {
    let ts = thread
        .created_at
        .or(thread.updated_at)
        .map(|t| t.to_rfc3339())
        .unwrap_or_default();
    let working_dir = thread.folder_paths.first().cloned();
    let environment = working_dir.as_ref().map(|wd| EnvironmentSnapshot {
        working_dir: Some(wd.clone()),
        ..Default::default()
    });

    let mut items: Vec<Item> = Vec::new();
    let mut prev: Option<String> = None;
    let mut pending_usage: Option<TokenUsage> = None;
    for (i, msg) in thread.messages.iter().enumerate() {
        let item = match msg {
            Message::User(m) => {
                let id = if m.id.is_empty() {
                    format!("user-{i}")
                } else {
                    m.id.clone()
                };
                pending_usage = thread
                    .request_token_usage
                    .get(&m.id)
                    .and_then(to_token_usage);
                Item::Turn(user_turn(m, id))
            }
            Message::Agent(m) => {
                let mut t = agent_turn(m, format!("{}-agent-{i}", thread.id), thread);
                t.token_usage = pending_usage.take();
                Item::Turn(t)
            }
            Message::Resume => Item::Event(ConversationEvent {
                id: format!("{}-resume-{i}", thread.id),
                timestamp: ts.clone(),
                parent_id: None,
                event_type: "resume".to_string(),
                data: HashMap::new(),
            }),
            Message::Compaction(summary) => {
                let mut data = HashMap::new();
                if let Some(s) = summary {
                    data.insert("summary".to_string(), Value::String(s.clone()));
                }
                Item::Event(ConversationEvent {
                    id: format!("{}-compaction-{i}", thread.id),
                    timestamp: ts.clone(),
                    parent_id: None,
                    event_type: "compaction".to_string(),
                    data,
                })
            }
            Message::Unknown(_) => continue,
        };
        let item = match item {
            Item::Turn(mut t) => {
                t.parent_id = prev.clone();
                t.timestamp = ts.clone();
                t.environment = environment.clone();
                Item::Turn(t)
            }
            Item::Event(mut e) => {
                e.parent_id = prev.clone();
                Item::Event(e)
            }
        };
        prev = Some(item.id().to_string());
        items.push(item);
    }

    let mut files_changed = Vec::new();
    let mut seen = HashSet::new();
    for turn in items.iter().filter_map(Item::as_turn) {
        for call in &turn.tool_uses {
            if call.category == Some(ToolCategory::FileWrite)
                && let Some(p) =
                    str_field(&call.input, "path").or_else(|| str_field(&call.input, "source_path"))
            {
                let p = resolve_path(p, &thread.folder_paths);
                if seen.insert(p.clone()) {
                    files_changed.push(p);
                }
            }
        }
    }

    let total_usage = thread
        .cumulative_token_usage
        .as_ref()
        .and_then(to_token_usage);

    ConversationView {
        id: thread.id.clone(),
        started_at: thread.created_at.or(thread.updated_at),
        last_activity: thread.updated_at,
        items,
        total_usage,
        provider_id: Some(PROVIDER_ID.to_string()),
        files_changed,
        session_ids: vec![thread.id.clone()],
        base: working_dir.map(|wd| SessionBase {
            working_dir: Some(wd),
            ..Default::default()
        }),
        producer: Some(ProducerInfo {
            name: PROVIDER_ID.to_string(),
            version: None,
        }),
    }
}

fn to_convo_err(e: crate::ZedError) -> ConvoError {
    ConvoError::Provider(e.to_string())
}

fn in_project(meta: &ThreadMeta, project: &str) -> bool {
    project.is_empty() || meta.folder_paths.iter().any(|p| p == project)
}

fn meta_to_conversation_meta(meta: ThreadMeta) -> ConversationMeta {
    ConversationMeta {
        id: meta.id,
        started_at: meta.created_at.or(meta.updated_at),
        last_activity: meta.updated_at,
        message_count: 0,
        file_path: None,
        predecessor: None,
        successor: None,
    }
}

/// `project` is a workspace folder path; the empty string means every
/// thread.
impl ConversationProvider for ZedConvo {
    fn list_conversations(&self, project: &str) -> Result<Vec<String>, ConvoError> {
        Ok(self
            .list_threads()
            .map_err(to_convo_err)?
            .into_iter()
            .filter(|m| in_project(m, project))
            .map(|m| m.id)
            .collect())
    }

    fn load_conversation(
        &self,
        _project: &str,
        conversation_id: &str,
    ) -> Result<ConversationView, ConvoError> {
        let thread = self.read_thread(conversation_id).map_err(to_convo_err)?;
        Ok(thread_to_view(&thread))
    }

    fn load_metadata(
        &self,
        _project: &str,
        conversation_id: &str,
    ) -> Result<ConversationMeta, ConvoError> {
        let thread = self.read_thread(conversation_id).map_err(to_convo_err)?;
        let count = thread
            .messages
            .iter()
            .filter(|m| matches!(m, Message::User(_) | Message::Agent(_)))
            .count();
        Ok(ConversationMeta {
            id: thread.id,
            started_at: thread.created_at.or(thread.updated_at),
            last_activity: thread.updated_at,
            message_count: count,
            file_path: None,
            predecessor: None,
            successor: None,
        })
    }

    fn list_metadata(&self, project: &str) -> Result<Vec<ConversationMeta>, ConvoError> {
        Ok(self
            .list_threads()
            .map_err(to_convo_err)?
            .into_iter()
            .filter(|m| in_project(m, project))
            .map(meta_to_conversation_meta)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::parse_message;
    use serde_json::json;

    fn thread(messages: Vec<Value>) -> ZedThread {
        ZedThread {
            id: "th-1".into(),
            parent_id: None,
            title: "t".into(),
            folder_paths: vec!["/proj".into()],
            created_at: Some("2026-12-15T10:00:00Z".parse().unwrap()),
            updated_at: Some("2026-12-15T10:05:00Z".parse().unwrap()),
            version: "0.3.0".into(),
            messages: messages.iter().map(parse_message).collect(),
            model: Some(crate::types::ModelRef {
                provider: "mistral".into(),
                model: "devstral".into(),
            }),
            request_token_usage: [(
                "u1".to_string(),
                ZedTokenUsage {
                    input_tokens: 10,
                    output_tokens: 5,
                    ..Default::default()
                },
            )]
            .into_iter()
            .collect(),
            cumulative_token_usage: None,
        }
    }

    #[test]
    fn resolve_path_joins_worktree_name_onto_its_folder() {
        let folders = vec!["/work/web".to_string(), "/work/api/".to_string()];
        assert_eq!(
            resolve_path("web/src/app.js", &folders),
            "/work/web/src/app.js"
        );
        assert_eq!(resolve_path("api/main.py", &folders), "/work/api/main.py");
        assert_eq!(resolve_path("web", &folders), "/work/web");
        assert_eq!(resolve_path("/abs/x.rs", &folders), "/abs/x.rs");
        assert_eq!(resolve_path("other/x.rs", &folders), "other/x.rs");
    }

    #[test]
    fn project_paths_and_stringified_edits_resolve() {
        let mut t = thread(vec![
            json!({"User": {"id": "u1", "content": [{"Text": "go"}]}}),
            json!({"Agent": {"content": [
                {"ToolUse": {"id": "c1", "name": "edit_file", "raw_input": "",
                    "input": {"type": "json", "value": {"path": "web/src/app.js",
                        "edits": "[{\"old_text\": \"Helo\", \"new_text\": \"Hello\"}]"}},
                    "is_input_complete": true}},
                {"ToolUse": {"id": "c2", "name": "write_file", "raw_input": "",
                    "input": {"type": "json", "value": {"path": "web/new.txt", "content": "hi\n"}},
                    "is_input_complete": true}}
            ], "tool_results": {}}}),
        ]);
        t.folder_paths = vec!["/work/web".into()];
        let v = thread_to_view(&t);
        let a = v.turns().nth(1).unwrap();
        assert_eq!(a.file_mutations.len(), 2);
        assert_eq!(a.file_mutations[0].path, "/work/web/src/app.js");
        assert!(
            a.file_mutations[0]
                .raw_diff
                .as_deref()
                .unwrap()
                .contains("+Hello")
        );
        assert_eq!(a.file_mutations[1].path, "/work/web/new.txt");
        assert!(
            a.file_mutations[1]
                .raw_diff
                .as_deref()
                .unwrap()
                .contains("+hi")
        );
        assert_eq!(
            v.files_changed,
            vec![
                "/work/web/src/app.js".to_string(),
                "/work/web/new.txt".to_string()
            ]
        );
    }

    #[test]
    fn maps_user_agent_tools_and_events() {
        let t = thread(vec![
            json!({"User": {"id": "u1", "content": [{"Text": "fix a.rs"}]}}),
            json!({"Agent": {"content": [
                {"Thinking": {"text": "look", "signature": null}},
                {"Text": "Editing."},
                {"ToolUse": {"id": "c1", "name": "edit_file", "raw_input": "",
                    "input": {"type": "json", "value": {"path": "a.rs",
                        "edits": [{"old_text": "a - b", "new_text": "a + b"}]}},
                    "is_input_complete": true}},
                {"ToolUse": {"id": "c2", "name": "terminal", "raw_input": "",
                    "input": {"type": "json", "value": {"command": "ls", "cd": "/proj"}},
                    "is_input_complete": true}}
            ], "tool_results": {
                "c1": {"tool_use_id": "c1", "tool_name": "edit_file", "is_error": false, "content": "ok"}
            }}}),
            json!("Resume"),
            json!({"Compaction": {"Summary": "earlier"}}),
        ]);
        let v = thread_to_view(&t);
        assert_eq!(v.provider_id.as_deref(), Some("zed"));
        assert_eq!(v.items.len(), 4);
        let turns: Vec<&Turn> = v.turns().collect();
        assert_eq!(turns[0].role, Role::User);
        assert_eq!(turns[0].text, "fix a.rs");
        let a = turns[1];
        assert_eq!(a.parent_id.as_deref(), Some("u1"));
        assert_eq!(a.thinking.as_deref(), Some("look"));
        assert_eq!(a.model.as_deref(), Some("devstral"));
        assert_eq!(a.token_usage.as_ref().unwrap().input_tokens, Some(10));
        assert_eq!(a.tool_uses[0].category, Some(ToolCategory::FileWrite));
        assert_eq!(a.tool_uses[0].result.as_ref().unwrap().content, "ok");
        assert_eq!(a.tool_uses[1].category, Some(ToolCategory::Shell));
        assert!(a.tool_uses[1].result.is_none());
        assert_eq!(a.file_mutations.len(), 1);
        assert!(
            a.file_mutations[0]
                .raw_diff
                .as_deref()
                .unwrap()
                .contains("+a + b")
        );
        assert_eq!(v.files_changed, vec!["a.rs".to_string()]);
        let events: Vec<_> = v.events().map(|e| e.event_type.as_str()).collect();
        assert_eq!(events, vec!["resume", "compaction"]);
        assert_eq!(
            v.base.as_ref().unwrap().working_dir.as_deref(),
            Some("/proj")
        );
    }

    #[test]
    fn spawn_agent_is_a_delegation() {
        let t = thread(vec![json!({"Agent": {"content": [
            {"ToolUse": {"id": "s1", "name": "spawn_agent", "raw_input": "",
                "input": {"type": "json", "value": {"label": "x", "message": "go"}},
                "is_input_complete": true}}
        ], "tool_results": {}}})]);
        let v = thread_to_view(&t);
        let a = v.turns().next().unwrap();
        assert_eq!(a.delegations.len(), 1);
        assert_eq!(a.delegations[0].prompt, "go");
    }

    #[test]
    fn derive_produces_steps() {
        let t = thread(vec![
            json!({"User": {"id": "u1", "content": [{"Text": "hi"}]}}),
            json!({"Agent": {"content": [{"Text": "hello"}], "tool_results": {}}}),
        ]);
        let path = toolpath_convo::derive_path(&thread_to_view(&t), &Default::default());
        assert_eq!(path.steps.len(), 2);
        assert!(path.path.id.starts_with("path-zed-"), "{}", path.path.id);
    }
}
