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
//! before the model); everything else is an event of its type.
//!
//! An assistant message's file changes come from its `snapshot` (`start`,
//! the tree opencode captured when the step began; `end`, when it ended),
//! diffed in the same snapshot repository and by the same code as the
//! older tables' step snapshots ([`crate::provider::turn_mutations`]): from
//! the snapshot the previous assistant message ended on to this one's
//! last.
//!
//! # Migrated sessions
//!
//! opencode's migration (`database/v1-migration.bun.ts`) copies a session
//! from the older tables into these, under the same ids, and keeps the
//! older tables. The copy loses what those held: each assistant message's
//! `parentID`, file, agent and retry parts, the step parts (their token
//! counts, reasons and snapshots, folded into one `snapshot`), and it adds
//! rows of its own (a user message's synthetic text split into a message
//! of its own, a closing notice that tools were renamed), named by
//! [`synthetic_id`]. So a session both schemas hold is read from the older
//! tables, as before the upgrade, and from these only for what opencode
//! wrote after copying it ([`copy_of`] tells the copy's rows apart), which
//! continue from the copy's last row the older tables hold. Any write to a
//! copied row after the upgrade is not seen: the older tables are not
//! changed by it. A revert removing copied rows leaves their turns as dead
//! ends.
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
use crate::reader::{Print, part_prints};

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

/// Every message of the session, in `seq` order, with its `seq` and the
/// fingerprint of its rows. Reads no `data`.
pub(crate) fn shape(conn: &Connection, session: &str) -> Result<Vec<(String, i64, Print)>> {
    let parts = part_prints(
        conn,
        "SELECT message_id, count(*), max(time_updated), sum(time_updated)
         FROM session_part WHERE session_id = ?1 GROUP BY message_id",
        session,
    )?;
    let mut stmt = conn.prepare(
        "SELECT id, seq, time_updated FROM session_message
         WHERE session_id = ?1 ORDER BY seq ASC",
    )?;
    let rows = stmt
        .query_map(params![session], |r| {
            Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?))
        })?
        .map(|row| {
            row.map(|(id, seq, updated)| {
                let print = Print {
                    message: updated,
                    ..parts.get(&id).copied().unwrap_or_default()
                };
                (id, seq, print)
            })
        })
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

/// Render `row` of `session`, with `parent` as its parent, `finishes` (by
/// call id) for its background launches, and its file changes diffed in
/// `repo` from `prev_snapshot` (the snapshot the assistant message before
/// it ended on).
pub(crate) fn render(
    session: &SessionV2,
    row: &Row,
    parent: Option<String>,
    finishes: &HashMap<String, BackgroundFinish>,
    repo: Option<&git2::Repository>,
    prev_snapshot: Option<String>,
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
            let mut prev = prev_snapshot;
            t.file_mutations = crate::provider::turn_mutations(
                repo,
                &mut prev,
                &snapshots(row),
                &t.tool_uses,
                Some(&session.directory),
            );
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

/// The snapshots an assistant message names, in order: `snapshot.start`,
/// then `snapshot.end` when it differs.
pub(crate) fn snapshots(row: &Row) -> Vec<String> {
    if row.kind != "assistant" {
        return Vec::new();
    }
    let Some(snapshot) = row.data.get("snapshot") else {
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::new();
    for key in ["start", "end"] {
        if let Some(id) = snapshot.get(key).and_then(Value::as_str)
            && out.last().is_none_or(|l| l != id)
        {
            out.push(id.to_string());
        }
    }
    out
}

/// opencode's snapshot repository for `session`, found as for a session of
/// the older tables.
pub(crate) fn open_snapshot_repo(
    session: &SessionV2,
    resolver: &crate::paths::PathResolver,
) -> Option<git2::Repository> {
    resolver
        .snapshot_gitdir(
            &session.project_id,
            std::path::Path::new(&session.directory),
        )
        .ok()
        .and_then(|gd| git2::Repository::open(gd).ok())
}

/// What a session's rows are rendered from beyond themselves: the item the
/// first row chains to, and the snapshot the last assistant message before
/// them ended on. Empty for a session read from this schema alone; for a
/// migrated one, the last turn and snapshot of the older tables.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Start {
    pub parent: Option<String>,
    pub prev_snapshot: Option<String>,
}

/// The id opencode's migration gives a row it adds after `source`
/// (`syntheticID` in `database/v1-migration.bun.ts`): the first 16
/// characters of `source`, then 14 base-62 digits of
/// `sha256("v1-synthetic:<source>[:<salt>]")`. A salt is taken only when
/// the unsalted id is already used.
pub(crate) fn synthetic_id(source: &str, salt: u32) -> String {
    use sha2::{Digest, Sha256};
    const ALPHABET: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let input = if salt == 0 {
        format!("v1-synthetic:{source}")
    } else {
        format!("v1-synthetic:{source}:{salt}")
    };
    // The digest as a big-endian number, divided by 62 fourteen times.
    let mut n: Vec<u32> = Sha256::digest(input.as_bytes())
        .iter()
        .map(|&b| b as u32)
        .collect();
    let mut digits = Vec::with_capacity(14);
    for _ in 0..14 {
        let mut rem = 0u32;
        for byte in n.iter_mut() {
            let cur = (rem << 8) | *byte;
            *byte = cur / 62;
            rem = cur % 62;
        }
        digits.push(ALPHABET[rem as usize] as char);
    }
    let prefix: String = source.chars().take(16).collect();
    prefix + &digits.iter().rev().collect::<String>()
}

/// opencode's copy of the older tables' messages among a session's rows.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Copy {
    /// The copy's rows.
    pub rows: std::collections::HashSet<String>,
    /// The last of them whose id the older tables hold: where the rows
    /// written after the copy continue from.
    pub boundary: Option<String>,
}

