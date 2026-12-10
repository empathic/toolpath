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
| `Turn` | A single conversational turn (text, thinking, tool uses, model, tokens, environment, delegations), and the `session_id` of the conversation it was read from. `#[non_exhaustive]`: `Turn::new(id, role, timestamp)` and `with_*` setters |
| `Role` | Who produced the turn: `User`, `Assistant`, `System`, `Other(String)` |
| `ConversationView` | A complete conversation: ordered turns, timestamps, aggregate usage, files changed |
| `ConversationMeta` | Lightweight metadata (no turns loaded), with `predecessors` / `successors` links. `#[non_exhaustive]`: `ConversationMeta::new(id)` and `with_*` setters |
| `ToolInvocation` | A tool call within a turn, with optional `ToolCategory` classification |
| `ToolResult` | The result of a tool call |
| `ToolCategory` | Toolpath's classification ontology: `FileRead`, `FileWrite`, `FileSearch`, `Shell`, `Network`, `Delegation` |
| `TokenUsage` | Input/output/cache token counts |
| `EnvironmentSnapshot` | Working directory and VCS branch/revision at time of a turn |
| `DelegatedWork` | A sub-agent delegation: prompt, nested turns, result |
| `WatcherEvent` | A `Turn` (new), `TurnUpdated` (enriched with tool results), `TurnRemoved`, `SessionChanged(SessionChange)` (the watcher moved to another session, and how) or `Progress` event — with `as_turn()`, `as_progress()`, `as_session_change()`, `is_update()`, `turn_id()` helpers for ergonomic dispatch. `#[non_exhaustive]` |
| `SessionLink`, `SessionVia` | A link from one session to another and how they are related: `Continuation` (the same conversation, next file), `Clear`, `Compact`, `Resume`, `Subprocess`, `Other(String)` |
| `SessionChange` | A watcher's move: `from`, `to`, `via`, and `at` (when the transcript made it); serde, `new_conversation()` |
| `BackgroundKey` | The name of one piece of background work for its whole life: call id, work id, ordinal |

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
on the call that started it: a list of `BackgroundWork { id, kind, label,
started_at, finished, end_recording, last_report, reports, pid }`, one
for each thing the call left running, in the order the transcript
recorded their launches. `finished` (when, how, and the harness's
summary) is filled in once the transcript records the end. `kind` is
`Delegation` for a subagent and `Task` for anything else.

