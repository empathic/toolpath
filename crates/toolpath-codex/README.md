# toolpath-codex

Derive Toolpath provenance documents from Codex CLI session logs.

When Codex CLI writes your code, the rollout file — the reasoning,
tool calls, shell output, and file patches — is the provenance. This
crate reads those rollout files directly from
`~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl` and maps them to Toolpath
documents so every Codex-assisted change has a traceable origin.

## Overview

- **Reading**: parse Codex rollout JSONL into strongly-typed
  `RolloutLine` records.
- **Provider**: implements
  [`toolpath_convo::ConversationProvider`](https://docs.rs/toolpath-convo),
  pairing function-call and tool-call outputs by `call_id` and folding
  `exec_command_end` / `patch_apply_end` events into `Turn` state.
- **Derivation**: produces `toolpath::v1::Path` documents. File
  changes from `patch_apply_end` surface as sibling artifacts with
  the real unified diff as the `raw` perspective — no fidelity loss.

## Mapping

| Codex source | Toolpath destination |
|---|---|
| `session_meta.id` | `path.id = path-codex-<first-8>` |
| `session_meta.cwd` + `git.commit_hash` | `path.base = { file://<cwd>, ref: <commit> }` |
| `response_item.message` (user) | Step with `actor: "human:user"` |
| `response_item.message` (assistant) | Step with `actor: "agent:<model>"` |
| `response_item.message` (developer) | Step with `actor: "system:codex"` |
| `response_item.reasoning.encrypted_content` | `Turn.thinking` (opaque string) |
| `response_item.function_call` + `function_call_output` paired by `call_id` | `Turn.tool_uses[].{input,result}` |
| `response_item.custom_tool_call` (e.g. `apply_patch`) | same, with raw `input` string preserved |
| `event_msg.patch_apply_end.changes[file]` | Sibling `ArtifactChange` on that step with `raw = unified_diff` |
| Other `event_msg` types | `ConversationEvent` on the `ConversationView` |

## Usage

```rust,no_run
use toolpath_codex::{CodexConvo, derive::{DeriveConfig, derive_path}};

let manager = CodexConvo::new();
let session_id = "019dabc6-8fef-7681-a054-b5bb75fcb97d";
let convo = manager.read_session(session_id)?;
let path = derive_path(&convo, &DeriveConfig::default());
# Ok::<(), toolpath_codex::ConvoError>(())
```

## Watching a session

`watcher::ConversationWatcher` follows a rollout as Codex writes it:
each poll reads only the complete lines appended since the last one, and
a consumer that replaces turns by id on `TurnUpdated` holds what
`to_view` gives. Work a call leaves running (a yielded `exec` cell, a
unified-exec process, a subagent) is in `ToolInvocation.background`,
with its end once the rollout records it. A process a code-mode script
left running is on the script's `exec` call; unless the script printed
`exec_command`'s result, the rollout names it only when it ends, so it
arrives with its end.

`background` is a list, and a code-mode `exec` call is the one kind
that can hold more than one piece of work: the cell of a script that
yielded and, beside it, each process that outlived the cell; or every
process a completed script left running. They are listed in the order
their launches were read, and a piece is named by its call and its id
together (`call.background_work(id)`; Codex gives a spent process id to
a new process, so an id alone can recur). The list can also shrink: a
launch read from what a script printed is taken back when the process's
own record shows the script only polled another call's process, and the
watcher then sends the turn again without that piece. Replace your copy
of a turn whole on every `TurnUpdated`.

```rust,no_run
use toolpath_codex::{CodexConvo, watcher::ConversationWatcher};

let mut watcher = ConversationWatcher::new(CodexConvo::new(), "019dabc6".into());
for event in watcher.poll()? {
    println!("{event:?}");
}
# Ok::<(), toolpath_codex::ConvoError>(())
```

## CLI

```bash
path p list   codex [--json]
path p import codex --session <uuid|filename-stem> [--pretty]
```

## What's *not* read

- `~/.codex/state_5.sqlite` — a cheap index over the rollout files.
  Could be used for fast listing on very large histories; not needed
  for v1.
- `~/.codex/logs_1.sqlite` and `~/.codex/log/codex-tui.log` —
  application logs, not conversation content.
- `~/.codex/history.jsonl` — redundant user-prompt cache.
- `~/.codex/memories`, `skills`, `shell_snapshots` — not conversation.

See [`docs/agents/formats/codex.md`](../../docs/agents/formats/codex.md)
in the workspace for the full on-disk format reference.

## Part of Toolpath

This crate is part of the [Toolpath](https://github.com/empathic/toolpath) workspace. See also:

- [`toolpath`](https://crates.io/crates/toolpath) — core provenance types
- [`toolpath-convo`](https://crates.io/crates/toolpath-convo) — provider-agnostic conversation abstraction
- [`toolpath-claude`](https://crates.io/crates/toolpath-claude) — Claude Code provider
- [`toolpath-gemini`](https://crates.io/crates/toolpath-gemini) — Gemini CLI provider
- [`toolpath-pi`](https://crates.io/crates/toolpath-pi) — Pi (pi.dev) provider
- [`path-cli`](https://crates.io/crates/path-cli) — unified CLI (`cargo install path-cli`)
