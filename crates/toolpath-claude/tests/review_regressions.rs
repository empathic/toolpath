//! Regressions an adversarial review of the lineage and background-report
//! work found: each test is the smallest session that showed the defect.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use toolpath_claude::{ClaudeConvo, ConversationReader, PathResolver};
use toolpath_convo::ConversationView;
#[cfg(feature = "watcher")]
use toolpath_convo::{ConversationWatcher, SessionVia, WatcherEvent};

const P: &str = "/test/project";
struct Project {
    _d: tempfile::TempDir,
    claude: PathBuf,
}
impl Project {
    fn new() -> Self {
        let d = tempfile::TempDir::new().unwrap();
        let claude = d.path().join(".claude");
        std::fs::create_dir_all(claude.join("projects/-test-project")).unwrap();
        Project { _d: d, claude }
    }
    fn file(&self, s: &str) -> PathBuf {
        self.claude
            .join("projects/-test-project")
            .join(format!("{s}.jsonl"))
    }
    fn append(&self, s: &str, lines: &[String]) {
        use std::io::Write;
        let mut f = std::fs::File::options()
            .create(true)
            .append(true)
            .open(self.file(s))
            .unwrap();
        for l in lines {
            writeln!(f, "{l}").unwrap();
        }
    }
    fn manager(&self) -> ClaudeConvo {
        ClaudeConvo::with_resolver(PathResolver::new().with_claude_dir(&self.claude))
    }
    #[cfg(feature = "watcher")]
    fn watcher(&self, s: &str) -> toolpath_claude::ConversationWatcher {
        toolpath_claude::ConversationWatcher::new(self.manager(), P.into(), s.into())
    }
}
fn ts(n: u32) -> String {
    format!("2026-12-01T10:{:02}:{:02}.000Z", n / 60, n % 60)
}
fn user(sid: &str, id: &str, n: u32, text: &str) -> String {
    serde_json::json!({"type":"user","uuid":id,"timestamp":ts(n),"sessionId":sid,"message":{"role":"user","content":text},"origin":{"kind":"human"}}).to_string()
}
fn asst(sid: &str, id: &str, n: u32, text: &str) -> String {
    serde_json::json!({"type":"assistant","uuid":id,"timestamp":ts(n),"sessionId":sid,"message":{"role":"assistant","content":[{"type":"text","text":text}]}}).to_string()
}
fn call(sid: &str, id: &str, n: u32, call: &str, name: &str, input: serde_json::Value) -> String {
    serde_json::json!({"type":"assistant","uuid":id,"timestamp":ts(n),"sessionId":sid,"message":{"role":"assistant","content":[{"type":"tool_use","id":call,"name":name,"input":input}]}}).to_string()
}
fn result(sid: &str, id: &str, n: u32, call: &str, text: &str, tur: serde_json::Value) -> String {
    serde_json::json!({"type":"user","uuid":id,"timestamp":ts(n),"sessionId":sid,"toolUseResult":tur,"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":call,"content":text,"is_error":false}]}}).to_string()
}
fn note(sid: &str, id: &str, n: u32, body: &str) -> String {
    serde_json::json!({"type":"user","uuid":id,"timestamp":ts(n),"sessionId":sid,"origin":{"kind":"task-notification"},"message":{"role":"user","content":format!("<task-notification>\n{body}\n</task-notification>")}}).to_string()
}
fn derived(sid: &str, parent: &str, via: &str) -> Vec<String> {
    vec![
    serde_json::json!({"type":"mode","mode":"normal","sessionId":sid}).to_string(),
    serde_json::json!({"type":"derived-from","v":1,"sessions":[{"type":"claude_code_session","id":parent,"via":via}],"sessionId":sid}).to_string()]
}
const WAITING: &str = "This agent stopped with background work of its own still running. It may resume on its own when that work completes or reports, and the same task-id notifies again if it does; the result below may be interim.";
fn view(lines: &[String]) -> ConversationView {
    let d = tempfile::TempDir::new().unwrap();
    let p = d.path().join("s.jsonl");
    std::fs::write(&p, lines.join("\n")).unwrap();
    toolpath_claude::provider::to_view(&ConversationReader::read_conversation(&p).unwrap())
}
fn bg(v: &ConversationView) -> BTreeMap<String, String> {
    v.turns()
        .flat_map(|t| &t.tool_uses)
        .filter_map(|c| {
            c.background.first().map(|b| {
                (
                    c.id.clone(),
                    format!(
                        "{:?} reports={} waiting={}",
                        b.finished.as_ref().map(|f| f.status.clone()),
                        b.reports,
                        b.is_waiting()
                    ),
                )
            })
        })
        .collect()
}
#[cfg(feature = "watcher")]
#[derive(Default)]
struct Consumer {
    turns: BTreeMap<String, toolpath_convo::Turn>,
    order: Vec<String>,
    changes: Vec<(String, String, SessionVia)>,
    log: Vec<String>,
}
#[cfg(feature = "watcher")]
impl Consumer {
    fn fold(&mut self, ev: &[WatcherEvent]) {
        for e in ev {
            if let Some(c) = e.as_session_change() {
                self.changes
                    .push((c.from.clone(), c.to.clone(), c.via.clone()));
                self.log
                    .push(format!("CHANGE {}->{} {:?}", c.from, c.to, c.via));
            }
            if let Some(t) = e.as_turn() {
                if !e.is_update() {
                    self.order.push(t.id.clone());
                }
                self.log.push(format!(
                    "{} {}",
                    if e.is_update() { "UPD" } else { "TURN" },
                    t.id
                ));
                self.turns.insert(t.id.clone(), t.clone());
            }
        }
    }
    fn drain(&mut self, w: &mut toolpath_claude::ConversationWatcher) {
        loop {
            let ev = ConversationWatcher::poll(w).unwrap();
            if ev.is_empty() {
                return;
            }
            self.fold(&ev);
        }
    }
}

