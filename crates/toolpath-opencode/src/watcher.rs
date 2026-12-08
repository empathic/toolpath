//! Polling watcher for one opencode session.
//!
//! opencode keeps a session in SQLite. Current releases write
//! `session_v2` / `session_message` / `session_part` (see the crate's
//! `v2` module); older ones wrote `session` / `message` / `part`. A
//! session is watched as a whole read takes it: from the schema that holds
//! it, or, for a session both hold (a migrated store), from the older
//! tables and then from the current schema's rows after opencode's copy
//! (a watcher that saw the session before the copy keeps what it sent).
//! In both, every message and part row carries
//! a `time_updated` stamp (milliseconds, set on insert and on every update)
//! and parts are updated in place while a message streams: a tool part
//! goes `pending` → `running` → `completed` in one row.
//!
//! Each [`ConversationWatcher::poll`], in one read transaction:
//!
//! 1. Asks for the stamps of the session's message and part rows written
//!    at or after the newest stamp seen, less a [`LOOKBACK_MS`] margin for
//!    a write committed after a later-stamped one. These queries select no
//!    `data`. A row read before at the same stamp is skipped, except at the
//!    newest stamp seen, which is read again every poll: a second write in
//!    the same millisecond keeps the stamp.
//! 2. Asks for every message id of the session and how many part rows each
//!    has (no `data` either): a message gone, or one whose parts were
//!    deleted (a revert), shows there and nowhere else.
//! 3. Reloads each message a changed row belongs to and renders it through
//!    the same per-message code a whole read runs.
//! 4. Renders again any message whose rendering depends on what changed: a
//!    background launch whose end has now been written, an assistant turn
//!    whose snapshot diff starts from a snapshot an earlier message changed
//!    (older schema), the item a turn chains to (current schema).
//! 5. Emits [`WatcherEvent::Turn`] for a turn seen for the first time,
//!    [`WatcherEvent::TurnUpdated`] for one whose rendering changed,
//!    [`WatcherEvent::TurnRemoved`] for one whose message is gone, and
//!    [`WatcherEvent::Progress`] for each non-turn item (`kind` is its
//!    event type) the first time it appears.
//!
//! A consumer that keeps the turns it is sent holds the turns a whole read
//! of the same database gives. A poll that fails keeps nothing it read:
//! the next one starts from where the last good one ended.
//!
//! # Cost
//!
//! No column indexes `time_updated`, so SQLite answers step 1 by walking
//! the session's rows through the `session_id` indexes, filtering on the
//! stamp; step 2 walks the session's messages, counting parts through the
//! part table's message index. Neither decodes JSON. Step 3 parses only
//! the messages that changed. Between polls the watcher keeps a small
//! record per message (its order, part count, background launches and
//! ends, what it was rendered with, and a hash of what it last emitted),
//! not the turns: the database holds them.

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{Hash, Hasher};

use toolpath_convo::{BackgroundFinish, ConversationEvent, Turn, WatcherEvent};

use crate::error::{ConvoError, Result};
use crate::provider::{
    OpencodeConvo, background_ends, background_launch, last_snapshot, open_snapshot_repo,
    render_message,
};
use crate::reader::DbReader;
use crate::types::{Message, MessageData, PartData, Session};
use crate::v2;

/// How far before the newest stamp seen each poll looks again, in
/// milliseconds: a write stamped earlier but committed after a later one
/// is still found.
pub const LOOKBACK_MS: i64 = 5_000;

/// Where a message sits in an older-schema session: opencode's own order,
/// `(time_created, id)`.
type Key = (i64, String);

