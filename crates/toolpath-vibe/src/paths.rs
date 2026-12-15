//! Where Mistral Vibe keeps its session logs.
//!
//! Vibe's home is `$VIBE_HOME` when set (expanded and resolved), otherwise
//! `~/.vibe` (`vibe/utils/vibe_home.py`: `get_vibe_home`). Session
//! folders sit under `<home>/logs/session`
//! (`vibe/core/paths/_vibe_home.py`: `SESSION_LOG_DIR`), unless the user
//! set `session_logging.save_dir` in Vibe's config
//! (`vibe/core/config/models.py`: `SessionLoggingConfig`). This crate does
//! not read Vibe's config, so use [`PathResolver::with_session_dir`] for
//! a relocated store.

use std::path::{Path, PathBuf};

use crate::error::{Result, VibeError};

/// Default prefix of a session folder name
/// (`SessionLoggingConfig.session_prefix`).
pub const SESSION_PREFIX: &str = "session";

/// Resolves the location of Vibe's session log directory.
#[derive(Debug, Clone, Default)]
pub struct PathResolver {
    home: Option<PathBuf>,
    vibe_home: Option<PathBuf>,
    session_dir: Option<PathBuf>,
}

impl PathResolver {
    /// A resolver using the platform defaults.
    pub fn new() -> Self {
        Self::default()
    }

    /// Override the user's home directory. While it is pinned, the
    /// `VIBE_HOME` environment variable is ignored so the result depends
    /// only on `home`.
    pub fn with_home(mut self, home: impl Into<PathBuf>) -> Self {
        self.home = Some(home.into());
        self
    }

    /// Override Vibe's home directory (the `VIBE_HOME` value).
    pub fn with_vibe_home(mut self, dir: impl Into<PathBuf>) -> Self {
        self.vibe_home = Some(dir.into());
        self
    }

    /// Pin the session log directory exactly.
    pub fn with_session_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.session_dir = Some(dir.into());
        self
    }

    fn home(&self) -> Result<PathBuf> {
        if let Some(h) = &self.home {
            return Ok(h.clone());
        }
        std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .ok_or(VibeError::NoHomeDirectory)
    }

    /// Vibe's home directory.
    pub fn vibe_home(&self) -> Result<PathBuf> {
        if let Some(d) = &self.vibe_home {
            return Ok(d.clone());
        }
        let home = self.home()?;
        Ok(default_vibe_home(&home, self.home.is_some()))
    }

    /// The directory holding the session folders (whether or not it
    /// exists).
    pub fn session_dir(&self) -> Result<PathBuf> {
        if let Some(d) = &self.session_dir {
            return Ok(d.clone());
        }
        Ok(self.vibe_home()?.join("logs").join("session"))
    }
}

/// `$VIBE_HOME` (with a leading `~` expanded), else `<home>/.vibe`. When
/// the home dir was pinned (tests, `--home`), the environment is ignored.
fn default_vibe_home(home: &Path, pinned: bool) -> PathBuf {
    if !pinned && let Some(v) = std::env::var_os("VIBE_HOME").filter(|v| !v.is_empty()) {
        let v = PathBuf::from(v);
        return match v.strip_prefix("~") {
            Ok(rest) => home.join(rest),
            Err(_) => v,
        };
    }
    home.join(".vibe")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_dir_under_pinned_home() {
        let r = PathResolver::new().with_home("/h");
        assert_eq!(
            r.session_dir().unwrap(),
            PathBuf::from("/h/.vibe/logs/session")
        );
    }

    #[test]
    fn vibe_home_override() {
        let r = PathResolver::new().with_vibe_home("/v");
        assert_eq!(r.session_dir().unwrap(), PathBuf::from("/v/logs/session"));
    }

    #[test]
    fn session_dir_override_wins() {
        let r = PathResolver::new()
            .with_home("/h")
            .with_session_dir("/x/sessions");
        assert_eq!(r.session_dir().unwrap(), PathBuf::from("/x/sessions"));
    }

    #[test]
    fn pinned_home_ignores_env() {
        // The pinned path never consults VIBE_HOME, whatever it is.
        let p = default_vibe_home(Path::new("/h"), true);
        assert_eq!(p, PathBuf::from("/h/.vibe"));
    }
}
