//! A watcher's events, applied by a consumer that replaces its copies by
//! turn id, agree with a whole read of the same store after every write.
//!
//! The store is written the way Cursor writes it: the composer header
//! rewritten with each new bubble, bubbles inserted and then rewritten in
//! place (a streaming answer, a token count, a tool call going from
//! `running` to `completed`), a bubble written before the header lists
//! it, content blobs a result names, the model history's system text.

use rusqlite::{Connection, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use toolpath_convo::{ConversationProvider, Turn, WatcherEvent};
use toolpath_cursor::{ConversationWatcher, CursorConvo, PathResolver};

const COMPOSER: &str = "c1";

struct Store {
    _dir: TempDir,
    user_data: std::path::PathBuf,
    conn: Connection,
    /// The header's bubble list.
    listed: Vec<(String, u32)>,
    /// The model history's blob hashes.
    history: Vec<[u8; 32]>,
    updated: i64,
    /// The composer's default model.
    model: String,
}

impl Store {
    /// A store with the composer's head, in the legacy index or (with
    /// `table`) the Cursor 3.24 `composerHeaders` table.
    fn new(table: bool) -> Self {
        let dir = TempDir::new().unwrap();
        let user_data = dir.path().join("UserData");
        let global = user_data.join("User/globalStorage");
        std::fs::create_dir_all(&global).unwrap();
        let conn = Connection::open(global.join("state.vscdb")).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE ItemTable (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB);
             CREATE TABLE cursorDiskKV (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB);",
        )
        .unwrap();
        let store = Self {
            _dir: dir,
            user_data,
            conn,
            listed: Vec::new(),
            history: Vec::new(),
            updated: 1000,
            model: "default".into(),
        };
        if table {
            store
                .conn
                .execute_batch(
                    "CREATE TABLE composerHeaders (composerId TEXT PRIMARY KEY, recency INTEGER, value TEXT);",
                )
                .unwrap();
        }
        store.head("/p", table);
        store
    }

    fn head(&self, workspace: &str, table: bool) {
        let head = json!({
            "type": "head", "composerId": COMPOSER, "name": "T", "createdAt": 1000,
            "lastUpdatedAt": 1000, "unifiedMode": "agent",
            "workspaceIdentifier": {"id": "ws", "uri": {"$mid": 1, "fsPath": workspace, "path": workspace, "scheme": "file"}}
        });
        if table {
            self.conn
                .execute(
                    "INSERT OR REPLACE INTO composerHeaders (composerId, recency, value) VALUES (?1, 1, ?2)",
                    params![COMPOSER, head.to_string()],
                )
                .unwrap();
        } else {
            self.conn
                .execute(
                    "INSERT INTO ItemTable (key, value) VALUES ('composer.composerHeaders', ?1)",
                    params![json!({"allComposers": [head]}).to_string()],
                )
                .unwrap();
        }
    }

    fn kv(&self, key: &str, value: &str) {
        self.conn
            .execute(
                "INSERT INTO cursorDiskKV (key, value) VALUES (?1, ?2)",
                params![key, value],
            )
            .unwrap();
    }

    /// Rewrite the header: its bubble list and model history.
    fn header(&mut self) {
        self.updated += 1;
        let headers: Vec<Value> = self
            .listed
            .iter()
            .map(|(id, kind)| json!({"bubbleId": id, "type": kind}))
            .collect();
        let mut proto = Vec::new();
        for h in &self.history {
            toolpath_cursor::proto::put_bytes(&mut proto, 1, h);
        }
        let data = json!({
            "_v": 16, "composerId": COMPOSER, "name": "T", "createdAt": 1000,
            "lastUpdatedAt": self.updated, "isAgentic": true, "unifiedMode": "agent",
            "agentBackend": "cursor-agent",
            "modelConfig": {"modelName": self.model, "maxMode": false, "selectedModels": [{"modelId": self.model, "parameters": []}]},
            "fullConversationHeadersOnly": headers,
            "conversationState": format!("~{}", base64(&proto)),
        });
        self.kv(&format!("composerData:{COMPOSER}"), &data.to_string());
    }

    /// Append a model-history message (its blob, and its hash to the list
    /// the next [`Self::header`] writes).
    fn history(&mut self, message: Value) {
        let body = message.to_string();
        let digest: [u8; 32] = Sha256::digest(body.as_bytes()).into();
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        self.kv(&format!("agentKv:blob:{hex}"), &body);
        self.history.push(digest);
    }

    /// Write a bubble's row (insert or rewrite in place).
    fn bubble(&self, id: &str, body: Value) {
        self.kv(&format!("bubbleId:{COMPOSER}:{id}"), &body.to_string());
    }

    fn list(&mut self, id: &str, kind: u32) {
        self.listed.push((id.into(), kind));
        self.header();
    }

    /// Delete a bubble: its row and its place in the header.
    fn delete(&mut self, id: &str) {
        self.listed.retain(|(l, _)| l != id);
        self.conn
            .execute(
                "DELETE FROM cursorDiskKV WHERE key = ?1",
                params![format!("bubbleId:{COMPOSER}:{id}")],
            )
            .unwrap();
        self.header();
    }

    fn convo(&self) -> CursorConvo {
        CursorConvo::with_resolver(
            PathResolver::new()
                .with_home(self._dir.path())
                .with_user_data_dir(&self.user_data),
        )
    }

    fn whole(&self) -> Vec<Value> {
        self.convo()
            .load_conversation("", COMPOSER)
            .unwrap()
            .turns()
            .map(json_of)
            .collect()
    }
}

