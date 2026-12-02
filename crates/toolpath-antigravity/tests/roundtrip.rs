use chrono::{TimeZone, Utc};
use tempfile::TempDir;
use toolpath::v1::{Graph, PATH_KIND_AGENT_CODING_SESSION};
use toolpath_antigravity::{
    AntigravityConvo, AntigravityError, AntigravityProjector, CHECKPOINT_EVENT_TYPE,
    CHECKPOINT_SUMMARY_KEY, CheckpointBody, Conversation, ConversationReader, DECODE_ERROR_KEY,
    DiffLine, FileEditResult, GenMetadata, InvokeSubagentResult, ModelUsage, PathResolver, Step,
    StepBody, StepMetadata, ToolCall, ToolStepResult, TrajectoryMetadata, TypedToolResult,
    derive::{DeriveConfig, derive_path},
    to_view,
    types::{
        DEFAULT_PROJECT_ID, DEFAULT_TRAJECTORY_SOURCE, DEFAULT_TRAJECTORY_TYPE, diff_line_tag,
        file_edit_kind, step_source, step_status, step_type,
    },
    write_conversation_db, write_conversation_tree,
};
use toolpath_convo::{ConversationProjector, Item, Role, extract_conversation};

fn build_rich_conversation() -> Conversation {
    let t0 = Utc.with_ymd_and_hms(2026, 11, 28, 10, 0, 0).unwrap();
    let t1 = Utc.with_ymd_and_hms(2026, 11, 28, 10, 0, 5).unwrap();
    let t2 = Utc.with_ymd_and_hms(2026, 11, 28, 10, 0, 10).unwrap();
    let t3 = Utc.with_ymd_and_hms(2026, 11, 28, 10, 0, 15).unwrap();
    let t4 = Utc.with_ymd_and_hms(2026, 11, 28, 10, 0, 20).unwrap();

    let parent_id = "11111111-1111-4111-8111-111111111111".to_string();
    let child_id = "22222222-2222-4222-8222-222222222222".to_string();

    let child = Conversation {
        id: child_id.clone(),
        trajectory_id: "33333333-3333-4333-8333-333333333333".into(),
        trajectory_type: DEFAULT_TRAJECTORY_TYPE,
        source: DEFAULT_TRAJECTORY_SOURCE,
        metadata: TrajectoryMetadata {
            workspace_uris: vec!["file:///work/demo".into()],
            created_at: Some(t2),
            parent_conversation_id: Some(parent_id.clone()),
            root_conversation_id: Some(parent_id.clone()),
            nesting_depth: 1,
            project_id: Some(DEFAULT_PROJECT_ID.into()),
        },
        steps: vec![
            Step {
                idx: 0,
                step_type: step_type::SYSTEM_MESSAGE,
                status: step_status::DONE,
                metadata: StepMetadata {
                    created_at: Some(t2),
                    source: Some(step_source::SYSTEM),
                    ..Default::default()
                },
                error_details: None,
                body: StepBody::SystemMessage {
                    text: "Subagent task: count files".into(),
                    message_kind: Some("agent_message".into()),
                },
            },
            Step {
                idx: 1,
                step_type: step_type::PLANNER_RESPONSE,
                status: step_status::DONE,
                metadata: StepMetadata {
                    created_at: Some(t3),
                    source: Some(step_source::MODEL),
                    model_usage: Some(ModelUsage {
                        model: Some(1320),
                        input_tokens: Some(400),
                        output_tokens: Some(40),
                        cache_write_tokens: None,
                        cache_read_tokens: Some(100),
                        thinking_output_tokens: Some(10),
                        response_output_tokens: Some(30),
                    }),
                    generator_model: Some(1320),
                    ..Default::default()
                },
                error_details: None,
                body: StepBody::PlannerResponse {
                    response: "There are 3 files.".into(),
                    thinking: Some("Counting files in workspace".into()),
                    tool_calls: vec![],
                },
            },
        ],
        gen_metadata: vec![GenMetadata {
            idx: 0,
            step_indices: vec![1],
            model_enum: Some(1320),
            model_id: Some("gemini-3.8-flash-n".into()),
            model_display_name: Some("Gemini 3.8 Flash (Low)".into()),
            usage: Some(ModelUsage {
                model: Some(1320),
                input_tokens: Some(400),
                output_tokens: Some(40),
                cache_write_tokens: None,
                cache_read_tokens: Some(100),
                thinking_output_tokens: Some(10),
                response_output_tokens: Some(30),
            }),
        }],
        title: None,
        subagents: vec![],
        db_path: None,
    };

    let write_call = ToolCall {
        id: "call_1".into(),
        name: "write_file".into(),
        arguments_json: r#"{"Path":"/work/demo/hello.rs","Content":"fn main() {}\n"}"#.into(),
    };
    let err_call = ToolCall {
        id: "call_2".into(),
        name: "read_file".into(),
        arguments_json: r#"{"Path":"/work/demo/missing.rs"}"#.into(),
    };
    let sub_call = ToolCall {
        id: "call_3".into(),
        name: "invoke_subagent".into(),
        arguments_json: r#"{"TypeName":"research","Role":"Counter","Prompt":"count files"}"#.into(),
    };

    Conversation {
        id: parent_id.clone(),
        trajectory_id: "44444444-4444-4444-8444-444444444444".into(),
        trajectory_type: DEFAULT_TRAJECTORY_TYPE,
        source: DEFAULT_TRAJECTORY_SOURCE,
        metadata: TrajectoryMetadata {
            workspace_uris: vec!["file:///work/demo".into()],
            created_at: Some(t0),
            parent_conversation_id: None,
            root_conversation_id: Some(parent_id),
            nesting_depth: 0,
            project_id: Some(DEFAULT_PROJECT_ID.into()),
        },
        steps: vec![
            Step {
                idx: 0,
                step_type: step_type::USER_INPUT,
                status: step_status::DONE,
                metadata: StepMetadata {
                    created_at: Some(t0),
                    source: Some(step_source::USER),
                    ..Default::default()
                },
                error_details: None,
                body: StepBody::UserInput {
                    text: "Create hello.rs, try reading missing.rs, and delegate file count."
                        .into(),
                },
            },
            Step {
                idx: 1,
                step_type: step_type::SYSTEM_MESSAGE,
                status: step_status::DONE,
                metadata: StepMetadata {
                    created_at: Some(t0),
                    source: Some(step_source::SYSTEM),
                    ..Default::default()
                },
                error_details: None,
                body: StepBody::SystemMessage {
                    text: "Hook reminder".into(),
                    message_kind: Some("hook_json_SessionStart".into()),
                },
            },
            Step {
                idx: 2,
                step_type: step_type::PLANNER_RESPONSE,
                status: step_status::DONE,
                metadata: StepMetadata {
                    created_at: Some(t1),
                    source: Some(step_source::MODEL),
                    model_usage: Some(ModelUsage {
                        model: Some(1532),
                        input_tokens: Some(1200),
                        output_tokens: Some(150),
                        cache_write_tokens: Some(50),
                        cache_read_tokens: Some(300),
                        thinking_output_tokens: Some(40),
                        response_output_tokens: Some(110),
                    }),
                    generator_model: Some(1532),
                    ..Default::default()
                },
                error_details: None,
                body: StepBody::PlannerResponse {
                    response: "Running tools now.".into(),
                    thinking: Some("I should write hello.rs first.".into()),
                    tool_calls: vec![write_call.clone(), err_call.clone(), sub_call.clone()],
                },
            },
            Step {
                idx: 3,
                step_type: step_type::TOOL,
                status: step_status::DONE,
                metadata: StepMetadata {
                    created_at: Some(t2),
                    source: Some(step_source::MODEL),
                    tool_call: Some(write_call),
                    ..Default::default()
                },
                error_details: None,
                body: StepBody::Tool {
                    args: vec![
                        ("Path".into(), "/work/demo/hello.rs".into()),
                        ("Content".into(), "fn main() {}\n".into()),
                    ],
                    result: Some(ToolStepResult {
                        text: Some("Created file.".into()),
                        typed: Some(TypedToolResult::FileEdit(FileEditResult {
                            kind: file_edit_kind::CREATE,
                            path: "/work/demo/hello.rs".into(),
                            lines: vec![DiffLine {
                                text: "fn main() {}".into(),
                                tag: diff_line_tag::ADDED,
                            }],
                        })),
                    }),
                },
            },
            Step {
                idx: 4,
                step_type: step_type::TOOL,
                status: step_status::ERROR,
                metadata: StepMetadata {
                    created_at: Some(t2),
                    source: Some(step_source::MODEL),
                    tool_call: Some(err_call),
                    ..Default::default()
                },
                error_details: Some("ENOENT: no such file".into()),
                body: StepBody::Tool {
                    args: vec![("Path".into(), "/work/demo/missing.rs".into())],
                    result: None,
                },
            },
            Step {
                idx: 5,
                step_type: step_type::TOOL,
                status: step_status::DONE,
                metadata: StepMetadata {
                    created_at: Some(t3),
                    source: Some(step_source::MODEL),
                    tool_call: Some(sub_call),
                    ..Default::default()
                },
                error_details: None,
                body: StepBody::Tool {
                    args: vec![("Prompt".into(), "count files".into())],
                    result: Some(ToolStepResult {
                        text: Some("Subagent reported 3 files.".into()),
                        typed: Some(TypedToolResult::InvokeSubagent(InvokeSubagentResult {
                            agent_type: Some("research".into()),
                            role: Some("Counter".into()),
                            prompt: Some("count files".into()),
                            child_conversation_id: child_id,
                        })),
                    }),
                },
            },
            Step {
                idx: 6,
                step_type: step_type::PLANNER_RESPONSE,
                status: step_status::DONE,
                metadata: StepMetadata {
                    created_at: Some(t4),
                    source: Some(step_source::MODEL),
                    model_usage: Some(ModelUsage {
                        model: Some(1532),
                        input_tokens: Some(800),
                        output_tokens: Some(60),
                        cache_write_tokens: None,
                        cache_read_tokens: Some(900),
                        thinking_output_tokens: None,
                        response_output_tokens: Some(60),
                    }),
                    generator_model: Some(1532),
                    ..Default::default()
                },
                error_details: None,
                body: StepBody::PlannerResponse {
                    response: "All done.".into(),
                    thinking: None,
                    tool_calls: vec![],
                },
            },
        ],
        gen_metadata: vec![
            GenMetadata {
                idx: 0,
                step_indices: vec![2],
                model_enum: Some(1532),
                model_id: Some("gemini-4-neon".into()),
                model_display_name: Some("Gemini 4 Neon (High)".into()),
                usage: None,
            },
            GenMetadata {
                idx: 1,
                step_indices: vec![6],
                model_enum: Some(1532),
                model_id: Some("gemini-4-neon".into()),
                model_display_name: Some("Gemini 4 Neon (High)".into()),
                usage: None,
            },
        ],
        title: Some("Demo Antigravity Session".into()),
        subagents: vec![child],
        db_path: None,
    }
}