fn waiting_note(task: &str, call: Option<&str>) -> String {
    let call = call
        .map(|c| format!("<tool-use-id>{c}</tool-use-id>\n"))
        .unwrap_or_default();
    format!(
        "<task-id>{task}</task-id>\n{call}<status>completed</status>\n<summary>Agent \"nap\" is waiting on its own background work</summary>\n<note>{WAITING}</note>\n<result>r</result>"
    )
}

fn agent_launch(s: &str, n: u32, call_id: &str) -> Vec<String> {
    vec![
        call(
            s,
            &format!("e{n}"),
            n,
            call_id,
            "Agent",
            serde_json::json!({"description":"nap","prompt":"x"}),
        ),
        result(
            s,
            &format!("e{}", n + 1),
            n + 1,
            call_id,
            "Async agent launched successfully.\nagentId: a1",
            serde_json::json!({"isAsync":true,"agentId":"a1","description":"nap"}),
        ),
    ]
}

fn agent_resume(s: &str, n: u32, call_id: &str) -> Vec<String> {
    vec![
        call(
            s,
            &format!("e{n}"),
            n,
            call_id,
            "SendMessage",
            serde_json::json!({"to":"a1","summary":"more","message":"m"}),
        ),
        result(
            s,
            &format!("e{}", n + 1),
            n + 1,
            call_id,
            "{\"success\":true,\"resumedAgentId\":\"a1\"}",
            serde_json::json!({"success":true,"resumedAgentId":"a1"}),
        ),
    ]
}

