//! Incremental watcher for a Pi session file.
//!
//! Pi appends one JSON line per entry to the session file (it writes the
//! whole file at once only when it first persists a session, and rewrites
//! it when it migrates an older format version). Each [`poll`] reads only
//! the bytes appended since the last one, from a byte offset:
//!
//! - Complete lines only. A last line still being written (no newline yet)
//!   is left for the next poll.
//! - A file that shrank, or whose session header changed (its `id`,
//!   `version` or `timestamp`: a migration rewrites the file at a new
//!   `version`), is read again from its start: the watcher forgets what it
//!   held and emits every turn again as a [`WatcherEvent::Turn`], which a
//!   consumer replacing its copies by id takes as an update, and a
//!   [`WatcherEvent::TurnRemoved`] for each turn it read before that the
//!   rewritten file no longer has. Pi rewrites a file whole (it truncates
//!   and writes, `_rewriteFile`), so a poll that lands mid-rewrite may
//!   remove turns the next poll sends again: a transient removal. A
//!   rewrite that keeps the header and is no shorter is not told from an
//!   append (Pi is not known to write one): the watcher reads on from its
//!   offset.
//! - A line that is not JSON (one torn by a crash, which Pi ends with a
//!   newline when it reopens the session) is skipped with a warning, as a
//!   whole read and Pi itself skip it.
//! - A session whose file does not exist yet (Pi creates it once the
//!   session holds its first user or assistant message) polls as empty.
//!
//! A poll costs a directory scan until the file is found (once), then one
//! `stat`, a read of the header line to check the file was not rewritten,
//! and the parse of the new lines; nothing else already read is read
//! again.
//!
//! The entries run through the same fold as a whole read
//! ([`crate::provider::session_to_view`]), so the turns a consumer holds,
//! replacing each by id on [`WatcherEvent::TurnUpdated`], are the turns a
//! whole read of the same lines gives. The watcher holds a turn with
//! calls while a call on it has no result, and after that until the next
//! user turn: a result updates the turn, a second result for the same call
//! too, as a whole read takes it. A second result written after the next
//! user turn (Pi writes one result per call) is not reported.
//!
//! [`poll`]: ConversationWatcher::poll

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Read as _, Seek, SeekFrom};
use std::path::PathBuf;

use toolpath_convo::{Turn, WatcherEvent};

use crate::PiConvo;
use crate::error::{PiError, Result};
use crate::provider::{Fold, Read, apply_result};
use crate::reader::{find_session_file, parse_entry_line};
use crate::types::{Entry, SessionHeader};

/// Watches one Pi session for new turns and late tool results.
///
/// # Example
///
/// ```rust,no_run
/// use toolpath_pi::{PiConvo, watcher::ConversationWatcher};
/// use toolpath_convo::WatcherEvent;
///
/// let mut watcher = ConversationWatcher::new(
///     PiConvo::new(),
///     "/path/to/project".to_string(),
///     "session-uuid".to_string(),
/// );
/// for event in watcher.poll().unwrap() {
///     match event {
///         WatcherEvent::Turn(t) => println!("new: {}", t.text),
///         WatcherEvent::TurnUpdated(t) => println!("updated: {}", t.id),
///         WatcherEvent::TurnRemoved(id) => println!("removed: {id}"),
///         WatcherEvent::Progress { kind, .. } => println!("{kind}"),
///         _ => {}
///     }
/// }
/// ```
#[derive(Debug)]
pub struct ConversationWatcher {
    manager: PiConvo,
    project: String,
    session_id: String,
    /// The session's file, once found.
    path: Option<PathBuf>,
    /// Bytes of the file read so far: always the end of a line.
    offset: u64,
    /// Non-empty lines read so far, for error messages.
    line_no: usize,
    /// The header read, to tell a rewritten file from an append.
    header: Option<HeaderIdentity>,
    /// The fold over the entries, once the header is read.
    fold: Option<Fold>,
    /// Turns read so far.
    seen: usize,
    /// Turns that can still change, by id.
    held: HashMap<String, Turn>,
    /// The held turn each call is on, by the call's id.
    calls: HashMap<String, String>,
    /// The ids of the turns read since the file was last read from its
    /// start.
    sent: HashSet<String>,
    /// After a rewrite: the turns read before it, of which those the
    /// rewritten file no longer has are removed.
    before_rewrite: Option<HashSet<String>>,
}

