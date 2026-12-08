//! opencode's current store: `session_v2`, `session_message`, `session_part`.
//!
//! opencode releases from late 2026 write sessions only to these tables
//! (`packages/core/src/session/sql.ts`) and copy older sessions from the
//! `session` / `message` / `part` tables into them, under the same ids.
//! A session found here is read from here; the older tables are read only
//! for a session these do not have.
//!
//! - `session_message`: one row per message, ordered by `seq` within the
//!   session, with `type` (`user`, `assistant`, `synthetic`, `system`,
//!   `skill`, `shell`, `compaction`, `idle`, `agent-switched`,
//!   `model-switched`, `location-switched`) and `data`, the message less
//!   its `type` and `id` (`packages/schema/src/session-message.ts`).
//! - `session_part`: an assistant message's content (`text`,
//!   `reasoning`, `tool`), one row per item, ordered by `ordinal`. A
//!   message written before parts were split out keeps its content inline
//!   in `data.content`; both are read, inline first.
//!
//! Both tables carry `time_created` and `time_updated` (milliseconds, set
//! on every write), which the watcher reads changes by.
//!
//! # Mapping
//!
//! `user` is a user turn, `assistant` an assistant turn (text, reasoning
//! as thinking, tool items as calls, `model.id`, `tokens`, `finish`);
//! `synthetic`, `system` and `skill` are system turns (text opencode put
//! before the model); everything else is an event of its type. File
//! changes (snapshot diffs) are not read from this schema.
//!
//! # Background work
//!
//! A subagent always runs in the background: the call returns `The
//! subagent is working in the background (sessionID: <child>)` with
//! `metadata.sessionID`. A shell command run with `background: true`, or
//! moved to the background by its timeout, returns with `metadata.shellID`
//! and `metadata.status: "running"`. A job (a Code Mode script started in,
//! or moved to, the background; an image or video generation) returns
//! `metadata.jobID` with a result saying it went to the background (`Script
//! <id> started in the background. …`, `… moved to the background. …`,
//! `Video job <id> started in the background …`); a script a restarted
//! server took over says `Script <id> is still running; …`. Each end comes as
//! a `synthetic` message whose text is `<background-result kind="…"
//! (sessionID|id)="…" state="completed|error|cancelled|running" …>`
//! (`session/subagent-completion.ts`, `shell/result.ts`,
//! `codemode/job.ts`); `running` (a subagent idle with work of its own
//! still running) is not an end. Opencode writes no end notice when the
//! session that would hear it is being torn down, and may not when it has a
//! revert staged; such work reads as running. A launch's end is the first such message
//! after it that names its work.

use std::collections::HashMap;

