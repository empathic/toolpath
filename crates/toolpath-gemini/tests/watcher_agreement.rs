//! A watcher's turns are a whole read's turns, at every point of a
//! session's writing.
//!
//! The 0.47 JSONL capture is written record by record where gemini-cli
//! writes it; the older whole-file JSON form is rewritten one message at a
//! time, with a sub-agent file appearing and finishing beside it. After
//! every write a watcher polls, and a consumer that keeps turns by id
//! (adding on `Turn`, replacing on `TurnUpdated`, dropping on
//! `TurnRemoved`) must hold exactly the turns a whole read gives, in
//! order. A watcher started half way with `skip_existing`, seeded with the
//! whole read then, must agree from there on.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde_json::Value;
use tempfile::TempDir;
use toolpath_convo::{ConversationProvider, Turn, WatcherEvent};
use toolpath_gemini::{ConversationWatcher, GeminiConvo, PathResolver};

#[derive(Default)]
struct Consumer {
    turns: Vec<Turn>,
}

impl Consumer {
    fn take(&mut self, events: Vec<WatcherEvent>) {
        for e in events {
            match e {
                WatcherEvent::Turn(t) | WatcherEvent::TurnUpdated(t) => {
                    match self.turns.iter_mut().find(|h| h.id == t.id) {
                        Some(h) => *h = *t,
                        None => self.turns.push(*t),
                    }
                }
                WatcherEvent::TurnRemoved(id) => self.turns.retain(|t| t.id != id),
                WatcherEvent::Progress { .. } => {}
                _ => {}
            }
        }
    }

    fn json(&self) -> Value {
        serde_json::to_value(&self.turns).unwrap()
    }
}

fn whole(mgr: &GeminiConvo, project: &str, session: &str) -> Value {
    let turns: Vec<Turn> = mgr
        .load_conversation(project, session)
        .map(|v| v.turns().cloned().collect())
        .unwrap_or_default();
    serde_json::to_value(turns).unwrap()
}

/// Run `writes`, polling after each, checking agreement.
fn replay(mgr: impl Fn() -> GeminiConvo, project: &str, session: &str, writes: Vec<Box<dyn Fn()>>) {
    let mut w = ConversationWatcher::new(mgr(), project.into(), session.into());
    let mut c = Consumer::default();
    let mut late: Option<(ConversationWatcher, Consumer)> = None;
    let mid = writes.len() / 2;
    for (i, write) in writes.iter().enumerate() {
        write();
        c.take(w.poll().unwrap());
        let want = whole(&mgr(), project, session);
        assert_eq!(c.json(), want, "after write {i}");
        if let Some((w2, c2)) = late.as_mut() {
            c2.take(w2.poll().unwrap());
            assert_eq!(c2.json(), want, "skipping, after write {i}");
        }
        if i == mid {
            let mut w2 = ConversationWatcher::new(mgr(), project.into(), session.into());
            w2.skip_existing().unwrap();
            let turns: Vec<Turn> = serde_json::from_value(want).unwrap();
            late = Some((w2, Consumer { turns }));
        }
    }
    assert!(w.poll().unwrap().is_empty(), "idle");
}

#[test]
fn the_047_jsonl_capture_record_by_record() {
    const PROJECT: &str = "/work/proj";
    const STEM: &str = "session-2026-05-07T18-28-9534b902";
    let home = TempDir::new().unwrap();
    let gemini = home.path().join(".gemini");
    let chats = gemini
        .join("tmp")
        .join(toolpath_gemini::paths::project_hash(PROJECT))
        .join("chats");
    fs::create_dir_all(&chats).unwrap();
    let file: PathBuf = chats.join(format!("{STEM}.jsonl"));
    let source = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-fixtures/gemini/convo.jsonl"),
    )
    .unwrap();
    let writes: Vec<Box<dyn Fn()>> = source
        .lines()
        .map(|line| {
            let file = file.clone();
            let line = format!("{line}\n");
            Box::new(move || {
                let mut f = fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&file)
                    .unwrap();
                f.write_all(line.as_bytes()).unwrap();
            }) as Box<dyn Fn()>
        })
        .collect();
    let mgr = || {
        GeminiConvo::with_resolver(
            PathResolver::new()
                .with_home(home.path())
                .with_gemini_dir(&gemini),
        )
    };
    replay(mgr, PROJECT, STEM, writes);
}

#[test]
fn a_json_chat_rewritten_message_by_message_with_a_sub_agent() {
    let home = TempDir::new().unwrap();
    let gemini = home.path().join(".gemini");
    let session_dir = gemini.join("tmp/myrepo/chats/session-uuid");
    fs::create_dir_all(&session_dir).unwrap();
    fs::write(
        gemini.join("projects.json"),
        r#"{"projects":{"/abs/myrepo":"myrepo"}}"#,
    )
    .unwrap();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let main: Value = serde_json::from_str(
        &fs::read_to_string(fixtures.join("sample_main_with_subagent_ref.json")).unwrap(),
    )
    .unwrap();
    let sub: Value =
        serde_json::from_str(&fs::read_to_string(fixtures.join("sample_subagent.json")).unwrap())
            .unwrap();
    let messages = main["messages"].as_array().unwrap().clone();
    let sub_messages = sub["messages"].as_array().unwrap().clone();
    let mut writes: Vec<Box<dyn Fn()>> = Vec::new();
    for k in 1..=messages.len() {
        let (dir, main) = (session_dir.clone(), main.clone());
        let messages = messages[..k].to_vec();
        writes.push(Box::new(move || {
            let mut m = main.clone();
            m["messages"] = Value::Array(messages.clone());
            fs::write(dir.join("main.json"), m.to_string()).unwrap();
        }));
        if k == 2 {
            // The sub-agent works, then finishes.
            for j in [1, sub_messages.len()] {
                let (dir, sub) = (session_dir.clone(), sub.clone());
                let msgs = sub_messages[..j].to_vec();
                let done = j == sub_messages.len();
                writes.push(Box::new(move || {
                    let mut s = sub.clone();
                    s["messages"] = Value::Array(msgs.clone());
                    if !done {
                        s.as_object_mut().unwrap().remove("summary");
                    }
                    fs::write(dir.join("qclszz.json"), s.to_string()).unwrap();
                }));
            }
        }
    }
    // The last message rewritten away: its turn is removed.
    {
        let (dir, main) = (session_dir.clone(), main.clone());
        let messages = messages[..messages.len() - 1].to_vec();
        writes.push(Box::new(move || {
            let mut m = main.clone();
            m["messages"] = Value::Array(messages.clone());
            fs::write(dir.join("main.json"), m.to_string()).unwrap();
        }));
    }
    let mgr = || GeminiConvo::with_resolver(PathResolver::new().with_gemini_dir(&gemini));
    replay(mgr, "/abs/myrepo", "session-uuid", writes);
}
