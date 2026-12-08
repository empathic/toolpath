//! Polling watcher for Gemini CLI conversations.
//!
//! Gemini rewrites a chat file whole on every turn (or, in its newer JSONL
//! form, appends to it), and a session's sub-agents write sibling files,
//! so each [`ConversationWatcher::poll`] reads the session as a whole read
//! does ([`crate::GeminiConvo::read_conversation`]: the main chat and every
//! sub-agent file) and builds the view a whole read builds. It then sends:
//!
//! - [`WatcherEvent::Turn`] for a turn not sent before;
//! - [`WatcherEvent::TurnUpdated`] for one whose rendering changed (a tool
//!   call's status, a sub-agent's answer folded into the turn that
//!   delegated, a background command's end);
//! - [`WatcherEvent::TurnRemoved`] for one the session no longer has;
//! - [`WatcherEvent::Progress`] `subagent_started` when a sub-agent file
//!   first appears, and `subagent_complete` when its `summary` does
//!   (`data`: the sub-agent's `session_id`, as `session_id` and
//!   `chat_name`, and its `summary`).
//!
//! A consumer that keeps the turns it is sent holds what a whole read
//! gives. A poll first stats the files a read could take in (the project's
//! chat files, the session's sub-agent folder, the settings files); when
//! no size or modification time changed it reads nothing. Otherwise it
//! costs a whole read of the session's files, which Gemini leaves no
//! cheaper way to follow (it rewrites the chat JSON whole); the watcher
//! keeps only a hash per turn sent. Two turns with the same id (Gemini
//! sometimes splits one message over two entries with one id) are sent
//! under that id, in order: a consumer that keeps turns by id holds the
//! later one.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};

use crate::GeminiConvo;
use crate::error::{ConvoError, Result};
use toolpath_convo::{ConversationView, WatcherEvent};

/// Watches a Gemini conversation for new, changed and removed turns.
///
/// # Example
///
/// ```rust,no_run
/// use toolpath_gemini::{GeminiConvo, ConversationWatcher};
/// use toolpath_convo::WatcherEvent;
///
/// let manager = GeminiConvo::new();
/// let mut watcher = ConversationWatcher::new(
///     manager,
///     "/path/to/project".to_string(),
///     "session-uuid".to_string(),
/// );
/// let events = watcher.poll().unwrap();
/// for event in events {
///     match event {
///         WatcherEvent::Turn(t) => println!("new: {}", t.text),
///         WatcherEvent::TurnUpdated(t) => println!("updated: {}", t.id),
///         WatcherEvent::TurnRemoved(id) => println!("removed: {id}"),
///         WatcherEvent::Progress { kind, data } => println!("{}: {}", kind, data),
///     }
/// }
/// ```
#[derive(Debug)]
pub struct ConversationWatcher {
    manager: GeminiConvo,
    project: String,
    session_uuid: String,
    /// The hash of each turn as last sent, by its id and which occurrence
    /// of the id it is (Gemini may give two turns one id).
    sent: HashMap<(String, usize), u64>,
    /// Sub-agents seen, by session id, and whether their end was sent.
    sub_agents: HashMap<String, bool>,
    /// The size and modification time of every file the last read could
    /// have read: when none changed, a poll reads nothing.
    stamp: Option<Vec<(std::path::PathBuf, u64, Option<std::time::SystemTime>)>>,
    /// The main chat's own session id, once read: its sub-agents' folder.
    inner_id: Option<String>,
}

impl ConversationWatcher {
    pub fn new(manager: GeminiConvo, project: String, session_uuid: String) -> Self {
        Self {
            manager,
            project,
            session_uuid,
            sent: HashMap::new(),
            sub_agents: HashMap::new(),
            stamp: None,
            inner_id: None,
        }
    }

    pub fn project(&self) -> &str {
        &self.project
    }

    pub fn session_uuid(&self) -> &str {
        &self.session_uuid
    }

    /// Turns sent (or skipped) so far, and not removed since.
    pub fn seen_count(&self) -> usize {
        self.sent.len()
    }

