#![doc = include_str!("../README.md")]

#[cfg(feature = "watcher")]
pub mod async_watcher;
mod background;
pub(crate) mod chain;
mod constants;
pub mod derive;
pub mod error;
pub mod io;
pub mod paths;
pub mod project;
pub mod provider;
pub mod query;
pub mod reader;
pub mod types;
#[cfg(feature = "watcher")]
pub mod watcher;
pub mod writer;

#[cfg(feature = "watcher")]
pub use async_watcher::{AsyncConversationWatcher, WatcherConfig, WatcherHandle};
pub use chain::{build_succession_map, resolve_chain_with_map};
pub use error::{ConvoError, Result};
pub use io::ConvoIO;
pub use paths::PathResolver;
pub use project::ClaudeProjector;
pub use query::{ConversationQuery, HistoryQuery};
pub use reader::ConversationReader;
pub use types::{
    CacheCreation, ContentPart, Conversation, ConversationEntry, ConversationMetadata,
    HeaderlessLine, HistoryEntry, Line, Message, MessageContent, MessageRole, ToolResultContent,
    ToolResultRef, ToolUseRef, Usage,
};
#[cfg(feature = "watcher")]
pub use watcher::ConversationWatcher;
pub use writer::ConversationWriter;

/// High-level interface for reading Claude conversations.
///
/// This is the primary entry point for most use cases. It provides
/// convenient methods for reading conversations, listing projects,
/// and accessing conversation history.
///
/// **Chain-default:** `read_conversation` and `list_conversations` operate
/// on logical conversations (merged session chains). Use `read_segment`
/// and `list_segments` for single-file access.
///
/// # Example
///
/// ```rust,no_run
/// use toolpath_claude::ClaudeConvo;
///
/// let manager = ClaudeConvo::new();
///
/// // List all projects
/// let projects = manager.list_projects()?;
///
/// // Read a conversation (follows session chains automatically)
/// let convo = manager.read_conversation(
///     "/Users/alex/project",
///     "session-uuid"
/// )?;
///
/// println!("Conversation has {} messages", convo.message_count());
/// # Ok::<(), toolpath_claude::ConvoError>(())
/// ```
#[derive(Debug)]
pub struct ClaudeConvo {
    io: ConvoIO,
    chain_cache: std::cell::RefCell<std::collections::HashMap<String, chain::ChainIndex>>,
}

impl Clone for ClaudeConvo {
    fn clone(&self) -> Self {
        Self {
            io: self.io.clone(),
            chain_cache: std::cell::RefCell::new(self.chain_cache.borrow().clone()),
        }
    }
}

impl Default for ClaudeConvo {
    fn default() -> Self {
        Self::new()
    }
}

impl ClaudeConvo {
    /// Creates a new ClaudeConvo manager with default path resolution.
    pub fn new() -> Self {
        Self {
            io: ConvoIO::new(),
            chain_cache: std::cell::RefCell::new(std::collections::HashMap::new()),
        }
    }

    /// Creates a ClaudeConvo manager with a custom path resolver.
    ///
    /// This is useful for testing or when working with non-standard paths.
    ///
    /// # Example
    ///
    /// ```rust
    /// use toolpath_claude::{ClaudeConvo, PathResolver};
    ///
    /// let resolver = PathResolver::new()
    ///     .with_home("/custom/home")
    ///     .with_claude_dir("/custom/.claude");
    ///
    /// let manager = ClaudeConvo::with_resolver(resolver);
    /// ```
    pub fn with_resolver(resolver: PathResolver) -> Self {
        Self {
            io: ConvoIO::with_resolver(resolver),
            chain_cache: std::cell::RefCell::new(std::collections::HashMap::new()),
        }
    }

    /// Returns a reference to the underlying ConvoIO.
    pub fn io(&self) -> &ConvoIO {
        &self.io
    }

    /// Returns a reference to the path resolver.
    pub fn resolver(&self) -> &PathResolver {
        self.io.resolver()
    }

