//! Read-only access to Vibe's session folders.
//!
//! Two layouts sit under the session directory:
//!
//! - Vibe 2.0+ "historical" folders, named
//!   `<prefix>_*_<first 8 chars of the session id>` with prefix `session`
//!   (`SessionLoader._find_session_dirs_by_short_id`,
//!   `vibe/core/session/session_loader.py`), holding `meta.json` and
//!   `messages.jsonl`.
//! - The Unified harness's `unified/<session id>/`
//!   (`_unified_session_dir`, `vibe/app_server/_unified_harness_backend_adapter.py`;
//!   `UnifiedSessionStore.session_root`, harness `_storage.py`). Its
//!   `meta.json` is a "legacy-shaped" sidecar; the transcript lives in
//!   the harness's own journal, which this crate does not read, so such
//!   a session reads as empty unless a `messages.jsonl` is present.
//!
//! The session's identity is the `session_id` in `meta.json`, not the
//! folder name. A folder with no `messages.jsonl` is an empty session.
//! Nothing is ever written.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::error::{Result, VibeError};
use crate::paths::SESSION_PREFIX;
use crate::types::{Meta, Role, VibeSession, parse_message, parse_meta};

/// `meta.json`.
pub const METADATA_FILE: &str = "meta.json";
/// `messages.jsonl`.
pub const MESSAGES_FILE: &str = "messages.jsonl";
/// Subfolder of the session directory used by the Unified harness.
pub const UNIFIED_DIR: &str = "unified";

/// A session's `meta.json` fields, without its messages.
#[derive(Debug, Clone)]
pub struct SessionMeta {
    /// Session id.
    pub id: String,
    /// The session's folder.
    pub dir: PathBuf,
    /// Parent session id (subagent sessions).
    pub parent_session_id: Option<String>,
    /// Title.
    pub title: Option<String>,
    /// Start time.
    pub start_time: Option<DateTime<Utc>>,
    /// End time.
    pub end_time: Option<DateTime<Utc>>,
    /// Where the session works now.
    pub working_dir: Option<String>,
    /// Where the session began, when it moved.
    pub origin_directory: Option<String>,
}

impl SessionMeta {
    /// `end_time`, else `start_time`: what Vibe sorts its listing by.
    pub fn updated_at(&self) -> Option<DateTime<Utc>> {
        self.end_time.or(self.start_time)
    }

    /// Whether the session ran in `dir`, now or at its origin
    /// (`SessionIndex.list`).
    pub fn reaches(&self, dir: &str) -> bool {
        self.working_dir.as_deref() == Some(dir) || self.origin_directory.as_deref() == Some(dir)
    }
}

/// A read-only view of a session directory.
#[derive(Debug, Clone)]
pub struct StoreReader {
    root: PathBuf,
}

fn read_meta(dir: &Path) -> Option<Meta> {
    let text = std::fs::read_to_string(dir.join(METADATA_FILE)).ok()?;
    parse_meta(&serde_json::from_str::<Value>(&text).ok()?)
}

fn to_session_meta(dir: PathBuf, m: Meta) -> SessionMeta {
    SessionMeta {
        id: m.id,
        dir,
        parent_session_id: m.parent_session_id,
        title: m.title,
        start_time: m.start_time,
        end_time: m.end_time,
        working_dir: m.working_dir,
        origin_directory: m.origin_directory,
    }
}

