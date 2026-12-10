//! Conversation watching/tailing functionality.
//!
//! Provides a way to watch a conversation for new entries without re-processing
//! entries that have already been seen.
//!
//! # Following a session into another file
//!
//! A watcher tails one file and moves to another when the live session
//! does. Whenever a poll finds nothing new in the file it is on, it looks
//! for the file the session went on in. The look is one directory
//! listing, one read of the opening lines of each file not seen before,
//! and a `stat` of each file whose opening lines were not all written
//! yet. It looks in this order:
//!
//! 1. **A continuation**: a file whose first `sessionId` names this one
//!    (Claude Code's bridge entry). The same conversation, next file;
//!    [`SessionVia::Continuation`].
//! 2. **A `/clear`**: a file whose opening `derived-from` record names
//!    this file, or an earlier file of the same conversation, with
//!    `via: "clear"`, and that **began at or after this file's last
//!    entry**. The same process, a new conversation;
//!    [`SessionVia::Clear`].
//!
//! The condition on when the cleared file began is what tells where the
//! process is. In the transcripts sampled a cleared session's file was
//! never written again once the new one began (7 of 7; the clear itself
//! writes it nothing), so the new file begins after the old one's last
//! entry. A session that has an entry later than the file it was cleared
//! into was written again since, by `claude --resume`: the process is on
//! the session, not on that file, and the watcher stays. If it is then
//! cleared again, the newer file is the one that began after its last
//! entry. Both times are `timestamp`s Claude Code wrote in the files (the
//! last entry of the watched file, the first timestamped line of the
//! cleared one), not file-system times, which change when a file is
//! copied or synced. Of several files that qualify, the one that began
//! last; at the same instant, the greatest id. A cleared file is followed
//! once it holds a timestamped line: its record alone, written a moment
//! earlier, does not say when it began.
//!
//! The watcher then reads that file from its start, and looks again from
//! there, so a session cleared twice (A, B, C) is followed to C whether B
//! and C were there when the watcher started or appear while it runs,
//! and a file reached by a clear can rotate and the other way round. A
//! session id is followed into once: links that loop are not followed
//! round.
//!
//! Not followed:
//!
//! - A `derived-from` link of any other kind. A `subprocess` is another
//!   process (its parent goes on being written), and no `resume` or
//!   `compact` was seen linking two files. They are there to read
//!   ([`ClaudeConvo::session_lineage`]).
//! - A `clear` recorded only later in a file, not among its opening
//!   lines (one file of an older version).
//! - **A session written again after the watcher left it.** The watcher
//!   does not go back: a session cleared into B, followed there, and
//!   then resumed is no longer watched. Start a watcher on it.
//!
//! Each move is reported: [`ConversationWatcher::take_pending_changes`],
//! and [`toolpath_convo::WatcherEvent::SessionChanged`] with the real
//! `via` from the [`toolpath_convo::ConversationWatcher`] poll, before
//! the new file's turns, dated by the new file's first timestamp
//! ([`SessionChange::at`]). The file moved to is then read like any
//! other: the poll that moves sends all of it at once, as the first poll
//! sends the file the watcher starts on (no poll is bounded).
//!
//! ## Which conversation a turn is of
//!
//! Every turn the [`toolpath_convo::ConversationWatcher`] poll sends
//! carries the conversation it was read from in
//! [`toolpath_convo::Turn::session_id`]: the first segment of the
//! conversation's chain, the id [`ClaudeConvo::read_conversation`] and
//! `load_conversation` take, which a whole read of the conversation puts
//! on every turn too. The chain head, not the file: a rotation keeps the
//! conversation, and its id, while the file changes, so a consumer
//! compares a turn's `session_id` with one id per conversation (the head
//! it started on, then each new conversation's `to`) and never with the
//! file a watcher is on. A `/clear` begins a new chain, whose head is the
//! file moved to. After a clear, an update for a turn of the conversation
//! left (below) keeps that conversation's id.
//!
//! ## What a move keeps
//!
//! The turns held for a later result and the fold over background work,
//! whatever the `via`. A `/clear` ends the conversation, not the
//! process, and what the process left running runs on: in 5 of 8 sampled
//! clears the new file holds notifications (monitor events, a `killed`
//! end) for work launched in the old one. So after a clear the watcher
//! still sends a [`toolpath_convo::WatcherEvent::TurnUpdated`] for a turn
//! of the old file when the new file records a report or the end of work
//! that turn launched. This is the one place a watcher knows more than a
//! whole read: a whole read of the old conversation stops at its last
//! line and shows that work as running, and a whole read of the new one
//! has no launch to put the end on. The update is for a turn of the
//! conversation left, not of the new one: a consumer that reset its turn
//! list at the change does not add it there. It keeps the turns with
//! unfinished background work to apply such updates to, or drops them.
//!
//! ## What a long-lived watcher holds
//!
//! - The ids of the entries seen in the file it is on, and in the earlier
//!   files of the same conversation (a rotation). Those of a conversation
//!   left by a `/clear` are let go of at the move: the watcher never
//!   reads that file again. [`ConversationWatcher::seen_count`] still
//!   counts them.
//! - One id for each session it has been on.
//! - The turns that can still change. A turn whose call never gets a
//!   result, or whose background work never gets its end (40 of 356
//!   sampled waiting subagents; every run of a process that died), is
//!   held for as long as the watcher lives, across clears too: nothing in
//!   a transcript says such work is gone.
//! - Notifications read before the launch they are news of, only while a
//!   call that could be that launch still awaits its result.