#[test]
fn full_sqlite_to_path_to_sqlite_roundtrip_and_survival() {
    let dir1 = TempDir::new().unwrap();
    let root1 = dir1.path().join(".gemini/antigravity-cli");
    let conv_dir1 = root1.join("conversations");
    let ann_dir1 = root1.join("annotations");
    std::fs::create_dir_all(&ann_dir1).unwrap();

    let orig = build_rich_conversation();
    std::fs::write(
        ann_dir1.join(format!("{}.pbtxt", orig.id)),
        "title:\"Demo Antigravity Session\"\n",
    )
    .unwrap();
    let written = write_conversation_tree(&orig, &conv_dir1).unwrap();
    assert_eq!(
        written.len(),
        2,
        "parent and child DBs must both be written"
    );

    // 1. Read via AntigravityConvo: top-level list hides child DB; read_session folds it.
    let mgr1 = AntigravityConvo::with_resolver(PathResolver::new().with_home(dir1.path()));
    let listed = mgr1.list_sessions().unwrap();
    assert_eq!(
        listed.len(),
        1,
        "sub-agent DB must not appear as top-level session"
    );
    assert_eq!(listed[0].id, orig.id);
    assert_eq!(listed[0].title.as_deref(), Some("Demo Antigravity Session"));
    assert_eq!(listed[0].working_dir.as_deref(), Some("/work/demo"));

    let read1 = mgr1.read_session(&orig.id).unwrap();
    assert_eq!(read1.subagents.len(), 1);
    assert_eq!(read1.title.as_deref(), Some("Demo Antigravity Session"));

    // 2. Native -> View -> Path -> JSON -> Path -> View
    let view1 = to_view(&read1);
    assert_eq!(
        view1.events().count(),
        0,
        "a conversation with no checkpoint or undecoded step yields no events"
    );
    assert_eq!(
        view1.base.as_ref().unwrap().working_dir.as_deref(),
        Some("/work/demo")
    );

    // View total includes parent (1200+800 in, 150+60 out) + child (400 in, 40 out).
    let tot = view1.total_usage.as_ref().unwrap();
    assert_eq!(tot.input_tokens, Some(2400));
    assert_eq!(tot.output_tokens, Some(250));
    assert_eq!(tot.cache_read_tokens, Some(1300));
    assert_eq!(tot.cache_write_tokens, Some(50));
    assert_eq!(tot.breakdowns["output"]["reasoning"], 50);

    let path = derive_path(&read1, &DeriveConfig::default());
    assert_eq!(
        path.meta.as_ref().unwrap().kind.as_deref(),
        Some(PATH_KIND_AGENT_CODING_SESSION)
    );
    assert_eq!(
        path.meta.as_ref().unwrap().title.as_deref(),
        Some("Demo Antigravity Session")
    );
    let doc = Graph::from_path(path);
    let json = doc.to_json().unwrap();
    let reparsed = Graph::from_json(&json).unwrap();
    let reparsed_path = reparsed.single_path().unwrap();

    // Path per-step token sum equals main-line spend (2000 in, 210 out);
    // nested sub-agent turns hold their own spend inside delegations.
    let extracted = extract_conversation(reparsed_path);

    // 3. Project from extracted view ONLY -> write new SQLite tree -> re-read -> view2
    let projected = AntigravityProjector::new().project(&extracted).unwrap();
    let dir2 = TempDir::new().unwrap();
    let root2 = dir2.path().join(".gemini/antigravity-cli");
    let conv_dir2 = root2.join("conversations");
    let written2 = write_conversation_tree(&projected, &conv_dir2).unwrap();
    assert_eq!(written2.len(), 2);

    let mgr2 = AntigravityConvo::with_resolver(PathResolver::new().with_home(dir2.path()));
    let read2 = mgr2.read_session(&orig.id).unwrap();
    let view2 = to_view(&read2);

    let turns1: Vec<_> = view1.turns().collect();
    let turns2: Vec<_> = view2.turns().collect();
    assert_eq!(turns1.len(), turns2.len());

    for (a, b) in turns1.iter().zip(turns2.iter()) {
        assert_eq!(a.role, b.role);
        assert_eq!(a.text, b.text);
        assert_eq!(a.thinking, b.thinking);
        assert_eq!(a.model, b.model);
        assert_eq!(a.timestamp, b.timestamp);
        assert_eq!(a.token_usage, b.token_usage);
        assert_eq!(a.tool_uses.len(), b.tool_uses.len());
        for (ta, tb) in a.tool_uses.iter().zip(b.tool_uses.iter()) {
            assert_eq!(ta.id, tb.id);
            assert_eq!(ta.name, tb.name);
            assert_eq!(ta.input, tb.input);
            assert_eq!(ta.category, tb.category);
            assert_eq!(
                ta.result.as_ref().map(|r| (&r.content, r.is_error)),
                tb.result.as_ref().map(|r| (&r.content, r.is_error))
            );
        }
        assert_eq!(a.file_mutations.len(), b.file_mutations.len());
        for (fa, fb) in a.file_mutations.iter().zip(b.file_mutations.iter()) {
            assert_eq!(fa.path, fb.path);
            assert_eq!(fa.operation, fb.operation);
            assert_eq!(fa.tool_id, fb.tool_id);
            assert_eq!(fa.raw_diff, fb.raw_diff);
        }
        assert_eq!(a.delegations.len(), b.delegations.len());
        for (da, db) in a.delegations.iter().zip(b.delegations.iter()) {
            assert_eq!(da.agent_id, db.agent_id);
            assert_eq!(da.prompt, db.prompt);
            assert_eq!(da.result, db.result);
            assert_eq!(da.turns.len(), db.turns.len());
            for (sta, stb) in da.turns.iter().zip(db.turns.iter()) {
                assert_eq!(sta.role, stb.role);
                assert_eq!(sta.text, stb.text);
                assert_eq!(sta.model, stb.model);
                assert_eq!(sta.token_usage, stb.token_usage);
            }
        }
        // Known losses asserted absent in 0.1.
        assert!(b.thinking_signature.is_none());
        assert!(b.stop_reason.is_none());
        assert!(b.provider.is_none());
    }

    // Known loss on native step: system message kind is dropped after projection.
    let sys_step = read2
        .steps
        .iter()
        .find(|s| matches!(s.body, StepBody::SystemMessage { .. }))
        .unwrap();
    if let StepBody::SystemMessage { message_kind, .. } = &sys_step.body {
        assert!(message_kind.is_none());
    }
}