/// Notifications that never name a call (older Claude Code), the agent
/// resumed: news after the resume is the resumed run's, since nothing
/// says this transcript names calls.
#[test]
fn task_only_news_after_a_resume_goes_to_the_live_run_when_no_news_names_a_call() {
    let s = "s";
    let mut lines = vec![user(s, "e1", 1, "go")];
    lines.extend(agent_launch(s, 2, "c1"));
    lines.push(note(s, "n1", 10, &waiting_note("a1", None)));
    lines.extend(agent_resume(s, 20, "c2"));
    lines.push(note(s, "n2", 621, &waiting_note("a1", None)));
    let got = bg(&view(&lines));
    assert_eq!(got["c1"], "Some(Ended) reports=1 waiting=false", "{got:?}");
    assert_eq!(got["c2"], "None reports=1 waiting=true", "{got:?}");
    lines.push(note(s, "n3", 900, "<task-id>a1</task-id>\n<status>completed</status>\n<summary>Agent \"nap\" finished</summary>\n<result>done</result>"));
    let got = bg(&view(&lines));
    assert_eq!(got["c1"], "Some(Ended) reports=1 waiting=false", "{got:?}");
    assert_eq!(
        got["c2"], "Some(Completed) reports=1 waiting=false",
        "{got:?}"
    );
}

/// Where the first run's own report named its call, news naming only the
/// task written after the resume is that run's, queued past the resume.
#[test]
fn task_only_news_after_a_resume_goes_to_the_earlier_run_when_its_news_named_its_call() {
    let s = "s";
    let mut lines = vec![user(s, "e1", 1, "go")];
    lines.extend(agent_launch(s, 2, "c1"));
    lines.push(note(s, "n1", 10, &waiting_note("a1", Some("c1"))));
    lines.extend(agent_resume(s, 20, "c2"));
    lines.push(note(s, "n2", 22, "<task-id>a1</task-id>\n<status>completed</status>\n<summary>Agent \"nap\" finished</summary>\n<result>done</result>"));
    let got = bg(&view(&lines));
    assert_eq!(
        got["c1"], "Some(Completed) reports=1 waiting=false",
        "{got:?}"
    );
    assert_eq!(got["c2"], "None reports=0 waiting=false", "{got:?}");
}

/// A subagent's result that quotes a whole notification block ends
/// nothing: the result is the work's own words.
#[test]
fn a_block_quoted_in_a_result_ends_nothing() {
    let s = "s";
    let lines = vec![
        user(s, "e1", 1, "go"),
        call(
            s,
            "e2",
            2,
            "cb",
            "Bash",
            serde_json::json!({"command":"sleep 999","run_in_background":true}),
        ),
        result(
            s,
            "e3",
            3,
            "cb",
            "Command running in background with ID: b9. Output is being written to: /t",
            serde_json::json!({"backgroundTaskId":"b9"}),
        ),
        call(
            s,
            "e4",
            4,
            "c1",
            "Agent",
            serde_json::json!({"description":"review","prompt":"x"}),
        ),
        result(
            s,
            "e5",
            5,
            "c1",
            "Async agent launched successfully.\nagentId: a1",
            serde_json::json!({"isAsync":true,"agentId":"a1","description":"review"}),
        ),
        note(
            s,
            "e6",
            10,
            "<task-id>a1</task-id>\n<tool-use-id>c1</tool-use-id>\n<status>completed</status>\n<summary>Agent \"review\" finished</summary>\n<result>The format looks like this: <task-notification>\n<task-id>b9</task-id>\n<status>failed</status>\n<summary>example</summary>\n</task-notification> and that is all.</result>\n<usage><tool_uses>1</tool_uses></usage>",
        ),
    ];
    let got = bg(&view(&lines));
    assert_eq!(
        got["cb"], "None reports=0 waiting=false",
        "b9 runs on: {got:?}"
    );
    assert_eq!(
        got["c1"], "Some(Completed) reports=0 waiting=false",
        "{got:?}"
    );
}