use crate::ClaudeConvo;
use crate::chain;
use crate::error::Result;
use crate::types::{Conversation, ConversationEntry, MessageRole};
use std::collections::HashSet;
use toolpath_convo::{SessionChange, SessionVia};

/// Watches a conversation for new entries.
///
/// Tracks which entries have been seen (by UUID) and only returns new entries
/// on subsequent polls.
///
/// Uses `read_segment` (single-file) internally — the watcher tails
/// individual files and follows the session into the next one (a
/// rotation, a `/clear`) via `ChainIndex`; see the [module docs](self).
///
/// # Example
///
/// ```rust,no_run
/// use toolpath_claude::{ClaudeConvo, ConversationWatcher};
///
/// let manager = ClaudeConvo::new();
/// let mut watcher = ConversationWatcher::new(
///     manager,
///     "/path/to/project".to_string(),
///     "session-uuid".to_string(),
/// );
///
/// // First poll returns all existing entries
/// let entries = watcher.poll().unwrap();
/// println!("Initial entries: {}", entries.len());
///
/// // Subsequent polls return only new entries
/// loop {
///     std::thread::sleep(std::time::Duration::from_secs(1));
///     let new_entries = watcher.poll().unwrap();
///     for entry in new_entries {
///         println!("New entry: {:?}", entry.uuid);
///     }
/// }
/// ```
#[derive(Debug)]
pub struct ConversationWatcher {
    manager: ClaudeConvo,
    project: String,
    session_id: String,
    seen_uuids: HashSet<String>,
    role_filter: Option<MessageRole>,
    /// How many entry ids were let go of when the watcher left their
    /// conversation for good.
    seen_before: usize,
    /// The moves to another file made since they were last taken.
    pending_changes: Vec<SessionChange>,
    /// Every session id this watcher has been on, so that links that
    /// loop are not followed round.
    visited: HashSet<String>,
    /// Cached chain index for incremental successor lookup.
    chain_index: chain::ChainIndex,
    /// The turns a later entry can still change, for the
    /// [`toolpath_convo::ConversationWatcher`] poll's updates.
    pub(crate) live: crate::provider::LiveTurns,
    /// The conversation the watcher is in, by the id it is loaded by:
    /// the first segment of the chain the file it is on belongs to, found
    /// on the first read; a move to a new conversation sets it to the
    /// file moved to (the first of its chain). What every turn read
    /// carries ([`toolpath_convo::Turn::session_id`]).
    conversation: Option<String>,
}