    /// Reads a conversation by project path and session ID.
    ///
    /// **Chain-aware:** if this session is part of a chain (file rotation),
    /// all segments are merged into a single `Conversation` with bridge
    /// entries filtered out and `segment_ids` populated.
    ///
    /// Use [`Self::read_segment`] for single-file access.
    pub fn read_conversation(&self, project_path: &str, session_id: &str) -> Result<Conversation> {
        let chain = self.chain_for(project_path, session_id)?;

        if chain.len() <= 1 {
            return self.io.read_conversation(project_path, session_id);
        }

        // Multi-segment: merge all segments
        let head = &chain[0];
        let mut merged = Conversation::new(head.clone());

        for segment_id in &chain {
            let convo = self.io.read_conversation(project_path, segment_id)?;

            if merged.started_at.is_none() {
                merged.started_at = convo.started_at;
            }
            merged.last_activity = convo.last_activity.or(merged.last_activity);
            if merged.project_path.is_none() {
                merged.project_path = convo.project_path.clone();
            }

            // Bridge entries are the predecessor's tail copied to the TOP of
            // a successor file — skip only that leading run. A foreign
            // `sessionId` deeper in the segment is data, not a bridge; the
            // old every-entry filter could erase a whole segment's turns and
            // usage when all its entries carried one (the `.orphaned-*`
            // failure shape). Headerless lines keep their place: a
            // segment's leading ones land before its first kept entry.
            let mut past_bridge = false;
            for line in convo.lines() {
                match line {
                    types::Line::Headerless(raw) => merged.add_headerless(raw.clone()),
                    types::Line::Entry(entry) => {
                        if !past_bridge && chain::is_bridge_entry(entry, segment_id) {
                            continue;
                        }
                        past_bridge = true;
                        merged.add_entry(entry.clone());
                    }
                }
            }
        }

        merged.segment_ids = chain;
        Ok(merged)
    }

    /// Reads conversation metadata without loading the full content.
    ///
    /// **Chain-aware:** merges the metadata of every segment, oldest
    /// first, with a rule per field.
    pub fn read_conversation_metadata(
        &self,
        project_path: &str,
        session_id: &str,
    ) -> Result<ConversationMetadata> {
        let chain = self.chain_for(project_path, session_id)?;

        if chain.len() <= 1 {
            return self.io.read_conversation_metadata(project_path, session_id);
        }

        let mut merged = self
            .io
            .read_conversation_metadata(project_path, &chain[0])?;
        for segment_id in &chain[1..] {
            let newer = self
                .io
                .read_conversation_metadata(project_path, segment_id)?;
            merged = merge_newer_segment(merged, newer);
        }
        merged.project_path = project_path.to_string();
        Ok(merged)
    }

    /// Lists logical conversation IDs for a project (chain heads only).
    ///
    /// Chained sessions collapse to a single entry (the head).
    /// Use [`Self::list_segments`] for all file stems.
    pub fn list_conversations(&self, project_path: &str) -> Result<Vec<String>> {
        self.chain_heads(project_path)
    }

    /// Lists metadata for all logical conversations in a project.
    ///
    /// Chain heads only. Results are sorted by last activity (most recent first).
    pub fn list_conversation_metadata(
        &self,
        project_path: &str,
    ) -> Result<Vec<ConversationMetadata>> {
        let heads = self.chain_heads(project_path)?;
        let mut metadata = Vec::new();

        for session_id in heads {
            match self.read_conversation_metadata(project_path, &session_id) {
                Ok(meta) => metadata.push(meta),
                Err(e) => {
                    eprintln!("Warning: Failed to read metadata for {}: {}", session_id, e);
                }
            }
        }

        metadata.sort_by_key(|m| std::cmp::Reverse(m.last_activity));
        Ok(metadata)
    }

    // ── Single-file access (opt-in) ──────────────────────────────────

    /// Reads a single JSONL file without following chains.
    pub fn read_segment(&self, project_path: &str, session_id: &str) -> Result<Conversation> {
        self.io.read_conversation(project_path, session_id)
    }

    /// Lists all file stems (including successor segments).
    pub fn list_segments(&self, project_path: &str) -> Result<Vec<String>> {
        self.io.list_conversations(project_path)
    }

    /// Lists all projects that have conversations.
    ///
    /// Returns the original project paths (e.g., "/Users/alex/project").
    pub fn list_projects(&self) -> Result<Vec<String>> {
        self.io.list_projects()
    }