impl ConversationWatcher {
    /// Watch the session `session_id` of the project `project` (its cwd).
    pub fn new(manager: PiConvo, project: String, session_id: String) -> Self {
        Self {
            manager,
            project,
            session_id,
            path: None,
            offset: 0,
            line_no: 0,
            header: None,
            fold: None,
            seen: 0,
            held: HashMap::new(),
            calls: HashMap::new(),
            sent: HashSet::new(),
            before_rewrite: None,
        }
    }

    pub fn project(&self) -> &str {
        &self.project
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Turns read so far, emitted or skipped.
    pub fn seen_count(&self) -> usize {
        self.seen
    }

    /// Forget everything: the next poll reads the file from its start and
    /// emits every turn again.
    pub fn reset(&mut self) {
        let path = self.path.take();
        *self = Self::new(
            self.manager.clone(),
            std::mem::take(&mut self.project),
            std::mem::take(&mut self.session_id),
        );
        self.path = path;
    }

    /// New events since the last poll.
    ///
    /// The first poll emits a [`WatcherEvent::Turn`] for every turn already
    /// written, and a [`WatcherEvent::Progress`] for each model change,
    /// thinking-level change and label (`kind` is the entry type, `data`
    /// carries `id`, `timestamp` and the entry under `"pi"`). Later polls
    /// emit what was appended since, and a [`WatcherEvent::TurnUpdated`]
    /// when a tool result fills a call on a turn emitted earlier.
    pub fn poll(&mut self) -> Result<Vec<WatcherEvent>> {
        let mut events = Vec::new();
        let entries = self.read_new()?;
        self.take(entries, Some(&mut events));
        Ok(events)
    }

    /// Read what is already written without emitting it, so the next poll
    /// returns only what comes after. The turns among it that can still
    /// change (a call with no result yet) are kept, and their change is
    /// reported as a [`WatcherEvent::TurnUpdated`]. Returns the number of
    /// turns skipped.
    pub fn skip_existing(&mut self) -> Result<usize> {
        let before = self.seen;
        let entries = self.read_new()?;
        self.take(entries, None);
        Ok(self.seen - before)
    }

    /// The entries in the complete lines appended since the last read.
    fn read_new(&mut self) -> Result<Vec<Entry>> {
        let path = match &self.path {
            Some(path) => path.clone(),
            None => {
                match find_session_file(self.manager.resolver(), &self.project, &self.session_id) {
                    Ok(path) => {
                        self.path = Some(path.clone());
                        path
                    }
                    Err(PiError::SessionNotFound(_) | PiError::ProjectNotFound(_)) => {
                        return Ok(Vec::new());
                    }
                    Err(e) => return Err(e),
                }
            }
        };
        let mut file = match File::open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // Gone (renamed, deleted): look for it again next time.
                self.path = None;
                return Ok(Vec::new());
            }
            Err(e) => return Err(e.into()),
        };
        let len = file.metadata()?.len();
        if len < self.offset || !self.header_matches(&mut file)? {
            self.restart();
        }
        if len == self.offset {
            return Ok(Vec::new());
        }
        file.seek(SeekFrom::Start(self.offset))?;
        let mut bytes = Vec::with_capacity((len - self.offset) as usize);
        file.take(len - self.offset).read_to_end(&mut bytes)?;
        let Some(end) = bytes.iter().rposition(|&b| b == b'\n').map(|i| i + 1) else {
            return Ok(Vec::new());
        };
        let bytes = &bytes[..end];