#[test]
fn write_conversation_db_refuses_to_overwrite_existing() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("existing.db");
    let convo = build_rich_conversation();
    write_conversation_db(&convo, &db_path).unwrap();
    let err = write_conversation_db(&convo, &db_path).unwrap_err();
    assert!(matches!(err, AntigravityError::DatabaseAlreadyExists(_)));
}

#[test]
fn unknown_step_and_missing_tool_result_are_handled_gracefully() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("edge.db");
    let t0 = Utc.with_ymd_and_hms(2026, 11, 28, 12, 0, 0).unwrap();
    let convo = Conversation {
        id: "edge".into(),
        trajectory_id: "t-edge".into(),
        trajectory_type: DEFAULT_TRAJECTORY_TYPE,
        source: DEFAULT_TRAJECTORY_SOURCE,
        metadata: TrajectoryMetadata {
            workspace_uris: vec!["file:///tmp/ws".into()],
            created_at: Some(t0),
            ..Default::default()
        },
        steps: vec![
            Step {
                idx: 0,
                step_type: 999,
                status: step_status::DONE,
                metadata: StepMetadata {
                    created_at: Some(t0),
                    source: Some(step_source::SYSTEM),
                    ..Default::default()
                },
                error_details: None,
                body: StepBody::Unknown { step_type: 999 },
            },
            Step {
                idx: 1,
                step_type: step_type::PLANNER_RESPONSE,
                status: step_status::CANCELED,
                metadata: StepMetadata {
                    created_at: Some(t0),
                    source: Some(step_source::MODEL),
                    ..Default::default()
                },
                error_details: None,
                body: StepBody::PlannerResponse {
                    response: String::new(),
                    thinking: None,
                    tool_calls: vec![ToolCall {
                        id: "orphan_call".into(),
                        name: "run_command".into(),
                        arguments_json: r#"{"CommandLine":"ls"}"#.into(),
                    }],
                },
            },
        ],
        gen_metadata: vec![],
        title: None,
        subagents: vec![],
        db_path: None,
    };

    write_conversation_db(&convo, &db_path).unwrap();
    let read = ConversationReader::read_db(&db_path).unwrap();
    assert_eq!(read.steps.len(), 2);
    assert!(matches!(
        read.steps[0].body,
        StepBody::Unknown { step_type: 999 }
    ));

    let view = to_view(&read);
    let events: Vec<_> = view.events().collect();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event_type, "step.type_999");
    assert!(events[0].data.is_empty());
    let turns: Vec<_> = view.turns().collect();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].role, Role::Assistant);
    assert_eq!(turns[0].tool_uses.len(), 1);
    assert!(turns[0].tool_uses[0].result.is_none());
}

