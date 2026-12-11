//! How Claude Code's session files relate: continuation and lineage.
//!
//! Two relations, kept apart.
//!
//! **Continuation.** When Claude Code rotates to a new JSONL file
//! (plan-mode exit, context overflow), the new file's first real entry
//! carries the **old** session ID, a "bridge entry" linking the two
//! files. The files are one conversation: this module resolves the chain
//! so callers can treat them as a single logical session
//! (`read_conversation`, `list_conversations`, `session_chain`).
//!
//! **Lineage.** A session that came from another without continuing it
//! says so in a `derived-from` record among its opening lines:
//!
//! ```json
//! {"type":"derived-from","v":1,"sessionId":"<this file>","sessions":[{"type":"claude_code_session","id":"<other>","via":"clear"}]}
//! ```
//!
//! A `/clear` is the case that matters: the same process starts a new
//! conversation in a new file and never writes to the old one again. The
//! two files stay two conversations, so lineage is not in the succession
//! map: it is a typed link ([`SessionLink`]) from the new file to the
//! session it came from, and back ([`ChainIndex::derived_from`],
//! [`ChainIndex::derivatives_of`]). A watcher follows a `clear` link
//! ([`follows`]); nothing merges across one.
//!
//! What is read, measured over 84 transcripts, 26 of them with
//! `derived-from` records (31 records):
//!
//! - Only the record among a file's opening lines: the lines before the
//!   first one that carries a `uuid`, at most [`OPENING_LINES`]. The first
//!   `uuid` line was line 3 to 9 in all 84; the 8 opening records were on
//!   lines 3 to 6, after `mode`, `session-owner` and the like. The record
//!   is written again later in a file (thousands of lines in), which is
//!   not read: that would take the whole file. One file of an older
//!   version, a `clear` child, had its record only there; its link is
//!   missed.
//! - Only the first entry of `sessions` that names another session. The
//!   list is the file's history, not several parents: a later record
//!   repeats the opening one and adds the file's own `compact` and
//!   `resume` (entries naming the file itself, 24 of them, all mid-file:
//!   events inside one file, not links), and the parent's can follow
//!   (`[(P, clear), (P, resume)]`). In all 8 opening records the first
//!   entry was the link.
//! - The vias seen on a link: `clear` (7, the parent file in the same
//!   directory and never written again once the new file began) and
//!   `subprocess` (1, with a `started` field, the parent in another
//!   project and still being written). Any other word is kept
//!   ([`SessionVia::Other`]).
//!
//! A watcher follows a `clear` link only to a file that began at or
//! after the last entry of the file it is on ([`ChainIndex::followed_from`]),
//! so the index also keeps when each such file began: the first
//! `timestamp` in its first [`BEGAN_LINES`] (in every file sampled, within
//! its opening lines).
//!
//! A file's opening lines are written once, so a file is read once, in
//! one pass that gives both its first `sessionId` (succession) and its
//! record (lineage), and never again. The exception is a file whose
//! opening lines were not all there when it was read: no `sessionId` in
//! fewer than ten lines, no `uuid` line in fewer than [`OPENING_LINES`],
//! a record with no `timestamp` after it yet (in fewer than
//! [`BEGAN_LINES`]), a last line half written.
//! Such a file is read again only when its length or modification time
//! has changed, so one that stays that way (an empty file, one of
//! `summary` lines only) costs a `stat` on each refresh and no read. A
//! whole line that does not parse is a line like any other. A refresh
//! with nothing new is one directory listing and a `stat` of each such
//! file.

use crate::error::Result;
use crate::paths::PathResolver;
use crate::types::ConversationEntry;
use chrono::{DateTime, Utc};
use std::collections::{HashMap, HashSet};
use std::io::BufRead;
use std::path::Path;
use std::time::SystemTime;
use toolpath_convo::{SessionLink, SessionVia};

/// The most opening lines read for a `derived-from` record.
pub(crate) const OPENING_LINES: usize = 32;

/// The most lines read for the first `timestamp` of a file with a
/// `derived-from` record: past the opening lines, since a file not known
/// to have begun is never followed, but not the whole of a file that has
/// none.
const BEGAN_LINES: usize = 256;

/// The lines [`crate::reader::ConversationReader::read_first_session_id`] reads.
const FIRST_SESSION_ID_LINES: usize = 10;

/// Whether a watcher on a session follows a lineage link of this kind to
/// the file that holds it: whether the live process moved on to that
/// file. Only a `clear` does. A `subprocess` is another process (the one
/// sampled had its parent still being written hours later), a `resume`
/// or `compact` naming another file was not seen as a link at all, and a
/// word this crate does not know says nothing about the process.
#[cfg(any(feature = "watcher", test))]
pub(crate) fn follows(via: &SessionVia) -> bool {
    matches!(via, SessionVia::Clear)
}

/// The link a `derived-from` record gives the file `stem`: the first
/// entry of its `sessions` that is a Claude Code session other than
/// `stem` itself and says how (`via`). `None` for any other line, for a
/// record that names only the file itself, and for a dotted stem (a
/// rotation artifact, which continues and derives from nothing).
pub(crate) fn derived_from(stem: &str, line: &serde_json::Value) -> Option<SessionLink> {
    if stem.contains('.') || line.get("type")?.as_str()? != "derived-from" {
        return None;
    }
    line.get("sessions")?
        .as_array()?
        .iter()
        .find_map(|session| {
            let kind = session.get("type").and_then(|t| t.as_str());
            if kind.is_some_and(|k| k != "claude_code_session") {
                return None;
            }
            let id = session.get("id")?.as_str().filter(|id| !id.is_empty())?;
            let via = session.get("via")?.as_str().filter(|v| !v.is_empty())?;
            (id != stem).then(|| SessionLink::new(id, SessionVia::from(via)))
        })
}

/// What a file's opening lines say of where it stands among the
/// project's files.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Opening {
    /// The first `sessionId` of an entry among the first ten lines, as
    /// [`crate::reader::ConversationReader::read_first_session_id`] reads it.
    pub(crate) first_session_id: Option<String>,
    /// The link its `derived-from` record gives, if it has one.
    pub(crate) derived_from: Option<SessionLink>,
    /// The first `timestamp` a line carries: when the file began.
    pub(crate) began: Option<DateTime<Utc>>,
    /// Whether a later read gives the same answers: each was found, or
    /// the lines it is looked for in were all there without it.
    pub(crate) settled: bool,
}