/// What the watcher keeps of one older-schema message between polls.
#[derive(Debug, Default, Clone)]
struct Known {
    /// Whether it is an assistant message (only those chain snapshots).
    assistant: bool,
    /// How many part rows it had when last read.
    parts: i64,
    /// The last snapshot its parts name.
    last_snapshot: Option<String>,
    /// The task ids its background launches run, in call order.
    launches: Vec<String>,
    /// The background ends it records.
    ends: Vec<(String, BackgroundFinish)>,
    /// What it was last rendered from, beyond its own rows.
    context: Context,
    /// Hash of the turn last emitted for it; `None` if it renders no turn.
    rendered: Option<u64>,
    /// The id of the turn last emitted for it.
    turn_id: Option<String>,
    /// Whether its turn has been emitted (or skipped by `skip_existing`).
    emitted: bool,
}

/// What a message's rendering takes from the rest of the session.
#[derive(Debug, Default, Clone, PartialEq)]
struct Context {
    /// The snapshot the previous assistant turn ended on; only read when
    /// the message has snapshots of its own and a snapshot repo exists.
    prev_snapshot: Option<String>,
    /// The end of each of its background launches, once written.
    finishes: Vec<Option<BackgroundFinish>>,
}

/// The read position shared by both schemas: what a failed poll restores.
#[derive(Debug, Default, Clone)]
struct Cursor {
    /// The newest `time_updated` read.
    watermark: Option<i64>,
    /// Rows read within the look-back window: row key → stamp.
    recent: HashMap<String, i64>,
}

impl Cursor {
    /// The rows of `stamps` (`(row, message, stamp)`) not read yet: new,
    /// written again, or at the newest stamp seen (a write in the same
    /// millisecond as the last keeps its stamp).
    fn unread(&self, stamps: Vec<(String, String, i64)>) -> Vec<(String, String, i64)> {
        stamps
            .into_iter()
            .filter(|(row, _, at)| {
                self.watermark.is_none_or(|w| *at >= w) || self.recent.get(row) != Some(at)
            })
            .collect()
    }

    /// Note `stamps` read.
    fn read(&mut self, stamps: &[(String, String, i64)]) {
        for (row, _, at) in stamps {
            self.watermark = Some(self.watermark.map_or(*at, |w| w.max(*at)));
            self.recent.insert(row.clone(), *at);
        }
        if let Some(w) = self.watermark {
            self.recent.retain(|_, t| *t >= w - LOOKBACK_MS);
        }
    }

    fn since(&self) -> i64 {
        self.watermark.map_or(i64::MIN, |w| w - LOOKBACK_MS)
    }
}

/// An older-schema session being watched.
#[derive(Clone)]
struct Live {
    session: Session,
    repo_path: Option<std::path::PathBuf>,
    cursor: Cursor,
    messages: BTreeMap<Key, Known>,
    events: HashSet<String>,
}

/// A current-schema session being watched.
#[derive(Clone)]
struct LiveV2 {
    session: v2::SessionV2,
    repo_path: Option<std::path::PathBuf>,
    /// The older tables' record of a migrated session, read as a whole
    /// read takes it; the rows opencode copied from it are not rendered
    /// here.
    legacy: Option<Box<Live>>,
    cursor: Cursor,
    /// By message id.
    messages: HashMap<String, KnownV2>,
    events: HashSet<String>,
}

/// What the watcher keeps of one current-schema message between polls.
#[derive(Debug, Default, Clone)]
struct KnownV2 {
    seq: i64,
    parts: i64,
    /// `(call, work)` of its background launches.
    launches: Vec<(String, String)>,
    ends: Vec<(String, BackgroundFinish)>,
    /// The snapshots it names.
    snapshots: Vec<String>,
    /// What it was last rendered with.
    context: Option<ContextV2>,
    /// Hash of the turn last emitted; `None` for an event (or not yet).
    rendered: Option<u64>,
    is_turn: bool,
    emitted: bool,
}

/// What a current-schema message's rendering takes from the rest of the
/// session.
#[derive(Debug, Clone, PartialEq)]
struct ContextV2 {
    /// The item it chains to.
    parent: Option<String>,
    /// The finishes of its launches.
    finishes: Vec<Option<BackgroundFinish>>,
    /// The snapshot the assistant message before it ended on; only read
    /// when it has snapshots of its own and a snapshot repo exists.
    prev_snapshot: Option<String>,
}

