//! Error types for `toolpath-zed`.

use std::path::PathBuf;
use thiserror::Error;

/// Errors produced by the `toolpath-zed` crate.
#[derive(Debug, Error)]
pub enum ZedError {
    /// Underlying I/O failure (including zstd decoding).
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// JSON (de)serialization failure.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    /// SQLite failure while reading `threads.db`.
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    /// No home directory could be determined.
    #[error("no home directory")]
    NoHomeDirectory,

    /// `threads.db` does not exist at the resolved location.
    #[error("Zed threads database not found: {0}")]
    DatabaseNotFound(PathBuf),

    /// No row with this thread id.
    #[error("thread not found: {0}")]
    ThreadNotFound(String),

    /// The row's `data_type` is neither `json` nor `zstd`.
    #[error("thread {id}: unknown data_type {data_type:?}")]
    UnknownDataType {
        /// Thread id.
        id: String,
        /// The unrecognised `data_type` column value.
        data_type: String,
    },

    /// The thread blob was written by a Zed version whose format this
    /// crate does not read (anything but `version: "0.3.0"`).
    #[error("thread {id}: unsupported thread format version {version:?}")]
    UnsupportedVersion {
        /// Thread id.
        id: String,
        /// The blob's `version` field, or `None` when absent (legacy agent-1 threads).
        version: Option<String>,
    },
}

/// Result alias for this crate.
pub type Result<T> = std::result::Result<T, ZedError>;