impl ConversationWatcher {
    /// Creates a new watcher for the given conversation.
    pub fn new(manager: ClaudeConvo, project: String, session_id: String) -> Self {
        Self {
            manager,
            project,
            session_id,
            seen_uuids: HashSet::new(),
            role_filter: None,
            seen_before: 0,
            pending_changes: Vec::new(),
            visited: HashSet::new(),
            chain_index: chain::ChainIndex::new(),
            live: Default::default(),
            conversation: None,
        }
    }

    /// The conversation the watcher is in ([`Self::conversation`]),
    /// found from the chain index the first time it is asked for, and
    /// handed to the fold of the turns read next.
    pub(crate) fn enter_conversation(&mut self) -> Result<()> {
        if self.conversation.is_none() {
            self.chain_index
                .refresh(self.manager.resolver(), &self.project)?;
            self.conversation = self
                .chain_index
                .resolve_chain(&self.session_id)
                .into_iter()
                .next();
        }
        self.live.session = self.conversation.clone();
        Ok(())
    }

    /// Sets a role filter - only entries with this role will be returned.
    pub fn with_role_filter(mut self, role: MessageRole) -> Self {
        self.role_filter = Some(role);
        self
    }

    /// Returns the project path being watched.
    pub fn project(&self) -> &str {
        &self.project
    }

    /// Returns the session ID being watched.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Whether a role filter keeps some entries from the poll.
    pub(crate) fn is_filtered(&self) -> bool {
        self.role_filter.is_some()
    }

    /// Returns the number of entries that have been seen.
    pub fn seen_count(&self) -> usize {
        self.seen_before + self.seen_uuids.len()
    }

    /// Polls for new conversation entries.
    ///
    /// Entries this returns are not seen by the
    /// [`toolpath_convo::ConversationWatcher`] poll, which keeps the turns
    /// a later entry can still change: a watcher read both ways reports no
    /// `TurnUpdated` for what this poll took. Use one or the other.
    ///
    /// On the first call, returns all existing entries (optionally filtered by role).
    /// On subsequent calls, returns only entries that haven't been seen before.
    ///
    /// When the session has gone on in another file (a rotation, a
    /// `/clear`), the watcher follows it and returns entries from the new
    /// file; see the [module docs](self). Call
    /// [`Self::take_pending_changes`] after poll to check whether it
    /// moved, and how.
    pub fn poll(&mut self) -> Result<Vec<ConversationEntry>> {
        let convo = self.manager.read_segment(&self.project, &self.session_id)?;
        let new_entries = self.extract_new_entries(&convo)?;

        if !new_entries.is_empty() {
            return Ok(new_entries);
        }

        // No new entries — check whether the session went on elsewhere
        if self.follow_session(convo.last_activity)? {
            return self.poll();
        }

        Ok(new_entries)
    }

    /// Polls and returns the full conversation along with just the new entries.
    ///
    /// Useful when you need both the full state and the delta.
    /// Follows the session into another file the same way [`Self::poll`] does.
    pub fn poll_with_full(&mut self) -> Result<(Conversation, Vec<ConversationEntry>)> {
        let convo = self.manager.read_segment(&self.project, &self.session_id)?;
        let new_entries = self.extract_new_entries(&convo)?;

        if !new_entries.is_empty() {
            return Ok((convo, new_entries));
        }

        // No new entries — check whether the session went on elsewhere
        if self.follow_session(convo.last_activity)? {
            return self.poll_with_full();
        }

        Ok((convo, new_entries))
    }

