//! Where Zed keeps its agent threads.
//!
//! Zed's native agent (the agent panel with a Zed-hosted or
//! bring-your-own-key model) stores every thread as one row of a SQLite
//! database, `threads.db`, under Zed's data directory
//! (`crates/agent/src/db.rs`: `paths::data_dir().join("threads")`).
//! `paths::data_dir()` (`crates/paths/src/paths.rs`) is:
//!
//! - macOS: `~/Library/Application Support/Zed`
//! - Linux / FreeBSD: `$FLATPAK_XDG_DATA_HOME/zed` when set, otherwise
//!   the XDG data dir (`$XDG_DATA_HOME`, default `~/.local/share`) + `zed`
//! - Windows: `%LOCALAPPDATA%\Zed`
//!
//! Threads run through Zed's *external* agents (Claude Code, Codex,
//! Gemini CLI, … over the Agent Client Protocol) are not in this
//! database: those agents write their own harness's session logs, which
//! the matching toolpath crate reads.

use std::path::{Path, PathBuf};

use crate::error::{Result, ZedError};

/// File name of the threads database.
pub const DB_FILE: &str = "threads.db";

/// Resolves the location of `threads.db`.
#[derive(Debug, Clone, Default)]
pub struct PathResolver {
    home: Option<PathBuf>,
    data_dir: Option<PathBuf>,
    db_file: Option<PathBuf>,
}

impl PathResolver {
    /// A resolver using the platform defaults.
    pub fn new() -> Self {
        Self::default()
    }

    /// Override the home directory the defaults are computed from.
    pub fn with_home(mut self, home: impl Into<PathBuf>) -> Self {
        self.home = Some(home.into());
        self
    }

    /// Override Zed's data directory (the parent of `threads/`).
    pub fn with_data_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.data_dir = Some(dir.into());
        self
    }

    /// Pin the database file exactly.
    pub fn with_db_file(mut self, file: impl Into<PathBuf>) -> Self {
        self.db_file = Some(file.into());
        self
    }

    fn home(&self) -> Result<PathBuf> {
        if let Some(h) = &self.home {
            return Ok(h.clone());
        }
        std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .ok_or(ZedError::NoHomeDirectory)
    }

    /// Zed's data directory.
    pub fn data_dir(&self) -> Result<PathBuf> {
        if let Some(d) = &self.data_dir {
            return Ok(d.clone());
        }
        let home = self.home()?;
        Ok(default_data_dir(&home, self.home.is_some()))
    }

    /// Path to `threads.db` (whether or not it exists).
    pub fn db_path(&self) -> Result<PathBuf> {
        if let Some(f) = &self.db_file {
            return Ok(f.clone());
        }
        Ok(self.data_dir()?.join("threads").join(DB_FILE))
    }
}

/// Platform default for Zed's data dir. When the home dir was pinned
/// (tests, `--home`), environment overrides are ignored so the result
/// depends only on `home`.
fn default_data_dir(home: &Path, pinned: bool) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Zed")
    } else if cfg!(target_os = "windows") {
        let base = (!pinned)
            .then(|| std::env::var_os("LOCALAPPDATA").map(PathBuf::from))
            .flatten()
            .unwrap_or_else(|| home.join("AppData").join("Local"));
        base.join("Zed")
    } else {
        let base = (!pinned)
            .then(|| {
                std::env::var_os("FLATPAK_XDG_DATA_HOME")
                    .or_else(|| std::env::var_os("XDG_DATA_HOME"))
                    .map(PathBuf::from)
            })
            .flatten()
            .unwrap_or_else(|| home.join(".local").join("share"));
        base.join("zed")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn db_path_under_pinned_home() {
        let r = PathResolver::new().with_home("/h");
        let p = r.db_path().unwrap();
        assert!(p.ends_with("threads/threads.db"), "{}", p.display());
        assert!(p.starts_with("/h"), "{}", p.display());
    }

    #[test]
    fn db_file_override_wins() {
        let r = PathResolver::new()
            .with_home("/h")
            .with_db_file("/x/threads.db");
        assert_eq!(r.db_path().unwrap(), PathBuf::from("/x/threads.db"));
    }

    #[test]
    fn data_dir_override() {
        let r = PathResolver::new().with_data_dir("/d");
        assert_eq!(
            r.db_path().unwrap(),
            PathBuf::from("/d/threads/threads.db")
        );
    }
}