/// Read the opening lines of the file at `path`, whose stem is `stem`,
/// once, for all of [`Opening`]:
///
/// - the first `sessionId`, in the first ten lines;
/// - the `derived-from` record, before the first line that carries a
///   `uuid` and in the first [`OPENING_LINES`];
/// - for a file with a record, the first `timestamp`, in the first
///   [`BEGAN_LINES`].
///
/// It stops as soon as each is found or its lines have passed. A whole
/// line that does not parse counts as a line and says nothing. A last
/// line with no line end that does not parse is still being written:
/// the read stops there, unsettled, as it does at the end of a file that
/// ends before the lines have passed. A file that cannot be read is
/// settled with nothing, as [`crate::reader::ConversationReader::read_first_session_id`]
/// takes it for one with no `sessionId`.
pub(crate) fn read_opening(path: &Path, stem: &str) -> Opening {
    let mut opening = Opening::default();
    let Ok(file) = std::fs::File::open(path) else {
        opening.settled = true;
        return opening;
    };
    let mut reader = std::io::BufReader::new(file);
    let mut lines = 0;
    let mut record_closed = false;
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => return opening,
            Ok(_) => {}
            Err(_) => {
                opening.settled = true;
                return opening;
            }
        }
        let whole = line.ends_with('\n');
        let value = serde_json::from_str::<serde_json::Value>(&line).ok();
        if value.is_none() && !whole && !line.trim().is_empty() {
            // Still being written: the rest is not there yet.
            return opening;
        }
        lines += 1;
        if let Some(value) = &value {
            if opening.first_session_id.is_none()
                && lines <= FIRST_SESSION_ID_LINES
                && value
                    .get("sessionId")
                    .and_then(|s| s.as_str())
                    .is_some_and(|s| !s.is_empty())
                && let Ok(entry) = serde_json::from_str::<ConversationEntry>(&line)
            {
                opening.first_session_id = entry.session_id.filter(|s| !s.is_empty());
            }
            if !record_closed {
                opening.derived_from = derived_from(stem, value);
                record_closed = opening.derived_from.is_some()
                    || value.get("uuid").is_some_and(|u| u.is_string());
            }
            if opening.began.is_none() {
                opening.began = value
                    .get("timestamp")
                    .and_then(|t| t.as_str())
                    .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
                    .map(|t| t.with_timezone(&Utc));
            }
        }
        let session_id_done = opening.first_session_id.is_some() || lines >= FIRST_SESSION_ID_LINES;
        let record_done = record_closed || lines >= OPENING_LINES;
        let began_done =
            opening.derived_from.is_none() || opening.began.is_some() || lines >= BEGAN_LINES;
        if session_id_done && record_done && began_done {
            opening.settled = true;
            return opening;
        }
    }
}

/// Resolve a chain using a pre-built succession map.
///
/// `succession` maps a segment's file stem to the stem of the segment
/// that continues it: the successor is the file whose first entry with
/// a `sessionId` names the predecessor. Walks backwards from
/// `session_id` to the head, then forwards to the tail. Returns the
/// chain in chronological order (oldest first).
pub fn resolve_chain_with_map(
    succession: &HashMap<String, String>,
    session_id: &str,
) -> Vec<String> {
    // Walk backwards to find the chain head (the segment with no predecessor).
    let reverse: HashMap<&str, &str> = succession
        .iter()
        .map(|(pred, succ)| (succ.as_str(), pred.as_str()))
        .collect();

    let mut visited = HashSet::new();
    let mut head = session_id;
    visited.insert(head);
    while let Some(&pred) = reverse.get(head) {
        if !visited.insert(pred) {
            break; // cycle detected
        }
        head = pred;
    }

    // Walk forward from head collecting the chain.
    let mut seen = HashSet::new();
    let mut chain = vec![head.to_string()];
    seen.insert(head);
    let mut current = head;
    while let Some(next) = succession.get(current) {
        if !seen.insert(next.as_str()) {
            break; // cycle detected
        }
        chain.push(next.clone());
        current = next;
    }

    chain
}

/// The stem of the segment that `stem` continues, or `None` when it
/// continues nothing. `first_session_id` reads the first `sessionId`
/// in the segment, which for a successor names its predecessor;
/// `first_session_id` is called only for an undotted stem.
///
/// A dotted stem (`<uuid>.orphaned-<ts>-<hash>`) is a rotation
/// artifact. Its entries carry the original session's ID, which the
/// mangled stem no longer equals, so it would read as a successor of
/// that session and every one of its entries as a bridge entry. It
/// continues nothing.
pub(crate) fn find_predecessor(
    stem: &str,
    first_session_id: impl FnOnce() -> Option<String>,
) -> Option<String> {
    if stem.contains('.') {
        return None;
    }
    first_session_id().filter(|sid| sid != stem)
}

/// Predecessor stem to successor stem over `(stem, first sessionId)`
/// pairs, under the rule the on-disk chain index applies:
/// a segment continues the segment its first `sessionId` names, a
/// dotted stem continues nothing.
pub fn build_succession_map<'a>(
    segments: impl IntoIterator<Item = (&'a str, Option<&'a str>)>,
) -> HashMap<String, String> {
    segments
        .into_iter()
        .filter_map(|(stem, first_session_id)| {
            find_predecessor(stem, || first_session_id.map(str::to_string))
                .map(|pred| (pred, stem.to_string()))
        })
        .collect()
}

/// Where a conversation came from and what came from it, when it did not
/// simply continue: the links Claude Code's `derived-from` records give
/// ([`crate::ClaudeConvo::session_lineage`]).
///
/// A link names a conversation by the id
/// [`crate::ClaudeConvo::list_conversations`] gives it (its chain head)
/// and says how the two are related ([`SessionVia`]): `Clear` for a
/// `/clear`, `Subprocess` for a session another one started, any other
/// word as Claude Code wrote it. A link is never a
/// [`SessionVia::Continuation`]: the files of one conversation are
/// [`crate::ClaudeConvo::session_chain`].
///
/// Only a file's opening record is read, so a link Claude Code wrote
/// only later in a file is not here; and the session a link names may
/// have no file in this project (a subprocess started from another
/// one).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct SessionLineage {
    /// The session this conversation came from, and how.
    pub predecessor: Option<SessionLink>,
    /// The conversations that came from this one, each with how, ordered
    /// by the segment of this conversation they came from and then by
    /// id. A session cleared twice (resumed by another process in
    /// between) has two.
    pub successors: Vec<SessionLink>,
}

/// Cached index of how a project's session files relate: succession
/// (continuation) and lineage, kept apart.
///
/// Incrementally built: a file is classified from its opening lines the
/// first time it is seen and never read again, unless those lines were
/// not all written yet (`unsettled`).
#[derive(Debug, Clone)]
pub(crate) struct ChainIndex {
    /// predecessor session_id → successor file stem
    succession: HashMap<String, String>,
    /// successor file stem → predecessor session_id
    reverse: HashMap<String, String>,
    /// File stems confirmed not to be successors (immutable property)
    non_successors: HashSet<String>,
    /// All file stems we've ever checked
    known_files: HashSet<String>,
    /// File stem → the link its opening `derived-from` record gives:
    /// the session it came from, and how.
    derived: HashMap<String, SessionLink>,
    /// Session id → links to the files that came from it, by stem.
    derivatives: HashMap<String, Vec<SessionLink>>,
    /// File stem → when the file began, for a file with a link or one
    /// that continues another: the first `timestamp` in its first
    /// [`BEGAN_LINES`] (for a continuation, in the lines read for its
    /// first `sessionId`, its bridge entry's at the latest).
    began: HashMap<String, DateTime<Utc>>,
    /// Known files whose opening lines were not all written when last
    /// read, each with its length and modification time then: read
    /// again once either has changed (or when they could not be read).
    unsettled: HashMap<String, Option<(u64, SystemTime)>>,
}

