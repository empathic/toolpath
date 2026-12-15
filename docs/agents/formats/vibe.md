# Mistral Vibe session format

Reference for the session logs [Mistral Vibe](https://github.com/mistralai/mistral-vibe)
writes, as read by `toolpath-vibe`. Compiled from Vibe **source v3.1.5**
(paths below are relative to its `vibe/` package), plus one real
`meta.json` from a 3.1.5 run on macOS.

Date: **2026-12-15**. Two evidence levels are used throughout:

- **observed**: seen on disk in a real 3.1.5 session. Only one session
  exists, it failed before any turn (the model needed a paid plan), so
  it has a `meta.json` and no messages.
- **source-only**: read from the code, never seen in a real log. Every
  `messages.jsonl` line type below is source-only. No real session with
  messages has been recorded yet, so there is no golden; tests are
  synthetic. Revisit when a sample exists.

## Root

`$VIBE_HOME/logs/session`, with `VIBE_HOME` defaulting to `~/.vibe`
(`session_logging.save_dir` can relocate it, `core/config/models.py:115`;
the reader does not read that setting: use `with_session_dir`).

## Two layouts

| Layout | Folder | Written by |
|---|---|---|
| Legacy ("historical") | `session_<stamp>_<id8>/` | the legacy `AgentLoop` backend |
| Unified | `unified/<session_id>/` | the unified harness backend |

Where `unified` comes from: the session backend kind is
`Literal["legacy", "unified"]` (`app_server/_session_backend_port.py:107`),
and the unified backend roots a session at
`<storage_root>/unified/<session_id>`
(`app_server/_unified_harness_backend_adapter.py:1752`; also swept at
`core/session/session_permissions.py:76`). 3.1.5 writes new sessions
there. The older layout is the legacy one: folders named
`{session_prefix}_*_{id[:8]}` (`core/session/session_loader.py:161,200`,
`core/session/session_interop.py:161`), each with `meta.json`
(`core/session/session_index.py:20`) and `messages.jsonl`
(`session_index.py:21`). The `YYYYMMDD_HHMMSS` middle is known only from
a test stub (`tests/stubs/historical_session.py:22`); the reader does
not parse it.

The reader lists both, needs only `meta.json` to list a session, and
treats a missing `messages.jsonl` as an empty session, not an error.

### Unified sessions are not fully read

An observed unified session directory holds `meta.json` (a
"legacy-shaped" sidecar) and `scheduled-loops.json`; the registry
(`active/.registry`) and `plugins/` sit beside it. By source the unified
transcript lives in the harness journal (`journal/<16-digit>.jsonl`,
`generations/`, `CURRENT`). **The reader does not read the journal.**
Whether the unified harness ever writes a `messages.jsonl` is unknown;
the one observed session had none. A unified session therefore lists
with its metadata and shows no turns unless a `messages.jsonl` is
present.

#### The journal (source-only, unread)

Paths below are in `harness/runtimes/python/python/mistralai_vibe_local_harness/vibe/`.

- It is a hash-chained event log, not a message list: segments are
  `journal/<16-digit>.jsonl` (`_storage.py:188-189`), and each record
  carries `sequence`, `previous_record_sha256` and `record_sha256`
  (`_storage.py:2100-2104`).
- Record types (`_storage.py:2177-2193`): `command_reserved`,
  `core_input`, `action_intent`, `action_result`,
  `process_operation_dispatched`, `process_state_changed`,
  `process_notification_submitted`, `callback_registered`,
  `callback_resolved`, `receipt_succeeded`, `receipt_failed`,
  `projection_advanced`, `projection_delta`, `session_relocated`.
- Chat would come from replaying `core_input` (user input,
  `_storage.py:1987-1995`), the `action_*` records (tool calls and
  results) and `projection_delta`. `ProjectionDelta` is defined in the
  Python source as `tuple[ProjectionOp, ...]` (`_storage.py:1678`), with
  `ProjectionDeltaPayloadV1` at `_storage.py:2085`; replay is a fold over
  the records (`_storage.py:2436`).
- It stays unread until a real journal exists to check a replay
  against. A real one needs a paid Mistral plan, and the only observed
  session failed before any turn.

## `meta.json` (observed, 3.1.5)

Fields the reader uses: `session_id`, `parent_session_id`, `title`,
`start_time`, `end_time`, `environment.working_directory`,
`origin_directory`, `config.active_model` (else `model_name`),
`child_sessions` (`{session_id, tool_call_id, ...}`), `total_messages`.
Times are RFC 3339, else naive local time (`parse_time`). Unknown keys
are ignored. `total_messages` is ambiguous in source (a count of 0 marks
a deliberately empty session, `session_loader.py:114,258`); the reader
does not rely on it.

## `messages.jsonl` (source-only)

One JSON object per line, an LLM message. Roles: `system`, `user`,
`assistant`, `tool`. Blank lines are skipped; lines that are not JSON
objects are counted in `skipped_lines`, not fatal.

- `user`: `content` (string or parts), optional `input_text`, image
  parts (rendered as `[image]`).
- `assistant`: `content`, `reasoning_content`, `tool_calls`
  (`{id, function: {name, arguments}}`, where `arguments` is a JSON
  string).
- `tool`: `tool_call_id`, `content`, optional `tool_result`
  (`cancelled`) and `presentation.display.success`.
- `system`: dropped.
- Injected messages: compaction and `manual_shell` become events; other
  injected messages are dropped. The content of a compaction boundary
  message is not specified in the source.

## Tools

`read_file`, `edit` (`file_path`, `old_string`, `new_string`),
`write_file`, `grep`, `bash`, `git_bash`, `powershell`, `web_fetch`,
`web_search`, `task` (delegates to a child session, linked by
`child_sessions.tool_call_id`). Mapping to categories: read_file is a
file read; edit and write_file are file writes; grep is a file search;
the shells are shell; the web tools are network; task is delegation.
Other tool names pass through uncategorized.

## Not mapped

- The unified journal (above), and projection or resume (no projector).
- Per-message time, model and token usage.
- Images beyond an `[image]` marker; `reasoning_payloads`.
- Child session transcripts are not followed, only linked by id.
- The `save_dir` and `session_prefix` config overrides.