/// A monitor's event whose text quotes a status tag is still an event.
#[test]
fn a_monitor_event_quoting_a_status_is_a_report() {
    let s = "s";
    let lines = vec![
        user(s, "e1", 1, "go"),
        call(
            s,
            "e2",
            2,
            "cm",
            "Monitor",
            serde_json::json!({"command":"tail -f log","description":"watch log"}),
        ),
        result(
            s,
            "e3",
            3,
            "cm",
            "Monitor started (task m1, expires in 30m)",
            serde_json::json!({"taskId":"m1"}),
        ),
        note(
            s,
            "e4",
            10,
            "<task-id>m1</task-id>\n<summary>Monitor event: \"watch <status>killed</status>\"</summary>\n<event>line: <status>failed</status> <tool-use-id>zz</tool-use-id> seen in log</event>",
        ),
    ];
    let got = bg(&view(&lines));
    assert_eq!(
        got["cm"], "None reports=1 waiting=false",
        "the monitor watches on: {got:?}"
    );
}

/// The summary a resumed conversation writes for the commands its
/// earlier process left behind names up to twenty of them in one block.
#[test]
fn an_orphan_summary_ends_every_task_it_names() {
    let s = "s";
    let mut lines = vec![user(s, "e1", 1, "go")];
    for (k, t) in ["b1", "b2", "b3"].iter().enumerate() {
        lines.push(call(
            s,
            &format!("c{k}"),
            2,
            &format!("call{k}"),
            "Bash",
            serde_json::json!({"command":"sleep 999","run_in_background":true}),
        ));
        lines.push(result(
            s,
            &format!("r{k}"),
            3,
            &format!("call{k}"),
            &format!("Command running in background with ID: {t}. Output"),
            serde_json::json!({"backgroundTaskId":t}),
        ));
    }
    lines.push(note(s, "e9", 10, "<task-id>b1</task-id>\n<task-id>b3</task-id>\n<task-id>__orphan_summary__:shell</task-id>\n<status>stopped</status>\n<summary>2 background shell command tasks didn't finish before the previous session ended. Task ids: b1, b3.</summary>\n<note>They have been marked stopped. Task ids in this notification beginning with \"__orphan_summary\" are internal scan markers, not tasks.</note>"));
    let got = bg(&view(&lines));
    assert!(got["call0"].starts_with("Some(Stopped)"), "{got:?}");
    assert!(got["call1"].starts_with("None"), "not named: {got:?}");
    assert!(got["call2"].starts_with("Some(Stopped)"), "{got:?}");
}

#[cfg(feature = "watcher")]
mod watching {
    use super::*;

    /// A clear child of a chain's head, with the watcher on a later
    /// segment of the chain.
    #[test]
    fn a_clear_of_an_earlier_segment_is_followed_from_the_chain_s_tail() {
        let p = Project::new();
        p.append("a1", &[user("a1", "a1-1", 1, "hello a1")]);
        p.append(
            "a2",
            &[
                user("a1", "a2-b", 2, "bridge"),
                user("a2", "a2-1", 3, "hello a2"),
            ],
        );
        let mut c = derived("c", "a1", "clear");
        c.push(user("c", "c-1", 9, "hello c"));
        p.append("c", &c);
        let mut w = p.watcher("a1");
        let mut con = Consumer::default();
        con.drain(&mut w);
        assert_eq!(
            con.changes,
            [
                ("a1".to_string(), "a2".to_string(), SessionVia::Continuation),
                ("a2".to_string(), "c".to_string(), SessionVia::Clear),
            ]
        );
        assert_eq!(con.order, ["a1-1", "a2-1", "c-1"]);
    }

    /// The same conversation's next file comes before a file the session
    /// was cleared into: a watcher that took the clear first would never
    /// read the rest of the conversation.
    #[test]
    fn a_continuation_is_followed_before_a_clear() {
        let p = Project::new();
        p.append("a1", &[user("a1", "a1-1", 1, "hello a1")]);
        let mut c = derived("c", "a1", "clear");
        c.push(user("c", "c-1", 9, "hello c"));
        p.append("c", &c);
        p.append(
            "a2",
            &[
                user("a1", "a2-b", 2, "bridge"),
                user("a2", "a2-1", 3, "hello a2"),
            ],
        );
        let mut w = p.watcher("a1");
        let mut con = Consumer::default();
        con.fold(&ConversationWatcher::poll(&mut w).unwrap());
        con.fold(&ConversationWatcher::poll(&mut w).unwrap());
        assert_eq!(w.session_id(), "a2");
        assert_eq!(con.changes[0].2, SessionVia::Continuation);
        assert!(con.order.contains(&"a2-1".to_string()));
    }