Most calls that leave anything running leave one thing, and a call from
Claude Code, Gemini or opencode never leaves more. A Codex code-mode
script can: it can yield as a cell and start processes that outlive the
cell, or complete with several processes still running. So a piece of
work is named by a `BackgroundKey`: its call's id, its own `id`, and its
`ordinal` (the n-th piece under that id on that call, given at launch and
never given again, even after a piece is taken away). The key is the same
in every whole read and every copy of the turn a watcher sends, for the
piece's whole life. The `id` alone is not enough: an agent resumed by a
later call runs again under the same id on that call, and a provider can
give a spent id to new work (Codex's process ids), on the same call too.
Neither is `started_at`, which can be unknown.

```rust,ignore
for (call, work) in view.background_work() {          // a call once for each piece
    println!("{} {} {:?}", call.id, work.id, work.state());
}
let running: Vec<_> = view.running_background_work().collect();
let subagents = running.iter()
    .filter(|(_, work)| work.kind == BackgroundKind::Delegation)
    .count();

// On one call:
if call.has_running_background() { /* something it started is running */ }
let key = call.background_key(work);                  // keep what you know by this
let same = call.background_by_key(&key);              // and find the piece again
let build = call.background_work("61895");            // by id; the latest under it
for work in call.running_background() { /* … */ }
for work in &call.background { /* every piece, in launch order */ }
```

`ToolInvocation`, `ToolResult`, `BackgroundWork`, `BackgroundFinish` and
`BackgroundReport` are `#[non_exhaustive]`, so a field added later breaks
no caller. Read and change their public fields; build them with the
constructors:

```rust,ignore
let call = ToolInvocation::new("call_1", "exec", input)       // id, name, input
    .with_category(ToolCategory::Shell)                       // a value or an Option
    .with_result(ToolResult::new("Script running with cell ID 5"))  // or ToolResult::error(text)
    .with_background(cell)                                    // once for each piece of work
    .with_background(process);

let mut work = BackgroundWork::new("a6309f152d0c0b019", BackgroundKind::Delegation)
    .with_label("nap".to_string())           // a String or an Option<String>, not a &str
    .with_started_at(launched_at)            // a value or an Option
    .with_end_recording(EndRecording::Recorded);
work.report(BackgroundReport::new(BackgroundReportKind::Waiting).with_at(noted_at));
work.finished = Some(BackgroundFinish::new(BackgroundStatus::Completed).with_at(ended_at));
```

In JSON `background` is left out when empty and written as a list
otherwise. JSON written when a call held at most one piece of work (the
key absent, `null`, or a single object) still reads.

Running means no end recorded, in a transcript that records ends (see
`end_recording` below). A transcript cannot say whether the
process that ran the work is alive, so work launched by a process that
has since ended reads as running for ever: a consumer that knows when the
current process began drops work `started_before` it. A provider whose
`reports_background_work()` is `false` leaves `background` empty
everywhere, which then says nothing; for one that reports it, an empty
list on a call with a result means the call launched nothing the
transcript has recorded so far. A watcher that reports it delivers a
launch, a report and an end as a `TurnUpdated` of the turn whose call
started the work.

The list is a reading of the transcript so far, and a later line can
correct it in both directions. Work can be added long after the call's
result: Codex names a process a script left running only in the record
of its end, so it arrives launched and ended together, after the round
is over. And work can be taken away: `toolpath-codex` reads a launch
from the result a script printed, and removes it when the process's own
record shows that script only polled a process another call started
(the work then appears on that other call). A `TurnUpdated` is the
whole turn as it now reads, never a change to merge: **replace the copy
you hold, and expect a piece of work that was in an earlier copy to be
absent from a later one**. If you keep anything by a piece of work (a
row, a timer, a notification), key it by its `BackgroundKey`, and after
each update drop what the turn's calls no longer list.

Some harnesses write a launch but not always its end (only under a
setting, or only if the model asks after the work).
`BackgroundWork::end_recording` says which: `Recorded` (the default) or
`Unknown`. Read `state()`: `Running` (no end, and ends
are recorded), `Waiting(report)` (the same, and the work last said it
stopped to wait on background work of its own; below), `Ended(finish)`,
or `Unknown` (no end, and the transcript may never show one). Show `Unknown` work as "launched, outcome unknown",
scoped by `started_at`, or not at all; never read `is_running() == false`
as ended. `running_background_work()` lists only work that `is_running()`.

Between launch and end, work may report: a monitor's event, or a subagent
saying it has stopped to wait on background work of its own. A provider
records each with `BackgroundWork::report(BackgroundReport)`; a monitor can
write thousands, so only the last is kept (`last_report`) with a count
(`reports`); they are two public fields that `report` keeps in step, so
code that sets one by hand sets the other. A report is never an end. Its
kind is `Event`, `Waiting`, or `Other` (what a kind written by a later
version reads as; not a waiting report). When the last report is a
`BackgroundReportKind::Waiting` one and no end is recorded, `state()` is
`Waiting(report)`: the work has not ended (`is_running()` is `true`), it may
resume and report again under the same id, and any result so far is
interim. Work whose end may never be recorded is `Unknown` whatever it last
said. `BackgroundState` is `#[non_exhaustive]`.

`BackgroundWork::pid` is the operating-system process id, only where the
transcript names one (Gemini's background shell commands, and no other
today); a provider's own handle for the work is not a pid (Codex's
`process_id` is never one). A consumer on the same machine can check
whether the process is alive, which settles `Unknown` work. Pids are
reused: check that the live process started no later than `started_at`,
with a second of slack (`ps -o lstart=` gives whole seconds), and, where
you know the harness's process, that it sits under that process's tree.

Prefer the predicates `is_running()`, `may_be_running()`, `is_waiting()`
and `has_ended()` to matching `state()`: `BackgroundState` is
`#[non_exhaustive]`, and the `_` arm a match needs has to guess what a
state added later means.

