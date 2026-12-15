# Zed agent thread format

Reference for the threads that [Zed](https://zed.dev)'s own agent panel
saves, as read by `toolpath-zed`. Compiled from Zed's source (the
`agent` crate's `db.rs` and `thread.rs`, and `crates/paths`, at
`main` commit `1d956f3`, 2026-12-15), checked against tag `v1.32.0`
(the same `DbThread` version and stored message shape) and against the
`threads.db` schema of an installed Zed 1.32.0 on macOS.

Date: **2026-12-15**. The live database had no threads when this was
written, so the message layout below is from source only; no real
thread has been recorded yet. Revisit when `DbThread`'s `version`
string changes.

## External agents write their own logs

Zed can also run external agents (Claude Code, Gemini CLI, Codex and
others) through the Agent Client Protocol. Those agents keep writing
their own harness's session logs, which the matching `toolpath-*`
crate already reads. `threads.db` holds only threads run by Zed's
built-in agent.

## Location

| Platform | Database |
|---|---|
| macOS | `~/Library/Application Support/Zed/threads/threads.db` |
| Linux | `$FLATPAK_XDG_DATA_HOME/zed/threads/threads.db`, else `$XDG_DATA_HOME/zed/…` (default `~/.local/share/zed/…`) |
| Windows | `%LOCALAPPDATA%\Zed\threads\threads.db` |

## Table

```sql
CREATE TABLE threads (
    id                 TEXT PRIMARY KEY,
    summary            TEXT NOT NULL,   -- the thread title
    updated_at         TEXT NOT NULL,   -- RFC 3339
    data_type          TEXT NOT NULL,   -- "json" or "zstd"
    data               BLOB NOT NULL,   -- a DbThread, JSON or zstd-compressed JSON
    parent_id          TEXT,            -- set on subagent threads
    folder_paths       TEXT,            -- newline-separated workspace folders
    folder_paths_order TEXT,            -- display order of those folders
    created_at         TEXT
);
```

Later columns were added by migrations; the reader selects missing ones
as NULL so older databases still open. The database is opened
read-only.

## The `DbThread` blob

Top-level fields used by the reader: `version` (`"0.3.0"`), `title`,
`messages`, `model` (`{provider, model}`), `request_token_usage`
(keyed by user message id) and `cumulative_token_usage`. A blob with any
other `version` is reported as `UnsupportedVersion`; Zed upgrades the
older agent-1 format in memory when it loads it, so the reader does not
try.

`messages` is a list of externally tagged enums:

- `{"User": {id, content}}`, where each content item is `Text`,
  `Mention {uri, content}` or `Image`.
- `{"Agent": {content, tool_results}}`, where content items are `Text`,
  `Thinking {text, signature}`, `RedactedThinking` or
  `ToolUse {id, name, raw_input, input, is_input_complete,
  thought_signature}`, and `tool_results` maps a tool-use id to
  `{tool_use_id, tool_name, is_error, content, output}`.
- `"Resume"`, a bare string.
- `{"Compaction": …}` with a summary or a provider-native payload.

## Tools

Built-in tool names: `read_file`, `edit_file`, `write_file`, `terminal`,
`sandboxed_terminal`, `grep`, `find_path`, `list_directory`, `fetch`,
`search_web`, `spawn_agent`, `create_thread`, `delete_path`,
`move_path`, `copy_path`, `create_directory`, `diagnostics`,
`find_references`, `go_to_definition`, `get_code_actions`,
`rename_symbol` and `apply_code_action`.

File changes are rebuilt from tool inputs: `edit_file` edits become
unified diffs, `delete_path` a delete, `move_path` a rename, and
`write_file` falls through to the generic full-content write.

## What is not mapped

- Per-message timestamps: Zed stores none, so every turn carries the
  thread's `created_at` (falling back to `updated_at`).
- Images in user messages become an `[image]` placeholder in the text.
- Projection back into `threads.db` (and so `path resume` into Zed) is
  not implemented.
