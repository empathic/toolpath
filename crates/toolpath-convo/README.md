# toolpath-convo

Provider-agnostic conversation types and traits for AI coding tools.

This crate defines a common vocabulary for representing conversations
from any AI coding assistant (Claude, Codex, OpenCode, etc.) without
coupling consumer code to provider-specific data formats.

Write your conversation analysis once, swap providers without changing a line.

## Overview

**Types** define the common data model:

| Type | What it represents |
|---|---|
| `Turn` | A single conversational turn (text, thinking, tool uses, model, tokens, environment, delegations) |
| `Role` | Who produced the turn: `User`, `Assistant`, `System`, `Other(String)` |
| `ConversationView` | A complete conversation: ordered turns, timestamps, aggregate usage, files changed |
| `ConversationMeta` | Lightweight metadata (no turns loaded) |
| `ToolInvocation` | A tool call within a turn, with optional `ToolCategory` classification |
| `ToolResult` | The result of a tool call |
| `ToolCategory` | Toolpath's classification ontology: `FileRead`, `FileWrite`, `FileSearch`, `Shell`, `Network`, `Delegation` |
| `TokenUsage` | Input/output/cache token counts |
| `EnvironmentSnapshot` | Working directory and VCS branch/revision at time of a turn |
| `DelegatedWork` | A sub-agent delegation: prompt, nested turns, result |
| `WatcherEvent` | A `Turn` (new), `TurnUpdated` (enriched with tool results), or `Progress` event — with `as_turn()`, `as_progress()`, `is_update()`, `turn_id()` helpers for ergonomic dispatch |

**Traits** define how providers expose their data:

| Trait | What it does |
|---|---|
| `ConversationProvider` | List and load conversations from any source |
| `ConversationWatcher` | Poll for new conversational events |

## Usage

```rust
use toolpath_convo::{ConversationView, ConversationProvider, Role, ToolCategory};

// Provider crates implement ConversationProvider.
// Consumer code works against the trait:
fn show_conversation(provider: &dyn ConversationProvider) {
    let view = provider.load_conversation("/path/to/project", "session-id")
        .unwrap();

    if let Some(title) = view.title(80) {
        println!("# {}", title);
    }

    // Session-level summary
    if let Some(usage) = &view.total_usage {
        println!("Tokens: {:?} in / {:?} out", usage.input_tokens, usage.output_tokens);
    }
    println!("Files changed: {:?}", view.files_changed);

    for turn in view.turns() {
        println!("[{}] {}", turn.role, turn.text);

        // Environment context
        if let Some(env) = &turn.environment {
            println!("  cwd: {:?}, branch: {:?}", env.working_dir, env.vcs_branch);
        }

        // Tool classification
        for tool_use in &turn.tool_uses {
            println!("  {} ({:?})", tool_use.name, tool_use.category);
        }

        // Sub-agent delegations
        for d in &turn.delegations {
            println!("  delegated: {}", d.prompt);
            if let Some(result) = &d.result {
                println!("    -> {}", result);
            }
        }
    }
}
```

## Tool classification

`ToolCategory` is toolpath's own ontology for what a tool invocation does,
independent of provider-specific naming. Provider crates map their tool
names into these categories; `None` means the tool isn't recognized.

| Category | Meaning |
|---|---|
| `FileRead` | Read a file — no side effects |
| `FileWrite` | Write, edit, create, or delete a file |
| `FileSearch` | Search or discover files by name or content pattern |
| `Shell` | Shell or terminal command execution |
| `Network` | Web fetch, search, API call |
| `Delegation` | Spawn a sub-agent or delegate work |

Consumers can filter by category without knowing provider tool vocabularies:

```rust,ignore
let writes: Vec<_> = turn.tool_uses.iter()
    .filter(|t| t.category == Some(ToolCategory::FileWrite))
    .collect();
```

## Background work

Some harnesses answer a call at once with a receipt and carry on with the
work out of the model's sight: a subagent launched in the background, a
shell command left running. `ToolInvocation.background` records that work
on the call that started it, `BackgroundWork { id, kind, label, started_at,
finished }`, and fills in `finished` (when, how, and the harness's summary)
once the transcript records the end. `kind` is `Delegation` for a subagent
and `Task` for anything else.

```rust,ignore
let running: Vec<_> = view.running_background_work().collect();
let subagents = running.iter()
    .filter(|(_, work)| work.kind == BackgroundKind::Delegation)
    .count();
```

Running means no end recorded. A transcript cannot say whether the
process that ran the work is alive, so work launched by a process that
has since ended reads as running for ever: a consumer that knows when the
current process began drops work `started_before` it. A provider whose
`reports_background_work()` is `false` leaves `background` at `None`
everywhere, which then says nothing; for one that reports it, `None` on a
call with a result means the call launched nothing. A watcher that
reports it delivers a launch and an end as a `TurnUpdated` of the turn
whose call started the work.

Some harnesses write a launch but not always its end (only under a
setting, or only if the model asks after the work).
`BackgroundWork::end_recording` says which: `Recorded` (the default),
`NotRecorded` or `Unknown`. Read `state()`: `Running` (no end, and ends
are recorded), `Ended(finish)`, or `Unknown` (no end, and the transcript
may never show one). Show `Unknown` work as "launched, outcome unknown",
scoped by `started_at`, or not at all; never read `is_running() == false`
as ended. `running_background_work()` lists only `Running` work.

## Watching

Dispatch on `WatcherEvent` with `match` — four variants, exhaustive. A
consumer that adds on `Turn`, replaces by id on `TurnUpdated` and drops
by id on `TurnRemoved` holds the turns a whole read gives:

```rust,ignore
use toolpath_convo::{ConversationWatcher, WatcherEvent};

for event in watcher.poll()? {
    match &event {
        WatcherEvent::Turn(turn) => ui.add_turn(turn),
        WatcherEvent::TurnUpdated(turn) => ui.replace_turn(turn),
        WatcherEvent::TurnRemoved(id) => ui.remove_turn(id),
        WatcherEvent::Progress { kind, data } => ui.show_progress(kind, data),
    }
}
```

Convenience methods (`as_turn()`, `as_progress()`, `is_update()`, `turn_id()`)
are available for cases where the distinction between `Turn` and `TurnUpdated`
collapses — e.g. a formatting pipeline that takes a turn + flag:

```rust,ignore
// When Turn/TurnUpdated go through the same path:
if let Some(turn) = event.as_turn() {
    format_turn(turn, event.is_update());
}

// Keying/dedup without matching two variants:
if let Some(id) = event.turn_id() {
    seen.insert(id);
}
```

Provider-specific metadata lives in `Turn.extra`, namespaced by provider (e.g. `turn.extra["claude"]`). This keeps the common schema clean while giving consumers opt-in access to provider internals.

## Provider implementations

| Provider | Crate |
|---|---|
| Claude Code | [`toolpath-claude`](https://crates.io/crates/toolpath-claude) |

## Part of Toolpath

This crate is part of the [Toolpath](https://github.com/empathic/toolpath) workspace. See also:

- [`toolpath`](https://crates.io/crates/toolpath) -- core provenance types and query API
- [`toolpath-claude`](https://crates.io/crates/toolpath-claude) -- Claude conversation provider
- [`toolpath-git`](https://crates.io/crates/toolpath-git) -- derive from git history
- [`toolpath-dot`](https://crates.io/crates/toolpath-dot) -- Graphviz DOT rendering
- [`path-cli`](https://crates.io/crates/path-cli) -- unified CLI (`cargo install path-cli`)
- [RFC](https://github.com/empathic/toolpath/blob/main/RFC.md) -- full format specification
