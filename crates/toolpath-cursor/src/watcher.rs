//! Polling watcher for one Cursor composer in `state.vscdb`.
//!
//! Cursor keeps a composer as a header row (`composerData:<id>`, which
//! orders the bubbles in `fullConversationHeadersOnly` and lists the
//! model history in `conversationState`) and one row per bubble
//! (`bubbleId:<id>:<bubble>`) in the `cursorDiskKV` key/value table. Rows
//! are rewritten in place: a streaming answer grows, a tool bubble goes
//! from `running` to `completed` with its result. Nothing is appended and
//! no row carries a version or a write time, so the watcher cannot ask
//! the store for "what changed since"; it keeps the parsed rows and asks
//! only for what may have.
//!
//! # What a poll reads
//!
//! In one read transaction, so every read sees the same state:
//!
//! 1. The composer's header row, by key, compared as text with the last
//!    poll's (parsed only when it changed).
//! 2. The composer's head: its `composerHeaders` row by key (Cursor
//!    3.24+), or the size of the legacy `ItemTable` index, which holds
//!    every composer's head and is parsed again only when that size or
//!    this composer's header row changed.
//! 3. The key and stored size of every bubble row of the composer: a range
//!    over the key index, no bubble body read (`octet_length` comes from
//!    the record header). That is the one part of a poll that grows with
//!    the session, by one index entry per bubble.
//! 4. The body of each bubble that is new, whose size changed, or that can
//!    still change at the same size: a tool bubble not yet `completed` or
//!    `error`, and the last bubble (a streaming answer, its token count).
//! 5. Content and model-history blobs not read before. Both are
//!    content-addressed, so one read of each is enough; a blob a bubble
//!    names that is not there yet is looked for again on each poll.
//!
//! A poll on a session that did not change costs steps 1–3 plus the
//! bubbles of step 4: a few key lookups and one index range, whatever the
//! size of the session. When something changed, the view is rebuilt from
//! the kept rows by the same code as a whole read ([`session_to_view`]),
//! with no further reads, and each turn's rendering is compared with the
//! one last sent (by a hash of its JSON): a new turn is a
//! [`WatcherEvent::Turn`], a changed one a [`WatcherEvent::TurnUpdated`].
//! That rebuild is linear in the session, in memory.
//!
//! # What the watcher keeps
//!
//! Every parsed bubble (once), the content and model-history blobs the
//! current bubbles and header name (a blob no longer named is dropped), the
//! size and a hash of each bubble row, and a hash per turn sent: the
//! memory of one whole read. Any bubble can be
//! rewritten, and a turn depends on more than its own bubble (the call
//! fanned out over `<id>-tool-<k>` bubbles, the system text the model
//! history places before it, the parent it chains to), so no turn of a
//! Cursor composer is final while the composer can still be written.
//!
//! # Limits
//!
//! - A bubble other than the last, not an unfinished tool call, that is
//!   rewritten at exactly its old size is not seen until its size changes
//!   or the watcher is [`reset`](ConversationWatcher::reset).
//! - A turn a whole read no longer gives (a bubble deleted, an undo) is sent
//!   as [`WatcherEvent::TurnRemoved`].
//! - A poll that fails part way keeps none of the rows it read; the next
//!   reads the composer whole and sends what differs from what was sent.
//! - A turn a later write places before turns already sent (system text
//!   that a rewritten model history anchors earlier) is sent where it is
//!   first seen; a consumer that keeps turns in arrival order has it out
//!   of place. Cursor writes the system prompt before the first bubble.
//!
//! Only `state.vscdb` is watched: it is the store [`CursorConvo`] reads a
//! session from. The `cursor-agent` CLI's chat store
//! ([`crate::agent_store`]) is a projection target with a reader for
//! round trips, not a provider source.
//!
//! Cursor records no background work ([`toolpath_convo::BackgroundWork`])
//! the watcher could report: see `docs/agents/formats/cursor.md`.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};

use toolpath_convo::{Turn, WatcherEvent};

use crate::error::{CursorError, Result};
use crate::provider::{CursorConvo, session_to_view};
use crate::reader::{CONTENT_PREFIX, DbReader, parse_bubble, parse_composer_data};
use crate::types::{Bubble, ComposerHead, CursorSession};

