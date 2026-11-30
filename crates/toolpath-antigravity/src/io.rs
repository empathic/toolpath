//! Higher-level filesystem operations over [`PathResolver`] and [`ConversationReader`].

use crate::error::Result;
use crate::paths::PathResolver;
use crate::reader::ConversationReader;
use crate::types::{Conversation, SessionMetadata};
use std::path::{Path, PathBuf};

/// Filesystem facade over `~/.gemini/antigravity-cli/`.
#[derive(Debug, Clone, Default)]
pub struct ConvoIO {
    resolver: PathResolver,
}

impl ConvoIO {
    pub fn new() -> Self {
        Self {
            resolver: PathResolver::new(),
        }
    }

    pub fn with_resolver(resolver: PathResolver) -> Self {
        Self { resolver }
    }

    pub fn resolver(&self) -> &PathResolver {
        &self.resolver
    }

    pub fn exists(&self) -> bool {
        self.resolver.exists()
    }

    pub fn antigravity_dir(&self) -> Result<PathBuf> {
        self.resolver.antigravity_dir()
    }

    /// List all `.db` paths under `conversations/`, newest first.
    pub fn list_db_files(&self) -> Result<Vec<PathBuf>> {
        self.resolver.list_db_files()
    }

    /// Return lightweight metadata for every top-level (non-sub-agent) conversation,
    /// newest first. Child sub-agent databases are folded into their parent on read
    /// and excluded from top-level listings so each database's spend appears once.
    pub fn list_sessions(&self) -> Result<Vec<SessionMetadata>> {
        let all = self.list_all_sessions()?;
        Ok(all.into_iter().filter(|m| !m.is_subagent).collect())
    }

    /// Return lightweight metadata for every `.db` file, including sub-agent databases.
    pub fn list_all_sessions(&self) -> Result<Vec<SessionMetadata>> {
        let files = self.list_db_files()?;
        let mut metas = Vec::with_capacity(files.len());
        for path in files {
            match ConversationReader::read_metadata(&path) {
                Ok(m) => metas.push(m),
                Err(e) => eprintln!("Warning: failed to read {}: {}", path.display(), e),
            }
        }
        metas.sort_by_key(|m| std::cmp::Reverse(m.last_activity));
        Ok(metas)
    }

    /// Read a conversation by exact UUID or unique prefix, folding any child sub-agents.
    pub fn read_session(&self, session_id: &str) -> Result<Conversation> {
        let path = self.resolver.find_db_file(session_id)?;
        let dir = self.resolver.conversations_dir().ok();
        ConversationReader::read_db_with_subagents(&path, dir.as_deref())
    }

    /// Read a conversation directly from a `.db` file path (folding sibling sub-agents if present).
    pub fn read_session_db<P: AsRef<Path>>(&self, path: P) -> Result<Conversation> {
        ConversationReader::read_db_with_subagents(path.as_ref(), None)
    }

    /// Cheap metadata read for a single `.db` file.
    pub fn read_metadata<P: AsRef<Path>>(&self, path: P) -> Result<SessionMetadata> {
        ConversationReader::read_metadata(path.as_ref())
    }

    pub fn session_exists(&self, session_id: &str) -> bool {
        self.resolver.find_db_file(session_id).is_ok()
    }
}
