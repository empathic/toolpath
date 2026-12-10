# toolpath-opencode

Derive Toolpath provenance documents from
[opencode](https://opencode.ai) session databases.

opencode stores every conversation — sessions, messages, typed
parts, tool calls, filesystem snapshots — in a single SQLite
database under `~/.local/share/opencode/` — `opencode.db` for the
published builds and older releases, `opencode-stable.db` for a
stable-channel build (the rule is in `src/paths.rs`). This crate reads that database directly (read-only)
and maps it to Toolpath
documents. When the sibling snapshot git repository is on disk it can
attach real unified diffs to file changes; no fixture exercises that
path yet.

## Overview

- **Reading**: open the database with `rusqlite`, enumerate
  projects and sessions, materialize typed `Message` / `Part` rows
  from the JSON-in-TEXT `data` columns.
- **Provider**: implements
  [`toolpath_convo::ConversationProvider`](https://docs.rs/toolpath-convo),
  pairing `tool` parts by `callID`, folding `reasoning` parts onto
  `Turn.thinking`, and capturing `step-start` / `step-finish`
  snapshot SHAs on `Turn.extra["opencode"]` for file-artifact
  reconstruction.
- **Derivation**: produces `toolpath::v1::Path` documents. When the
  matching snapshot git repo is still on disk, file changes per
  turn surface as sibling artifacts with a real `git diff` as the
  `raw` perspective — no diff reconstruction from tool output
  required. This path is implemented but not covered by a test or
  golden (the captured fixture has no snapshot repo).

## Mapping

| opencode source | Toolpath destination |
|---|---|
| `session.id` | `path.id = path-opencode-<first-8>` |
| `session.directory` + `project.worktree` | `path.base = { file://<worktree>, ref: <project-id> }` |
| User `message` | Step with `actor: "human:user"` |
| Assistant `message` | Step with `actor: "agent:<modelID>"` |
| `reasoning` part | `Turn.thinking` (plaintext — safe to render) |
| `text` part | appended to `Turn.text` |
| `tool` part (state: completed) | `Turn.tool_uses[]` with `input` + `result` |
| `tool` part (state: error) | same, `result.is_error = true` |
| `step-start` / `step-finish` snapshot SHA | sibling file artifacts on the turn — unified diff as `raw` |
| `compaction` / `retry` / `patch` / unknown parts | `ConversationEvent` |

## Usage

```rust,no_run
use toolpath_opencode::{OpencodeConvo, derive::{DeriveConfig, derive_path}};

let manager = OpencodeConvo::new();
let session_id = "ses_24ee4deb6ffeWw7ZKWNVoOAgjD";
let convo = manager.read_session(session_id)?;
let path = derive_path(&convo, &DeriveConfig::default());
# Ok::<(), toolpath_opencode::ConvoError>(())
```

## Schemas

Current opencode releases write `session_v2` / `session_message` /
`session_part` and copy older sessions into them (keeping the older
tables); older releases wrote `session` / `message` / `part`.
`OpencodeConvo::load_view`, the `ConversationProvider` impl (load, list),
the watcher and `derive::derive_session` (what path-cli derives with) read
either. A session only one schema holds is read from it. A session both
hold (a migrated store) is read from the older tables, which the copy
loses detail of, and from the current schema for what opencode wrote
after copying it; so it derives the document it derived before the
upgrade, followed by what came after. File changes come from snapshot
diffs in both schemas (the current one's `snapshot.start` / `end`). The
typed `read_session` reads the older tables only.

## Watching a session and background work

`ConversationWatcher` follows one session: each poll lists the session's
message and part rows with their stamps (no `data` read), compares them
row by row with the last poll's, and reads only the messages that are
new, changed or gone, whatever their stamps (see the format doc for the
one write it can miss: a second write in the same millisecond, committed
late), and a consumer that keeps the turns it is
sent (`Turn`, `TurnUpdated`, `TurnRemoved`) holds what a whole read
gives. Work a call leaves running is in `ToolInvocation.background`
(`reports_background_work()` is `true`; the field is a list, and an
opencode call holds one piece of work or none, a tool part being one
task, command or job): background `task` runs in the
older schema; subagents, background shell commands and Code Mode
scripts in the current one, each ended by the message opencode prompts
the session with. See `docs/agents/formats/opencode.md`.

## CLI

```bash
path p list   opencode [--json]
path p import opencode --session <id> [--pretty]
```

## What's *not* read

- `auth.json` — live OAuth / API-key credentials. Deliberately
  never read to avoid leaking secrets into derived documents.
- `log/*.log` — process logs (same content already lands in the DB).
- `bin/`, `cache/`, `node_modules/` — transient caches.
- `event`, `event_sequence` tables — reserved for the sync service;
  observed empty in practice.

See
[`docs/agents/formats/opencode.md`](../../docs/agents/formats/opencode.md)
in the workspace for the full on-disk format reference.

## Part of Toolpath

This crate is part of the [Toolpath](https://github.com/empathic/toolpath) workspace. See also:

- [`toolpath`](https://crates.io/crates/toolpath) — core provenance types
- [`toolpath-convo`](https://crates.io/crates/toolpath-convo) — provider-agnostic conversation abstraction
- [`toolpath-claude`](https://crates.io/crates/toolpath-claude) — Claude Code provider
- [`toolpath-gemini`](https://crates.io/crates/toolpath-gemini) — Gemini CLI provider
- [`toolpath-pi`](https://crates.io/crates/toolpath-pi) — Pi (pi.dev) provider
- [`path-cli`](https://crates.io/crates/path-cli) — unified CLI (`cargo install path-cli`)