/// Watches one Cursor composer for new turns and turns rewritten in place.
///
/// ```rust,no_run
/// use toolpath_cursor::{CursorConvo, ConversationWatcher};
/// use toolpath_convo::WatcherEvent;
///
/// let mut watcher = ConversationWatcher::new(CursorConvo::new(), "composer-uuid");
/// for event in watcher.poll().unwrap() {
///     match event {
///         WatcherEvent::Turn(t) => println!("new: {}", t.text),
///         WatcherEvent::TurnUpdated(t) => println!("updated: {}", t.id),
///         WatcherEvent::TurnRemoved(id) => println!("removed: {id}"),
///         WatcherEvent::Progress { .. } => {}
///     }
/// }
/// ```
pub struct ConversationWatcher {
    manager: CursorConvo,
    composer_id: String,
    /// Kept open between polls; dropped on an error, reopened on the next.
    db: Option<DbReader>,
    state: State,
}

/// What the watcher has read of the composer.
#[derive(Default)]
struct State {
    /// The header row as last read, unparsed.
    data_raw: Option<String>,
    /// The head, and the legacy index size it was read at (`None` when
    /// it came from the `composerHeaders` table).
    head: Option<ComposerHead>,
    legacy_size: Option<Option<i64>>,
    /// What was read of every bubble row, by its key's bubble id. The
    /// parsed bubbles themselves are kept once, in `session`.
    bubbles: HashMap<String, Kept>,
    /// The row key id of each bubble of `session.bubbles`, in its order.
    keys: Vec<String>,
    /// The bubble ids in row order (the order a whole read meets leftover
    /// bubbles in).
    row_order: Vec<String>,
    /// The row id of the session's last bubble, which may still be
    /// streaming.
    last: Option<String>,
    /// The session as last assembled. Its blob maps only grow.
    session: Option<CursorSession>,
    /// The hash of each turn's rendering as last sent (or taken in by
    /// [`ConversationWatcher::skip_existing`]).
    sent: HashMap<String, u64>,
}

struct Kept {
    size: i64,
    /// The row's text, hashed: what a same-size re-read compares.
    raw_hash: u64,
}

impl ConversationWatcher {
    /// A watcher of the composer `composer_id` in the store `manager`
    /// reads. Nothing is read until the first poll.
    pub fn new(manager: CursorConvo, composer_id: impl Into<String>) -> Self {
        Self {
            manager,
            composer_id: composer_id.into(),
            db: None,
            state: State::default(),
        }
    }

    pub fn composer_id(&self) -> &str {
        &self.composer_id
    }

    /// Turns sent (or taken in by [`Self::skip_existing`]) so far.
    pub fn seen_count(&self) -> usize {
        self.state.sent.len()
    }

    /// Forget everything: the next poll sends every turn again.
    pub fn reset(&mut self) {
        self.state = State::default();
        self.db = None;
    }

    /// Poll for changes.
    ///
    /// The first poll sends every turn there is as a
    /// [`WatcherEvent::Turn`]; later polls send new turns, and turns whose
    /// rendering changed as [`WatcherEvent::TurnUpdated`]. A consumer that
    /// replaces its copies by turn id holds what a whole read
    /// ([`toolpath_convo::ConversationProvider::load_conversation`]) gives.
    /// A composer not written yet gives no events.
    pub fn poll(&mut self) -> Result<Vec<WatcherEvent>> {
        let mut events = Vec::new();
        self.read(Some(&mut events))?;
        Ok(events)
    }

    /// Take in the turns already written without sending them. A later
    /// change to one of them is sent as a [`WatcherEvent::TurnUpdated`]
    /// for a turn the consumer was never sent. Returns how many turns
    /// there are.
    pub fn skip_existing(&mut self) -> Result<usize> {
        self.read(None)?;
        Ok(self.state.sent.len())
    }

