//! Projection of a document into a GitHub Copilot CLI session.

use anyhow::{Context, Result};

/// Build a Copilot [`Session`](toolpath_copilot::Session) from `path`, rooted
/// at `project_dir` with a fresh session id.
///
/// **Preview / ✅ verified.** The emitted `events.jsonl` shape loads and
/// resumes in the real `copilot --resume` (copilot 1.0.67/1.0.68); see
/// `docs/agents/formats/copilot-cli/writing-compatible.md`.
pub(crate) fn build_copilot_session(
    path: &toolpath::v1::Path,
    project_dir: &std::path::Path,
) -> Result<toolpath_copilot::Session> {
    build_copilot_session_with_id(path, project_dir, None)
}

/// [`build_copilot_session`] with the session id given; `None` derives it from the
/// document ([`toolpath_copilot::project::session_id_for`]: the same document, the same id).
fn build_copilot_session_with_id(
    path: &toolpath::v1::Path,
    project_dir: &std::path::Path,
    id: Option<String>,
) -> Result<toolpath_copilot::Session> {
    use toolpath_convo::ConversationProjector;
    let project_dir = std::fs::canonicalize(project_dir)
        .with_context(|| format!("resolve project path {}", project_dir.display()))?;
    let cwd_str = project_dir.to_string_lossy().to_string();

    let mut view = toolpath_convo::extract_conversation(path);
    // The id comes from the document, so exporting it twice names one session; root
    // the session at the resume directory.
    view.id = id.unwrap_or_else(|| toolpath_copilot::project::session_id_for(&view.id));
    let base = view.base.get_or_insert_with(Default::default);
    base.working_dir = Some(cwd_str);

    toolpath_copilot::CopilotProjector::new()
        .project(&view)
        .map_err(|e| anyhow::anyhow!("Projection failed: {}", e))
}

/// Project `path` into a GitHub Copilot CLI session under `project_dir`
/// (writing `~/.copilot/session-state/<id>/` + a `session-store.db` row) and
/// return the session id. The id is derived from the document, so projecting it again
/// names the same session. Never clobbers: a session already there with identical content is
/// reused (nothing is written); one that has diverged is left alone and the document is written
/// under a fresh random id, with a note.
pub(crate) fn project_copilot(
    path: &toolpath::v1::Path,
    project_dir: &std::path::Path,
) -> Result<String> {
    let mut session = build_copilot_session(path, project_dir)?;
    match existing_session(&session)? {
        Existing::Absent => {}
        Existing::Identical => {
            eprintln!(
                "Copilot session {} already exists with this content; reusing it.",
                session.id
            );
            return Ok(session.id);
        }
        Existing::Diverged => {
            let fresh = uuid::Uuid::new_v4().to_string();
            eprintln!(
                "Copilot session {} already exists with different content; leaving it alone \
                 and writing this one as {fresh}.",
                session.id
            );
            session = build_copilot_session_with_id(path, project_dir, Some(fresh))?;
        }
    }
    write_into_copilot_project(&session)?;
    Ok(session.id)
}

/// What Copilot already has under a session's id.
#[derive(Debug, PartialEq, Eq)]
enum Existing {
    Absent,
    Identical,
    Diverged,
}

/// The `events.jsonl` text [`write_into_copilot_project`] writes for `session`.
fn events_text(session: &toolpath_copilot::Session) -> Result<String> {
    let mut lines: Vec<String> = Vec::with_capacity(session.lines.len());
    for line in &session.lines {
        lines.push(serde_json::to_string(line)?);
    }
    Ok(format!("{}\n", lines.join("\n")))
}

/// Compare what is on disk (state directory) and in `session-store.db` for `session.id` with
/// what would be written. A session-store row with no state directory counts as diverged: the
/// id is taken by something we did not write.
fn existing_session(session: &toolpath_copilot::Session) -> Result<Existing> {
    let resolver = toolpath_copilot::PathResolver::new();
    let state_dir = resolver
        .session_state_dir()
        .map_err(|e| anyhow::anyhow!("Cannot resolve ~/.copilot/session-state: {}", e))?;
    let events = state_dir.join(&session.id).join("events.jsonl");
    if events.exists() {
        let on_disk = std::fs::read_to_string(&events)
            .with_context(|| format!("read {}", events.display()))?;
        return Ok(if on_disk == events_text(session)? {
            Existing::Identical
        } else {
            Existing::Diverged
        });
    }
    let registered = match resolver.session_store_db() {
        Ok(db) if db.exists() => rusqlite::Connection::open(&db)
            .and_then(|c| {
                c.query_row(
                    "SELECT COUNT(*) FROM sessions WHERE id = ?1",
                    [&session.id],
                    |r| r.get::<_, i64>(0),
                )
            })
            .map(|n| n > 0)
            .unwrap_or(false),
        _ => false,
    };
    Ok(if registered {
        Existing::Diverged
    } else {
        Existing::Absent
    })
}