        // Parse every line before taking any, so a line that fails leaves
        // the watcher where it was.
        let mut fold = None;
        let mut line_no = self.line_no;
        let mut entries = Vec::new();
        for line in bytes.split(|&b| b == b'\n') {
            let text = String::from_utf8_lossy(line);
            let trimmed = text.trim();
            if trimmed.is_empty() {
                continue;
            }
            line_no += 1;
            if self.fold.is_none() && fold.is_none() {
                match serde_json::from_str::<Entry>(trimmed) {
                    Ok(Entry::Session(header)) => {
                        fold = Some(Fold::new(&header));
                        self.header = Some(HeaderIdentity::of(&header));
                    }
                    Ok(_) => {
                        return Err(PiError::malformed_header(format!(
                            "{}: expected session header on first non-empty line (line {line_no}), found different entry type",
                            path.display(),
                        )));
                    }
                    Err(e) => {
                        return Err(PiError::invalid_session_file(
                            path.clone(),
                            format!("line {line_no}: malformed header json: {e}"),
                        ));
                    }
                }
                continue;
            }
            if let Some(entry) = parse_entry_line(&path, line_no, trimmed)? {
                entries.push(entry);
            }
        }
        if fold.is_some() {
            self.fold = fold;
        }
        self.line_no = line_no;
        self.offset += end as u64;
        Ok(entries)
    }

    /// Whether the file still opens with the header read.
    fn header_matches(&self, file: &mut File) -> Result<bool> {
        let Some(read) = &self.header else {
            return Ok(true);
        };
        file.seek(SeekFrom::Start(0))?;
        // The header is the first non-empty line.
        let mut reader = BufReader::new(file);
        let mut line = String::new();
        loop {
            line.clear();
            if reader.read_line(&mut line)? == 0 || !line.ends_with('\n') {
                return Ok(false);
            }
            if !line.trim().is_empty() {
                break;
            }
        }
        Ok(match serde_json::from_str::<Entry>(line.trim()) {
            Ok(Entry::Session(header)) => HeaderIdentity::of(&header) == *read,
            _ => false,
        })
    }

    /// The file was rewritten: read it again from its start.
    fn restart(&mut self) {
        self.offset = 0;
        self.line_no = 0;
        self.header = None;
        self.fold = None;
        self.seen = 0;
        self.held.clear();
        self.calls.clear();
        let sent = std::mem::take(&mut self.sent);
        self.before_rewrite.get_or_insert(sent);
    }

    /// Take `entries` in, pushing what they say onto `events` when given.
    fn take(&mut self, entries: Vec<Entry>, mut events: Option<&mut Vec<WatcherEvent>>) {
        let Some(fold) = self.fold.as_mut() else {
            return;
        };
        // Where this read's own `Turn` events are, to bring them up to date
        // instead of following them with an update.
        let mut emitted: HashMap<String, usize> = HashMap::new();
        for entry in &entries {
            match fold.entry(entry) {
                Read::Turn { turn, calls } => {
                    self.seen += 1;
                    self.sent.insert(turn.id.clone());
                    if turn.role == toolpath_convo::Role::User {
                        // A turn whose calls all have their results is held
                        // until the next user turn, for a second result
                        // (which a whole read takes) written before it.
                        let done: Vec<String> = self
                            .held
                            .values()
                            .filter(|t| !open(t))
                            .map(|t| t.id.clone())
                            .collect();
                        for id in done {
                            self.held.remove(&id);
                            self.calls.retain(|_, turn| *turn != id);
                        }
                    }
                    if let Some(events) = events.as_deref_mut() {
                        emitted.insert(turn.id.clone(), events.len());
                        events.push(WatcherEvent::Turn(turn.clone()));
                    }
                    if !calls.is_empty() {
                        for call in calls {
                            self.calls.insert(call, turn.id.clone());
                        }
                        self.held.insert(turn.id.clone(), *turn);
                    }
                }
                Read::Result(result) => {
                    let Some(turn) = self
                        .calls
                        .get(&result.call_id)
                        .and_then(|id| self.held.get_mut(id))
                    else {
                        fold.unclaimed(result);
                        continue;
                    };
                    apply_result(turn, &result);
                    if let Some(events) = events.as_deref_mut() {
                        match emitted.get(&turn.id).and_then(|&k| events.get_mut(k)) {
                            Some(WatcherEvent::Turn(t)) => **t = turn.clone(),
                            _ => events.push(WatcherEvent::TurnUpdated(Box::new(turn.clone()))),
                        }
                    }
                }
                Read::Skipped => {
                    if let Some(events) = events.as_deref_mut()
                        && let Some(event) = progress(entry)
                    {
                        events.push(event);
                    }
                }
            }
        }
        // A rewritten file read again: the turns it no longer has are gone.
        if let Some(before) = self.before_rewrite.take()
            && let Some(events) = events
        {
            let mut gone: Vec<String> = before.difference(&self.sent).cloned().collect();
            gone.sort();
            events.extend(gone.into_iter().map(WatcherEvent::TurnRemoved));
        }
    }

    /// How many turns are held.
    #[cfg(test)]
    fn held_count(&self) -> usize {
        self.held.len()
    }
}