fn three_turn_conversation() -> Conversation {
    let t = |s| Utc.with_ymd_and_hms(2026, 12, 2, 9, 0, s).unwrap();
    let step = |idx: i64, step_type: i64, source: i64, body: StepBody| Step {
        idx,
        step_type,
        status: step_status::DONE,
        metadata: StepMetadata {
            created_at: Some(t(idx as u32)),
            source: Some(source),
            ..Default::default()
        },
        error_details: None,
        body,
    };
    let planner = |text: &str| StepBody::PlannerResponse {
        response: text.into(),
        thinking: None,
        tool_calls: Vec::new(),
    };
    Conversation {
        id: "corrupt".into(),
        trajectory_id: "t-corrupt".into(),
        trajectory_type: DEFAULT_TRAJECTORY_TYPE,
        source: DEFAULT_TRAJECTORY_SOURCE,
        metadata: TrajectoryMetadata {
            workspace_uris: vec!["file:///tmp/ws".into()],
            created_at: Some(t(0)),
            ..Default::default()
        },
        steps: vec![
            step(
                0,
                step_type::USER_INPUT,
                step_source::USER,
                StepBody::UserInput {
                    text: "first".into(),
                },
            ),
            step(
                1,
                step_type::PLANNER_RESPONSE,
                step_source::MODEL,
                planner("lost"),
            ),
            step(
                2,
                step_type::PLANNER_RESPONSE,
                step_source::MODEL,
                planner("last"),
            ),
        ],
        ..Default::default()
    }
}