use chrono::{DateTime, TimeZone, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use toolpath_convo::{
    BackgroundFinish, BackgroundKind, BackgroundStatus, BackgroundWork, ConversationEvent,
    ConversationView, EndRecording, EnvironmentSnapshot, Item, ProducerInfo, Role, SessionBase,
    TokenUsage, ToolCategory, ToolInvocation, ToolResult, Turn,
};

use crate::error::Result;

/// The most of a label taken from a call's input.
const LABEL_CHARS: usize = 120;

/// Whether the store has the current schema.
pub(crate) fn present(conn: &Connection) -> Result<bool> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'session_v2'",
            [],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// Whether the store has a table named `name`.
pub(crate) fn has_table(conn: &Connection, name: &str) -> Result<bool> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
            params![name],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// A `session_v2` row.
#[derive(Debug, Clone)]
pub struct SessionV2 {
    pub id: String,
    pub project_id: String,
    pub directory: String,
    pub title: Option<String>,
    pub version: String,
    pub time_created: i64,
    pub time_updated: i64,
}

const SESSION_COLUMNS: &str =
    "id, project_id, directory, title, version, time_created, time_updated";

fn map_session(r: &rusqlite::Row<'_>) -> rusqlite::Result<SessionV2> {
    Ok(SessionV2 {
        id: r.get(0)?,
        project_id: r.get(1)?,
        directory: r.get(2)?,
        title: r.get(3)?,
        version: r.get(4)?,
        time_created: r.get(5)?,
        time_updated: r.get(6)?,
    })
}

/// The session `id`, when the current schema has it.
pub(crate) fn get_session(conn: &Connection, id: &str) -> Result<Option<SessionV2>> {
    if !present(conn)? {
        return Ok(None);
    }
    Ok(conn
        .query_row(
            &format!("SELECT {SESSION_COLUMNS} FROM session_v2 WHERE id = ?1"),
            params![id],
            map_session,
        )
        .optional()?)
}

/// Every session of the current schema, newest first.
pub(crate) fn list_sessions(conn: &Connection) -> Result<Vec<SessionV2>> {
    if !present(conn)? {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(&format!(
        "SELECT {SESSION_COLUMNS} FROM session_v2 ORDER BY time_updated DESC"
    ))?;
    let rows = stmt
        .query_map([], map_session)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// A `session_message` row with its parts.
#[derive(Debug, Clone)]
pub(crate) struct Row {
    pub id: String,
    pub kind: String,
    pub seq: i64,
    pub time_created: i64,
    pub data: Value,
    /// `session_part` data, by ordinal.
    pub parts: Vec<Value>,
}

/// Every message of `session`, in `seq` order, with its parts.
pub(crate) fn messages(conn: &Connection, session: &str) -> Result<Vec<Row>> {
    let mut stmt = conn.prepare(
        "SELECT id, type, seq, time_created, data FROM session_message
         WHERE session_id = ?1 ORDER BY seq ASC",
    )?;
    let mut rows: Vec<Row> = stmt
        .query_map(params![session], map_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut stmt = conn.prepare(
        "SELECT message_id, data FROM session_part
         WHERE session_id = ?1 ORDER BY message_id ASC, ordinal ASC",
    )?;
    let mut parts: HashMap<String, Vec<Value>> = HashMap::new();
    for part in stmt.query_map(params![session], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })? {
        let (message, data) = part?;
        parts
            .entry(message)
            .or_default()
            .push(serde_json::from_str(&data).unwrap_or(Value::Null));
    }
    for row in &mut rows {
        row.parts = parts.remove(&row.id).unwrap_or_default();
    }
    Ok(rows)
}

/// One message, with its parts.
pub(crate) fn message(conn: &Connection, id: &str) -> Result<Option<Row>> {
    let Some(mut row) = conn
        .query_row(
            "SELECT id, type, seq, time_created, data FROM session_message WHERE id = ?1",
            params![id],
            map_row,
        )
        .optional()?
    else {
        return Ok(None);
    };
    let mut stmt =
        conn.prepare("SELECT data FROM session_part WHERE message_id = ?1 ORDER BY ordinal ASC")?;
    row.parts = stmt
        .query_map(params![id], |r| r.get::<_, String>(0))?
        .map(|d| d.map(|d| serde_json::from_str(&d).unwrap_or(Value::Null)))
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Some(row))
}

fn map_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
    let data: String = r.get(4)?;
    Ok(Row {
        id: r.get(0)?,
        kind: r.get(1)?,
        seq: r.get(2)?,
        time_created: r.get(3)?,
        data: serde_json::from_str(&data).unwrap_or(Value::Null),
        parts: Vec::new(),
    })
}

/// The `(message, time_updated)` of the session's message and part rows
/// written at or after `since`. Reads no `data`.
pub(crate) fn stamps_since(
    conn: &Connection,
    session: &str,
    since: i64,
) -> Result<Vec<(String, String, i64)>> {
    let mut out = Vec::new();
    let mut stmt = conn.prepare(
        "SELECT id, time_updated FROM session_message
         WHERE session_id = ?1 AND time_updated >= ?2",
    )?;
    for row in stmt.query_map(params![session, since], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
    })? {
        let (id, at) = row?;
        out.push((format!("m:{id}"), id, at));
    }
    let mut stmt = conn.prepare(
        "SELECT message_id, ordinal, time_updated FROM session_part
         WHERE session_id = ?1 AND time_updated >= ?2",
    )?;
    for row in stmt.query_map(params![session, since], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, i64>(2)?,
        ))
    })? {
        let (message, ordinal, at) = row?;
        out.push((format!("p:{message}:{ordinal}"), message, at));
    }
    Ok(out)
}