    /// A cleared session resumed afterwards (`claude --resume`) is live
    /// again: the file it was cleared into began before its last line.
    #[test]
    fn a_session_written_after_its_clear_is_not_left_for_the_cleared_file() {
        let p = Project::new();
        p.append(
            "a",
            &[user("a", "a-1", 1, "hello a"), asst("a", "a-2", 2, "hi")],
        );
        let mut b = derived("b", "a", "clear");
        b.push(user("b", "b-1", 5, "hello b"));
        p.append("b", &b);
        p.append("a", &[user("a", "a-3", 100, "resumed: are you there")]);
        let mut w = p.watcher("a");
        let mut con = Consumer::default();
        con.drain(&mut w);
        p.append("a", &[asst("a", "a-4", 101, "yes, still here")]);
        con.drain(&mut w);
        assert_eq!(w.session_id(), "a");
        assert!(con.changes.is_empty(), "{:?}", con.changes);
        assert_eq!(con.order, ["a-1", "a-2", "a-3", "a-4"]);

        // Cleared again, into a file that began after its last line: that
        // one is followed, not the earlier one.
        let mut c = derived("c", "a", "clear");
        c.push(user("c", "c-1", 200, "hello c"));
        p.append("c", &c);
        con.drain(&mut w);
        assert_eq!(w.session_id(), "c");
        assert_eq!(
            con.changes,
            [("a".to_string(), "c".to_string(), SessionVia::Clear)]
        );
        assert!(!con.order.contains(&"b-1".to_string()));
    }

    /// A file is followed once its first timestamped line is written:
    /// the record alone does not say when the file began.
    #[test]
    fn a_cleared_file_is_followed_once_it_says_when_it_began() {
        let p = Project::new();
        p.append("a", &[user("a", "a-1", 1, "hello a")]);
        let mut w = p.watcher("a");
        let mut con = Consumer::default();
        con.drain(&mut w);
        p.append("b", &derived("b", "a", "clear"));
        con.drain(&mut w);
        assert_eq!(w.session_id(), "a");
        p.append("b", &[user("b", "b-1", 5, "hello b")]);
        con.drain(&mut w);
        assert_eq!(w.session_id(), "b");
        assert_eq!(con.order, ["a-1", "b-1"]);
    }