enum Backend {
    V1(Box<Live>),
    V2(Box<LiveV2>),
}

/// Watches one opencode session for new, changed and removed turns.
///
/// ```rust,no_run
/// use toolpath_opencode::{OpencodeConvo, watcher::ConversationWatcher};
///
/// let mut watcher = ConversationWatcher::new(OpencodeConvo::new(), "ses_abc".into());
/// for event in watcher.poll().unwrap() {
///     println!("{event:?}");
/// }
/// ```
pub struct ConversationWatcher {
    manager: OpencodeConvo,
    session_id: String,
    live: Option<Backend>,
}

impl std::fmt::Debug for ConversationWatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConversationWatcher")
            .field("session_id", &self.session_id)
            .field("seen", &self.seen_count())
            .finish()
    }
}

impl ConversationWatcher {
    pub fn new(manager: OpencodeConvo, session_id: String) -> Self {
        Self {
            manager,
            session_id,
            live: None,
        }
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Turns emitted (or skipped) so far, and not removed since.
    pub fn seen_count(&self) -> usize {
        match &self.live {
            None => 0,
            Some(Backend::V1(l)) => l
                .messages
                .values()
                .filter(|k| k.emitted && k.rendered.is_some())
                .count(),
            Some(Backend::V2(l)) => {
                l.messages
                    .values()
                    .filter(|k| k.emitted && k.is_turn)
                    .count()
                    + l.legacy.as_ref().map_or(0, |old| old.seen_count())
            }
        }
    }

    /// Forget everything: the next poll returns the whole session again.
    pub fn reset(&mut self) {
        self.live = None;
    }

    /// Poll for what changed since the last poll. The first poll returns
    /// every turn already written.
    pub fn poll(&mut self) -> Result<Vec<WatcherEvent>> {
        let mut events = Vec::new();
        self.read(Some(&mut events))?;
        Ok(events)
    }

    /// Take in everything already written without returning it: the next
    /// poll returns only what changes from here, including changes to
    /// turns written before now (a late tool result, a background end),
    /// as [`WatcherEvent::TurnUpdated`]. Returns how many turns it took.
    pub fn skip_existing(&mut self) -> Result<usize> {
        self.read(None)?;
        Ok(self.seen_count())
    }

    fn read(&mut self, events: Option<&mut Vec<WatcherEvent>>) -> Result<()> {
        let db = match self.manager.io().db_path().and_then(DbReader::open) {
            Ok(db) => db,
            Err(ConvoError::DatabaseNotFound(_)) => return Ok(()),
            Err(e) => return Err(e),
        };
        let manager = &self.manager;
        let id = self.session_id.as_str();
        let live = &mut self.live;
        db.snapshot(|db| {
            if live.is_none() {
                let legacy = if v2::has_table(db.conn(), "session")?
                    && let Some(session) = db.get_session(id)?
                {
                    Some(Live::new(session, manager))
                } else {
                    None
                };
                *live = match (v2::get_session(db.conn(), id)?, legacy) {
                    (Some(session), legacy) => Some(Backend::V2(Box::new(LiveV2::new(
                        session,
                        legacy.map(Box::new),
                        manager,
                    )))),
                    (None, Some(old)) => Some(Backend::V1(Box::new(old))),
                    (None, None) => None,
                };
            }
            // Read into a copy, kept only when the whole poll succeeds.
            match live.as_mut() {
                None => Ok(()),
                Some(Backend::V1(l)) => {
                    let mut next = (**l).clone();
                    let mut out = Vec::new();
                    next.read(db, id, Some(&mut out))?;
                    // Nothing new in the older tables: opencode may have been
                    // upgraded and copied the session into the current
                    // schema, where it now writes. What the older tables
                    // gave stays; what it writes after the copy follows.
                    if out.is_empty()
                        && let Some(session) = v2::get_session(db.conn(), id)?
                    {
                        let mut now = LiveV2::new(session, Some(Box::new(next)), manager);
                        now.read(db, id, events.is_some().then_some(&mut out))?;
                        *live = Some(Backend::V2(Box::new(now)));
                    } else {
                        **l = next;
                    }
                    if let Some(events) = events {
                        events.extend(out);
                    }
                    Ok(())
                }
                Some(Backend::V2(l)) => {
                    let mut next = (**l).clone();
                    let mut out = Vec::new();
                    next.read(db, id, events.is_some().then_some(&mut out))?;
                    **l = next;
                    if let Some(events) = events {
                        events.extend(out);
                    }
                    Ok(())
                }
            }
        })
    }
}

impl Live {
    fn new(session: Session, manager: &OpencodeConvo) -> Self {
        let repo_path = open_snapshot_repo(&session, manager.resolver())
            .and_then(|r| r.path().to_path_buf().into());
        Self {
            session,
            repo_path,
            cursor: Cursor::default(),
            messages: BTreeMap::new(),
            events: HashSet::new(),
        }
    }

