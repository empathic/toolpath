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
//! only for what may have. What it has is SQLite's rowid. The table is
//! declared `ON CONFLICT REPLACE`, as VS Code declares `ItemTable`, and
//! VS Code writes that table with a plain `INSERT`; we assume Cursor writes
//! `cursorDiskKV` the same way (not verified against Cursor's code). An
//! `INSERT` deletes the old row and inserts a new one under a new rowid, so
//! a rewritten row shows in the key index even at its old size. Were the
//! assumption wrong, the one thing lost is a settled bubble rewritten at
//! exactly its old size: the gap a size-only watcher had.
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
//! 3. The key, stored size and rowid of every bubble row of the composer:
//!    a range over the key index, no bubble body read (`octet_length`
//!    comes from the record header, the rowid from the index). That and
//!    the header row are the parts of a poll that grow with the session,
//!    by one index entry and one header entry per bubble.
//! 4. The body of each bubble that is new, whose size or rowid changed, or
//!    that can still change at the same size and rowid (a writer that
//!    updates in place): a tool bubble not yet `completed` or `error`, and
//!    the last bubble (a streaming answer, its token count).
//! 5. Content blobs a bubble names that are not held yet, and, when the
//!    header changed, model-history blobs not read before. Both are
//!    content-addressed, so one read of each is enough; a blob named that
//!    is not there yet is looked for again on each poll.
//!
//! A poll on a session that did not change costs steps 1–3 plus the
//! bubbles of step 4: a few key lookups and one index range. When
//! something changed, the turns are put together the way a whole read
//! ([`session_to_view`](crate::session_to_view)) puts them together, from what each bubble renders
//! to on its own (its *piece*, kept with a hash of its JSON) and the model
//! history's outline. Only the pieces of the bubbles read again are
//! rendered again (every piece when the composer's workspace or default
//! model changed, the pieces naming a blob that arrived when one did).
//! Placing them (fanned-out calls merged, system text placed, parents
//! chained) walks the pieces by reference, and each turn's fingerprint
//! (its pieces' hashes, or its system text, and its parent) is compared
//! with the one last sent; only a turn whose fingerprint changed is put
//! together and sent: a new turn as a [`WatcherEvent::Turn`], a changed
//! one as a [`WatcherEvent::TurnUpdated`]. A changed poll costs the bodies
//! it read and rendered plus a walk over the bubble ids and hashes; the
//! bubbles are put back in a whole read's order only when the header, the
//! set of rows, or the order of the rows the header does not list
//! changed.
//!
//! # What the watcher keeps
//!
//! Every parsed bubble (once) and its piece, the content blobs the current
//! bubbles name (a blob no longer named is dropped), the outline entry of
//! each model-history blob the header names, the size, rowid and a hash of
//! each bubble row, and a fingerprint per turn sent: about the memory of
//! one whole read and its view. Any bubble can be
//! rewritten, and a turn depends on more than its own bubble (the call
//! fanned out over `<id>-tool-<k>` bubbles, the system text the model
//! history places before it, the parent it chains to), so no turn of a
//! Cursor composer is final while the composer can still be written.
//!
//! # Limits
//!
//! - A bubble other than the last, not an unfinished tool call, that a
//!   writer updates in place (`UPDATE`, keeping its rowid) at exactly its
//!   old size is not seen until its size or rowid changes or the watcher
//!   is [`reset`](ConversationWatcher::reset). We assume Cursor does not
//!   write that way (see above).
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
use crate::provider::{CursorConvo, Outline, Placed, bubble_turn, layout, outline_of};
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
///         _ => {}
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
    /// The session as last assembled.
    session: Option<CursorSession>,
    /// Each bubble's turn before it is placed, by row id: rendered again
    /// only when its bubble, a content blob it names, or the composer's
    /// workspace or default model changes.
    pieces: HashMap<String, Piece>,
    /// The workspace and default model the pieces were rendered with.
    context: Option<(Option<std::path::PathBuf>, Option<String>)>,
    /// Each model-history blob's outline entry, by hash (blobs are
    /// content-addressed: each is read and parsed once, and only its
    /// outline kept), and the history's outline.
    outlines: HashMap<String, Option<Outline>>,
    outline: Vec<Outline>,
    /// Content blobs a bubble names that are not in the store yet.
    missing_content: HashSet<String>,
    /// Whether a model-history blob the header names is not in the store
    /// yet.
    missing_history: bool,
    /// A fingerprint of each turn as last sent (or taken in by
    /// [`ConversationWatcher::skip_existing`]): its pieces' hashes, or its
    /// system text, and its parent.
    sent: HashMap<String, u64>,
}

struct Kept {
    size: i64,
    /// The row's SQLite rowid: a write replaces the row, which takes a new
    /// rowid, so a rewrite at the same size still shows.
    rowid: i64,
    /// The row's text, hashed: what a re-read compares.
    raw_hash: u64,
}