/// Every message of the session with its `seq` and how many part rows it
/// has: what a deletion (a revert) changes. Reads no `data`.
pub(crate) fn shape(conn: &Connection, session: &str) -> Result<Vec<(String, i64, i64)>> {
    let mut stmt = conn.prepare(
        "SELECT m.id, m.seq,
                (SELECT count(*) FROM session_part p WHERE p.message_id = m.id)
         FROM session_message m WHERE m.session_id = ?1 ORDER BY m.seq ASC",
    )?;
    let rows = stmt
        .query_map(params![session], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

// ── Rendering ────────────────────────────────────────────────────────

/// What one message is in a view.
#[derive(Debug, Clone)]
pub(crate) enum Rendered {
    Turn(Box<Turn>),
    Event(ConversationEvent),
}

impl Rendered {
    pub(crate) fn id(&self) -> &str {
        match self {
            Rendered::Turn(t) => &t.id,
            Rendered::Event(e) => &e.id,
        }
    }

    fn set_parent(&mut self, parent: Option<String>) {
        match self {
            Rendered::Turn(t) => t.parent_id = parent,
            Rendered::Event(e) => e.parent_id = parent,
        }
    }
}

fn millis(ms: i64) -> Option<DateTime<Utc>> {
    Utc.timestamp_millis_opt(ms).single()
}

fn stamp(ms: i64) -> String {
    millis(ms).map(|t| t.to_rfc3339()).unwrap_or_default()
}

/// The time a `data.time` field names, in milliseconds.
fn data_time(data: &Value, key: &str) -> Option<i64> {
    data.get("time")?.get(key)?.as_i64()
}

/// Render `row` of `session`, with `parent` as its parent and `finishes`
/// (by call id) for its background launches.
pub(crate) fn render(
    session: &SessionV2,
    row: &Row,
    parent: Option<String>,
    finishes: &HashMap<String, BackgroundFinish>,
) -> Rendered {
    let created = data_time(&row.data, "created").unwrap_or(row.time_created);
    let text_of = |v: &Value| {
        v.get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let environment = Some(EnvironmentSnapshot {
        working_dir: Some(session.directory.clone()),
        vcs_branch: None,
        vcs_revision: None,
    });
    let turn = |role: Role, text: String| Turn {
        provider: None,
        id: row.id.clone(),
        parent_id: None,
        group_id: None,
        role,
        timestamp: stamp(created),
        text,
        thinking: None,
        thinking_signature: None,
        tool_uses: Vec::new(),
        model: None,
        stop_reason: None,
        token_usage: None,
        attributed_token_usage: None,
        environment: environment.clone(),
        delegations: Vec::new(),
        file_mutations: Vec::new(),
    };
    let mut out = match row.kind.as_str() {
        "user" => Rendered::Turn(Box::new(turn(Role::User, text_of(&row.data)))),
        "synthetic" | "system" | "skill" => {
            Rendered::Turn(Box::new(turn(Role::System, text_of(&row.data))))
        }
        "assistant" => {
            let mut t = turn(Role::Assistant, String::new());
            // Part rows, then inline content, as opencode's own reader
            // (`session/history.ts` `withParts`) folds them.
            let content = row.parts.iter().chain(
                row.data
                    .get("content")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten(),
            );
            let (mut texts, mut thoughts) = (Vec::new(), Vec::new());
            for part in content {
                match part.get("type").and_then(Value::as_str) {
                    Some("text") => texts.push(text_of(part)),
                    Some("reasoning") => thoughts.push(text_of(part)),
                    Some("tool") => t.tool_uses.push(tool_call(part, created, finishes)),
                    _ => {}
                }
            }
            t.text = texts
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            let thinking: Vec<String> = thoughts.into_iter().filter(|s| !s.is_empty()).collect();
            t.thinking = (!thinking.is_empty()).then(|| thinking.join("\n"));
            let model = row.data.get("model");
            t.model = model
                .and_then(|m| m.get("id"))
                .and_then(Value::as_str)
                .map(str::to_string);
            t.provider = model
                .and_then(|m| m.get("providerID"))
                .and_then(Value::as_str)
                .map(str::to_string);
            t.stop_reason = row
                .data
                .get("finish")
                .and_then(Value::as_str)
                .map(str::to_string);
            t.token_usage = row.data.get("tokens").and_then(tokens);
            t.delegations = t
                .tool_uses
                .iter()
                .filter_map(ToolInvocation::as_delegation)
                .collect();
            Rendered::Turn(Box::new(t))
        }
        other => Rendered::Event(ConversationEvent {
            id: row.id.clone(),
            timestamp: stamp(created),
            parent_id: None,
            event_type: other.to_string(),
            data: match &row.data {
                Value::Object(m) => m.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
                _ => HashMap::new(),
            },
        }),
    };
    out.set_parent(parent);
    out
}

/// One `tool` content item as a call.
fn tool_call(
    part: &Value,
    created: i64,
    finishes: &HashMap<String, BackgroundFinish>,
) -> ToolInvocation {
    let id = part
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let name = part
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let state = part.get("state").cloned().unwrap_or(Value::Null);
    let input = match state.get("input") {
        Some(Value::String(s)) => serde_json::from_str(s).unwrap_or(Value::String(s.clone())),
        Some(v) => v.clone(),
        None => Value::Null,
    };
    let content_text = state.get("content").and_then(Value::as_array).map(|items| {
        items
            .iter()
            .map(|c| match c.get("type").and_then(Value::as_str) {
                Some("text") => c
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                _ => format!(
                    "[file {}]",
                    c.get("name")
                        .or_else(|| c.get("uri"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                ),
            })
            .collect::<Vec<_>>()
            .join("\n")
    });
    let result = match state.get("status").and_then(Value::as_str) {
        Some("completed") => Some(ToolResult {
            content: content_text.unwrap_or_default(),
            is_error: false,
        }),
        Some("error") => {
            let message = state
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("error")
                .to_string();
            Some(ToolResult {
                content: match content_text {
                    Some(c) if !c.is_empty() => format!("{message}\n{c}"),
                    _ => message,
                },
                is_error: true,
            })
        }
        _ => None,
    };
    let background = result
        .as_ref()
        .filter(|r| !r.is_error)
        .and_then(|r| launch(&name, &input, &state, &r.content))
        .map(|mut work| {
            let ran = part
                .get("time")
                .and_then(|t| t.get("completed").or_else(|| t.get("ran")))
                .and_then(Value::as_i64)
                .unwrap_or(created);
            work.started_at = millis(ran);
            work.finished = finishes.get(&id).cloned();
            work
        });
    ToolInvocation {
        category: category(&name),
        id,
        name,
        input,
        result,
        background,
    }
}

/// The category of a current-schema tool name.
fn category(name: &str) -> Option<ToolCategory> {
    match name {
        "shell" => Some(ToolCategory::Shell),
        "subagent" => Some(ToolCategory::Delegation),
        "patch" => Some(ToolCategory::FileWrite),
        "webfetch" | "websearch" => Some(ToolCategory::Network),
        other => crate::provider::tool_category(other),
    }
}

fn tokens(t: &Value) -> Option<TokenUsage> {
    let n = |v: Option<&Value>| {
        v.and_then(Value::as_f64)
            .map(|f| f as u32)
            .filter(|&n| n > 0)
    };
    let input = n(t.get("input"));
    let output = t.get("output").and_then(Value::as_f64).unwrap_or(0.0) as u32;
    let reasoning = t.get("reasoning").and_then(Value::as_f64).unwrap_or(0.0) as u32;
    let cache = t.get("cache");
    let usage = TokenUsage {
        input_tokens: input,
        // Reasoning is billed as output: folded in, and recorded as a
        // breakdown, as for the older schema.
        output_tokens: Some(output + reasoning).filter(|&n| n > 0),
        cache_read_tokens: n(cache.and_then(|c| c.get("read"))),
        cache_write_tokens: n(cache.and_then(|c| c.get("write"))),
        breakdowns: if reasoning > 0 {
            [(
                "output".to_string(),
                [("reasoning".to_string(), reasoning)].into_iter().collect(),
            )]
            .into_iter()
            .collect()
        } else {
            Default::default()
        },
    };
    (usage.input_tokens.is_some()
        || usage.output_tokens.is_some()
        || usage.cache_read_tokens.is_some()
        || usage.cache_write_tokens.is_some())
    .then_some(usage)
}

/// The background work a finished call's result says it left running.
fn launch(name: &str, input: &Value, state: &Value, content: &str) -> Option<BackgroundWork> {
    let meta = state.get("metadata");
    let meta_str = |k: &str| meta.and_then(|m| m.get(k)).and_then(Value::as_str);
    let label = |keys: &[&str]| {
        keys.iter()
            .find_map(|k| input.get(*k).and_then(Value::as_str))
            .and_then(|s| s.lines().map(str::trim).find(|l| !l.is_empty()))
            .map(|l| l.chars().take(LABEL_CHARS).collect::<String>())
    };
    let (id, kind, label) = if let Some(child) =
        meta_str("sessionID").filter(|_| content.contains("working in the background (sessionID: "))
    {
        (
            child.to_string(),
            BackgroundKind::Delegation,
            label(&["description", "prompt"]),
        )
    } else if let Some(shell) =
        meta_str("shellID").filter(|_| meta_str("status") == Some("running"))
    {
        (
            shell.to_string(),
            BackgroundKind::Task,
            label(&["description", "command"]),
        )
    } else if let Some(job) = meta_str("jobID").filter(|_| content.contains("background")) {
        // A job: a Code Mode script started in (or moved to) the
        // background (`codemode/job.ts`), an image or video generation
        // (`tool/plugin/{image,video}-generate.ts`).
        (
            job.to_string(),
            BackgroundKind::Task,
            label(&["description", "prompt", "code"]).or_else(|| Some(name.to_string())),
        )
    } else if let Some(rest) = content.strip_prefix("Script ")
        && let Some((id, _)) = rest.split_once(" is still running;")
    {
        // A script a restarted server took over, which says so without a
        // `jobID`.
        (
            id.to_string(),
            BackgroundKind::Task,
            label(&["description", "code"]),
        )
    } else {
        return None;
    };
    Some(BackgroundWork {
        id,
        kind,
        label,
        started_at: None,
        finished: None,
        // opencode prompts the session with every end it settles, except
        // when the session that would hear it is being torn down.
        end_recording: EndRecording::Recorded,
    })
}

/// The ends a message records: a `synthetic` message opening with a
/// `<background-result …>` block. Keyed by the work's id.
pub(crate) fn ends(row: &Row) -> Vec<(String, BackgroundFinish)> {
    if row.kind != "synthetic" {
        return Vec::new();
    }
    let text = row.data.get("text").and_then(Value::as_str).unwrap_or("");
    let Some(head) = text.trim_start().strip_prefix("<background-result ") else {
        return Vec::new();
    };
    // opencode writes a command or a description into the tag unescaped,
    // so a value may hold a quote: only the attributes before the first
    // value that does not read are trusted. `kind`, the id and `state`
    // come before those. The message's `metadata`, which opencode always
    // writes, names the work and its state too.
    let attrs = attributes(head);
    let attr = |name: &str| {
        attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
    };
    let meta = |k: &str| {
        row.data
            .get("metadata")
            .and_then(|m| m.get(k))
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    let kind = attr("kind").or_else(|| meta("source")).unwrap_or_default();
    let id = match kind.as_str() {
        "subagent" => meta("childID").or_else(|| attr("sessionID")),
        "shell" => meta("shellID").or_else(|| attr("id")),
        _ => meta("jobID").or_else(|| attr("id")),
    };
    // The tag's state first: a subagent idle with work of its own still
    // running says `running` there, and its finished status in `metadata`.
    let status = match attr("state").or_else(|| meta("state")).as_deref() {
        Some("completed") => BackgroundStatus::Completed,
        Some("error") => BackgroundStatus::Failed,
        Some("cancelled") => BackgroundStatus::Stopped,
        _ => return Vec::new(),
    };
    // The body starts on the line after the tag.
    let summary = text
        .trim_start()
        .split_once('\n')
        .map(|(_, body)| body)
        .unwrap_or("")
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("</background-result"))
        .map(|l| l.chars().take(LABEL_CHARS).collect());
    let at = data_time(&row.data, "created").unwrap_or(row.time_created);
    id.map(|id| {
        vec![(
            id,
            BackgroundFinish {
                at: millis(at),
                status,
                summary,
            },
        )]
    })
    .unwrap_or_default()
}

/// The `name="value"` attributes of a tag whose name has been read, up to
/// its closing `>` (a `>` inside a quoted value does not close it), or up
/// to the first value that does not read (a quote inside a value).
fn attributes(head: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = head;
    loop {
        rest = rest.trim_start();
        if rest.starts_with('>') {
            return out;
        }
        let Some(eq) = rest.find('=') else {
            return out;
        };
        let name = rest[..eq].trim();
        if name.is_empty() || name.contains(char::is_whitespace) {
            return out;
        }
        let Some(value) = rest[eq + 1..].strip_prefix('"') else {
            return out;
        };
        let Some(end) = value.find('"') else {
            return out;
        };
        out.push((name.to_string(), value[..end].to_string()));
        rest = &value[end + 1..];
    }
}

/// The `(call id, work id)` of each background launch `row` makes.
pub(crate) fn launches(row: &Row) -> Vec<(String, String)> {
    match render(
        &SessionV2 {
            id: String::new(),
            project_id: String::new(),
            directory: String::new(),
            title: None,
            version: String::new(),
            time_created: 0,
            time_updated: 0,
        },
        row,
        None,
        &HashMap::new(),
    ) {
        Rendered::Turn(t) => t
            .tool_uses
            .iter()
            .filter_map(|c| Some((c.id.clone(), c.background.as_ref()?.id.clone())))
            .collect(),
        Rendered::Event(_) => Vec::new(),
    }
}

/// The finish of each launch in `rows` (by call id): the first end after
/// it naming its work.
pub(crate) fn finishes_of<'a>(
    rows: impl Iterator<Item = (&'a [(String, String)], &'a [(String, BackgroundFinish)])>,
) -> HashMap<String, BackgroundFinish> {
    let mut waiting: HashMap<String, Vec<String>> = HashMap::new();
    let mut out = HashMap::new();
    for (launched, ended) in rows {
        for (work, finish) in ended {
            for call in waiting.remove(work).unwrap_or_default() {
                out.insert(call, finish.clone());
            }
        }
        for (call, work) in launched {
            waiting.entry(work.clone()).or_default().push(call.clone());
        }
    }
    out
}

/// The whole read of a current-schema session.
pub(crate) fn view(session: &SessionV2, rows: &[Row]) -> ConversationView {
    let launched: Vec<Vec<(String, String)>> = rows.iter().map(launches).collect();
    let ended: Vec<Vec<(String, BackgroundFinish)>> = rows.iter().map(ends).collect();
    let finishes = finishes_of(
        launched
            .iter()
            .zip(&ended)
            .map(|(l, e)| (l.as_slice(), e.as_slice())),
    );
    let mut items = Vec::with_capacity(rows.len());
    let mut parent: Option<String> = None;
    let mut total = TokenUsage::default();
    let mut total_set = false;
    for row in rows {
        let rendered = render(session, row, parent.take(), &finishes);
        parent = Some(rendered.id().to_string());
        items.push(match rendered {
            Rendered::Turn(t) => {
                if let Some(u) = &t.token_usage {
                    total_set = true;
                    add(&mut total, u);
                }
                Item::Turn(*t)
            }
            Rendered::Event(e) => Item::Event(e),
        });
    }
    ConversationView {
        id: session.id.clone(),
        started_at: millis(session.time_created),
        last_activity: millis(session.time_updated),
        items,
        total_usage: total_set.then_some(total),
        provider_id: Some("opencode".into()),
        files_changed: Vec::new(),
        session_ids: vec![session.id.clone()],
        base: Some(SessionBase {
            working_dir: Some(session.directory.clone()),
            vcs_revision: Some(session.project_id.clone()),
            vcs_branch: None,
            vcs_remote: None,
        }),
        producer: Some(ProducerInfo {
            name: "opencode".into(),
            version: Some(session.version.clone()),
        }),
    }
}

fn add(acc: &mut TokenUsage, u: &TokenUsage) {
    let add = |a: &mut Option<u32>, b: Option<u32>| {
        if let Some(b) = b {
            *a = Some(a.unwrap_or(0) + b);
        }
    };
    add(&mut acc.input_tokens, u.input_tokens);
    add(&mut acc.output_tokens, u.output_tokens);
    add(&mut acc.cache_read_tokens, u.cache_read_tokens);
    add(&mut acc.cache_write_tokens, u.cache_write_tokens);
    for (class, inner) in &u.breakdowns {
        let target = acc.breakdowns.entry(class.clone()).or_default();
        for (sub, n) in inner {
            *target.entry(sub.clone()).or_insert(0) += *n;
        }
    }
}

/// The text of a session's first user message, for listings.
pub(crate) fn first_user_text(conn: &Connection, session: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT json_extract(data, '$.text') FROM session_message
             WHERE session_id = ?1 AND type = 'user' ORDER BY seq ASC LIMIT 1",
            params![session],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten())
}

/// How many messages a session has.
pub(crate) fn message_count(conn: &Connection, session: &str) -> Result<usize> {
    Ok(conn.query_row(
        "SELECT count(*) FROM session_message WHERE session_id = ?1",
        params![session],
        |r| r.get::<_, i64>(0),
    )? as usize)
}
