//! Reads the three `agy` 1.4.8 stores under `test-fixtures/antigravity/`
//! (captured for PR #387) and checks the decoded conversation against the
//! JSON envelope `agy` printed for each run, as recorded in
//! `test-fixtures/antigravity/SOURCE.md`.

use std::fs;
use std::path::Path;
use tempfile::TempDir;
use toolpath::v1::Path as ToolPath;
use toolpath_antigravity::{
    AntigravityConvo, Conversation, PathResolver, StepBody,
    derive::{DeriveConfig, derive_path},
    to_view,
    types::step_status,
};
use toolpath_convo::{ConversationView, Role, ToolCategory, Turn};

const PLAIN_ID: &str = "752ac59f-6c6f-4fa0-8b63-0cb0b2466125";
const TOOL_ID: &str = "aa79cad9-c443-4070-9c84-f6df6d3920b2";
const MULTI_ID: &str = "299f4ce3-f4ee-404d-a950-d2a5bbeae09d";

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// A copy of fixture `name`'s `antigravity-cli` directory and a manager over
/// it. The fixtures are WAL-mode databases, and SQLite creates `-shm` and
/// `-wal` files beside a WAL database even on a read-only open, so tests
/// read a copy, never the committed files.
fn fixture_store(name: &str) -> (TempDir, AntigravityConvo) {
    let src = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../test-fixtures/antigravity")
        .join(name)
        .join("antigravity-cli");
    let tmp = TempDir::new().unwrap();
    copy_dir(&src, tmp.path());
    let manager =
        AntigravityConvo::with_resolver(PathResolver::new().with_antigravity_dir(tmp.path()));
    (tmp, manager)
}

fn read_fixture(name: &str, id: &str) -> (TempDir, Conversation) {
    let (tmp, manager) = fixture_store(name);
    let convo = manager
        .read_session(id)
        .unwrap_or_else(|e| panic!("read {name}/{id}: {e}"));
    (tmp, convo)
}

fn turns(view: &ConversationView) -> Vec<&Turn> {
    view.turns().collect()
}

fn texts(view: &ConversationView) -> Vec<(Role, &str)> {
    view.turns()
        .map(|t| (t.role.clone(), t.text.as_str()))
        .collect()
}

/// `(input_tokens, output_tokens)` of the view's total.
fn total_tokens(view: &ConversationView) -> (Option<u32>, Option<u32>) {
    let total = view.total_usage.as_ref().expect("a total usage");
    (total.input_tokens, total.output_tokens)
}

#[test]
fn plain_reads_the_prompt_and_the_envelope_response() {
    let (_tmp, convo) = read_fixture("plain", PLAIN_ID);
    let view = to_view(&convo);
    // Envelope response "hello world test\n"; the store holds it without the
    // trailing newline.
    assert_eq!(
        texts(&view),
        [
            (Role::User, "Reply with exactly: hello world test"),
            (Role::Assistant, "hello world test"),
        ]
    );
    assert!(turns(&view)[1].tool_uses.is_empty());
    assert_eq!(turns(&view)[1].model.as_deref(), Some("gemini-3.6-flash"));
}

#[test]
fn plain_usage_sums_to_the_envelope() {
    let (_tmp, convo) = read_fixture("plain", PLAIN_ID);
    // Envelope usage: input_tokens 6787, output_tokens 3, thinking_tokens 0.
    assert_eq!(total_tokens(&to_view(&convo)), (Some(6787), Some(3)));
}

#[test]
fn plain_retry_errors_are_error_message_events_in_place() {
    let (_tmp, convo) = read_fixture("plain", PLAIN_ID);
    // The envelope reports a 503 on "attempt 8": steps 1 to 8 are type-17
    // error steps between the prompt and the answer.
    assert_eq!(convo.steps.len(), 10);
    assert!(convo.steps.iter().all(|s| s.status == step_status::DONE));
    for step in &convo.steps[1..9] {
        assert!(
            matches!(step.body, StepBody::Unknown { step_type: 17 }),
            "{step:?}"
        );
    }
    let view = to_view(&convo);
    let events: Vec<_> = view.events().collect();
    assert_eq!(events.len(), 8);
    assert!(events.iter().all(|e| e.event_type == "step.error_message"));
    assert!(events.iter().all(|e| e.data.is_empty()));
    assert_eq!(events[0].parent_id.as_deref(), Some("step-0"));
    assert_eq!(turns(&view)[1].parent_id.as_deref(), Some("step-8"));
}

#[test]
fn tool_reads_the_call_its_result_and_the_envelope_response() {
    let (_tmp, convo) = read_fixture("tool", TOOL_ID);
    let view = to_view(&convo);
    // Envelope response "42\n". The first planner step carries only the
    // call, so it is an assistant turn with empty text.
    assert_eq!(
        texts(&view),
        [
            (
                Role::User,
                "Read the file notes.txt using your file tool, then reply with exactly the magic number you found."
            ),
            (Role::Assistant, ""),
            (Role::Assistant, "42"),
        ]
    );

    let calls = &turns(&view)[1].tool_uses;
    assert_eq!(calls.len(), 1, "{calls:#?}");
    let call = &calls[0];
    assert_eq!(call.id, "call_3224498316111951635");
    assert_eq!(call.name, "read_file");
    assert_eq!(call.category, Some(ToolCategory::FileRead));
    assert_eq!(
        call.input,
        serde_json::json!({"Path": "/tmp/agy/tool/work/notes.txt"})
    );
    let result = call.result.as_ref().expect("the read_file result");
    assert_eq!(
        result.content,
        "Showing lines 1-1 of 1\n1: the magic number is 42"
    );
    assert!(!result.is_error);
    assert!(turns(&view)[2].tool_uses.is_empty());
}