/// A bubble's turn before it is placed, a hash of its JSON, and the
/// content blobs the bubble names.
struct Piece {
    turn: Option<Turn>,
    hash: u64,
    names: Vec<String>,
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
        // Every turn names the session it was read from, as a whole read
        // names it (the composer's id).
        for event in &mut events {
            event.stamp_session_id(&self.composer_id);
        }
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
                state.emit(events);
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

        // The bubbles that may still change at the same size and rowid
        // (a writer that updates a row in place): the last one and
        // unfinished tool calls.
        let volatile: HashSet<&String> = self
            .keys
            .iter()
            .zip(self.session.iter().flat_map(|s| &s.bubbles))
            .filter(|(_, b)| {
                b.tool_former_data
                    .as_ref()
                    .is_some_and(|tf| !tf.is_completed() && !tf.is_error())
            })
            .map(|(id, _)| id)
            .chain(self.last.as_ref())
            .collect();

        let rows = db.bubble_rows(composer)?;
        let order: Vec<String> = rows.iter().map(|(id, ..)| id.clone()).collect();
        let reordered = order != self.row_order;
        // Bubbles read this poll (`None`: a row that does not parse).
        let mut fresh: HashMap<String, Option<Bubble>> = HashMap::new();
        let mut kept: Vec<(String, Kept)> = Vec::new();
        for (id, size, rowid) in rows {
            let known = self.bubbles.get(&id);
            if known.is_some_and(|k| k.size == size && k.rowid == rowid && !volatile.contains(&id))
            {
                continue;
            }
            let Some(raw) = db.read_bubble_raw(composer, &id)? else {
                continue;
            };
            let raw_hash = hash(&raw);
            if known.is_none_or(|k| k.raw_hash != raw_hash) {
                changed = true;
                fresh.insert(id.clone(), parse_bubble(composer, &id, &raw));
            }
            kept.push((
                id,
                Kept {
                    size,
                    rowid,
                    raw_hash,
                },
            ));
        }

        // Everything read: take it in.
        let mut unlisted_before = None;
        if reordered {
            unlisted_before = self
                .session
                .as_ref()
                .map(|s| unlisted(&s.data, &self.row_order));
            changed = true;
            let present: HashSet<&String> = order.iter().collect();
            self.bubbles.retain(|id, _| present.contains(id));
            self.row_order = order;
        }
        self.bubbles.extend(kept);
        let session = self.session.get_or_insert_with(CursorSession::default);
        let rewritten = data.is_some();
        if let Some(data) = data {
            session.data = data;
        }
        session.head = self.head.clone();

        // Place the bubbles: in place when only bodies changed, else in a
        // whole read's order again. A rewrite moves its row to the end of
        // the row order, which matters only for the rows the header does
        // not list (a whole read places them by creation time, then row
        // order).
        let in_place = changed
            && !rewritten
            && self.keys.len() == self.row_order.len()
            && {
                let placed: HashSet<&String> = self.keys.iter().collect();
                fresh
                    .iter()
                    .all(|(id, b)| b.is_some() && placed.contains(id))
            }
            && unlisted_before
                .is_none_or(|before| unlisted(&session.data, &self.row_order) == before);
        if in_place {
            for (key, slot) in self.keys.iter().zip(session.bubbles.iter_mut()) {
                if let Some(Some(b)) = fresh.get(key) {
                    *slot = b.clone();
                }
            }
        } else if changed {
            let mut pool: HashMap<String, Bubble> = std::mem::take(&mut self.keys)
                .into_iter()
                .zip(std::mem::take(&mut session.bubbles))
                .collect();
            for (id, bubble) in &fresh {
                match bubble {
                    Some(b) => pool.insert(id.clone(), b.clone()),
                    None => pool.remove(id),
                };
            }
            let (keys, bubbles) = ordered(&session.data, pool, &self.row_order)
                .into_iter()
                .unzip::<_, _, Vec<_>, Vec<_>>();
            self.last = keys.last().cloned();
            self.keys = keys;
            session.bubbles = bubbles;
            let present: HashSet<&String> = self.keys.iter().collect();
            self.pieces.retain(|id, _| present.contains(id));
        }