    /// Reset state so the next poll returns all messages from scratch.
    pub fn reset(&mut self) {
        self.sent.clear();
        self.sub_agents.clear();
        self.stamp = None;
    }

    /// Poll for new events.
    ///
    /// On the first call, emits one `Turn` per turn of the session, plus
    /// one `subagent_started`/`subagent_complete` per sub-agent file
    /// already there. Later calls emit what changed.
    pub fn poll(&mut self) -> Result<Vec<WatcherEvent>> {
        Ok(self.read(false)?.map(|(_, e)| e).unwrap_or_default())
    }

    /// Take in the session as it is without sending it: the next poll
    /// sends only what changes from here. Returns how many turns it took.
    pub fn skip_existing(&mut self) -> Result<usize> {
        self.poll()?;
        Ok(self.sent.len())
    }

    /// Poll, and return the whole view the poll read along with the
    /// events. Errors when the session does not exist (yet).
    pub fn poll_with_view(&mut self) -> Result<(ConversationView, Vec<WatcherEvent>)> {
        self.read(true)?.ok_or_else(|| {
            ConvoError::ConversationNotFound(format!("{}/{}", self.project, self.session_uuid))
        })
    }

    /// The size and modification time of every file a read of the session
    /// could take in: the project's chat files, the session's folders
    /// (sub-agents), and the settings files. Stats only.
    fn files_stamp(&self) -> Vec<(std::path::PathBuf, u64, Option<std::time::SystemTime>)> {
        let mut files: Vec<std::path::PathBuf> = Vec::new();
        if let Ok(chats) = self.manager.resolver().chats_dir(&self.project) {
            let mut dirs = vec![chats.clone(), chats.join(&self.session_uuid)];
            if let Some(inner) = &self.inner_id {
                dirs.push(chats.join(inner));
            }
            for dir in dirs {
                if let Ok(entries) = std::fs::read_dir(&dir) {
                    files.extend(entries.flatten().map(|e| e.path()));
                }
            }
        }
        if let Ok(dir) = self.manager.resolver().gemini_dir() {
            files.extend(crate::background::settings_files(
                Some(&dir),
                Some(&self.project),
            ));
        }
        files.sort();
        files
            .into_iter()
            .map(|f| {
                let meta = std::fs::metadata(&f).ok();
                let len = meta.as_ref().map_or(0, |m| m.len());
                let modified = meta.and_then(|m| m.modified().ok());
                (f, len, modified)
            })
            .collect()
    }

