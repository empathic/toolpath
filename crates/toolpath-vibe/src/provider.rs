//! [`VibeSession`] → [`ConversationView`], and the
//! [`ConversationProvider`] implementation for [`VibeConvo`].
//!
//! Mapping:
//!
//! - each user message becomes a user turn (`input_text` when present,
//!   else `content`; each attached image adds an `[image]` line);
//! - each assistant message becomes one assistant turn carrying its text,
//!   reasoning and tool calls;
//! - each `tool` message is attached, as the result, to the tool call
//!   with the same `tool_call_id`; it is not a turn of its own;
//! - a `context_boundary: "compaction"` message becomes a `compaction`
//!   event, and an injected message carrying `manual_shell` becomes a
//!   `manual_shell` event; other injected messages are dropped, as
//!   Vibe's own history projection drops them
//!   (`vibe/app_server/_history_projection.py`).
//!
//! Vibe records no per-message time, model or token usage in
//! `messages.jsonl`, so every item carries the session's `start_time`
//! (falling back to `end_time`), the model comes from `meta.json`, and no
//! usage is reported.

use std::collections::HashMap;

use serde_json::Value;
use toolpath_convo::{
    ConversationEvent, ConversationMeta, ConversationProvider, ConversationView, ConvoError,
    DelegatedWork, EnvironmentSnapshot, FileMutation, Item, ProducerInfo, Role, SessionBase,
    ToolCategory, ToolInvocation, ToolResult, Turn, unified_diff,
};

use crate::VibeConvo;
use crate::reader::SessionMeta;
use crate::types::{Message, Role as VibeRole, VibeSession};

/// Provider id used in derived documents.
pub const PROVIDER_ID: &str = "vibe";

/// Classify one of Vibe's built-in tools (`vibe/core/tools/builtins/`;
/// the name is the snake_case class name, `BaseTool.get_name`, or the
/// `get_name` override). MCP and unknown tools return `None`.
pub fn classify_tool(name: &str) -> Option<ToolCategory> {
    match name {
        "read_file" => Some(ToolCategory::FileRead),
        "edit" | "write_file" => Some(ToolCategory::FileWrite),
        "grep" => Some(ToolCategory::FileSearch),
        "bash" | "git_bash" | "powershell" => Some(ToolCategory::Shell),
        "web_fetch" | "web_search" => Some(ToolCategory::Network),
        "task" => Some(ToolCategory::Delegation),
        _ => None,
    }
}

fn str_field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

/// The file mutation an `edit` call stands for (`EditArgs`: `file_path`,
/// `old_string`, `new_string`). `write_file` is left to the shared
/// derivation, which diffs its `content` input.
fn mutation_for(call: &ToolInvocation) -> Option<FileMutation> {
    if call.name != "edit" {
        return None;
    }
    let input = &call.input;
    let path = str_field(input, "file_path")?.to_string();
    let diff = unified_diff(
        &path,
        str_field(input, "old_string").unwrap_or(""),
        str_field(input, "new_string").unwrap_or(""),
    );
    Some(FileMutation {
        path,
        tool_id: Some(call.id.clone()),
        operation: Some("update".to_string()),
        raw_diff: Some(diff),
        ..Default::default()
    })
}

/// Whether a tool message records a failure or a cancellation: Vibe
/// wraps those in `<tool_error>` / `<user_cancellation>` tags
/// (`vibe/core/utils/tags.py`), and `tool_result` can say so too.
fn result_is_error(m: &Message) -> bool {
    m.content.contains("<tool_error>")
        || m.content.contains("<user_cancellation>")
        || m.tool_result
            .as_ref()
            .is_some_and(|r| r.cancelled || r.success == Some(false))
}

fn user_text(m: &Message) -> String {
    let mut text = m.input_text.clone().unwrap_or_else(|| m.content.clone());
    for _ in 0..m.image_count {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str("[image]");
    }
    text
}