        // Render the pieces that changed: every one when the workspace or
        // default model did, else the fresh bubbles'.
        let context = (
            session.workspace_path(),
            session.data.default_model().map(str::to_string),
        );
        let all = self.context.as_ref() != Some(&context);
        self.context = Some(context);
        let stale: HashSet<String> = if all {
            self.keys.iter().cloned().collect()
        } else {
            fresh
                .into_iter()
                .filter_map(|(id, b)| b.map(|_| id))
                .collect()
        };
        // A piece names its blobs before it is rendered: they are read
        // first.
        let mut names: HashMap<&String, Vec<String>> = HashMap::new();
        for (key, bubble) in self.keys.iter().zip(&session.bubbles) {
            if stale.contains(key) {
                names.insert(key, content_names(bubble));
            }
        }
        let renamed = !names.is_empty() || (changed && !in_place);
        let mut arrived: HashSet<String> = HashSet::new();
        if renamed {
            // Only the blobs the bubbles name now are kept: a bubble
            // rewritten or deleted lets go of the file contents it named.
            let mut named: HashSet<&str> = HashSet::new();
            for key in &self.keys {
                let list = match names.get(key) {
                    Some(list) => list,
                    None => match self.pieces.get(key) {
                        Some(piece) => &piece.names,
                        None => continue,
                    },
                };
                named.extend(list.iter().map(String::as_str));
            }
            session
                .content_blobs
                .retain(|hash, _| named.contains(hash.as_str()));
            self.missing_content = named
                .into_iter()
                .filter(|hash| !session.content_blobs.contains_key(*hash))
                .map(str::to_string)
                .collect();
        }
        for hash in std::mem::take(&mut self.missing_content) {
            match db.read_content_blob(&hash)? {
                Some(body) => {
                    session.content_blobs.insert(hash.clone(), body);
                    arrived.insert(hash);
                }
                None => {
                    self.missing_content.insert(hash);
                }
            }
        }
        changed |= !arrived.is_empty();
        let keys = &self.keys;
        let pieces = &mut self.pieces;
        for (key, bubble) in keys.iter().zip(&session.bubbles) {
            let render = match names.remove(key) {
                Some(list) => Some(list),
                None => pieces
                    .get(key)
                    .filter(|p| p.names.iter().any(|h| arrived.contains(h)))
                    .map(|p| p.names.clone()),
            };
            let Some(names) = render else {
                continue;
            };
            let turn = bubble_turn(session, bubble);
            let hash = turn.as_ref().map_or(0, hash_json);
            pieces.insert(key.clone(), Piece { turn, hash, names });
        }

        // The model history, when the header changed or a blob it names was
        // missing.
        if rewritten || self.missing_history {
            let hashes = session.data.model_history_hashes();
            let wanted: HashSet<&String> = hashes.iter().collect();
            self.outlines.retain(|hash, _| wanted.contains(hash));
            self.missing_history = false;
            for hash in &hashes {
                if self.outlines.contains_key(hash) {
                    continue;
                }
                match db.read_agent_blob(hash)? {
                    Some(body) => {
                        self.outlines.insert(hash.clone(), outline_of(&body));
                    }
                    None => self.missing_history = true,
                }
            }
            let outline: Vec<Outline> = hashes
                .iter()
                .filter_map(|h| self.outlines.get(h).cloned().flatten())
                .collect();
            if outline != self.outline {
                changed = true;
                self.outline = outline;
            }
        }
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

    /// Place the pieces and send the turns that changed: a turn not sent
    /// before, or one whose fingerprint differs from what was. Only those
    /// are put together. Without `events`, only take them in.
    fn emit(&mut self, mut events: Option<&mut Vec<WatcherEvent>>) {
        let mut turns: Vec<&Turn> = Vec::with_capacity(self.keys.len());
        let mut hashes: Vec<u64> = Vec::with_capacity(self.keys.len());
        for key in &self.keys {
            if let Some(piece) = self.pieces.get(key)
                && let Some(turn) = &piece.turn
            {
                turns.push(turn);
                hashes.push(piece.hash);
            }
        }
        let placed = layout(&turns, &self.outline);
        let mut present: HashSet<String> = HashSet::with_capacity(placed.len());
        let mut parent: Option<String> = None;
        for slot in &placed {
            let id = slot.id(&turns).into_owned();
            let mut h = DefaultHasher::new();
            match slot {
                Placed::Bubbles(ix) => ix.iter().for_each(|&i| hashes[i].hash(&mut h)),
                Placed::System {
                    text, timestamp, ..
                } => (text, timestamp).hash(&mut h),
            }
            parent.hash(&mut h);
            let fingerprint = h.finish();
            let before = self.sent.insert(id.clone(), fingerprint);
            if let Some(events) = events.as_deref_mut()
                && before != Some(fingerprint)
            {
                let mut turn = slot.render(&turns);
                turn.parent_id = parent.clone();
                events.push(match before {
                    None => WatcherEvent::Turn(Box::new(turn)),
                    Some(_) => WatcherEvent::TurnUpdated(Box::new(turn)),
                });
            }
            present.insert(id.clone());
            parent = Some(id);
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

/// The rows the header does not list, in row order: the only bubbles
/// whose place the row order decides.
fn unlisted(data: &crate::types::ComposerData, row_order: &[String]) -> Vec<String> {
    let listed: HashSet<&str> = data
        .full_conversation_headers_only
        .iter()
        .map(|h| h.bubble_id.as_str())
        .collect();
    row_order
        .iter()
        .filter(|id| !listed.contains(id.as_str()))
        .cloned()
        .collect()
}

/// The content blobs a bubble's tool result names (an edit's before and
/// after).
fn content_names(bubble: &Bubble) -> Vec<String> {
    let Some(result) = bubble
        .tool_former_data
        .as_ref()
        .and_then(|tf| tf.parse_result().ok().flatten())
    else {
        return Vec::new();
    };
    ["beforeContentId", "afterContentId"]
        .into_iter()
        .filter_map(|field| {
            result
                .get(field)
                .and_then(|v| v.as_str())
                .and_then(|raw| raw.strip_prefix(CONTENT_PREFIX))
                .map(str::to_string)
        })
        .collect()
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