#[test]
fn tool_usage_sums_to_the_envelope() {
    let (_tmp, convo) = read_fixture("tool", TOOL_ID);
    let view = to_view(&convo);
    // Envelope usage: input_tokens 13715, output_tokens 29, thinking_tokens 0,
    // spread over the two planner steps.
    let per_turn: Vec<_> = view
        .turns()
        .filter_map(|t| t.token_usage.as_ref())
        .map(|u| (u.input_tokens, u.output_tokens))
        .collect();
    assert_eq!(per_turn, [(Some(6798), Some(27)), (Some(6917), Some(2))]);
    assert_eq!(total_tokens(&view), (Some(13715), Some(29)));
}

#[test]
fn multi_reads_the_answered_turn_and_the_unanswered_second_prompt() {
    let (_tmp, convo) = read_fixture("multi", MULTI_ID);
    let view = to_view(&convo);
    // Envelope response for turn 1: "Got it! I'll remember that your
    // favorite color is teal.\n". The second prompt was written before its
    // generation hit the 429 that SOURCE.md describes, followed by the
    // restart notice and one type-17 error step.
    let texts = texts(&view);
    assert_eq!(texts.len(), 4, "{texts:#?}");
    assert_eq!(
        texts[..3],
        [
            (Role::User, "My favorite color is teal. Remember that."),
            (
                Role::Assistant,
                "Got it! I'll remember that your favorite color is teal."
            ),
            (
                Role::User,
                "What is my favorite color? Reply with just the color word."
            ),
        ]
    );
    assert_eq!(texts[3].0, Role::System);
    let events: Vec<_> = view.events().collect();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].id, "step-4");
    assert_eq!(events[0].event_type, "step.error_message");
}

#[test]
fn multi_usage_sums_to_the_envelope() {
    let (_tmp, convo) = read_fixture("multi", MULTI_ID);
    // Envelope usage: input_tokens 6785, output_tokens 14, thinking_tokens 0.
    // The failed generation has a `gen_metadata` row with no usage.
    assert_eq!(convo.gen_metadata.len(), 2);
    assert!(convo.gen_metadata[1].usage.is_none());
    assert_eq!(total_tokens(&to_view(&convo)), (Some(6785), Some(14)));
}

#[test]
fn fixtures_list_through_the_session_listing() {
    for (name, id) in [("plain", PLAIN_ID), ("tool", TOOL_ID), ("multi", MULTI_ID)] {
        let (_tmp, manager) = fixture_store(name);
        let sessions = manager.list_sessions().unwrap();
        assert_eq!(sessions.len(), 1, "{name}");
        let meta = &sessions[0];
        assert_eq!(meta.id, id);
        assert_eq!(
            meta.working_dir.as_deref(),
            Some(format!("/tmp/agy/{name}/work").as_str())
        );
        assert!(!meta.is_subagent);
    }
}

/// `(input, output, cache_read, thinking)` summed over every step's
/// `model_usage`.
fn step_usage(convo: &Conversation) -> (u64, u64, u64, u64) {
    let mut sum = (0, 0, 0, 0);
    for u in convo
        .steps
        .iter()
        .filter_map(|s| s.metadata.model_usage.as_ref())
    {
        sum.0 += u.input_tokens.unwrap_or(0);
        sum.1 += u.output_tokens.unwrap_or(0);
        sum.2 += u.cache_read_tokens.unwrap_or(0);
        sum.3 += u.thinking_output_tokens.unwrap_or(0);
    }
    sum
}

/// `(input, output, cache_read, thinking)` summed over every `gen_metadata`
/// row's usage.
fn gen_metadata_usage(convo: &Conversation) -> (u64, u64, u64, u64) {
    let mut sum = (0, 0, 0, 0);
    for u in convo.gen_metadata.iter().filter_map(|g| g.usage.as_ref()) {
        sum.0 += u.input_tokens.unwrap_or(0);
        sum.1 += u.output_tokens.unwrap_or(0);
        sum.2 += u.cache_read_tokens.unwrap_or(0);
        sum.3 += u.thinking_output_tokens.unwrap_or(0);
    }
    sum
}

/// `(input, output, cache_read)` summed over the `token_usage` of every
/// `conversation.append` change in the path.
fn path_usage(path: &ToolPath) -> (u64, u64, u64) {
    let field = |u: &serde_json::Value, key: &str| u.get(key).and_then(|v| v.as_u64()).unwrap_or(0);
    let mut sum = (0, 0, 0);
    for change in path.steps.iter().flat_map(|s| s.change.values()) {
        if let Some(sc) = &change.structural
            && sc.change_type == "conversation.append"
            && let Some(u) = sc.extra.get("token_usage")
        {
            sum.0 += field(u, "input_tokens");
            sum.1 += field(u, "output_tokens");
            sum.2 += field(u, "cache_read_tokens");
        }
    }
    sum
}

#[test]
fn step_usage_matches_gen_metadata_and_the_derived_path() {
    for (name, id) in [("plain", PLAIN_ID), ("tool", TOOL_ID), ("multi", MULTI_ID)] {
        let (_tmp, convo) = read_fixture(name, id);
        let steps = step_usage(&convo);
        assert_eq!(steps, gen_metadata_usage(&convo), "{name}");
        let path = derive_path(&convo, &DeriveConfig::default());
        assert_eq!(path_usage(&path), (steps.0, steps.1, steps.2), "{name}");
    }
}
