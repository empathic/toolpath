//! Follow a Copilot CLI session as it is written.
//!
//! `events.jsonl` is append-only, so a [`ConversationWatcher`] reads it from
//! where the last poll stopped: each poll costs one `stat`, a read of the
//! file's first line (its `session.start`, to tell a replaced file), and a
//! read of only the bytes appended since. A line is read once it is whole;
//! a partial last line (the CLI mid-write) waits for the next poll. A file
//! that is shorter than what was read, a different file at the same path
//! (by device and inode on Unix, by creation time elsewhere), or one whose
//! first line is another `session.start` (its `StartIdentity`: the session
//! id, start time, event id and timestamp it carries) is read again from
//! its start: a turn the consumer was sent before comes again as a
//! [`WatcherEvent::TurnUpdated`] only when it changed (a `Turn` is only ever a
//! turn's first sending), a new one as a [`WatcherEvent::Turn`], and a turn
//! read before that the new file no longer has as a
//! [`WatcherEvent::TurnRemoved`].
//!
//! The lines go through the same fold a whole read ([`crate::to_view`])
//! runs, so a consumer that replaces its copy of each turn by id ends up
//! with the turns a whole read of the same lines gives. The watcher holds
//! only the turns a later line can still change: the open assistant turn, a
//! turn with a call that has no result yet or a sub-agent that has not
//! finished, and the last assistant turn (a `session.shutdown` puts the
//! session's unreported token counts on it). When one of them changes it is
//! sent again as a [`WatcherEvent::TurnUpdated`]; once nothing on a turn can
//! change, the watcher lets go of it. A turn whose call never completes (a
//! session killed mid-call) is held for as long as the watcher lives. Work
//! per poll is the new lines plus a render of the held turns.
//!
//! A whole read gives every turn the model of the session's first
//! `session.start` when it names none; the watcher gives it to the turns
//! read after that line. Copilot writes `session.start` first, so the two
//! agree; a file whose turns come before its first `session.start` (never
//! seen) leaves those turns without the model in the watcher, a known gap.
//!
//! Events that are not turns (`skill.invoked`, `hook.*`, `abort`, other
//! `session.*` events) are sent as [`WatcherEvent::Progress`], with the
//! event's type as `kind` and `{id, timestamp, "copilot": <data>}` as data.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::PathBuf;

use crate::error::Result;
use crate::provider::{CopilotConvo, Fold, turn_id};
use crate::types::EventLine;
use toolpath_convo::{ConversationEvent, WatcherEvent};

const EVENTS_FILE: &str = "events.jsonl";

/// Watches one Copilot CLI session for new turns and changes to recent ones.
///
/// ```rust,no_run
/// use toolpath_copilot::{CopilotConvo, ConversationWatcher};
/// use toolpath_convo::WatcherEvent;
///
/// let mut watcher = ConversationWatcher::new(CopilotConvo::new(), "session-id".into());
/// for event in watcher.poll().unwrap() {
///     match event {
///         WatcherEvent::Turn(t) | WatcherEvent::TurnUpdated(t) => println!("{}: {}", t.id, t.text),
///         WatcherEvent::TurnRemoved(id) => println!("removed {id}"),
///         WatcherEvent::Progress { kind, .. } => println!("{kind}"),
///     }
/// }
/// ```
#[derive(Debug)]
pub struct ConversationWatcher {
    manager: CopilotConvo,
    session_id: String,
    /// The session's `events.jsonl`, once found.
    path: Option<PathBuf>,
    /// Bytes of the file read so far, up to the end of the last whole line.
    offset: u64,
    /// The file read from, to tell a replaced one.
    identity: Option<FileIdentity>,
    fold: Fold,
    /// A hash of the last rendering sent (or skipped) of each turn, by
    /// position, as JSON (`Turn` has no `PartialEq`). Kept across a
    /// replaced file, so a turn the new file holds unchanged is not sent
    /// again.
    sent: HashMap<usize, u64>,
    /// The `session.start` the file opened with, once its first line was
    /// read: a file that opens with another was replaced, whatever its
    /// identity and size say. `None` for a file whose first line is not a
    /// `session.start` (never seen), which only identity and size tell.
    start: Option<StartIdentity>,
    /// The ids of the turns read since the file was last read from its
    /// start.
    ids: HashSet<String>,
    /// After a rewrite: the turns read before it, of which those the new
    /// file no longer has are removed.
    before_rewrite: Option<HashSet<String>>,
}