fn write_into_copilot_project(session: &toolpath_copilot::Session) -> Result<()> {
    let resolver = toolpath_copilot::PathResolver::new();
    let state_dir = resolver
        .session_state_dir()
        .map_err(|e| anyhow::anyhow!("Cannot resolve ~/.copilot/session-state: {}", e))?;
    let sess_dir = state_dir.join(&session.id);
    std::fs::create_dir_all(&sess_dir).with_context(|| format!("create {}", sess_dir.display()))?;

    // events.jsonl
    let events_path = sess_dir.join("events.jsonl");
    std::fs::write(&events_path, events_text(session)?)
        .with_context(|| format!("write {}", events_path.display()))?;

    // workspace.yaml
    std::fs::write(
        sess_dir.join("workspace.yaml"),
        copilot_workspace_yaml(session),
    )
    .with_context(|| "write workspace.yaml")?;

    // session-store.db `sessions` row — the resume picker reads this index.
    let db_path = resolver
        .session_store_db()
        .map_err(|e| anyhow::anyhow!("Cannot resolve session-store.db: {}", e))?;
    let registration = register_copilot_session(&db_path, session);

    eprintln!(
        "Exported Copilot session {} ({} events) → {}",
        session.id,
        session.lines.len(),
        events_path.display()
    );
    match registration {
        Ok(true) => eprintln!("  registered in {}", db_path.display()),
        Ok(false) => eprintln!(
            "  warning: {} not found — `copilot --resume` won't see this session",
            db_path.display()
        ),
        Err(e) => eprintln!(
            "  warning: failed to register in session-store.db: {} — `copilot --resume` may not see this session",
            e
        ),
    }
    eprintln!();
    eprintln!("⚠️  Preview: resume into Copilot CLI is unverified — the synthesized");
    eprintln!("    session may not load in `copilot --resume`.");
    eprintln!(
        "Loadable via:  path p import copilot --session {}",
        session.id
    );
    eprintln!("Resume with:   copilot --resume {}", session.id);
    Ok(())
}

fn copilot_workspace_yaml(session: &toolpath_copilot::Session) -> String {
    let ws = session.workspace.clone().unwrap_or_default();
    let now = chrono::Utc::now().to_rfc3339();
    let mut out = String::new();
    out.push_str(&format!("id: {}\n", session.id));
    if let Some(cwd) = &ws.git_root {
        out.push_str(&format!("cwd: {cwd}\n"));
        out.push_str(&format!("git_root: {cwd}\n"));
    }
    if let Some(repo) = &ws.repository {
        out.push_str(&format!("repository: {repo}\n"));
        out.push_str("host_type: github\n");
    }
    if let Some(branch) = &ws.branch {
        out.push_str(&format!("branch: {branch}\n"));
    }
    out.push_str("client_name: toolpath\n");
    out.push_str("user_named: false\n");
    out.push_str(&format!("created_at: {now}\n"));
    out.push_str(&format!("updated_at: {now}\n"));
    out
}

/// Insert a row into `session-store.db`'s `sessions` table (observed schema).
/// Returns `Ok(false)` when the DB doesn't exist yet.
fn register_copilot_session(
    db_path: &std::path::Path,
    session: &toolpath_copilot::Session,
) -> std::result::Result<bool, rusqlite::Error> {
    if !db_path.exists() {
        return Ok(false);
    }
    let conn = rusqlite::Connection::open(db_path)?;
    let ws = session.workspace.clone().unwrap_or_default();
    let cwd = ws.git_root.unwrap_or_default();
    let summary = copilot_first_user_message(session);
    let now = chrono::Utc::now().to_rfc3339();
    conn.execute(
        "INSERT OR REPLACE INTO sessions
            (id, cwd, repository, host_type, branch, summary, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        rusqlite::params![
            session.id,
            cwd,
            ws.repository,
            "github",
            ws.branch,
            summary,
            now,
            now,
        ],
    )?;
    Ok(true)
}

fn copilot_first_user_message(session: &toolpath_copilot::Session) -> String {
    session.first_user_text().unwrap_or_default()
}