impl StoreReader {
    /// Open the session directory `root`.
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref();
        if !root.is_dir() {
            return Err(VibeError::SessionDirNotFound(root.to_path_buf()));
        }
        Ok(Self {
            root: root.to_path_buf(),
        })
    }

    /// Every session, most recently updated first. Folders that are not
    /// sessions, or whose `meta.json` has no `session_id`, are skipped.
    pub fn list(&self) -> Result<Vec<SessionMeta>> {
        let prefix = format!("{SESSION_PREFIX}_");
        let mut candidates = Vec::new();
        for entry in std::fs::read_dir(&self.root)? {
            let path = entry?.path();
            let named = path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(&prefix));
            if named && path.is_dir() {
                candidates.push(path);
            }
        }
        // The Unified harness keeps `<root>/unified/<session id>/`.
        let unified = self.root.join(UNIFIED_DIR);
        if unified.is_dir() {
            for entry in std::fs::read_dir(&unified)? {
                let path = entry?.path();
                if path.is_dir() {
                    candidates.push(path);
                }
            }
        }
        let mut out = Vec::new();
        for path in candidates {
            if !path.join(METADATA_FILE).is_file() {
                continue;
            }
            if let Some(meta) = read_meta(&path) {
                out.push(to_session_meta(path, meta));
            }
        }
        out.sort_by(|a, b| {
            b.updated_at()
                .cmp(&a.updated_at())
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(out)
    }

    /// One session's metadata. `id` is a full session id or a prefix
    /// of one that matches a single session.
    pub fn meta(&self, id: &str) -> Result<SessionMeta> {
        let all = self.list()?;
        if let Some(m) = all.iter().find(|m| m.id == id) {
            return Ok(m.clone());
        }
        let mut hits = all
            .into_iter()
            .filter(|m| !id.is_empty() && m.id.starts_with(id));
        match (hits.next(), hits.next()) {
            (Some(m), None) => Ok(m),
            (Some(_), Some(_)) => Err(VibeError::AmbiguousSession {
                id: id.to_string(),
                count: 2 + hits.count(),
            }),
            _ => Err(VibeError::SessionNotFound(id.to_string())),
        }
    }

    /// One session, decoded.
    pub fn read(&self, id: &str) -> Result<VibeSession> {
        let found = self.meta(id)?;
        let meta = read_meta(&found.dir).ok_or_else(|| VibeError::Unreadable {
            id: found.id.clone(),
            file: METADATA_FILE,
        })?;
        // No `messages.jsonl` means no messages: a Unified session that
        // has not run a turn has only `meta.json`.
        let text = match std::fs::read_to_string(found.dir.join(MESSAGES_FILE)) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e.into()),
        };
        Ok(session_from_parts(found.dir, meta, &text))
    }
}