## Session lineage

A session can come from another in more than one way, and from more than
one session. `SessionLink { session_id, via }` is one such link, and
`SessionVia` says how `via` relates the two:

| `SessionVia` | Means | Claude Code today |
|---|---|---|
| `Continuation` (default, left out of the JSON) | The same conversation, carried on in the next file | A new file whose first entry carries the old file's `sessionId`: leaving plan mode, running out of context, `claude --resume` |
| `Clear` | The person cleared the conversation; a new one, begun by the same process | `/clear` begins a new file whose opening `derived-from` record names the old one |
| `Compact` | The conversation goes on from a summary | Recorded inside one file, naming the file's own id: rarely a link between two sessions |
| `Resume` | A session was resumed | Recorded inside the resumed file; a resume that begins a new file is a `Continuation` |
| `Subprocess` | A session another session started, in a process of its own | The child's opening `derived-from` record names the parent, which may be in another project directory |
| `Other(String)` | A provider's word with no name here, verbatim | |

Only a continuation is the same conversation (`is_same_conversation()`): a
reader merges those and keeps the rest apart. That is a property of the
relation, not of the process: it says nothing of whether one process wrote
both sessions. Build a `SessionVia` from a provider's word with
`SessionVia::from(word)`; words are matched as written, case and all, and
two ways are equal when they are written the same. `ConversationMeta.predecessors`
and `successors` carry a conversation's links, as many as there are.

## Watching

Dispatch on `WatcherEvent` with `match`. The enum is `#[non_exhaustive]`,
so the match ends in a `_` arm; an event with no arm is safe to ignore. A
consumer that adds on `Turn`, replaces by id on `TurnUpdated` (the whole
turn: an update can hold less than the copy it replaces, see
[Background work](#background-work)) and drops by id on `TurnRemoved`
holds the turns a whole read gives:

```rust,ignore
use toolpath_convo::{ConversationWatcher, WatcherEvent};

for event in watcher.poll()? {
    match &event {
        WatcherEvent::Turn(turn) => ui.add_turn(turn),
        WatcherEvent::TurnUpdated(turn) => ui.replace_turn(turn),
        WatcherEvent::TurnRemoved(id) => ui.remove_turn(id),
        WatcherEvent::SessionChanged(change) => {
            if !change.is_same_conversation() {
                ui.new_conversation(&change.to);   // reset summaries; keep following
            }
        }
        WatcherEvent::Progress { kind, data } => ui.show_progress(kind, data),
        _ => {}
    }
}
```

`SessionChanged(SessionChange { from, to, via })` says the watcher moved
from one session to another and goes on from `to`; `via` says how `to` came
from `from`. A watcher sends it only for the links it follows, and which
those are is the provider's to say (`toolpath-claude`: a `Continuation` and
a `Clear`; it exposes a `Subprocess` link as lineage and does not follow
it). On a continuation it is the same conversation in a new file: keep
everything; the conversation keeps its id (for Claude Code, its first
file's), so `to` names a file, not a conversation. On any other followed
link `to` is a new conversation and its id: a consumer may reset what it
summarises, and must not stop following. `change.new_conversation()` gives
`to` for such a move and `None` for a continuation, and
`WatcherEvent::conversation_moved_to(&events)` the conversation the last
such move in a poll went to. `at` says when the transcript made the move
(for Claude Code, the new file's first timestamp). `SessionChange` is serde
(`{"from", "to", "via", "at"}`, `via` left out for a continuation as on a
`SessionLink`).

After such a change a watcher may still send `TurnUpdated` for a turn of
the conversation it left (`toolpath-claude` does, when background work
launched before a `/clear` reports or ends in the new file). That turn is
not a turn of the new conversation, and every turn says which it is of:
`turn.session_id` names the conversation it was read from, by the id it is
loaded by. A consumer that reset its turn list compares it with the
conversation it now shows, and keeps a turn left behind apart (replacing it
on update) or drops it.

Convenience methods (`as_turn()`, `as_progress()`, `as_session_change()`, `is_update()`, `turn_id()`)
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