/// A planner payload whose body (field 20) is the single byte 0x0a: a
/// length-delimited tag with no length after it.
fn truncated_planner_payload() -> Vec<u8> {
    let mut payload = Vec::new();
    toolpath_antigravity::proto::put_varint_field(
        &mut payload,
        1,
        step_type::PLANNER_RESPONSE as u64,
    );
    toolpath_antigravity::proto::put_bytes(&mut payload, 20, &[0x0a]);
    payload
}

#[test]
fn undecodable_step_is_kept_in_place_and_the_read_succeeds() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("corrupt.db");
    write_conversation_db(&three_turn_conversation(), &db_path).unwrap();
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let n = conn
            .execute(
                "UPDATE steps SET step_payload = ?1 WHERE idx = 1",
                [truncated_planner_payload()],
            )
            .unwrap();
        assert_eq!(n, 1);
    }

    let read = ConversationReader::read_db(&db_path).unwrap();
    assert_eq!(read.steps.len(), 3);
    assert!(matches!(&read.steps[0].body, StepBody::UserInput { text } if text == "first"));
    assert!(matches!(
        &read.steps[2].body,
        StepBody::PlannerResponse { response, .. } if response == "last"
    ));
    let bad = &read.steps[1];
    assert_eq!(bad.idx, 1);
    assert_eq!(bad.step_type, step_type::PLANNER_RESPONSE);
    let StepBody::Undecodable { step_type, error } = &bad.body else {
        panic!("expected an undecodable body, got {:?}", bad.body);
    };
    assert_eq!(*step_type, step_type::PLANNER_RESPONSE);
    assert!(error.contains("malformed"), "{error}");
    assert_eq!(
        bad.metadata.created_at,
        Some(Utc.with_ymd_and_hms(2026, 12, 2, 9, 0, 1).unwrap()),
        "the metadata column still gives the step its timestamp"
    );

    let view = to_view(&read);
    let ids: Vec<&str> = view
        .items
        .iter()
        .map(|item| match item {
            Item::Turn(t) => t.id.as_str(),
            Item::Event(e) => e.id.as_str(),
        })
        .collect();
    assert_eq!(ids, ["step-0", "step-1", "step-2"]);
    let Item::Event(event) = &view.items[1] else {
        panic!("item 1 must be an event");
    };
    assert_eq!(event.event_type, "step.planner_response");
    assert_eq!(event.parent_id.as_deref(), Some("step-0"));
    assert_eq!(event.data.len(), 1);
    assert_eq!(
        event.data[DECODE_ERROR_KEY],
        serde_json::Value::String(error.clone())
    );
    let texts: Vec<_> = view
        .turns()
        .map(|t| (t.role.clone(), t.text.as_str()))
        .collect();
    assert_eq!(texts, [(Role::User, "first"), (Role::Assistant, "last")]);
    let Item::Turn(after) = &view.items[2] else {
        panic!("item 2 must be a turn");
    };
    assert_eq!(after.parent_id.as_deref(), Some("step-1"));
}