impl ChainIndex {
    pub(crate) fn new() -> Self {
        Self {
            succession: HashMap::new(),
            reverse: HashMap::new(),
            non_successors: HashSet::new(),
            known_files: HashSet::new(),
            derived: HashMap::new(),
            derivatives: HashMap::new(),
            began: HashMap::new(),
            unsettled: HashMap::new(),
        }
    }

    /// Scan for new files and classify them. A file already in
    /// `known_files` is skipped entirely, but an unsettled one whose
    /// length or modification time has changed.
    pub(crate) fn refresh(&mut self, resolver: &PathResolver, project_path: &str) -> Result<()> {
        let sessions = resolver.list_conversations(project_path)?;

        for file_stem in &sessions {
            let new = self.known_files.insert(file_stem.clone());
            if !new && !self.unsettled.contains_key(file_stem.as_str()) {
                continue;
            }
            if file_stem.contains('.') {
                // A rotation artifact: continues nothing, derives from
                // nothing, and is not read.
                self.non_successors.insert(file_stem.clone());
                continue;
            }

            let path = resolver.conversation_file(project_path, file_stem)?;
            // Taken before the read, so that a line written during it
            // shows as a change the next time.
            let stamp = std::fs::metadata(&path)
                .ok()
                .and_then(|meta| Some((meta.len(), meta.modified().ok()?)));
            if !new && stamp.is_some() && self.unsettled.get(file_stem.as_str()) == Some(&stamp) {
                continue;
            }
            let opening = read_opening(&path, file_stem);
            if opening.settled {
                self.unsettled.remove(file_stem.as_str());
            } else {
                self.unsettled.insert(file_stem.clone(), stamp);
            }

            match find_predecessor(file_stem, || opening.first_session_id) {
                Some(predecessor) => {
                    if let Some(began) = opening.began {
                        self.began.insert(file_stem.clone(), began);
                    }
                    self.non_successors.remove(file_stem.as_str());
                    self.succession
                        .insert(predecessor.clone(), file_stem.clone());
                    self.reverse.insert(file_stem.clone(), predecessor);
                }
                None => {
                    self.non_successors.insert(file_stem.clone());
                }
            }

            let Some(link) = opening.derived_from else {
                continue;
            };
            if let Some(began) = opening.began {
                self.began.insert(file_stem.clone(), began);
            }
            if !self.derived.contains_key(file_stem.as_str()) {
                let children = self.derivatives.entry(link.session_id.clone()).or_default();
                let child = SessionLink::new(file_stem.clone(), link.via.clone());
                let at = children
                    .binary_search_by(|c| c.session_id.cmp(&child.session_id))
                    .unwrap_or_else(|at| at);
                children.insert(at, child);
                self.derived.insert(file_stem.clone(), link);
            }
        }

        Ok(())
    }

    /// When the file `stem` began, for a file with a link or one that
    /// continues another, once a line in it says.
    #[cfg(any(feature = "watcher", test))]
    pub(crate) fn began(&self, stem: &str) -> Option<DateTime<Utc>> {
        self.began.get(stem).copied()
    }

    /// The link the file `stem` holds to the session it came from, and
    /// how: its opening `derived-from` record. `None` for a file with no
    /// such record, which is every file that only continues another.
    pub(crate) fn derived_from(&self, stem: &str) -> Option<&SessionLink> {
        self.derived.get(stem)
    }