fn base64(bytes: &[u8]) -> String {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn json_of(turn: &Turn) -> Value {
    serde_json::to_value(turn).unwrap()
}

/// A consumer of watcher events: replaces its copy of a turn by id, adds
/// a turn it has no copy of at the end.
#[derive(Default)]
struct Consumer {
    turns: Vec<Value>,
}

impl Consumer {
    fn apply(&mut self, events: Vec<WatcherEvent>) -> (usize, usize) {
        let (mut new, mut updated) = (0, 0);
        for e in events {
            let (turn, is_update) = match e {
                WatcherEvent::Turn(t) => (t, false),
                WatcherEvent::TurnUpdated(t) => (t, true),
                WatcherEvent::TurnRemoved(id) => {
                    self.turns.retain(|c| c["id"] != id.as_str());
                    continue;
                }
                WatcherEvent::Progress { .. } => continue,
                _ => continue,
            };
            if is_update {
                updated += 1;
            } else {
                new += 1;
            }
            let v = json_of(&turn);
            match self.turns.iter_mut().find(|c| c["id"] == v["id"]) {
                Some(c) => *c = v,
                None => self.turns.push(v),
            }
        }
        (new, updated)
    }
}

fn user(id: &str, at: &str, text: &str) -> Value {
    json!({"_v": 3, "type": 1, "bubbleId": id, "createdAt": at, "text": text})
}

fn assistant(id: &str, at: &str, text: &str) -> Value {
    json!({"_v": 3, "type": 2, "bubbleId": id, "createdAt": at, "text": text, "modelInfo": {"modelName": "claude-opus-4-7"}})
}

fn shell(id: &str, at: &str, call: &str, done: bool) -> Value {
    let mut b = json!({"_v": 3, "type": 2, "bubbleId": id, "createdAt": at, "text": "", "capabilityType": 15,
        "toolFormerData": {"tool": 15, "toolIndex": 0, "modelCallId": "", "toolCallId": call,
            "status": "running", "name": "run_terminal_command_v2", "params": "{\"command\":\"cargo build\"}"}});
    if done {
        b["toolFormerData"]["status"] = json!("completed");
        b["toolFormerData"]["result"] = json!(
            json!({"output": "Finished", "exitCode": 0, "rejected": false, "notInterrupted": true})
                .to_string()
        );
    }
    b
}

fn edit(id: &str, at: &str, call: &str, after: &str) -> Value {
    json!({"_v": 3, "type": 2, "bubbleId": id, "createdAt": at, "text": "", "capabilityType": 15,
        "toolFormerData": {"tool": 38, "toolIndex": 0, "modelCallId": "", "toolCallId": call,
            "status": "completed", "name": "edit_file_v2",
            "params": "{\"relativeWorkspacePath\":\"/p/x.rs\"}",
            "result": json!({"beforeContentId": "composer.content.empty", "afterContentId": format!("composer.content.{after}")}).to_string()}})
}

/// Every write, one at a time; the checks run after each.
fn script(s: &mut Store, step: usize) -> bool {
    match step {
        0 => {
            s.history(json!({"role": "system", "content": "be terse"}));
            s.history(json!({"role": "user", "content": [{"type": "text", "text": "hello"}]}));
            s.bubble("u1", user("u1", "2026-06-01T00:00:00.000Z", "hello"));
            s.list("u1", 1);
        }
        1 => {
            s.bubble("a1", assistant("a1", "2026-06-01T00:00:01.000Z", "Look"));
            s.list("a1", 2);
        }
        // A streaming answer grows in place.
        2 => s.bubble(
            "a1",
            assistant("a1", "2026-06-01T00:00:01.000Z", "Looking into it."),
        ),
        3 => {
            let mut b = assistant("a1", "2026-06-01T00:00:01.000Z", "Looking into it.");
            b["tokenCount"] = json!({"inputTokens": 10, "outputTokens": 5});
            s.bubble("a1", b);
        }
        // The same row rewritten at the same size.
        4 => {
            let mut b = assistant("a1", "2026-06-01T00:00:01.000Z", "Looking into it.");
            b["tokenCount"] = json!({"inputTokens": 20, "outputTokens": 7});
            s.bubble("a1", b);
        }
        5 => {
            s.bubble(
                "t1",
                shell("t1", "2026-06-01T00:00:02.000Z", "tool_sh", false),
            );
            s.list("t1", 2);
        }
        6 => s.bubble(
            "t1",
            shell("t1", "2026-06-01T00:00:02.000Z", "tool_sh", true),
        ),
        // A bubble written before the header lists it.
        7 => s.bubble("a2", assistant("a2", "2026-06-01T00:00:03.000Z", "Built.")),
        8 => s.list("a2", 2),
        9 => {
            s.history(json!({"role": "user", "content": [{"type": "text", "text": "now edit"}]}));
            s.bubble("u2", user("u2", "2026-06-01T00:00:04.000Z", "now edit"));
            s.list("u2", 1);
        }
        10 => {
            s.kv("composer.content.empty", "");
            s.kv("composer.content.after1", "fn main() {}");
            s.bubble(
                "e1",
                edit("e1", "2026-06-01T00:00:05.000Z", "tool_e1", "after1"),
            );
            s.list("e1", 2);
        }
        // The turn's second call, in a bubble of its own, still running.
        11 => {
            s.bubble(
                "e1-tool-1",
                shell("e1-tool-1", "2026-06-01T00:00:05.500Z", "tool_e1b", false),
            );
            s.list("e1-tool-1", 2);
        }
        12 => s.bubble(
            "e1-tool-1",
            shell("e1-tool-1", "2026-06-01T00:00:05.500Z", "tool_e1b", true),
        ),
        // An edit whose content blob is written after its bubble.
        13 => {
            s.bubble(
                "e2",
                edit("e2", "2026-06-01T00:00:06.000Z", "tool_e2", "after2"),
            );
            s.list("e2", 2);
        }
        14 => s.kv("composer.content.after2", "fn main() { run() }"),
        // An old bubble rewritten (and grown).
        15 => s.bubble("u1", user("u1", "2026-06-01T00:00:00.000Z", "hello there")),
        16 => {
            s.bubble("a3", assistant("a3", "2026-06-01T00:00:07.000Z", "Done."));
            s.list("a3", 2);
        }
        // A bubble deleted (an undo): its turn is removed.
        17 => s.delete("a2"),
        _ => return false,
    }
    true
}

const MID: usize = 6;

fn replay(table: bool) {
    let mut s = Store::new(table);
    let mut from_start = ConversationWatcher::new(s.convo(), COMPOSER);
    let mut consumer = Consumer::default();
    // Nothing written yet: no events.
    assert!(from_start.poll().unwrap().is_empty());
    let mut skipping: Option<(ConversationWatcher, Consumer)> = None;
    let (mut updates, mut skipped_updates) = (0, 0);
    let mut step = 0;
    while script(&mut s, step) {
        let want = s.whole();
        let (_, u) = consumer.apply(from_start.poll().unwrap());
        updates += u;
        assert_eq!(
            consumer.turns, want,
            "from the start, after step {step} (table: {table})"
        );
        if let Some((w, c)) = skipping.as_mut() {
            let (new, u) = c.apply(w.poll().unwrap());
            skipped_updates += u;
            assert!(new <= 1, "only new turns are sent as new");
            assert_eq!(c.turns, want, "after skip_existing, after step {step}");
        }
        if step == MID {
            let mut w = ConversationWatcher::new(s.convo(), COMPOSER);
            assert_eq!(w.skip_existing().unwrap(), want.len());
            assert!(w.poll().unwrap().is_empty(), "skip_existing sends nothing");
            skipping = Some((
                w,
                Consumer {
                    turns: want.clone(),
                },
            ));
        }
        step += 1;
    }
    assert!(updates >= 8, "rewrites came as updates, got {updates}");
    assert!(skipped_updates >= 3, "got {skipped_updates}");
    // Idle: nothing more.
    assert!(from_start.poll().unwrap().is_empty());
    assert_eq!(from_start.seen_count(), consumer.turns.len());

    // A head rewritten (the workspace moved, the header with it) changes
    // every turn that carries the workspace.
    s.head("/q", table);
    s.header();
    let want = s.whole();
    let changed = want
        .iter()
        .zip(&consumer.turns)
        .filter(|(w, c)| w != c)
        .count();
    assert!(changed > 0);
    let (new, u) = consumer.apply(from_start.poll().unwrap());
    assert_eq!((new, u), (0, changed));
    assert_eq!(consumer.turns, want);
}

#[test]
fn a_watcher_agrees_with_a_whole_read_after_every_write() {
    replay(false);
}

#[test]
fn a_watcher_agrees_with_a_whole_read_with_heads_in_the_3_24_table() {
    replay(true);
}

#[test]
fn reset_sends_every_turn_again() {
    let mut s = Store::new(false);
    let mut step = 0;
    while step < 6 && script(&mut s, step) {
        step += 1;
    }
    let mut w = ConversationWatcher::new(s.convo(), COMPOSER);
    let mut c = Consumer::default();
    c.apply(w.poll().unwrap());
    w.reset();
    assert_eq!(w.seen_count(), 0);
    let mut again = Consumer::default();
    let (new, updated) = again.apply(w.poll().unwrap());
    assert_eq!((new, updated), (c.turns.len(), 0));
    assert_eq!(again.turns, s.whole());
}

/// An old, settled bubble rewritten at exactly its old size with `INSERT`
/// (as Cursor is assumed to write) is seen: the write replaces its row,
/// which takes a new rowid, and the poll reads the rowid with the size. Only the rewritten bubble's body is read.
#[test]
fn a_settled_bubble_rewritten_at_the_same_size_is_seen() {
    let mut s = Store::new(false);
    for step in 0..=8 {
        script(&mut s, step);
    }
    let mut w = ConversationWatcher::new(s.convo(), COMPOSER);
    let mut c = Consumer::default();
    c.apply(w.poll().unwrap());
    // `u1` is neither the last bubble nor an unfinished call.
    s.bubble("u1", user("u1", "2026-06-01T00:00:00.000Z", "HELLO"));
    let (new, updated) = c.apply(w.poll().unwrap());
    assert_eq!((new, updated), (0, 1));
    assert_eq!(c.turns, s.whole());
    // Written again unchanged: a new rowid, the same text, nothing sent.
    s.bubble("u1", user("u1", "2026-06-01T00:00:00.000Z", "HELLO"));
    assert!(w.poll().unwrap().is_empty());
}

/// A pinned limit: a writer that updates a settled row in place (`UPDATE`,
/// which keeps the rowid) at exactly its old size is not seen until the
/// row changes size or is written again. We assume Cursor writes rows with
/// `INSERT` into its table declared `ON CONFLICT REPLACE`, as VS Code
/// writes `ItemTable`; that is not verified, and if Cursor wrote this way
/// this pinned case would be the same gap a size-only watcher had.
#[test]
fn a_settled_bubble_updated_in_place_at_the_same_size_is_not_seen() {
    let mut s = Store::new(false);
    for step in 0..=8 {
        script(&mut s, step);
    }
    let mut w = ConversationWatcher::new(s.convo(), COMPOSER);
    let mut c = Consumer::default();
    c.apply(w.poll().unwrap());
    s.conn
        .execute(
            "UPDATE cursorDiskKV SET value = ?1 WHERE key = ?2",
            params![
                user("u1", "2026-06-01T00:00:00.000Z", "HELLO").to_string(),
                format!("bubbleId:{COMPOSER}:u1")
            ],
        )
        .unwrap();
    assert!(w.poll().unwrap().is_empty(), "the pinned limit");
    assert_ne!(c.turns, s.whole());
    w.reset();
    let mut again = Consumer::default();
    again.apply(w.poll().unwrap());
    assert_eq!(again.turns, s.whole());
}

/// A poll that fails part way keeps nothing it read: the next one reads
/// the composer whole and sends only what differs from what was sent.
#[test]
fn a_poll_that_fails_leaves_the_next_to_catch_up() {
    let mut s = Store::new(false);
    for step in 0..=3 {
        script(&mut s, step);
    }
    let mut w = ConversationWatcher::new(s.convo(), COMPOSER);
    let mut c = Consumer::default();
    c.apply(w.poll().unwrap());
    // A bubble rewritten, and a header that does not parse.
    s.bubble(
        "a1",
        assistant("a1", "2026-06-01T00:00:01.000Z", "Looked; all fine."),
    );
    s.kv(&format!("composerData:{COMPOSER}"), "{ not json");
    assert!(w.poll().is_err());
    s.header();
    let (new, updated) = c.apply(w.poll().unwrap());
    assert_eq!((new, updated), (0, 1));
    assert_eq!(c.turns, s.whole());
}

/// A small deterministic generator (no dependency): xorshift.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

/// Random writes of every kind the watcher tells apart (appends, rewrites
/// at the same size and at a new one, rows written again unchanged,
/// deletes, rows the header does not list, fanned-out calls, blobs
/// written late, the default model and the workspace changed, system text
/// added to the model history), with a whole read compared after each.
/// Turns are compared by id: a turn system text places before turns
/// already sent arrives after them (a documented limit), and each turn's
/// `parent_id` still carries the order.
#[test]
fn a_watcher_agrees_with_a_whole_read_under_random_writes() {
    for seed in 1..=8u64 {
        let table = seed % 2 == 0;
        let mut s = Store::new(table);
        s.header();
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let mut w = ConversationWatcher::new(s.convo(), COMPOSER);
        let mut c = Consumer::default();
        let mut late: Option<(ConversationWatcher, Consumer)> = None;
        // Every bubble written, with its body.
        let mut bodies: Vec<(String, Value)> = Vec::new();
        let mut blobs = 0;
        let mut pending_blobs: Vec<String> = Vec::new();
        for step in 0..120 {
            let at = format!("2026-06-01T01:{:02}:{:02}.000Z", step / 60, step % 60);
            match rng.below(12) {
                0..=2 => {
                    let id = format!("b{step}");
                    let body = match rng.below(4) {
                        0 => user(&id, &at, &format!("ask {step}")),
                        1 => assistant(&id, &at, &format!("say {step}")),
                        2 => shell(&id, &at, &format!("call{step}"), rng.below(2) == 0),
                        _ => {
                            blobs += 1;
                            let name = format!("blob{blobs}");
                            pending_blobs.push(name.clone());
                            edit(&id, &at, &format!("call{step}"), &name)
                        }
                    };
                    s.bubble(&id, body.clone());
                    // One in five is a row the header never lists.
                    if rng.below(5) != 0 {
                        s.list(&id, body["type"].as_u64().unwrap() as u32);
                    }
                    bodies.push((id, body));
                }
                3 if !bodies.is_empty() => {
                    // A rewrite at the same size: one character changed.
                    let i = rng.below(bodies.len());
                    let (id, body) = &mut bodies[i];
                    if let Some(text) = body["text"].as_str().filter(|t| !t.is_empty()) {
                        let mut t: Vec<char> = text.chars().collect();
                        let k = rng.below(t.len());
                        t[k] = if t[k] == 'Z' { 'Y' } else { 'Z' };
                        body["text"] = json!(t.into_iter().collect::<String>());
                        s.bubble(id, body.clone());
                    }
                }
                4 if !bodies.is_empty() => {
                    // A rewrite that grows, or a call finishing.
                    let i = rng.below(bodies.len());
                    let (id, body) = &mut bodies[i];
                    if body["toolFormerData"]["status"] == "running" {
                        *body = shell(
                            id,
                            body["createdAt"].as_str().unwrap(),
                            body["toolFormerData"]["toolCallId"].as_str().unwrap(),
                            true,
                        );
                    } else {
                        let text = format!("{} more", body["text"].as_str().unwrap_or(""));
                        body["text"] = json!(text);
                    }
                    s.bubble(id, body.clone());
                }
                5 if !bodies.is_empty() => {
                    // Written again unchanged.
                    let (id, body) = &bodies[rng.below(bodies.len())];
                    s.bubble(id, body.clone());
                }
                6 if bodies.len() > 2 => {
                    let i = rng.below(bodies.len());
                    let (id, _) = bodies.remove(i);
                    s.delete(&id);
                }
                7 if !pending_blobs.is_empty() => {
                    let name = pending_blobs.remove(rng.below(pending_blobs.len()));
                    s.kv(
                        &format!("composer.content.{name}"),
                        &format!("fn {name}() {{}}"),
                    );
                }
                8 => {
                    s.model = format!("model-{}", rng.below(3));
                    s.header();
                }
                9 => {
                    s.head(&format!("/w{}", rng.below(3)), table);
                    s.header();
                }
                10 => {
                    s.history(json!({"role": "system", "content": format!("rule {step}")}));
                    s.history(json!({"role": "user", "content": [{"type": "text", "text": "x"}]}));
                    s.header();
                }
                11 if !bodies.is_empty() => {
                    // A fanned-out call of the last bubble.
                    let head = bodies.last().unwrap().0.clone();
                    let id = format!("{head}-tool-{step}");
                    let body = shell(&id, &at, &format!("fan{step}"), true);
                    s.bubble(&id, body.clone());
                    s.list(&id, 2);
                    bodies.push((id, body));
                }
                _ => continue,
            }
            let by_id = |turns: &[Value]| {
                let mut t = turns.to_vec();
                t.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
                t
            };
            let want = s.whole();
            c.apply(w.poll().unwrap());
            assert_eq!(
                by_id(&c.turns),
                by_id(&want),
                "seed {seed}, after step {step}"
            );
            if let Some((lw, lc)) = late.as_mut() {
                lc.apply(lw.poll().unwrap());
                assert_eq!(
                    by_id(&lc.turns),
                    by_id(&want),
                    "seed {seed}, skipping, after step {step}"
                );
            }
            if step == 60 {
                let mut lw = ConversationWatcher::new(s.convo(), COMPOSER);
                lw.skip_existing().unwrap();
                late = Some((lw, Consumer { turns: want }));
            }
        }
        assert!(w.poll().unwrap().is_empty(), "seed {seed}: idle");
    }
}