#[test]
fn database_level_failures_are_still_errors() {
    let dir = TempDir::new().unwrap();
    let missing = dir.path().join("missing.db");
    assert!(matches!(
        ConversationReader::read_db(&missing),
        Err(AntigravityError::SessionNotFound(_))
    ));

    let db_path = dir.path().join("nosteps.db");
    write_conversation_db(&three_turn_conversation(), &db_path).unwrap();
    rusqlite::Connection::open(&db_path)
        .unwrap()
        .execute("DROP TABLE steps", [])
        .unwrap();
    assert!(matches!(
        ConversationReader::read_db(&db_path),
        Err(AntigravityError::Sqlite(_))
    ));
}

fn checkpoint_conversation() -> Conversation {
    let t = |s| Utc.with_ymd_and_hms(2026, 12, 1, 10, 0, s).unwrap();
    let call = ToolCall {
        id: "call_1".into(),
        name: "read_file".into(),
        arguments_json: r#"{"Path":"/work/demo/notes.txt"}"#.into(),
    };
    let meta = |ts, source| StepMetadata {
        created_at: Some(ts),
        source: Some(source),
        ..Default::default()
    };
    let steps = vec![
        Step {
            idx: 0,
            step_type: step_type::USER_INPUT,
            status: step_status::DONE,
            metadata: meta(t(0), step_source::USER),
            error_details: None,
            body: StepBody::UserInput {
                text: "Read notes.txt.".into(),
            },
        },
        Step {
            idx: 1,
            step_type: step_type::PLANNER_RESPONSE,
            status: step_status::DONE,
            metadata: meta(t(5), step_source::MODEL),
            error_details: None,
            body: StepBody::PlannerResponse {
                response: "Reading.".into(),
                thinking: None,
                tool_calls: vec![call.clone()],
            },
        },
        Step {
            idx: 2,
            step_type: step_type::TOOL,
            status: step_status::DONE,
            metadata: StepMetadata {
                tool_call: Some(call),
                ..meta(t(6), step_source::MODEL)
            },
            error_details: None,
            body: StepBody::Tool {
                args: vec![("Path".into(), "/work/demo/notes.txt".into())],
                result: Some(ToolStepResult {
                    text: Some("1: notes".into()),
                    typed: None,
                }),
            },
        },
        Step {
            idx: 3,
            step_type: step_type::CHECKPOINT,
            status: step_status::DONE,
            metadata: meta(t(20), step_source::SYSTEM),
            error_details: None,
            body: StepBody::Checkpoint(CheckpointBody {
                session_summary: "<summary>\n### 1. Task Overview\n- Read notes.txt.\n</summary>"
                    .into(),
                included_step_index_start: None,
                included_step_index_end: Some(3),
                captured_user_requests: vec!["Read notes.txt.".into()],
                render_latest_checkpoint: true,
                total_subagent_count: Some(0),
            }),
        },
        Step {
            idx: 4,
            step_type: 33,
            status: step_status::DONE,
            metadata: meta(t(25), step_source::MODEL),
            error_details: None,
            body: StepBody::Unknown { step_type: 33 },
        },
        Step {
            idx: 5,
            step_type: step_type::USER_INPUT,
            status: step_status::DONE,
            metadata: meta(t(30), step_source::USER),
            error_details: None,
            body: StepBody::UserInput {
                text: "Now summarise it.".into(),
            },
        },
        Step {
            idx: 6,
            step_type: step_type::PLANNER_RESPONSE,
            status: step_status::DONE,
            metadata: meta(t(35), step_source::MODEL),
            error_details: None,
            body: StepBody::PlannerResponse {
                response: "It holds one line.".into(),
                thinking: None,
                tool_calls: vec![],
            },
        },
    ];
    Conversation {
        id: "55555555-5555-4555-8555-555555555555".into(),
        trajectory_id: "66666666-6666-4666-8666-666666666666".into(),
        trajectory_type: DEFAULT_TRAJECTORY_TYPE,
        source: DEFAULT_TRAJECTORY_SOURCE,
        metadata: TrajectoryMetadata {
            workspace_uris: vec!["file:///work/demo".into()],
            created_at: Some(t(0)),
            ..Default::default()
        },
        steps,
        gen_metadata: vec![],
        title: None,
        subagents: vec![],
        db_path: None,
    }
}