    /// Reads the global history file.
    ///
    /// The history file contains a record of all queries across all projects.
    pub fn read_history(&self) -> Result<Vec<HistoryEntry>> {
        self.io.read_history()
    }

    /// Checks if the Claude directory exists.
    pub fn exists(&self) -> bool {
        self.io.exists()
    }

    /// Returns the path to the Claude directory.
    pub fn claude_dir_path(&self) -> Result<std::path::PathBuf> {
        self.io.claude_dir_path()
    }

    /// Checks if a specific conversation exists.
    pub fn conversation_exists(&self, project_path: &str, session_id: &str) -> Result<bool> {
        self.io.conversation_exists(project_path, session_id)
    }

    /// Checks if a project directory exists.
    pub fn project_exists(&self, project_path: &str) -> bool {
        self.io.project_exists(project_path)
    }

    /// Creates a query builder for a conversation.
    pub fn query<'a>(&self, conversation: &'a Conversation) -> ConversationQuery<'a> {
        ConversationQuery::new(conversation)
    }

    /// Creates a query builder for history entries.
    pub fn query_history<'a>(&self, history: &'a [HistoryEntry]) -> HistoryQuery<'a> {
        HistoryQuery::new(history)
    }

    /// Reads all conversations for a project.
    ///
    /// Returns a vector of conversations sorted by last activity.
    pub fn read_all_conversations(&self, project_path: &str) -> Result<Vec<Conversation>> {
        let session_ids = self.list_conversations(project_path)?;
        let mut conversations = Vec::new();

        for session_id in session_ids {
            match self.read_conversation(project_path, &session_id) {
                Ok(convo) => conversations.push(convo),
                Err(e) => {
                    eprintln!("Warning: Failed to read conversation {}: {}", session_id, e);
                }
            }
        }

        conversations.sort_by_key(|c| std::cmp::Reverse(c.last_activity));
        Ok(conversations)
    }

    /// Gets the most recent conversation for a project.
    pub fn most_recent_conversation(&self, project_path: &str) -> Result<Option<Conversation>> {
        let metadata = self.list_conversation_metadata(project_path)?;

        if let Some(latest) = metadata.first() {
            Ok(Some(
                self.read_conversation(project_path, &latest.session_id)?,
            ))
        } else {
            Ok(None)
        }
    }

    /// Resolves the full session chain containing `session_id`, returned
    /// in chronological order (oldest segment first).
    ///
    /// For single-segment sessions, returns `[session_id]`. This is the
    /// set of files [`Self::read_conversation`] would merge — appends
    /// land in the *last* segment while the chain keeps the first
    /// segment's id, so anything fingerprinting a conversation must
    /// stat every segment, not the head file alone. Uses the same
    /// cached chain index as the other chain surfaces; after a
    /// [`Self::list_conversations`] call it costs no extra IO.
    pub fn session_chain(&self, project_path: &str, session_id: &str) -> Result<Vec<String>> {
        self.chain_for(project_path, session_id)
    }

    /// Returns the chain head (earliest segment) for `session_id`.
    ///
    /// For single-segment sessions, returns `session_id` unchanged.
    #[allow(dead_code)]
    pub(crate) fn chain_head(&self, project_path: &str, session_id: &str) -> Result<String> {
        let chain = self.session_chain(project_path, session_id)?;
        Ok(chain
            .into_iter()
            .next()
            .unwrap_or_else(|| session_id.to_string()))
    }

    // ── Private helpers ──────────────────────────────────────────────

    /// Refresh the chain index for `project_path` and resolve the chain
    /// for `session_id`. RefCell borrow is scoped internally.
    fn chain_for(&self, project_path: &str, session_id: &str) -> Result<Vec<String>> {
        let mut cache = self.chain_cache.borrow_mut();
        let index = cache
            .entry(project_path.to_string())
            .or_insert_with(chain::ChainIndex::new);
        index.refresh(self.resolver(), project_path)?;
        Ok(index.resolve_chain(session_id))
    }

    /// Refresh the chain index and return chain heads.
    fn chain_heads(&self, project_path: &str) -> Result<Vec<String>> {
        let mut cache = self.chain_cache.borrow_mut();
        let index = cache
            .entry(project_path.to_string())
            .or_insert_with(chain::ChainIndex::new);
        index.refresh(self.resolver(), project_path)?;
        Ok(index.chain_heads())
    }

    /// Finds conversations that contain specific text.
    pub fn find_conversations_with_text(
        &self,
        project_path: &str,
        search_text: &str,
    ) -> Result<Vec<Conversation>> {
        let conversations = self.read_all_conversations(project_path)?;

        Ok(conversations
            .into_iter()
            .filter(|convo| {
                let query = ConversationQuery::new(convo);
                !query.contains_text(search_text).is_empty()
            })
            .collect())
    }
}