/// What names a session file's header: the session's `id`, the format
/// `version` (a migration rewrites the file at a new one) and the start
/// `timestamp`.
#[derive(Debug, PartialEq, Eq)]
struct HeaderIdentity {
    id: String,
    version: u32,
    timestamp: String,
}

impl HeaderIdentity {
    fn of(header: &SessionHeader) -> Self {
        Self {
            id: header.id.clone(),
            version: header.version,
            timestamp: header.timestamp.clone(),
        }
    }
}

/// Whether a call on `turn` still waits for its result.
fn open(turn: &Turn) -> bool {
    turn.tool_uses.iter().any(|call| call.result.is_none())
}

/// The progress event for an entry that is not a turn, if it is one the
/// watcher reports.
fn progress(entry: &Entry) -> Option<WatcherEvent> {
    let kind = match entry {
        Entry::ModelChange { .. } => "model_change",
        Entry::ThinkingLevelChange { .. } => "thinking_level_change",
        Entry::Label { .. } => "label",
        _ => return None,
    };
    Some(WatcherEvent::Progress {
        kind: kind.into(),
        data: serde_json::json!({
            "id": entry.entry_id(),
            "timestamp": entry.entry_timestamp(),
            "pi": serde_json::to_value(entry).unwrap_or_default(),
        }),
    })
}

// ── toolpath_convo::ConversationWatcher impl ────────────────────────

impl toolpath_convo::ConversationWatcher for ConversationWatcher {
    fn poll(&mut self) -> toolpath_convo::Result<Vec<WatcherEvent>> {
        ConversationWatcher::poll(self)
            .map_err(|e| toolpath_convo::ConvoError::Provider(e.to_string()))
    }

    fn seen_count(&self) -> usize {
        ConversationWatcher::seen_count(self)
    }

    // `reports_background_work` stays `false`: see
    // `ConversationProvider::reports_background_work` for `PiConvo`.
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PathResolver;
    use std::fs;
    use std::io::Write;
    use tempfile::TempDir;

    const HEADER: &str = r#"{"type":"session","version":3,"id":"s1","timestamp":"2026-04-16T10:00:00Z","cwd":"/abs/proj"}"#;
    const USER: &str = r#"{"type":"message","id":"m1","timestamp":"2026-04-16T10:00:01Z","message":{"role":"user","content":"go","timestamp":1}}"#;
    const CALL: &str = r#"{"type":"message","id":"m2","parentId":"m1","timestamp":"2026-04-16T10:00:02Z","message":{"role":"assistant","content":[{"type":"toolCall","id":"tc-1","name":"read","arguments":{"path":"a.rs"}}],"api":"anthropic","provider":"anthropic","model":"m","usage":{"input":1,"output":1,"cacheRead":0,"cacheWrite":0,"totalTokens":2,"cost":{"input":0.0,"output":0.0,"cacheRead":0.0,"cacheWrite":0.0,"total":0.0}},"stopReason":"toolUse","timestamp":2}}"#;
    const RESULT: &str = r#"{"type":"message","id":"m3","parentId":"m2","timestamp":"2026-04-16T10:00:03Z","message":{"role":"toolResult","toolCallId":"tc-1","toolName":"read","content":[{"type":"text","text":"fn a() {}"}],"isError":false,"timestamp":3}}"#;
    const MODEL: &str = r#"{"type":"model_change","id":"c1","parentId":"m3","timestamp":"2026-04-16T10:00:04Z","provider":"anthropic","modelId":"m2"}"#;

    struct Fixture {
        _temp: TempDir,
        file: PathBuf,
        resolver: PathResolver,
    }

    impl Fixture {
        fn new() -> Self {
            let temp = TempDir::new().unwrap();
            let sessions = temp.path().join("sessions");
            let resolver = PathResolver::new().with_sessions_dir(&sessions);
            let dir = resolver.project_dir("/abs/proj");
            fs::create_dir_all(&dir).unwrap();
            let file = dir.join("2026-04-16T10-00-00-000Z_s1.jsonl");
            Self {
                _temp: temp,
                file,
                resolver,
            }
        }