#[test]
fn checkpoint_survives_read_view_project_read() {
    let dir1 = TempDir::new().unwrap();
    let db1 = dir1.path().join("in.db");
    write_conversation_db(&checkpoint_conversation(), &db1).unwrap();
    let read1 = ConversationReader::read_db(&db1).unwrap();

    let view1 = to_view(&read1);
    let kinds: Vec<String> = view1
        .items
        .iter()
        .map(|item| match item {
            Item::Turn(t) => t.role.to_string(),
            Item::Event(e) => e.event_type.clone(),
        })
        .collect();
    assert_eq!(
        kinds,
        [
            "user",
            "assistant",
            CHECKPOINT_EVENT_TYPE,
            "step.search_web",
            "user",
            "assistant"
        ]
    );

    let path = derive_path(&read1, &DeriveConfig::default());
    let json = Graph::from_path(path).to_json().unwrap();
    let reparsed = Graph::from_json(&json).unwrap();
    let extracted = extract_conversation(reparsed.single_path().unwrap());
    let checkpoint_event = extracted
        .events()
        .find(|e| e.event_type == CHECKPOINT_EVENT_TYPE)
        .expect("checkpoint event survives the path");
    assert_eq!(
        checkpoint_event.data[CHECKPOINT_SUMMARY_KEY],
        serde_json::Value::String(
            "<summary>\n### 1. Task Overview\n- Read notes.txt.\n</summary>".into()
        )
    );

    let projected = AntigravityProjector::new().project(&extracted).unwrap();
    let dir2 = TempDir::new().unwrap();
    let db2 = dir2.path().join("out.db");
    write_conversation_db(&projected, &db2).unwrap();
    let read2 = ConversationReader::read_db(&db2).unwrap();

    let types: Vec<i64> = read2.steps.iter().map(|s| s.step_type).collect();
    assert_eq!(
        types,
        [
            step_type::USER_INPUT,
            step_type::PLANNER_RESPONSE,
            step_type::TOOL,
            step_type::CHECKPOINT,
            step_type::USER_INPUT,
            step_type::PLANNER_RESPONSE,
        ],
        "the checkpoint keeps its place; the undecoded step is not written back"
    );
    let checkpoint = &read2.steps[3];
    assert_eq!(checkpoint.status, step_status::DONE);
    assert_eq!(checkpoint.metadata.source, Some(step_source::SYSTEM));
    assert_eq!(
        checkpoint.metadata.created_at,
        Some(Utc.with_ymd_and_hms(2026, 12, 1, 10, 0, 20).unwrap())
    );
    let StepBody::Checkpoint(cp) = &checkpoint.body else {
        panic!("step 3 must decode as a checkpoint");
    };
    assert_eq!(
        cp,
        &CheckpointBody {
            session_summary: "<summary>\n### 1. Task Overview\n- Read notes.txt.\n</summary>"
                .into(),
            included_step_index_start: None,
            included_step_index_end: Some(3),
            captured_user_requests: vec!["Read notes.txt.".into()],
            render_latest_checkpoint: true,
            total_subagent_count: None,
        }
    );

    let view2 = to_view(&read2);
    let events2: Vec<_> = view2.events().collect();
    assert_eq!(events2.len(), 1);
    assert_eq!(events2[0].data, checkpoint_event.data);
    let turns1: Vec<_> = view1.turns().map(|t| (&t.role, &t.text)).collect();
    let turns2: Vec<_> = view2.turns().map(|t| (&t.role, &t.text)).collect();
    assert_eq!(turns1, turns2);
}

