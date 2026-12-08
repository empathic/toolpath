#![doc = include_str!("../README.md")]

pub mod error;
pub mod io;
pub mod paths;
pub mod reader;
pub mod types;
pub(crate) mod v2;

pub use error::{ConvoError, Result};
pub use io::{ConvoIO, SessionHead};
pub use paths::PathResolver;
pub use reader::DbReader;
pub use types::{
    AssistantMessage, Message, MessageData, Part, PartData, Project, Session, SessionMetadata,
    ToolState, UserMessage,
};

pub mod provider;
pub use provider::{
    OpencodeConvo, background_ends, background_launch, native_name, to_view, tool_category,
};

pub mod derive;
pub mod project;
pub mod watcher;
pub use watcher::ConversationWatcher;