    fn seen_count(&self) -> usize {
        self.messages
            .values()
            .filter(|k| k.emitted && k.rendered.is_some())
            .count()
    }

    /// The ids of the messages read.
    fn ids(&self) -> HashSet<String> {
        self.messages.keys().map(|(_, id)| id.clone()).collect()
    }

    /// What rows written after these start from, as a whole read takes
    /// it: the last turn, and the last snapshot an assistant turn ended
    /// on.
    fn start(&self) -> v2::Start {
        v2::Start {
            parent: self.messages.values().rev().find_map(|k| k.turn_id.clone()),
            prev_snapshot: self
                .messages
                .values()
                .rev()
                .find_map(|k| k.last_snapshot.clone()),
        }
    }

    fn read(
        &mut self,
        db: &DbReader,
        session_id: &str,
        mut events: Option<&mut Vec<WatcherEvent>>,
    ) -> Result<()> {
        let repo = self
            .repo_path
            .as_ref()
            .and_then(|p| git2::Repository::open(p).ok());
        let since = self.cursor.since();
        let mut stamps: Vec<(String, String, i64)> = Vec::new();
        for (id, _, updated) in db.message_stamps_since(session_id, since)? {
            stamps.push((format!("m:{id}"), id, updated));
        }
        for (id, message, updated) in db.part_stamps_since(session_id, since)? {
            stamps.push((format!("p:{id}"), message, updated));
        }
        let stamps = self.cursor.unread(stamps);
        let mut changed: HashSet<String> = stamps.iter().map(|(_, m, _)| m.clone()).collect();

        // Deletions: a message gone, or parts gone from one.
        let shape: HashMap<String, i64> = db.message_shape(session_id)?.into_iter().collect();
        let gone: Vec<Key> = self
            .messages
            .keys()
            .filter(|(_, id)| !shape.contains_key(id))
            .cloned()
            .collect();
        for (key, known) in &self.messages {
            if shape.get(&key.1).is_some_and(|&n| n != known.parts) {
                changed.insert(key.1.clone());
            }
        }
        // A message not read yet, whatever its stamp (one committed late
        // with a stamp before the look-back).
        let known_ids: HashSet<&str> = self.messages.keys().map(|(_, id)| id.as_str()).collect();
        let unknown: Vec<String> = shape
            .keys()
            .filter(|id| !known_ids.contains(id.as_str()))
            .cloned()
            .collect();
        changed.extend(unknown);
        for key in gone {
            let known = self.messages.remove(&key).expect("listed");
            if known.emitted
                && let (Some(id), Some(events)) = (known.turn_id, events.as_deref_mut())
            {
                events.push(WatcherEvent::TurnRemoved(id));
            }
        }

        // Read what changed into the record of each message.
        let mut loaded: HashMap<String, Message> = HashMap::new();
        let mut unseen: HashSet<String> = HashSet::new();
        for id in &changed {
            let Some(mut msg) = db.get_message(id)? else {
                // A part whose message row is not visible yet: read it
                // again next poll.
                unseen.insert(id.clone());
                continue;
            };
            msg.parts = db.list_parts_for_message(id)?;
            // A message whose `time_created` changed moves, keeping its
            // record.
            let old_key = self.messages.keys().find(|(_, k)| k == id).cloned();
            let record = old_key
                .and_then(|k| self.messages.remove(&k))
                .unwrap_or_default();
            let key = (msg.time_created, msg.id.clone());
            let known = self.messages.entry(key).or_insert(record);
            known.assistant = matches!(msg.data, MessageData::Assistant(_));
            known.parts = msg.parts.len() as i64;
            known.last_snapshot = if known.assistant {
                last_snapshot(&msg.parts)
            } else {
                None
            };
            known.launches = msg
                .parts
                .iter()
                .filter_map(|p| match &p.data {
                    PartData::Tool(tp) => background_launch(tp).map(|w| w.id),
                    _ => None,
                })
                .collect();
            known.ends = background_ends(&msg);
            loaded.insert(msg.id.clone(), msg);
        }
        let read: Vec<(String, String, i64)> = stamps
            .into_iter()
            .filter(|(_, m, _)| !unseen.contains(m))
            .collect();
        self.cursor.read(&read);

        // Render, in session order, what changed and what depends on it:
        // a message whose context (an earlier snapshot, a later end) is
        // not what it was last rendered with.
        let keys: Vec<Key> = self.messages.keys().cloned().collect();
        let mut prev_snapshot: Option<String> = None;
        for (i, key) in keys.iter().enumerate() {
            let known = &self.messages[key];
            let context = Context {
                prev_snapshot: if repo.is_some() && known.last_snapshot.is_some() {
                    prev_snapshot.clone()
                } else {
                    None
                },
                finishes: known
                    .launches
                    .iter()
                    .map(|task| {
                        keys[i + 1..].iter().find_map(|later| {
                            self.messages[later]
                                .ends
                                .iter()
                                .find(|(id, _)| id == task)
                                .map(|(_, f)| f.clone())
                        })
                    })
                    .collect(),
            };
            let carried = known.last_snapshot.clone();
            if loaded.contains_key(&key.1) || context != known.context {
                let msg = match loaded.remove(&key.1) {
                    Some(msg) => msg,
                    None => {
                        let Some(mut msg) = db.get_message(&key.1)? else {
                            continue;
                        };
                        msg.parts = db.list_parts_for_message(&key.1)?;
                        msg
                    }
                };
                self.render(repo.as_ref(), key, &msg, context, events.as_deref_mut());
            }
            if carried.is_some() {
                prev_snapshot = carried;
            }
        }
        Ok(())
    }

