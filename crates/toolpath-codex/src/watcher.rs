//! Follow a Codex rollout as it is written.
//!
//! A rollout is append-only JSONL, so each [`ConversationWatcher::poll`]
//! reads only the bytes written since the last one: it seeks to where it
//! stopped, reads the complete lines after it (a line still being written
//! waits for the next poll) and feeds them to the same fold a whole read
//! ([`crate::to_view`]) runs. A poll costs the new bytes plus a render of
//! the turns it holds; nothing already read is read again. A file that
//! shrank (replaced, not appended to) is read again from its start, as a
//! new watcher would: every turn is sent again as a `Turn`, and a turn the
//! file no longer has as a [`WatcherEvent::TurnRemoved`].
//!
//! A turn is held while a later line can still change it: it is the
//! latest assistant turn (spend and calls land there) or the latest turn,
//! its round is still on (a command's or patch's end follows its output),
//! background work of it ended in the current round (a process's
//! `exec_command_end` is written at its exit, which a `write_stdin` can
//! report first), or a call on it has no output yet or background work
//! still running. A held turn whose rendering changes is sent again as a
//! [`WatcherEvent::TurnUpdated`]; one that can no longer change is let go
//! of, and only what later turns are folded with is kept. One exception:
//! a turn with a call to a code-mode script that names `exec_command` is
//! no longer rendered at each poll but is kept whole, since such a script
//! may have left a process running (see the `background` module) and only
//! the process's end, whenever it is written, says the call started it;
//! the turn is then sent again with the launch and the end. Nothing in a
//! rollout says all of a script's processes have ended, and no `Wall
//! time` rules one out (a script need not await its command), so such a
//! turn is kept for the watcher's life. That is the memory a watcher
//! costs beyond the rounds it is in: on the largest rollout at hand
//! (Codex 0.164, 1339 lines, 3.6 MB, 101 turns), 22 turns are kept at the
//! end, 1.07 MB of turn JSON, 87% of the 1.23 MB a whole read's turns
//! come to (the bound this replaced, which let go of a script timed under
//! 250 ms, kept 16 turns and 0.72 MB).
//!
//! A consumer that replaces its copies by id has the turns a whole read
//! of the same lines gives, but for a command's or patch's end written
//! after the round of its call is over and after the round its work's end
//! was read in, which reaches a whole read only. Codex writes a command's
//! end before the call's output and a patch's within the call; a
//! process's at its exit, while the turn is held for the work or, once a
//! `write_stdin` has reported the exit, through that round. Codex 0.164
//! writes neither event to a rollout (a patch's only in legacy history),
//! and no sampled rollout has one later.

//! Non-turn records (`turn_context`, `token_count`, `item_completed`, …)
//! come as [`WatcherEvent::Progress`] with the event's type as `kind` and
//! `{"id", "timestamp", "codex": <payload>}` as `data`.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;

use toolpath_convo::{ConversationEvent, Turn, WatcherEvent};

use crate::CodexConvo;
use crate::error::{ConvoError, Result};
use crate::provider::{Builder, Pushed};
use crate::types::RolloutLine;

/// Watches one Codex session's rollout for new and changed turns.
///
/// ```rust,no_run
/// use toolpath_codex::{CodexConvo, watcher::ConversationWatcher};
/// use toolpath_convo::WatcherEvent;
///
/// let mut watcher = ConversationWatcher::new(CodexConvo::new(), "019dabc6".into());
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
    convo: CodexConvo,
    session_id: String,
    /// The rollout file, once found.
    path: Option<PathBuf>,
    /// Bytes read and folded so far: every line before this offset.
    offset: u64,
    builder: Builder,
    /// The turns that can still change, by their index in the fold, as
    /// last sent.
    held: BTreeMap<usize, Turn>,
    /// Turns read so far.
    seen: usize,
    /// The ids of the turns read since the file was last read from its
    /// start.
    ids: std::collections::HashSet<String>,
    /// After the file shrank: the turns read before, of which those the
    /// file no longer has are removed.
    before_shrink: Option<std::collections::HashSet<String>>,
    /// Whether a poll has looked for the rollout through the whole
    /// session tree: the first one does, and later ones only where a new
    /// rollout lands ([`crate::PathResolver::find_recent_rollout_file`]).
    walked: bool,
}