    /// Resets the watcher, clearing all seen UUIDs and the moves not yet
    /// taken.
    ///
    /// The next poll will return all entries as if it were the first call.
    /// Does **not** revert `session_id` — if the session was already
    /// followed into another file, the watcher stays on the current
    /// (latest) one.
    pub fn reset(&mut self) {
        self.seen_uuids.clear();
        self.seen_before = 0;
        self.live.clear();
        self.pending_changes.clear();
    }

    /// Pre-marks entries as seen without returning them.
    ///
    /// Useful for initializing the watcher to only return future entries.
    /// The turns among them that a later entry can still change (a call
    /// with no result yet, background work still running) are kept, so
    /// the [`toolpath_convo::ConversationWatcher`] poll still reports
    /// that change as a `TurnUpdated` (unless a role filter is set, which
    /// keeps nothing).
    pub fn mark_seen(&mut self, entries: &[ConversationEntry]) {
        let fresh: Vec<&ConversationEntry> = entries
            .iter()
            .filter(|e| self.seen_uuids.insert(e.uuid.clone()))
            .collect();
        if self.role_filter.is_none() {
            // A chain index that does not read leaves the turns without
            // a conversation, as a whole read of a missing file would.
            let _ = self.enter_conversation();
            self.live.read(fresh, None);
        }
    }

    /// Skips existing entries - next poll will only return new entries.
    ///
    /// "Existing" is everything the session has written so far, wherever
    /// it is now: if the session has already gone on in another file (a
    /// rotation, a `/clear`; see the [module docs](self)), the watcher
    /// follows it there, through as many files as it went, and skips
    /// what each holds. So a watcher given an old session id lands on the
    /// file the process is writing, with nothing replayed. The moves are
    /// still reported, by the next poll, as they are for any other:
    /// [`Self::take_pending_changes`], and
    /// [`toolpath_convo::WatcherEvent::SessionChanged`] from the trait
    /// poll, which is how the consumer learns the id it is on. A move the
    /// session makes after this call delivers the new file from its
    /// start.
    ///
    /// As with [`Self::mark_seen`], the turns a later entry can still
    /// change are kept for the trait poll's updates, from every file
    /// skipped through.
    ///
    /// Returns how many entries were skipped, over all those files.
    pub fn skip_existing(&mut self) -> Result<usize> {
        let mut count = 0;
        loop {
            let convo = self.manager.read_segment(&self.project, &self.session_id)?;
            count += convo.entries.len();
            let fresh: Vec<&ConversationEntry> = convo
                .entries
                .iter()
                .filter(|e| self.seen_uuids.insert(e.uuid.clone()))
                // A bridge entry links two files; it is no content.
                .filter(|e| !chain::is_bridge_entry(e, &self.session_id))
                .collect();
            if self.role_filter.is_none() {
                self.enter_conversation()?;
                self.live.read(fresh, None);
            }
            if !self.follow_session(convo.last_activity)? {
                return Ok(count);
            }
        }
    }

    /// Returns the moves to another file made since the last call,
    /// consuming them, in the order they were made. Each
    /// [`SessionChange`] names the session left, the session moved to,
    /// and how: its `via` is [`SessionVia::Continuation`] for a rotation
    /// (the same conversation) and [`SessionVia::Clear`] for a `/clear`
    /// (the same process, a new conversation). A session followed
    /// through several files gives one for each move.
    pub fn take_pending_changes(&mut self) -> Vec<SessionChange> {
        std::mem::take(&mut self.pending_changes)
    }