/// Build a [`VibeSession`] from decoded `meta.json` and the text of
/// `messages.jsonl`. Blank lines are ignored; lines that are not JSON
/// objects are counted in `skipped_lines`. System messages are dropped,
/// as Vibe's loader does.
pub(crate) fn session_from_parts(_dir: PathBuf, meta: Meta, messages: &str) -> VibeSession {
    let mut skipped = 0;
    let mut out = Vec::new();
    for line in messages.lines().filter(|l| !l.trim().is_empty()) {
        match serde_json::from_str::<Value>(line)
            .ok()
            .and_then(|v| parse_message(&v))
        {
            Some(m) if m.role == Role::System => {}
            Some(m) => out.push(m),
            None => skipped += 1,
        }
    }
    VibeSession {
        id: meta.id,
        parent_session_id: meta.parent_session_id,
        title: meta.title,
        start_time: meta.start_time,
        end_time: meta.end_time,
        working_dir: meta.working_dir,
        origin_directory: meta.origin_directory,
        git_commit: meta.git_commit,
        git_branch: meta.git_branch,
        username: meta.username,
        model: meta.model,
        child_sessions: meta.child_sessions,
        messages: out,
        skipped_lines: skipped,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Synthetic session folder, shaped from the source, not recorded.
    fn write_session(root: &Path, name: &str, id: &str, end: &str, lines: &[Value]) {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let meta = json!({"session_id": id, "start_time": "2026-12-15T10:00:00Z", "end_time": end});
        std::fs::write(dir.join(METADATA_FILE), meta.to_string()).unwrap();
        let body: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(dir.join(MESSAGES_FILE), body).unwrap();
    }

    #[test]
    fn lists_newest_first_and_skips_non_sessions() {
        let root = tempfile::tempdir().unwrap();
        write_session(
            root.path(),
            "session_20261215_100000_aaaaaaaa",
            "aaaaaaaa-1",
            "2026-12-15T10:05:00Z",
            &[json!({"role": "user", "content": "x"})],
        );
        write_session(
            root.path(),
            "session_20261215_110000_bbbbbbbb",
            "bbbbbbbb-2",
            "2026-12-15T11:05:00Z",
            &[],
        );
        std::fs::create_dir(root.path().join("unified")).unwrap();
        std::fs::write(root.path().join(".session_index.json"), "{}").unwrap();
        let r = StoreReader::open(root.path()).unwrap();
        let ids: Vec<_> = r.list().unwrap().into_iter().map(|m| m.id).collect();
        assert_eq!(ids, vec!["bbbbbbbb-2", "aaaaaaaa-1"]);
    }

    #[test]
    fn resolves_ids_and_prefixes() {
        let root = tempfile::tempdir().unwrap();
        for (n, id) in [
            ("session_1_aaaaaaaa", "aaaaaaaa-1"),
            ("session_2_aaaaaaab", "aaaaaaab-2"),
        ] {
            write_session(root.path(), n, id, "2026-12-15T10:05:00Z", &[]);
        }
        let r = StoreReader::open(root.path()).unwrap();
        assert_eq!(r.meta("aaaaaaaa-1").unwrap().id, "aaaaaaaa-1");
        assert_eq!(r.meta("aaaaaaab").unwrap().id, "aaaaaaab-2");
        assert!(matches!(
            r.meta("aaaaaaa"),
            Err(VibeError::AmbiguousSession { count: 2, .. })
        ));
        assert!(matches!(r.meta("zzz"), Err(VibeError::SessionNotFound(_))));
    }

    #[test]
    fn read_drops_system_lines_and_counts_bad_ones() {
        let root = tempfile::tempdir().unwrap();
        write_session(
            root.path(),
            "session_1_cccccccc",
            "cccccccc-3",
            "2026-12-15T10:05:00Z",
            &[
                json!({"role": "system", "content": "prompt"}),
                json!({"role": "user", "content": "hi"}),
            ],
        );
        let dir = root.path().join("session_1_cccccccc");
        let mut body = std::fs::read_to_string(dir.join(MESSAGES_FILE)).unwrap();
        body.push_str("{truncated\n\n[1]\n");
        std::fs::write(dir.join(MESSAGES_FILE), body).unwrap();
        let s = StoreReader::open(root.path())
            .unwrap()
            .read("cccccccc-3")
            .unwrap();
        assert_eq!(s.messages.len(), 1);
        assert_eq!(s.skipped_lines, 2);
    }

    #[test]
    fn unified_session_without_messages_is_empty() {
        let root = tempfile::tempdir().unwrap();
        // The meta.json shape was observed from a Vibe 3.1.5 run (scrubbed).
        let dir = root
            .path()
            .join("unified/f59af9bf-8e54-75b1-8dfc-d0700e982328");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(METADATA_FILE),
            r#"{"session_id":"f59af9bf-8e54-75b1-8dfc-d0700e982328","parent_session_id":null,
"start_time":"2026-12-15T16:45:11.139000+00:00","end_time":"2026-12-15T16:45:11.139000+00:00",
"git_commit":null,"git_branch":null,"environment":{"working_directory":"/home/user/project"},
"origin_directory":"/home/user/project","username":"user","child_sessions":[],"title":null,
"config":{"active_model":"m","model_name":"m"},"runtime":"local"}"#,
        )
        .unwrap();
        let r = StoreReader::open(root.path()).unwrap();
        let s = r.read("f59af9bf").unwrap();
        assert!(s.messages.is_empty());
        assert_eq!(s.working_dir.as_deref(), Some("/home/user/project"));
        assert_eq!(s.model.as_deref(), Some("m"));
    }

    #[test]
    fn missing_directory_is_reported() {
        assert!(matches!(
            StoreReader::open("/definitely/not/here"),
            Err(VibeError::SessionDirNotFound(_))
        ));
    }
}
