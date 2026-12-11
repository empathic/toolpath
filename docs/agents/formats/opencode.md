# opencode session format

Reference for the on-disk format produced by
[opencode](https://opencode.ai) (repo: [`anomalyco/opencode`](https://github.com/anomalyco/opencode)),
as intended input for a future `toolpath-opencode` provider. Compiled
from:

1. Direct inspection of a real session on this machine — opencode
   `1.3.10`, session recorded 2026-04-21 building a 3D "pickle"
   OpenGL demo under `local/the-pickle/`.
2. The TypeScript definitions in `anomalyco/opencode` at
   `packages/opencode/src/session/{message-v2,session.sql,schema}.ts`
   (the drizzle table definitions and the Zod Part/Message schemas).
3. The snapshot subsystem in `packages/opencode/src/snapshot/index.ts`.

The baseline's recording (`test-fixtures/opencode/convo.json`, an
`opencode export` of opencode 1.14.41) carries the fields generated in
[observed/opencode.md](observed/opencode.md).

Unlike Codex or Gemini, opencode **does not use JSONL**. Conversations
live in a SQLite database (`opencode.db` for the published builds and
older releases, `opencode-stable.db` for a stable-channel build — see
[Database file name](#database-file-name)).
Every session, message, and part is a row; message/part payloads are
JSON text columns.
Per-step filesystem snapshots live in a sibling bare git repository
addressed by content hash.

> **Two schemas.** Everything below up to [The current schema](#the-current-schema-session_v2)
> describes the `session` / `message` / `part` tables opencode wrote
> through mid-2026. Current releases write `session_v2` /
> `session_message` / `session_part` instead and copy older sessions
> into them under the same ids, keeping the older tables;
> `toolpath-opencode` reads a session from whichever schema has it, and a
> session both have from the older tables, then from the current schema
> for what was written after the copy (see [Migrated sessions](#migrated-sessions)).

Date: **2026-04-21**. Revisit when the schema migrations advance past
`0010` (tracked in `__drizzle_migrations`), the opencode minor
version bumps, or the `event` / `event_sequence` tables start getting
populated.

## Storage root

opencode follows XDG base-dir conventions. On macOS and Linux:

```
$XDG_DATA_HOME/opencode/           (defaults to ~/.local/share/opencode/)
  auth.json                         OAuth + API-key credentials per provider (sensitive)
  opencode.db                       Primary SQLite DB (published builds, older releases) — sessions, messages, parts, projects
  opencode.db-shm                   SQLite WAL shared-memory sidecar
  opencode.db-wal                   SQLite WAL journal
  opencode-stable.db                The same DB as written by a stable-channel build (not migrated; may coexist)
  log/
    YYYY-MM-DDThhmmss.log           Per-run process logs (rotating)
    dev.log                         Long-running dev-mode log
  snapshot/
    <project-id>/                   Project-scoped snapshot directory
      <sha1(worktree)>/             Bare git repo, one per workspace root
        HEAD, config, index, objects/, refs/, packed-refs, …
  bin/                              Cached tool binaries
```

```
$XDG_CONFIG_HOME/opencode/          (defaults to ~/.config/opencode/)
  package.json                      Pins `@opencode-ai/plugin` — user plugin workspace
  bun.lock
  node_modules/                     Bun-managed plugin deps
```

Path resolution lives in
[`packages/opencode/src/global/index.ts`](https://github.com/anomalyco/opencode/blob/dev/packages/opencode/src/global/index.ts).
Override the data directory with the `OPENCODE_TEST_HOME` env var.
The `$XDG_CACHE_HOME/opencode/` (`~/.cache/opencode/`) and
`$XDG_STATE_HOME/opencode/` (`~/.local/state/opencode/`) directories
exist too, but hold transient caches and flock state — not
conversation content.

## `auth.json`

OAuth tokens and API keys, keyed by provider id:

```json
{
  "anthropic": {
    "type": "oauth",
    "refresh": "sk-ant-ort01-…",
    "access":  "sk-ant-oat01-…",
    "expires": 1776792000000
  },
  "openai":   { "type": "api", "key": "sk-…" },
  "opencode": { "type": "oauth", … }
}
```

A reader should **never** ingest this file into a derived Toolpath
document — the tokens are live credentials.

## Database file name

The file name depends on the release and on the build's channel. The
witnesses:

- opencode `1.3.10` (the session inspected for this document) and the
  `opencode.db` dated 2026-09-01 on this machine: **`opencode.db`**.
- opencode `1.18.18` (2026-10-15). Decoded from the bundled source, it
  resolves the path as:
  1. `$OPENCODE_DB` if set — as is when absolute, else under the data dir;
  2. `opencode.db` when the build's channel is `latest`, `beta` or
     `prod`, or `$OPENCODE_DISABLE_CHANNEL_DB` is `1`/`true`;
  3. otherwise `opencode-<channel>.db`.

  The `1.18.18` builds published on npm, as a GitHub release (Linux
  and macOS) and in Homebrew carry channel `latest`: **`opencode.db`**.
  A build whose channel is `stable` (the one first inspected on this
  machine): **`opencode-stable.db`**.

  Neither migrates or reads the other's file, so a machine that has
  run both holds both and only one is live.
  The `1.18.18` file also carries more tables (`workspace`,
  `session_message`, `account`, …), extra nullable `session` columns
  (`path`, `metadata`, `cost`, `tokens_*`, `agent`, `model`) and
  foreign keys; the `project` / `session` / `message` / `part` columns
  toolpath writes exist in both.

The release that introduced the channel name is not pinned here.

`toolpath-opencode` (`crates/toolpath-opencode/src/paths.rs`)
follows the files, since it cannot see the installed build's channel:
`$OPENCODE_DB` pins the file; otherwise it takes whichever of
`opencode.db`, `opencode-stable.db` exists, the one written most
recently (the file or its `-wal` journal) when both do, and names
`opencode.db` when neither does. `path resume --harness opencode`
therefore writes the file the installed `opencode` opens, and
`path p derive opencode` reads the one opencode shows. The two files are
never kept in sync.

## `opencode.db` — SQLite layout

WAL-mode SQLite managed by [drizzle-orm](https://orm.drizzle.team/).
Migration history lives in `__drizzle_migrations` (SHA-tagged); at
the time of writing the DB is at migration `10`.

Tables:

| Table | Purpose |
|---|---|
| `project` | One row per git repo opencode has opened |
| `workspace` | Named workspaces / worktrees within a project |
| `session` | One conversation (one opencode launch or resume) |
| `message` | A user or assistant message within a session |
| `part` | A typed fragment of a message (text, tool, reasoning, …) |
| `todo` | Assistant-maintained TODO list per session |
| `permission` | Per-project permission ruleset |
| `session_share` | Share-URL credentials per session |
| `account`, `account_state`, `control_account` | OAuth accounts for the optional opencode control-plane service |
| `event`, `event_sequence` | Reserved for sync; **observed empty** on this machine |
| `__drizzle_migrations` | Schema migration tracking |

The `event` / `event_sequence` tables exist because sessions, messages,
and parts emit typed `SyncEvent`s (see
`message-v2.ts`: `message.updated`, `message.removed`,
`message.part.updated`), but persistence of those events appears
gated on the remote-sync layer being active. A reader should not rely
on them being populated.

### `project`

```sql
CREATE TABLE project (
  id                text PRIMARY KEY,   -- SHA-1 hex of the repo's oldest root commit
  worktree          text NOT NULL,      -- Absolute path to the worktree
  vcs               text,               -- "git" | null
  name              text,
  icon_url          text,
  icon_color        text,
  time_created      integer NOT NULL,   -- Unix millis
  time_updated      integer NOT NULL,
  time_initialized  integer,
  sandboxes         text NOT NULL,      -- JSON string[] — sandbox paths
  commands          text                -- JSON { start?: string }
);
```

`project.id` is derived **not** from the worktree path but from
`git rev-list --max-parents=0 HEAD` — the SHA of the first root
commit of the repo (sorted lexicographically if the repo has
multiple roots from unrelated merges). opencode caches the id in
`<worktree>/.git/opencode` so re-opening the same repo is fast.
For non-git directories, a sentinel `ProjectID.global` is used.

This means a project survives being renamed or moved on disk, and a
fresh clone of the same repo gets the same project id — so snapshots
and sessions from before the rename/move remain discoverable. See
[`project.ts`](https://github.com/anomalyco/opencode/blob/dev/packages/opencode/src/project/project.ts).

### `workspace`

```sql
CREATE TABLE workspace (
  id          text PRIMARY KEY,         -- "wrk_" + sortable id
  branch      text,
  project_id  text NOT NULL,
  type        text NOT NULL,            -- workspace variant
  name        text,
  directory   text,
  extra       text                      -- JSON catch-all
);
```

A single project can host multiple workspaces — e.g. one per git
branch or worktree. Sessions link back via `session.workspace_id`.

### `session`

```sql
CREATE TABLE session (
  id                  text PRIMARY KEY,    -- "ses_" + sortable id
  project_id          text NOT NULL,
  workspace_id        text,
  parent_id           text,                -- For forked / child sessions
  slug                text NOT NULL,       -- Human-readable slug, e.g. "crisp-nebula"
  directory           text NOT NULL,       -- cwd at session creation
  title               text NOT NULL,       -- Auto-summarized or user-set
  version             text NOT NULL,       -- opencode version, e.g. "1.3.10"
  share_url           text,                -- Set when the session is shared
  summary_additions   integer,             -- Aggregate file-change stats
  summary_deletions   integer,
  summary_files       integer,
  summary_diffs       text,                -- JSON SnapshotFileDiff[]
  revert              text,                -- JSON { messageID, partID?, snapshot?, diff? }
  permission          text,                -- JSON Permission.Ruleset override
  time_created        integer NOT NULL,
  time_updated        integer NOT NULL,
  time_compacting     integer,
  time_archived       integer
);
```

`summary_diffs` is the aggregate of all file changes across the
session, rebuilt from the last snapshot (see `summary.ts`). It can
stay null on cold sessions or sessions with zero tool activity.

`revert` records a point the session has been "rewound" to — set
when the user reverts a step via the UI; the writer still appends
new messages past the revert boundary, but the UI hides them.

### `message`

```sql
CREATE TABLE message (
  id            text PRIMARY KEY,   -- "msg_" + sortable id
  session_id    text NOT NULL,
  time_created  integer NOT NULL,
  time_updated  integer NOT NULL,
  data          text NOT NULL        -- JSON discriminated on `role`
);
CREATE INDEX message_session_time_created_id_idx
  ON message (session_id, time_created, id);
```

Message ordering within a session is `(time_created ASC, id ASC)` —
relying on `id` alone is OK because the ascending id generator
embeds a millisecond timestamp in its first 12 hex chars plus a
per-process counter.

Payload shape (from `message-v2.ts`):

```ts
// Common to every message (id, sessionID live on the row)
type Base = {}

// role: "user"
{
  role: "user"
  time: { created: number }              // Unix millis
  format?: OutputFormat                   // text | json_schema
  summary?: {                             // Populated for compaction / fork forks
    title?: string
    body?: string
    diffs: SnapshotFileDiff[]
  }
  agent: string                           // "build" default; user agent choice
  model: {
    providerID: string                    // "anthropic", "openai", "opencode", …
    modelID: string                       // "claude-sonnet-4-6", "big-pickle", …
    variant?: string
  }
  system?: string                         // Override system prompt
  tools?: Record<string, boolean>         // Enabled / disabled tools
}

// role: "assistant"
{
  role: "assistant"
  parentID: MessageID                      // Chain to the prior message
  time: {
    created:   number
    completed?: number                     // Null while still generating
  }
  error?:    NamedError                    // Auth, output-length, aborted, …
  agent:     string                        // Same semantics as user.agent
  mode:      string                        // DEPRECATED — kept for old rows
  modelID:   string
  providerID: string
  path:  { cwd: string, root: string }     // Where the agent was running
  summary?:  boolean                       // true if this message IS a summary
  cost:      number                        // USD
  tokens: {
    total?: number
    input:  number
    output: number
    reasoning: number
    cache: { read: number, write: number }
  }
  structured?: any                         // Set when format is json_schema
  variant?:  string
  finish?:   string                        // "stop" | "tool-calls" | "length" | …
}
```

The pickle fixture has 57 messages (8 user, 49 assistant), all with
`agent: "build"` (opencode's default build agent). The first user
message has `model.modelID: "big-pickle"` — a user-defined alias —
so be prepared for arbitrary strings there.

### `part`

```sql
CREATE TABLE part (
  id            text PRIMARY KEY,   -- "prt_" + sortable id
  message_id    text NOT NULL,
  session_id    text NOT NULL,
  time_created  integer NOT NULL,
  time_updated  integer NOT NULL,
  data          text NOT NULL        -- JSON discriminated on `type`
);
CREATE INDEX part_message_id_id_idx ON part (message_id, id);
CREATE INDEX part_session_idx       ON part (session_id);
```

Part ordering within a message is `(time_created ASC, id ASC)`. A
single assistant message unfolds into a stream of parts in the
order: `step-start → [text | reasoning | tool]+ → step-finish`,
possibly repeating across multiple reasoning/tool cycles.

The `data` blob is a tagged union. Discriminator is the `type`
field. Variants, with the fields stored in `data` — note that
`id`/`sessionID`/`messageID` (from the upstream `PartBase`) are
stripped at the SQL layer because they're redundant with the row's
columns.

## Part variants

12 variants are defined upstream in `message-v2.ts`. Observed in the
pickle fixture (205 parts): `text` (17), `reasoning` (49), `tool`
(41), `step-start` (49), `step-finish` (49). The remaining seven
appear in other configurations; their schemas are still reachable
via `anomalyco/opencode` so a round-trip-preserving reader should
type them as best-effort.

### `text`

```json
{ "type": "text", "text": "hello" }
```

Full upstream shape:

```ts
{
  type: "text"
  text: string
  synthetic?: boolean      // True for tool-output attachments etc.
  ignored?:   boolean      // Hidden from the model's input
  time?:  { start: number, end?: number }
  metadata?: Record<string, any>
}
```

### `reasoning`

```json
{
  "type": "reasoning",
  "text": "The user is just saying hello. This is a simple greeting…",
  "time": { "start": 1776792840743, "end": 1776792840743 },
  "metadata": {
    "anthropic": {
      "signature": "7d1d26c725ae11d59e65b94997787155f720131d550eeceb645dab745642fc3f"
    }
  }
}
```

Chain-of-thought. Text is **plaintext** (not encrypted like Codex's
`reasoning.encrypted_content`); `metadata` often carries
provider-specific signatures used to resume reasoning across turns
(Anthropic's `signature`, OpenAI's encrypted blob under `metadata.openai`,
etc.).

### `tool`

```json
{
  "type": "tool",
  "tool": "bash",
  "callID": "call_function_shfxzwrk1e88_1",
  "state": {
    "status": "completed",
    "input":  { "command": "ls -la local", "description": "Check if local exists" },
    "output": "total 0\ndrwxr-xr-x  4 ben staff 128 Apr 20 12:45 .\n…",
    "metadata": { "output": "…", "exit": 0, "description": "…", "truncated": false },
    "title": "Check if local directory exists",
    "time":  { "start": 1776792917419, "end": 1776792917458 }
  }
}
```

`state` is itself a tagged union on `status`:

| status | Fields |
|---|---|
| `pending`   | `input`, `raw` (verbatim tool-call string from the model) |
| `running`   | `input`, `title?`, `metadata?`, `time: { start }` |
| `completed` | `input`, `output`, `title`, `metadata`, `time: { start, end, compacted? }`, `attachments?: FilePart[]` |
| `error`     | `input`, `error`, `metadata?`, `time: { start, end }` |

A completed state's `metadata` is **tool-specific**: `bash` carries
`exit`, `description`, `truncated`; `edit` carries LSP diagnostics;
`write` echoes the written content length; `read` echoes the file
MIME and path. Treat it as `Record<string, any>` and preserve
verbatim.

`callID` is the provider's tool-call identifier and matches what
OpenAI / Anthropic return in their tool-call output correlation
fields. opencode uses it for its own pairing as well.

Observed tool names in the pickle fixture: `bash` (21), `edit` (14),
`write` (3), `read` (3). Upstream supports many more — anything the
configured agent's permissions allow: MCP tools, custom subagents,
LSP operations, etc.

### `step-start`

```json
{ "type": "step-start", "snapshot": "f12e27e948a1470be2e62c89bdeb9c71bd70c71a" }
```

Inserted at the beginning of each reasoning/tool cycle within an
assistant message. `snapshot` is the SHA-1 tree hash in the
project's snapshot git repo — the filesystem state as opencode saw
it right before the step began. Optional; absent when the step ran
too fast for the snapshot thread to settle.

### `step-finish`

```json
{
  "type": "step-finish",
  "reason": "stop",
  "snapshot": "f12e27e948a1470be2e62c89bdeb9c71bd70c71a",
  "tokens": {
    "total": 14471, "input": 12596, "output": 35, "reasoning": 0,
    "cache": { "read": 1840, "write": 0 }
  },
  "cost": 0
}
```

Closing marker for a step. `reason` mirrors the model provider's
finish reason (`stop`, `tool-calls`, `length`, `content-filter`, …).
`tokens` is a per-step delta; sum over all `step-finish` parts in a
session for a total. `cost` is USD for that step.

`reasoning` is an **additive** category, separate from `output` —
`total == input + output + reasoning + cache.read + cache.write` (verified
against real sessions; the Vercel AI SDK opencode uses reports
`reasoningTokens` separately from `outputTokens`). This differs from
Claude/OpenAI, where reasoning is already inside `output`. `toolpath-opencode`
therefore folds `reasoning` into the derived `output_tokens` so the IR's
`output` consistently means "all generated tokens" and the session total
isn't under-counted. So we don't discard the slice, the same folded
reasoning count is additionally recorded under
`token_usage.breakdowns["output"]["reasoning"]` — purely informational,
never summed into the total (output already counts it), preserving the
invariant `Σ(inner) = reasoning ≤ output`. It accumulates across all
`step-finish` parts in a turn exactly like the output total does, and is
omitted entirely when reasoning is 0.

### `snapshot`, `patch`

```json
{ "type": "snapshot", "snapshot": "<sha>" }
{ "type": "patch",    "hash": "<sha>", "files": ["src/a.rs", "src/b.rs"] }
```

Emitted when opencode explicitly records a snapshot outside the
normal step lifecycle, or when a patch is applied. The `hash` on
`patch` refers to a git object in the snapshot repo from which the
unified diff can be regenerated via `git show`.

### `file`

```ts
{
  type: "file"
  mime: string
  filename?: string
  url: string                  // data: URL or local file:// URL
  source?: FilePartSource      // Link back to the source range (file/symbol/resource)
}
```

An attached file — image, document, ingested context. `source` can
be a byte range in a file, a symbol from the LSP, or an MCP
resource. Rare in assistant output; common on user messages when the
user pastes or attaches content.

### `agent`

```ts
{ type: "agent", name: string, source?: { value: string, start: int, end: int } }
```

An `@agent-name` mention in a user message. `source` is the span in
the raw prompt where the mention occurred.

### `subtask`

```ts
{
  type: "subtask"
  prompt: string
  description: string
  agent: string               // Sub-agent name, e.g. "build", "review"
  model?: { providerID, modelID }
  command?: string
}
```

Represents a spawned sub-agent turn. The sub-agent's own session is
linked via `session.parent_id`.

### `retry`

```ts
{
  type: "retry"
  attempt: number
  error: APIError             // { message, statusCode?, isRetryable, … }
  time:  { created: number }
}
```

Emitted when a provider call retried after a transient failure.
Preserves the original error so the audit trail survives the retry.

### `compaction`

```ts
{
  type: "compaction"
  auto: boolean               // true = triggered by context-overflow
  overflow?: boolean
  tail_start_id?: MessageID   // First message of the post-compaction tail
}
```

Inserted when opencode compacts the conversation to stay under the
context window. Messages before `tail_start_id` are summarized into
a single synthetic user message; the history above the marker is
kept in the DB for reverts.

## Tool catalogue

A reader should not enumerate tool names — any agent config can
expose arbitrary MCP / plugin tools. The observed-in-the-wild core
set is:

| Tool | Category | Notes |
|---|---|---|
| `bash`    | Shell      | `input: { command, description }`, `metadata: { exit, output, truncated }` |
| `read`    | FileRead   | `input: { filePath }`, `output` is an XML-tagged `<content>` block with line numbers |
| `write`   | FileWrite  | `input: { filePath, content }`, full file replace |
| `edit`    | FileWrite  | `input: { filePath, oldString, newString }`, in-place string replace |
| `glob`    | FileSearch | Pattern matching |
| `grep`    | FileSearch | Ripgrep-style content search |
| `webfetch`| Network    | HTTP GET + markdown extract |
| `websearch` | Network  | Provider-specific web search |
| `agent_*` | Delegation | Spawn / communicate with sub-agents |
| `mcp__<ns>__<tool>` | variable | External MCP server tools |

Upstream handlers live under
[`packages/opencode/src/tool/`](https://github.com/anomalyco/opencode/tree/dev/packages/opencode/src/tool).

## Snapshots

Opencode uses **git itself** as the filesystem-snapshot store. For
each (project, worktree) pair, opencode maintains a bare git
repository at:

```
$data/snapshot/<project-id>/<sha1(worktree)>/
```

- Outer dir: the project id (first-root-commit SHA).
- Inner dir: `sha1(worktree-absolute-path)` — so multiple worktrees
  or clones of the same project each get their own snapshot store.

The gitdir is populated by running the user's `git` binary with
`--git-dir <gitdir> --work-tree <worktree>` (see the
[`layer` Effect in `snapshot/index.ts`](https://github.com/anomalyco/opencode/blob/dev/packages/opencode/src/snapshot/index.ts)).
Every `step-start` / `step-finish` / `snapshot` part references a
tree (or commit) SHA in that repo. Restoring a step:

```bash
git --git-dir=<snapshot-dir> --work-tree=<worktree> \
    checkout <snapshot-sha> -- .
```

Pruning: snapshots older than `7.days` get garbage-collected (see
`const prune = "7.days"` in `snapshot/index.ts`).

For a Toolpath derivation this is a gift: the unified diff between
any two steps is reproducible verbatim via
`git diff <from> <to>`, and full file content is available at any
step via `git show <sha>:<path>`. No diff reconstruction from tool
output is needed.

## Identifiers

From `packages/opencode/src/id/id.ts`. All opencode IDs share one
format:

```
<prefix>_<12-hex-char-timestamp><14-base62-chars-random>
```

| Prefix | Thing | Sort direction |
|---|---|---|
| `ses`   | Session        | descending (newest first) |
| `msg`   | Message        | ascending |
| `prt`   | Part           | ascending |
| `evt`   | Event          | — |
| `per`   | Permission     | — |
| `que`   | Question       | — |
| `usr`   | User           | — |
| `wrk`   | Workspace      | — |
| `tool`  | Tool binding   | — |
| `pty`   | PTY            | — |
| `ent`   | Entry          | — |

The 12-hex-char timestamp encodes `Date.now() * 0x1000 + counter`
(48 bits). For descending IDs the bits are inverted (`~now`) so
lexicographic sort orders newest-first — which is why session IDs
like `ses_24ee4deb6ffe…` don't look like timestamps but still sort
as expected. Recover the wall-clock millis via
`Identifier.timestamp(id)` on ascending IDs; for descending ones
(`ses_*`) invert the bits first.

### Projected IDs

`toolpath-opencode`'s projector (`project.rs`, `mint_id`) mints ids in
exactly this shape — 12-hex time field from the turn's timestamp plus
the projector's running counter, 14 base62 chars — but draws the tail
from the SHA-1 of a seed (`<view id>`, `<session>-msg-<n>`,
`<session>-prt-<n>`) instead of `randomBytes`, so a projection is
deterministic. A view id that already starts with `ses_` is kept
verbatim.

The shape is load-bearing, not cosmetic. On every call to the
`opencode` provider (OpenCode Zen, `https://opencode.ai/zen/v1`)
opencode sends `x-opencode-session: <session id>`,
`x-opencode-request: <user message id>`, `x-opencode-project` and
`x-opencode-client`. Zen's **free tier** rejects a request whose
session id is not opencode-shaped with
`403 {"type":"FreeTierError","message":"OpenCode's free tier can only
be used from within OpenCode…"}` before any model work. Established
2026-10-15 (opencode 1.18.18, `opencode/big-pickle`) by replaying
captured requests: the projected body — foreign `<environment_context>`
user turns, consecutive user turns, tool turns, `version`
`0.0.0-projected`, user-message `model` `anthropic/unknown` — was
accepted unchanged once the header carried a 26-char id; a 24-hex id
(the previous minting) was refused. The time field is not checked for
recency (a May-2026 time passed in October).

## Logs

Plain-text files under `$data/log/`. Format:

```
LEVEL TIMESTAMP +DELTA service=NAME key=value …
```

Example:

```
INFO  2026-04-21T17:33:52 +39ms service=default directory=/Users/ben/empathic/oss/toolpath creating instance
INFO  2026-04-21T17:33:52 +3ms service=project directory=/Users/ben/empathic/oss/toolpath fromDirectory
INFO  2026-04-21T17:33:52 +5ms service=server method=GET path=/session request
```

- `LEVEL`: `INFO`, `WARN`, `ERROR`, `DEBUG`.
- `TIMESTAMP`: ISO-8601 second precision.
- `+DELTA`: millis since the previous log line in the same process.
- `service=NAME`: logger name (from `Log.create({ service })`).
- Remaining tokens: free-form `key=value` pairs.

Not needed for conversation reconstruction — every event that lands
in the log also lands in the DB. Useful for debugging writer
behavior (e.g. snapshot lock contention, retry loops).

## Round-trip fidelity

Pitfalls for anyone parsing and re-emitting the format:

1. **Message and part payloads are JSON-in-TEXT columns.** Round-trip
   requires canonical JSON handling (key order and whitespace are
   writer-determined). Prefer field-by-field equality over byte
   comparison.
2. **`PartBase` fields are stripped at the SQL layer.** Upstream
   TypeScript types declare `id`, `sessionID`, `messageID` on every
   part, but the `data` column does not include them — they live in
   `part.id`, `part.session_id`, `part.message_id`. Don't expect to
   find them inside `data`.
3. **`message.data` discriminates on `role`, `part.data` on `type`.**
   Both unions are open: opencode ships new variants with minor
   releases. Preserve unknown `role` and `type` values verbatim;
   do not fail the read.
4. **`tool.state` is itself a tagged union on `status`.** Treat
   unknown statuses as preserving `input` + raw payload.
5. **`ToolStateCompleted.metadata` is schema-free per tool.** Don't
   try to normalize it — `bash` carries one shape, `edit` another,
   MCP tools their own. Store as `Record<string, any>`.
6. **Part ordering is `(time_created ASC, id ASC)`, not insertion
   order.** The `id` component is the tiebreaker when multiple parts
   land in the same millisecond — which happens often for rapid
   reasoning streams.
7. **Messages chain via `assistant.parentID`, not a dedicated table.**
   User messages have no `parentID` field; the chain is implicit
   via timestamp order.
8. **`session.parent_id` marks forked / spawned sub-agent sessions.**
   The parent's conversation stays in its own session; only the
   sub-agent's own turns live here. If you want the full story,
   walk both.
9. **`summary_diffs` can be null on fresh sessions** and is
   recomputed lazily. It's a derived view over the snapshot repo,
   not a source of truth.
10. **The `event` / `event_sequence` tables may be empty.** Sync is
    optional; don't rely on an append-only event log being present.
11. **`auth.json` contains live credentials.** A reader that copies
    session data anywhere (file, pastebin, remote URL) MUST NOT
    include this file.
12. **Snapshot gitdir is keyed by SHA-1 of the worktree path.** If
    the project was moved between clones with different paths, the
    older snapshots are under an orphan gitdir. The project id
    itself is stable (first-root-commit SHA) so sessions survive,
    but their `snapshot` references only resolve under the old
    gitdir.

## Background tasks

The `task` tool (`packages/opencode/src/tool/task.ts`, read at
`7624c4f7`, the last commit before `packages/opencode` was removed in
favour of the v2 storage this crate does not read) runs a subagent in a
child session (`session.parent_id` = the caller's session). By default
it is **synchronous**: the call's part stays `running` until the
subagent is done and completes with
`<task id="<child session>" state="completed">…<task_result>…`. With
`background: true` in its input, or when a running foreground task is
moved to the background, the call completes at once with a receipt:

```json
{ "status": "completed",
  "title": "<description>",
  "metadata": { "parentSessionId": "…", "sessionId": "ses_child",
                "background": true, "jobId": "ses_child", "model": {…} },
  "output": "<task id=\"ses_child\" state=\"running\">\n<summary>Background task started</summary>\n<task_result>…</task_result>\n</task>",
  "time": { "start": …, "end": … } }
```

(`<summary>Background task already running</summary>` when the same
`task_id` is still running.) When the subagent ends, opencode prompts
the **parent** session with a new user message whose one text part is
`synthetic: true`:

```
<task id="ses_child" state="completed">     (or state="error")
<summary>Background task completed: <description></summary>   (or "failed")
<task_result>                                (or <task_error>)
…
</task_result>
</task>
```

A background task that is cancelled gets no such message
(`notifyBackgroundResult` injects one only for a job whose status is
`completed` or `error`). No other tool (shell included) outlives its
call.

`toolpath-opencode` reads a receipt as `ToolInvocation.background`
(a list in `toolpath-convo`; a tool part is one task, one shell command
or one job, in either schema, so an opencode call holds one piece of
work or none) (`kind: Delegation`, `id` = the child session id, `label` = the
description, `started_at` = the call's `time.end`) and a synthetic
`<task …state="completed|error">` part as the end (`Completed` /
`Failed`, `at` = the message's `time_created`, `summary` = the
`<summary>`) of every run of that task still running before it. Since
a cancelled task's end is never written, a run with no end has
`end_recording: Unknown` (`state()` is `Unknown`, not `Running`): it may
be running or cancelled. `reports_background_work()` is `true`. In the
current schema every end opencode settles, cancellation included, is
written, so work there is `Recorded`.

## The current schema (`session_v2`)

From the opencode source (`packages/core/src/session/sql.ts`,
`packages/schema/src/session-message.ts`), not a local capture:

```sql
CREATE TABLE session_v2 (id text PRIMARY KEY, project_id text NOT NULL,
  parent_id text, slug text NOT NULL, directory text NOT NULL, title text,
  version text NOT NULL, …, time_created integer NOT NULL,
  time_updated integer NOT NULL, …);
CREATE TABLE session_message (id text PRIMARY KEY, session_id text NOT NULL,
  type text NOT NULL, seq integer NOT NULL, time_created integer NOT NULL,
  time_updated integer NOT NULL, data text NOT NULL);       -- unique (session_id, seq)
CREATE TABLE session_part (message_id text NOT NULL, session_id text NOT NULL,
  ordinal integer NOT NULL, type text NOT NULL, call_id text,
  time_created integer NOT NULL, time_updated integer NOT NULL,
  data text NOT NULL, PRIMARY KEY (message_id, ordinal));
```

A message's `type` is `user` (`data.text`), `assistant` (`agent`,
`model {id, providerID}`, `tokens {input, output, reasoning, cache
{read, write}}`, `finish`, content items), `synthetic`, `system`,
`skill` (text opencode put before the model), `shell` (a command the
user ran), `compaction`, `idle`, `agent-switched`, `model-switched`,
`location-switched`; `data` is the message less `type` and `id`. An
assistant's content items (`text`, `reasoning`, `tool {id, name, state
{status: streaming|running|completed|error, input, content, metadata,
error}}`) are `session_part` rows by `ordinal`; a row written before the
split keeps them inline in `data.content`. `toolpath-opencode` maps
`user` to a user turn, `assistant` to an assistant turn, `synthetic` /
`system` / `skill` to system turns and the rest to events, in `seq`
order, each chained to the item before it.

An assistant message records the snapshots of its step as `snapshot
{start, end, files}` (`session/message-updater.ts`: `start` when the step
begins, `end` and `files` when it ends; opencode's own turn diff,
`session/diff.ts`, compares a range's first `start` with its last `end`).
They are trees in the same snapshot repository as the older tables'
(`snapshot/<project-id>/<hash(worktree)>`, `snapshot.ts`).
`toolpath-opencode` diffs them exactly as it diffs the older tables' step
snapshots: from the snapshot the previous assistant message ended on
(`end`, else `start`) — this message's `start` for the first, or when the
repository does not hold that snapshot (one written in another
repository) — to this message's last, through the same resolution of the repository from the
session's `project_id` and `directory`.

In both schemas, each file-writing call (`write`, `edit`, `multiedit`,
`patch`, `delete`: `ToolCategory::FileWrite`) is matched to the diff's
change of the file its input names (`filePath`, `file_path` or `path`,
absolute or relative, taken relative to the turn's working directory as
the derived document keys files) and that change is attributed to it
(`tool_id`); a file it names that the diff does not cover (a gitignored
path, no snapshot repository) gets a change from the call alone
(`operation` from the tool: `write` → `add`, `edit` → `update`). Reads,
searches, listings and shell calls make no change of their own; what a
shell command wrote shows in the diff, unattributed.

### Migrated sessions

opencode's one-time migration (`database/v1-migration.bun.ts`,
`transformSession`) copies each older session under the same ids,
`seq` from 0 in `(time_created, id)` order, and keeps the older tables.
The copy is lossy: an assistant message loses its `parentID`, its step
parts (per-step snapshots, reasons and tokens; the first `step-start`
snapshot becomes `snapshot.start`, the last `step-finish` one
`snapshot.end`, `patch` files `snapshot.files`) and its file, agent and
retry parts; a user message's synthetic text parts move to a `synthetic`
message of their own; subtask-only user messages and compaction summaries
are dropped; and when the history calls a tool that was renamed (`bash`,
`task`, `apply_patch`) or whose input changed (`read`, `edit`, `write`,
`skill`) or that was removed (`todowrite`), a `system` notice closes the
copy. Rows the migration adds are named `syntheticID(<row before>)`: the
first 16 characters of that id, then 14 base-62 digits of
`sha256("v1-synthetic:<id>")` (a `:<salt>` is appended on a collision).

So `toolpath-opencode` reads a session both schemas hold from the older
tables, exactly as it read them before the current schema existed, and
reads from the current schema only the rows after the copy: the copy is
every row up to the last one that is either a row whose id the older
tables hold or a row named `syntheticID` of the row before it (all rows
are scanned, so the copy still ends at the migration's own rows if the
older tables have since lost their last copied message). The rows after
it continue from the copy's last row the older tables hold: they chain
to that message's turn (or the last turn before it), and their snapshot
diffs start from the snapshot the last older assistant turn up to there
ended on. A derived document of a migrated session is the one derived
before the upgrade, followed by what was written after it. Any write the
current schema makes to a copied row after the upgrade is not seen (the
older tables keep the row as it was); a revert that removes copied rows
leaves their turns in place, and the rows written after it continue from
the last copied row that survives, so the reverted turns end up as dead
ends. Without the older tables, the copy alone gives the
same file changes as long as each assistant message is one step, as
opencode wrote them (its `start` and `end` are then the snapshots the
older tables' diff was taken between); its conversation steps differ
(no `parentID`, the added rows).

Background work in this schema: a subagent always runs in the
background (its call's result says `The subagent is working in the
background (sessionID: <child>)`, `metadata.sessionID`); a shell command
with `background: true`, or moved there by its timeout, returns
`metadata.shellID` with `metadata.status: "running"`; a job — a Code
Mode script started in or moved to the background (`codemode/job.ts`:
`Script <id> started in the background. …` / `Script <id> is still
running after 2 minutes and moved to the background. …`), an image or
video generation (`tool/plugin/{image,video}-generate.ts`) — returns
`metadata.jobID` with a result saying it went to the background. Each end
is a `synthetic` message whose text opens `<background-result
kind="subagent|shell|codemode|image|video" (sessionID|id)="…" state="completed|error|cancelled|running" …>`
(`running`: a subagent idle with work of its own still going, not an
end); `toolpath-opencode` reads the first such message after a launch
naming its work as the end (`Completed`, `Failed`, `Stopped`). opencode
writes a command or a description into the tag unescaped, so a value may
hold a quote: the work is named by the message's `metadata` (`childID`
for a subagent, `shellID` for a shell command, `jobID` otherwise), which
opencode always writes, falling back to the tag's `sessionID` / `id`; the
state by the tag's `state` (a subagent with work of its own still running
says `running` there and its finished status in `metadata.state`), else
`metadata.state`. Only the attributes before the first value that does
not read are taken (a `>` inside a quoted value does not close the tag). Content items are read part rows first, then
inline content, as opencode's `withParts` does. opencode writes no end
notice when the session that would hear it is torn down, and may not
when it has a revert staged; such work reads as running.

## Watching a session

`toolpath_opencode::ConversationWatcher` polls one session, in the
schema a whole read takes it from, in one read transaction (with a 2 s
busy timeout against opencode's writes). Each row carries
`time_updated` (milliseconds; drizzle's `$onUpdate` stamps it on every
upsert, so a part rewritten in place from `running` to `completed` gets
a new stamp). A poll:

- asks for every message row of the session (`id`, its place, its
  `time_updated`) and every part row (`message_id`, its key in the message
  — `id` in `part`, `ordinal` in `session_part` — and its `time_updated`),
  selecting no `data`, and compares them row by row with the rows the
  poll before read: a row added or deleted, or with another stamp than it
  had, is found whatever the stamp is (stamps are compared only for
  equality, so a row rewritten with an old stamp, or after the clock
  stepped back, is found, and no two writes can cancel out); a message
  gone or parts deleted (a revert) show there too;
- reloads the messages that are new or whose rows or place changed, and
  once more on the next poll each message that changed (a
  second write in the same millisecond keeps a row's stamp), and renders
  them with the same per-message code as a whole read, plus any message
  whose rendering depends on them (a launch a later message ended, a
  snapshot diff starting from a changed snapshot, the item a turn chains
  to).

New turns arrive as `Turn`, changed ones as `TurnUpdated`, turns whose
message is gone as `TurnRemoved`, non-turn items as `Progress`. A poll
that fails keeps nothing it read.

Cost: two queries per schema per poll, walking the session's message
and part rows through their `session_id` indexes and reading each row's
key and `time_updated` (they precede `data`, so no `data` page is read):
page walks over the session, decoding no JSON, as the stamp filter they
replace did. A message whose rows match is compared in place, without
copying a row; the rows opencode copied from the older tables, which a
migrated session reads from those, are skipped the same way. On 2,000 messages of 25 parts (`tests/watcher_bench.rs`,
release, minimum of 50 polls) an idle, streaming or appending poll
takes 8.5–13 ms in the older schema and 15–20 ms in the current one on a
busy laptop: the same, within its noise, as the fingerprint of per-message
counts and sums it replaces (10–14 and 14–19 ms). An idle poll reloads no
message. Between polls the watcher keeps a small record per message, not
the turns; for each part row, two integers (`ordinal`, stamp) in the
current schema, its `id` and a stamp in the older one.

Limit: a write that leaves a row with the key and stamp it had (a second
write to the row in the same millisecond: an update, or a delete and an
insert under the same key) is not seen by the comparison. Reading each
changed message once more on the next poll catches it, unless the second
write commits after that next poll began; then the turn stays as it was
until the message's next write.

## What a `toolpath-opencode` provider needs

Minimum viable mapping, if we follow the Pi-style approach (build a
`ConversationView` and hand to `toolpath_convo::derive_path`):

| opencode construct | `toolpath-convo` mapping |
|---|---|
| `session.id` | `ConversationView.id` |
| `session.directory` + `project.worktree` | `Turn.environment.working_dir`, `path.base.uri` |
| `project.id` (first-root-commit SHA) | `path.base.ref_str` (stable-enough) |
| User `message` | `Turn { role: User }` |
| Assistant `message` | `Turn { role: Assistant, model: modelID }` |
| `user.system` | `Turn { role: System }` or `ConversationEvent` |
| `reasoning` part | `Turn.thinking` (plaintext — safe to render) |
| `text` part | appended to `Turn.text` |
| `tool` part (state: completed) | `Turn.tool_uses[] { input, result: state.output }` paired via `callID` |
| `tool` part (state: error) | same, with `result.is_error = true`, `result.content = state.error` |
| `step-start` / `step-finish` | attach `snapshot` SHA to the turn for file-artifact reconstruction |
| `patch` part | file-artifact sibling `ArtifactChange.raw` from `git diff <from> <to>` |
| `step-finish.tokens` | `Turn.token_usage` (delta) + summed into `ConversationView.total_usage` |
| `subtask` part | `Turn.delegations[]`, with sub-session linked via `session.parent_id` |
| `task` tool part completed with `metadata.background: true` | `ToolInvocation.background` (running); ended by a later synthetic `<task … state="completed\|error">` user text part |
| `compaction` part | `ConversationEvent { event_type: "part.compaction" }` |
| `retry` part | `ConversationEvent { event_type: "part.retry" }` |
| `todo` row | `ConversationEvent { event_type: "todo" }` or top-level path meta |
| unknown part `type` | `ConversationEvent` preserving the raw payload |

For **file-change fidelity** we don't need any diff reconstruction
from tool output: the snapshot git repo carries both endpoints of
every step. Walk the session's parts in order, collect the
`(prev-snapshot, this-snapshot)` pairs, and emit `ArtifactChange`
entries with `raw` set to
`git diff <prev> <this> -- <file>` and `structural` carrying
the per-file add/update/delete classification from
`git diff --name-status`.

For **byte-equivalent round-trip** at the SQL layer, treat
`message.data` and `part.data` as opaque JSON strings; don't
re-canonicalize. Upstream uses
[Zod](https://zod.dev) with `z.record(z.string(), z.any())` catch-alls
on the provider-metadata fields, so novel vendor extensions already
survive by construction.

## References

- opencode site: <https://opencode.ai>
- opencode repo: <https://github.com/anomalyco/opencode>
  (default branch: `dev`)
- Session / message / part Zod schemas:
  <https://github.com/anomalyco/opencode/blob/dev/packages/opencode/src/session/message-v2.ts>
- Drizzle table definitions:
  <https://github.com/anomalyco/opencode/blob/dev/packages/opencode/src/session/session.sql.ts>
- Project ID derivation:
  <https://github.com/anomalyco/opencode/blob/dev/packages/opencode/src/project/project.ts>
- Project table schema:
  <https://github.com/anomalyco/opencode/blob/dev/packages/opencode/src/project/project.sql.ts>
- Snapshot subsystem (git-backed):
  <https://github.com/anomalyco/opencode/blob/dev/packages/opencode/src/snapshot/index.ts>
- ID format + prefixes:
  <https://github.com/anomalyco/opencode/blob/dev/packages/opencode/src/id/id.ts>
- Global path resolution (XDG):
  <https://github.com/anomalyco/opencode/blob/dev/packages/opencode/src/global/index.ts>
- Tool handlers:
  <https://github.com/anomalyco/opencode/tree/dev/packages/opencode/src/tool>
