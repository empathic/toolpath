//! Filesystem layout for Google Antigravity CLI (`agy`) state.
//!
//! Conversations live flat at `~/.gemini/antigravity-cli/conversations/<uuid>.db`,
//! with optional title annotations at `~/.gemini/antigravity-cli/annotations/<uuid>.pbtxt`.

use crate::error::{AntigravityError, Result};
use std::fs;
use std::path::{Path, PathBuf};

const GEMINI_DIR: &str = ".gemini";
const ANTIGRAVITY_SUBDIR: &str = "antigravity-cli";
const CONVERSATIONS_SUBDIR: &str = "conversations";
const ANNOTATIONS_SUBDIR: &str = "annotations";

/// Builder-style resolver over `~/.gemini/antigravity-cli/`.
#[derive(Debug, Clone)]
pub struct PathResolver {
    home_dir: Option<PathBuf>,
    antigravity_dir: Option<PathBuf>,
}

impl Default for PathResolver {
    fn default() -> Self {
        Self::new()
    }
}

impl PathResolver {
    pub fn new() -> Self {
        Self {
            home_dir: dirs::home_dir(),
            antigravity_dir: None,
        }
    }

    pub fn with_home<P: Into<PathBuf>>(mut self, home: P) -> Self {
        self.home_dir = Some(home.into());
        self
    }

    /// Override the `~/.gemini/antigravity-cli` root directory directly.
    pub fn with_antigravity_dir<P: Into<PathBuf>>(mut self, dir: P) -> Self {
        self.antigravity_dir = Some(dir.into());
        self
    }

    pub fn home_dir(&self) -> Result<&Path> {
        self.home_dir
            .as_deref()
            .ok_or(AntigravityError::NoHomeDirectory)
    }

    pub fn antigravity_dir(&self) -> Result<PathBuf> {
        if let Some(d) = &self.antigravity_dir {
            return Ok(d.clone());
        }
        Ok(self.home_dir()?.join(GEMINI_DIR).join(ANTIGRAVITY_SUBDIR))
    }

    pub fn conversations_dir(&self) -> Result<PathBuf> {
        Ok(self.antigravity_dir()?.join(CONVERSATIONS_SUBDIR))
    }

    pub fn annotations_dir(&self) -> Result<PathBuf> {
        Ok(self.antigravity_dir()?.join(ANNOTATIONS_SUBDIR))
    }

    pub fn exists(&self) -> bool {
        self.antigravity_dir().map(|p| p.exists()).unwrap_or(false)
    }

    /// Expected path for a conversation database `<conversations_dir>/<id>.db`.
    pub fn conversation_db(&self, session_id: &str) -> Result<PathBuf> {
        Ok(self.conversations_dir()?.join(format!("{session_id}.db")))
    }

    /// Expected path for an annotation file `<annotations_dir>/<id>.pbtxt`.
    pub fn annotation_file(&self, session_id: &str) -> Result<PathBuf> {
        Ok(self.annotations_dir()?.join(format!("{session_id}.pbtxt")))
    }

    /// Enumerate every `<uuid>.db` file under `conversations/`, newest first
    /// (considering both `.db` and `.db-wal` mtime).
    pub fn list_db_files(&self) -> Result<Vec<PathBuf>> {
        let dir = self.conversations_dir()?;
        if !dir.exists() {
            return Ok(Vec::new());
        }
        let mut files = Vec::new();
        for entry in fs::read_dir(&dir)?.flatten() {
            let path = entry.path();
            if entry.file_type().map(|t| t.is_file()).unwrap_or(false)
                && path.extension().and_then(|e| e.to_str()) == Some("db")
            {
                files.push(path);
            }
        }
        files.sort_by_key(|p| std::cmp::Reverse(db_mtime_nanos(p)));
        Ok(files)
    }

    /// Resolve a session identifier (exact UUID stem or unique prefix) to its `.db` file.
    pub fn find_db_file(&self, session_id: &str) -> Result<PathBuf> {
        let exact = self.conversation_db(session_id)?;
        if exact.is_file() {
            return Ok(exact);
        }
        let all = self.list_db_files()?;
        let matches: Vec<&PathBuf> = all
            .iter()
            .filter(|p| {
                db_stem(p)
                    .map(|s| s.starts_with(session_id))
                    .unwrap_or(false)
            })
            .collect();
        match matches.len() {
            0 => Err(AntigravityError::SessionNotFound(session_id.to_string())),
            1 => Ok(matches[0].clone()),
            _ => Err(AntigravityError::SessionNotFound(format!(
                "{session_id} (ambiguous — {} matches)",
                matches.len()
            ))),
        }
    }