        fn watcher(&self) -> ConversationWatcher {
            ConversationWatcher::new(
                PiConvo::with_resolver(self.resolver.clone()),
                "/abs/proj".into(),
                "s1".into(),
            )
        }

        fn append(&self, text: &str) {
            let mut f = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.file)
                .unwrap();
            f.write_all(text.as_bytes()).unwrap();
        }
    }

    fn turn_ids(events: &[WatcherEvent]) -> Vec<(&'static str, String)> {
        events
            .iter()
            .map(|e| match e {
                WatcherEvent::Turn(t) => ("turn", t.id.clone()),
                WatcherEvent::TurnUpdated(t) => ("updated", t.id.clone()),
                WatcherEvent::TurnRemoved(id) => ("removed", id.clone()),
                WatcherEvent::Progress { kind, .. } => ("progress", kind.clone()),
                other => panic!("an event this watcher does not send: {other:?}"),
            })
            .collect()
    }

    #[test]
    fn a_session_not_written_yet_polls_empty() {
        let fx = Fixture::new();
        let mut w = fx.watcher();
        assert!(w.poll().unwrap().is_empty());
        fx.append(&format!("{HEADER}\n{USER}\n"));
        let events = w.poll().unwrap();
        assert_eq!(turn_ids(&events), [("turn", "m1".to_string())]);
        assert_eq!(w.seen_count(), 1);
    }

    #[test]
    fn a_late_result_updates_the_turn_and_lets_it_go() {
        let fx = Fixture::new();
        fx.append(&format!("{HEADER}\n{USER}\n{CALL}\n"));
        let mut w = fx.watcher();
        let first = w.poll().unwrap();
        assert_eq!(
            turn_ids(&first),
            [("turn", "m1".to_string()), ("turn", "m2".to_string())]
        );
        assert_eq!(w.held_count(), 1);

        fx.append(&format!("{RESULT}\n{MODEL}\n"));
        let second = w.poll().unwrap();
        assert_eq!(
            turn_ids(&second),
            [
                ("updated", "m2".to_string()),
                ("progress", "model_change".to_string())
            ]
        );
        let WatcherEvent::TurnUpdated(turn) = &second[0] else {
            unreachable!()
        };
        assert_eq!(
            turn.tool_uses[0].result.as_ref().unwrap().content,
            "fn a() {}"
        );
        // Answered, the turn is held until the next user turn, for a
        // second result.
        assert_eq!(w.held_count(), 1);
        assert!(w.poll().unwrap().is_empty());
        fx.append(&format!("{}\n", USER.replace("\"m1\"", "\"m9\"")));
        w.poll().unwrap();
        assert_eq!(w.held_count(), 0);
    }

    #[test]
    fn a_result_in_the_same_poll_lands_on_the_turn_event() {
        let fx = Fixture::new();
        fx.append(&format!("{HEADER}\n{USER}\n{CALL}\n{RESULT}\n"));
        let mut w = fx.watcher();
        let events = w.poll().unwrap();
        assert_eq!(
            turn_ids(&events),
            [("turn", "m1".to_string()), ("turn", "m2".to_string())]
        );
        assert!(events[1].as_turn().unwrap().tool_uses[0].result.is_some());
        assert_eq!(w.held_count(), 1);
    }

    #[test]
    fn a_partial_line_waits_for_its_newline() {
        let fx = Fixture::new();
        fx.append(&format!("{HEADER}\n{USER}\n"));
        let mut w = fx.watcher();
        w.poll().unwrap();
        let (a, b) = CALL.split_at(40);
        fx.append(a);
        assert!(w.poll().unwrap().is_empty());
        fx.append(&format!("{b}\n"));
        assert_eq!(turn_ids(&w.poll().unwrap()), [("turn", "m2".to_string())]);
    }

    #[test]
    fn skip_existing_keeps_what_can_still_change() {
        let fx = Fixture::new();
        fx.append(&format!("{HEADER}\n{USER}\n{CALL}\n"));
        let mut w = fx.watcher();
        assert_eq!(w.skip_existing().unwrap(), 2);
        assert_eq!(w.held_count(), 1);
        assert!(w.poll().unwrap().is_empty());
        fx.append(&format!("{RESULT}\n"));
        assert_eq!(
            turn_ids(&w.poll().unwrap()),
            [("updated", "m2".to_string())]
        );
    }

    #[test]
    fn a_migration_rewrite_is_read_again() {
        let fx = Fixture::new();
        let v2 = HEADER.replace("\"version\":3", "\"version\":2");
        fx.append(&format!("{v2}\n{USER}\n{CALL}\n"));
        let mut w = fx.watcher();
        w.poll().unwrap();
        // Pi migrates the session: the whole file again at version 3,
        // longer than what was read.
        let rewritten = USER.replace("\"go\"", "\"go now, please\"");
        fs::write(&fx.file, format!("{HEADER}\n{rewritten}\n{CALL}\n")).unwrap();
        let events = w.poll().unwrap();
        assert_eq!(
            turn_ids(&events),
            [("turn", "m1".to_string()), ("turn", "m2".to_string())]
        );
        assert_eq!(events[0].as_turn().unwrap().text, "go now, please");
    }

    #[test]
    fn a_rewrite_that_shrank_is_read_again() {
        let fx = Fixture::new();
        fx.append(&format!("{HEADER}\n{USER}\n{CALL}\n"));
        let mut w = fx.watcher();
        w.poll().unwrap();
        fs::write(&fx.file, format!("{HEADER}\n{USER}\n")).unwrap();
        assert_eq!(
            turn_ids(&w.poll().unwrap()),
            [("turn", "m1".to_string()), ("removed", "m2".to_string())]
        );
        assert_eq!(w.held_count(), 0);
    }

    /// A known gap: a rewrite under the same header, no shorter, is not
    /// told from an append (Pi rewrites a file only to migrate it, which
    /// changes the header's `version`). The watcher reads on from its
    /// offset and keeps what it had.
    #[test]
    fn a_rewrite_under_the_same_header_is_not_seen() {
        let fx = Fixture::new();
        fx.append(&format!("{HEADER}\n{USER}\n{CALL}\n"));
        let mut w = fx.watcher();
        w.poll().unwrap();
        let rewritten = USER.replace("\"go\"", "\"go now, please\"");
        fs::write(&fx.file, format!("{HEADER}\n{rewritten}\n{CALL}\n")).unwrap();
        let events = w.poll().unwrap();
        assert!(
            events.iter().all(|e| e.as_turn().is_none()),
            "the gap: {:?}",
            turn_ids(&events)
        );
    }

    #[test]
    fn a_result_written_before_its_call_waits_for_it() {
        let fx = Fixture::new();
        fx.append(&format!("{HEADER}\n{USER}\n{RESULT}\n"));
        let mut w = fx.watcher();
        assert_eq!(turn_ids(&w.poll().unwrap()), [("turn", "m1".to_string())]);
        fx.append(&format!("{CALL}\n"));
        let events = w.poll().unwrap();
        assert!(events[0].as_turn().unwrap().tool_uses[0].result.is_some());
        assert_eq!(w.held_count(), 1);
    }

    #[test]
    fn a_line_that_is_not_json_is_skipped() {
        let fx = Fixture::new();
        fx.append(&format!("{HEADER}\n{USER}\nnot json\n"));
        let mut w = fx.watcher();
        assert_eq!(turn_ids(&w.poll().unwrap()), [("turn", "m1".to_string())]);
        fx.append(&format!("{CALL}\n"));
        assert_eq!(turn_ids(&w.poll().unwrap()), [("turn", "m2".to_string())]);
        assert_eq!(w.seen_count(), 2);
    }

    #[test]
    fn reset_emits_everything_again() {
        let fx = Fixture::new();
        fx.append(&format!("{HEADER}\n{USER}\n"));
        let mut w = fx.watcher();
        w.poll().unwrap();
        w.reset();
        assert_eq!(turn_ids(&w.poll().unwrap()), [("turn", "m1".to_string())]);
        assert_eq!(w.project(), "/abs/proj");
        assert_eq!(w.session_id(), "s1");
    }

    #[test]
    fn the_trait_poll_reports_no_background_work() {
        let fx = Fixture::new();
        fx.append(&format!("{HEADER}\n{USER}\n"));
        let mut w = fx.watcher();
        let events = toolpath_convo::ConversationWatcher::poll(&mut w).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(toolpath_convo::ConversationWatcher::seen_count(&w), 1);
        assert!(!toolpath_convo::ConversationWatcher::reports_background_work(&w));
    }
}