    /// The view and the events; `None` while the session does not exist,
    /// or when nothing it is read from changed since the last read
    /// (unless `force`).
    fn read(&mut self, force: bool) -> Result<Option<(ConversationView, Vec<WatcherEvent>)>> {
        let stamp = self.files_stamp();
        if !force && self.stamp.as_ref() == Some(&stamp) {
            return Ok(None);
        }
        let convo = match self
            .manager
            .read_conversation(&self.project, &self.session_uuid)
        {
            Ok(convo) => convo,
            Err(ConvoError::ConversationNotFound(_) | ConvoError::ProjectNotFound(_)) => {
                return Ok(None);
            }
            Err(ConvoError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        if self.inner_id.as_deref() != Some(convo.main.session_id.as_str()) {
            // Its sub-agents' folder is now known: stamp it too.
            self.inner_id = Some(convo.main.session_id.clone());
            self.stamp = None;
        } else {
            self.stamp = Some(stamp);
        }
        let mut events: Vec<WatcherEvent> = Vec::new();
        let mut subs: Vec<&crate::types::ChatFile> = convo.sub_agents.iter().collect();
        subs.sort_by_key(|s| s.start_time);
        for sub in subs {
            let done = self
                .sub_agents
                .entry(sub.session_id.clone())
                .or_insert_with(|| {
                    events.push(WatcherEvent::Progress {
                        kind: "subagent_started".into(),
                        data: serde_json::json!({
                            "session_id": sub.session_id,
                            "chat_name": sub.session_id,
                        }),
                    });
                    false
                });
            if !*done && sub.summary.is_some() {
                *done = true;
                events.push(WatcherEvent::Progress {
                    kind: "subagent_complete".into(),
                    data: serde_json::json!({
                        "session_id": sub.session_id,
                        "chat_name": sub.session_id,
                        "summary": sub.summary,
                    }),
                });
            }
        }
        let recording = crate::provider::shell_end_recording(
            &self.manager,
            convo.project_path.as_deref().or(Some(&self.project)),
        );
        let view = crate::provider::conversation_to_view(&convo, recording);
        let mut present: HashSet<(String, usize)> = HashSet::new();
        let mut repeats: HashMap<&str, usize> = HashMap::new();
        for turn in view.turns() {
            let n = repeats.entry(turn.id.as_str()).or_insert(0);
            let key = (turn.id.clone(), *n);
            *n += 1;
            let h = hash(turn);
            present.insert(key.clone());
            match self.sent.insert(key, h) {
                None => events.push(WatcherEvent::Turn(Box::new(turn.clone()))),
                Some(old) if old != h => {
                    events.push(WatcherEvent::TurnUpdated(Box::new(turn.clone())))
                }
                Some(_) => {}
            }
        }
        let mut gone: Vec<(String, usize)> = self
            .sent
            .keys()
            .filter(|k| !present.contains(*k))
            .cloned()
            .collect();
        gone.sort();
        for key in gone {
            self.sent.remove(&key);
            // A repeat of an id gone while the id is still sent removes
            // nothing the consumer holds by id.
            if !present.iter().any(|(id, _)| *id == key.0) {
                events.push(WatcherEvent::TurnRemoved(key.0));
            }
        }
        Ok(Some((view, events)))
    }
}

fn hash(turn: &toolpath_convo::Turn) -> u64 {
    let mut h = DefaultHasher::new();
    serde_json::to_vec(turn).unwrap_or_default().hash(&mut h);
    h.finish()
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

    /// See the provider's `reports_background_work`: a background shell
    /// command's end, written in a later message, comes as a
    /// `TurnUpdated` of the turn that launched it.
    fn reports_background_work(&self) -> bool {
        true
    }
}

// ── Tests ────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PathResolver;
    use std::fs;
    use tempfile::TempDir;
    use toolpath_convo::{Role, WatcherEvent};

    fn setup() -> (TempDir, GeminiConvo, std::path::PathBuf) {
        let temp = TempDir::new().unwrap();
        let gemini = temp.path().join(".gemini");
        let session_dir = gemini.join("tmp/myrepo/chats/session-uuid");
        fs::create_dir_all(&session_dir).unwrap();
        fs::write(
            gemini.join("projects.json"),
            r#"{"projects":{"/abs/myrepo":"myrepo"}}"#,
        )
        .unwrap();
        let mgr = GeminiConvo::with_resolver(PathResolver::new().with_gemini_dir(&gemini));
        (temp, mgr, session_dir)
    }

    fn write_main(dir: &std::path::Path, body: &str) {
        fs::write(dir.join("main.json"), body).unwrap();
    }

    #[test]
    fn test_poll_empty_session() {
        let (_t, mgr, _dir) = setup();
        let mut w = ConversationWatcher::new(mgr, "/abs/myrepo".into(), "missing".into());
        let events = w.poll().unwrap();
        assert!(events.is_empty());
        assert_eq!(w.seen_count(), 0);
    }

    #[test]
    fn test_poll_first_call_returns_all() {
        let (_t, mgr, dir) = setup();
        write_main(
            &dir,
            r#"{"sessionId":"s","projectHash":"","messages":[
  {"id":"m1","timestamp":"ts","type":"user","content":[{"text":"hi"}]},
  {"id":"m2","timestamp":"ts","type":"gemini","content":"hello","model":"g"}
]}"#,
        );
        let mut w = ConversationWatcher::new(mgr, "/abs/myrepo".into(), "session-uuid".into());
        let events = w.poll().unwrap();
        assert_eq!(events.len(), 2);
        assert!(matches!(events[0], WatcherEvent::Turn(_)));
        assert!(matches!(events[1], WatcherEvent::Turn(_)));
        assert_eq!(w.seen_count(), 2);
    }

    #[test]
    fn test_poll_second_call_returns_empty_when_idle() {
        let (_t, mgr, dir) = setup();
        write_main(
            &dir,
            r#"{"sessionId":"s","projectHash":"","messages":[
  {"id":"m1","timestamp":"ts","type":"user","content":[{"text":"hi"}]}
]}"#,
        );
        let mut w = ConversationWatcher::new(mgr, "/abs/myrepo".into(), "session-uuid".into());
        let _ = w.poll().unwrap();
        let events = w.poll().unwrap();
        assert!(events.is_empty());
    }

    #[test]
    fn test_poll_detects_new_messages() {
        let (_t, mgr, dir) = setup();
        write_main(
            &dir,
            r#"{"sessionId":"s","projectHash":"","messages":[
  {"id":"m1","timestamp":"ts","type":"user","content":[{"text":"hi"}]}
]}"#,
        );
        let mut w = ConversationWatcher::new(mgr, "/abs/myrepo".into(), "session-uuid".into());
        let first = w.poll().unwrap();
        assert_eq!(first.len(), 1);

        write_main(
            &dir,
            r#"{"sessionId":"s","projectHash":"","messages":[
  {"id":"m1","timestamp":"ts","type":"user","content":[{"text":"hi"}]},
  {"id":"m2","timestamp":"ts","type":"gemini","content":"hello","model":"g"}
]}"#,
        );
        let second = w.poll().unwrap();
        assert_eq!(second.len(), 1);
        match &second[0] {
            WatcherEvent::Turn(t) => assert_eq!(t.text, "hello"),
            other => panic!("expected Turn, got {:?}", std::mem::discriminant(other)),
        }
    }

    #[test]
    fn test_poll_detects_status_transition() {
        let (_t, mgr, dir) = setup();
        // First state: tool call pending.
        write_main(
            &dir,
            r#"{"sessionId":"s","projectHash":"","messages":[
  {"id":"m1","timestamp":"ts","type":"gemini","content":"","toolCalls":[
    {"id":"t1","name":"read_file","args":{},"status":"pending","timestamp":"ts"}
  ]}
]}"#,
        );
        let mut w = ConversationWatcher::new(mgr, "/abs/myrepo".into(), "session-uuid".into());
        let first = w.poll().unwrap();
        assert_eq!(first.len(), 1);
        assert!(matches!(first[0], WatcherEvent::Turn(_)));

        // Second state: same message, tool call now successful.
        write_main(
            &dir,
            r#"{"sessionId":"s","projectHash":"","messages":[
  {"id":"m1","timestamp":"ts","type":"gemini","content":"","toolCalls":[
    {"id":"t1","name":"read_file","args":{},"status":"success","timestamp":"ts","result":[{"functionResponse":{"id":"t1","name":"read_file","response":{"output":"ok"}}}]}
  ]}
]}"#,
        );
        let second = w.poll().unwrap();
        assert_eq!(second.len(), 1);
        match &second[0] {
            WatcherEvent::TurnUpdated(t) => {
                assert_eq!(t.id, "m1");
                assert_eq!(t.tool_uses[0].result.as_ref().unwrap().content, "ok");
            }
            other => panic!(
                "expected TurnUpdated, got {:?}",
                std::mem::discriminant(other)
            ),
        }
    }

    #[test]
    fn test_poll_emits_subagent_started_and_complete() {
        let (_t, mgr, dir) = setup();
        write_main(&dir, r#"{"sessionId":"m","projectHash":"","messages":[]}"#);
        // First poll — main only, no events (no messages).
        let mut w = ConversationWatcher::new(mgr, "/abs/myrepo".into(), "session-uuid".into());
        let e1 = w.poll().unwrap();
        assert!(e1.is_empty());

        // Add a sub-agent without summary.
        fs::write(
            dir.join("sub.json"),
            r#"{"sessionId":"subby","projectHash":"","kind":"subagent","messages":[
  {"id":"sx","timestamp":"ts","type":"user","content":[{"text":"go"}]}
]}"#,
        )
        .unwrap();
        let e2 = w.poll().unwrap();
        let kinds: Vec<&str> = e2
            .iter()
            .filter_map(|e| match e {
                WatcherEvent::Progress { kind, .. } => Some(kind.as_str()),
                _ => None,
            })
            .collect();
        assert!(kinds.contains(&"subagent_started"));
        assert!(!kinds.contains(&"subagent_complete"));

        // Now write a summary.
        fs::write(
            dir.join("sub.json"),
            r#"{"sessionId":"subby","projectHash":"","kind":"subagent","summary":"done","messages":[
  {"id":"sx","timestamp":"ts","type":"user","content":[{"text":"go"}]}
]}"#,
        )
        .unwrap();
        let e3 = w.poll().unwrap();
        let kinds: Vec<&str> = e3
            .iter()
            .filter_map(|e| match e {
                WatcherEvent::Progress { kind, .. } => Some(kind.as_str()),
                _ => None,
            })
            .collect();
        assert!(kinds.contains(&"subagent_complete"));
    }

    #[test]
    fn test_poll_preserves_role() {
        let (_t, mgr, dir) = setup();
        write_main(
            &dir,
            r#"{"sessionId":"s","projectHash":"","messages":[
  {"id":"u","timestamp":"ts","type":"user","content":[{"text":"hi"}]},
  {"id":"a","timestamp":"ts","type":"gemini","content":"hey"}
]}"#,
        );
        let mut w = ConversationWatcher::new(mgr, "/abs/myrepo".into(), "session-uuid".into());
        let events = w.poll().unwrap();
        let roles: Vec<&Role> = events
            .iter()
            .filter_map(|e| e.as_turn().map(|t| &t.role))
            .collect();
        assert_eq!(roles, vec![&Role::User, &Role::Assistant]);
    }

    #[test]
    fn test_reset_re_emits_all() {
        let (_t, mgr, dir) = setup();
        write_main(
            &dir,
            r#"{"sessionId":"s","projectHash":"","messages":[
  {"id":"m1","timestamp":"ts","type":"user","content":[{"text":"hi"}]}
]}"#,
        );
        let mut w = ConversationWatcher::new(mgr, "/abs/myrepo".into(), "session-uuid".into());
        let _ = w.poll().unwrap();
        w.reset();
        let re = w.poll().unwrap();
        assert_eq!(re.len(), 1);
    }

    #[test]
    fn test_poll_with_view_returns_full_conversation() {
        let (_t, mgr, dir) = setup();
        write_main(
            &dir,
            r#"{"sessionId":"s","projectHash":"","messages":[
  {"id":"m1","timestamp":"ts","type":"user","content":[{"text":"hi"}]}
]}"#,
        );
        let mut w = ConversationWatcher::new(mgr, "/abs/myrepo".into(), "session-uuid".into());
        let (view, events) = w.poll_with_view().unwrap();
        assert_eq!(view.turns().count(), 1);
        assert_eq!(events.len(), 1);
    }

    #[test]
    fn test_trait_impl() {
        let (_t, mgr, dir) = setup();
        write_main(
            &dir,
            r#"{"sessionId":"s","projectHash":"","messages":[
  {"id":"m1","timestamp":"ts","type":"user","content":[{"text":"hi"}]}
]}"#,
        );
        let mut w = ConversationWatcher::new(mgr, "/abs/myrepo".into(), "session-uuid".into());
        let events = toolpath_convo::ConversationWatcher::poll(&mut w).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(toolpath_convo::ConversationWatcher::seen_count(&w), 1);
    }

    // ── Accessors ────────────────────────────────────────────────────

    #[test]
    fn test_project_and_session_accessors() {
        let (_t, mgr, _dir) = setup();
        let w = ConversationWatcher::new(mgr, "/abs/myrepo".into(), "session-uuid".into());
        assert_eq!(w.project(), "/abs/myrepo");
        assert_eq!(w.session_uuid(), "session-uuid");
    }

    // ── Additional status transitions ───────────────────────────────

    #[test]
    fn test_poll_detects_status_transition_to_cancelled() {
        let (_t, mgr, dir) = setup();
        write_main(
            &dir,
            r#"{"sessionId":"s","projectHash":"","messages":[
  {"id":"m1","timestamp":"ts","type":"gemini","content":"","toolCalls":[
    {"id":"t1","name":"run_shell_command","args":{},"status":"pending","timestamp":"ts"}
  ]}
]}"#,
        );
        let mut w = ConversationWatcher::new(mgr, "/abs/myrepo".into(), "session-uuid".into());
        let _ = w.poll().unwrap();

        // Status flips to cancelled. The turn a whole read gives does not
        // change (a cancelled call has no result, as a pending one), so
        // there is nothing to send.
        write_main(
            &dir,
            r#"{"sessionId":"s","projectHash":"","messages":[
  {"id":"m1","timestamp":"ts","type":"gemini","content":"","toolCalls":[
    {"id":"t1","name":"run_shell_command","args":{},"status":"cancelled","timestamp":"ts"}
  ]}
]}"#,
        );
        let events = w.poll().unwrap();
        assert!(events.is_empty(), "{events:?}");
    }

    #[test]
    fn test_poll_no_event_when_status_unchanged() {
        let (_t, mgr, dir) = setup();
        write_main(
            &dir,
            r#"{"sessionId":"s","projectHash":"","messages":[
  {"id":"m1","timestamp":"ts","type":"gemini","content":"done","toolCalls":[
    {"id":"t1","name":"read_file","args":{},"status":"success","timestamp":"ts"}
  ]}
]}"#,
        );
        let mut w = ConversationWatcher::new(mgr, "/abs/myrepo".into(), "session-uuid".into());
        let _ = w.poll().unwrap();

        // Same file, same content — should produce nothing.
        let events = w.poll().unwrap();
        assert!(events.is_empty());
    }

    // ── Sub-agent timing edge cases ─────────────────────────────────

    #[test]
    fn test_subagent_added_after_non_empty_main() {
        let (_t, mgr, dir) = setup();
        write_main(
            &dir,
            r#"{"sessionId":"m","projectHash":"","messages":[
  {"id":"u1","timestamp":"ts","type":"user","content":[{"text":"hi"}]}
]}"#,
        );
        let mut w = ConversationWatcher::new(mgr, "/abs/myrepo".into(), "session-uuid".into());
        let events = w.poll().unwrap();
        assert_eq!(events.len(), 1);
        // No progress events yet — no sub-agent file exists.
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, WatcherEvent::Progress { .. }))
        );

        // Now a sub-agent appears.
        fs::write(
            dir.join("helper.json"),
            r#"{"sessionId":"helper","projectHash":"","kind":"subagent","messages":[
  {"id":"h1","timestamp":"ts","type":"user","content":[{"text":"search"}]}
]}"#,
        )
        .unwrap();
        let events = w.poll().unwrap();
        let has_started = events.iter().any(
            |e| matches!(e, WatcherEvent::Progress { kind, .. } if kind == "subagent_started"),
        );
        let has_turn = events.iter().any(|e| matches!(e, WatcherEvent::Turn(_)));
        assert!(
            has_started,
            "expected subagent_started, got {:?}",
            events.len()
        );
        // A sub-agent's turns are its delegation's, not the session's.
        assert!(!has_turn, "{events:?}");
    }

    #[test]
    fn test_subagent_complete_emitted_separately_from_started() {
        // When a sub-agent file is created without `summary` and then
        // `summary` is added, the two Progress events should fire in
        // separate polls.
        let (_t, mgr, dir) = setup();
        write_main(&dir, r#"{"sessionId":"m","projectHash":"","messages":[]}"#);
        let mut w = ConversationWatcher::new(mgr, "/abs/myrepo".into(), "session-uuid".into());
        let _ = w.poll().unwrap();

        fs::write(
            dir.join("sub.json"),
            r#"{"sessionId":"s","projectHash":"","kind":"subagent","messages":[]}"#,
        )
        .unwrap();
        let e1 = w.poll().unwrap();
        let started_count = e1
            .iter()
            .filter(
                |e| matches!(e, WatcherEvent::Progress { kind, .. } if kind == "subagent_started"),
            )
            .count();
        let complete_count = e1
            .iter()
            .filter(
                |e| matches!(e, WatcherEvent::Progress { kind, .. } if kind == "subagent_complete"),
            )
            .count();
        assert_eq!(started_count, 1);
        assert_eq!(complete_count, 0);

        // Add a summary.
        fs::write(
            dir.join("sub.json"),
            r#"{"sessionId":"s","projectHash":"","kind":"subagent","summary":"done","messages":[]}"#,
        )
        .unwrap();
        let e2 = w.poll().unwrap();
        // Complete fires, started does NOT fire again (we've seen the file).
        let started_count = e2
            .iter()
            .filter(
                |e| matches!(e, WatcherEvent::Progress { kind, .. } if kind == "subagent_started"),
            )
            .count();
        let complete_count = e2
            .iter()
            .filter(
                |e| matches!(e, WatcherEvent::Progress { kind, .. } if kind == "subagent_complete"),
            )
            .count();
        assert_eq!(started_count, 0);
        assert_eq!(complete_count, 1);
    }

    // ── Background shell commands ───────────────────────────────────

    #[test]
    fn a_background_command_s_end_updates_the_turn_that_launched_it() {
        let (_t, mgr, dir) = setup();
        let launch = r#"{"id":"m1","timestamp":"2026-11-01T10:00:00Z","type":"gemini","content":"","toolCalls":[
    {"id":"t1","name":"run_shell_command","args":{"command":"npm run dev","is_background":true},"status":"success","timestamp":"2026-11-01T10:00:00Z","result":[{"functionResponse":{"id":"t1","name":"run_shell_command","response":{"output":"Command is running in background. PID: 4242. Initial output:\nready"}}}]}
  ]}"#;
        write_main(
            &dir,
            &format!(r#"{{"sessionId":"s","projectHash":"","messages":[{launch}]}}"#),
        );
        let mut w = ConversationWatcher::new(mgr, "/abs/myrepo".into(), "session-uuid".into());
        assert!(toolpath_convo::ConversationWatcher::reports_background_work(&w));
        let events = w.poll().unwrap();
        let work = events[0].as_turn().unwrap().tool_uses[0]
            .background
            .clone()
            .expect("a background command");
        assert!(work.may_be_running());

        let ended = r#"{"id":"m2","timestamp":"2026-11-01T10:05:00Z","type":"user","content":[{"text":"[Background command completed successfully. Output saved to /tmp/g/background-4242.log]"}]}"#;
        write_main(
            &dir,
            &format!(r#"{{"sessionId":"s","projectHash":"","messages":[{launch},{ended}]}}"#),
        );
        let events = w.poll().unwrap();
        let updated = events
            .iter()
            .find(|e| e.is_update())
            .and_then(|e| e.as_turn())
            .expect("the launching turn is updated");
        assert_eq!(updated.id, "m1");
        let finish = updated.tool_uses[0]
            .background
            .as_ref()
            .unwrap()
            .finished
            .as_ref()
            .unwrap();
        assert_eq!(finish.status, toolpath_convo::BackgroundStatus::Completed);
        assert!(w.poll().unwrap().is_empty());
    }

    // ── Unknown role survives watcher path ─────────────────────────

    #[test]
    fn test_poll_preserves_unknown_role() {
        let (_t, mgr, dir) = setup();
        write_main(
            &dir,
            r#"{"sessionId":"s","projectHash":"","messages":[
  {"id":"m1","timestamp":"ts","type":"plan","content":"planning..."}
]}"#,
        );
        let mut w = ConversationWatcher::new(mgr, "/abs/myrepo".into(), "session-uuid".into());
        let events = w.poll().unwrap();
        assert_eq!(events.len(), 1);
        match &events[0] {
            WatcherEvent::Turn(t) => {
                // `plan` maps to Role::Other("plan")
                assert!(matches!(t.role, Role::Other(ref s) if s == "plan"));
            }
            other => panic!("expected Turn, got {:?}", std::mem::discriminant(other)),
        }
    }
}