impl ConversationWatcher {
    /// A watcher for the session `session_id` (an id, a filename stem, or
    /// an unambiguous part of either, as [`CodexConvo::read_session`]
    /// takes). The rollout is looked for on the first poll, and on every
    /// poll until it exists: through the whole session tree on the first,
    /// and after that, for a full id or stem, only in the date buckets of
    /// today and of the id's own time, where a rollout Codex starts from
    /// now on lands; a partial id, in today's buckets, found when exactly
    /// one stem there contains it.
    pub fn new(convo: CodexConvo, session_id: String) -> Self {
        Self {
            convo,
            session_id,
            path: None,
            offset: 0,
            builder: Builder::default(),
            held: BTreeMap::new(),
            seen: 0,
            ids: Default::default(),
            before_shrink: None,
            walked: false,
        }
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Turns read so far, sent or skipped.
    pub fn seen_count(&self) -> usize {
        self.seen
    }

    /// Forget everything read: the next poll sends the whole session again.
    pub fn reset(&mut self) {
        self.offset = 0;
        self.builder = Builder::default();
        self.held.clear();
        self.seen = 0;
        self.ids.clear();
        self.before_shrink = None;
    }

    /// New and changed turns since the last poll. The first poll sends
    /// every turn already written.
    pub fn poll(&mut self) -> Result<Vec<WatcherEvent>> {
        let mut events = Vec::new();
        self.read(Some(&mut events))?;
        Ok(events)
    }

    /// Read what is written without sending it, so the next poll sends only
    /// what comes after. The turns read that can still change are held, so
    /// their changes still come as [`WatcherEvent::TurnUpdated`]. Returns
    /// the number of turns read.
    pub fn skip_existing(&mut self) -> Result<usize> {
        let before = self.seen;
        self.read(None)?;
        Ok(self.seen - before)
    }

    fn read(&mut self, mut events: Option<&mut Vec<WatcherEvent>>) -> Result<()> {
        let path = match &self.path {
            Some(path) => path.clone(),
            None => {
                let resolver = self.convo.resolver();
                let found = if self.walked {
                    // An id the buckets hold more than once is ambiguous:
                    // not found, as on the walk, until it is not.
                    match resolver.find_recent_rollout_file(&self.session_id) {
                        Ok(path) => path,
                        Err(ConvoError::SessionNotFound(_)) => None,
                        Err(e) => return Err(e),
                    }
                } else {
                    self.walked = true;
                    match resolver.find_rollout_file(&self.session_id) {
                        Ok(path) => Some(path),
                        Err(ConvoError::SessionNotFound(_)) => None,
                        Err(e) => return Err(e),
                    }
                };
                let Some(path) = found else {
                    return Ok(());
                };
                self.path = Some(path.clone());
                path
            }
        };
        let len = match std::fs::metadata(&path) {
            Ok(meta) => meta.len(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        if len < self.offset {
            let before = std::mem::take(&mut self.ids);
            self.reset();
            self.before_shrink = Some(before);
        }
        // The session's id as a whole read names it when the first line
        // does not: from the file name.
        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            self.builder
                .set_session(crate::paths::session_id_from_stem(stem));
        }
        let mut pushed = Vec::new();
        if len > self.offset {
            let mut file = File::open(&path)?;
            file.seek(SeekFrom::Start(self.offset))?;
            let mut buf = Vec::with_capacity((len - self.offset) as usize);
            file.take(len - self.offset).read_to_end(&mut buf)?;
            // Only complete lines: one still being written waits.
            let complete = buf.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
            for raw in buf[..complete].split(|&b| b == b'\n') {
                let raw = String::from_utf8_lossy(raw);
                let raw = raw.trim();
                if raw.is_empty() {
                    continue;
                }
                // A line that does not parse is skipped, as a whole read
                // skips it.
                if let Ok(line) = serde_json::from_str::<RolloutLine>(raw) {
                    pushed.extend(self.builder.line(&line));
                }
            }
            self.offset += complete as u64;
        }

        // What this read pushed, rendered as it stands at the read's end.
        // A settled turn kept for work it could still gain is held again
        // once it gains it.
        let mut earlier: Vec<usize> = self.held.keys().copied().collect();
        for idx in self.builder.take_touched() {
            if !self.held.contains_key(&idx) && !earlier.contains(&idx) {
                earlier.push(idx);
            }
        }
        for item in pushed {
            match item {
                Pushed::Turn(idx) => {
                    self.seen += 1;
                    let turn = self.builder.render(idx);
                    self.ids.insert(turn.id.clone());
                    if let Some(events) = events.as_deref_mut() {
                        events.push(WatcherEvent::Turn(Box::new(turn.clone())));
                    }
                    self.held.insert(idx, turn);
                }
                Pushed::Event { event, .. } => {
                    if let Some(events) = events.as_deref_mut() {
                        events.push(progress(event));
                    }
                }
            }
        }
        // Turns sent before this read that it changed.
        for idx in earlier {
            let turn = self.builder.render(idx);
            if self.held.get(&idx).is_none_or(|sent| !same(sent, &turn)) {
                if let Some(events) = events.as_deref_mut() {
                    events.push(WatcherEvent::TurnUpdated(Box::new(turn.clone())));
                }
                self.held.insert(idx, turn);
            }
        }
        // Let go of what can no longer change.
        let settled: Vec<usize> = self
            .held
            .keys()
            .copied()
            .filter(|&idx| !self.builder.can_change(idx))
            .collect();
        for idx in settled {
            self.held.remove(&idx);
            if !self.builder.may_gain_work(idx) {
                self.builder.release(idx);
            }
        }
        // A shrunk file read again: the turns it no longer has are gone.
        if let Some(before) = self.before_shrink.take()
            && let Some(events) = events
        {
            let mut gone: Vec<String> = before.difference(&self.ids).cloned().collect();
            gone.sort();
            events.extend(gone.into_iter().map(WatcherEvent::TurnRemoved));
        }
        Ok(())
    }

    /// How many turns are held.
    #[cfg(test)]
    pub(crate) fn held_count(&self) -> usize {
        self.held.len()
    }
}

/// Whether two renderings of a turn are the same. `Turn` has no
/// `PartialEq`; its serialized form is the whole of it.
fn same(a: &Turn, b: &Turn) -> bool {
    serde_json::to_value(a).ok() == serde_json::to_value(b).ok()
}

fn progress(event: ConversationEvent) -> WatcherEvent {
    WatcherEvent::Progress {
        kind: event.event_type,
        data: serde_json::json!({
            "id": event.id,
            "timestamp": event.timestamp,
            "codex": event.data,
        }),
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

    /// See the provider's `reports_background_work`.
    fn reports_background_work(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PathResolver;
    use std::io::Write;
    use tempfile::TempDir;

    const ID: &str = "019dabc6-8fef-7681-a054-b5bb75fcb97d";

    fn setup() -> (TempDir, CodexConvo, PathBuf) {
        let temp = TempDir::new().unwrap();
        let codex = temp.path().join(".codex");
        let day = codex.join("sessions/2026/04/20");
        std::fs::create_dir_all(&day).unwrap();
        let path = day.join(format!("rollout-2026-04-20T10-00-00-{ID}.jsonl"));
        let convo = CodexConvo::with_resolver(PathResolver::new().with_codex_dir(&codex));
        (temp, convo, path)
    }

    fn append(path: &std::path::Path, text: &str) {
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        f.write_all(text.as_bytes()).unwrap();
    }

    const META: &str = r#"{"timestamp":"2026-04-20T16:44:37.772Z","type":"session_meta","payload":{"id":"019dabc6-8fef-7681-a054-b5bb75fcb97d","timestamp":"2026-04-20T16:43:30.171Z","cwd":"/tmp/proj","originator":"codex-tui","cli_version":"0.118.0","source":"cli"}}"#;
    const ROUND: &str = r#"{"timestamp":"2026-04-20T16:44:37.773Z","type":"turn_context","payload":{"turn_id":"t1","cwd":"/tmp/proj","model":"gpt-5.4"}}"#;
    const ASK: &str = r#"{"timestamp":"2026-04-20T16:44:37.800Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"go"}]}}"#;
    const SAY: &str = r#"{"timestamp":"2026-04-20T16:44:37.900Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"running it"}]}}"#;
    const SAY2: &str = r#"{"timestamp":"2026-04-20T16:45:00.500Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"waiting"}]}}"#;
    const CELL: &str = r#"{"timestamp":"2026-04-20T16:44:38.000Z","type":"response_item","payload":{"type":"custom_tool_call","call_id":"c1","name":"exec","input":"text(await tools.exec_command({cmd:'sleep 60'}))"}}"#;
    const YIELD: &str = r#"{"timestamp":"2026-04-20T16:44:39.000Z","type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"c1","output":[{"type":"input_text","text":"Script running with cell ID 7\nWall time 1.0 seconds\nOutput:\n"}]}}"#;
    const DONE: &str = r#"{"timestamp":"2026-04-20T16:44:40.000Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"t1"}}"#;
    const ROUND2: &str = r#"{"timestamp":"2026-04-20T16:45:00.000Z","type":"turn_context","payload":{"turn_id":"t2","cwd":"/tmp/proj","model":"gpt-5.4"}}"#;
    const WAIT: &str = r#"{"timestamp":"2026-04-20T16:45:01.000Z","type":"response_item","payload":{"type":"function_call","call_id":"w1","name":"wait","arguments":"{\"cell_id\":\"7\",\"yield_time_ms\":50000}"}}"#;
    const WAITED: &str = r#"{"timestamp":"2026-04-20T16:45:30.000Z","type":"response_item","payload":{"type":"function_call_output","call_id":"w1","output":"Script completed\nWall time 29.0 seconds\nOutput:\n"}}"#;

    fn lines(ls: &[&str]) -> String {
        ls.iter().map(|l| format!("{l}\n")).collect()
    }

    #[test]
    fn a_missing_rollout_polls_empty_until_it_appears() {
        let (_t, convo, path) = setup();
        let mut w = ConversationWatcher::new(convo, ID.into());
        assert!(w.poll().unwrap().is_empty());
        append(&path, &lines(&[META, ROUND, ASK]));
        let events = w.poll().unwrap();
        assert_eq!(events.iter().filter(|e| e.as_turn().is_some()).count(), 1);
        assert!(
            events
                .iter()
                .any(|e| e.as_progress().is_some_and(|(k, _)| k == "turn_context"))
        );
        assert_eq!(w.seen_count(), 1);
        assert!(w.poll().unwrap().is_empty());
    }

    /// The first poll walks the tree, so a rollout anywhere is found.
    #[test]
    fn the_first_poll_finds_a_rollout_outside_the_recent_buckets() {
        let (temp, convo, _) = setup();
        // Neither today's bucket nor the id's (2026-04-20).
        let day = temp.path().join(".codex/sessions/2025/01/01");
        std::fs::create_dir_all(&day).unwrap();
        append(
            &day.join(format!("rollout-2025-01-01T00-00-00-{ID}.jsonl")),
            &lines(&[META, ROUND, ASK]),
        );
        let mut w = ConversationWatcher::new(convo, ID.into());
        let events = w.poll().unwrap();
        assert_eq!(events.iter().filter(|e| e.as_turn().is_some()).count(), 1);
    }

    /// After the first poll, only the buckets a new rollout lands in are
    /// listed: one written later outside them is not found.
    #[test]
    fn a_rollout_written_later_outside_the_recent_buckets_is_not_found() {
        let (temp, convo, _) = setup();
        let mut w = ConversationWatcher::new(convo, ID.into());
        assert!(w.poll().unwrap().is_empty(), "the first poll walks");
        let day = temp.path().join(".codex/sessions/2025/01/01");
        std::fs::create_dir_all(&day).unwrap();
        append(
            &day.join(format!("rollout-2025-01-01T00-00-00-{ID}.jsonl")),
            &lines(&[META, ROUND, ASK]),
        );
        for _ in 0..3 {
            assert!(w.poll().unwrap().is_empty(), "only the buckets are listed");
        }
    }

    /// A partial id's rollout written after the first poll is found in
    /// today's buckets.
    #[test]
    fn a_partial_id_s_rollout_written_later_today_is_found() {
        let (temp, convo, _) = setup();
        let mut w = ConversationWatcher::new(convo, ID[..8].into());
        assert!(w.poll().unwrap().is_empty(), "the first poll walks");
        let today = chrono::Utc::now().date_naive();
        let day = temp
            .path()
            .join(".codex/sessions")
            .join(today.format("%Y/%m/%d").to_string());
        std::fs::create_dir_all(&day).unwrap();
        append(
            &day.join(format!(
                "rollout-{}T00-00-00-{ID}.jsonl",
                today.format("%Y-%m-%d")
            )),
            &lines(&[META, ROUND, ASK]),
        );
        let events = w.poll().unwrap();
        assert_eq!(events.iter().filter(|e| e.as_turn().is_some()).count(), 1);
    }

    /// Two files with the id in adjacent buckets are ambiguous: polls find
    /// nothing, and do not fail.
    #[test]
    fn an_ambiguous_id_polls_empty_without_failing() {
        let (temp, convo, _) = setup();
        let mut w = ConversationWatcher::new(convo, ID.into());
        assert!(w.poll().unwrap().is_empty(), "the first poll walks");
        for (dir, stem) in [
            ("2026/04/20", "rollout-2026-04-20T16-43-30"),
            ("2026/04/21", "rollout-2026-04-21T00-43-30"),
        ] {
            let day = temp.path().join(".codex/sessions").join(dir);
            std::fs::create_dir_all(&day).unwrap();
            append(
                &day.join(format!("{stem}-{ID}.jsonl")),
                &lines(&[META, ROUND, ASK]),
            );
        }
        for _ in 0..3 {
            assert!(w.poll().unwrap().is_empty());
        }
    }

    #[test]
    fn a_line_still_being_written_waits_for_its_end() {
        let (_t, convo, path) = setup();
        append(&path, &lines(&[META, ROUND]));
        append(&path, &ASK[..40]);
        let mut w = ConversationWatcher::new(convo, ID.into());
        assert!(w.poll().unwrap().iter().all(|e| e.as_turn().is_none()));
        append(&path, &format!("{}\n", &ASK[40..]));
        let events = w.poll().unwrap();
        let [WatcherEvent::Turn(turn)] = &events[..] else {
            panic!("one turn, got {events:?}");
        };
        assert_eq!(turn.text, "go");
    }

    #[test]
    fn a_cell_s_end_rounds_later_updates_the_turn_that_launched_it() {
        let (_t, convo, path) = setup();
        append(&path, &lines(&[META, ROUND, ASK, SAY, CELL, YIELD, DONE]));
        let mut w = ConversationWatcher::new(convo, ID.into());
        let events = w.poll().unwrap();
        let launched = events
            .iter()
            .filter_map(|e| e.as_turn())
            .flat_map(|t| &t.tool_uses)
            .find(|c| c.id == "c1")
            .unwrap();
        let work = launched.background.first().expect("a yielded cell runs on");
        assert_eq!(work.id, "7");
        assert!(work.may_be_running());
        assert_eq!(work.end_recording, toolpath_convo::EndRecording::Unknown);
        // The round is over; the running cell keeps its turn held.
        assert_eq!(w.held_count(), 1);

        append(&path, &lines(&[ROUND2, SAY2, WAIT]));
        let events = w.poll().unwrap();
        assert!(events.iter().all(|e| !e.is_update()), "{events:?}");
        append(&path, &lines(&[WAITED]));
        let events = w.poll().unwrap();
        let updated: Vec<&Turn> = events
            .iter()
            .filter(|e| e.is_update())
            .filter_map(|e| e.as_turn())
            .collect();
        let cell = updated
            .iter()
            .flat_map(|t| &t.tool_uses)
            .find(|c| c.id == "c1")
            .expect("the launching turn is updated");
        let finish = cell.background.first().unwrap().finished.as_ref().unwrap();
        assert_eq!(finish.status, toolpath_convo::BackgroundStatus::Completed);
    }

    #[test]
    fn skip_existing_holds_what_can_still_change() {
        let (_t, convo, path) = setup();
        append(
            &path,
            &lines(&[META, ROUND, ASK, SAY, CELL, YIELD, DONE, ROUND2]),
        );
        let mut w = ConversationWatcher::new(convo, ID.into());
        assert_eq!(w.skip_existing().unwrap(), 2);
        assert_eq!(w.held_count(), 1, "the running cell's turn");
        assert!(w.poll().unwrap().is_empty());
        append(&path, &lines(&[SAY2, WAIT, WAITED]));
        let events = w.poll().unwrap();
        assert!(
            events
                .iter()
                .filter(|e| e.is_update())
                .filter_map(|e| e.as_turn())
                .flat_map(|t| &t.tool_uses)
                .any(
                    |c| c.id == "c1" && c.background.first().is_some_and(|w| w.finished.is_some())
                ),
            "{events:?}"
        );
    }

    #[test]
    fn a_replaced_rollout_is_read_again_from_its_start() {
        let (_t, convo, path) = setup();
        append(&path, &lines(&[META, ROUND, ASK, SAY, CELL, YIELD]));
        let mut w = ConversationWatcher::new(convo, ID.into());
        w.poll().unwrap();
        std::fs::write(&path, lines(&[META, ROUND, ASK])).unwrap();
        let events = w.poll().unwrap();
        assert_eq!(events.iter().filter(|e| e.as_turn().is_some()).count(), 1);
        let removed: Vec<&str> = events.iter().filter_map(|e| e.removed()).collect();
        assert_eq!(removed.len(), 1, "the assistant turn: {events:?}");
        assert_eq!(w.seen_count(), 1);
    }

    #[test]
    fn the_trait_reports_background_work() {
        let (_t, convo, _path) = setup();
        let w = ConversationWatcher::new(convo, ID.into());
        assert!(toolpath_convo::ConversationWatcher::reports_background_work(&w));
    }
}