    /// A watcher handed an old id that skips what is written lands on the
    /// live file with nothing replayed, and still says how it got there.
    #[test]
    fn skip_existing_skips_every_file_the_session_already_went_through() {
        let p = Project::new();
        p.append("a", &[user("a", "a-1", 1, "hello a")]);
        let mut b = derived("b", "a", "clear");
        b.push(user("b", "b-1", 5, "old b"));
        b.push(asst("b", "b-2", 6, "old b reply"));
        p.append("b", &b);
        // b rotates into b2, which is cleared into c.
        p.append(
            "b2",
            &[
                user("b", "b2-b", 7, "bridge"),
                user("b2", "b2-1", 8, "old b2"),
            ],
        );
        let mut c = derived("c", "b2", "clear");
        c.push(user("c", "c-1", 9, "old c"));
        c.push(call(
            "c",
            "c-2",
            10,
            "cb",
            "Bash",
            serde_json::json!({"command":"sleep 999","run_in_background":true}),
        ));
        c.push(result(
            "c",
            "c-3",
            11,
            "cb",
            "Command running in background with ID: b9. Output",
            serde_json::json!({"backgroundTaskId":"b9"}),
        ));
        p.append("c", &c);

        let mut w = p.watcher("a");
        let skipped = w.skip_existing().unwrap();
        assert_eq!(skipped, 8, "every entry of the four files");
        assert_eq!(w.session_id(), "c");
        let mut con = Consumer::default();
        con.drain(&mut w);
        assert!(con.order.is_empty(), "nothing replayed: {:?}", con.log);
        assert_eq!(
            con.changes,
            [
                ("a".to_string(), "b".to_string(), SessionVia::Clear),
                ("b".to_string(), "b2".to_string(), SessionVia::Continuation),
                ("b2".to_string(), "c".to_string(), SessionVia::Clear),
            ]
        );

        // From now on: a new turn, and the end of work a skipped turn launched.
        p.append("c", &[
            user("c", "c-4", 20, "new in c"),
            note("c", "c-5", 21, "<task-id>b9</task-id>\n<tool-use-id>cb</tool-use-id>\n<status>completed</status>\n<summary>done</summary>"),
        ]);
        con.drain(&mut w);
        assert_eq!(con.order, ["c-4", "c-5"]);
        assert!(con.log.contains(&"UPD c-2".to_string()), "{:?}", con.log);

        // A change that happens while watching delivers the new file whole.
        let mut d = derived("d", "c", "clear");
        d.push(user("d", "d-1", 30, "hello d"));
        p.append("d", &d);
        con.drain(&mut w);
        assert_eq!(con.order, ["c-4", "c-5", "d-1"]);
        assert_eq!(con.changes.len(), 4);
    }

    /// Links that loop are not followed round: without the guard a poll
    /// would never return.
    #[test]
    fn links_that_loop_are_followed_once() {
        let p = Project::new();
        // Two files, each cleared from the other, at the same instant.
        let mut a = derived("a", "b", "clear");
        a.push(user("a", "a-1", 1, "a"));
        p.append("a", &a);
        let mut b = derived("b", "a", "clear");
        b.push(user("b", "b-1", 1, "b"));
        p.append("b", &b);
        // Two files, each a rotation of the other.
        p.append(
            "x",
            &[user("y", "x-b", 1, "bridge"), user("x", "x-1", 2, "x")],
        );
        p.append(
            "y",
            &[user("x", "y-b", 1, "bridge"), user("y", "y-1", 2, "y")],
        );
        // A file cleared from itself, and links that are not followed.
        let mut me = derived("me", "me", "clear");
        me.push(user("me", "me-1", 2, "me"));
        p.append("me", &me);
        let mut sub = derived("sub", "me", "subprocess");
        sub.push(user("sub", "sub-1", 3, "sub"));
        p.append("sub", &sub);
        let mut res = derived("res", "me", "resume");
        res.push(user("res", "res-1", 3, "res"));
        p.append("res", &res);

        for (start, end) in [("a", "b"), ("x", "y")] {
            let mut w = p.watcher(start);
            let mut con = Consumer::default();
            for _ in 0..5 {
                con.drain(&mut w);
            }
            assert_eq!(con.changes.len(), 1, "{:?}", con.changes);
            assert_eq!(w.session_id(), end);
        }
        let mut w = p.watcher("me");
        let mut con = Consumer::default();
        for _ in 0..5 {
            con.drain(&mut w);
        }
        assert!(con.changes.is_empty(), "{:?}", con.changes);
    }
}

const AGENT_END: &str = "<task-id>a1</task-id>\n<status>completed</status>\n<summary>Agent \"nap\" finished</summary>\n<result>done</result>";

fn agent_end_naming(call: &str) -> String {
    format!(
        "<task-id>a1</task-id>\n<tool-use-id>{call}</tool-use-id>\n<status>completed</status>\n<summary>Agent \"nap\" finished</summary>\n<result>done</result>"
    )
}