/// Merges the metadata of a session chain with the metadata of its
/// next segment. `merged` describes the segments so far. The result
/// describes the chain up to and including `newer`. Call it once per
/// segment, oldest segment first. The merge is not commutative:
/// `merged` and `newer` are not interchangeable.
///
/// Each field merges by its own rule:
///
/// - `session_id`: keep the first segment's value.
/// - `project_path`: keep the first segment's value.
/// - `file_path`: keep the first segment's value.
/// - `message_count`: add the two counts.
/// - `started_at`: keep the earlier of the two times, or the one time
///   that is present.
/// - `last_activity`: keep the later of the two times, or the one time
///   that is present.
/// - `first_user_message`: keep the message of `merged`, or take the
///   newer segment's when `merged` has none. The result is the first
///   message of the oldest segment that has one.
fn merge_newer_segment(
    merged: ConversationMetadata,
    newer: ConversationMetadata,
) -> ConversationMetadata {
    ConversationMetadata {
        session_id: merged.session_id,
        project_path: merged.project_path,
        file_path: merged.file_path,
        message_count: merged.message_count + newer.message_count,
        started_at: match (merged.started_at, newer.started_at) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        },
        last_activity: match (merged.last_activity, newer.last_activity) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        },
        first_user_message: merged.first_user_message.or(newer.first_user_message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, Utc};
    use std::fs;
    use tempfile::TempDir;

    fn setup_test_manager() -> (TempDir, ClaudeConvo) {
        let temp = TempDir::new().unwrap();
        let claude_dir = temp.path().join(".claude");
        fs::create_dir_all(claude_dir.join("projects/-test-project")).unwrap();

        let resolver = PathResolver::new().with_claude_dir(claude_dir);
        let manager = ClaudeConvo::with_resolver(resolver);

        (temp, manager)
    }

    #[test]
    fn test_basic_setup() {
        let (_temp, manager) = setup_test_manager();
        assert!(manager.exists());
    }

    #[test]
    fn test_list_projects() {
        let (_temp, manager) = setup_test_manager();
        let projects = manager.list_projects().unwrap();
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0], "/test/project");
    }

    #[test]
    fn test_project_exists() {
        let (_temp, manager) = setup_test_manager();
        assert!(manager.project_exists("/test/project"));
        assert!(!manager.project_exists("/nonexistent"));
    }

    fn setup_test_with_conversation() -> (TempDir, ClaudeConvo) {
        let temp = TempDir::new().unwrap();
        let claude_dir = temp.path().join(".claude");
        let project_dir = claude_dir.join("projects/-test-project");
        fs::create_dir_all(&project_dir).unwrap();

        let entry1 = r#"{"type":"user","uuid":"uuid-1","timestamp":"2024-01-01T00:00:00Z","cwd":"/test/project","message":{"role":"user","content":"Hello"}}"#;
        let entry2 = r#"{"type":"assistant","uuid":"uuid-2","timestamp":"2024-01-01T00:00:01Z","message":{"role":"assistant","content":"Hi there"}}"#;
        fs::write(
            project_dir.join("session-abc.jsonl"),
            format!("{}\n{}\n", entry1, entry2),
        )
        .unwrap();

        let resolver = PathResolver::new().with_claude_dir(claude_dir);
        let manager = ClaudeConvo::with_resolver(resolver);
        (temp, manager)
    }

    #[test]
    fn test_read_conversation() {
        let (_temp, manager) = setup_test_with_conversation();
        let convo = manager
            .read_conversation("/test/project", "session-abc")
            .unwrap();
        assert_eq!(convo.entries.len(), 2);
        assert_eq!(convo.message_count(), 2);
    }

    #[test]
    fn test_read_conversation_metadata() {
        let (_temp, manager) = setup_test_with_conversation();
        let meta = manager
            .read_conversation_metadata("/test/project", "session-abc")
            .unwrap();
        assert_eq!(meta.message_count, 2);
        assert_eq!(meta.session_id, "session-abc");
    }

    #[test]
    fn test_list_conversations() {
        let (_temp, manager) = setup_test_with_conversation();
        let sessions = manager.list_conversations("/test/project").unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0], "session-abc");
    }

    #[test]
    fn test_list_conversation_metadata() {
        let (_temp, manager) = setup_test_with_conversation();
        let metadata = manager.list_conversation_metadata("/test/project").unwrap();
        assert_eq!(metadata.len(), 1);
        assert_eq!(metadata[0].session_id, "session-abc");
    }

    #[test]
    fn test_conversation_exists() {
        let (_temp, manager) = setup_test_with_conversation();
        assert!(
            manager
                .conversation_exists("/test/project", "session-abc")
                .unwrap()
        );
        assert!(
            !manager
                .conversation_exists("/test/project", "nonexistent")
                .unwrap()
        );
    }

    #[test]
    fn test_io_accessor() {
        let (_temp, manager) = setup_test_with_conversation();
        assert!(manager.io().exists());
    }

    #[test]
    fn test_resolver_accessor() {
        let (_temp, manager) = setup_test_with_conversation();
        assert!(manager.resolver().exists());
    }

    #[test]
    fn test_claude_dir_path() {
        let (_temp, manager) = setup_test_with_conversation();
        let path = manager.claude_dir_path().unwrap();
        assert!(path.exists());
    }

    #[test]
    fn test_read_all_conversations() {
        let (_temp, manager) = setup_test_with_conversation();
        let convos = manager.read_all_conversations("/test/project").unwrap();
        assert_eq!(convos.len(), 1);
    }

    #[test]
    fn test_most_recent_conversation() {
        let (_temp, manager) = setup_test_with_conversation();
        let convo = manager.most_recent_conversation("/test/project").unwrap();
        assert!(convo.is_some());
    }

    #[test]
    fn test_most_recent_conversation_empty() {
        let (_temp, manager) = setup_test_manager();
        // No conversations in this project
        let convo = manager.most_recent_conversation("/test/project").unwrap();
        assert!(convo.is_none());
    }

    #[test]
    fn test_find_conversations_with_text() {
        let (_temp, manager) = setup_test_with_conversation();
        let results = manager
            .find_conversations_with_text("/test/project", "Hello")
            .unwrap();
        assert_eq!(results.len(), 1);

        let no_results = manager
            .find_conversations_with_text("/test/project", "nonexistent text xyz")
            .unwrap();
        assert!(no_results.is_empty());
    }

    #[test]
    fn test_query_helper() {
        let (_temp, manager) = setup_test_with_conversation();
        let convo = manager
            .read_conversation("/test/project", "session-abc")
            .unwrap();
        let q = manager.query(&convo);
        let users = q.by_role(MessageRole::User);
        assert_eq!(users.len(), 1);
    }

    #[test]
    fn test_query_history_helper() {
        let (_temp, manager) = setup_test_manager();
        let history: Vec<HistoryEntry> = vec![];
        let q = manager.query_history(&history);
        let results = q.recent(5);
        assert!(results.is_empty());
    }

    #[test]
    fn test_read_history_no_file() {
        let (_temp, manager) = setup_test_manager();
        let history = manager.read_history().unwrap();
        assert!(history.is_empty());
    }

    #[test]
    fn test_default_impl() {
        // Test that Default trait works
        let _manager = ClaudeConvo::default();
    }

    // ── Session chain convenience methods ────────────────────────────

    fn setup_chained_conversations() -> (TempDir, ClaudeConvo) {
        let temp = TempDir::new().unwrap();
        let claude_dir = temp.path().join(".claude");
        let project_dir = claude_dir.join("projects/-test-project");
        fs::create_dir_all(&project_dir).unwrap();

        // session-a: standalone start
        fs::write(
            project_dir.join("session-a.jsonl"),
            r#"{"uuid":"a1","type":"user","timestamp":"2024-01-01T00:00:00Z","sessionId":"session-a","message":{"role":"user","content":"Start"}}"#,
        ).unwrap();

        // session-b: successor of a (bridge entry points to a)
        let b = [
            r#"{"uuid":"b0","type":"user","timestamp":"2024-01-01T01:00:00Z","sessionId":"session-a","message":{"role":"user","content":"Bridge"}}"#,
            r#"{"uuid":"b1","type":"user","timestamp":"2024-01-01T01:00:01Z","sessionId":"session-b","message":{"role":"user","content":"Middle"}}"#,
        ];
        fs::write(project_dir.join("session-b.jsonl"), b.join("\n")).unwrap();

        // session-c: successor of b
        let c = [
            r#"{"uuid":"c0","type":"user","timestamp":"2024-01-01T02:00:00Z","sessionId":"session-b","message":{"role":"user","content":"Bridge"}}"#,
            r#"{"uuid":"c1","type":"user","timestamp":"2024-01-01T02:00:01Z","sessionId":"session-c","message":{"role":"user","content":"End"}}"#,
        ];
        fs::write(project_dir.join("session-c.jsonl"), c.join("\n")).unwrap();

        let resolver = PathResolver::new().with_claude_dir(claude_dir);
        (temp, ClaudeConvo::with_resolver(resolver))
    }

    #[test]
    fn test_session_chain_full() {
        let (_temp, manager) = setup_chained_conversations();
        let chain = manager.session_chain("/test/project", "session-a").unwrap();
        assert_eq!(chain, vec!["session-a", "session-b", "session-c"]);
    }

    #[test]
    fn test_session_chain_from_middle() {
        let (_temp, manager) = setup_chained_conversations();
        let chain = manager.session_chain("/test/project", "session-b").unwrap();
        assert_eq!(chain, vec!["session-a", "session-b", "session-c"]);
    }

    #[test]
    fn test_session_chain_single() {
        let (_temp, manager) = setup_test_with_conversation();
        let chain = manager
            .session_chain("/test/project", "session-abc")
            .unwrap();
        assert_eq!(chain, vec!["session-abc"]);
    }

    #[test]
    fn test_chain_head_from_tail() {
        let (_temp, manager) = setup_chained_conversations();
        let head = manager.chain_head("/test/project", "session-c").unwrap();
        assert_eq!(head, "session-a");
    }

    #[test]
    fn test_chain_head_already_head() {
        let (_temp, manager) = setup_chained_conversations();
        let head = manager.chain_head("/test/project", "session-a").unwrap();
        assert_eq!(head, "session-a");
    }

    #[test]
    fn test_chain_head_single_session() {
        let (_temp, manager) = setup_test_with_conversation();
        let head = manager.chain_head("/test/project", "session-abc").unwrap();
        assert_eq!(head, "session-abc");
    }

    // ── Chain-default API tests ──────────────────────────────────────

    #[test]
    fn test_read_conversation_follows_chain() {
        let (_temp, manager) = setup_chained_conversations();

        // Reading from any segment returns the full merged conversation
        let convo = manager
            .read_conversation("/test/project", "session-a")
            .unwrap();
        assert_eq!(convo.session_id, "session-a");
        assert_eq!(
            convo.segment_ids,
            vec!["session-a", "session-b", "session-c"]
        );
        // a1, b1, c1 (bridge entries b0 and c0 filtered out)
        assert_eq!(convo.entries.len(), 3);
        assert_eq!(convo.entries[0].uuid, "a1");
        assert_eq!(convo.entries[1].uuid, "b1");
        assert_eq!(convo.entries[2].uuid, "c1");

        // From the middle
        let convo_b = manager
            .read_conversation("/test/project", "session-b")
            .unwrap();
        assert_eq!(
            convo_b.segment_ids,
            vec!["session-a", "session-b", "session-c"]
        );
        assert_eq!(convo_b.entries.len(), 3);

        // From the tail
        let convo_c = manager
            .read_conversation("/test/project", "session-c")
            .unwrap();
        assert_eq!(convo_c.entries.len(), 3);
    }

    #[test]
    fn test_bridge_skip_is_leading_run_only() {
        // A foreign sessionId deeper in a segment is data, not a bridge —
        // resumed sessions can interleave entries stamped with a prior id.
        // Only the leading run at the top of a successor file is the copied
        // predecessor tail.
        let temp = TempDir::new().unwrap();
        let claude_dir = temp.path().join(".claude");
        let project_dir = claude_dir.join("projects/-test-project");
        fs::create_dir_all(&project_dir).unwrap();

        fs::write(
            project_dir.join("session-a.jsonl"),
            r#"{"uuid":"a1","type":"user","timestamp":"2024-01-01T00:00:00Z","sessionId":"session-a","message":{"role":"user","content":"Start"}}"#,
        ).unwrap();
        let b = [
            r#"{"uuid":"b0","type":"user","timestamp":"2024-01-01T01:00:00Z","sessionId":"session-a","message":{"role":"user","content":"Bridge"}}"#,
            r#"{"uuid":"b1","type":"user","timestamp":"2024-01-01T01:00:01Z","sessionId":"session-b","message":{"role":"user","content":"Own"}}"#,
            r#"{"uuid":"b2","type":"user","timestamp":"2024-01-01T01:00:02Z","sessionId":"session-a","message":{"role":"user","content":"Foreign but kept"}}"#,
        ];
        fs::write(project_dir.join("session-b.jsonl"), b.join("\n")).unwrap();

        let resolver = PathResolver::new().with_claude_dir(claude_dir);
        let manager = ClaudeConvo::with_resolver(resolver);
        let convo = manager
            .read_conversation("/test/project", "session-a")
            .unwrap();

        // b0 (leading bridge) filtered; b2 (mid-segment foreign id) kept.
        let uuids: Vec<&str> = convo.entries.iter().map(|e| e.uuid.as_str()).collect();
        assert_eq!(uuids, vec!["a1", "b1", "b2"]);
    }

    #[test]
    fn test_chain_merge_keeps_headerless_lines_at_their_segment_position() {
        // Each segment opens with headerless lines. The successor's land
        // before its own first kept entry, not at the front of the merge.
        let temp = TempDir::new().unwrap();
        let claude_dir = temp.path().join(".claude");
        let project_dir = claude_dir.join("projects/-test-project");
        fs::create_dir_all(&project_dir).unwrap();

        let a = [
            r#"{"type":"permission-mode","permissionMode":"default","sessionId":"session-a"}"#,
            r#"{"uuid":"a1","type":"user","timestamp":"2024-01-01T00:00:00Z","sessionId":"session-a","message":{"role":"user","content":"Start"}}"#,
            r#"{"type":"last-prompt","lastPrompt":"Start","sessionId":"session-a"}"#,
        ];
        fs::write(project_dir.join("session-a.jsonl"), a.join("\n")).unwrap();
        let b = [
            r#"{"type":"file-history-snapshot","messageId":"m-1","snapshot":{"messageId":"m-1","trackedFileBackups":{},"timestamp":"2024-01-01T01:00:00.000Z"},"isSnapshotUpdate":false}"#,
            r#"{"type":"queue-operation","operation":"enqueue","timestamp":"2024-01-01T01:00:00.000Z"}"#,
            r#"{"uuid":"b0","type":"user","timestamp":"2024-01-01T01:00:00Z","sessionId":"session-a","message":{"role":"user","content":"Bridge"}}"#,
            r#"{"uuid":"b1","type":"user","timestamp":"2024-01-01T01:00:01Z","sessionId":"session-b","message":{"role":"user","content":"Own"}}"#,
            r#"{"type":"ai-title","aiTitle":"t","sessionId":"session-b"}"#,
        ];
        fs::write(project_dir.join("session-b.jsonl"), b.join("\n")).unwrap();

        let resolver = PathResolver::new().with_claude_dir(claude_dir);
        let manager = ClaudeConvo::with_resolver(resolver);
        let convo = manager
            .read_conversation("/test/project", "session-a")
            .unwrap();

        let lines: Vec<String> = convo
            .lines()
            .map(|line| match line {
                types::Line::Headerless(raw) => raw["type"].as_str().unwrap().to_string(),
                types::Line::Entry(e) => e.uuid.clone(),
            })
            .collect();
        assert_eq!(
            lines,
            vec![
                "permission-mode",
                "a1",
                "last-prompt",
                "file-history-snapshot",
                "queue-operation",
                "b1",
                "ai-title"
            ]
        );
    }

    #[test]
    fn test_list_conversations_returns_chain_heads() {
        let (_temp, manager) = setup_chained_conversations();

        let sessions = manager.list_conversations("/test/project").unwrap();
        // Three files but only one chain head
        assert_eq!(sessions.len(), 1);
        assert!(sessions.contains(&"session-a".to_string()));
    }

    #[test]
    fn test_read_segment_single_file() {
        let (_temp, manager) = setup_chained_conversations();

        // read_segment returns only the single file, not merged
        let segment = manager.read_segment("/test/project", "session-b").unwrap();
        assert_eq!(segment.session_id, "session-b");
        assert_eq!(segment.entries.len(), 2); // b0 (bridge) + b1
        assert!(segment.segment_ids.is_empty());
    }

    #[test]
    fn test_list_segments_returns_all() {
        let (_temp, manager) = setup_chained_conversations();

        let mut segments = manager.list_segments("/test/project").unwrap();
        segments.sort();
        assert_eq!(segments, vec!["session-a", "session-b", "session-c"]);
    }

    #[test]
    fn test_read_conversation_metadata_aggregates_chain() {
        let (_temp, manager) = setup_chained_conversations();

        let meta = manager
            .read_conversation_metadata("/test/project", "session-a")
            .unwrap();
        assert_eq!(meta.session_id, "session-a");
        // a: 1 msg, b: 2 msgs, c: 2 msgs = 5 total
        assert_eq!(meta.message_count, 5);
        // started_at from first segment, last_activity from last
        assert!(meta.started_at.is_some());
        assert!(meta.last_activity.is_some());
        assert!(meta.last_activity > meta.started_at);
    }

    fn segment(id: &str, messages: usize, times: Option<(&str, &str)>) -> ConversationMetadata {
        let at = |t: &str| t.parse::<DateTime<Utc>>().unwrap();
        ConversationMetadata {
            session_id: id.to_string(),
            project_path: "/p".to_string(),
            file_path: format!("/p/{id}.jsonl").into(),
            message_count: messages,
            started_at: times.map(|(s, _)| at(s)),
            last_activity: times.map(|(_, e)| at(e)),
            first_user_message: None,
        }
    }

    #[test]
    fn merge_newer_segment_keeps_the_first_segment_identity() {
        let merged = merge_newer_segment(segment("a", 1, None), segment("b", 2, None));
        assert_eq!(merged.session_id, "a");
        assert_eq!(merged.file_path, std::path::PathBuf::from("/p/a.jsonl"));
        assert_eq!(merged.message_count, 3);
    }

    #[test]
    fn merge_newer_segment_spans_the_earliest_start_to_the_latest_activity() {
        let merged = merge_newer_segment(
            segment(
                "a",
                1,
                Some(("2024-01-01T00:00:00Z", "2024-01-01T01:00:00Z")),
            ),
            segment(
                "b",
                1,
                Some(("2024-01-02T00:00:00Z", "2024-01-02T01:00:00Z")),
            ),
        );
        assert_eq!(
            merged.started_at.unwrap().to_rfc3339(),
            "2024-01-01T00:00:00+00:00"
        );
        assert_eq!(
            merged.last_activity.unwrap().to_rfc3339(),
            "2024-01-02T01:00:00+00:00"
        );
    }

    #[test]
    fn merge_newer_segment_without_timestamps_keeps_the_chain_times() {
        let merged = merge_newer_segment(
            segment(
                "a",
                1,
                Some(("2024-01-01T00:00:00Z", "2024-01-01T01:00:00Z")),
            ),
            segment("b", 0, None),
        );
        assert!(merged.started_at.is_some());
        assert!(merged.last_activity.is_some());
    }

    #[test]
    fn merge_newer_segment_keeps_the_oldest_first_prompt() {
        let merged = merge_newer_segment(
            segment("a", 1, None),
            ConversationMetadata {
                first_user_message: Some("second".to_string()),
                ..segment("b", 1, None)
            },
        );
        let merged = merge_newer_segment(
            merged,
            ConversationMetadata {
                first_user_message: Some("third".to_string()),
                ..segment("c", 1, None)
            },
        );
        assert_eq!(merged.first_user_message.as_deref(), Some("second"));
    }
}