    /// Render one message with `context`, and emit what changed.
    fn render(
        &mut self,
        repo: Option<&git2::Repository>,
        key: &Key,
        msg: &Message,
        context: Context,
        events: Option<&mut Vec<WatcherEvent>>,
    ) {
        let (turn, items) = render_message(&self.session, repo, context.prev_snapshot.clone(), msg);
        let turn = turn.map(|mut turn| {
            finish(&mut turn, &context.finishes);
            turn
        });
        let known = self.messages.get_mut(key).expect("known");
        known.context = context;
        let hash = turn.as_ref().map(hash_turn);
        let first = !known.emitted;
        let changed = known.rendered != hash;
        known.emitted = true;
        known.rendered = hash;
        let before = known.turn_id.take();
        known.turn_id = turn.as_ref().map(|t| t.id.clone());
        let removed = before
            .clone()
            .filter(|old| turn.as_ref().is_none_or(|t| t.id != *old));
        let new_turn = first || before != known.turn_id;
        let mut fresh: Vec<ConversationEvent> = Vec::new();
        for item in items {
            if self.events.insert(item.id.clone()) {
                fresh.push(item);
            }
        }
        let Some(events) = events else {
            return;
        };
        if let Some(id) = removed {
            // The message no longer renders the turn it did (its parts
            // reverted away).
            events.push(WatcherEvent::TurnRemoved(id));
        }
        if let Some(turn) = turn {
            if new_turn {
                events.push(WatcherEvent::Turn(Box::new(turn)));
            } else if changed {
                events.push(WatcherEvent::TurnUpdated(Box::new(turn)));
            }
        }
        events.extend(fresh.into_iter().map(progress));
    }
}

impl LiveV2 {
    fn new(session: v2::SessionV2, legacy: Option<Box<Live>>, manager: &OpencodeConvo) -> Self {
        let repo_path = v2::open_snapshot_repo(&session, manager.resolver())
            .and_then(|r| r.path().to_path_buf().into());
        Self {
            session,
            repo_path,
            events: legacy
                .as_ref()
                .map(|old| old.events.clone())
                .unwrap_or_default(),
            legacy,
            cursor: Cursor::default(),
            messages: HashMap::new(),
        }
    }