    /// Read the optional title from `annotations/<id>.pbtxt`.
    pub fn read_annotation_title(&self, session_id: &str) -> Option<String> {
        let path = self.annotation_file(session_id).ok()?;
        read_annotation_title_from_path(&path)
    }
}

/// Extract the stem of a `<uuid>.db` path.
pub fn db_stem(path: &Path) -> Option<&str> {
    path.file_stem().and_then(|s| s.to_str())
}

/// Path to the SQLite `-wal` sidecar for `db_path`.
pub fn wal_path_for(db_path: &Path) -> PathBuf {
    let mut os = db_path.as_os_str().to_os_string();
    os.push("-wal");
    PathBuf::from(os)
}

/// Read `title:"..."` from a `.pbtxt` annotation file, if present.
pub fn read_annotation_title_from_path(path: &Path) -> Option<String> {
    let content = fs::read_to_string(path).ok()?;
    parse_pbtxt_title(&content)
}

/// Parse a `title:"..."` line from text-format protobuf (`annotations/<id>.pbtxt`).
pub fn parse_pbtxt_title(content: &str) -> Option<String> {
    for line in content.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("title:") else {
            continue;
        };
        let rest = rest.trim();
        let Some(inner) = rest.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
            continue;
        };
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('r') => out.push('\r'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => break,
                }
            } else {
                out.push(c);
            }
        }
        if !out.is_empty() {
            return Some(out);
        }
    }
    None
}

fn db_mtime_nanos(path: &Path) -> u128 {
    let mtime = |p: &Path| {
        fs::metadata(p)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    };
    let main = mtime(path);
    let wal = mtime(&wal_path_for(path));
    main.max(wal)
}

mod dirs {
    use std::env;
    use std::path::PathBuf;

    pub fn home_dir() -> Option<PathBuf> {
        env::var_os("HOME")
            .or_else(|| env::var_os("USERPROFILE"))
            .map(PathBuf::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn defaults_under_home_gemini_antigravity_cli() {
        let temp = TempDir::new().unwrap();
        let r = PathResolver::new().with_home(temp.path());
        assert_eq!(
            r.antigravity_dir().unwrap(),
            temp.path().join(".gemini/antigravity-cli")
        );
        assert_eq!(
            r.conversations_dir().unwrap(),
            temp.path().join(".gemini/antigravity-cli/conversations")
        );
    }

    #[test]
    fn lists_only_db_files_and_resolves_exact_and_prefix() {
        let temp = TempDir::new().unwrap();
        let root = temp.path().join("agy");
        let conv = root.join("conversations");
        fs::create_dir_all(&conv).unwrap();
        fs::write(conv.join("aaaa-1111.db"), b"").unwrap();
        fs::write(conv.join("aaaa-1111.db-wal"), b"").unwrap();
        fs::write(conv.join("bbbb-2222.db"), b"").unwrap();
        fs::write(conv.join("legacy.pb"), b"").unwrap();

        let r = PathResolver::new().with_antigravity_dir(&root);
        let list = r.list_db_files().unwrap();
        assert_eq!(list.len(), 2);

        assert_eq!(
            r.find_db_file("aaaa-1111").unwrap(),
            conv.join("aaaa-1111.db")
        );
        assert_eq!(r.find_db_file("bbbb").unwrap(), conv.join("bbbb-2222.db"));
        assert!(matches!(
            r.find_db_file("missing").unwrap_err(),
            AntigravityError::SessionNotFound(_)
        ));
    }

    #[test]
    fn ambiguous_prefix_errors() {
        let temp = TempDir::new().unwrap();
        let root = temp.path().join("agy");
        let conv = root.join("conversations");
        fs::create_dir_all(&conv).unwrap();
        fs::write(conv.join("abc-1.db"), b"").unwrap();
        fs::write(conv.join("abc-2.db"), b"").unwrap();

        let r = PathResolver::new().with_antigravity_dir(&root);
        assert!(matches!(
            r.find_db_file("abc").unwrap_err(),
            AntigravityError::SessionNotFound(_)
        ));
    }

    #[test]
    fn parses_pbtxt_annotation_title() {
        assert_eq!(
            parse_pbtxt_title("title:\"Refactor \\\"Parser\\\" Errors\"\n").as_deref(),
            Some("Refactor \"Parser\" Errors")
        );
        assert_eq!(parse_pbtxt_title("title:\"\""), None);
    }
}
