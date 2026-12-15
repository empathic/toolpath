//! Read-only access to `threads.db`.
//!
//! The table (Zed `crates/agent/src/db.rs`, confirmed against a live
//! `threads.db` from Zed 1.32.0):
//!
//! ```sql
//! CREATE TABLE threads (
//!     id TEXT PRIMARY KEY,
//!     summary TEXT NOT NULL,      -- the thread title
//!     updated_at TEXT NOT NULL,   -- RFC 3339
//!     data_type TEXT NOT NULL,    -- "json" or "zstd"
//!     data BLOB NOT NULL
//! , parent_id TEXT, folder_paths TEXT, folder_paths_order TEXT, created_at TEXT);
//! ```
//!
//! The last four columns were added by later migrations, so they are
//! read only when present. The database is opened read-only and never
//! written.

use std::collections::HashSet;
use std::path::Path;

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OpenFlags, params};

use crate::error::{Result, ZedError};
use crate::types::{SUPPORTED_VERSION, ZedThread, parse_blob};

/// One row's columns, without the blob.
#[derive(Debug, Clone)]
pub struct ThreadMeta {
    /// Thread id.
    pub id: String,
    /// Parent thread id (subagent threads).
    pub parent_id: Option<String>,
    /// Title.
    pub title: String,
    /// Workspace folders, in the order the user opened them.
    pub folder_paths: Vec<String>,
    /// Creation time.
    pub created_at: Option<DateTime<Utc>>,
    /// Last update time.
    pub updated_at: Option<DateTime<Utc>>,
}

/// An open, read-only `threads.db`.
pub struct DbReader {
    conn: Connection,
    columns: HashSet<String>,
}

fn parse_ts(s: Option<String>) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s?.as_str())
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

/// Zed's `PathList` storage: paths joined by `\n` in sorted order, and
/// `folder_paths_order` a comma-separated list giving each sorted
/// path's position in the original order.
fn folder_paths(paths: Option<String>, order: Option<String>) -> Vec<String> {
    let Some(paths) = paths.filter(|p| !p.is_empty()) else {
        return Vec::new();
    };
    let sorted: Vec<String> = paths.split('\n').map(str::to_string).collect();
    let order: Option<Vec<usize>> = order
        .filter(|o| !o.is_empty())
        .and_then(|o| o.split(',').map(|i| i.trim().parse().ok()).collect());
    match order {
        Some(order) if order.len() == sorted.len() => {
            let mut out = vec![String::new(); sorted.len()];
            for (path, &pos) in sorted.iter().zip(&order) {
                match out.get_mut(pos) {
                    Some(slot) if slot.is_empty() => *slot = path.clone(),
                    _ => return sorted,
                }
            }
            out
        }
        _ => sorted,
    }
}