impl ConversationWatcher {
    /// Watch the session `session_id` (a directory name under
    /// `session-state/`, or a unique prefix of one). A session not written
    /// yet is looked for again on each poll.
    pub fn new(manager: CopilotConvo, session_id: String) -> Self {
        Self {
            manager,
            session_id,
            path: None,
            offset: 0,
            identity: None,
            fold: Fold::live(),
            sent: HashMap::new(),
            start: None,
            ids: HashSet::new(),
            before_rewrite: None,
        }
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// How many turns the lines read so far hold, sent or skipped.
    pub fn seen_count(&self) -> usize {
        self.fold.turn_count()
    }

    /// Forget everything read: the next poll reads the file from its start
    /// and sends every turn again.
    pub fn reset(&mut self) {
        self.offset = 0;
        self.identity = None;
        self.fold = Fold::live();
        self.sent.clear();
        self.start = None;
        self.ids.clear();
        self.before_rewrite = None;
    }

    /// Read what is written without sending it: the next poll sends only
    /// what comes after. The turns that can still change are held, so a
    /// later change to one still arrives as a [`WatcherEvent::TurnUpdated`].
    /// Returns how many turns were skipped.
    pub fn skip_existing(&mut self) -> Result<usize> {
        self.read(None)?;
        Ok(self.seen_count())
    }

    /// Read the lines written since the last poll and return what they say:
    /// on the first poll, every turn written so far.
    pub fn poll(&mut self) -> Result<Vec<WatcherEvent>> {
        let mut events = Vec::new();
        self.read(Some(&mut events))?;
        Ok(events)
    }

    /// Read the new lines; with `events`, push what they say onto it.
    fn read(&mut self, mut events: Option<&mut Vec<WatcherEvent>>) -> Result<()> {
        let Some(path) = self.events_path() else {
            return Ok(());
        };
        let mut file = match std::fs::File::open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        let meta = file.metadata()?;
        let identity = FileIdentity::of(&meta);
        let new_start = match &self.start {
            Some(start) if meta.len() >= self.offset => {
                first_start(&mut file)?.as_ref() != Some(start)
            }
            _ => false,
        };
        if meta.len() < self.offset
            || (self.identity.is_some() && self.identity != identity)
            || new_start
        {
            // What the consumer holds stays known: a turn of the new file
            // it already has comes as an update, and only when it differs.
            let before = std::mem::take(&mut self.ids);
            let sent = std::mem::take(&mut self.sent);
            self.reset();
            self.sent = sent;
            self.before_rewrite = Some(before);
        }
        self.identity = identity;
        file.seek(SeekFrom::Start(self.offset))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        // Only whole lines: a partial last one waits for the next poll.
        let Some(end) = bytes.iter().rposition(|&b| b == b'\n') else {
            return Ok(());
        };
        if self.offset == 0 {
            self.start = bytes
                .split(|&b| b == b'\n')
                .next()
                .and_then(StartIdentity::of);
        }
        self.offset += end as u64 + 1;
        for raw in bytes[..end].split(|&b| b == b'\n') {
            let Some(line) = parse_line(raw) else {
                continue;
            };
            if let Some(event) = self.fold.line(&line)
                && let Some(events) = events.as_deref_mut()
            {
                events.push(progress(event));
            }
        }
        self.emit(events.as_deref_mut());
        self.fold.release_settled();
        // A replaced file read again: the turns it no longer has are gone.
        if let Some(before) = self.before_rewrite.take() {
            let mut gone: Vec<String> = before.difference(&self.ids).cloned().collect();
            gone.sort();
            // A turn removed is new again if it comes back.
            self.sent
                .retain(|&k, _| gone.binary_search(&turn_id(k)).is_err());
            if let Some(events) = events {
                events.extend(gone.into_iter().map(WatcherEvent::TurnRemoved));
            }
        }
        Ok(())
    }

    /// Send each held turn that is new or has changed since it was last
    /// sent; without `events`, only note what each looks like.
    fn emit(&mut self, mut events: Option<&mut Vec<WatcherEvent>>) {
        for (k, turn) in self.fold.visible() {
            // A turn sent since the file was last read from its start is
            // held by the consumer: a change to it is an update.
            let known = !self.ids.insert(turn.id.clone())
                || self
                    .before_rewrite
                    .as_ref()
                    .is_some_and(|before| before.contains(&turn.id));
            let shape = {
                let mut h = DefaultHasher::new();
                serde_json::to_string(&turn)
                    .unwrap_or_default()
                    .hash(&mut h);
                h.finish()
            };
            let event = match self.sent.get(&k) {
                Some(&sent) if sent == shape => continue,
                Some(_) => WatcherEvent::TurnUpdated(Box::new(turn)),
                None if known => WatcherEvent::TurnUpdated(Box::new(turn)),
                None => WatcherEvent::Turn(Box::new(turn)),
            };
            if let Some(events) = events.as_deref_mut() {
                events.push(event);
            }
            self.sent.insert(k, shape);
        }
    }

    fn events_path(&mut self) -> Option<PathBuf> {
        if self.path.is_none() {
            self.path = self
                .manager
                .resolver()
                .find_session_dir(&self.session_id)
                .ok()
                .map(|dir| dir.join(EVENTS_FILE));
        }
        self.path.clone()
    }
}

/// What names the `session.start` a file opens with: the session's id
/// and start time, and the line's own event id and timestamp. Copilot
/// writes a new `session.start` for each session, so a file that opens
/// with another one is another file. A file rewritten with the very same
/// first line and no shorter is not told from an append.
#[derive(Debug, Clone, PartialEq, Eq)]
struct StartIdentity {
    session_id: Option<String>,
    start_time: Option<String>,
    event_id: Option<String>,
    timestamp: Option<String>,
}

impl StartIdentity {
    /// The identity of `raw` when it is a `session.start` line.
    fn of(raw: &[u8]) -> Option<Self> {
        let line = parse_line(raw)?;
        if line.kind != "session.start" {
            return None;
        }
        let data = line.payload();
        let text = |v: Option<&serde_json::Value>| v.and_then(|v| v.as_str()).map(String::from);
        Some(Self {
            session_id: text(data.get("sessionId")),
            start_time: text(data.get("startTime")),
            event_id: text(line.extra.get("id")),
            timestamp: line.timestamp,
        })
    }
}

/// The identity of the `session.start` `file` opens with, if its first
/// line is whole and is one.
fn first_start(file: &mut std::fs::File) -> std::io::Result<Option<StartIdentity>> {
    file.seek(SeekFrom::Start(0))?;
    let mut line = Vec::new();
    BufReader::new(&mut *file).read_until(b'\n', &mut line)?;
    if line.last() != Some(&b'\n') {
        return Ok(None);
    }
    Ok(StartIdentity::of(&line[..line.len() - 1]))
}

/// One line of `events.jsonl`, or `None` for a blank or malformed one,
/// which a whole read skips too.
fn parse_line(raw: &[u8]) -> Option<EventLine> {
    let text = std::str::from_utf8(raw).ok()?.trim();
    if text.is_empty() {
        return None;
    }
    match serde_json::from_str(text) {
        Ok(line) => Some(line),
        Err(e) => {
            eprintln!("Warning: skipping malformed events.jsonl line: {e}");
            None
        }
    }
}

fn progress(event: ConversationEvent) -> WatcherEvent {
    WatcherEvent::Progress {
        kind: event.event_type,
        data: serde_json::json!({
            "id": event.id,
            "timestamp": event.timestamp,
            "copilot": event.data,
        }),
    }
}

/// What tells one file at a path from another put there in its place: on
/// Unix its device and inode; elsewhere its creation time, which a file
/// written in another's place gets anew. Neither is enough alone: Windows
/// file-system tunneling gives a file renamed over another the old one's
/// creation time, a platform may record none, and a file truncated and
/// written again keeps its inode. The file's opening `session.start`
/// ([`StartIdentity`]) covers those: a replacement that opens with the
/// very same line and is no shorter is the one case left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileIdentity {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(not(unix))]
    created: std::time::SystemTime,
}