    fn read(&mut self, events: Option<&mut Vec<WatcherEvent>>) -> Result<()> {
        if self.db.is_none() {
            let path = self.manager.io().db_path()?;
            match DbReader::open(&path) {
                Ok(db) => self.db = Some(db),
                // No store yet: nothing written.
                Err(CursorError::DatabaseNotFound(_)) => return Ok(()),
                Err(e) => return Err(e),
            }
        }
        let db = self.db.as_ref().expect("opened above");
        let composer = self.composer_id.as_str();
        let state = &mut self.state;
        let changed = db.snapshot(|db| state.refresh(db, composer));
        match changed {
            Ok(true) => {
                if let Some(session) = &state.session {
                    let view = session_to_view(session);
                    state.emit(view.turns(), events);
                }
                Ok(())
            }
            Ok(false) => Ok(()),
            Err(e) => {
                // A poll that failed part way may have taken in some rows and
                // not others: keep only what was sent, so the next poll reads
                // the composer whole and sends what differs from that.
                self.state.forget_rows();
                self.db = None;
                Err(e)
            }
        }
    }
}

impl State {
    /// Forget every row read, keeping what was sent.
    fn forget_rows(&mut self) {
        let sent = std::mem::take(&mut self.sent);
        *self = State {
            sent,
            ..State::default()
        };
    }

    /// Read what may have changed. Whether anything did.
    fn refresh(&mut self, db: &DbReader, composer: &str) -> Result<bool> {
        let Some(raw) = db.read_composer_data_raw(composer)? else {
            // Not written yet (a whole read errors: no such composer).
            return Ok(false);
        };
        let mut changed = self.session.is_none();
        let data = if self.data_raw.as_deref() != Some(raw.as_str()) {
            changed = true;
            let data = parse_composer_data(composer, &raw)?;
            self.data_raw = Some(raw);
            Some(data)
        } else {
            None
        };

        changed |= self.refresh_head(db, composer, data.is_some())?;

        // The bubbles that may still change at the same size: the last one
        // and unfinished tool calls.
        let volatile: HashSet<String> = self
            .keys
            .iter()
            .zip(self.session.iter().flat_map(|s| &s.bubbles))
            .filter(|(_, b)| {
                b.tool_former_data
                    .as_ref()
                    .is_some_and(|tf| !tf.is_completed() && !tf.is_error())
            })
            .map(|(id, _)| id.clone())
            .chain(self.last.clone())
            .collect();

        let rows = db.bubble_sizes(composer)?;
        let order: Vec<String> = rows.iter().map(|(id, _)| id.clone()).collect();
        let reordered = order != self.row_order;
        // Bubbles read this poll (`None`: a row that does not parse).
        let mut fresh: HashMap<String, Option<Bubble>> = HashMap::new();
        let mut kept: Vec<(String, Kept)> = Vec::new();
        for (id, size) in rows {
            let known = self.bubbles.get(&id);
            if known.is_some_and(|k| k.size == size && !volatile.contains(&id)) {
                continue;
            }
            let Some(raw) = db.read_bubble_raw(composer, &id)? else {
                continue;
            };
            let raw_hash = hash(&raw);
            if known.is_some_and(|k| k.raw_hash == raw_hash) {
                continue;
            }
            changed = true;
            fresh.insert(id.clone(), parse_bubble(composer, &id, &raw));
            kept.push((id, Kept { size, raw_hash }));
        }

        // Everything read: take it in.
        if reordered {
            changed = true;
            let present: HashSet<&String> = order.iter().collect();
            self.bubbles.retain(|id, _| present.contains(id));
            self.row_order = order;
        }
        self.bubbles.extend(kept);
        let session = self.session.get_or_insert_with(CursorSession::default);
        if let Some(data) = data {
            session.data = data;
        }
        session.head = self.head.clone();
        if changed {
            // The bubbles by key, the kept ones moved out of the session and
            // the fresh ones over them, put back in a whole read's order.
            let mut pool: HashMap<String, Bubble> = std::mem::take(&mut self.keys)
                .into_iter()
                .zip(std::mem::take(&mut session.bubbles))
                .collect();
            for (id, bubble) in fresh {
                match bubble {
                    Some(b) => pool.insert(id, b),
                    None => pool.remove(&id),
                };
            }
            let (keys, bubbles) = ordered(&session.data, pool, &self.row_order)
                .into_iter()
                .unzip::<_, _, Vec<_>, Vec<_>>();
            self.last = keys.last().cloned();
            self.keys = keys;
            session.bubbles = bubbles;
        }
        changed |= read_blobs(db, session)?;
        Ok(changed)
    }

