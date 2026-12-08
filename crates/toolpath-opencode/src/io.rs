//! Higher-level filesystem + DB operations over [`PathResolver`]
//! and [`DbReader`].

use crate::error::{ConvoError, Result};
use crate::paths::PathResolver;
use crate::reader::DbReader;
use crate::types::{MessageData, PartData, Project, Session, SessionMetadata};
use chrono::{TimeZone, Utc};
use std::path::PathBuf;

/// A session's header: what tells whether it changed.
#[derive(Debug, Clone)]
pub struct SessionHead {
    pub id: String,
    pub directory: PathBuf,
    pub last_activity: Option<chrono::DateTime<Utc>>,
}

/// The facade most consumers want. Wraps a `PathResolver` and lazily
/// opens the database on demand.
pub struct ConvoIO {
    resolver: PathResolver,
}

impl Default for ConvoIO {
    fn default() -> Self {
        Self::new()
    }
}

impl ConvoIO {
    pub fn new() -> Self {
        Self {
            resolver: PathResolver::new(),
        }
    }

    pub fn with_resolver(resolver: PathResolver) -> Self {
        Self { resolver }
    }

    pub fn resolver(&self) -> &PathResolver {
        &self.resolver
    }

    pub fn exists(&self) -> bool {
        self.resolver.db_exists()
    }

    pub fn db_path(&self) -> Result<PathBuf> {
        self.resolver.db_path()
    }

    fn open_db(&self) -> Result<DbReader> {
        DbReader::open(self.resolver.db_path()?)
    }

    /// List every project in the database.
    pub fn list_projects(&self) -> Result<Vec<Project>> {
        let db = self.open_db()?;
        db.list_projects()
    }

    /// List every session of the older tables (none when the store has
    /// only the current schema), optionally filtered by project id.
    pub fn list_sessions(&self, project_id: Option<&str>) -> Result<Vec<Session>> {
        let db = self.open_db()?;
        if !crate::v2::has_table(db.conn(), "session")? {
            return Ok(Vec::new());
        }
        db.list_sessions(project_id)
    }

    /// Every session's id, directory and last activity, from both schemas
    /// (the current one's copy of a migrated session wins): header rows
    /// only, no messages read. For change detection.
    pub fn list_session_heads(&self) -> Result<Vec<SessionHead>> {
        let db = self.open_db()?;
        let mut out: Vec<SessionHead> = crate::v2::list_sessions(db.conn())?
            .into_iter()
            .map(|s| SessionHead {
                id: s.id,
                directory: PathBuf::from(s.directory),
                last_activity: Utc.timestamp_millis_opt(s.time_updated).single(),
            })
            .collect();
        if crate::v2::has_table(db.conn(), "session")? {
            let current: std::collections::HashSet<String> =
                out.iter().map(|h| h.id.clone()).collect();
            for s in db.list_sessions(None)? {
                if !current.contains(&s.id) {
                    out.push(SessionHead {
                        last_activity: s.last_activity(),
                        id: s.id,
                        directory: s.directory,
                    });
                }
            }
        }
        Ok(out)
    }

    /// Lightweight per-session metadata, from both schemas (the current
    /// one's copy of a migrated session wins), newest first. One DB query
    /// per session header + one aggregated query per session for the
    /// message count — cheap enough for interactive listing.
    pub fn list_session_metadata(&self, project_id: Option<&str>) -> Result<Vec<SessionMetadata>> {
        let db = self.open_db()?;
        // The current schema's sessions first; the older tables only for a
        // session not copied into it.
        let mut out: Vec<SessionMetadata> = Vec::new();
        for s in crate::v2::list_sessions(db.conn())? {
            if project_id.is_some_and(|p| p != s.project_id) {
                continue;
            }
            out.push(v2_metadata(&db, &s)?);
        }
        if !crate::v2::has_table(db.conn(), "session")? {
            return Ok(out);
        }
        let current: std::collections::HashSet<String> = out.iter().map(|m| m.id.clone()).collect();
        let sessions: Vec<Session> = db
            .list_sessions(project_id)?
            .into_iter()
            .filter(|s| !current.contains(&s.id))
            .collect();
        if sessions.is_empty() {
            return Ok(out);
        }
        out.reserve(sessions.len());
        for s in sessions {
            let full = match db.load_session(&s.id) {
                Ok(f) => f,
                Err(e) => {
                    eprintln!("Warning: skipping {}: {}", s.id, e);
                    continue;
                }
            };
            out.push(SessionMetadata {
                id: full.id.clone(),
                project_id: full.project_id.clone(),
                directory: full.directory.clone(),
                title: full.title.clone(),
                version: full.version.clone(),
                started_at: Utc.timestamp_millis_opt(full.time_created).single(),
                last_activity: Utc.timestamp_millis_opt(full.time_updated).single(),
                message_count: full.messages.len(),
                first_user_message: full.first_user_text(),
                summary_additions: full.summary_additions,
                summary_deletions: full.summary_deletions,
                summary_files: full.summary_files,
            });
        }
        // Both schemas' sessions, newest first.
        out.sort_by(|a, b| b.last_activity.cmp(&a.last_activity));
        Ok(out)
    }