impl FileIdentity {
    #[cfg(unix)]
    fn of(meta: &std::fs::Metadata) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;
        Some(Self {
            dev: meta.dev(),
            ino: meta.ino(),
        })
    }

    #[cfg(not(unix))]
    fn of(meta: &std::fs::Metadata) -> Option<Self> {
        Some(Self {
            created: meta.created().ok()?,
        })
    }
}

impl toolpath_convo::ConversationWatcher for ConversationWatcher {
    fn poll(&mut self) -> toolpath_convo::Result<Vec<WatcherEvent>> {
        ConversationWatcher::poll(self)
            .map_err(|e| toolpath_convo::ConvoError::Provider(e.to_string()))
    }

    fn seen_count(&self) -> usize {
        ConversationWatcher::seen_count(self)
    }

    /// `false`: Copilot CLI's `task` tool takes a `mode`, and the sessions
    /// read so far show only `sync`, where the sub-agent's turns run inside
    /// the call. How a call that does not wait (and a shell left running)
    /// records its launch and its end has not been seen, so `background`
    /// is never filled in and says nothing.
    fn reports_background_work(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PathResolver;
    use std::fs;
    use std::io::Write;
    use tempfile::TempDir;
    use toolpath_convo::ConversationWatcher as _;

    fn setup() -> (TempDir, CopilotConvo, PathBuf) {
        let temp = TempDir::new().unwrap();
        let copilot = temp.path().join(".copilot");
        let dir = copilot.join("session-state").join("sess-1");
        fs::create_dir_all(&dir).unwrap();
        let mgr = CopilotConvo::with_resolver(PathResolver::new().with_copilot_dir(&copilot));
        (temp, mgr, dir.join(EVENTS_FILE))
    }

    fn append(path: &std::path::Path, text: &str) {
        let mut f = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        f.write_all(text.as_bytes()).unwrap();
    }

    const START: &str = r#"{"type":"session.start","id":"e0","timestamp":"2026-07-02T15:28:00.000Z","data":{"sessionId":"sess-1","startTime":"2026-07-02T15:28:00.000Z","model":"m","context":{"cwd":"/p"}}}"#;
    const USER: &str =
        r#"{"type":"user.message","timestamp":"2026-07-02T15:28:01.000Z","data":{"content":"hi"}}"#;
    const TURN: &str =
        r#"{"type":"assistant.turn_start","timestamp":"2026-07-02T15:28:02.000Z","data":{}}"#;
    const CALL: &str = r#"{"type":"tool.execution_start","timestamp":"2026-07-02T15:28:03.000Z","data":{"toolCallId":"c1","toolName":"bash","arguments":{"command":"ls"}}}"#;
    const DONE: &str = r#"{"type":"tool.execution_complete","timestamp":"2026-07-02T15:28:04.000Z","data":{"toolCallId":"c1","success":true,"result":{"content":"a.txt"}}}"#;
    const END: &str =
        r#"{"type":"assistant.turn_end","timestamp":"2026-07-02T15:28:05.000Z","data":{}}"#;

    fn turns(events: &[WatcherEvent]) -> Vec<(&'static str, String)> {
        events
            .iter()
            .filter_map(|e| match e {
                WatcherEvent::Turn(t) => Some(("turn", t.id.clone())),
                WatcherEvent::TurnUpdated(t) => Some(("updated", t.id.clone())),
                WatcherEvent::TurnRemoved(id) => Some(("removed", id.clone())),
                WatcherEvent::Progress { .. } => None,
            })
            .collect()
    }

    #[test]
    fn a_missing_session_polls_empty_until_it_is_written() {
        let (_t, mgr, path) = setup();
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
        let mut w = ConversationWatcher::new(mgr, "sess-1".into());
        assert!(w.poll().unwrap().is_empty());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        append(&path, &format!("{START}\n{USER}\n"));
        assert_eq!(turns(&w.poll().unwrap()), [("turn", "t0".into())]);
    }

    #[test]
    fn a_late_result_updates_the_turn_its_call_is_on() {
        let (_t, mgr, path) = setup();
        append(&path, &format!("{START}\n{USER}\n{TURN}\n{CALL}\n"));
        let mut w = ConversationWatcher::new(mgr, "sess-1".into());
        let first = w.poll().unwrap();
        assert_eq!(
            turns(&first),
            [("turn", "t0".into()), ("turn", "t1".into())]
        );
        assert!(first[1].as_turn().unwrap().tool_uses[0].result.is_none());

        append(&path, &format!("{DONE}\n{END}\n"));
        let second = w.poll().unwrap();
        assert_eq!(turns(&second), [("updated", "t1".into())]);
        let call = &second[0].as_turn().unwrap().tool_uses[0];
        assert_eq!(call.result.as_ref().unwrap().content, "a.txt");
        assert!(w.poll().unwrap().is_empty());
        assert_eq!(w.seen_count(), 2);
    }

    #[test]
    fn a_partial_line_waits_for_the_rest() {
        let (_t, mgr, path) = setup();
        append(&path, &format!("{START}\n{}", &USER[..20]));
        let mut w = ConversationWatcher::new(mgr, "sess-1".into());
        assert!(w.poll().unwrap().is_empty());
        append(&path, &format!("{}\n", &USER[20..]));
        assert_eq!(turns(&w.poll().unwrap()), [("turn", "t0".into())]);
    }

    #[test]
    fn skip_existing_sends_nothing_old_but_still_reports_a_late_result() {
        let (_t, mgr, path) = setup();
        append(&path, &format!("{START}\n{USER}\n{TURN}\n{CALL}\n"));
        let mut w = ConversationWatcher::new(mgr, "sess-1".into());
        assert_eq!(w.skip_existing().unwrap(), 2);
        assert!(w.poll().unwrap().is_empty());
        append(&path, &format!("{DONE}\n"));
        assert_eq!(turns(&w.poll().unwrap()), [("updated", "t1".into())]);
    }

    #[test]
    fn a_settled_turn_is_let_go_of_but_the_last_assistant_turn_is_held() {
        let (_t, mgr, path) = setup();
        append(
            &path,
            &format!("{START}\n{USER}\n{TURN}\n{CALL}\n{DONE}\n{END}\n"),
        );
        let mut w = ConversationWatcher::new(mgr, "sess-1".into());
        w.poll().unwrap();
        // The user turn is let go of; the assistant turn, the last one, is held.
        assert_eq!(w.fold.kept_positions(), [1]);
        // A shutdown puts the unreported input count on it.
        append(
            &path,
            r#"{"type":"session.shutdown","timestamp":"2026-07-02T15:29:00.000Z","data":{"usage":{"inputTokens":7,"outputTokens":3}}}"#,
        );
        append(&path, "\n");
        let events = w.poll().unwrap();
        let updated: Vec<_> = events.iter().filter(|e| e.is_update()).collect();
        assert_eq!(updated.len(), 1, "{events:?}");
    }

    #[test]
    fn a_rewritten_file_is_read_again_from_its_start() {
        let (_t, mgr, path) = setup();
        append(&path, &format!("{START}\n{USER}\n{TURN}\n{CALL}\n"));
        let mut w = ConversationWatcher::new(mgr, "sess-1".into());
        w.poll().unwrap();
        fs::write(&path, format!("{START}\n{USER}\n")).unwrap();
        let events = w.poll().unwrap();
        // The assistant turn the shorter file lacks is removed; the user
        // turn, held by the consumer and unchanged, is not sent.
        assert_eq!(turns(&events), [("removed", "t1".into())]);
        assert_eq!(w.seen_count(), 1);
    }

    #[test]
    fn a_file_put_in_the_session_s_place_is_read_again_whatever_its_size() {
        let (_t, mgr, path) = setup();
        append(&path, &format!("{START}\n{USER}\n"));
        let mut w = ConversationWatcher::new(mgr, "sess-1".into());
        w.poll().unwrap();
        // A longer file renamed over it: not an append.
        let other = path.with_file_name("events.new");
        fs::write(
            &other,
            format!("{START}\n{}\n{TURN}\n{CALL}\n", USER.replace("hi", "yo")),
        )
        .unwrap();
        fs::rename(&other, &path).unwrap();
        let events = w.poll().unwrap();
        // The turn the consumer holds comes as an update; the new one as new.
        assert_eq!(
            turns(&events),
            [("updated", "t0".into()), ("turn", "t1".into())]
        );
        assert_eq!(events[0].as_turn().unwrap().text, "yo");
    }

    #[test]
    fn a_file_written_again_in_place_and_longer_is_read_again() {
        let (_t, mgr, path) = setup();
        append(&path, &format!("{START}\n{USER}\n"));
        let mut w = ConversationWatcher::new(mgr, "sess-1".into());
        w.poll().unwrap();
        // Truncated and written again (same inode), longer, with another
        // start: only its first bytes tell.
        let start = START.replace("15:28:00", "16:00:00");
        fs::write(
            &path,
            format!("{start}\n{}\n{TURN}\n{CALL}\n", USER.replace("hi", "yo")),
        )
        .unwrap();
        let events = w.poll().unwrap();
        assert_eq!(
            turns(&events),
            [("updated", "t0".into()), ("turn", "t1".into())]
        );
        assert_eq!(events[0].as_turn().unwrap().text, "yo");
    }

    #[test]
    fn a_file_of_another_session_written_in_place_is_read_again() {
        let (_t, mgr, path) = setup();
        append(&path, &format!("{START}\n{USER}\n"));
        let mut w = ConversationWatcher::new(mgr, "sess-1".into());
        w.poll().unwrap();
        // Same inode, longer, every timestamp the same: only the session
        // id its `session.start` names differs.
        let start = START.replace("\"sessionId\":\"sess-1\"", "\"sessionId\":\"sess-2\"");
        fs::write(
            &path,
            format!("{start}\n{}\n{TURN}\n{CALL}\n", USER.replace("hi", "yo")),
        )
        .unwrap();
        let events = w.poll().unwrap();
        assert_eq!(
            turns(&events),
            [("updated", "t0".into()), ("turn", "t1".into())]
        );
        assert_eq!(events[0].as_turn().unwrap().text, "yo");
    }

    #[test]
    fn an_append_to_the_same_session_is_not_a_replacement() {
        let (_t, mgr, path) = setup();
        append(&path, &format!("{START}\n{USER}\n"));
        let mut w = ConversationWatcher::new(mgr, "sess-1".into());
        w.poll().unwrap();
        // More lines, a second `session.start` of the same session among
        // them: only the new turns come.
        append(&path, &format!("{TURN}\n{CALL}\n{START}\n{USER}\n"));
        assert_eq!(
            turns(&w.poll().unwrap()),
            [("turn", "t1".into()), ("turn", "t2".into())]
        );
        assert!(w.poll().unwrap().is_empty());
    }

    /// The one replacement not told: the very same first line, no
    /// shorter. The watcher reads on from its offset.
    #[test]
    fn a_replacement_opening_with_the_same_session_start_is_not_seen() {
        let (_t, mgr, path) = setup();
        append(&path, &format!("{START}\n{USER}\n"));
        let mut w = ConversationWatcher::new(mgr, "sess-1".into());
        w.poll().unwrap();
        fs::write(&path, format!("{START}\n{}\n", USER.replace("hi", "yo"))).unwrap();
        assert!(turns(&w.poll().unwrap()).is_empty(), "the gap");
    }

    #[test]
    fn after_a_replacement_a_turn_is_sent_as_new_only_if_it_is() {
        let (_t, mgr, path) = setup();
        append(&path, &format!("{START}\n{USER}\n{TURN}\n{CALL}\n"));
        let mut w = ConversationWatcher::new(mgr, "sess-1".into());
        let mut new: HashMap<String, usize> = HashMap::new();
        let mut count = |events: Vec<WatcherEvent>| {
            for e in events {
                if let WatcherEvent::Turn(t) = e {
                    *new.entry(t.id).or_default() += 1;
                }
            }
        };
        count(w.poll().unwrap());
        // Replaced by a file with the same first turn, a changed second and
        // a third.
        let other = path.with_file_name("events.new");
        let start = START.replace("15:28:00", "16:00:00");
        fs::write(
            &other,
            format!("{start}\n{USER}\n{TURN}\n{CALL}\n{DONE}\n{END}\n{USER}\n"),
        )
        .unwrap();
        fs::rename(&other, &path).unwrap();
        let events = w.poll().unwrap();
        assert_eq!(
            turns(&events),
            [("updated", "t1".into()), ("turn", "t2".into())]
        );
        count(events);
        assert!(new.values().all(|&n| n == 1), "{new:?}");
    }

    #[test]
    fn a_completion_repeated_after_its_turn_is_let_go_of_is_not_kept() {
        let (_t, mgr, path) = setup();
        let started = r#"{"type":"subagent.started","timestamp":"2026-07-02T15:28:03.000Z","data":{"toolCallId":"s1","agentName":"helper"}}"#;
        let completed = r#"{"type":"subagent.completed","timestamp":"2026-07-02T15:28:04.000Z","data":{"toolCallId":"s1","agentName":"helper"}}"#;
        let say = r#"{"type":"assistant.message","timestamp":"2026-07-02T15:28:06.000Z","data":{"content":"next"}}"#;
        append(
            &path,
            &format!(
                "{START}\n{USER}\n{TURN}\n{started}\n{completed}\n{END}\n{USER}\n{TURN}\n{say}\n{END}\n"
            ),
        );
        let mut w = ConversationWatcher::new(mgr, "sess-1".into());
        w.poll().unwrap();
        assert!(
            !w.fold.kept_positions().contains(&1),
            "the delegating turn is let go of"
        );
        assert_eq!(w.fold.closed_count(), 0);
        append(&path, &format!("{completed}\n{completed}\n"));
        assert!(w.poll().unwrap().is_empty());
        assert_eq!(w.fold.closed_count(), 0, "nothing holds `s1`");
    }

    #[test]
    fn events_that_are_not_turns_are_progress() {
        let (_t, mgr, path) = setup();
        append(
            &path,
            &format!(
                "{START}\n{}\n",
                r#"{"type":"skill.invoked","timestamp":"2026-07-02T15:28:01.000Z","data":{"name":"x"}}"#
            ),
        );
        let mut w = ConversationWatcher::new(mgr, "sess-1".into());
        let events = w.poll().unwrap();
        let [WatcherEvent::Progress { kind, data }] = events.as_slice() else {
            panic!("{events:?}");
        };
        assert_eq!(kind, "skill.invoked");
        assert_eq!(data["id"], "evt-0001");
        assert_eq!(data["copilot"]["name"], "x");
    }

    #[test]
    fn the_trait_says_background_work_is_not_reported() {
        let (_t, mgr, _path) = setup();
        let w = ConversationWatcher::new(mgr, "sess-1".into());
        assert!(!w.reports_background_work());
    }
}
