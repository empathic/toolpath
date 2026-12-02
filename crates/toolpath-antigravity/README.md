# toolpath-antigravity

Derive [Toolpath](https://github.com/empathic/toolpath) provenance documents from
Google's Antigravity CLI (`agy`) conversations, and project Toolpath documents
back into Antigravity conversation databases.

> **Preview provider:** `agy` is a closed-source binary whose on-disk format
> evolves rapidly. This crate is verified against `agy` 1.5.18 / 1.5.19 on macOS,
> and its tests read three real `agy` 1.4.8 stores captured on Linux
> (`test-fixtures/antigravity/`; see `docs/agents/formats/antigravity.md`).

## Overview

Antigravity stores each conversation as a flat SQLite database at
`~/.gemini/antigravity-cli/conversations/<uuid>.db` containing protobuf-encoded
steps (`Step`, `CortexStepMetadata`, `CortexTrajectoryMetadata`, and
`gen_metadata`).

- **Read & Derive (`native → ConversationView → Path`)**: opens `.db` files
  read-only (tolerating live WAL sidecars), decodes protobuf payloads with a
  small built-in wire codec, folds sub-agent child databases into the parent's
  `DelegatedWork.turns`, and derives `agent-coding-session/v1.1.0` documents via
  `toolpath-convo`.
- **Project (`Path → ConversationView → native`)**: writes a fresh
  `conversations/<uuid>.db` (mode `0600`, all seven tables, `user_version = 1`)
  plus any child sub-agent databases. Never overwrites an existing conversation
  database.

## Usage

```rust,no_run
use toolpath_antigravity::{AntigravityConvo, derive::{DeriveConfig, derive_path}};

let convo = AntigravityConvo::new();
for meta in convo.list_sessions()? {
    let session = convo.read_session(&meta.id)?;
    let path = derive_path(&session, &DeriveConfig::default());
    println!("{} ({} steps)", path.path.id, path.steps.len());
}
# Ok::<(), toolpath_antigravity::AntigravityError>(())
```

## Known losses in 0.1

- Response / thought signatures (dropped; `agy` resumes cleanly without them).
- Media blobs on tool results (`ToolResult` carries text only).
- Non-terminal tool statuses (`PENDING` / `RUNNING` / `CANCELED` collapse to
  missing result or non-error).
- Numeric `stop_reason` enum values, system-message kind labels, and sub-step
  completion timestamps.
- Checkpoint (context compaction) steps travel as `step.checkpoint` events
  carrying their summary and are written back as checkpoint steps; the
  summarizing request's token usage and the checkpoint's UI sections are not
  carried. Writing a checkpoint back is not yet verified by a resume.
- Step types the reader does not decode surface as data-free `step.<name>`
  events (names from the `agy` 1.5.20 step type table) and are not written
  back.
- A step that fails to decode does not fail the read: it surfaces in place as a
  `step.<name>` event whose only data is `decode_error` (the decoder's
  message), with a warning on stderr, and is not written back.
- Under `agent-coding-session/v1.1.0`, a derived path's per-step token sum
  covers the main-line turns; folded sub-agent turns carry their own per-turn
  `token_usage` inside `extra["delegations"]` until `toolpath-convo` emits
  sub-agents as DAG branches.