    /// Read the head again: by key from the table, or from the legacy
    /// index when its size or the composer's header row changed (Cursor
    /// rewrites both when a composer is written). Whether it changed.
    fn refresh_head(&mut self, db: &DbReader, composer: &str, rewritten: bool) -> Result<bool> {
        let head = match db.read_head_row(composer)? {
            Some(head) => {
                self.legacy_size = None;
                Some(head)
            }
            None => {
                let size = db.legacy_headers_size()?;
                if self.legacy_size == Some(size) && !rewritten {
                    return Ok(false);
                }
                self.legacy_size = Some(size);
                db.read_legacy_head(composer)?
            }
        };
        let changed = head.as_ref().map(hash_json) != self.head.as_ref().map(hash_json);
        self.head = head;
        Ok(changed)
    }

    /// Send what changed among `turns`: a turn not sent before, or one
    /// whose rendering differs from what was. Without `events`, only take
    /// them in.
    fn emit<'t>(
        &mut self,
        turns: impl Iterator<Item = &'t Turn>,
        mut events: Option<&mut Vec<WatcherEvent>>,
    ) {
        let mut present: HashSet<String> = HashSet::new();
        for turn in turns {
            present.insert(turn.id.clone());
            let h = hash_json(turn);
            let before = self.sent.insert(turn.id.clone(), h);
            let Some(events) = events.as_deref_mut() else {
                continue;
            };
            match before {
                None => events.push(WatcherEvent::Turn(Box::new(turn.clone()))),
                Some(old) if old != h => {
                    events.push(WatcherEvent::TurnUpdated(Box::new(turn.clone())))
                }
                Some(_) => {}
            }
        }
        // Turns a whole read no longer gives (a bubble deleted): removed.
        let mut gone: Vec<String> = self
            .sent
            .keys()
            .filter(|id| !present.contains(*id))
            .cloned()
            .collect();
        gone.sort();
        for id in gone {
            self.sent.remove(&id);
            if let Some(events) = events.as_deref_mut() {
                events.push(WatcherEvent::TurnRemoved(id));
            }
        }
    }
}

/// The bubbles, with their row keys' ids, in the order
/// [`DbReader::load_session`] gives them: the header's, then the rows it
/// does not list, by creation time.
fn ordered(
    data: &crate::types::ComposerData,
    mut bubbles: HashMap<String, Bubble>,
    row_order: &[String],
) -> Vec<(String, Bubble)> {
    let mut out = Vec::new();
    let mut listed: HashSet<String> = HashSet::new();
    for h in &data.full_conversation_headers_only {
        if let Some(b) = bubbles.remove(&h.bubble_id) {
            listed.insert(b.bubble_id.clone());
            out.push((h.bubble_id.clone(), b));
        } else if let Some((_, b)) = out.iter().find(|(id, _)| *id == h.bubble_id) {
            // Listed twice: a whole read reads the row twice.
            let b = b.clone();
            out.push((h.bubble_id.clone(), b));
        }
    }
    let mut leftovers: Vec<(String, Bubble)> = row_order
        .iter()
        .filter(|id| !listed.contains(id.as_str()))
        .filter_map(|id| Some((id.clone(), bubbles.remove(id)?)))
        .collect();
    leftovers.sort_by(|a, b| a.1.created_at.cmp(&b.1.created_at));
    out.extend(leftovers);
    out
}

