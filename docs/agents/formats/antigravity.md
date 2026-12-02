# Antigravity CLI conversation format

Reference for the on-disk state written by Google's Antigravity CLI
(`agy`, <https://github.com/google-antigravity/antigravity-cli>), the
program Google points individual Gemini CLI users at. It is not a
Gemini CLI revision: it is a different closed-source binary with a
different store (one SQLite database per conversation holding protobuf
blobs, not JSON), keyed by conversation UUID and flat rather than per
project. Only the `~/.gemini` root is shared with Gemini CLI; nothing
in [`gemini.md`](gemini.md) applies to the records below.

## Sourcing posture

Verified on **`agy` 1.5.18 / 1.5.19**, date **2026-11-28**, macOS; the
checkpoint step, the step type table and the 1.5.20 survey on **`agy`
1.5.20**, **2026-12-01**. Evidence:

1. Read-only surveys of a real store: originally 41 conversation databases
   (480 steps, 186 model requests) on `agy` 1.5.18, re-verified on `agy`
   1.5.19 across 48 conversation databases (631 steps: 60 user inputs,
   234 planner responses, 238 tool steps, 99 system messages; 4 sub-agents;
   18 `FileEdit` steps; 20 annotations), plus `conversation_summaries.db`,
   `cache/`, `annotations/`, `history.jsonl`, `implicit/`, and `brain/`.
2. Two batches of headless resume spikes on 1.5.18: hand-written databases
   placed in a throwaway `HOME` and resumed with `agy --conversation <uuid>
   -p … --output-format json`, then the databases, summaries rows, logs
   and `cache/` that `agy` left behind were read.
3. An earlier draft of this reference (PR #364), written against `agy`
   1.1.13 without a real conversation. Its field and message names come
   from protobuf descriptors embedded in the 1.1.13 binary. Where those
   names are used below for field numbers we observed, they are tagged
   **binary**; we did not extract those descriptors ourselves.
4. Descriptors we extracted from the `agy` 1.5.20 macOS arm64 binary
   (2026-12-01): the `exa.cortex_pb.CortexStepType` enum, the
   `gemini_coder.Step` message, `exa.cortex_pb.CortexStepCheckpoint`,
   `exa.cortex.core.tools.FileEdit` and the `SearchWeb` and
   `AskQuestion` typed results. A Go protobuf binary embeds each
   `FileDescriptorProto` as bytes; we located a message by its
   `DescriptorProto.name` and decoded its fields. Tagged **descriptor**.
5. A read-only re-survey of the store on 1.5.20 (2026-12-01): 49
   conversation databases, 1,271 steps (80 user inputs, 401 planner
   responses, 1 checkpoint, 130 system messages, 659 tool steps). Counts
   from this survey say "1.5.20 survey"; other counts are from the
   1.5.18 / 1.5.19 samples.
6. Three stores written by `agy` 1.4.8 on Linux aarch64, captured by the
   author of PR #387 and committed under `test-fixtures/antigravity/`
   (`plain`, `tool`, `multi`; 19 steps in all). How they were captured
   and the JSON envelope `agy` printed for each run are in
   `test-fixtures/antigravity/SOURCE.md`. We decoded them with `protoc
   --decode_raw`. Counts from them say "1.4.8 fixtures"; see
   [`agy` 1.4.8](#agy-148).

Every claim carries one of these tags:

- **observed**: read from the store, with counts (the 1.5.18 / 1.5.19
  samples, the 1.5.20 survey, or the 1.4.8 fixtures where it says so);
- **spike**: verified by a headless resume run of 1.5.18;
- **binary**: name from the 1.1.13 binary's descriptors as reported by
  the earlier draft (not verified by us);
- **descriptor**: name or number we extracted from the 1.5.20 binary's
  descriptors;
- **docs**: Antigravity documentation or the upstream changelog, as cited
  in the earlier draft;
- **inferred**: our reading of the evidence, stated as such.

Counts are counts in the sample. "In 234/234" means every case in the
sample, not a guarantee about the format.

Not verified:

- that `agy` honours a projected checkpoint on resume (replaces the
  covered steps with the summary), and which checkpoint body fields it
  needs for that. A projected database with a checkpoint was loaded by
  `agy` 1.5.20 at startup, but the resume stopped at sign-in (see
  [writing a checkpoint](#writing-a-checkpoint)); the API-key sign-in
  used on 1.4.8 (see [resume and headless usage](#resume-and-headless-usage))
  has not been tried on 1.5.x;
- checkpoints beyond the one sample: whether `included_step_index_end`
  always equals the checkpoint's own `idx`, whether
  `captured_user_requests` holds every earlier user input or only those
  since a previous checkpoint, and what the other body fields hold when
  set;
- browser or notebook tools (none in the sample); `search_web` and
  `ask_question` appear in the 1.5.20 survey (2 and 1 calls);
- images or media on user input (none in the sample; the one image seen
  is on a tool result);
- sub-agents nested more than one level (4 depth-1 sub-agents in the
  1.5.19 sample);
- how a projected conversation renders in the interactive TUI (all spike
  and live checks were headless);
- writing signatures or any typed tool result other than `FileEdit` and
  `InvokeSubagent`;
- the contents of `implicit/*.pb`;
- what `agy` checks when it loads a written database at startup: 1.5.20
  loads one and builds its summaries row before signing in, with no model
  request (one run), but a load that succeeds there is not a resume;
- any `agy` version other than 1.5.18 / 1.5.19 / 1.5.20, except what
  the three small 1.4.8 fixtures show; Linux paths beyond those
  fixtures; Windows paths.

`agy` changes quickly (1.1.13 in October 2026, 1.5.18/1.5.19 in November
2026, 1.5.20 and 1.5.21 by 2026-12-01). `agy` updates itself: a run in a
throwaway `HOME` on 2026-12-01 spawned the updater, which replaced the
installed 1.5.20 binary with 1.5.21. The 1.5.21 descriptors add step
type 141 `CONFIG` and leave `CortexStepCheckpoint` unchanged
(descriptor). Re-verify on the version a reader will run.

## Storage root

```
~/.gemini/
  config/                                  shared with the Antigravity app (observed in throwaway HOME)
    config.json, mcp_config.json, .migrated
    projects/default-cli-project.json
  antigravity-cli/                         the CLI's own tree
    conversations/
      <uuid>.db                            one SQLite database per conversation (observed: 41)
      <uuid>.db-wal, <uuid>.db-shm         WAL side files while agy has the file open (spike)
    conversation_summaries.db              listing cache, rebuilt from conversations/ (observed; spike)
    cache/
      last_conversations.json              absolute cwd -> last conversation id (observed: 13 entries)
      conversation_metadata.json           per-conversation summary cache (observed; see below)
      default_project_id.txt               "default-cli-project" (observed)
      onboarding.json                      onboarding flags (observed)
      marketplaces/                        plugin marketplace checkouts (observed)
    annotations/<uuid>.pbtxt               text proto holding a generated title (observed: 19 files)
    implicit/<uuid>.pb                     not plain protobuf; contents unknown (observed: 2 files)
    brain/<uuid>/                          per-conversation working area (observed in throwaway HOME)
      scratch/                             agent scratch files
      .user_uploaded/
      .system_generated/
        logs/transcript.jsonl              JSONL rendering of steps
        logs/transcript_full.jsonl
        logs/chunks/{transcript,transcript_full}/00000000.jsonl
        messages/<uuid>.json, read.json, undelivered/   inter-agent message queue
        steps/<idx>/output.txt             full tool output (named by result URIs; observed as URIs)
        tasks/task-<n>.log                 background task log (named by task_details; observed as URIs)
    presence/<uuid>.lock                   one lock per conversation agy has opened (observed in throwaway HOME)
    history.jsonl                          interactive prompt / slash-command history (observed on 1.5.19)
    cli.log, log/cli-<YYYYMMDD_HHMMSS>.log per-run logs (observed in throwaway HOME)
    settings.json                          keys model, permissions, trustedWorkspaces (observed)
    jetski_state.pbtxt                     onboarding steps, installation_uuid, migrations (observed)
    installation_id, last_check.timestamp, jetbox_summaries_proto.pb, updater/, crashes/, builtin/
```

There is no per-project directory. A conversation is tied to a workspace
by the workspace URI in its own metadata blob (see
[`trajectory_metadata_blob`](#trajectory_metadata_blob)), which `agy`
copies into the summaries row (observed: equal in 41/41).

No `<uuid>.pb` conversation files exist on 1.5.18 (observed: 0). The
earlier draft describes a protobuf `ProtoStore` with `.pb` conversations
from the 1.1.13 binary; this reference does not cover it.

All conversation databases in the copy are mode `0600` (observed).

### `conversation_summaries.db`

A cache. `agy` builds a row for a conversation database it finds, so a
reader must list `conversations/*.db` and must not treat a missing row
as a missing conversation (spike: a hand-written database with no row is
resumed and gets a row; observed: 41 rows for 41 databases).
`user_version` 3, WAL mode (observed).

```sql
CREATE TABLE `conversation_summaries` (`conversation_id` text,`title` text NOT NULL DEFAULT "",`preview` text NOT NULL DEFAULT "",`step_count` integer NOT NULL DEFAULT 0,`last_modified_time` datetime NOT NULL,`workspace_uris` text NOT NULL,`status` text NOT NULL DEFAULT "",`source` text NOT NULL DEFAULT "",`project_id` text NOT NULL DEFAULT "",`agent_name` text NOT NULL DEFAULT "",`parent_conversation_id` text NOT NULL DEFAULT "",`nesting_depth` integer NOT NULL DEFAULT 0,`battle_id` text NOT NULL DEFAULT "",`winning_conversation_id` text NOT NULL DEFAULT "",`not_fully_idle` numeric NOT NULL DEFAULT false,`killed` numeric NOT NULL DEFAULT false,`last_user_input_time` datetime NOT NULL,`last_user_input_step_index` integer NOT NULL DEFAULT -1,`app_data_dir` text NOT NULL DEFAULT "",`raw_summary` blob,`group_id` text NOT NULL DEFAULT "",PRIMARY KEY (`conversation_id`));
CREATE INDEX `idx_conversation_summaries_last_user_input_time` ON `conversation_summaries`(`last_user_input_time`);
CREATE INDEX `idx_conversation_summaries_last_modified_time` ON `conversation_summaries`(`last_modified_time`);
CREATE TABLE conversation_parents (conversation_id TEXT PRIMARY KEY, parent_id TEXT NOT NULL) WITHOUT ROWID;
CREATE TABLE search_schema_version (version INTEGER PRIMARY KEY);
CREATE VIRTUAL TABLE conversations_fts USING fts5(
  conversation_id UNINDEXED, chunk_index UNINDEXED, chunk_first_step UNINDEXED,
  chunk_last_step UNINDEXED, last_modified_time UNINDEXED, step_count UNINDEXED,
  last_step_created_at UNINDEXED, archived UNINDEXED, user_step_byte_offsets UNINDEXED,
  agent_step_byte_offsets UNINDEXED, title, workspace, project, user_body, agent_body,
  tokenize = 'unicode61 remove_diacritics 2', prefix = '1 2 3');
-- plus the fts5 shadow tables conversations_fts_{config,content,data,docsize,idx}
```

Compared with the 1.1.13 schema in the earlier draft, 1.5.18 adds
`raw_summary` (a protobuf blob), `group_id`, the `conversation_parents`
table and the full-text index (observed).

Column contents in the sample (observed, 41 rows): `step_count` equals
the database's step count in 41/41; `workspace_uris` is a JSON array of
`file://` URIs equal to metadata blob field 7 in 41/41; `status` is
`CASCADE_RUN_STATUS_IDLE` in 41/41; `project_id` is `default-cli-project`
in 41/41; `app_data_dir` is `antigravity-cli` in 41/41; `title` is set in
19/41; `source`, `battle_id`, `winning_conversation_id` and `group_id`
are empty in 41/41; the one sub-agent row has `parent_conversation_id`
set, `nesting_depth` 1 and `agent_name` `self`. `conversation_parents`
has 0 rows. The FTS index holds 76 chunks for 39 conversations.

### `cache/conversation_metadata.json`

A second summary cache (observed):

```json
{"conversations": {
  "00000000-0000-4000-8000-000000000001": {
    "summary": {"ID": "…", "Title": "…", "Preview": "…", "NumSteps": 12, "Loaded": true,
                "UpdatedAt": "…", "WorkspaceURIs": ["file:///work/project"], "AppDataDir": "antigravity-cli",
                "ProjectID": "default-cli-project", "AgentName": "", "GroupID": "", "Internal": false,
                "Cloud": false, "CloudProject": {"ID": "", "Name": ""}, "PermissionPreset": 0, "AgentMode": 0},
    "is_internal": false,
    "last_modified_time": "…"}}}
```

40 of 41 conversations have an entry; 39 entries carry `summary`, one
carries only `is_internal` and `last_modified_time`. Where present,
`Title` equals the summaries row's `title` and `NumSteps` equals the
database's step count (39/39). The file was not created by the headless
spike runs in the throwaway `HOME` (spike), so it is probably written by
the interactive TUI (inferred). It holds nothing that the conversation
database and the summaries row do not.

### `annotations/<uuid>.pbtxt`

A text-format protobuf with one field (observed, 19 files):

```
title:"Refactor Parser Error Handling"
```

The file stem is a conversation id (19/19), and the title equals that
conversation's `conversation_summaries.title` (19/19). The other 22
conversations have neither an annotation nor a title. The title reads as
model-generated (inferred).

### `implicit/<uuid>.pb`

Two files of 380 and 456 bytes in the copy, one in the throwaway `HOME`.
They do not parse as protobuf (the first bytes decode to wire types 4
and 6), so they are probably encrypted or compressed (inferred). Not read.

### `brain/<uuid>/`

Created for every conversation `agy` opens (spike). In the real store,
`.system_generated/logs/transcript_full.jsonl` exists for 39 of 41
conversations (observed by the design survey; the two without are the
two databases with 0 steps, inferred). Each line is one step:

```json
{"step_index":6,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-27T05:28:24Z",
 "model":"gemini-3.8-flash-low","input_tokens":11086,"cache_read_tokens":0,"output_tokens":23,"content":"…"}
```

It omits tool-call ids, the thinking and cache-write token counts, and
file diffs (observed by the design survey). User-input `content` is
wrapped in `<USER_REQUEST>…</USER_REQUEST>` plus `<ADDITIONAL_METADATA>`
and settings-change blocks, while the database holds the bare text
(spike). For a hand-written database the transcript starts at the first
step `agy` appended; the steps that were in the file before the resume
are not rendered (spike, one database inspected). The transcript is
therefore a cross-check, not a source.

## The conversation database

`conversations/<uuid>.db`. SQLite, `PRAGMA user_version` 1, WAL journal
mode (observed: 41/41). Seven tables in 41/41. DDL, verbatim from a
database `agy` 1.5.18 created:

```sql
CREATE TABLE `trajectory_meta` (`trajectory_id` text,`cascade_id` text,`trajectory_type` integer,`source` integer,PRIMARY KEY (`trajectory_id`));
CREATE TABLE `steps` (`idx` integer,`step_type` integer NOT NULL DEFAULT 0,`status` integer NOT NULL DEFAULT 0,`has_subtrajectory` numeric NOT NULL DEFAULT false,`metadata` blob,`error_details` blob,`permissions` blob,`task_details` blob,`render_info` blob,`step_payload` blob,`step_format` integer NOT NULL DEFAULT 0,PRIMARY KEY (`idx`));
CREATE INDEX `idx_steps_status` ON `steps`(`status`);
CREATE INDEX `idx_steps_step_type` ON `steps`(`step_type`);
CREATE TABLE `gen_metadata` (`idx` integer,`data` blob,`size` integer NOT NULL DEFAULT 0,PRIMARY KEY (`idx`));
CREATE TABLE `executor_metadata` (`idx` integer,`data` blob,PRIMARY KEY (`idx`));
CREATE TABLE `parent_references` (`idx` integer,`data` blob,PRIMARY KEY (`idx`));
CREATE TABLE `trajectory_metadata_blob` (`id` text DEFAULT "main",`data` blob,PRIMARY KEY (`id`));
CREATE TABLE `battle_mode_infos` (`idx` integer,`data` blob,PRIMARY KEY (`idx`));
PRAGMA user_version = 1;
```

| Table | Role | Rows in the sample (observed) |
|---|---|---|
| `trajectory_meta` | ids, type and source of the conversation | 1 in 41/41 |
| `steps` | one row per step; `step_payload` is the whole step | 480 in total; 0 in 2 databases |
| `gen_metadata` | one row per model generation: model, usage, prompt configuration | 188 in total; 0 in the 2 empty databases |
| `executor_metadata` | executor configuration blobs; row count unrelated to steps | > 0 in 39, 0 in 2 |
| `trajectory_metadata_blob` | one row, id `main`: workspace, created-at, parent links | 1 in 41/41 |
| `parent_references` | not used in the sample | 0 in 41/41 |
| `battle_mode_infos` | not used in the sample | 0 in 41/41 |

A reader must open the database read-only and tolerate a WAL file that
`agy` has not checkpointed: writes from a running `agy` sit in
`<uuid>.db-wal` until checkpoint (spike: `agy` switches a hand-written
file to WAL mode itself). Opening a WAL database with SQLite's read-only
mode leaves empty `-wal` and `-shm` files behind in a writable directory
(observed while surveying the copy).

All blobs are standard protobuf wire format. Timestamps are
`google.protobuf.Timestamp`: field 1 seconds since the epoch (varint),
field 2 nanoseconds (observed). String and message fields set to their
default are omitted, as proto3 does; for example a diff line with empty
text has no field 1 (observed: 260 of 3,110 lines).

### `trajectory_meta`

`(trajectory_id, cascade_id, trajectory_type, source)`. `cascade_id` is
the conversation id and equals the file stem in 41/41 (observed);
`trajectory_id` is a separate UUID. `trajectory_type` 4 and `source` 17
in 41/41, including the sub-agent (observed). The earlier draft reports
source 17 as `…_CLI` and 16 as `…_SUBAGENT` (binary); the sub-agent in
the sample uses 17.

### `trajectory_metadata_blob`

One row, `id` `main`, `data` a protobuf message (`CortexTrajectoryMetadata`,
binary):

| Field | Content | Observed |
|---|---|---|
| 1 | workspace `{1 uri, 2 uri, 3 bytes, 4 …}`; 1 and 2 equal field 7 | 41/41 (field 3 empty in 34, field 4 in 3) |
| 2 | created-at timestamp; at or before the first step's created-at | 41/41; ≤ in 39/39 non-empty |
| 3 | a UUID that is neither the trajectory id nor the conversation id | 41/41; meaning unknown |
| 4, 8, 10 | sub-agent only: 8 has the same shape as the `InvokeSubagent` spec (agent type, role, prompt, model enum); 4 and 10 are configuration blobs of 13 and 12 KB | 1/41 |
| 5 | parent conversation id | 1/41 (the sub-agent) |
| 6 | root conversation id: the conversation's own id at depth 0, the parent's id at depth 1 | 41/41 |
| 7 | workspace URI, `file://…` | 41/41 |
| 15 | packed varints (feature or experiment ids, inferred) | 40/41 |
| 17 | nesting depth | 1/41 (value 1) |
| 18 | project id, `default-cli-project` | 41/41 |
| 25 | varint 1 or 2; meaning unknown | 41/41 |

### `steps`

| Column | Content (observed, 480 rows) |
|---|---|
| `idx` | 0-based position; the order of the conversation. Created-at decreases between adjacent steps in 2 of 439 pairs, so order by `idx`, not by time. |
| `step_type` | equals payload field 1 in 480/480 |
| `status` | equals payload field 4; see [statuses](#step-status-and-source) |
| `has_subtrajectory` | 0 in 480/480, including the `invoke_subagent` step |
| `metadata` | byte-equal to payload field 5 in 480/480 |
| `error_details` | set on 7 rows; byte-equal to payload field 31 in 7/7 |
| `permissions` | NULL in 480/480 (payload field 133 is set on 1 row) |
| `task_details` | set on 27 rows; byte-equal to payload field 148 in 27/27 |
| `render_info` | NULL in 480/480 |
| `step_payload` | the complete `Step` message |
| `step_format` | 0 in 480/480 |

The side columns are copies of payload fields, so `step_payload` alone
is the source; `agy` rebuilds history from it (spike).

### The `Step` message

| Field | Content | Observed |
|---|---|---|
| 1 | step type (`CortexStepType`, see [step types](#step-type-numbers)): 14 user input, 15 planner response, 23 checkpoint, 101 system message, 132 tool | 56 / 186 / 0 / 80 / 158; 1.5.20 survey 80 / 401 / 1 / 130 / 659 |
| 4 | status | 480/480 |
| 5 | metadata (`CortexStepMetadata`, binary) | 480/480 |
| 19 | user input body | 56/56 type-14 steps |
| 20 | planner response body | 186/186 type-15 steps |
| 30 | checkpoint body (`checkpoint`, descriptor) | the one type-23 step in the 1.5.20 survey |
| 31 | error details | 7 tool steps |
| 114 | system message body | 80/80 type-101 steps |
| 133 | granted permission | 1 tool step |
| 140 | generic tool body | 158/158 type-132 steps |
| 147 | permission request and the user's answer | 2 tool steps |
| 148 | background task details | 27 tool steps |

No other top-level fields appear. The `gemini_coder.Step` descriptor
(1.5.20) has a body oneof `step` with about 130 typed body fields
(`run_command` 28, `view_file` 14, `file_change` 98, `mcp_tool` 47,
`checkpoint` 30, `generic` 140, and so on). Of them only the five above
appear in the store; every tool step uses `generic` (140).

### Step type numbers

`exa.cortex_pb.CortexStepType`, 118 values in the 1.5.20 binary
(descriptor; the `CORTEX_STEP_TYPE_` prefix is removed below). The same
table is in `crates/toolpath-antigravity/src/step_types.rs`. Numbers 11,
12, 16, 18 to 20, 22, 26, 30, 35 to 37, 43, 44, 46, 48, 50, 58, 69 to 72
and 115 are not assigned.

```
0    UNSPECIFIED                                 1    DUMMY                                       2    FINISH
3    PLAN_INPUT                                  4    MQUERY                                      5    CODE_ACTION
6    GIT_COMMIT                                  7    GREP_SEARCH                                 8    VIEW_FILE
9    LIST_DIRECTORY                              10   COMPILE                                     13   VIEW_CODE_ITEM
14   USER_INPUT                                  15   PLANNER_RESPONSE                            17   ERROR_MESSAGE
21   RUN_COMMAND                                 23   CHECKPOINT                                  24   PROPOSE_CODE
25   FIND                                        27   SUGGESTED_RESPONSES                         28   COMMAND_STATUS
29   MEMORY                                      31   READ_URL_CONTENT                            32   VIEW_CONTENT_CHUNK
33   SEARCH_WEB                                  34   RETRIEVE_MEMORY                             38   MCP_TOOL
39   MANAGER_FEEDBACK                            40   TOOL_CALL_PROPOSAL                          41   TOOL_CALL_CHOICE
42   TRAJECTORY_CHOICE                           45   CLIPBOARD                                   47   VIEW_FILE_OUTLINE
49   POST_PR_REVIEW                              51   LIST_RESOURCES                              52   READ_RESOURCE
53   LINT_DIFF                                   54   FIND_ALL_REFERENCES                         55   BRAIN_UPDATE
56   OPEN_BROWSER_URL                            57   RUN_EXTENSION_CODE                          59   PROPOSAL_FEEDBACK
60   TRAJECTORY_SEARCH                           61   EXECUTE_BROWSER_JAVASCRIPT                  62   LIST_BROWSER_PAGES
63   CAPTURE_BROWSER_SCREENSHOT                  64   CLICK_BROWSER_PIXEL                         65   READ_TERMINAL
66   CAPTURE_BROWSER_CONSOLE_LOGS                67   READ_BROWSER_PAGE                           68   BROWSER_GET_DOM
73   CODE_SEARCH                                 74   BROWSER_INPUT                               75   BROWSER_MOVE_MOUSE
76   BROWSER_SELECT_OPTION                       77   BROWSER_SCROLL_UP                           78   BROWSER_SCROLL_DOWN
79   BROWSER_CLICK_ELEMENT                       80   BROWSER_PRESS_KEY                           81   TASK_BOUNDARY
82   NOTIFY_USER                                 83   CODE_ACKNOWLEDGEMENT                        84   INTERNAL_SEARCH
85   BROWSER_SUBAGENT                            86   FILE_CHANGE                                 87   MOVE
88   BROWSER_SCROLL                              89   KNOWLEDGE_GENERATION                        90   EPHEMERAL_MESSAGE
91   GENERATE_IMAGE                              92   DELETE_DIRECTORY                            93   COMPILE_APPLET
94   INSTALL_APPLET_DEPENDENCIES                 95   INSTALL_APPLET_PACKAGE                      96   BROWSER_RESIZE_WINDOW
97   BROWSER_DRAG_PIXEL_TO_PIXEL                 98   CONVERSATION_HISTORY                        99   KNOWLEDGE_ARTIFACTS
100  SEND_COMMAND_INPUT                          101  SYSTEM_MESSAGE                              102  WAIT
103  AGENCY_TOOL_CALL                            104  CIDER_AGENT_DUMMY                           105  BUILD_CLEANER
106  BLAZE_BUILD_TARGETS                         107  BLAZE_TEST_TARGETS                          108  SET_UP_FIREBASE
109  MOMA                                        110  RESTART_DEV_SERVER                          111  DEPLOY_FIREBASE
112  SHELL_EXEC                                  113  BROWSER_MOUSE_WHEEL                         114  LINT_APPLET
116  KI_INSERTION                                117  RETRIEVE_CONTENT                            118  CRITIQUE
119  FINDINGS                                    120  BROWSER_MOUSE_UP                            121  BROWSER_MOUSE_DOWN
122  WORKSPACE_API                               123  BROWSER_LIST_NETWORK_REQUESTS               124  BROWSER_GET_NETWORK_REQUEST
125  BROWSER_REFRESH_PAGE                        126  EDIT_NOTEBOOK                               127  INVOKE_SUBAGENT
128  WRITE_BLOB                                  129  READ_NOTEBOOK                               130  PROPOSE_AI_COMMENTS
131  START_CODE_REVIEW                           132  GENERIC                                     133  SET_UP_CLOUD_SQL
134  EXECUTE_NOTEBOOK                            135  CLOUD_SQL_UPDATE_SCHEMA                     136  RPC_ACTION
137  CLOUD_SQL_EXECUTE_SQL                       138  ASK_QUESTION                                139  DIRECTORY_RULES
140  TOOL_SEARCH
```

Five of these occur in the store (observed): 14, 15, 23, 101 and 132.
The 1.4.8 fixtures add 17 `ERROR_MESSAGE` (see [`agy` 1.4.8](#agy-148)).
A reader decodes the first five. Any other number is surfaced as an
event named `step.<name>` (lowercase, prefix removed), or
`step.type_<n>` for a number the table does not list, with no data; see
[field survival](#field-survival).

A step whose payload does not parse (or, for a row with no payload, whose
`metadata` or `error_details` column does not parse) does not fail the
read. It keeps its place as an event with the same `step.<name>` name
whose data holds one key, `decode_error`, the decoder's message; no bytes
of the step are kept. Its timestamp comes from the `metadata` column when
that still parses. The reader prints `Warning: step <idx> in <db path>
could not be decoded: <message>` to stderr. An empty `data` therefore
means a step type the reader does not decode, and `decode_error` means a
step it could not parse. A database that cannot be opened, or that has
no `steps` table, is still an error.

### Step status and source

Status values (field 4; names from the binary via the earlier draft):

| Value | Name (binary) | Observed |
|---|---|---|
| 1 | PENDING | live in-flight tool steps (3 observed on 1.5.19 during active execution) |
| 2 | RUNNING | 3 tool steps (1.5.18) / 5 (1.5.19), background or active tasks |
| 3 | DONE | 463 (1.5.18) / 608 (1.5.19) |
| 6 | CANCELED | 6 tool steps, 1 planner step |
| 7 | ERROR | 7 tool steps (1.5.18) / 8 (1.5.19) |

Metadata field 26 records the status history as repeated `{1 status,
2 timestamp}`: user and system steps `(3)`; planner steps `(8, 3)` with
8 = GENERATING (binary); tool steps `(1, 2, 3)` with 1 = PENDING
(binary), sometimes with 9 = WAITING (binary) between running states
(observed).

Source (metadata field 3): 4 on user steps (56), 2 on planner and tool
steps (344), 5 on system steps (58) and 6 on system steps that carry hook
output (22) (observed).

### Step metadata (field 5)

| Field | Name (binary) | Content | Observed |
|---|---|---|---|
| 1 | `created_at` | timestamp | 480 |
| 3 | `source` | see above | 480 |
| 4 | `tool_call` | `ChatToolCall` `{1 id, 2 name, 3 arguments JSON, 7 signature}` of the call this tool step answers | 158 tool steps; field 7 on 111 |
| 6 | `viewable_at` | timestamp | 344 (planner and tool) |
| 7 | `finished_generating_at` | timestamp | 344 |
| 8 | `completed_at` | timestamp; not before created-at in 421/421 | 421 |
| 9 | `model_usage` | `ModelUsageStats`; see [token accounting](#token-accounting) | 186 planner steps |
| 11 | `generator_model` | model enum number | 344 |
| 12 | `execution_id` | UUID shared by the steps of one agent run; also gen_metadata field 4 | 480 |
| 20 | — | `{1 trajectory id, 2 idx, 3 counter, 4 conversation id}`; 1 and 4 match the database in 480/480 | 480 |
| 26 | — | status history | 480 |
| 32 | `started_at` | timestamp | 422 |
| 33 | — | varint 1 | 7 system steps; meaning unknown |
| 34 | — | permission decision `{4 decision, 5 reason}`; decision `auto_approve` 32, `allow` 12, `deny` 3, `ask` 2 | 49 tool steps |
| 35 | — | id; on planner steps it equals `model_usage` field 7 (186/186) | 480 |
| 38 | — | 1 for built-in tools, 3 for MCP tools | 158 tool steps |

## Step types

### User input (type 14, body field 19)

`CortexStepUserInput` (binary).

| Field | Content | Observed |
|---|---|---|
| 1 | `query` (binary) | never set (0/56) |
| 2 | the user's text, without the wrapper the transcript adds | 56/56 |
| 3 | items, repeated `{1 text}`; one item whose text equals field 2 | 56/56 |
| 4 | empty string | 56/56 |
| 12 | `user_config` (binary): the full per-request configuration (model enum, workspace URI, tool permissions, hook and skill settings, local skill directories) | 56/56 |
| 13 | byte-equal to field 12 | 18/56 |
| 18 | small message `{3 {1 {1, 3, 5}}}`; meaning unknown | 56/56 |

The earlier draft names field 5 `images` and field 9 `media` (binary).
Neither appears in the sample.

### Planner response (type 15, body field 20)

One planner step is one model request (inferred from usage: one usage
record per planner step, see below). `CortexStepPlannerResponse` (binary).

| Field | Name (binary) | Content | Observed |
|---|---|---|---|
| 1 | `response` | visible text | 77/186 |
| 3 | `thinking` | thinking text | 19/186 |
| 6 | `message_id` | provider message id; equals usage field 7 | 186/186 |
| 7 | `tool_calls` | repeated `ChatToolCall` `{1 id, 2 name, 3 arguments JSON, 7 signature}` | 159 calls on 112 steps |
| 8 | `modified_response` | equal to field 1 (both absent on the other 109) | 186/186 |
| 11 | `thinking_duration` | `google.protobuf.Duration` | 19/186, exactly the steps with thinking text |
| 12 | `stop_reason` | enum number: 2 on 185 steps, 16 on the canceled step | 186/186 |
| 14 | `thinking_signature` | signature `{2 {1 bytes}}`; see [signatures](#signatures) | 74/186 |
| 15 | `provider_assigned_message_id` | equal to field 6 | 186/186 |

A planner step carries text, tool calls, or both: text only 74, calls
only 109, both 3 (observed). Tool call ids look like `call_<digits>`
(observed). Thinking token counts are non-zero on 31 planner steps, of
which 19 carry thinking text; the other 12 spent thinking tokens with no
thinking text stored (observed).

### System message (type 101, body field 114)

`CortexStepSystemMessage` (binary). Text injected into the model's
context by `agy`, not by the user.

| Field | Content | Observed |
|---|---|---|
| 1 | text as the model sees it | 80/80 |
| 2 | display block: `{1 title, 4 flag, 10 {1 text, 3 command info}}` | 55/80 |
| 3 | kind string | 75/80 |
| 4 | notification `{1 id, 2 conversation id, 3 task id, 4 result text, 5 status, 6 timestamp, 10 title, 12 {1 {1 conversation id, 2 index, 3 ChatToolCall}}}` | 28/80 |

Observed kinds: `work_efficiently_reminder` 27, `task_notification` 24,
`hook_json_SessionStart` 20, `agent_message` 2, `hook_json_PreInvocation`
2, no kind 5. Hook kinds carry source 6, the others source 5. On a
headless resume `agy` appends a kindless system step announcing that
background tasks were stopped by a restart (spike).

### Checkpoint (type 23, body field 30)

`CortexStepCheckpoint` (descriptor). `agy`'s context compaction: a
model-written summary that stands in for the steps it covers in later
prompts. One sample in the 1.5.20 survey: `idx` 364 of a 506-step
conversation. Evidence that it is compaction (observed): the last
planner step before it (`idx` 362) read 506,263 cache tokens and 2,256
input tokens; the first planner step after it (`idx` 365) read 19,273
input tokens and no cache, and the following steps grow from there.

Step: `{1 23, 4 3, 5 metadata, 30 body}`. Metadata source is 5 (system).
The metadata carries model usage (`input` 5,692, `output` 3,543,
`cache_read` 508,520, `thinking` 73) under a provider message id that no
planner step uses, and `gen_metadata` has no row for it (observed); this
is the summarizing request. See [token accounting](#token-accounting).

Body fields present in the sample (names: descriptor; values: observed):

| Field | Name | Content in the sample |
|---|---|---|
| 5 | `session_summary` | the summary, `<summary>\n### 1. Task Overview…</summary>` |
| 12 | `included_step_index_end` | 364, the checkpoint's own `idx` |
| 24 | `render_latest_checkpoint` | 1 |
| 26 | `accumulated_sections` | repeated `{1 key, 2 title, 4 items {1 id, 2 google.protobuf.Any, 3 render info}}`; three sections, keys `background_tasks`, `skill_used` (title "Skills Used"), `file_diffs` (title "Agent Edits") |
| 27 | `total_subagent_count` | 0 (a proto3 `optional`, so 0 is written) |
| 28 | `summary_prompt_content_id` | 32 hex characters |
| 29 | `summary_content_id` | 32 hex characters |
| 30 | `captured_user_requests` | repeated `{1 text, 2 media}`; 6 entries equal to the text of the 6 user inputs before the checkpoint, in order (6/6) |

The descriptor defines further fields that the sample does not set:
`checkpoint_index` 1, `included_step_indices` 3, `user_intent` 4,
`code_change_summary` 6, `edited_file_map` 7, `memory_summary` 8,
`intent_only` 9, `conversation_title` 10, `included_step_index_start` 11,
`artifact_snapshots` 14, `conversation_log_uris` 15,
`model_summarization_failed` 16, `used_fallback_summary` 17,
`trajectory_file_diffs` 18, `user_requests` 19, `subagent_snapshots` 20,
`running_task_snapshots` 21, `render_user_message_step_index` 25,
`captured_parent_messages` 31.

The binary holds the prompt text "The following background tasks were
running at the time this checkpoint was created." (observed in the
binary's strings), so the `background_tasks` section is probably rendered
into the post-checkpoint prompt (inferred).

### Tool step (type 132, body field 140)

All 158 tool steps use one generic body (observed):

```
140 {
  1 { 1: "Path"  2: "/work/project/src/main.rs" }      // repeated: arguments as key/value strings
  2 {                                                  // result; absent while not finished
    1: "…"                                             // result text, what the model saw
    3 { … }                                            // render info for the UI
    4 { 1: "image/png" 2: <bytes> }                    // media (1 occurrence)
    6 { 1: "type.googleapis.com/exa.cortex.core.tools.<Name>" 2: <bytes> }   // typed result, google.protobuf.Any
    7: "file:///…/brain/<uuid>/.system_generated/steps/<idx>/output.txt"     // full output file
  }
}
```

Field 1's keys equal the keys of the call's arguments JSON in 158/158,
so the JSON in metadata field 4 is the source and field 1 is derived from
it (observed). Result field counts over the 148 results: text 142, render
info 131, output URI 113, typed result 72, media 1 (observed). The output
URI names the step's own conversation and `idx` in 113/113 (observed).

**Joining a result to its call.** A tool step answers the planner call
whose id equals the tool step's `metadata.tool_call.id` (field 5.4.1).
In the sample 158 of 159 calls have a tool step and no tool step lacks a
call; the one call without a result is on the canceled planner step that
ends its conversation (observed). A reader should join by id, not by
position.

**Status and result text** (observed, 158 tool steps):

| Status | Steps | Result |
|---|---|---|
| 3 done | 142 | result message with text in 142/142 |
| 2 running | 3 | result message without text |
| 6 canceled | 6 | no result message (4) or one without text (2) |
| 7 error | 7 | no result text in 7/7; the error text is in `error_details` |

**`error_details`** (payload field 31, and the `error_details` column):
`{2 message, 3 message}` with 2 and 3 equal in 7/7 (observed). The
messages are tool failures: a permission denial, a pre-tool hook
denial or hook failure, and an MCP timeout. Because 6 of the 7 error
steps have no result message, this is the only text for an error result.

**Background tasks** (payload field 148, and the `task_details` column).
A long-running call is moved to a background task (inferred). 27 tool
steps carry `{1 task id "<conversation id>/task-<n>", 2 log URI
"…/brain/<uuid>/.system_generated/tasks/task-<n>.log", 4 description,
7 title, 8 start timestamp}` (observed). The description equals
`Called tool "<name>" with arguments <arguments JSON>` in 23/27. The
title is the call's `toolSummary` argument. When the task ends, `agy`
writes the final output into the same tool step's result text (the 21
done task steps all have text) and appends a `task_notification` system
step whose field 4 names the task id and the originating call id (24/24
notifications match a task step earlier in the same conversation)
(observed).

**Permission fields.** Payload field 147 (2 steps) holds a permission
request and the user's answer: `{1 {21 {1 {1 kind "mcp"|"command",
2 target}, 2 command, 4 explanation, 5 summary, 7 shell}}, 2 {1 request
id, 2 answer}}`. Payload field 133 (1 step) holds a granted permission of
the same shape (observed).

### Observed tool names

From the planner's tool calls (observed, 159 calls):

| Name | Calls | Argument keys | Typed result |
|---|---|---|---|
| `read_file` | 31 | `Path` [, `StartLine`, `EndLine`] | `ReadFile` |
| `update_steps` | 26 | `steps` | none |
| `run_command` | 23 | `CommandLine`, `WaitMsBeforeAsync`, `toolSummary` [, `BypassSandbox`] | `RunCommand` |
| `call_mcp_tool` | 23 | `ServerName`, `ToolName`, `Arguments` | `McpTool` |
| `mcp_<server>_<tool>` | 50 | the MCP tool's own arguments plus `toolSummary` | none |
| `manage_task` | 2 | `Action`, `TaskId` | `ManageTask` |
| `send_message` | 1 | `Message`, `Recipient` | `SendMessage` |
| `invoke_subagent` | 1 | `TypeName`, `Role`, `Prompt` | `InvokeSubagent` |
| `write_file` | 1 | `Path`, `Content`, `Overwrite` | `FileEdit` |
| `edit_file` | 1 | `Path`, `Target`, `Replacement` | `FileEdit` |

`<server>` is the server name from the user's MCP configuration. An MCP
tool is reached either through the generic `call_mcp_tool` or under its
own `mcp_<server>_<tool>` name; only the generic route gets a typed
result. No search or web tool appears in the 1.5.18 / 1.5.19 sample; the
1.5.20 survey adds `search_web` (2 results, typed result `SearchWeb`)
and `ask_question` (1 result, typed result `AskQuestion`).

### Typed results (result field 6)

`google.protobuf.Any` `{1 type URL, 2 value}`, type URLs under
`type.googleapis.com/exa.cortex.core.tools.` (observed: `ReadFile` 29,
`RunCommand` 20, `McpTool` 17, `ManageTask` 2, `FileEdit` 2,
`SendMessage` 1, `InvokeSubagent` 1; 1.5.20 survey: `ReadFile` 185,
`FileEdit` 172, `RunCommand` 144, `McpTool` 17, `ManageTask` 7,
`InvokeSubagent` 4, `SearchWeb` 2, `SendMessage` 2, `AskQuestion` 1).
Field meanings below are inferred from the values and their relation to
the arguments and result text unless tagged descriptor. A reader keeps
the result text of every typed result; it decodes the value of
`FileEdit` and `InvokeSubagent` only.

**`FileEdit`** (2 samples: one create, one modify):

```
{ 1: kind               // Kind (descriptor): 1 CREATE, 2 OVERWRITE, 3 EDIT
  2: path               // absolute path
  3 { 2: line count of the old file (modify only)
      3 { 3 { 1: line text  2: tag } ... } }   // every line of the file, in order; tag 1 added, 2 removed, 3 unchanged
  4 { 1: lines added  2: lines removed }        // counters omitted when zero
  6: 1 }
```

Kinds in the 1.5.20 survey (observed, 172 results): 1 `CREATE` 37, all
from `write_file`; 2 `OVERWRITE` 1, from `write_file`, with lines tagged
added (124), removed (27) and unchanged (178), so `write_file` over an
existing file (inferred from the one sample); 3 `EDIT` 134, all from
`edit_file`.

The create sample has 1,555 lines, all tag 1, and `4 {1: 1555}`. The
modify sample lists all 1,555 lines of the old file: 1,550 tag 3 and 5
tag 2, with `3.2` 1555 and `4 {2: 5}`. The line list is the whole file,
not a hunk, so a unified diff is built by keeping changed lines plus a
context window. A `write_file` result with this value is accepted on
resume and the model quotes its lines (spike, one create with added
lines only).

**`InvokeSubagent`** (1 sample): `{1 {1 agent type, 2 role, 3 prompt,
4 flag, 7 model enum, 12 string}, 2 {1 child conversation id, 2 child
transcript URI, 3 workspace URI}}`. Field 1.3 equals the call's `Prompt`
argument, and 2.1 names the child conversation database (observed). See
[sub-agents](#sub-agents).

**`RunCommand`** (20 samples):

| Field | Content | Observed |
|---|---|---|
| 1 | exit code, omitted when 0; equals the code in the result text `Command exited with code N.` | 20/20 |
| 3 | sandbox record `{1 flag, 2 sandbox denial log}`; absent when `BypassSandbox` was set | 16/20; 2 on 6 |
| 5 | shell name | 20/20 |
| 6 | command line; equals the `CommandLine` argument | 20/20 |
| 7 | resolved working directory (the arguments carry none) | 20/20 |

The sandbox denial log (3.2) is not part of the result text in 6/6, so
the model did not see it in that form (inferred).

**`ReadFile`** (29 samples): `{1 lines returned, 2 bytes, 3 path,
4 first line, 5 last line, 6 bytes returned}`. Field 3 equals an argument
value in 29/29; field 4 is the `StartLine` argument or 1; 1 equals 5 in
27/29 (observed). The file content itself is the result text.

**`McpTool`** (17 samples): `{1 server name, 2 ChatToolCall {1 id, 2 MCP
tool name, 3 MCP arguments JSON}, 3 result string}`. Field 2.1 equals the
outer call id in 17/17. Field 3, when present (14/17), is contained in
the result text in 14/14 and equal to it in 5 (observed).

**`ManageTask`** (2): `{1 action, 2 task id}`, the two arguments.
**`SendMessage`** (1): `{1 UUID, 2 recipient, 3 message}` (observed).

**`SearchWeb`** (2, 1.5.20 survey): descriptor fields `query` 1,
`domain` 2, `web_documents` 3 (repeated `KnowledgeBaseItem`), `summary`
4, `third_party_config` 5. Both samples set all five; `web_documents`
entries hold grounding-redirect URLs and a site name (observed). The
result text (3.6 KB and 4.8 KB) is what the model saw.

**`AskQuestion`** (1, 1.5.20 survey): descriptor `{1 questions}`, each an
`AskQuestionEntry` `{1 question, 2 options, 3 is_multi_select,
4 selected_option_ids, 5 write_in_response, 6 skipped}`. The sample has
one question, three options shaped `{1 "1", 2 option text}` and
`selected_option_ids` `"3"` (observed); the result text is 158 bytes.

**Media.** One `read_file` result of a PNG file carries `4 {1
"image/png", 2 <51,241 bytes>}` next to a 115-byte result text and a
`ReadFile` value with only fields 2 and 3 (observed). This is the only
image in the sample.

### Signatures

Every planner step carries exactly one signature (observed, 186/186):

- on planner field 14 when the step has no tool calls (74 steps);
- on field 7 of the first tool call when it has tool calls (112 steps;
  never on a later call).

The signature is a message `{2 {1 bytes}}`; the bytes were 157 long in
the samples printed (observed). The earlier draft lists
`ChatToolCall.thought_signature = 6` (string) and `thinking_signature =
7` (bytes) (binary); field 6 never appears, and field 7 is a nested
message, not raw bytes. The tool step's `metadata.tool_call` repeats the
call's signature (111 tool steps).

Signatures are not tied to thinking text: 73 of the 74 field-14
signatures sit on steps with no thinking text, and 18 of the 19
thinking texts sit on steps whose signature is on a tool call (observed).
They match Gemini's per-response thought signatures (inferred).

`agy` resumes a conversation whose steps carry no signatures, with
unsigned thinking and unsigned tool calls, on Gemini 3.8 Flash, Gemini 4
Neon and Claude Sonnet 5.5 (spike).

## `gen_metadata` and model names

One row per model generation. `data` is a protobuf (observed, 188 rows):

| Field | Content | Observed |
|---|---|---|
| 1 | chat model message (below) | 188 |
| 2 | packed varints: the step indices this generation produced; it contains the planner step at the same ordinal | 186; 186/186 |
| 3 | large configuration blob (about 5 KB) | 39 |
| 4 | execution id (equals step metadata field 12) | 188 |
| 5 | short bytes | 3 |
| 8 | 363-byte blob | 188 |

Chat model message (field 1): 3 model enum number (188/188), 4 usage with
the same layout as step metadata field 9 (186), 19 model id string such
as `gemini-3.8-flash-n` (186), 21 display name such as
`Gemini 3.8 Flash (Low)` (188), and further configuration and prompt
fields (2, 8, 9, 10, 11, 12, 16, 17, 20 repeated).

40 of 41 conversations have one row per planner step. One has 2 extra
rows with no usage and no planner step; they carry no spend (observed).

Step metadata carries only the model enum number (field 11). The
conversation's own `gen_metadata` rows pair each number with a name in
188/188 rows, so a reader builds the number-to-name map per conversation
and needs no shipped enum table. Observed values: 1320 (Gemini 3.8 Flash
(Low), 161 planner steps) and 1532 (Gemini 4 Neon (High), 25). The
`--model` names `agy` accepts on the command line (`gemini-3.8-flash-low`,
`gemini-4-neon-low`, `claude-sonnet-5-5-low`) are a third spelling
(spike).

`agy` tolerates a `gen_metadata` row holding only fields 19 and 21 of the
chat model message, keeps it and appends its own rows after it (spike).
`executor_metadata` and `gen_metadata` may be empty in a resumed file
(spike).

## Token accounting

Usage lives in step metadata field 9 (`ModelUsageStats`, binary), on
planner steps: 186 of 186 planner steps, including the one canceled
step (observed). In the 1.5.18 / 1.5.19 sample no other step type
carries it. In the 1.5.20 survey the one checkpoint step also carries
usage, for the summarizing request, and `gen_metadata` has no row for
it; in that conversation the sum of step usage exceeds the sum of
`gen_metadata` usage by exactly the checkpoint's counts (observed).

| Field | Name (binary) | Meaning | Observed |
|---|---|---|---|
| 1 | `model` | model enum number | 186 |
| 2 | `input_tokens` | prompt tokens not read from cache | 186 |
| 3 | `output_tokens` | all output tokens, including thinking | 186 |
| 4 | `cache_write_tokens` | cache writes | 0 |
| 5 | `cache_read_tokens` | prompt tokens read from cache | 141 |
| 6 | `api_provider` | enum; 24 in 186/186 | 186 |
| 7, 11, 12 | `message_id`, `response_id`, `provider_assigned_message_id` | provider ids; equal to each other | 186 |
| 8 | — | `{1 "sessionID", 2 value}` | 186 |
| 9 | `thinking_output_tokens` | thinking part of field 3 | 31 |
| 10 | `response_output_tokens` | non-thinking part of field 3 | 186 |

What the evidence shows:

- Counts are per request, not cumulative. Within a conversation `input`
  stays near the size of the new content while `cache_read` grows with
  the context (observed), so `input` excludes cache reads (inferred from
  that pattern).
- `output == thinking + response` in 186/186 (observed).
- `agy`'s headless envelope reports conversation totals that are the sum
  of per-step usage; its `total_tokens` is input plus output, excluding
  cache read (spike). Usage written into a hand-written database is added
  into those totals: two planner steps of 1,200 input, 300 cache read, 50
  output and 20 thinking raised the totals by exactly that amount (spike).
- Three records agree. The sum of step usage equals the sum of
  `gen_metadata` usage in 41/41 conversations (observed). Per-step input,
  output and cache-read counts equal `transcript_full.jsonl` in 185/185
  steps that have a transcript line (observed by the design survey of the
  real store; `brain/` was not in the copy). Store totals: input
  1,028,867; output 60,718; cache read 2,525,922; thinking 10,448;
  response 50,270; cache write 0.
- A sub-agent's spend is recorded in the child database (input 15,966,
  output 156, cache read 18,450 in the one sample). The parent's usage
  is only on its own planner steps (observed).

Rules for a reader:

1. Read usage from step metadata field 9 only, once per planner step,
   whatever the step's status. Do not also add `gen_metadata` usage; it
   is the same spend. A checkpoint step's usage is real spend that no
   planner step records; this crate does not carry it (known loss, see
   [field survival](#field-survival)).
2. `input_tokens` = field 2; `cache_read_tokens` = field 5;
   `cache_write_tokens` = field 4; `output_tokens` = field 3, which already
   includes thinking; the reasoning breakdown
   (`breakdowns["output"]["reasoning"]`) = field 9. Do not add field 9 or
   10 to field 3.
3. An absent counter is absent (proto3 omits zeros), not zero.
4. One planner step is one provider message, so its usage is a message
   total; there is no per-step attribution to derive.
5. Fold each child sub-agent database into its parent's
   `DelegatedWork.turns` (matching `toolpath-gemini` and
   `toolpath-copilot`), and do not list child databases as separate
   top-level sessions, so each database's spend appears in exactly one
   document. Under `agent-coding-session/v1.1.0`, the parent path's
   per-step sum equals the main-line spend (the nested sub-agent turns
   carry their own `token_usage` inside `extra["delegations"]` until the
   shared deriver emits sub-agent turns as DAG branches).

## Sub-agents

A sub-agent is a separate conversation database (observed, 4 depth-1
samples on 1.5.19):

- The parent has an `invoke_subagent` call (arguments `TypeName`, `Role`,
  `Prompt`) and a tool step whose `InvokeSubagent` typed result names the
  child conversation id (value field 2.1) and the child's transcript URI.
- The child's `trajectory_metadata_blob` has field 5 = parent id, field
  6 = root id (equal to the parent at depth 1), field 17 = depth 1, and
  field 8 = the sub-agent spec. Its `trajectory_meta` has the same type
  and source (4, 17) as a top-level conversation. Its summaries row has
  `parent_conversation_id`, `nesting_depth` 1 and `agent_name` `self`.
  `conversation_parents` and `parent_references` are empty.
- The child has no user-input step. Its first steps are a
  `hook_json_SessionStart` system step and an `agent_message` system
  step whose text contains the parent's prompt; then planner and tool
  steps follow.
- A `send_message` call (1 in the sample, typed result `SendMessage`)
  and `agent_message` system steps (2, one of them the child's prompt)
  carry messages between conversations (inferred from their fields).

## `agy` 1.4.8

The three 1.4.8 fixtures (`test-fixtures/antigravity/`, see
[sourcing](#sourcing-posture)) hold 19 steps: 4 user inputs, 4 planner
responses, 1 tool step (`read_file`), 1 system message and 9 type-17
error steps. This crate's reader reads them without change, and in each
the summed step usage equals the `input_tokens` and `output_tokens` of
the envelope `agy` printed (`crates/toolpath-antigravity/tests/real_fixture.rs`).
Compared with the 1.5.x tables above (1.4.8 fixtures):

- The same: the conversation database DDL, `user_version` 1 and WAL
  mode; `trajectory_meta` type 4 and source 17; the user input (19),
  planner (20), system message (114) and tool (140) body layouts, with
  the user text at field 2 and field 1 unset; usage fields 1, 2, 3, 7 and
  10; the `ReadFile` typed result; the tool step joined to its call by
  id; the kindless restart notice as a system step after a
  `--conversation` resume (`multi`).
- Type 17 `ERROR_MESSAGE` occurs: 9 steps, none in the 1.5.18 / 1.5.19
  sample or the 1.5.20 survey. Source 5, status 3, body field 24:
  `{3 {1 short message, 2 error text, 3 error text with a stack trace,
  6 "<trajectory id>-<n>", 7 HTTP status, 9 error text}, 5 varint}`. In
  `plain`, `agy` wrote one per retry of a 503 between the user input and
  the answer (8 steps, "API error (attempt N)" for N 1 to 8, inner fields
  2 and 6 only); in `multi`, one for the 429 that ended the run (all six
  inner fields, field 5 = 1). The reader does not decode it; it becomes a
  `step.error_message` event with no data.
- The `render_info` column is set on the tool step, byte-equal to its
  result field 2.3 (1/1; NULL in 480/480 on 1.5.18).
- The planner step with a tool call carries a signature on field 14 and
  another on the call's field 7 (1/1); in the 1.5.18 / 1.5.19 sample a
  step never has both. The three planner steps without calls carry field
  14 only.
- Absent here, set on 1.5.18 / 1.5.19: planner field 15 (0/4; 186/186
  there); usage fields 6, 8, 11 and 12 (0/4; 186/186 there); trajectory
  blob field 25 (0/3; 41/41 there), field 15 (0/3; 40/41 there) and
  workspace field 1.2 (0/3; 41/41 there), so the blob's field 1 is
  `{1 uri, 3 ""}`.
- No usage has thinking tokens, so `output_tokens` equals
  `response_output_tokens` (4/4).
- `conversation_summaries.db` has `user_version` 3 and the same
  `conversation_summaries` DDL, and none of the other tables
  (`conversation_parents`, `search_schema_version`, the FTS index).
- Model enum 1073, `gen_metadata` id `gemini-3.6-flash`, display name
  `Gemini 3.6 Flash (Low)`, for runs with `--model gemini-3.6-flash-low`.
  `multi` has a second `gen_metadata` row for the failed generation, with
  no usage, no step indices, and the error text in field 5.

## Writing a compatible database

Verified by the spikes (headless, `agy` 1.5.18). A projector must create
a new file under a fresh UUID and never write into an existing database.

**Minimum `agy` accepts:**

1. `conversations/<uuid>.db`, mode `0600`, with all seven tables in the
   DDL above and `PRAGMA user_version = 1`.
2. One `trajectory_meta` row: a fresh trajectory UUID, `cascade_id` equal
   to the file stem, type 4, source 17. A copy of a valid database under a
   new file name fails with "trajectory not found" because `cascade_id`
   no longer matches.
3. One `steps` row per step: `idx` contiguous from 0, `step_type` and
   `metadata` equal to the payload's fields 1 and 5, status 3,
   `has_subtrajectory` and `step_format` at their defaults, the other
   blob columns NULL, and `step_payload` holding the step.
4. `gen_metadata` and `executor_metadata` may be empty.

A database with no `trajectory_metadata_blob` row resumes, but its
summaries row gets an empty `workspace_uris` (spike, one run). Write the
row: `{1 {1 uri, 2 uri}, 2 created-at, 7 uri, 18 "default-cli-project"}`;
`agy` copies field 7 into the summaries row (spike).

**Step layouts written and accepted** (field numbers as above):

```
Step            {1 type, 4 3, 5 metadata, <body field> body}
metadata        {1 {1 seconds}, 3 source}           // source 4 user, 2 model, 5 system
tool metadata   {1 {1 seconds}, 3 2, 4 {1 call id, 2 name, 3 arguments JSON}}
user (19)       {2 text, 3 {1 text}}
planner (20)    {1 text, 3 thinking, 7 {1 call id, 2 name, 3 arguments JSON} ...}
tool (140)      {1 {1 key, 2 value} ..., 2 {1 result text [, 6 typed Any]}}
system (114)    {1 text}
usage (meta 9)  {2 input, 3 output, 5 cache read, 9 thinking, 10 response}
```

Accepted by the spikes: a fully hand-written conversation (the model
answered from its synthetic user text and synthetic tool result); a
system step (the model quoted its text); usage on planner metadata; a
`write_file` step with a `FileEdit` typed result (the model quoted the
file's lines); a `gen_metadata` row with only a model string; unsigned
thinking and tool calls; a tool name that is not an Antigravity tool
(`Bash`, on Gemini 3.8 Flash). All of these resumed under the requested
id with no errors or warnings in the log.

**What `agy` regenerates or adds on resume** (spike): switches the file
to WAL mode; appends fully formed user, system and planner steps after
the written ones, with all metadata fields; appends its own
`gen_metadata` and `executor_metadata` rows; creates the summaries row;
sets `cache/last_conversations.json` for the working directory to the
resumed id; creates `brain/<uuid>/` and `presence/<uuid>.lock`; appends
a kindless system step about stopped background tasks.

Usage written into planner metadata is added to the conversation totals
`agy` reports, so write each planner step's usage exactly once, and omit
zero counters rather than writing zeros.

**Silent failure.** When a file is rejected (seen with one of the seven
tables missing), `agy` skips it, starts a new conversation, answers the
prompt and reports `SUCCESS`. No summaries row is created for the
rejected file. The only signals are that the envelope's
`conversation_id` differs from the id passed to `--conversation`, and
that the new conversation does not know the prior context (spike). A
caller must compare the returned `conversation_id` with the requested
one.

**Live cross-harness verification (`agy` 1.5.19, 2026-11-30):** projected the
47-turn Claude fixture (`test-fixtures/claude/convo.jsonl`) via `path p export
antigravity --project` into a throwaway `HOME` (66 steps, including error-status
tool steps with `error_details` and token usage) and resumed with `agy
--conversation <uuid> --model gemini-3.8-flash-low -p … --output-format json`.
`agy` returned `SUCCESS` under the requested conversation id, accurately quoted
the denied path from a projected `status = 7` `error_details` step and the
sub-agent's finding, folded the projected token counts into its envelope,
indexed the conversation in `conversation_summaries.db` (69 steps) with zero log
errors/warnings, and re-imported cleanly back through `path p import antigravity`
and `path p validate`.

**Not verified when written:** typed results other than `FileEdit` and
`InvokeSubagent`; written signatures; the system-message kind string; model
enum numbers; `annotations/` titles; rendering in the interactive TUI; any
model family other than Gemini 3.8 Flash, Gemini 4 Neon and Claude Sonnet 5.5;
a resume of a conversation with a written checkpoint (below).

### Writing a checkpoint

The projector writes a `step.checkpoint` event as a type-23 step, built
the way the one observed checkpoint is (observed sample; not verified by
a resume):

```
Step         {1 23, 4 3, 5 {1 created-at, 3 5}, 30 body}
body (30)    {5 summary, 12 own idx, 24 1, 30 {1 text} ...}
```

The summary comes from the event. The rest is rebuilt at projection:
`included_step_index_end` is the step's own `idx` in the written file,
`captured_user_requests` holds the text of every user-input step written
before it, in order, and `render_latest_checkpoint` is 1. No usage is
written (the IR event carries none). `accumulated_sections`,
`total_subagent_count` and the two content ids are not written.

What was checked against the real `agy` (1.5.20, 2026-12-01, throwaway
`HOME`, no model request): a database projected by `path p export
antigravity --project` from a hand-written document (user input,
planner with a 135 KB `read_file` result, planner, checkpoint; 5 steps)
was loaded at startup by `agy --conversation <uuid> -p … --output-format
json`. The log shows `GetConversationDetail: found conversation <uuid>`
and a summaries reconcile that restored 1 conversation; `agy` wrote a
summaries row with `step_count` 5 and the first user text as preview,
and `cache/conversation_metadata.json` with `NumSteps` 5, `Loaded` true
and `UpdatedAt` equal to the checkpoint step's created-at. Print mode
then stopped: `silent auth failed`, interactive OAuth, `authentication
failed or timed out`, envelope `status` `ERROR` with zero usage. `agy
acp` answers `session/load` with `Authentication required` before
replaying history. So whether `agy` replaces the covered steps with the
written summary, and whether it needs `included_step_index_end`,
`captured_user_requests` or `render_latest_checkpoint` for that, is not
verified.

The run used no API key. The headless sign-in that PR #387 used on 1.4.8
(`"modelProvider": "gemini"` in the throwaway `HOME`'s
`antigravity-cli/settings.json` plus `GEMINI_API_KEY`; see
[resume and headless usage](#resume-and-headless-usage)) has not been
tried for this check, or on any 1.5.x.

## Field survival

How each native field fares on Antigravity → Toolpath → Antigravity, in
one of four dispositions:

- **Carried**: held by an existing typed IR field;
- **Regenerated**: rebuilt by `agy` or synthesized by the projector, so
  nothing needs carrying;
- **Needs a typed field**: lost on a round trip until the IR has a typed
  field for it; each is a proposal, not an assumption;
- **Dropped**: not carried, for the stated reason.

The IR is a closed typed set: no Antigravity detail travels in a
string-keyed map. Resume works without every field in the third group
(spike), so none of them blocks resume.

### Conversation level

| Native field | Disposition | Notes |
|---|---|---|
| file stem / `cascade_id` | Carried | conversation id |
| `trajectory_id`, type, source | Regenerated | fresh UUID; constants 4 and 17 |
| blob 7 (and 1.1, 1.2) workspace URI | Carried | `SessionBase.working_dir` with `file://` removed |
| blob 2 created-at | Regenerated | written from the first turn's time |
| blob 18 project id | Regenerated | constant `default-cli-project` |
| blob 5 parent id, 6 root id, 17 depth | Regenerated | child DBs are folded into the parent's `DelegatedWork.turns` on derive; the projector writes parent and child DBs together and assigns fresh UUIDs + parent/root/depth links |
| blob 3, 4, 8, 10, 15, 25; blob 1.3, 1.4 | Dropped | unknown ids, flags and per-machine configuration; 8 repeats the parent's `InvokeSubagent` spec |
| `gen_metadata` model name (chat model 19, 21) | Carried | `Turn.model` takes the API-style id (field 19, e.g. `gemini-3.8-flash-n`, `gemini-4-neon`), falling back to field 21; written back as one row per planner step |
| `gen_metadata` everything else, `executor_metadata` | Dropped | per-machine configuration and the system prompt, not conversation content |
| `parent_references`, `battle_mode_infos` | Dropped | empty in 41/41 |
| `annotations/<uuid>.pbtxt` title | Carried (derive only) | `Path.meta.title` through the derive configuration; the projector writes no annotation, and whether `agy` generates a title for a projected conversation is not verified |
| `conversation_summaries.db` row | Regenerated | `agy` builds it on open |
| `cache/conversation_metadata.json` | Regenerated | a cache of the summaries row; not read, not written |
| `cache/last_conversations.json` | Regenerated | `agy` sets it on resume |
| `brain/`, `presence/`, `implicit/` | Dropped | working files of the source machine; `implicit/` is unreadable |

### Step level

| Native field | Disposition | Notes |
|---|---|---|
| `idx`, step order | Carried | item order |
| `step_type` | Carried | turn role and tool structure; for a step type the reader does not decode, the event name `step.<name>` |
| `metadata` column, `step_type` column | Regenerated | copies of payload fields 5 and 1 |
| `has_subtrajectory`, `step_format`, `render_info`, `permissions` columns | Regenerated | defaults or NULL in 480/480 |
| status 3 done | Carried | default |
| status 7 error | Carried | `ToolResult.is_error` |
| status 2 running, 6 canceled | Needs a typed field | 3 and 7 steps; no IR field for an unfinished or canceled step |
| metadata 1 created-at | Carried | `Turn.timestamp` |
| metadata 3 source | Regenerated | from the role (4 user, 2 model, 5 system); the 5/6 split goes with the system-message kind |
| metadata 6, 7, 8, 32 timestamps; planner 11 thinking duration | Needs a typed field | step timing beyond created-at; low value |
| metadata 9 usage fields 2, 3, 4, 5, 9 | Carried | `Turn.token_usage` with the reasoning breakdown |
| metadata 9 field 10 | Regenerated | output minus thinking (186/186) |
| metadata 9 fields 1, 6, 7, 8, 11, 12 | Dropped | enum numbers and provider ids; `Turn.provider` takes a string, and field 6 is a number |
| metadata 11 model enum | Dropped | the model name is carried instead; no enum table is shipped |
| metadata 12, 20, 35 ids | Regenerated | not written by the spikes; resume does not need them (spike) |
| metadata 26 status history | Dropped | timeline of state changes; the final status is the step status |
| metadata 33 | Dropped | unknown flag on 7 system steps |
| metadata 34 permission decision | Dropped | the local permission policy's verdict; a denial shows as an error result |
| metadata 38 built-in/MCP flag | Regenerated | follows from the tool name (inferred); not written by the spikes |

### Bodies

| Native field | Disposition | Notes |
|---|---|---|
| user 2 text | Carried | `Turn.text`, role user |
| user 3 items, 4 empty string | Regenerated | one item equal to the text (56/56); empty |
| user 12, 13 configuration | Dropped | per-request configuration (permissions, hooks, skill paths), not content |
| user 18 | Dropped | unknown small message |
| planner 1 response | Carried | `Turn.text`, role assistant |
| planner 3 thinking | Carried | `Turn.thinking` |
| planner 7 calls: id, name, arguments | Carried | `ToolInvocation` |
| planner 8 modified response | Regenerated | equal to 1 (186/186) |
| planner 6, 15 message ids | Dropped | provider ids; resume does not need them |
| planner 12 stop reason | Needs a typed field | `Turn.stop_reason` exists as a string, but the values are enum numbers (2, 16) whose names are not known; writing the number would put a provider code where other providers write names |
| planner 14 signature, call field 7 signature | Dropped (0.1 known loss) | one per planner step, mostly on steps with no thinking text; dropped in 0.1 (resume works without signatures across Gemini 3.8 Flash, Gemini 4 Neon, and Claude Sonnet 5.5) |
| system 1 text | Carried | `Turn.text`, role system |
| system 3 kind (and source 5/6) | Needs a typed field | low value |
| system 2 display block, 4 notification | Dropped | UI rendering and task bookkeeping; the text in field 1 is what the model saw |
| tool 1 arguments as key/value | Regenerated | from the arguments JSON (158/158) |
| tool 2.1 result text | Carried | `ToolResult.content` |
| tool 2.3 render info | Regenerated | UI labels; resume works without them |
| tool 2.4 media | Needs a typed field | 1 occurrence (a PNG on a `read_file` result); `ToolResult` holds only text |
| tool 2.7 output-file URI | Dropped | a path into the source machine's `brain/` |
| `FileEdit` typed result | Carried | `FileMutation`: path, operation (1 add, 3 update), `tool_id`, `raw_diff` built from the tagged lines; written back as `FileEdit` |
| `FileEdit` unchanged lines outside diff context, fields 3.2, 4, 6 | Dropped | the full file is not carried; counters follow from the diff |
| `InvokeSubagent` typed result | Carried | `DelegatedWork`: `agent_id` = child id, prompt, result text, and `turns` folded from the child database when present; projector writes parent + child DBs together |
| `InvokeSubagent` transcript and workspace URIs, spec fields | Dropped | paths of the source machine; the spec repeats the call's arguments |
| `RunCommand` fields 1, 6 | Dropped | the exit code is in the result text (20/20) and the command line is the argument (20/20) |
| `RunCommand` fields 3, 5, 7 | Dropped | sandbox log, shell name and resolved working directory of the source machine; the IR's environment snapshot is per turn, not per call |
| `ReadFile` all fields | Dropped | counters and a path already in the arguments; the content is the result text |
| `McpTool` all fields | Dropped | server, tool and arguments repeat the `call_mcp_tool` arguments; the result string is contained in the result text (14/14) |
| `ManageTask`, `SendMessage` | Dropped | repeat the call's arguments |
| `error_details` (payload 31) | Carried | `ToolResult.content` with `is_error` true; the only error text in 6 of 7 error steps |
| `task_details` (payload 148) | Dropped | background-task bookkeeping: the final output is written into the step's result text, the completion notice is a system turn, and the log URI points into the source machine's `brain/` |
| permission request (147), granted permission (133) | Dropped | interactive permission prompts of the source machine; a denial shows as an error result |
| `SearchWeb`, `AskQuestion` typed results | Dropped | the result text is carried as `ToolResult.content`; the query, documents, domain, options and selections are not |
| checkpoint step (type 23) position and timestamp | Carried | a `ConversationEvent` with `event_type` `step.checkpoint`, at the step's place in the item stream, `parent_id` the item before it; written back as a type-23 step |
| checkpoint 5 `session_summary` | Carried | event `data["session_summary"]`, the only data key |
| checkpoint 12 `included_step_index_end` | Regenerated | the written step's own `idx` (equal in 1/1) |
| checkpoint 30 `captured_user_requests` | Regenerated | the text of the user inputs written before the checkpoint (equal in 6/6); media on a request is not carried |
| checkpoint 24 `render_latest_checkpoint` | Regenerated | constant 1 (1/1) |
| checkpoint metadata usage | Dropped (known loss) | the summarizing request's spend (5,692 input, 3,543 output, 508,520 cache read, 73 thinking in the sample); `ConversationEvent` has no token field, so this spend is not counted in a derived path and a written-back checkpoint carries no usage |
| checkpoint 26 `accumulated_sections` | Dropped (known loss) | UI sections of the source machine (background tasks, skills used, file diffs); the background-task section may feed the post-checkpoint prompt (inferred) |
| checkpoint 27 `total_subagent_count`, 28 and 29 content ids | Dropped (known loss) | meaning beyond the descriptor names unknown |
| checkpoint metadata ids and timestamps other than created-at | Dropped | as for other steps |
| a checkpoint or undecoded step inside a sub-agent database | Dropped (known loss) | `DelegatedWork.turns` holds turns only, so a child conversation's events are not carried |
| any other step type (undecoded) | Carried as a name only | a `ConversationEvent` named `step.<name>` from the `CortexStepType` table (`step.type_<n>` for an unlisted number), at its place, with no data; the body and any usage are not carried, and the event is not written back (known loss) |
| a step that fails to decode | Carried as a name and an error only | a `ConversationEvent` named as for its step type, at its place, with `data["decode_error"]` the decoder's message and nothing else; the body, usage and tool-call join are lost, and the event is not written back (known loss). A tool step that fails to decode leaves its planner call without a result |

## Resume and headless usage

- `agy --conversation <uuid>` resumes by id, also with `-p` (spike; docs).
  Run it in the conversation's workspace directory.
- `agy -c` / `--continue` resumes the most recent conversation for the
  current directory through `cache/last_conversations.json` (docs).
- `/resume` (aliases `/switch`, `/conversation`) opens a picker over the
  summaries cache (docs).
- `agy -p "<prompt>" --output-format json` prints one JSON envelope
  (observed on 1.1.13 by the earlier draft; used on 1.5.18 by the
  spikes):

  ```json
  {"conversation_id":"00000000-0000-4000-8000-000000000001","status":"SUCCESS","response":"…","error":"",
   "duration_seconds":4,"num_turns":1,
   "usage":{"input_tokens":0,"output_tokens":0,"thinking_tokens":0,"cache_read_tokens":0,"total_tokens":0}}
  ```

  `status` is one of `SUCCESS`, `ERROR`, `CANCELED`, `INTERRUPTED`,
  `INVALID`, `WAITING`, `RUNNING`; the exit code is 0 only on `SUCCESS`
  (docs). The `usage` block is the conversation total (spike).
- Flags used by the spikes: `--model <name>`, `--print-timeout 120s`
  (spike). `--output-format stream-json` emits NDJSON `init`,
  `step_update` and `result` events; `--input-format stream-json` reads
  `{"event":"user","message":{"content":"…"}}` lines from stdin (docs).
- Sign-in is an interactive Google OAuth flow stored in the OS keychain,
  so `HOME` override alone isolates the store but not the credentials
  (docs). The spikes ran with an overridden `HOME` and the keychain
  sign-in of the machine (spike). On 1.5.20 a run in a throwaway `HOME`
  stopped at interactive sign-in (see
  [writing a checkpoint](#writing-a-checkpoint)).
- Headless sign-in with an API key: the author of PR #387 ran `agy`
  1.4.8 on Linux aarch64 in a throwaway `HOME` with no browser sign-in by
  setting `"modelProvider": "gemini"` in
  `<HOME>/.gemini/antigravity-cli/settings.json` and putting an AI Studio
  key in `GEMINI_API_KEY` in the environment; no browser opened
  (`test-fixtures/antigravity/SOURCE.md`, which also gives the commands).
  We have not tried this on 1.5.x, so whether 1.5.x still honours
  `modelProvider` and `GEMINI_API_KEY` is not known. If it does, the
  checkpoint resume check could run in a throwaway `HOME` without the
  machine's keychain sign-in (inferred). Until a headless sign-in is
  shown to work on the version in use, `agy` cannot run in CI.

## References

- Repository (README, CHANGELOG, examples):
  <https://github.com/google-antigravity/antigravity-cli>
- Docs: <https://antigravity.google/docs/cli/overview>,
  <https://antigravity.google/docs/cli/headless>,
  <https://antigravity.google/docs/cli/commands/resume>
- Gemini CLI consumer deprecation:
  <https://developers.google.com/gemini-code-assist/docs/deprecations/code-assist-individuals>
- Python SDK (its protos describe the SDK wire, not the store):
  <https://github.com/google-antigravity/antigravity-sdk-python>
- Earlier 1.1.13 draft with the descriptor-derived names: PR #364.