/// opencode's copy of the older tables' messages (`legacy`) among a
/// session's rows (`ids`, in `seq` order): every row up to the last that
/// is either one the older tables hold or one the migration added, named
/// [`synthetic_id`] of the row before it. All rows are scanned, so a copy
/// whose last older row has since gone from the older tables still ends
/// at the migration's rows after it. Empty when no row is either.
pub(crate) fn copy_of<'a>(
    ids: impl IntoIterator<Item = &'a str>,
    legacy: &std::collections::HashSet<String>,
) -> Copy {
    let ids: Vec<&str> = ids.into_iter().collect();
    let copied_at = |i: usize| {
        legacy.contains(ids[i])
            || (i > 0 && (0..4).any(|salt| synthetic_id(ids[i - 1], salt) == ids[i]))
    };
    let Some(last) = (0..ids.len()).rev().find(|&i| copied_at(i)) else {
        return Copy::default();
    };
    Copy {
        rows: ids[..=last].iter().map(|id| id.to_string()).collect(),
        boundary: ids[..=last]
            .iter()
            .rev()
            .find(|id| legacy.contains(**id))
            .map(|id| id.to_string()),
    }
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
        None,
        None,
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

/// The whole read of `rows` of a current-schema session, from `start`,
/// with snapshot diffs from `repo`.
pub(crate) fn view(
    session: &SessionV2,
    rows: &[Row],
    repo: Option<&git2::Repository>,
    start: Start,
) -> ConversationView {
    let launched: Vec<Vec<(String, String)>> = rows.iter().map(launches).collect();
    let ended: Vec<Vec<(String, BackgroundFinish)>> = rows.iter().map(ends).collect();
    let finishes = finishes_of(
        launched
            .iter()
            .zip(&ended)
            .map(|(l, e)| (l.as_slice(), e.as_slice())),
    );
    let mut items = Vec::with_capacity(rows.len());
    let Start {
        mut parent,
        mut prev_snapshot,
    } = start;
    let mut total = TokenUsage::default();
    let mut total_set = false;
    let mut files_changed: Vec<String> = Vec::new();
    for row in rows {
        let rendered = render(
            session,
            row,
            parent.take(),
            &finishes,
            repo,
            prev_snapshot.clone(),
        );
        if let Some(last) = snapshots(row).pop() {
            prev_snapshot = Some(last);
        }
        parent = Some(rendered.id().to_string());
        items.push(match rendered {
            Rendered::Turn(t) => {
                if let Some(u) = &t.token_usage {
                    total_set = true;
                    add(&mut total, u);
                }
                for m in &t.file_mutations {
                    if !files_changed.contains(&m.path) {
                        files_changed.push(m.path.clone());
                    }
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
        files_changed,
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

pub(crate) fn add(acc: &mut TokenUsage, u: &TokenUsage) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    /// Ids computed by opencode's `syntheticID` algorithm (sha256, base 62),
    /// independently, in Python.
    #[test]
    fn synthetic_ids_are_opencodes() {
        let source = "msg_e03b4a6630018m4APFhFQVopnG";
        assert_eq!(synthetic_id(source, 0), "msg_e03b4a663001fY6LFge5VRFvjr");
        assert_eq!(synthetic_id(source, 1), "msg_e03b4a663001FQuiTmV679BuiN");
        assert_eq!(
            synthetic_id(&synthetic_id(source, 0), 0),
            "msg_e03b4a663001eDSEO3PFSXG9gx"
        );
        assert_eq!(synthetic_id("msg_07", 0), "msg_07FikcNxu5ReG6HX");
    }

    #[test]
    fn the_copy_is_the_rows_up_to_the_last_older_one_and_what_the_migration_added() {
        let legacy: HashSet<String> = ["m1", "m2", "m3"].map(String::from).into();
        let split = synthetic_id("m3", 0);
        let notice = synthetic_id(&split, 0);
        // m2 is not among the rows: a migration that dropped a message (a
        // subtask's) keeps the rows around it.
        let ids = ["m1", "x_between", "m3", &split, &notice, "m4", "m5"];
        let copy = copy_of(ids, &legacy);
        let mut got: Vec<&str> = copy.rows.iter().map(String::as_str).collect();
        got.sort();
        let mut want = vec!["m1", "x_between", "m3", split.as_str(), notice.as_str()];
        want.sort();
        assert_eq!(got, want);
        assert_eq!(copy.boundary.as_deref(), Some("m3"));
        // Rows written after the copy are not in it.
        let copy = copy_of(["m1", "m9"], &legacy);
        assert_eq!(copy.rows, HashSet::from(["m1".to_string()]));
        // Nothing of the older tables: nothing copied.
        assert_eq!(copy_of(["a", "b"], &legacy), Copy::default());
        assert_eq!(copy_of(["m1"], &HashSet::new()), Copy::default());
    }

    /// The older tables lost their last copied message after the
    /// migration: the notice the migration added after it still ends the
    /// copy, and the boundary is the last row they still hold.
    #[test]
    fn the_copy_ends_at_the_migrations_rows_when_older_rows_are_gone() {
        let legacy: HashSet<String> = ["m1"].map(String::from).into();
        let notice = synthetic_id("m2", 0);
        let copy = copy_of(["m1", "m2", notice.as_str(), "m3"], &legacy);
        let mut got: Vec<&str> = copy.rows.iter().map(String::as_str).collect();
        got.sort();
        let mut want = vec!["m1", "m2", notice.as_str()];
        want.sort();
        assert_eq!(got, want);
        assert_eq!(copy.boundary.as_deref(), Some("m1"));
    }
}