/// Read the blobs the session names and does not hold yet. Whether any
/// arrived.
fn read_blobs(db: &DbReader, session: &mut CursorSession) -> Result<bool> {
    let mut arrived = false;
    // Only the blobs the session names now are kept: a bubble rewritten or
    // deleted lets go of the file contents it named.
    let mut named: HashSet<String> = HashSet::new();
    for b in &session.bubbles {
        let Some(result) = b
            .tool_former_data
            .as_ref()
            .and_then(|tf| tf.parse_result().ok().flatten())
        else {
            continue;
        };
        for field in ["beforeContentId", "afterContentId"] {
            let Some(hash) = result
                .get(field)
                .and_then(|v| v.as_str())
                .and_then(|raw| raw.strip_prefix(CONTENT_PREFIX))
            else {
                continue;
            };
            named.insert(hash.to_string());
            if session.content_blobs.contains_key(hash) {
                continue;
            }
            if let Some(body) = db.read_content_blob(hash)? {
                session.content_blobs.insert(hash.to_string(), body);
                arrived = true;
            }
        }
    }
    session.content_blobs.retain(|hash, _| named.contains(hash));
    let history: HashSet<String> = session.data.model_history_hashes().into_iter().collect();
    session.agent_blobs.retain(|hash, _| history.contains(hash));
    for hash in session.data.model_history_hashes() {
        if session.agent_blobs.contains_key(&hash) {
            continue;
        }
        if let Some(body) = db.read_agent_blob(&hash)? {
            session.agent_blobs.insert(hash, body);
            arrived = true;
        }
    }
    Ok(arrived)
}

fn hash(s: &str) -> u64 {
    let mut h = DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

fn hash_json<T: serde::Serialize>(v: &T) -> u64 {
    hash(&serde_json::to_string(v).unwrap_or_default())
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

    /// `false`: Cursor's store records no background work. See
    /// [`toolpath_convo::ConversationProvider::reports_background_work`].
    fn reports_background_work(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::PathResolver;
    use crate::reader::tests::{BASIC_FIXTURE, fixture_db};
    use toolpath_convo::ConversationProvider;

    fn convo(temp: &tempfile::TempDir) -> CursorConvo {
        CursorConvo::with_resolver(
            PathResolver::new()
                .with_home(temp.path())
                .with_user_data_dir(temp.path().join("UserData")),
        )
    }

    fn with_store(sql: &str) -> tempfile::TempDir {
        let temp = tempfile::TempDir::new().unwrap();
        let global = temp.path().join("UserData/User/globalStorage");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::copy(fixture_db(sql).path(), global.join("state.vscdb")).unwrap();
        temp
    }

    #[test]
    fn no_store_and_no_composer_give_nothing() {
        let temp = tempfile::TempDir::new().unwrap();
        let mut w = ConversationWatcher::new(convo(&temp), "c1");
        assert!(w.poll().unwrap().is_empty());
        let temp = with_store(BASIC_FIXTURE);
        let mut w = ConversationWatcher::new(convo(&temp), "nope");
        assert!(w.poll().unwrap().is_empty());
        assert_eq!(w.seen_count(), 0);
    }

    #[test]
    fn the_first_poll_sends_the_whole_read_and_the_next_nothing() {
        let temp = with_store(BASIC_FIXTURE);
        let mut w = ConversationWatcher::new(convo(&temp), "c1");
        let events = w.poll().unwrap();
        let whole = convo(&temp).load_conversation("", "c1").unwrap();
        let sent: Vec<&str> = events
            .iter()
            .map(|e| match e {
                WatcherEvent::Turn(t) => t.id.as_str(),
                other => panic!("only new turns, got {other:?}"),
            })
            .collect();
        let want: Vec<&str> = whole.turns().map(|t| t.id.as_str()).collect();
        assert_eq!(sent, want);
        assert_eq!(w.seen_count(), 3);
        assert!(w.poll().unwrap().is_empty());
    }

    #[test]
    fn skip_existing_takes_the_turns_in_without_sending_them() {
        let temp = with_store(BASIC_FIXTURE);
        let mut w = ConversationWatcher::new(convo(&temp), "c1");
        assert_eq!(w.skip_existing().unwrap(), 3);
        assert!(w.poll().unwrap().is_empty());
    }

    #[test]
    fn cursor_reports_no_background_work() {
        let temp = tempfile::TempDir::new().unwrap();
        let w = ConversationWatcher::new(convo(&temp), "c1");
        assert!(!toolpath_convo::ConversationWatcher::reports_background_work(&w));
        assert!(!convo(&temp).reports_background_work());
    }
}