#[test]
fn real_session_sanity() {
    let resolver = PathResolver::new();
    let Ok(conv_dir) = resolver.conversations_dir() else {
        return;
    };
    let Ok(files) = resolver.list_db_files() else {
        return;
    };
    if !conv_dir.exists() || files.is_empty() {
        return;
    }

    for db in &files {
        let convo = ConversationReader::read_db(db)
            .unwrap_or_else(|e| panic!("failed to decode {}: {e}", db.display()));

        // Step usage sum must equal gen_metadata usage sum for every conversation.
        let mut step_in = 0u64;
        let mut step_out = 0u64;
        let mut step_cr = 0u64;
        let mut step_think = 0u64;
        for s in &convo.steps {
            if let Some(u) = &s.metadata.model_usage {
                step_in += u.input_tokens.unwrap_or(0);
                step_out += u.output_tokens.unwrap_or(0);
                step_cr += u.cache_read_tokens.unwrap_or(0);
                step_think += u.thinking_output_tokens.unwrap_or(0);
            }
        }
        let mut gm_in = 0u64;
        let mut gm_out = 0u64;
        let mut gm_cr = 0u64;
        let mut gm_think = 0u64;
        for gm in &convo.gen_metadata {
            if let Some(u) = &gm.usage {
                gm_in += u.input_tokens.unwrap_or(0);
                gm_out += u.output_tokens.unwrap_or(0);
                gm_cr += u.cache_read_tokens.unwrap_or(0);
                gm_think += u.thinking_output_tokens.unwrap_or(0);
            }
        }
        assert_eq!(
            (step_in, step_out, step_cr, step_think),
            (gm_in, gm_out, gm_cr, gm_think),
            "usage mismatch between steps and gen_metadata in {}",
            db.display()
        );

        // Derived path step sum must equal main-line step usage.
        let path = derive_path(&convo, &DeriveConfig::default());
        let mut path_in = 0u64;
        let mut path_out = 0u64;
        let mut path_cr = 0u64;
        for st in &path.steps {
            for ch in st.change.values() {
                if let Some(sc) = &ch.structural
                    && sc.change_type == "conversation.append"
                    && let Some(u) = sc.extra.get("token_usage")
                {
                    path_in += u.get("input_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                    path_out += u.get("output_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                    path_cr += u
                        .get("cache_read_tokens")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                }
            }
        }
        assert_eq!(
            (path_in, path_out, path_cr),
            (step_in, step_out, step_cr),
            "derived path step sum mismatch in {}",
            db.display()
        );
    }
}