    /// Load one session fully (messages + parts attached).
    pub fn read_session(&self, session_id: &str) -> Result<Session> {
        let db = self.open_db()?;
        db.load_session(session_id)
    }

    /// The whole read of one session: from the older tables when they hold
    /// it, then from the current schema for what opencode wrote there
    /// after copying it (a migrated store); from the current schema alone
    /// when only it holds the session.
    pub fn load_view(&self, session_id: &str) -> Result<toolpath_convo::ConversationView> {
        self.load_view_with(session_id, true)
    }

    /// [`Self::load_view`], with or without snapshot diffs (git IO).
    pub fn load_view_with(
        &self,
        session_id: &str,
        snapshot_diffs: bool,
    ) -> Result<toolpath_convo::ConversationView> {
        let db = self.open_db()?;
        let legacy = |db: &DbReader| -> Result<Option<Session>> {
            if !crate::v2::has_table(db.conn(), "session")? || db.get_session(session_id)?.is_none()
            {
                return Ok(None);
            }
            db.load_session(session_id).map(Some)
        };
        let legacy_view = |session: &Session| {
            if snapshot_diffs {
                crate::provider::to_view_with_resolver(session, &self.resolver)
            } else {
                crate::provider::to_view(session)
            }
        };
        let Some(s) = crate::v2::get_session(db.conn(), session_id)? else {
            return Ok(legacy_view(&db.load_session(session_id)?));
        };
        let rows = crate::v2::messages(db.conn(), session_id)?;
        let repo = snapshot_diffs
            .then(|| crate::v2::open_snapshot_repo(&s, &self.resolver))
            .flatten();
        let Some(old) = legacy(&db)? else {
            return Ok(crate::v2::view(
                &s,
                &rows,
                repo.as_ref(),
                crate::v2::Start::default(),
            ));
        };
        // A migrated session: the older tables, then what opencode wrote
        // after its copy.
        let mut view = legacy_view(&old);
        let ids: std::collections::HashSet<String> =
            old.messages.iter().map(|m| m.id.clone()).collect();
        let copy = crate::v2::copy_of(rows.iter().map(|r| r.id.as_str()), &ids);
        let since: Vec<crate::v2::Row> = rows
            .into_iter()
            .filter(|r| !copy.rows.contains(&r.id))
            .collect();
        if since.is_empty() {
            return Ok(view);
        }
        // What came after continues from the copy's last row the older
        // tables hold: older turns after it (reverted, or rewritten since
        // the upgrade) are left as dead ends.
        let upto = copy
            .boundary
            .as_deref()
            .and_then(|b| old.messages.iter().position(|m| m.id == b))
            .map_or(0, |i| i + 1);
        let before = &old.messages[..upto];
        let start = crate::v2::Start {
            parent: before
                .iter()
                .rev()
                .find(|m| !matches!(m.data, MessageData::Other))
                .map(|m| m.id.clone()),
            prev_snapshot: before
                .iter()
                .rev()
                .filter(|m| matches!(m.data, MessageData::Assistant(_)))
                .find_map(|m| crate::provider::last_snapshot(&m.parts)),
        };
        let more = crate::v2::view(&s, &since, repo.as_ref(), start);
        view.items.extend(more.items);
        if let Some(u) = more.total_usage {
            crate::v2::add(view.total_usage.get_or_insert_with(Default::default), &u);
        }
        for path in more.files_changed {
            if !view.files_changed.contains(&path) {
                view.files_changed.push(path);
            }
        }
        view.last_activity = view.last_activity.max(more.last_activity);
        Ok(view)
    }