fn blank_turn(id: String, role: Role) -> Turn {
    Turn {
        id,
        parent_id: None,
        group_id: None,
        role,
        timestamp: String::new(),
        text: String::new(),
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

fn event(id: String, kind: &str, data: HashMap<String, Value>) -> Item {
    Item::Event(ConversationEvent {
        id,
        timestamp: String::new(),
        parent_id: None,
        event_type: kind.to_string(),
        data,
    })
}

/// Convert a session into a provider-agnostic view.
pub fn session_to_view(session: &VibeSession) -> ConversationView {
    let started = session.start_time.or(session.end_time);
    let ts = started.map(|t| t.to_rfc3339()).unwrap_or_default();
    let environment = session.working_dir.as_ref().map(|wd| EnvironmentSnapshot {
        working_dir: Some(wd.clone()),
        vcs_branch: session.git_branch.clone(),
        vcs_revision: session.git_commit.clone(),
    });
    let children: HashMap<&str, &str> = session
        .child_sessions
        .iter()
        .map(|c| (c.tool_call_id.as_str(), c.session_id.as_str()))
        .collect();

    let mut items: Vec<Item> = Vec::new();
    // tool-call id → (item index, tool_uses index)
    let mut calls: HashMap<String, (usize, usize)> = HashMap::new();
    for (i, msg) in session.messages.iter().enumerate() {
        let mid = msg
            .message_id
            .clone()
            .unwrap_or_else(|| format!("{}-msg-{i}", session.id));
        let item = if msg.context_boundary.as_deref() == Some("compaction") {
            let mut data = HashMap::new();
            if !msg.content.is_empty() {
                data.insert("summary".to_string(), Value::String(msg.content.clone()));
            }
            event(mid, "compaction", data)
        } else if msg.injected {
            let Some(shell) = &msg.manual_shell else {
                continue;
            };
            let mut data = HashMap::new();
            data.insert("command".to_string(), Value::String(shell.command.clone()));
            if let Some(code) = shell.exit_code {
                data.insert("exit_code".to_string(), Value::from(code));
            }
            data.insert(
                "output".to_string(),
                Value::String(shell.output_text.clone()),
            );
            event(mid, "manual_shell", data)
        } else {
            match msg.role {
                VibeRole::User => {
                    let mut t = blank_turn(mid, Role::User);
                    t.text = user_text(msg);
                    Item::Turn(t)
                }
                VibeRole::Assistant => {
                    let mut t = blank_turn(mid, Role::Assistant);
                    t.text = msg.content.clone();
                    t.thinking = msg.reasoning.clone();
                    t.model = session.model.clone();
                    for (j, c) in msg.tool_calls.iter().enumerate() {
                        let id =
                            c.id.clone()
                                .unwrap_or_else(|| format!("{}-call-{i}-{j}", session.id));
                        let category = classify_tool(&c.name);
                        if category == Some(ToolCategory::Delegation) {
                            t.delegations.push(DelegatedWork {
                                agent_id: children
                                    .get(id.as_str())
                                    .map_or_else(|| id.clone(), |s| (*s).to_string()),
                                prompt: str_field(&c.arguments, "task")
                                    .unwrap_or_default()
                                    .to_string(),
                                turns: vec![],
                                result: None,
                            });
                        }
                        calls.insert(id.clone(), (items.len(), t.tool_uses.len()));
                        t.tool_uses.push(ToolInvocation {
                            id,
                            name: c.name.clone(),
                            input: c.arguments.clone(),
                            result: None,
                            category,
                            ..Default::default()
                        });
                    }
                    Item::Turn(t)
                }
                VibeRole::Tool => {
                    let target = msg.tool_call_id.as_ref().and_then(|id| calls.get(id));
                    if let Some(&(ii, ti)) = target
                        && let Some(Item::Turn(t)) = items.get_mut(ii)
                    {
                        let result = ToolResult {
                            content: msg.content.clone(),
                            is_error: result_is_error(msg),
                        };
                        if t.tool_uses[ti].category == Some(ToolCategory::Delegation) {
                            let call_id = t.tool_uses[ti].id.clone();
                            let agent = children
                                .get(call_id.as_str())
                                .map_or(call_id, |s| (*s).to_string());
                            if let Some(d) = t.delegations.iter_mut().find(|d| d.agent_id == agent)
                            {
                                d.result = Some(result.content.clone());
                            }
                        }
                        t.tool_uses[ti].result = Some(result);
                    }
                    continue;
                }
                VibeRole::System | VibeRole::Unknown => continue,
            }
        };
        items.push(item);
    }

    // Chain items and stamp them; file mutations come last so they see
    // the attached tool ids.
    let mut prev: Option<String> = None;
    for item in &mut items {
        match item {
            Item::Turn(t) => {
                t.parent_id = prev.clone();
                t.timestamp = ts.clone();
                t.environment = environment.clone();
                t.file_mutations = t.tool_uses.iter().filter_map(mutation_for).collect();
            }
            Item::Event(e) => {
                e.parent_id = prev.clone();
                e.timestamp = ts.clone();
            }
        }
        prev = Some(item.id().to_string());
    }

    let mut files_changed = Vec::new();
    for turn in items.iter().filter_map(Item::as_turn) {
        for call in &turn.tool_uses {
            if call.category == Some(ToolCategory::FileWrite)
                && let Some(p) = str_field(&call.input, "file_path")
                && !files_changed.iter().any(|f| f == p)
            {
                files_changed.push(p.to_string());
            }
        }
    }

    let mut session_ids = vec![session.id.clone()];
    session_ids.extend(session.child_sessions.iter().map(|c| c.session_id.clone()));

    ConversationView {
        id: session.id.clone(),
        started_at: started,
        last_activity: session.end_time.or(started),
        items,
        total_usage: None,
        provider_id: Some(PROVIDER_ID.to_string()),
        files_changed,
        session_ids,
        base: session.working_dir.clone().map(|wd| SessionBase {
            working_dir: Some(wd),
            ..Default::default()
        }),
        producer: Some(ProducerInfo {
            name: PROVIDER_ID.to_string(),
            version: None,
        }),
    }
}

fn to_convo_err(e: crate::VibeError) -> ConvoError {
    ConvoError::Provider(e.to_string())
}

fn in_project(meta: &SessionMeta, project: &str) -> bool {
    project.is_empty() || meta.reaches(project)
}

fn meta_to_conversation_meta(meta: SessionMeta, message_count: usize) -> ConversationMeta {
    ConversationMeta {
        id: meta.id,
        started_at: meta.start_time.or(meta.end_time),
        last_activity: meta.end_time.or(meta.start_time),
        message_count,
        file_path: None,
        predecessor: None,
        successor: None,
    }
}

/// `project` is a working directory (current or origin); the empty
/// string means every session.
impl ConversationProvider for VibeConvo {
    fn list_conversations(&self, project: &str) -> Result<Vec<String>, ConvoError> {
        Ok(self
            .list_sessions()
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
        let session = self.read_session(conversation_id).map_err(to_convo_err)?;
        Ok(session_to_view(&session))
    }

    fn load_metadata(
        &self,
        _project: &str,
        conversation_id: &str,
    ) -> Result<ConversationMeta, ConvoError> {
        let session = self.read_session(conversation_id).map_err(to_convo_err)?;
        let count = session
            .messages
            .iter()
            .filter(|m| matches!(m.role, VibeRole::User | VibeRole::Assistant))
            .count();
        Ok(ConversationMeta {
            id: session.id,
            started_at: session.start_time.or(session.end_time),
            last_activity: session.end_time.or(session.start_time),
            message_count: count,
            file_path: None,
            predecessor: None,
            successor: None,
        })
    }

    fn list_metadata(&self, project: &str) -> Result<Vec<ConversationMeta>, ConvoError> {
        Ok(self
            .list_sessions()
            .map_err(to_convo_err)?
            .into_iter()
            .filter(|m| in_project(m, project))
            .map(|m| meta_to_conversation_meta(m, 0))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{ChildSession, parse_message};
    use serde_json::json;

    /// Synthetic session, shaped from the source, not recorded.
    fn session(lines: Vec<Value>) -> VibeSession {
        VibeSession {
            id: "sess-1".into(),
            start_time: Some("2026-12-15T10:00:00Z".parse().unwrap()),
            end_time: Some("2026-12-15T10:05:00Z".parse().unwrap()),
            working_dir: Some("/proj".into()),
            model: Some("devstral".into()),
            child_sessions: vec![ChildSession {
                session_id: "child-1".into(),
                tool_call_id: "c3".into(),
                agent: "explore".into(),
            }],
            messages: lines.iter().filter_map(parse_message).collect(),
            ..Default::default()
        }
    }

    fn call(id: &str, name: &str, args: Value) -> Value {
        json!({"id": id, "type": "function",
               "function": {"name": name, "arguments": args.to_string()}})
    }

    #[test]
    fn maps_turns_tools_results_and_events() {
        let s = session(vec![
            json!({"role": "user", "content": "fix a.rs", "message_id": "u1"}),
            json!({"role": "assistant", "content": "Editing.", "reasoning_content": "look",
                   "message_id": "a1", "tool_calls": [
                call("c1", "edit", json!({"file_path": "/proj/a.rs",
                    "old_string": "a - b", "new_string": "a + b"})),
                call("c2", "bash", json!({"command": "ls"})),
                call("c3", "task", json!({"task": "survey", "agent": "explore"}))
            ]}),
            json!({"role": "tool", "name": "edit", "tool_call_id": "c1", "content": "ok"}),
            json!({"role": "tool", "name": "bash", "tool_call_id": "c2",
                   "content": "<tool_error>boom</tool_error>"}),
            json!({"role": "tool", "name": "task", "tool_call_id": "c3", "content": "found"}),
            json!({"role": "user", "content": "summary", "context_boundary": "compaction"}),
            json!({"role": "user", "content": "x", "injected": true,
                   "manual_shell": {"command": "ls", "exit_code": 0, "output_text": "a"}}),
            json!({"role": "user", "content": "dropped", "injected": true}),
        ]);
        let v = session_to_view(&s);
        assert_eq!(v.provider_id.as_deref(), Some("vibe"));
        assert_eq!(v.items.len(), 4, "two turns and two events");
        let turns: Vec<&Turn> = v.turns().collect();
        assert_eq!(turns[0].text, "fix a.rs");
        let a = turns[1];
        assert_eq!(a.parent_id.as_deref(), Some("u1"));
        assert_eq!(a.thinking.as_deref(), Some("look"));
        assert_eq!(a.model.as_deref(), Some("devstral"));
        assert_eq!(a.tool_uses[0].category, Some(ToolCategory::FileWrite));
        assert_eq!(a.tool_uses[0].result.as_ref().unwrap().content, "ok");
        assert!(a.tool_uses[1].result.as_ref().unwrap().is_error);
        assert_eq!(a.file_mutations.len(), 1);
        assert!(
            a.file_mutations[0]
                .raw_diff
                .as_deref()
                .unwrap()
                .contains("+a + b")
        );
        assert_eq!(a.delegations[0].agent_id, "child-1");
        assert_eq!(a.delegations[0].prompt, "survey");
        assert_eq!(a.delegations[0].result.as_deref(), Some("found"));
        assert_eq!(v.files_changed, vec!["/proj/a.rs".to_string()]);
        let events: Vec<_> = v.events().map(|e| e.event_type.as_str()).collect();
        assert_eq!(events, vec!["compaction", "manual_shell"]);
        assert_eq!(
            v.base.as_ref().unwrap().working_dir.as_deref(),
            Some("/proj")
        );
        assert_eq!(v.session_ids, vec!["sess-1", "child-1"]);
    }

    #[test]
    fn user_text_prefers_input_text_and_marks_images() {
        let s = session(vec![json!({"role": "user", "content": "long context",
            "input_text": "typed", "images": [{}]})]);
        let v = session_to_view(&s);
        assert_eq!(v.turns().next().unwrap().text, "typed\n[image]");
    }

    #[test]
    fn derive_produces_steps() {
        let s = session(vec![
            json!({"role": "user", "content": "hi", "message_id": "u1"}),
            json!({"role": "assistant", "content": "hello", "message_id": "a1"}),
        ]);
        let path = toolpath_convo::derive_path(&session_to_view(&s), &Default::default());
        assert_eq!(path.steps.len(), 2);
        assert!(path.path.id.starts_with("path-vibe-"), "{}", path.path.id);
    }
}