    /// Links to the files that came from the session `session_id`, each
    /// with how, ordered by file stem. One session can have several: a
    /// session cleared, resumed later by another process and cleared
    /// again has two `clear` files.
    pub(crate) fn derivatives_of(&self, session_id: &str) -> &[SessionLink] {
        self.derivatives
            .get(session_id)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    /// The file a watcher on `session_id` moves on to, when the live
    /// process left that conversation for another ([`follows`]): a file
    /// cleared from any segment of the chain `session_id` is in, that
    /// began at or after `last_entry`, the time of the last entry of the
    /// file the watcher is on.
    ///
    /// A file that began before then is not where the process is: the
    /// session was written again after that clear (resumed by
    /// `claude --resume`), so the process is on the session itself, or
    /// on a file it was cleared into later. Both times are ones Claude
    /// Code recorded in the files (an entry's `timestamp`), not the
    /// file system's: they do not move when a file is copied, synced or
    /// touched. A file with a record and no `timestamp` yet is not
    /// followed until it has one; a watched file with no timestamped
    /// entry is left for any cleared file.
    ///
    /// Of several such files, the one that began last; of several that
    /// began at the same instant, the greatest stem.
    #[cfg(any(feature = "watcher", test))]
    pub(crate) fn followed_from(
        &self,
        session_id: &str,
        last_entry: Option<DateTime<Utc>>,
    ) -> Option<&SessionLink> {
        let chain = self.resolve_chain(session_id);
        chain
            .iter()
            .flat_map(|segment| self.derivatives_of(segment))
            .filter(|link| follows(&link.via) && !chain.contains(&link.session_id))
            .filter_map(|link| Some((self.began.get(&link.session_id)?, link)))
            .filter(|(began, _)| last_entry.is_none_or(|last| **began >= last))
            .max_by_key(|(began, link)| (**began, link.session_id.as_str()))
            .map(|(_, link)| link)
    }

    /// The lineage of the conversation `session_id` is in: where it came
    /// from, and what came from it, each link naming a conversation by
    /// its chain head. See [`SessionLineage`].
    pub(crate) fn lineage(&self, session_id: &str) -> SessionLineage {
        let chain = self.resolve_chain(session_id);
        let to_head = |link: &SessionLink| {
            SessionLink::new(self.head_for(&link.session_id), link.via.clone())
        };
        let mut successors: Vec<SessionLink> = Vec::new();
        for link in chain.iter().flat_map(|id| self.derivatives_of(id)) {
            let link = to_head(link);
            if !successors.contains(&link) {
                successors.push(link);
            }
        }
        SessionLineage {
            predecessor: chain
                .iter()
                .find_map(|id| self.derived_from(id))
                .map(to_head),
            successors,
        }
    }

    /// Resolve the full chain containing `session_id` (oldest first).
    pub(crate) fn resolve_chain(&self, session_id: &str) -> Vec<String> {
        resolve_chain_with_map(&self.succession, session_id)
    }

    /// Return the chain head (earliest segment) for `session_id`.
    pub(crate) fn head_for(&self, session_id: &str) -> String {
        let chain = self.resolve_chain(session_id);
        chain
            .into_iter()
            .next()
            .unwrap_or_else(|| session_id.to_string())
    }

    /// Immediate successor of `session_id`, if any.
    #[cfg(any(feature = "watcher", test))]
    pub(crate) fn successor_of(&self, session_id: &str) -> Option<&str> {
        self.succession.get(session_id).map(|s| s.as_str())
    }

    /// All chain heads — file stems that are not successors of another.
    ///
    /// Dotted stems (`.orphaned-*` rotation artifacts) are excluded even
    /// though they stand outside every chain: a head becomes a derived
    /// document whose id truncates the stem to its first 8 characters,
    /// which for an orphan equals its parent session's prefix — the two
    /// documents would overwrite each other in the cache. Until ids can
    /// carry the full stem, orphans are neither chained nor listed.
    pub(crate) fn chain_heads(&self) -> Vec<String> {
        self.known_files
            .iter()
            .filter(|stem| !self.reverse.contains_key(stem.as_str()) && !stem.contains('.'))
            .cloned()
            .collect()
    }

    /// Whether `session_id` is a successor file (not a chain head).
    #[allow(dead_code)]
    pub(crate) fn is_successor(&self, session_id: &str) -> bool {
        self.reverse.contains_key(session_id)
    }
}

/// Test whether an entry is a bridge entry (its `session_id` differs
/// from the owning conversation's session_id).
pub(crate) fn is_bridge_entry(entry: &ConversationEntry, owner_session_id: &str) -> bool {
    entry
        .session_id
        .as_ref()
        .is_some_and(|sid| !sid.is_empty() && sid != owner_session_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn setup_chain_env() -> (TempDir, PathResolver) {
        let temp = TempDir::new().unwrap();
        let claude_dir = temp.path().join(".claude");
        let project_dir = claude_dir.join("projects/-test-project");
        fs::create_dir_all(&project_dir).unwrap();

        let resolver = PathResolver::new().with_claude_dir(&claude_dir);
        (temp, resolver)
    }

    fn write_session(resolver: &PathResolver, session_id: &str, entries: &[&str]) {
        let path = resolver
            .conversation_file("/test/project", session_id)
            .unwrap();
        fs::write(&path, entries.join("\n")).unwrap();
    }

    // ── ChainIndex tests ─────────────────────────────────────────────

    #[test]
    fn test_chain_index_basic_build() {
        let (_temp, resolver) = setup_chain_env();

        write_session(
            &resolver,
            "session-a",
            &[
                r#"{"type":"user","uuid":"u1","timestamp":"2024-01-01T00:00:00Z","sessionId":"session-a","message":{"role":"user","content":"Hello"}}"#,
            ],
        );

        write_session(
            &resolver,
            "session-b",
            &[
                r#"{"type":"user","uuid":"u2","timestamp":"2024-01-01T01:00:00Z","sessionId":"session-a","message":{"role":"user","content":"Bridge"}}"#,
                r#"{"type":"user","uuid":"u3","timestamp":"2024-01-01T01:00:01Z","sessionId":"session-b","message":{"role":"user","content":"New"}}"#,
            ],
        );

        let mut index = ChainIndex::new();
        index.refresh(&resolver, "/test/project").unwrap();

        assert_eq!(index.successor_of("session-a"), Some("session-b"));
        assert!(index.successor_of("session-b").is_none());
        assert!(index.is_successor("session-b"));
        assert!(!index.is_successor("session-a"));
        assert_eq!(index.head_for("session-b"), "session-a");
        assert_eq!(index.head_for("session-a"), "session-a");
    }

    #[test]
    fn test_chain_index_incremental_refresh() {
        let (_temp, resolver) = setup_chain_env();

        write_session(
            &resolver,
            "session-a",
            &[
                r#"{"type":"user","uuid":"u1","timestamp":"2024-01-01T00:00:00Z","sessionId":"session-a","message":{"role":"user","content":"Hello"}}"#,
            ],
        );

        let mut index = ChainIndex::new();
        index.refresh(&resolver, "/test/project").unwrap();
        assert_eq!(index.chain_heads().len(), 1);
        assert!(index.chain_heads().contains(&"session-a".to_string()));

        // Add a successor file after initial build
        write_session(
            &resolver,
            "session-b",
            &[
                r#"{"type":"user","uuid":"u2","timestamp":"2024-01-01T01:00:00Z","sessionId":"session-a","message":{"role":"user","content":"Bridge"}}"#,
            ],
        );

        index.refresh(&resolver, "/test/project").unwrap();
        assert_eq!(index.successor_of("session-a"), Some("session-b"));

        let heads = index.chain_heads();
        assert_eq!(heads.len(), 1);
        assert!(heads.contains(&"session-a".to_string()));
    }

    #[test]
    fn test_chain_index_chain_heads() {
        let (_temp, resolver) = setup_chain_env();

        // Two independent conversations
        write_session(
            &resolver,
            "session-x",
            &[
                r#"{"type":"user","uuid":"u1","timestamp":"2024-01-01T00:00:00Z","sessionId":"session-x","message":{"role":"user","content":"Hello"}}"#,
            ],
        );

        write_session(
            &resolver,
            "session-y",
            &[
                r#"{"type":"user","uuid":"u2","timestamp":"2024-01-01T00:00:00Z","sessionId":"session-y","message":{"role":"user","content":"World"}}"#,
            ],
        );

        // Chain: session-a → session-b
        write_session(
            &resolver,
            "session-a",
            &[
                r#"{"type":"user","uuid":"u3","timestamp":"2024-01-01T00:00:00Z","sessionId":"session-a","message":{"role":"user","content":"Start"}}"#,
            ],
        );

        write_session(
            &resolver,
            "session-b",
            &[
                r#"{"type":"user","uuid":"u4","timestamp":"2024-01-01T01:00:00Z","sessionId":"session-a","message":{"role":"user","content":"Bridge"}}"#,
            ],
        );

        let mut index = ChainIndex::new();
        index.refresh(&resolver, "/test/project").unwrap();

        let mut heads = index.chain_heads();
        heads.sort();
        // session-b is a successor, so heads are: session-a, session-x, session-y
        assert_eq!(heads.len(), 3);
        assert!(heads.contains(&"session-a".to_string()));
        assert!(heads.contains(&"session-x".to_string()));
        assert!(heads.contains(&"session-y".to_string()));
        assert!(!heads.contains(&"session-b".to_string()));
    }

    #[test]
    fn test_chain_index_resolve_chain_three_segments() {
        let (_temp, resolver) = setup_chain_env();

        write_session(
            &resolver,
            "session-a",
            &[
                r#"{"type":"user","uuid":"u1","timestamp":"2024-01-01T00:00:00Z","sessionId":"session-a","message":{"role":"user","content":"Start"}}"#,
            ],
        );

        write_session(
            &resolver,
            "session-b",
            &[
                r#"{"type":"user","uuid":"u2","timestamp":"2024-01-01T01:00:00Z","sessionId":"session-a","message":{"role":"user","content":"Bridge AB"}}"#,
            ],
        );

        write_session(
            &resolver,
            "session-c",
            &[
                r#"{"type":"user","uuid":"u3","timestamp":"2024-01-01T02:00:00Z","sessionId":"session-b","message":{"role":"user","content":"Bridge BC"}}"#,
            ],
        );

        let mut index = ChainIndex::new();
        index.refresh(&resolver, "/test/project").unwrap();

        assert_eq!(
            index.resolve_chain("session-a"),
            vec!["session-a", "session-b", "session-c"]
        );
        assert_eq!(
            index.resolve_chain("session-b"),
            vec!["session-a", "session-b", "session-c"]
        );
        assert_eq!(
            index.resolve_chain("session-c"),
            vec!["session-a", "session-b", "session-c"]
        );
    }

    // ── resolve_chain_with_map tests ─────────────────────────────────

    #[test]
    fn test_resolve_chain_with_map_cycle() {
        // Corrupt data: A→B and B→A would loop forever without cycle detection
        let mut succession = HashMap::new();
        succession.insert("session-a".to_string(), "session-b".to_string());
        succession.insert("session-b".to_string(), "session-a".to_string());

        let chain = resolve_chain_with_map(&succession, "session-a");
        // Should terminate and contain at most the two nodes (no infinite loop)
        assert!(chain.len() <= 2);
        assert!(chain.contains(&"session-a".to_string()));
    }

    #[test]
    fn test_resolve_chain_with_map_self_loop() {
        // Degenerate: A→A
        let mut succession = HashMap::new();
        succession.insert("session-a".to_string(), "session-a".to_string());

        let chain = resolve_chain_with_map(&succession, "session-a");
        assert_eq!(chain.len(), 1);
        assert_eq!(chain[0], "session-a");
    }

    // ── build_succession_map tests ─────────────────────────────────────────

    #[test]
    fn build_succession_map_follows_the_first_session_id_and_skips_dotted_stems() {
        let map = build_succession_map([
            ("session-a", Some("session-a")),
            ("session-b", Some("session-a")),
            (
                "session-b.orphaned-1787626221622-ac84712d",
                Some("session-a"),
            ),
            ("session-c", None),
        ]);
        assert_eq!(
            map,
            HashMap::from([("session-a".to_string(), "session-b".to_string())])
        );
        assert_eq!(
            resolve_chain_with_map(&map, "session-a"),
            vec!["session-a", "session-b"]
        );
    }

    #[test]
    fn a_dotted_stem_never_reads_its_file() {
        assert_eq!(
            find_predecessor("session-a.orphaned-1-x", || panic!("read")),
            None
        );
    }

    // ── is_bridge_entry tests ────────────────────────────────────────

    #[test]
    fn test_is_bridge_entry() {
        let entry: ConversationEntry = serde_json::from_str(
            r#"{"type":"user","uuid":"u1","timestamp":"2024-01-01T00:00:00Z","sessionId":"session-a","message":{"role":"user","content":"Hi"}}"#,
        )
        .unwrap();

        // Entry with session_id "session-a" in a file owned by "session-b" is a bridge
        assert!(is_bridge_entry(&entry, "session-b"));

        // Entry with matching session_id is not a bridge
        assert!(!is_bridge_entry(&entry, "session-a"));
    }

    #[test]
    fn test_orphaned_stem_is_not_a_successor() {
        let (_temp, resolver) = setup_chain_env();

        write_session(
            &resolver,
            "session-a",
            &[
                r#"{"type":"user","uuid":"u1","timestamp":"2024-01-01T00:00:00Z","sessionId":"session-a","message":{"role":"user","content":"Hello"}}"#,
            ],
        );

        // A rotation artifact: mangled stem, every entry carrying the
        // original session's id. Must never be chained onto session-a.
        write_session(
            &resolver,
            "session-a.orphaned-1787626221622-ac84712d",
            &[
                r#"{"type":"user","uuid":"u2","timestamp":"2024-01-01T02:00:00Z","sessionId":"session-a","message":{"role":"user","content":"Orphaned"}}"#,
            ],
        );

        let mut index = ChainIndex::new();
        index.refresh(&resolver, "/test/project").unwrap();

        assert!(index.successor_of("session-a").is_none());
        assert!(!index.is_successor("session-a.orphaned-1787626221622-ac84712d"));

        // And it is not a listable head either: its derived id would
        // truncate to the parent session's prefix and collide in the cache.
        let heads = index.chain_heads();
        assert!(heads.contains(&"session-a".to_string()));
        assert!(!heads.iter().any(|h| h.contains(".orphaned-")));
    }

    #[test]
    fn test_is_bridge_entry_no_session_id() {
        let entry: ConversationEntry = serde_json::from_str(
            r#"{"type":"user","uuid":"u1","timestamp":"2024-01-01T00:00:00Z","message":{"role":"user","content":"Hi"}}"#,
        )
        .unwrap();

        // Entry without session_id is never a bridge
        assert!(!is_bridge_entry(&entry, "session-b"));
    }

    // ── Lineage (`derived-from`) ─────────────────────────────────────

    fn derived(stem: &str, sessions: &str) -> String {
        format!(r#"{{"type":"derived-from","v":1,"sessionId":"{stem}","sessions":{sessions}}}"#)
    }

    fn clear_of(parent: &str) -> String {
        format!(r#"[{{"type":"claude_code_session","id":"{parent}","via":"clear"}}]"#)
    }

    fn mode(stem: &str) -> String {
        format!(r#"{{"type":"mode","mode":"normal","sessionId":"{stem}"}}"#)
    }

    fn first_entry(stem: &str) -> String {
        format!(
            r#"{{"type":"user","uuid":"{stem}-u1","timestamp":"2024-01-01T00:00:00Z","sessionId":"{stem}","message":{{"role":"user","content":"Hello"}}}}"#
        )
    }

    /// A file as Claude Code opens one after a `/clear` of `parent`.
    fn write_cleared(resolver: &PathResolver, stem: &str, parent: &str) {
        write_session(
            resolver,
            stem,
            &[
                &mode(stem),
                &derived(stem, &clear_of(parent)),
                &first_entry(stem),
            ],
        );
    }

    #[test]
    fn a_derived_from_record_gives_the_first_other_session_and_how() {
        let line = |sessions: &str| serde_json::from_str(&derived("b", sessions)).unwrap();
        let link = |id: &str, via: SessionVia| Some(SessionLink::new(id, via));
        assert_eq!(
            derived_from("b", &line(&clear_of("a"))),
            link("a", SessionVia::Clear)
        );
        // The list is the file's history: the link first, then what
        // happened in the parent and in the file itself.
        assert_eq!(
            derived_from(
                "b",
                &line(
                    r#"[{"type":"claude_code_session","id":"a","via":"clear"},{"type":"claude_code_session","id":"a","via":"resume"},{"type":"claude_code_session","id":"b","via":"compact"}]"#
                )
            ),
            link("a", SessionVia::Clear)
        );
        // A subprocess, with its extra field; a word not known.
        assert_eq!(
            derived_from(
                "b",
                &line(
                    r#"[{"type":"claude_code_session","id":"a","via":"subprocess","started":"b"}]"#
                )
            ),
            link("a", SessionVia::Subprocess)
        );
        assert_eq!(
            derived_from("b", &line(r#"[{"id":"a","via":"teleport"}]"#)),
            link("a", SessionVia::Other("teleport".into()))
        );
        // The file's own compact or resume is an event inside it, not a link.
        assert_eq!(
            derived_from(
                "b",
                &line(r#"[{"type":"claude_code_session","id":"b","via":"compact"}]"#)
            ),
            None
        );
        // Not a session file of Claude Code's, no id, no via: not read.
        assert_eq!(
            derived_from(
                "b",
                &line(r#"[{"type":"web_session","id":"a","via":"clear"}]"#)
            ),
            None
        );
        assert_eq!(
            derived_from("b", &line(r#"[{"via":"clear"},{"id":"a"}]"#)),
            None
        );
        // Another line, and a rotation artifact.
        assert_eq!(
            derived_from("b", &serde_json::from_str(&mode("b")).unwrap()),
            None
        );
        assert_eq!(derived_from("b.orphaned-1-x", &line(&clear_of("a"))), None);
        assert!(follows(&SessionVia::Clear));
        for via in [
            SessionVia::Continuation,
            SessionVia::Compact,
            SessionVia::Resume,
            SessionVia::Subprocess,
            SessionVia::Other("teleport".into()),
        ] {
            assert!(!follows(&via), "{via}");
        }
    }

    #[test]
    fn lineage_is_indexed_apart_from_succession() {
        let (_temp, resolver) = setup_chain_env();
        write_session(&resolver, "a", &[&mode("a"), &first_entry("a")]);
        write_cleared(&resolver, "b", "a");
        write_cleared(&resolver, "c", "b");
        // A rotation of `c`: its first entry carries `c`'s id.
        write_session(&resolver, "c2", &[&first_entry("c")]);

        let mut index = ChainIndex::new();
        index.refresh(&resolver, "/test/project").unwrap();

        // Three conversations: a clear continues nothing.
        let mut heads = index.chain_heads();
        heads.sort();
        assert_eq!(heads, ["a", "b", "c"]);
        assert_eq!(index.resolve_chain("a"), ["a"]);
        assert_eq!(index.resolve_chain("c2"), ["c", "c2"]);
        assert!(index.successor_of("a").is_none());

        let clear = |id: &str| SessionLink::new(id, SessionVia::Clear);
        assert_eq!(index.derived_from("a"), None);
        assert_eq!(index.derived_from("b"), Some(&clear("a")));
        assert_eq!(index.derivatives_of("a"), [clear("b")]);
        assert_eq!(index.derivatives_of("c"), []);
        assert_eq!(index.followed_from("a", None), Some(&clear("b")));

        // By conversation: any segment's id gives the chain's lineage.
        let middle = index.lineage("b");
        assert_eq!(middle.predecessor, Some(clear("a")));
        assert_eq!(middle.successors, [clear("c")]);
        assert_eq!(index.lineage("c2"), index.lineage("c"));
        assert_eq!(index.lineage("c").predecessor, Some(clear("b")));
        assert_eq!(index.lineage("a").predecessor, None);

        // A second refresh reads nothing again and changes nothing.
        index.refresh(&resolver, "/test/project").unwrap();
        assert_eq!(index.derivatives_of("a"), [clear("b")]);
        assert!(index.unsettled.is_empty());
    }

    #[test]
    fn a_link_names_a_conversation_by_its_chain_head() {
        let (_temp, resolver) = setup_chain_env();
        write_session(&resolver, "a", &[&first_entry("a")]);
        write_session(&resolver, "a2", &[&first_entry("a")]);
        // Cleared from the later segment.
        write_cleared(&resolver, "b", "a2");
        let mut index = ChainIndex::new();
        index.refresh(&resolver, "/test/project").unwrap();
        let clear = |id: &str| SessionLink::new(id, SessionVia::Clear);
        assert_eq!(index.lineage("b").predecessor, Some(clear("a")));
        assert_eq!(index.lineage("a").successors, [clear("b")]);
        // The file's own link is as written.
        assert_eq!(index.derived_from("b"), Some(&clear("a2")));
    }

    #[test]
    fn only_the_opening_lines_are_read_for_a_record() {
        let (_temp, resolver) = setup_chain_env();
        // After the first entry: the record Claude Code writes again
        // later in a file, which names the file's whole history.
        write_session(
            &resolver,
            "late",
            &[
                &mode("late"),
                &first_entry("late"),
                &derived("late", &clear_of("a")),
            ],
        );
        // Past the most lines read, with no entry before it.
        let mut long: Vec<String> = (0..OPENING_LINES).map(|_| mode("long")).collect();
        long.push(derived("long", &clear_of("a")));
        let long: Vec<&str> = long.iter().map(String::as_str).collect();
        write_session(&resolver, "long", &long);
        // The last opening line that is read.
        let mut edge: Vec<String> = (0..OPENING_LINES - 1).map(|_| mode("edge")).collect();
        edge.push(derived("edge", &clear_of("a")));
        let edge: Vec<&str> = edge.iter().map(String::as_str).collect();
        write_session(&resolver, "edge", &edge);

        let mut index = ChainIndex::new();
        index.refresh(&resolver, "/test/project").unwrap();
        assert_eq!(index.derived_from("late"), None);
        assert_eq!(index.derived_from("long"), None);
        assert!(index.derived_from("edge").is_some());
        // Its link is read, and it waits for a time to say when it began.
        assert_eq!(
            index
                .unsettled
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["edge"]
        );
    }

    #[test]
    fn a_file_seen_before_its_opening_lines_are_written_is_read_again() {
        let (_temp, resolver) = setup_chain_env();
        write_session(&resolver, "a", &[&first_entry("a")]);
        // Just created: empty, then its first line, then a line half
        // written.
        write_session(&resolver, "b", &[]);
        write_session(&resolver, "r", &[]);
        let mut index = ChainIndex::new();
        index.refresh(&resolver, "/test/project").unwrap();
        assert_eq!(index.derived_from("b"), None);
        assert!(index.unsettled.contains_key("b") && index.unsettled.contains_key("r"));
        assert!(!index.unsettled.contains_key("a"));

        let record = derived("b", &clear_of("a"));
        write_session(&resolver, "b", &[&mode("b"), &record[..record.len() / 2]]);
        index.refresh(&resolver, "/test/project").unwrap();
        assert_eq!(index.derived_from("b"), None);
        assert!(index.unsettled.contains_key("b"));

        // The record alone does not say when the file began.
        write_session(&resolver, "b", &[&mode("b"), &record]);
        index.refresh(&resolver, "/test/project").unwrap();
        assert!(index.derived_from("b").is_some());
        assert!(index.unsettled.contains_key("b"));
        write_session(&resolver, "b", &[&mode("b"), &record, &first_entry("b")]);
        // A rotation's file, seen empty, then with its bridge entry.
        write_session(&resolver, "r", &[&first_entry("a")]);
        index.refresh(&resolver, "/test/project").unwrap();
        assert_eq!(
            index.derived_from("b"),
            Some(&SessionLink::new("a", SessionVia::Clear))
        );
        assert_eq!(index.successor_of("a"), Some("r"));
        assert!(!index.chain_heads().contains(&"r".to_string()));
        assert!(index.unsettled.is_empty());

        // Settled: what is written later is not read.
        write_session(
            &resolver,
            "a",
            &[&derived("a", &clear_of("b")), &first_entry("a")],
        );
        index.refresh(&resolver, "/test/project").unwrap();
        assert_eq!(index.derived_from("a"), None);
    }

    fn entry_at(stem: &str, at: &str) -> String {
        format!(
            r#"{{"type":"user","uuid":"{stem}-{at}","timestamp":"{at}","sessionId":"{stem}","message":{{"role":"user","content":"Hello"}}}}"#
        )
    }

    fn at(s: &str) -> Option<DateTime<Utc>> {
        Some(s.parse().unwrap())
    }

    /// A file cleared from `parent` whose first entry is at `began`.
    fn write_cleared_at(resolver: &PathResolver, stem: &str, parent: &str, began: &str) {
        write_session(
            resolver,
            stem,
            &[
                &mode(stem),
                &derived(stem, &clear_of(parent)),
                &entry_at(stem, began),
            ],
        );
    }

    #[test]
    fn a_cleared_file_is_followed_only_if_it_began_at_or_after_the_last_entry() {
        let (_temp, resolver) = setup_chain_env();
        write_session(&resolver, "a", &[&first_entry("a")]);
        write_cleared_at(&resolver, "x", "a", "2024-01-01T03:00:00Z");
        write_cleared_at(&resolver, "y", "a", "2024-01-01T02:00:00Z");
        write_cleared_at(&resolver, "z", "a", "2024-01-01T01:00:00Z");
        // Not followed, whenever it began.
        write_session(
            &resolver,
            "sub",
            &[
                &derived(
                    "sub",
                    r#"[{"type":"claude_code_session","id":"a","via":"subprocess","started":"sub"}]"#,
                ),
                &entry_at("sub", "2024-01-01T09:00:00Z"),
            ],
        );
        // A record and no timestamped line yet: when it began is not known.
        write_session(
            &resolver,
            "new",
            &[&mode("new"), &derived("new", &clear_of("a"))],
        );
        let mut index = ChainIndex::new();
        index.refresh(&resolver, "/test/project").unwrap();
        let followed = |index: &ChainIndex, last: &str| {
            index
                .followed_from("a", at(last))
                .map(|link| link.session_id.clone())
        };
        let ids: Vec<&str> = index
            .derivatives_of("a")
            .iter()
            .map(|l| l.session_id.as_str())
            .collect();
        assert_eq!(ids, ["new", "sub", "x", "y", "z"], "by stem");

        // Of those that began after the last entry, the one that began last.
        assert_eq!(
            followed(&index, "2024-01-01T00:30:00Z").as_deref(),
            Some("x")
        );
        // Began at the very instant of the last entry: followed.
        assert_eq!(
            followed(&index, "2024-01-01T03:00:00Z").as_deref(),
            Some("x")
        );
        // The session has an entry after every file it was cleared into:
        // it was written again, and the process is on it.
        assert_eq!(followed(&index, "2024-01-01T03:00:01Z"), None);
        // A watched file with no timestamped entry: any cleared file.
        assert_eq!(
            index
                .followed_from("a", None)
                .map(|l| l.session_id.as_str()),
            Some("x")
        );
        assert_eq!(index.followed_from("x", None), None);

        // The same instant: the greatest stem.
        write_cleared_at(&resolver, "w", "a", "2024-01-01T03:00:00Z");
        write_cleared_at(&resolver, "xx", "a", "2024-01-01T03:00:00Z");
        index.refresh(&resolver, "/test/project").unwrap();
        assert_eq!(
            followed(&index, "2024-01-01T00:30:00Z").as_deref(),
            Some("xx")
        );

        // Once the new file says when it began, it can be followed.
        assert!(index.unsettled.contains_key("new"));
        write_cleared_at(&resolver, "new", "a", "2024-01-01T05:00:00Z");
        index.refresh(&resolver, "/test/project").unwrap();
        assert!(index.unsettled.is_empty());
        assert_eq!(
            followed(&index, "2024-01-01T03:00:01Z").as_deref(),
            Some("new")
        );
        assert_eq!(
            index.derivatives_of("a").len(),
            7,
            "the link is indexed once"
        );
    }

    #[test]
    fn a_file_cleared_from_an_earlier_segment_is_followed_from_any_segment() {
        let (_temp, resolver) = setup_chain_env();
        write_session(&resolver, "a1", &[&entry_at("a1", "2024-01-01T00:00:00Z")]);
        // A rotation of a1.
        write_session(&resolver, "a2", &[&entry_at("a1", "2024-01-01T00:00:01Z")]);
        write_cleared_at(&resolver, "c", "a1", "2024-01-01T01:00:00Z");
        let mut index = ChainIndex::new();
        index.refresh(&resolver, "/test/project").unwrap();
        for segment in ["a1", "a2"] {
            assert_eq!(
                index
                    .followed_from(segment, at("2024-01-01T00:00:01Z"))
                    .map(|l| l.session_id.as_str()),
                Some("c")
            );
        }
    }

    #[test]
    fn a_record_s_own_session_is_skipped_for_the_first_other_one() {
        let line = serde_json::from_str(&derived(
            "b",
            r#"[{"type":"claude_code_session","id":"b","via":"compact"},{"type":"claude_code_session","id":"a","via":"clear"}]"#,
        ))
        .unwrap();
        assert_eq!(
            derived_from("b", &line),
            Some(SessionLink::new("a", SessionVia::Clear))
        );
    }

    /// Set a file's modification time.
    fn touch(resolver: &PathResolver, stem: &str, secs: u64) {
        let path = resolver.conversation_file("/test/project", stem).unwrap();
        let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(at)
            .unwrap();
    }

    #[test]
    fn an_unsettled_file_is_read_again_only_when_it_has_changed() {
        let (_temp, resolver) = setup_chain_env();
        // Files that never settle: empty, summaries only, and entries
        // that carry no `sessionId` in fewer than ten lines.
        write_session(&resolver, "empty", &[]);
        write_session(&resolver, "sums", &[r#"{"type":"summary","summary":"s"}"#]);
        let bare = r#"{"type":"user","uuid":"u","timestamp":"2024-01-01T00:00:00Z","message":{"role":"user","content":"x"}}"#;
        write_session(&resolver, "bare", &[bare]);
        for stem in ["empty", "sums", "bare"] {
            touch(&resolver, stem, 1_000);
        }
        let mut index = ChainIndex::new();
        index.refresh(&resolver, "/test/project").unwrap();
        assert_eq!(index.unsettled.len(), 3);

        // The same length and time: not read, whatever it holds now.
        let cleared = format!(
            "{}\n{}",
            derived("sums", &clear_of("a")),
            entry_at("sums", "2024-01-01T00:00:00Z")
        );
        let path = resolver.conversation_file("/test/project", "sums").unwrap();
        let summary = r#"{"type":"summary","summary":"s"}"#;
        fs::write(&path, format!("{summary:<width$}", width = cleared.len())).unwrap();
        touch(&resolver, "sums", 2_000);
        index.refresh(&resolver, "/test/project").unwrap();
        assert!(index.unsettled.contains_key("sums"));
        fs::write(&path, &cleared).unwrap();
        touch(&resolver, "sums", 2_000);
        index.refresh(&resolver, "/test/project").unwrap();
        assert_eq!(index.derived_from("sums"), None, "unchanged, so not read");

        // Changed: read again.
        touch(&resolver, "sums", 3_000);
        index.refresh(&resolver, "/test/project").unwrap();
        assert!(index.derived_from("sums").is_some());
        assert!(!index.unsettled.contains_key("sums"));

        // The first `sessionId` can still come while fewer than ten
        // lines are written, after a `uuid` line that carries none: a
        // file settled at that line would miss the rotation.
        write_session(&resolver, "bare", &[bare, &first_entry("a")]);
        index.refresh(&resolver, "/test/project").unwrap();
        assert_eq!(index.successor_of("a"), Some("bare"));
        assert!(!index.unsettled.contains_key("bare"));
    }

    /// A file with a link is not settled until it says when it began:
    /// lines with no `timestamp` can run past the opening lines (here the
    /// first one is line 33), and a file settled without it would never
    /// be followed. Read again only when it has changed, as any unsettled
    /// file is.
    #[test]
    fn a_linked_file_is_read_until_its_first_timestamp() {
        let (_temp, resolver) = setup_chain_env();
        write_session(&resolver, "a", &[&entry_at("a", "2026-01-01T00:00:00Z")]);
        let mut lines = vec![mode("b"), derived("b", &clear_of("a"))];
        lines.extend((2..OPENING_LINES).map(|_| mode("b")));
        assert_eq!(lines.len(), OPENING_LINES);
        let names: Vec<&str> = lines.iter().map(String::as_str).collect();
        write_session(&resolver, "b", &names);
        let mut index = ChainIndex::new();
        index.refresh(&resolver, "/test/project").unwrap();
        assert!(index.derived_from("b").is_some());
        assert!(index.unsettled.contains_key("b"), "no time yet");
        assert_eq!(index.followed_from("a", at("2026-01-01T00:00:00Z")), None);

        lines.push(entry_at("b", "2026-01-01T00:01:00Z"));
        let names: Vec<&str> = lines.iter().map(String::as_str).collect();
        write_session(&resolver, "b", &names);
        index.refresh(&resolver, "/test/project").unwrap();
        assert!(index.unsettled.is_empty());
        assert_eq!(index.began.get("b").copied(), at("2026-01-01T00:01:00Z"));
        assert_eq!(
            index
                .followed_from("a", at("2026-01-01T00:00:00Z"))
                .map(|l| l.session_id.as_str()),
            Some("b")
        );
    }

    #[test]
    fn a_file_settles_once_the_lines_each_answer_is_looked_for_in_have_passed() {
        let (_temp, resolver) = setup_chain_env();
        let bare = r#"{"type":"user","uuid":"u","timestamp":"2024-01-01T00:00:00Z","message":{"role":"user","content":"x"}}"#;
        // Ten lines with a `uuid` line and no `sessionId`: nothing more
        // to wait for.
        write_session(&resolver, "ten", &[bare; 10]);
        // Nine: the tenth could still carry one.
        write_session(&resolver, "nine", &[bare; 9]);
        // A whole line that does not parse is a line like any other.
        write_session(
            &resolver,
            "junk",
            &[
                "{not json",
                &mode("junk"),
                &derived("junk", &clear_of("a")),
                &first_entry("junk"),
            ],
        );
        // A last line half written is the one thing still to come.
        let half = first_entry("half");
        write_session(&resolver, "half", &[&mode("half"), &half[..half.len() / 2]]);
        let mut index = ChainIndex::new();
        index.refresh(&resolver, "/test/project").unwrap();
        let mut unsettled: Vec<&str> = index.unsettled.keys().map(String::as_str).collect();
        unsettled.sort();
        assert_eq!(unsettled, ["half", "nine"]);
        assert!(index.derived_from("junk").is_some());
    }

    #[test]
    fn the_opening_read_gives_the_first_session_id_the_reader_gives() {
        use crate::reader::ConversationReader;
        let (_temp, resolver) = setup_chain_env();
        let bare = r#"{"type":"user","uuid":"u","timestamp":"2024-01-01T00:00:00Z","message":{"role":"user","content":"x"}}"#;
        let blank = "";
        let cases: Vec<(&str, Vec<String>)> = vec![
            ("plain", vec![first_entry("plain")]),
            ("bridge", vec![first_entry("other"), first_entry("bridge")]),
            ("meta", vec![mode("meta"), first_entry("meta")]),
            ("blank", vec![blank.into(), blank.into(), first_entry("x")]),
            ("junk", vec!["{nope".into(), first_entry("y")]),
            (
                "empty-id",
                vec![r#"{"type":"mode","sessionId":""}"#.into(), first_entry("z")],
            ),
            (
                "tenth",
                [vec![bare.to_string(); 9], vec![first_entry("t")]].concat(),
            ),
            (
                "eleventh",
                [vec![bare.to_string(); 10], vec![first_entry("e")]].concat(),
            ),
            ("none", vec![bare.to_string()]),
        ];
        for (stem, lines) in &cases {
            let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
            write_session(&resolver, stem, &lines);
            let path = resolver.conversation_file("/test/project", stem).unwrap();
            assert_eq!(
                read_opening(&path, stem).first_session_id,
                ConversationReader::read_first_session_id(&path),
                "{stem}"
            );
        }
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let mut checked = 0;
        for dir in [fixtures.clone(), fixtures.join("clear_chain")] {
            for file in fs::read_dir(dir).unwrap().flatten() {
                let path = file.path();
                if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                    continue;
                }
                let stem = path.file_stem().unwrap().to_str().unwrap();
                assert_eq!(
                    read_opening(&path, stem).first_session_id,
                    ConversationReader::read_first_session_id(&path),
                    "{stem}"
                );
                checked += 1;
            }
        }
        assert!(checked >= 8);
    }
}