    fn read(
        &mut self,
        db: &DbReader,
        session_id: &str,
        mut events: Option<&mut Vec<WatcherEvent>>,
    ) -> Result<()> {
        // A migrated session: the older tables first, as a whole read
        // takes them.
        let (start, legacy_ids) = match self.legacy.as_mut() {
            Some(old) => {
                old.read(db, session_id, events.as_deref_mut())?;
                (old.start(), old.ids())
            }
            None => (v2::Start::default(), HashSet::new()),
        };
        let repo = self
            .repo_path
            .as_ref()
            .and_then(|p| git2::Repository::open(p).ok());
        let conn = db.conn();
        let mut shape = v2::shape(conn, session_id)?;
        // The rows opencode copied from the older tables are theirs.
        let copied = v2::copied(shape.iter().map(|(id, _, _)| id.as_str()), &legacy_ids);
        shape.retain(|(id, _, _)| !copied.contains(id));
        let stamps: Vec<(String, String, i64)> = self
            .cursor
            .unread(v2::stamps_since(conn, session_id, self.cursor.since())?)
            .into_iter()
            .filter(|(_, m, _)| !copied.contains(m))
            .collect();
        let mut changed: HashSet<String> = stamps.iter().map(|(_, m, _)| m.clone()).collect();

        // Every message, in order, with its part count: a deletion shows
        // here.
        let present: HashSet<&str> = shape.iter().map(|(id, _, _)| id.as_str()).collect();
        let mut gone: Vec<String> = self
            .messages
            .keys()
            .filter(|id| !present.contains(id.as_str()))
            .cloned()
            .collect();
        gone.sort_by_key(|id| self.messages[id].seq);
        for id in gone {
            let known = self.messages.remove(&id).expect("listed");
            if known.emitted
                && known.is_turn
                && let Some(events) = events.as_deref_mut()
            {
                events.push(WatcherEvent::TurnRemoved(id));
            }
        }
        for (id, seq, parts) in &shape {
            match self.messages.get(id) {
                Some(k) if k.parts == *parts && k.seq == *seq => {}
                _ => {
                    changed.insert(id.clone());
                }
            }
        }

        let mut loaded: HashMap<String, v2::Row> = HashMap::new();
        for id in &changed {
            let Some(row) = v2::message(conn, id)? else {
                continue;
            };
            let known = self.messages.entry(id.clone()).or_default();
            known.seq = row.seq;
            known.parts = row.parts.len() as i64;
            known.launches = v2::launches(&row);
            known.ends = v2::ends(&row);
            known.snapshots = v2::snapshots(&row);
            loaded.insert(id.clone(), row);
        }
        self.cursor.read(&stamps);

        let order: Vec<&String> = shape
            .iter()
            .map(|(id, _, _)| id)
            .filter(|id| self.messages.contains_key(*id))
            .collect();
        let finishes = v2::finishes_of(order.iter().map(|id| {
            let k = &self.messages[*id];
            (k.launches.as_slice(), k.ends.as_slice())
        }));
        let v2::Start {
            mut parent,
            mut prev_snapshot,
        } = start;
        for id in order {
            let known = &self.messages[id];
            let context = ContextV2 {
                parent: parent.clone(),
                finishes: known
                    .launches
                    .iter()
                    .map(|(call, _)| finishes.get(call).cloned())
                    .collect::<Vec<_>>(),
                prev_snapshot: if repo.is_some() && !known.snapshots.is_empty() {
                    prev_snapshot.clone()
                } else {
                    None
                },
            };
            parent = Some(id.clone());
            if let Some(last) = known.snapshots.last() {
                prev_snapshot = Some(last.clone());
            }
            if !loaded.contains_key(id) && known.context.as_ref() == Some(&context) {
                continue;
            }
            let row = match loaded.remove(id) {
                Some(row) => row,
                None => match v2::message(conn, id)? {
                    Some(row) => row,
                    None => continue,
                },
            };
            let rendered = v2::render(
                &self.session,
                &row,
                context.parent.clone(),
                &finishes,
                repo.as_ref(),
                context.prev_snapshot.clone(),
            );
            let known = self.messages.get_mut(id).expect("known");
            known.context = Some(context);
            let first = !known.emitted;
            known.emitted = true;
            match rendered {
                v2::Rendered::Turn(turn) => {
                    known.is_turn = true;
                    let hash = hash_turn(&turn);
                    let changed = known.rendered != Some(hash);
                    known.rendered = Some(hash);
                    if let Some(events) = events.as_deref_mut() {
                        if first {
                            events.push(WatcherEvent::Turn(turn));
                        } else if changed {
                            events.push(WatcherEvent::TurnUpdated(turn));
                        }
                    }
                }
                v2::Rendered::Event(event) => {
                    known.is_turn = false;
                    if self.events.insert(event.id.clone())
                        && let Some(events) = events.as_deref_mut()
                    {
                        events.push(progress(event));
                    }
                }
            }
        }
        Ok(())
    }
}

/// Fill in the ends of `turn`'s background launches, in call order.
fn finish(turn: &mut Turn, finishes: &[Option<BackgroundFinish>]) {
    let works = turn
        .tool_uses
        .iter_mut()
        .filter_map(|call| call.background.as_mut());
    for (work, finish) in works.zip(finishes) {
        work.finished = finish.clone();
    }
}

fn hash_turn(turn: &Turn) -> u64 {
    let mut h = DefaultHasher::new();
    serde_json::to_vec(turn).unwrap_or_default().hash(&mut h);
    h.finish()
}

fn progress(event: ConversationEvent) -> WatcherEvent {
    WatcherEvent::Progress {
        kind: event.event_type.clone(),
        data: serde_json::json!({
            "id": event.id,
            "timestamp": event.timestamp,
            "opencode": {
                "parent_id": event.parent_id,
                "data": event.data,
            },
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

    /// See [`toolpath_convo::ConversationProvider::reports_background_work`]
    /// for [`OpencodeConvo`]: background runs, launched and ended, arrive
    /// as `TurnUpdated` on the turn that launched them.
    fn reports_background_work(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PathResolver;
    use rusqlite::Connection;
    use tempfile::TempDir;

    fn store() -> (TempDir, Connection, OpencodeConvo) {
        let temp = TempDir::new().unwrap();
        let data = temp.path().join("opencode");
        std::fs::create_dir_all(&data).unwrap();
        let conn = Connection::open(data.join("opencode.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE session (id text PRIMARY KEY, project_id text NOT NULL, parent_id text,
               slug text NOT NULL, directory text NOT NULL, title text NOT NULL, version text NOT NULL,
               share_url text, summary_additions integer, summary_deletions integer,
               summary_files integer, time_created integer NOT NULL, time_updated integer NOT NULL,
               time_compacting integer, time_archived integer, workspace_id text);
             CREATE TABLE message (id text PRIMARY KEY, session_id text NOT NULL,
               time_created integer NOT NULL, time_updated integer NOT NULL, data text NOT NULL);
             CREATE TABLE part (id text PRIMARY KEY, message_id text NOT NULL,
               session_id text NOT NULL, time_created integer NOT NULL,
               time_updated integer NOT NULL, data text NOT NULL);
             INSERT INTO session (id, project_id, slug, directory, title, version, time_created, time_updated)
               VALUES ('s1','p','slug','/p','t','1.0.0',1,1);",
        )
        .unwrap();
        let mgr = OpencodeConvo::with_resolver(
            PathResolver::new()
                .with_home(temp.path())
                .with_data_dir(&data),
        );
        (temp, conn, mgr)
    }

    fn user(conn: &Connection, id: &str, at: i64, text: &str) {
        conn.execute(
            "INSERT INTO message VALUES (?1,'s1',?2,?2,'{\"role\":\"user\",\"time\":{\"created\":0},\"agent\":\"a\",\"model\":{\"providerID\":\"p\",\"modelID\":\"m\"}}')",
            rusqlite::params![id, at],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES (?1,?2,'s1',?3,?3,?4)",
            rusqlite::params![
                format!("p{id}"),
                id,
                at,
                serde_json::json!({"type":"text","text":text}).to_string()
            ],
        )
        .unwrap();
    }

    #[test]
    fn nothing_to_watch_is_no_events() {
        let temp = TempDir::new().unwrap();
        let mgr = OpencodeConvo::with_resolver(
            PathResolver::new()
                .with_home(temp.path())
                .with_data_dir(temp.path().join("none")),
        );
        let mut w = ConversationWatcher::new(mgr, "s1".into());
        assert!(w.poll().unwrap().is_empty());
        let (_t, _conn, mgr) = store();
        let mut w = ConversationWatcher::new(mgr, "missing".into());
        assert!(w.poll().unwrap().is_empty());
        assert_eq!(w.seen_count(), 0);
    }

    #[test]
    fn a_poll_returns_what_is_new_and_reset_returns_everything_again() {
        let (_t, conn, mgr) = store();
        user(&conn, "m1", 10, "hi");
        let mut w = ConversationWatcher::new(mgr, "s1".into());
        let first = w.poll().unwrap();
        assert!(matches!(first.as_slice(), [WatcherEvent::Turn(t)] if t.text == "hi"));
        let idle = w.poll().unwrap();
        assert!(idle.is_empty(), "{idle:?}");
        user(&conn, "m2", 20, "again");
        let second = w.poll().unwrap();
        assert!(matches!(second.as_slice(), [WatcherEvent::Turn(t)] if t.id == "m2"));
        assert_eq!(w.seen_count(), 2);
        // A row rewritten with the same content is no news.
        conn.execute("UPDATE part SET time_updated = 21 WHERE id = 'pm2'", [])
            .unwrap();
        assert!(w.poll().unwrap().is_empty());
        w.reset();
        assert_eq!(w.poll().unwrap().len(), 2);
    }

    #[test]
    fn skip_existing_takes_in_the_turns_and_reports_only_their_changes() {
        let (_t, conn, mgr) = store();
        user(&conn, "m1", 10, "hi");
        let mut w = ConversationWatcher::new(mgr, "s1".into());
        assert_eq!(w.skip_existing().unwrap(), 1);
        assert!(w.poll().unwrap().is_empty());
        conn.execute(
            "UPDATE part SET time_updated = 11, data = '{\"type\":\"text\",\"text\":\"hi there\"}' WHERE id = 'pm1'",
            [],
        )
        .unwrap();
        let events = w.poll().unwrap();
        assert!(
            matches!(events.as_slice(), [WatcherEvent::TurnUpdated(t)] if t.text == "hi there")
        );
        assert!(toolpath_convo::ConversationWatcher::reports_background_work(&w));
        assert_eq!(toolpath_convo::ConversationWatcher::seen_count(&w), 1);
    }
}
