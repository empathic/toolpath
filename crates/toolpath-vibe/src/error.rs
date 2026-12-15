//! Error types for `toolpath-vibe`.

use std::path::PathBuf;
use thiserror::Error;

/// Errors produced by the `toolpath-vibe` crate.
#[derive(Debug, Error)]
pub enum VibeError {
    /// Underlying I/O failure.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// JSON (de)serialization failure.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    /// No home directory could be determined.
    #[error("no home directory")]
    NoHomeDirectory,

    /// The session log directory does not exist.
    #[error("Vibe session directory not found: {0}")]
    SessionDirNotFound(PathBuf),

    /// No session folder holds this session id.
    #[error("session not found: {0}")]
    SessionNotFound(String),

    /// The id prefix matches more than one session.
    #[error("session id {id:?} is ambiguous ({count} sessions match)")]
    AmbiguousSession {
        /// The id or prefix that was asked for.
        id: String,
        /// How many sessions it matched.
        count: usize,
    },

    /// A session folder lacks `meta.json` or `messages.jsonl`, or
    /// `meta.json` is not a JSON object.
    #[error("session {id}: unreadable {file}")]
    Unreadable {
        /// Session id.
        id: String,
        /// The file that could not be used.
        file: &'static str,
    },
}

/// Result alias for this crate.
pub type Result<T> = std::result::Result<T, VibeError>;