impl DbReader {
    /// Open `path` read-only.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if !path.exists() {
            return Err(ZedError::DatabaseNotFound(path.to_path_buf()));
        }
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(std::time::Duration::from_secs(2))?;
        let columns = {
            let mut stmt = conn.prepare("PRAGMA table_info(threads)")?;
            let names = stmt.query_map([], |r| r.get::<_, String>(1))?;
            names.collect::<std::result::Result<HashSet<_>, _>>()?
        };
        Ok(Self { conn, columns })
    }

    fn col(&self, name: &str) -> String {
        if self.columns.contains(name) {
            name.to_string()
        } else {
            format!("NULL AS {name}")
        }
    }

    fn meta_select(&self) -> String {
        format!(
            "SELECT id, {}, summary, {}, {}, {}, updated_at FROM threads",
            self.col("parent_id"),
            self.col("folder_paths"),
            self.col("folder_paths_order"),
            self.col("created_at"),
        )
    }

    fn meta_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ThreadMeta> {
        Ok(ThreadMeta {
            id: r.get(0)?,
            parent_id: r.get(1)?,
            title: r.get(2)?,
            folder_paths: folder_paths(r.get(3)?, r.get(4)?),
            created_at: parse_ts(r.get(5)?),
            updated_at: parse_ts(r.get(6)?),
        })
    }

    /// Every thread's metadata, most recently updated first.
    pub fn list(&self) -> Result<Vec<ThreadMeta>> {
        let sql = format!("{} ORDER BY updated_at DESC", self.meta_select());
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map([], Self::meta_row)?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// One thread's metadata.
    pub fn meta(&self, id: &str) -> Result<ThreadMeta> {
        let sql = format!("{} WHERE id = ?1", self.meta_select());
        let mut stmt = self.conn.prepare(&sql)?;
        let mut rows = stmt.query_map(params![id], Self::meta_row)?;
        match rows.next() {
            Some(r) => Ok(r?),
            None => Err(ZedError::ThreadNotFound(id.to_string())),
        }
    }

    /// One thread, decoded.
    pub fn read(&self, id: &str) -> Result<ZedThread> {
        let meta = self.meta(id)?;
        let (data_type, data): (String, Vec<u8>) = self.conn.query_row(
            "SELECT data_type, data FROM threads WHERE id = ?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let json = decode(id, &data_type, &data)?;
        thread_from_json(meta, &json)
    }
}

/// Undo the row's storage encoding.
pub fn decode(id: &str, data_type: &str, data: &[u8]) -> Result<Vec<u8>> {
    match data_type {
        "json" => Ok(data.to_vec()),
        "zstd" => Ok(zstd::decode_all(data)?),
        other => Err(ZedError::UnknownDataType {
            id: id.to_string(),
            data_type: other.to_string(),
        }),
    }
}

/// Build a [`ZedThread`] from a row's metadata and its decoded JSON.
///
/// Only `version: "0.3.0"` blobs are read. Older (agent-1) threads,
/// which Zed upgrades in memory on load, are reported as
/// [`ZedError::UnsupportedVersion`].
pub fn thread_from_json(meta: ThreadMeta, json: &[u8]) -> Result<ZedThread> {
    let value: serde_json::Value = serde_json::from_slice(json)?;
    let blob = parse_blob(&value);
    if blob.version.as_deref() != Some(SUPPORTED_VERSION) {
        return Err(ZedError::UnsupportedVersion {
            id: meta.id,
            version: blob.version,
        });
    }
    Ok(ZedThread {
        id: meta.id,
        parent_id: meta.parent_id,
        title: if meta.title.is_empty() {
            blob.title.unwrap_or_default()
        } else {
            meta.title
        },
        folder_paths: meta.folder_paths,
        created_at: meta.created_at,
        updated_at: meta.updated_at,
        version: blob.version.unwrap_or_default(),
        messages: blob.messages,
        model: blob.model,
        request_token_usage: blob.request_token_usage,
        cumulative_token_usage: blob.cumulative_token_usage,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_paths_restores_original_order() {
        assert_eq!(
            folder_paths(Some("/a\n/b".into()), Some("1,0".into())),
            vec!["/b".to_string(), "/a".to_string()]
        );
        assert_eq!(
            folder_paths(Some("/a\n/b".into()), None),
            vec!["/a".to_string(), "/b".to_string()]
        );
        assert_eq!(
            folder_paths(Some("/a\n/b".into()), Some("0,0".into())),
            vec!["/a".to_string(), "/b".to_string()]
        );
        assert!(folder_paths(Some(String::new()), None).is_empty());
    }

    #[test]
    fn decode_rejects_unknown_data_type() {
        assert!(matches!(
            decode("t", "bson", b""),
            Err(ZedError::UnknownDataType { .. })
        ));
        assert_eq!(decode("t", "json", b"{}").unwrap(), b"{}");
        let z = zstd::encode_all(&b"{\"a\":1}"[..], 3).unwrap();
        assert_eq!(decode("t", "zstd", &z).unwrap(), b"{\"a\":1}");
    }

    #[test]
    fn legacy_blobs_are_reported() {
        let meta = ThreadMeta {
            id: "t".into(),
            parent_id: None,
            title: "x".into(),
            folder_paths: vec![],
            created_at: None,
            updated_at: None,
        };
        let err = thread_from_json(meta, br#"{"messages": []}"#).unwrap_err();
        assert!(matches!(
            err,
            ZedError::UnsupportedVersion { version: None, .. }
        ));
    }
}
