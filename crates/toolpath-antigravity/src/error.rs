//! Error types for `toolpath-antigravity`.

use std::path::PathBuf;
use thiserror::Error;

/// Errors produced when reading, deriving, or projecting Antigravity CLI conversations.
#[derive(Debug, Error)]
pub enum AntigravityError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("cannot determine home directory")]
    NoHomeDirectory,

    #[error("Antigravity CLI directory not found: {0}")]
    AntigravityDirectoryNotFound(PathBuf),

    #[error("Antigravity session not found: {0}")]
    SessionNotFound(String),

    #[error("conversation database already exists: {0}")]
    DatabaseAlreadyExists(PathBuf),

    #[error("malformed {what}: {detail}")]
    MalformedPayload { what: String, detail: String },

    #[error("projection error: {0}")]
    Project(String),
}

/// Crate-local result alias.
pub type Result<T> = std::result::Result<T, AntigravityError>;

impl From<AntigravityError> for toolpath_convo::ConvoError {
    fn from(err: AntigravityError) -> Self {
        toolpath_convo::ConvoError::Provider(err.to_string())
    }
}