    /// Look for the file the session went on in, and move to it. Returns
    /// `true` if the watcher moved. `last_entry` is the time of the last
    /// entry of the file the watcher is on. Looked for on every poll that
    /// finds nothing new: a cleared session's file gets no further line
    /// to prompt a later look, and the new file appears seconds to hours
    /// after the old one's last.
    fn follow_session(
        &mut self,
        last_entry: Option<chrono::DateTime<chrono::Utc>>,
    ) -> Result<bool> {
        self.chain_index
            .refresh(self.manager.resolver(), &self.project)?;

        // The same conversation's next file first, then the file the
        // process cleared into: a clear taken first would leave the rest
        // of the conversation unread.
        let next = match self.chain_index.successor_of(&self.session_id) {
            Some(successor) => Some((successor.to_string(), SessionVia::Continuation)),
            None => self
                .chain_index
                .followed_from(&self.session_id, last_entry)
                .map(|link| (link.session_id.clone(), link.via.clone())),
        };
        let Some((to, via)) = next else {
            return Ok(false);
        };
        self.visited.insert(self.session_id.clone());
        if !self.visited.insert(to.clone()) {
            return Ok(false);
        }
        if !via.is_same_conversation() {
            // Left for good: this file is never read again, so its
            // entries need no telling from new ones.
            self.seen_before += self.seen_uuids.len();
            self.seen_uuids.clear();
        }
        if !via.is_same_conversation() {
            self.conversation = Some(to.clone());
        }
        let at = self.chain_index.began(&to);
        let from = std::mem::replace(&mut self.session_id, to.clone());
        self.pending_changes
            .push(SessionChange::new(from, to, via).with_at(at));
        Ok(true)
    }

