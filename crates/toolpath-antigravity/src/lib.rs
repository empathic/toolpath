#![doc = include_str!("../README.md")]

pub mod derive;
pub mod error;
pub mod io;
pub mod paths;
pub mod project;
pub mod proto;
pub mod provider;
pub mod reader;
pub mod step_types;
pub mod types;

pub use error::{AntigravityError, Result};
pub use io::ConvoIO;
pub use paths::PathResolver;
pub use project::{
    AntigravityProjector, write_conversation_db, write_conversation_db_overwrite,
    write_conversation_tree,
};
pub use provider::{
    AntigravityConvo, CHECKPOINT_EVENT_TYPE, CHECKPOINT_SUMMARY_KEY, DECODE_ERROR_KEY,
    PRODUCER_NAME, PROVIDER_ID, native_name, to_view, tool_category,
};
pub use reader::ConversationReader;
pub use types::{
    CheckpointBody, Conversation, DiffLine, FileEditResult, GenMetadata, InvokeSubagentResult,
    ModelUsage, SessionMetadata, Step, StepBody, StepMetadata, ToolCall, ToolStepResult,
    TrajectoryMetadata, TypedToolResult,
};
