//! Generate a clean, self-contained SQLite test fixture at
//! `test-fixtures/antigravity/convo.db` with no local config or system prompts.

use chrono::{TimeZone, Utc};
use std::path::PathBuf;
use toolpath_antigravity::{
    Conversation, DiffLine, FileEditResult, GenMetadata, ModelUsage, Step, StepBody, StepMetadata,
    ToolCall, ToolStepResult, TrajectoryMetadata, TypedToolResult,
    types::{
        DEFAULT_PROJECT_ID, DEFAULT_TRAJECTORY_SOURCE, DEFAULT_TRAJECTORY_TYPE, diff_line_tag,
        file_edit_kind, step_source, step_status, step_type,
    },
    write_conversation_db_overwrite,
};

fn main() {
    let out = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("test-fixtures/antigravity/convo.db"));

    let t = |sec: u32| Utc.with_ymd_and_hms(2026, 11, 28, 10, 0, sec).unwrap();
    let conv_id = "00000000-0000-4000-8000-000000000001".to_string();

    let c_shell = ToolCall {
        id: "call_001".into(),
        name: "run_command".into(),
        arguments_json: r#"{"CommandLine":"ls -la","WaitMsBeforeAsync":5000}"#.into(),
    };
    let c_write = ToolCall {
        id: "call_002".into(),
        name: "write_file".into(),
        arguments_json: r#"{"Path":"/tmp/elicit/greet.txt","Content":"hello\nworld\n"}"#.into(),
    };
    let c_read = ToolCall {
        id: "call_003".into(),
        name: "read_file".into(),
        arguments_json: r#"{"Path":"/tmp/elicit/greet.txt"}"#.into(),
    };
    let c_edit = ToolCall {
        id: "call_004".into(),
        name: "edit_file".into(),
        arguments_json:
            r#"{"Path":"/tmp/elicit/greet.txt","Target":"world","Replacement":"antigravity"}"#
                .into(),
    };
    let c_err = ToolCall {
        id: "call_005".into(),
        name: "read_file".into(),
        arguments_json: r#"{"Path":"/tmp/elicit/does-not-exist.txt"}"#.into(),
    };

    let convo = Conversation {
        id: conv_id.clone(),
        trajectory_id: "00000000-0000-4000-8000-000000000002".into(),
        trajectory_type: DEFAULT_TRAJECTORY_TYPE,
        source: DEFAULT_TRAJECTORY_SOURCE,
        metadata: TrajectoryMetadata {
            workspace_uris: vec!["file:///tmp/elicit".into()],
            created_at: Some(t(0)),
            parent_conversation_id: None,
            root_conversation_id: Some(conv_id),
            nesting_depth: 0,
            project_id: Some(DEFAULT_PROJECT_ID.into()),
        },
        steps: vec![
            Step {
                idx: 0,
                step_type: step_type::USER_INPUT,
                status: step_status::DONE,
                metadata: StepMetadata {
                    created_at: Some(t(0)),
                    source: Some(step_source::USER),
                    ..Default::default()
                },
                error_details: None,
                body: StepBody::UserInput {
                    text: "Inspect the directory, create greet.txt, read and edit it, and try reading a missing file.".into(),
                },
            },
            Step {
                idx: 1,
                step_type: step_type::PLANNER_RESPONSE,
                status: step_status::DONE,
                metadata: StepMetadata {
                    created_at: Some(t(2)),
                    source: Some(step_source::MODEL),
                    model_usage: Some(ModelUsage {
                        model: Some(1532),
                        input_tokens: Some(1100),
                        output_tokens: Some(90),
                        cache_write_tokens: None,
                        cache_read_tokens: None,
                        thinking_output_tokens: Some(30),
                        response_output_tokens: Some(60),
                    }),
                    generator_model: Some(1532),
                    ..Default::default()
                },
                error_details: None,
                body: StepBody::PlannerResponse {
                    response: "Listing the workspace and creating greet.txt.".into(),
                    thinking: Some("First check the directory and create greet.txt.".into()),
                    tool_calls: vec![c_shell.clone(), c_write.clone()],
                },
            },
            Step {
                idx: 2,
                step_type: step_type::TOOL,
                status: step_status::DONE,
                metadata: StepMetadata {
                    created_at: Some(t(4)),
                    source: Some(step_source::MODEL),
                    tool_call: Some(c_shell),
                    ..Default::default()
                },
                error_details: None,
                body: StepBody::Tool {
                    args: vec![("CommandLine".into(), "ls -la".into())],
                    result: Some(ToolStepResult {
                        text: Some("Command exited with code 0.\nOutput:\ntotal 0\n".into()),
                        typed: None,
                    }),
                },
            },
            Step {
                idx: 3,
                step_type: step_type::TOOL,
                status: step_status::DONE,
                metadata: StepMetadata {
                    created_at: Some(t(5)),
                    source: Some(step_source::MODEL),
                    tool_call: Some(c_write),
                    ..Default::default()
                },
                error_details: None,
                body: StepBody::Tool {
                    args: vec![
                        ("Path".into(), "/tmp/elicit/greet.txt".into()),
                        ("Content".into(), "hello\nworld\n".into()),
                    ],
                    result: Some(ToolStepResult {
                        text: Some("Created file.".into()),
                        typed: Some(TypedToolResult::FileEdit(FileEditResult {
                            kind: file_edit_kind::CREATE,
                            path: "/tmp/elicit/greet.txt".into(),
                            lines: vec![
                                DiffLine {
                                    text: "hello".into(),
                                    tag: diff_line_tag::ADDED,
                                },
                                DiffLine {
                                    text: "world".into(),
                                    tag: diff_line_tag::ADDED,
                                },
                            ],
                        })),
                    }),
                },
            },
            Step {
                idx: 4,
                step_type: step_type::PLANNER_RESPONSE,
                status: step_status::DONE,
                metadata: StepMetadata {
                    created_at: Some(t(8)),
                    source: Some(step_source::MODEL),
                    model_usage: Some(ModelUsage {
                        model: Some(1532),
                        input_tokens: Some(450),
                        output_tokens: Some(80),
                        cache_write_tokens: None,
                        cache_read_tokens: Some(900),
                        thinking_output_tokens: Some(20),
                        response_output_tokens: Some(60),
                    }),
                    generator_model: Some(1532),
                    ..Default::default()
                },
                error_details: None,
                body: StepBody::PlannerResponse {
                    response: "Reading and updating greet.txt, and checking the missing file.".into(),
                    thinking: Some("Now read, edit, and trigger the missing-file error.".into()),
                    tool_calls: vec![c_read.clone(), c_edit.clone(), c_err.clone()],
                },
            },
            Step {
                idx: 5,
                step_type: step_type::TOOL,
                status: step_status::DONE,
                metadata: StepMetadata {
                    created_at: Some(t(9)),
                    source: Some(step_source::MODEL),
                    tool_call: Some(c_read),
                    ..Default::default()
                },
                error_details: None,
                body: StepBody::Tool {
                    args: vec![("Path".into(), "/tmp/elicit/greet.txt".into())],
                    result: Some(ToolStepResult {
                        text: Some("1: hello\n2: world\n".into()),
                        typed: None,
                    }),
                },
            },
            Step {
                idx: 6,
                step_type: step_type::TOOL,
                status: step_status::DONE,
                metadata: StepMetadata {
                    created_at: Some(t(10)),
                    source: Some(step_source::MODEL),
                    tool_call: Some(c_edit),
                    ..Default::default()
                },
                error_details: None,
                body: StepBody::Tool {
                    args: vec![
                        ("Path".into(), "/tmp/elicit/greet.txt".into()),
                        ("Target".into(), "world".into()),
                        ("Replacement".into(), "antigravity".into()),
                    ],
                    result: Some(ToolStepResult {
                        text: Some("Edited file.".into()),
                        typed: Some(TypedToolResult::FileEdit(FileEditResult {
                            kind: file_edit_kind::MODIFY,
                            path: "/tmp/elicit/greet.txt".into(),
                            lines: vec![
                                DiffLine {
                                    text: "hello".into(),
                                    tag: diff_line_tag::UNCHANGED,
                                },
                                DiffLine {
                                    text: "world".into(),
                                    tag: diff_line_tag::REMOVED,
                                },
                                DiffLine {
                                    text: "antigravity".into(),
                                    tag: diff_line_tag::ADDED,
                                },
                            ],
                        })),
                    }),
                },
            },
            Step {
                idx: 7,
                step_type: step_type::TOOL,
                status: step_status::ERROR,
                metadata: StepMetadata {
                    created_at: Some(t(11)),
                    source: Some(step_source::MODEL),
                    tool_call: Some(c_err),
                    ..Default::default()
                },
                error_details: Some("File not found: /tmp/elicit/does-not-exist.txt".into()),
                body: StepBody::Tool {
                    args: vec![("Path".into(), "/tmp/elicit/does-not-exist.txt".into())],
                    result: None,
                },
            },
            Step {
                idx: 8,
                step_type: step_type::PLANNER_RESPONSE,
                status: step_status::DONE,
                metadata: StepMetadata {
                    created_at: Some(t(14)),
                    source: Some(step_source::MODEL),
                    model_usage: Some(ModelUsage {
                        model: Some(1532),
                        input_tokens: Some(300),
                        output_tokens: Some(45),
                        cache_write_tokens: None,
                        cache_read_tokens: Some(1200),
                        thinking_output_tokens: None,
                        response_output_tokens: Some(45),
                    }),
                    generator_model: Some(1532),
                    ..Default::default()
                },
                error_details: None,
                body: StepBody::PlannerResponse {
                    response: "Summary: created and updated greet.txt; confirmed missing file returns an error.".into(),
                    thinking: None,
                    tool_calls: vec![],
                },
            },
        ],
        gen_metadata: vec![
            GenMetadata {
                idx: 0,
                step_indices: vec![1],
                model_enum: Some(1532),
                model_id: Some("gemini-4-neon".into()),
                model_display_name: Some("Gemini 4 Neon (High)".into()),
                usage: None,
            },
            GenMetadata {
                idx: 1,
                step_indices: vec![4],
                model_enum: Some(1532),
                model_id: Some("gemini-4-neon".into()),
                model_display_name: Some("Gemini 4 Neon (High)".into()),
                usage: None,
            },
            GenMetadata {
                idx: 2,
                step_indices: vec![8],
                model_enum: Some(1532),
                model_id: Some("gemini-4-neon".into()),
                model_display_name: Some("Gemini 4 Neon (High)".into()),
                usage: None,
            },
        ],
        title: None,
        subagents: vec![],
        db_path: None,
    };

    write_conversation_db_overwrite(&convo, &out).expect("write fixture db");
    eprintln!("Wrote fixture to {}", out.display());
}
