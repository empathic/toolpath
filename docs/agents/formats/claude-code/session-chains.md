# Session chains, rotation, lineage, and compaction

A single logical Claude Code conversation can span multiple JSONL files.
Claude Code **rotates** to a new file under several conditions, and
**compacts** the in-memory conversation mid-file when the context
window fills. Reconstructing a full logical conversation means
understanding both mechanics.

A third relation is not continuation at all: a session that **derives
from** another (a `/clear`, a subprocess) is a new conversation in a new
file that names where it came from. See
[§Lineage](#lineage--derived-from).

## Rotation triggers

Claude Code begins a new JSONL file (new session UUID, new filename) in
at least these situations:

- **Context overflow / autocompaction in some versions** — older
  versions rotated to an `acompact-<hash>.jsonl` on autocompact.
  Current versions usually keep compaction inline; see
  [§Compaction](#compaction--compact_boundary).
- **Exiting plan mode** — leaving plan mode reliably produces a new
  file.
- **Explicit resume** — `claude --resume <session-uuid>` continues
  into a new file.
- **`--fork-session`** — explicitly fork a session into a branch.
- **`/clear`** — a new file and a new conversation, linked back by a
  `derived-from` record, not by a bridge entry. See
  [§Lineage](#lineage--derived-from).

Don't rely on any filename prefix as a rotation signal — modern
versions give successor files the same UUID-naming scheme as fresh
sessions.

## Detecting a continuation

When a file exists that continues a prior session, the continuation is
signalled by one or more of these markers:

### 1. The bridge entry (primary signal)

The **first real entry** of a continuation file carries the **previous
session's** `sessionId`, not its own filename UUID.

```
file:  session-B.jsonl
line 1 (first real entry):  { "sessionId": "session-A", ... }  ← bridge
line 2+:                    { "sessionId": "session-B", ... }
```

This is the most reliable signal. Algorithm for classifying any file:

```python
def is_continuation_file(path):
    first_entry = read_first_entry(path)
    file_uuid = filename_stem(path)
    return first_entry.get("sessionId") != file_uuid
```

A file whose first entry's `sessionId` matches the filename is a
**chain head** (fresh session or the start of a multi-file chain).
A file whose first entry's `sessionId` is different is a **successor**
of that earlier sessionId.

### 2. The `slug` field

A conversation slug (e.g. `"crystalline-giggling-sunset"`) persists
across rotations. Files sharing the same `slug` belong to the same
logical conversation.

### 3. Duplicate `compact_boundary`

A continuation file may begin with a byte-for-byte identical
`compact_boundary` record copied from the parent, followed by the
synthetic compaction summary.

### 4. `parentUuid` bridge

The new file's first real entry's `parentUuid` points to the parent
file's last entry's `uuid`.

## Chain resolution

Given a set of files in a project directory, you can build the full
chain graph by:

1. For each file, read the first real entry and compute
   `(filename_uuid, first_entry_sessionId)`.
2. If `first_entry_sessionId != filename_uuid`, record an edge:
   `first_entry_sessionId → filename_uuid` (predecessor → successor).
3. Walk backward from any given file to the chain **head** (no
   predecessor) and forward to the chain **tail** (no successor).

A chain head's `sessionId` equals its filename UUID; every other
file in the chain has an incoming edge.

**Cycle defense:** don't assume the graph is always acyclic. Corrupt
data has produced self-loops and cycles in practice. Track visited
nodes during traversal.

## Reading a logical conversation

To present a multi-file conversation as a single stream:

1. Read the chain in order (head → tail).
2. Concatenate entries.
3. **Skip bridge entries.** The first real entry of any non-head file
   is a replay of the parent's last entry (it carries the parent's
   `sessionId`) and would cause duplicates if kept.

```python
def read_chain(chain_files):
    for i, path in enumerate(chain_files):
        for j, entry in enumerate(read_jsonl(path)):
            is_first_real = (j == first_real_line(path))
            is_bridge = (
                is_first_real and i > 0 and
                entry.get("sessionId") != filename_stem(path)
            )
            if is_bridge:
                continue
            yield entry
```

Or simpler: **keep only entries whose `sessionId` matches the filename's
session ID**. This drops bridge entries and any other replayed
prefix records.

## Lineage — `derived-from`

A session that came from another without continuing it carries a
`derived-from` record:

```json
{"type":"derived-from","v":1,"sessionId":"<this file's id>","sessions":[{"type":"claude_code_session","id":"<other session>","via":"clear"}]}
```

It has no `uuid`, `parentUuid` or `timestamp`: it is one of the session
metadata records (`mode`, `session-owner`, `permission-mode`, …), not a
transcript entry. Measured over the main session files on one machine
(84 files; 26 with such records, 31 records in all):

- **`sessionId` is always the file's own id** (31 of 31). The file
  holding the record is the derived one; `sessions` names where it came
  from.
- **Where it sits.** In 8 files it is among the opening lines, before
  the first entry that carries a `uuid`: on line 3 to 6, after `mode`,
  `data-flow-incomplete`, `session-owner` and the like, and before
  `file-history-snapshot`. (The first `uuid` line was line 3 to 9 in
  all 84 files.) It is not the first line and not always the same line.
  It is also written again later in a file, thousands of lines in (23
  records in 19 files), when the list grows.
- **`via` and whether the file changes:**

  | `via` | names | where | meaning |
  |---|---|---|---|
  | `clear` | another session | opening lines (7 files) | `/clear`: the same process began a new conversation in this file. The parent file is in the same project directory, and was never written again once this one began (7 of 7; the new file's first entry is from 4 seconds to 18 hours after the parent's last, and the clear itself writes nothing to the parent). |
  | `subprocess` | another session | opening lines (1 file) | A session another session started. The entry also has `started` (this file's id). The parent was in another project directory and went on being written for hours: a different process. |
  | `compact` | the file itself | mid-file (15 entries) | A compaction inside this file. No file change. |
  | `resume` | the file itself | mid-file (9 entries) | The session was resumed (`claude --resume`) and went on in the same file. No file change. |

- **`sessions` is the file's history, not several parents.** A later
  record repeats the earlier entries and adds what happened since, and
  what happened in the parent can follow the link:
  `[(P, clear), (P, resume)]` in a file cleared from a session that had
  been resumed; `[(P, clear), (P, compact), (this, compact)]` later in
  another. The same parent can so appear once for each `via`. In every
  opening record the **first** entry is the link to the parent (8 of
  8); no record named two different other sessions.
- **One parent can have several children**: nothing stops a session
  being cleared, resumed later by another process, and cleared again.
  No sampled parent had two `clear` children.
- **The opening record can be missing.** One `clear` child, written by
  an older version, has its record only later in the file. A reader of
  the opening lines does not see that link.
- **Work outlives a `/clear`.** The process is the same, and what it
  left running runs on: in 5 of 8 `clear` pairs the child file holds
  task notifications (monitor events, a `killed` end) for work launched
  in the parent. A reader of one file alone sees the launch without the
  end, or the end without the launch.

A `derived-from` link is not a continuation: the two files are two
conversations, with separate histories, and nothing is replayed across
(the child's entries all carry its own `sessionId`; there is no bridge
entry). Do not merge them, and do not skip any of the child's entries.

`toolpath-claude` keeps the two relations apart. The succession map
(`session_chain`, `read_conversation`, `list_conversations`) holds
bridge-entry continuations only, so a cleared session and its child stay
two documents. Lineage is a typed link beside it, read from the opening
lines only (up to the first `uuid` line, at most 32 lines; the first
entry of `sessions` naming another Claude Code session):
`ClaudeConvo::session_lineage` gives a conversation's predecessor and
successors with their `SessionVia`, and `ConversationMeta.predecessors` /
`successors` carry all of them. The watcher follows a `clear` link (not a
`subprocess`, nor any other kind) and reports
`WatcherEvent::SessionChanged` with `via` `Clear`, and only to a file
that began at or after the last entry of the file it is on: a session
with an entry later than the file it was cleared into was resumed
(`claude --resume`) and is where the process is. Both times are
`timestamp`s in the files (the watched file's last entry, the cleared
file's first timestamped line), so the index also keeps the first
`timestamp` of a derived file (looked for in its first 256 lines, past
the 32 opening ones: a file not known to have begun is never followed); of several `clear`
children that qualify the watcher takes the one that began last, and it
looks at the children of every file of the conversation it is on. It
keeps its held turns and its background-work state across the move, so
the end of work launched before the clear, written in the new file,
still updates the launching turn.

A file whose opening lines are not all written when it is first read
(empty, no `sessionId` in fewer than ten lines, a record with no
timestamped line after it, a last line half written) is read again only
when its length or modification time changes.

**A file's head is written once.** Current Claude Code opens most files
with a `last-prompt` line (`{"type": "last-prompt", "leafUuid",
"sessionId"}`, 57 of 84 top-level files sampled) and writes it again
after each prompt further down (up to 1,099 times in one file). That
first line could suggest the head is rewritten as the session goes on;
it is not. In all 57 files the first line's `leafUuid` names the
session's first prompt, an entry on lines 6 to 12, never a later one
(the last `last-prompt` names a different entry in the 55 files with
more than one prompt), and a live session's first line stayed the same
while the file grew. The first batch Claude Code writes holds the
`last-prompt` line ahead of the entry it names. So reading a file's
opening lines once, as the chain index does, holds.

## Compaction — `compact_boundary`

When the context window fills, Claude Code runs an autocompaction pass
that replaces the older portion of the conversation with a summary.
The JSONL records this inline with a `compact_boundary` entry.

### The boundary marker

```jsonc
{
  "type": "compact_boundary",    // or "system" with "subtype": "compact_boundary"
  "uuid": "...",
  "parentUuid": null,            // always null on the boundary
  "logicalParentUuid": "...",    // points at the real prior message
  "compactMetadata": {
    "trigger": "auto",           // "auto" or "manual" (user ran /compact)
    "preTokens": 180000          // conversation size before compaction
  },
  "sessionId": "...",
  "timestamp": "..."
}
```

Key property: `parentUuid` is `null`, resetting the DAG. The actual
prior message is referenced via `logicalParentUuid` so UIs can still
render the pre-compact history.

### The synthetic summary

Immediately after the boundary, a synthetic `user`-role message carries
the compacted-history summary as its content:

```jsonc
{
  "type": "user",
  "message": {
    "role": "user",
    "content": "...compacted summary text..."
  },
  "isCompactSummary": true,
  "isVisibleInTranscriptOnly": true,
  ...
}
```

These flags tell the loader:
- **`isCompactSummary: true`** — this is the synthesized summary, not
  real user input.
- **`isVisibleInTranscriptOnly: true`** — show it in the UI transcript
  but don't replay it to the model (the model sees the actual
  compacted context, which was already injected on the API side).

When rendering a transcript, skip these synthetic summary entries or
mark them specially; treating them as real user messages will confuse
consumers.

### Compaction strategies

Several compaction strategies exist internally:

- **Full compaction** — the default autocompact. Everything older than
  a threshold is replaced by a summary.
- **Session-memory compaction** — summary preserved in session memory
  across rotations.
- **Microcompaction** — after the prompt cache's 1h TTL expires for
  older tool outputs, those outputs are cleared while keeping the last
  ~5 tool results. Less aggressive than full compaction.

From a format perspective, all three produce the same
`compact_boundary` + synthetic-summary sequence; the `trigger` value
and the `preTokens` count are the discriminators.

## Subagent / sidechain files

Older Claude Code versions stored subagents in separate files:

```
projects/<project>/subagents/agent-<hash>.jsonl
projects/<project>/subagents/agent-<hash>.meta.json
projects/<project>/subagents/agent-acompact-<hash>.jsonl   # compacted
```

Newer versions inline sidechain entries into the main session JSONL
with `isSidechain: true` and an `agentId` field. See
[entry-types.md §Sidechains](entry-types.md#sidechains).

## Pitfalls

- A file's `sessionId` on **non-first** entries is a less reliable
  signal than the first entry's `sessionId`. Hook-injected or
  cross-referenced entries sometimes carry a sessionId that matches a
  different file.
- The `sessions-index.json` index sometimes gets out of sync with the
  actual files on disk. Re-scan rather than trust the index blindly.
- A continuation can cross project directories if `cwd` changed
  mid-session (rare but possible).
