# toolpath-claude

Derive Toolpath provenance documents from Claude conversation logs.

When Claude Code writes your code, the conversation — the reasoning, the
tool calls, the abandoned approaches — is the provenance. This crate
reads those conversations directly and maps them to Toolpath documents
so every AI-assisted change has a traceable origin.

## Overview

Reads Claude Code conversation data from `~/.claude/projects/` and provides:

- **Conversation reading**: Parse JSONL conversation files into typed structures
- **Query**: Filter and search conversation entries by role, tool use, text content
- **Derivation**: Map conversations to Toolpath Path documents
- **Watching**: Monitor conversation files for live updates (feature-gated)

For the on-disk format itself — envelope fields, entry types, session chains,
compaction, and the empirical rules for writing Claude-compatible JSONL — see
[`docs/agents/formats/claude-code/`](https://github.com/empathic/toolpath/tree/main/docs/agents/formats/claude-code).
That directory is the authoritative reference; this crate is its reference
implementation.

## Derivation

Convert Claude conversations into Toolpath documents:

```rust,no_run
use toolpath_claude::{ClaudeConvo, derive::{DeriveConfig, derive_path}};

let manager = ClaudeConvo::new();
let convo = manager.read_conversation("/Users/alex/project", "session-uuid")?;

let config = DeriveConfig::default();
let path = derive_path(&convo, &config);
# Ok::<(), Box<dyn std::error::Error>>(())
```

### Mapping

| Claude concept | Toolpath concept |
|---|---|
| Session (JSONL file) | Path |
| Project path | `path.base.uri` as `file:///...` |
| User message | Step with `actor: "human:user"` |
| Assistant message | Step with `actor: "agent:{model}"` |
| Tool use (Write/Edit) | `change` entry keyed by file path |
| Assistant text | `meta.intent` |
| Sidechain entries | Steps parented to branch point |

## Reading conversations

```rust,no_run
use toolpath_claude::ClaudeConvo;

let manager = ClaudeConvo::new();

// List projects
let projects = manager.list_projects()?;

// Read a conversation
let convo = manager.read_conversation("/Users/alex/project", "session-uuid")?;
println!("{} entries", convo.entries.len());

// Most recent conversation
let latest = manager.most_recent_conversation("/Users/alex/project")?;

// Lightweight metadata — useful as a "session picker" surface. The
// `first_user_message` field is the first non-empty user-prompt text,
// extracted during the metadata pass with no extra I/O.
for meta in manager.list_conversation_metadata("/Users/alex/project")? {
    println!(
        "{} ({}msgs): {}",
        meta.session_id,
        meta.message_count,
        meta.first_user_message.as_deref().unwrap_or("(no prompt)"),
    );
}

// Search
let matches = manager.find_conversations_with_text("/Users/alex/project", "authentication")?;
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Querying

```rust,ignore
use toolpath_claude::{ConversationQuery, MessageRole};

let query = ConversationQuery::new(&convo);
let user_msgs = query.by_role(MessageRole::User);
let tool_uses = query.tool_uses_by_name("Write");
let errors = query.errors();
let matches = query.contains_text("authentication");
```

## Watching

With the `watcher` feature (enabled by default):

```rust,ignore
use toolpath_claude::{AsyncConversationWatcher, WatcherConfig};

let config = WatcherConfig::new("/Users/alex/project", "session-uuid");
let mut watcher = AsyncConversationWatcher::new(config)?;
let handle = watcher.start().await?;

// New entries arrive via the handle
while let Some(entries) = handle.recv().await {
    for entry in entries {
        println!("{}: {:?}", entry.uuid, entry.message);
    }
}
```

## Feature flags

| Feature | Default | Description |
|---|---|---|
| `watcher` | yes | Filesystem watching via `notify` + `tokio` |

## Provider-agnostic usage

This crate implements `toolpath_convo::ConversationProvider`, so consumers can
code against the provider-agnostic types instead of Claude-specific structures.

Tool results are automatically assembled across entry boundaries — Claude's JSONL
writes tool invocations and their results as separate entries, but
`load_conversation` pairs them by `tool_use_id` so `ToolInvocation.result` is
populated and tool-result-only user entries are absorbed (no phantom empty turns):

```rust,ignore
use toolpath_claude::ClaudeConvo;
use toolpath_convo::ConversationProvider;

let provider = ClaudeConvo::new();
let view = provider.load_conversation("/path/to/project", "session-id")?;

for turn in &view.turns {
    println!("[{}] {}: {}", turn.timestamp, turn.role, turn.text);
    for tool_use in &turn.tool_uses {
        if let Some(result) = &tool_use.result {
            println!("  {} -> {}", tool_use.name, if result.is_error { "error" } else { "ok" });
        }
    }
}
```

The `ConversationWatcher` trait impl emits `WatcherEvent::Turn` eagerly and
follows up with `WatcherEvent::TurnUpdated` when tool results arrive, in the
same poll or a later one: the watcher keeps each turn that can still change
(a call with no result yet, background work still running) until nothing on
it can. `skip_existing` and `mark_seen` keep those turns too, so a watcher
started after a whole read still reports a result or an end for a turn the
read already showed:

```rust,ignore
use toolpath_convo::{ConversationWatcher, WatcherEvent};

for event in watcher.poll()? {
    match &event {
        WatcherEvent::Turn(turn) => ui.add_turn(turn),
        WatcherEvent::TurnUpdated(turn) => ui.replace_turn(turn),
        WatcherEvent::TurnRemoved(id) => ui.remove_turn(id),
        // The watcher moved to the file the session goes on in.
        WatcherEvent::SessionChanged(change) => ui.session_changed(change),
        WatcherEvent::Progress { kind, data } => {
            // Provider-specific progress data under data["claude"]
            if let Some(claude) = data.get("claude") {
                ui.show_progress(kind, claude);
            }
        }
        _ => {}
    }
}
```

When the session goes on in another file, the watcher follows it and sends
`WatcherEvent::SessionChanged(SessionChange { from, to, via })` before the
new file's turns. `via` says how:

- `SessionVia::Continuation`: Claude Code rotated to a new file. The same
  conversation, so a consumer keeps what it holds. (Before 0.14.0 this was
  a `Progress` event of kind `session_rotated` with `from` and `to` in its
  data; that event is no longer sent.)
- `SessionVia::Clear`: the person ran `/clear`. The same process, a new
  conversation in a new file, which names the old one in a `derived-from`
  record. A consumer may reset what it summarises and must keep following.

A session cleared more than once is followed all the way (A, B, C), whether
the files were there when the watcher started or appear while it runs, and
a cleared-into file can rotate and the other way round. The watcher looks
for the next file on every poll that finds nothing new: one directory
listing, one read of the opening lines of each file it has not seen, and a
`stat` of each file whose opening lines were not all written yet.

A cleared-into file is followed only if it **began at or after the last
entry of the file the watcher is on** (both are `timestamp`s Claude Code
wrote in the files, not file-system times). A session that has an entry
later than the file it was cleared into was written again since, by
`claude --resume`: the process is on the session, and the watcher stays on
it. Of several files that qualify it takes the one that began last. A file
cleared from an earlier file of the same conversation (before a rotation)
is followed too. A `subprocess` link, or any other kind, is another process
and is not followed. The watcher does not go back: a session resumed after
the watcher left it for the file it was cleared into is no longer watched.

`skip_existing()` skips everything the session has written so far, wherever
it is now. Given the id of a session that has since been cleared or rotated,
the watcher follows it to the file the process is writing and skips what
each file on the way holds; the moves are still reported by the next poll,
so the consumer learns the id it is on, and nothing is replayed. A move the
session makes after that delivers the new file from its start.

The watcher keeps its held turns and its background-work state across every
move. A `/clear` ends the conversation, not the process, so what the process
left running runs on, and Claude Code writes that work's reports and end in
the new file: the watcher sends them as a `TurnUpdated` for the turn of the
old file that launched it. This is the one thing a watcher shows that no
whole read does; a consumer that resets its turn list at a clear can keep
the turns with unfinished background work to receive those updates.

`ConversationWatcher::take_pending_changes()` gives the same moves, as
`Vec<SessionChange>`, to a caller of the entry-level `poll()`. (It replaces
`take_pending_rotations()`, which is gone.)

### Session lineage

A `/clear` (or a session started as a subprocess of another) leaves two
conversations, not one: `read_conversation`, `list_conversations` and
`session_chain` keep them apart, and documents derived from them stay
separate. The link between them is there to read:

```rust,ignore
let lineage = manager.session_lineage("/path/to/project", "session-uuid")?;
if let Some(from) = &lineage.predecessor {
    println!("came from {} via {}", from.session_id, from.via); // e.g. "clear"
}
for next in &lineage.successors {
    println!("{} came from this one via {}", next.session_id, next.via);
}
```

Each link names a conversation by its chain head and carries a
`toolpath_convo::SessionVia` (`Clear`, `Subprocess`, or the word Claude Code
wrote). `ConversationMeta.predecessors` and `successors` (from `load_metadata`
and `list_metadata`) carry all of them; a rotation adds to neither.
Only a file's opening `derived-from` record is read (the lines before its
first entry, at most 32), so the index stays incremental: a file's opening
lines are read once, and again only if they were not all written yet and
the file has changed since. Compactions and resumes inside one file, which
Claude Code records the same way, are not links and are not surfaced.

### Enrichment

Beyond basic conversation reading, the provider populates
[`toolpath-convo`](https://crates.io/crates/toolpath-convo) enrichment fields:

**Tool classification** — Claude Code tool names are mapped to `ToolCategory`:

| Claude Code tool | ToolCategory |
|---|---|
| `Read` | `FileRead` |
| `Glob`, `Grep` | `FileSearch` |
| `Write`, `Edit`, `NotebookEdit` | `FileWrite` |
| `Bash` | `Shell` |
| `WebFetch`, `WebSearch` | `Network` |
| `Task`, `Agent` | `Delegation` |

Unrecognized tools get `category: None` — consumers still have `name` and `input`.

**Environment context** — each turn's `EnvironmentSnapshot` is populated from the
log entry's `cwd` (working directory) and `git_branch` (VCS branch).

**Delegation tracking** — `Task` tool invocations are extracted as `DelegatedWork`
on the parent turn, with `agent_id`, `prompt`, and `result` populated. Sub-agent
turns are stored in separate session files and not yet cross-referenced (`turns`
is empty).

**Background work** — Claude Code answers some calls at once with a receipt
and keeps the work running: every `Agent` delegation, a `SendMessage` that
resumes a stopped subagent, `Bash` with `run_in_background` (or one that
outran its timeout), `Monitor`, and an MCP call past its time limit. Each such
call gets one piece of work in `ToolInvocation.background` (`Delegation`
for a subagent, `Task` for the rest) with the receipt's id and time. The
field is a list, and a Claude Code call holds one piece or none: a receipt
names one task, and a resumed subagent runs again on the call that resumed
it. Its `finished` is filled from
the `<task-notification>` that ends it (a user entry, or a `queued_command`
attachment when the agent was busy), a `TaskStop`, a monitor's expiry, or a
resume of the same subagent (which ends its earlier runs as `Ended` until a
notification says how).

Not every notification is an end. A subagent that stops while background
work of its own still runs gets one with `<status>completed</status>` whose
note says the result may be interim; the real end follows under the same
task id. That one is recorded as a report, `BackgroundReportKind::Waiting`,
so the work reads as `BackgroundState::Waiting` (still `is_running()`)
until its end. A monitor's events are `Event` reports, the summary the
event's first line. `last_report` holds the latest and `reports` counts
them; the watcher sends a `TurnUpdated` for each.
`reports_background_work()` is `true`. The format is described in
`docs/agents/formats/claude-code/tools.md`.

**Token usage** — per-turn `TokenUsage` includes `cache_read_tokens` and
`cache_write_tokens` from Claude's prompt caching.
`ConversationView.total_usage` sums all per-turn token counts (input, output,
cache read, cache write) into a single aggregate.

**Session summary** — `ConversationView.provider_id` is `"claude-code"`.
`ConversationView.files_changed` lists all files mutated during the session
(deduplicated, first-touch order), derived from `FileWrite`-categorized tool inputs.

**Provider-specific metadata** — Claude log entries often carry extra fields
(e.g. `subtype`, `data`) that don't map to the common `Turn` schema. These are
forwarded into `Turn.extra["claude"]` so trait-only consumers can access them
without importing Claude-specific types:

```rust,ignore
// State inference from provider metadata
if let Some(claude) = turn.extra.get("claude") {
    if claude.get("subtype").and_then(|v| v.as_str()) == Some("init") {
        // This is a session initialization entry
    }
}
```

For `WatcherEvent::Progress` events, the full entry payload is similarly
available under `data["claude"]` — carrying fields like `data.type`,
`data.hookName`, `data.agentId`, and `data.message`.

See [`toolpath-convo`](https://crates.io/crates/toolpath-convo) for the full trait and type definitions.

## Part of Toolpath

This crate is part of the [Toolpath](https://github.com/empathic/toolpath) workspace. See also:

- [`toolpath`](https://crates.io/crates/toolpath) -- core types and query API
- [`toolpath-convo`](https://crates.io/crates/toolpath-convo) -- provider-agnostic conversation abstraction
- [`toolpath-git`](https://crates.io/crates/toolpath-git) -- derive from git history
- [`toolpath-dot`](https://crates.io/crates/toolpath-dot) -- Graphviz DOT rendering
- [`path-cli`](https://crates.io/crates/path-cli) -- unified CLI (`cargo install path-cli`)
- [RFC](https://github.com/empathic/toolpath/blob/main/RFC.md) -- full format specification