/// Seen in two real transcripts: a run that never reported is resumed,
/// and its end, queued while the agent was busy, is written after the
/// resume but stamped with the time it was queued, before the resume was
/// called. It names only the task. It cannot be the resumed run's, which
/// had not started then: it says how the first run ended, and the resumed
/// run runs on until its own end.
#[test]
fn a_queued_end_stamped_before_the_resume_is_the_earlier_run_s() {
    let s = "s";
    let mut lines = vec![user(s, "e1", 1, "go")];
    lines.extend(agent_launch(s, 2, "c1"));
    lines.extend(agent_resume(s, 20, "c2"));
    lines.push(note(s, "n2", 15, AGENT_END));
    let got = bg(&view(&lines));
    assert_eq!(
        got["c1"], "Some(Completed) reports=0 waiting=false",
        "{got:?}"
    );
    assert_eq!(got["c2"], "None reports=0 waiting=false", "{got:?}");
    lines.push(note(s, "n3", 60, &agent_end_naming("c2")));
    let got = bg(&view(&lines));
    assert_eq!(
        got["c2"], "Some(Completed) reports=0 waiting=false",
        "the resumed run's own end: {got:?}"
    );
}

/// The resumed run has reported, but news stamped before it was resumed
/// is not its: the earlier run whose news named its call has it.
#[test]
fn news_stamped_before_a_run_began_skips_that_run_though_it_has_reported() {
    let s = "s";
    let mut lines = vec![user(s, "e1", 1, "go")];
    lines.extend(agent_launch(s, 2, "c1"));
    lines.push(note(s, "n1", 10, &waiting_note("a1", Some("c1"))));
    lines.extend(agent_resume(s, 20, "c2"));
    lines.push(note(s, "n2", 30, &waiting_note("a1", Some("c2"))));
    lines.push(note(s, "n3", 15, AGENT_END));
    let got = bg(&view(&lines));
    assert_eq!(
        got["c1"], "Some(Completed) reports=1 waiting=false",
        "{got:?}"
    );
    assert_eq!(got["c2"], "None reports=1 waiting=true", "{got:?}");
}

/// News stamped at or after the resume is still the resumed run's where
/// nothing names a call: the time rules out only runs not yet begun.
#[test]
fn news_stamped_after_the_resume_still_goes_to_the_running_run() {
    let s = "s";
    let mut lines = vec![user(s, "e1", 1, "go")];
    lines.extend(agent_launch(s, 2, "c1"));
    lines.extend(agent_resume(s, 20, "c2"));
    lines.push(note(s, "n2", 20, AGENT_END));
    let got = bg(&view(&lines));
    assert_eq!(got["c1"], "Some(Ended) reports=0 waiting=false", "{got:?}");
    assert_eq!(
        got["c2"], "Some(Completed) reports=0 waiting=false",
        "{got:?}"
    );
}

/// `skip_existing` skips a bridge entry as the poll does: it links two
/// files and is no content, so the watcher holds no turn of it, and a
/// result written later for a call it carries updates no turn the
/// consumer was never sent.
#[cfg(feature = "watcher")]
#[test]
fn skip_existing_holds_no_turn_of_a_bridge_entry() {
    let p = Project::new();
    p.append("a", &[user("a", "a1", 1, "go")]);
    p.append(
        "b",
        &[
            call(
                "a",
                "b0",
                2,
                "x1",
                "Bash",
                serde_json::json!({"command":"ls"}),
            ),
            user("b", "b1", 3, "next"),
        ],
    );
    let mut w = p.watcher("a");
    w.skip_existing().unwrap();
    assert_eq!(w.session_id(), "b");
    p.append(
        "b",
        &[result("b", "b2", 4, "x1", "out", serde_json::json!({}))],
    );
    let mut c = Consumer::default();
    c.drain(&mut w);
    assert!(
        !c.turns.contains_key("b0"),
        "a bridge entry is never a turn: {:?}",
        c.log
    );
}