    fn extract_new_entries(&mut self, convo: &Conversation) -> Result<Vec<ConversationEntry>> {
        let mut new_entries = Vec::new();

        for entry in &convo.entries {
            if self.seen_uuids.contains(&entry.uuid) {
                continue;
            }

            // Skip bridge entries — they link sessions, not content
            if chain::is_bridge_entry(entry, &self.session_id) {
                self.seen_uuids.insert(entry.uuid.clone());
                continue;
            }

            // Apply role filter if set
            if let Some(role_filter) = self.role_filter {
                if let Some(msg) = &entry.message {
                    if msg.role != role_filter {
                        self.seen_uuids.insert(entry.uuid.clone());
                        continue;
                    }
                } else {
                    self.seen_uuids.insert(entry.uuid.clone());
                    continue;
                }
            }

            new_entries.push(entry.clone());
            self.seen_uuids.insert(entry.uuid.clone());
        }

        Ok(new_entries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PathResolver;
    use std::fs;
    use tempfile::TempDir;

    fn create_test_jsonl(dir: &std::path::Path, session_id: &str, entries: &[&str]) {
        let project_dir = dir.join("projects/-test-project");
        fs::create_dir_all(&project_dir).unwrap();
        let file_path = project_dir.join(format!("{}.jsonl", session_id));
        fs::write(&file_path, entries.join("\n")).unwrap();
    }

    #[test]
    fn test_watcher_tracks_seen() {
        let temp = TempDir::new().unwrap();
        let claude_dir = temp.path().join(".claude");

        let entry1 = r#"{"uuid":"uuid-1","type":"user","timestamp":"2024-01-01T00:00:00Z","message":{"role":"user","content":"Hello"}}"#;
        let entry2 = r#"{"uuid":"uuid-2","type":"assistant","timestamp":"2024-01-01T00:00:01Z","message":{"role":"assistant","content":"Hi there"}}"#;

        create_test_jsonl(&claude_dir, "session-1", &[entry1, entry2]);

        let resolver = PathResolver::new().with_claude_dir(&claude_dir);
        let manager = ClaudeConvo::with_resolver(resolver);

        let mut watcher = ConversationWatcher::new(
            manager,
            "/test/project".to_string(),
            "session-1".to_string(),
        );

        // First poll returns all entries
        let entries = watcher.poll().unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(watcher.seen_count(), 2);

        // Second poll returns nothing (no new entries)
        let entries = watcher.poll().unwrap();
        assert_eq!(entries.len(), 0);
    }

    #[test]
    fn test_watcher_skip_existing() {
        let temp = TempDir::new().unwrap();
        let claude_dir = temp.path().join(".claude");

        let entry1 = r#"{"uuid":"uuid-1","type":"user","timestamp":"2024-01-01T00:00:00Z","message":{"role":"user","content":"Hello"}}"#;

        create_test_jsonl(&claude_dir, "session-1", &[entry1]);

        let resolver = PathResolver::new().with_claude_dir(&claude_dir);
        let manager = ClaudeConvo::with_resolver(resolver);

        let mut watcher = ConversationWatcher::new(
            manager,
            "/test/project".to_string(),
            "session-1".to_string(),
        );

        // Skip existing
        let skipped = watcher.skip_existing().unwrap();
        assert_eq!(skipped, 1);

        // Poll returns nothing
        let entries = watcher.poll().unwrap();
        assert_eq!(entries.len(), 0);
    }

    #[test]
    fn test_watcher_accessors() {
        let temp = TempDir::new().unwrap();
        let claude_dir = temp.path().join(".claude");
        create_test_jsonl(&claude_dir, "session-1", &[]);

        let resolver = PathResolver::new().with_claude_dir(&claude_dir);
        let manager = ClaudeConvo::with_resolver(resolver);

        let watcher = ConversationWatcher::new(
            manager,
            "/test/project".to_string(),
            "session-1".to_string(),
        );

        assert_eq!(watcher.project(), "/test/project");
        assert_eq!(watcher.session_id(), "session-1");
        assert_eq!(watcher.seen_count(), 0);
    }

    #[test]
    fn test_watcher_reset() {
        let temp = TempDir::new().unwrap();
        let claude_dir = temp.path().join(".claude");

        let entry1 = r#"{"uuid":"uuid-1","type":"user","timestamp":"2024-01-01T00:00:00Z","message":{"role":"user","content":"Hello"}}"#;
        create_test_jsonl(&claude_dir, "session-1", &[entry1]);

        let resolver = PathResolver::new().with_claude_dir(&claude_dir);
        let manager = ClaudeConvo::with_resolver(resolver);

        let mut watcher = ConversationWatcher::new(
            manager,
            "/test/project".to_string(),
            "session-1".to_string(),
        );

        // First poll
        let entries = watcher.poll().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(watcher.seen_count(), 1);

        // Reset
        watcher.reset();
        assert_eq!(watcher.seen_count(), 0);

        // Poll again should return entries
        let entries = watcher.poll().unwrap();
        assert_eq!(entries.len(), 1);
    }

    #[test]
    fn test_watcher_mark_seen() {
        let temp = TempDir::new().unwrap();
        let claude_dir = temp.path().join(".claude");

        let entry1 = r#"{"uuid":"uuid-1","type":"user","timestamp":"2024-01-01T00:00:00Z","message":{"role":"user","content":"Hello"}}"#;
        let entry2 = r#"{"uuid":"uuid-2","type":"assistant","timestamp":"2024-01-01T00:00:01Z","message":{"role":"assistant","content":"Hi"}}"#;
        create_test_jsonl(&claude_dir, "session-1", &[entry1, entry2]);

        let resolver = PathResolver::new().with_claude_dir(&claude_dir);
        let manager = ClaudeConvo::with_resolver(resolver);

        let mut watcher = ConversationWatcher::new(
            manager,
            "/test/project".to_string(),
            "session-1".to_string(),
        );

        // Read conversation to get entries
        let convo = watcher.poll().unwrap();
        watcher.reset();

        // Mark first entry as seen
        watcher.mark_seen(&convo[..1]);
        assert_eq!(watcher.seen_count(), 1);

        // Poll should return only the second entry
        let entries = watcher.poll().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].uuid, "uuid-2");
    }