    /// Return one session's metadata by id.
    pub fn read_metadata(&self, session_id: &str) -> Result<SessionMetadata> {
        let db = self.open_db()?;
        if let Some(s) = crate::v2::get_session(db.conn(), session_id)? {
            return v2_metadata(&db, &s);
        }
        let s = db.load_session(session_id)?;
        Ok(SessionMetadata {
            id: s.id.clone(),
            project_id: s.project_id.clone(),
            directory: s.directory.clone(),
            title: s.title.clone(),
            version: s.version.clone(),
            started_at: Utc.timestamp_millis_opt(s.time_created).single(),
            last_activity: Utc.timestamp_millis_opt(s.time_updated).single(),
            message_count: s.messages.len(),
            first_user_message: s.first_user_text(),
            summary_additions: s.summary_additions,
            summary_deletions: s.summary_deletions,
            summary_files: s.summary_files,
        })
    }

    pub fn session_exists(&self, session_id: &str) -> Result<bool> {
        match self.open_db() {
            Ok(db) => Ok(db.get_session(session_id)?.is_some()),
            Err(ConvoError::DatabaseNotFound(_)) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Discriminator counts across all parts in a session — useful
    /// for quick inspection / debugging.
    pub fn part_type_counts(
        &self,
        session_id: &str,
    ) -> Result<std::collections::BTreeMap<String, usize>> {
        let db = self.open_db()?;
        let parts = db.list_parts_for_session(session_id)?;
        let mut counts = std::collections::BTreeMap::new();
        for p in parts {
            let key = match p.data {
                PartData::Unknown => "unknown".to_string(),
                ref d => d.kind().to_string(),
            };
            *counts.entry(key).or_insert(0) += 1;
        }
        Ok(counts)
    }

    /// Total message-role counts. Handy for sanity checks.
    pub fn role_counts(
        &self,
        session_id: &str,
    ) -> Result<std::collections::BTreeMap<String, usize>> {
        let db = self.open_db()?;
        let msgs = db.list_messages_raw(session_id)?;
        let mut counts = std::collections::BTreeMap::new();
        for m in msgs {
            let k = match m.data {
                MessageData::User(_) => "user",
                MessageData::Assistant(_) => "assistant",
                MessageData::Other => "other",
            };
            *counts.entry(k.to_string()).or_insert(0) += 1;
        }
        Ok(counts)
    }
}

/// The listing record of a current-schema session.
/// How many messages a whole read of a current-schema session reads: for
/// a migrated one, the older tables' messages and the rows after the copy
/// (not the copy's own rows, which a whole read does not read). Ids only.
fn v2_message_count(db: &DbReader, session: &str) -> Result<usize> {
    let ids = |sql: &str| -> Result<Vec<String>> {
        let mut stmt = db.conn().prepare(sql)?;
        let rows = stmt
            .query_map(rusqlite::params![session], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    };
    if !crate::v2::has_table(db.conn(), "session")? || db.get_session(session)?.is_none() {
        return crate::v2::message_count(db.conn(), session);
    }
    let older: std::collections::HashSet<String> =
        ids("SELECT id FROM message WHERE session_id = ?1")?
            .into_iter()
            .collect();
    let rows = ids("SELECT id FROM session_message WHERE session_id = ?1 ORDER BY seq ASC")?;
    let copy = crate::v2::copy_of(rows.iter().map(String::as_str), &older);
    Ok(older.len() + rows.iter().filter(|id| !copy.rows.contains(*id)).count())
}

fn v2_metadata(db: &DbReader, s: &crate::v2::SessionV2) -> Result<SessionMetadata> {
    Ok(SessionMetadata {
        id: s.id.clone(),
        project_id: s.project_id.clone(),
        directory: PathBuf::from(&s.directory),
        title: s.title.clone().unwrap_or_default(),
        version: s.version.clone(),
        started_at: Utc.timestamp_millis_opt(s.time_created).single(),
        last_activity: Utc.timestamp_millis_opt(s.time_updated).single(),
        message_count: v2_message_count(db, &s.id)?,
        first_user_message: crate::v2::first_user_text(db.conn(), &s.id)?,
        summary_additions: None,
        summary_deletions: None,
        summary_files: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;
    use std::fs;
    use tempfile::TempDir;

    fn fixture() -> (TempDir, ConvoIO) {
        let temp = TempDir::new().unwrap();
        let data = temp.path().join(".local/share/opencode");
        fs::create_dir_all(&data).unwrap();
        let conn = Connection::open(data.join("opencode.db")).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE project (
              id text PRIMARY KEY, worktree text NOT NULL, vcs text, name text,
              icon_url text, icon_color text,
              time_created integer NOT NULL, time_updated integer NOT NULL,
              time_initialized integer, sandboxes text NOT NULL, commands text
            );
            CREATE TABLE session (
              id text PRIMARY KEY, project_id text NOT NULL, parent_id text,
              slug text NOT NULL, directory text NOT NULL, title text NOT NULL,
              version text NOT NULL, share_url text,
              summary_additions integer, summary_deletions integer,
              summary_files integer, summary_diffs text, revert text, permission text,
              time_created integer NOT NULL, time_updated integer NOT NULL,
              time_compacting integer, time_archived integer, workspace_id text
            );
            CREATE TABLE message (
              id text PRIMARY KEY, session_id text NOT NULL,
              time_created integer NOT NULL, time_updated integer NOT NULL,
              data text NOT NULL
            );
            CREATE TABLE part (
              id text PRIMARY KEY, message_id text NOT NULL, session_id text NOT NULL,
              time_created integer NOT NULL, time_updated integer NOT NULL,
              data text NOT NULL
            );
            INSERT INTO project (id, worktree, time_created, time_updated, sandboxes)
              VALUES ('p1','/tmp/p',1000,2000,'[]');
            INSERT INTO session (id, project_id, slug, directory, title, version, time_created, time_updated)
              VALUES ('ses_a','p1','slug','/tmp/p','Greeting','1.0.0',1000,2000);
            INSERT INTO message (id, session_id, time_created, time_updated, data) VALUES
              ('m1','ses_a',1001,1001,'{"role":"user","time":{"created":1001},"agent":"build","model":{"providerID":"p","modelID":"m"}}'),
              ('m2','ses_a',1002,1002,'{"parentID":"m1","role":"assistant","mode":"build","agent":"build","path":{"cwd":"/tmp/p","root":"/tmp/p"},"cost":0.0,"tokens":{"input":1,"output":1,"reasoning":0,"cache":{"read":0,"write":0}},"modelID":"m","providerID":"p","time":{"created":1002},"finish":"stop"}');
            INSERT INTO part (id, message_id, session_id, time_created, time_updated, data) VALUES
              ('p1x','m1','ses_a',1001,1001,'{"type":"text","text":"hi"}'),
              ('p2a','m2','ses_a',1002,1002,'{"type":"step-start","snapshot":"abc"}'),
              ('p2b','m2','ses_a',1002,1002,'{"type":"text","text":"hello back"}'),
              ('p2c','m2','ses_a',1002,1002,'{"type":"step-finish","reason":"stop","snapshot":"abc","tokens":{"input":1,"output":1,"reasoning":0,"cache":{"read":0,"write":0}},"cost":0}');
        "#,
        )
        .unwrap();
        drop(conn);
        let resolver = PathResolver::new()
            .with_home(temp.path())
            .with_data_dir(&data);
        (temp, ConvoIO::with_resolver(resolver))
    }

    #[test]
    fn lists_projects_and_sessions() {
        let (_t, io) = fixture();
        assert_eq!(io.list_projects().unwrap().len(), 1);
        assert_eq!(io.list_sessions(None).unwrap().len(), 1);
        assert_eq!(io.list_sessions(Some("p1")).unwrap().len(), 1);
        assert_eq!(io.list_sessions(Some("nope")).unwrap().len(), 0);
    }

    #[test]
    fn session_metadata_populated() {
        let (_t, io) = fixture();
        let metas = io.list_session_metadata(None).unwrap();
        assert_eq!(metas.len(), 1);
        let m = &metas[0];
        assert_eq!(m.id, "ses_a");
        assert_eq!(m.message_count, 2);
        assert_eq!(m.first_user_message.as_deref(), Some("hi"));
    }

    #[test]
    fn part_type_counts_report() {
        let (_t, io) = fixture();
        let counts = io.part_type_counts("ses_a").unwrap();
        assert_eq!(counts["text"], 2);
        assert_eq!(counts["step-start"], 1);
        assert_eq!(counts["step-finish"], 1);
    }

    #[test]
    fn role_counts_report() {
        let (_t, io) = fixture();
        let c = io.role_counts("ses_a").unwrap();
        assert_eq!(c["user"], 1);
        assert_eq!(c["assistant"], 1);
    }

    #[test]
    fn session_exists_true_false() {
        let (_t, io) = fixture();
        assert!(io.session_exists("ses_a").unwrap());
        assert!(!io.session_exists("ses_missing").unwrap());
    }

    #[test]
    fn read_session_and_metadata() {
        let (_t, io) = fixture();
        let s = io.read_session("ses_a").unwrap();
        assert_eq!(s.messages.len(), 2);
        let m = io.read_metadata("ses_a").unwrap();
        assert_eq!(m.message_count, 2);
    }
}