    #[test]
    fn test_watcher_with_role_filter() {
        let temp = TempDir::new().unwrap();
        let claude_dir = temp.path().join(".claude");

        let entry1 = r#"{"uuid":"uuid-1","type":"user","timestamp":"2024-01-01T00:00:00Z","message":{"role":"user","content":"Hello"}}"#;
        let entry2 = r#"{"uuid":"uuid-2","type":"assistant","timestamp":"2024-01-01T00:00:01Z","message":{"role":"assistant","content":"Hi"}}"#;
        create_test_jsonl(&claude_dir, "session-1", &[entry1, entry2]);

        let resolver = PathResolver::new().with_claude_dir(&claude_dir);
        let manager = ClaudeConvo::with_resolver(resolver);

        let mut watcher = ConversationWatcher::new(
            manager,
            "/test/project".to_string(),
            "session-1".to_string(),
        )
        .with_role_filter(MessageRole::User);

        let entries = watcher.poll().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].uuid, "uuid-1");
        // Both entries should be marked as seen (the assistant one was filtered but still seen)
        assert_eq!(watcher.seen_count(), 2);
    }

    #[test]
    fn test_watcher_follows_rotation() {
        let temp = TempDir::new().unwrap();
        let claude_dir = temp.path().join(".claude");
        let project_dir = claude_dir.join("projects/-test-project");
        fs::create_dir_all(&project_dir).unwrap();

        // Session A: original conversation
        let entry_a = r#"{"uuid":"a1","type":"user","timestamp":"2024-01-01T00:00:00Z","sessionId":"session-a","message":{"role":"user","content":"Hello"}}"#;
        fs::write(
            project_dir.join("session-a.jsonl"),
            format!("{}\n", entry_a),
        )
        .unwrap();

        let resolver = PathResolver::new().with_claude_dir(&claude_dir);
        let manager = ClaudeConvo::with_resolver(resolver);

        let mut watcher = ConversationWatcher::new(
            manager,
            "/test/project".to_string(),
            "session-a".to_string(),
        );

        // First poll: get entry from session-a
        let entries = watcher.poll().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].uuid, "a1");
        assert_eq!(watcher.session_id(), "session-a");

        // Now create session-b with a bridge entry pointing to session-a
        let entries_b = [
            r#"{"uuid":"b0","type":"user","timestamp":"2024-01-01T01:00:00Z","sessionId":"session-a","message":{"role":"user","content":"Bridge"}}"#,
            r#"{"uuid":"b1","type":"user","timestamp":"2024-01-01T01:00:01Z","sessionId":"session-b","message":{"role":"user","content":"New content"}}"#,
        ];
        fs::write(project_dir.join("session-b.jsonl"), entries_b.join("\n")).unwrap();

        // Second poll: should auto-follow to session-b
        let entries = watcher.poll().unwrap();
        assert_eq!(watcher.session_id(), "session-b");

        // Should get only b1 — bridge entry b0 is filtered out
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].uuid, "b1");
        assert_eq!(entries[0].text(), "New content");
    }

    #[test]
    fn test_watcher_follows_rotation_with_full() {
        let temp = TempDir::new().unwrap();
        let claude_dir = temp.path().join(".claude");
        let project_dir = claude_dir.join("projects/-test-project");
        fs::create_dir_all(&project_dir).unwrap();

        let entry_a = r#"{"uuid":"a1","type":"user","timestamp":"2024-01-01T00:00:00Z","sessionId":"session-a","message":{"role":"user","content":"Hello"}}"#;
        fs::write(
            project_dir.join("session-a.jsonl"),
            format!("{}\n", entry_a),
        )
        .unwrap();

        let resolver = PathResolver::new().with_claude_dir(&claude_dir);
        let manager = ClaudeConvo::with_resolver(resolver);

        let mut watcher = ConversationWatcher::new(
            manager,
            "/test/project".to_string(),
            "session-a".to_string(),
        );

        // Consume session-a via poll_with_full
        let (convo, new_entries) = watcher.poll_with_full().unwrap();
        assert_eq!(new_entries.len(), 1);
        assert_eq!(convo.session_id, "session-a");

        // Create successor
        let entries_b = [
            r#"{"uuid":"b0","type":"user","timestamp":"2024-01-01T01:00:00Z","sessionId":"session-a","message":{"role":"user","content":"Bridge"}}"#,
            r#"{"uuid":"b1","type":"assistant","timestamp":"2024-01-01T01:00:01Z","sessionId":"session-b","message":{"role":"assistant","content":"Continued"}}"#,
        ];
        fs::write(project_dir.join("session-b.jsonl"), entries_b.join("\n")).unwrap();

        // poll_with_full follows rotation too
        let (convo2, new_entries2) = watcher.poll_with_full().unwrap();
        assert_eq!(watcher.session_id(), "session-b");
        assert_eq!(convo2.session_id, "session-b");
        // Only b1 — bridge b0 filtered
        assert_eq!(new_entries2.len(), 1);
        assert_eq!(new_entries2[0].uuid, "b1");
    }

    #[test]
    fn test_watcher_reset_clears_rotation_state() {
        let temp = TempDir::new().unwrap();
        let claude_dir = temp.path().join(".claude");
        let project_dir = claude_dir.join("projects/-test-project");
        fs::create_dir_all(&project_dir).unwrap();

        let entry_a = r#"{"uuid":"a1","type":"user","timestamp":"2024-01-01T00:00:00Z","sessionId":"session-a","message":{"role":"user","content":"Hello"}}"#;
        fs::write(
            project_dir.join("session-a.jsonl"),
            format!("{}\n", entry_a),
        )
        .unwrap();

        // Session B (successor of A)
        let entries_b = [
            r#"{"uuid":"b0","type":"user","timestamp":"2024-01-01T01:00:00Z","sessionId":"session-a","message":{"role":"user","content":"Bridge"}}"#,
            r#"{"uuid":"b1","type":"user","timestamp":"2024-01-01T01:00:01Z","sessionId":"session-b","message":{"role":"user","content":"New"}}"#,
        ];
        fs::write(project_dir.join("session-b.jsonl"), entries_b.join("\n")).unwrap();

        let resolver = PathResolver::new().with_claude_dir(&claude_dir);
        let manager = ClaudeConvo::with_resolver(resolver);

        let mut watcher = ConversationWatcher::new(
            manager,
            "/test/project".to_string(),
            "session-a".to_string(),
        );

        // Consume everything (a1, then follow to b1)
        let entries = watcher.poll().unwrap();
        assert_eq!(entries.len(), 1); // a1
        let entries = watcher.poll().unwrap();
        assert_eq!(entries.len(), 1); // b1
        assert_eq!(watcher.session_id(), "session-b");

        // Reset: seen UUIDs and rotation flags cleared
        watcher.reset();
        assert_eq!(watcher.seen_count(), 0);

        // Re-poll: should replay entries from session-b (current session)
        let entries = watcher.poll().unwrap();
        // b0 is a bridge (session_id != session-b), so only b1
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].uuid, "b1");
    }

    #[test]
    fn test_watcher_poll_with_full() {
        let temp = TempDir::new().unwrap();
        let claude_dir = temp.path().join(".claude");

        let entry1 = r#"{"uuid":"uuid-1","type":"user","timestamp":"2024-01-01T00:00:00Z","message":{"role":"user","content":"Hello"}}"#;
        create_test_jsonl(&claude_dir, "session-1", &[entry1]);

        let resolver = PathResolver::new().with_claude_dir(&claude_dir);
        let manager = ClaudeConvo::with_resolver(resolver);

        let mut watcher = ConversationWatcher::new(
            manager,
            "/test/project".to_string(),
            "session-1".to_string(),
        );

        let (convo, new_entries) = watcher.poll_with_full().unwrap();
        assert_eq!(convo.entries.len(), 1);
        assert_eq!(new_entries.len(), 1);

        // Second call should return full convo but no new entries
        let (convo2, new_entries2) = watcher.poll_with_full().unwrap();
        assert_eq!(convo2.entries.len(), 1);
        assert!(new_entries2.is_empty());
    }
}
