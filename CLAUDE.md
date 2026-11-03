# CLAUDE.md

## What is this project?

Toolpath is a format for artifact transformation provenance. It records who changed what, why, what they tried that didn't work, and how to verify all of it. Think "git blame, but for everything that happens to code, including the stuff git doesn't see."

Three core objects: **Step** (a single change), **Path** (a sequence of steps, e.g. a PR), **Graph** (a collection of paths, e.g. a release). Steps form a DAG via parent references. Dead ends are implicit -- steps not on the ancestry of `path.head`.

## Repository layout

```
Cargo.toml                      # workspace root (edition 2024, resolver 2)
crates/
  toolpath/                     # core types, builders, serde, query API
  toolpath-convo/               # provider-agnostic conversation types, traits, and ConversationView -> Path derivation
  toolpath-git/                 # derive from git repos (git2)
  toolpath-github/              # derive from GitHub pull requests (REST API)
  toolpath-claude/              # derive from Claude conversation logs
  toolpath-gemini/              # derive from Gemini CLI conversation logs
  toolpath-codex/               # derive from Codex CLI rollout files
  toolpath-copilot/             # derive from + project to GitHub Copilot CLI session logs (preview)
  toolpath-opencode/            # derive from opencode SQLite databases
  toolpath-cursor/              # derive from Cursor (IDE) state.vscdb bubble store
  toolpath-pi/                  # derive from Pi (pi.dev) agent session logs
  toolpath-dot/                 # Graphviz DOT rendering
  toolpath-md/                  # Markdown rendering for LLM consumption
  path-cli/                     # unified CLI (binary: path)
  toolpath-cli/                 # deprecated shim that re-exports path-cli (excluded from the workspace; see below)
  pathbase-client/              # progenitor-derived client for the Pathbase HTTP API
                                # (spec at crates/pathbase-client/openapi.json; refresh via scripts/refresh-pathbase-openapi.sh)
.claude-plugin/
  marketplace.json              # Claude Code plugin marketplace (add with `/plugin marketplace add empathic/toolpath`)
plugins/
  claude-code/                  # Claude Code plugin "path": /path:share + /path:query, bundles the CLI
docs/agents/formats/            # format references for the agent on-disk formats we derive from
schema/toolpath.schema.json     # JSON Schema for the toolpath format
examples/*.json                 # example documents (step, path, graph)
RFC.md                          # full format specification
FAQ.md                          # design rationale, FAQ, and open questions
```

## Dependency graph

```
path-cli (binary: path)
 ├── toolpath           (core types)
 ├── toolpath-convo   → toolpath (conversation abstraction + shared derivation)
 ├── toolpath-git     → toolpath
 ├── toolpath-github  → toolpath
 ├── toolpath-claude  → toolpath, toolpath-convo
 ├── toolpath-gemini  → toolpath, toolpath-convo
 ├── toolpath-codex   → toolpath, toolpath-convo
 ├── toolpath-copilot → toolpath, toolpath-convo  (preview)
 ├── toolpath-opencode → toolpath, toolpath-convo
 ├── toolpath-cursor  → toolpath, toolpath-convo
 ├── toolpath-pi      → toolpath, toolpath-convo
 ├── toolpath-dot     → toolpath
 └── toolpath-md      → toolpath

pathbase-client      (no toolpath deps; built from crates/pathbase-client/openapi.json)

toolpath-cli (deprecated shim, binary: path)
 └── path-cli
```

## Build and test

```bash
cargo build --workspace
cargo test --workspace
cargo clippy --workspace -- -D warnings
```

Those three commands are the inner loop, not the gate. Before a branch is called ready for review, run the full gate set. It is the same script CI's `ci` job runs, so a subset of it proves nothing about CI:

```bash
scripts/quality_gates.sh          # or: just ci; --verbose streams each gate's output
```

Requires Rust 1.85+ (edition 2024). Pinned to 1.94.0 via `rust-toolchain.toml`.

## CLI usage

The binary is called `path` (package: `path-cli`; the older `toolpath-cli` package is a deprecated shim that still installs the same binary for users running `cargo install toolpath-cli`).

The top-level surface is the porcelain (`show`, `share`, `sync`, `resume`, `query`, `kind`, `auth`, `config`, `haiku`). Lower-level building blocks live under `path p …` (plumbing): `p list`, `p import`, `p export`, `p cache`, `p render`, `p merge`, `p validate`, `p derive`, `p project`, `p incept`, `p track`, `p query` (graph traversal: `ancestors`). The old top-level spellings of the plumbing commands were removed in 0.10.0 — no alias, no shim.

```bash
# Plumbing: import from external formats into the local toolpath cache
# (~/.toolpath/documents/). claude/gemini/pi are project-keyed (--project),
# codex/opencode/cursor are session-keyed (--session).
cargo run -p path-cli -- p import git --repo . --branch main
cargo run -p path-cli -- p import github https://github.com/owner/repo/pull/42
cargo run -p path-cli -- p import claude --project /path/to/project
cargo run -p path-cli -- p import codex --session <uuid>
cargo run -p path-cli -- p import pathbase <pathbase-url-or-owner/repo/slug>
cargo run -p path-cli -- p import claude --project . --no-cache | path p render md --input -

# Share an agent session to Pathbase (interactive picker, single-shot)
cargo run -p path-cli -- share
cargo run -p path-cli -- share --harness claude --session <session-id> --project /path/to/project

# Periodic upload: one `share --all` pass over the [sync] scope, on a timer
cargo run -p path-cli -- sync install      # at a terminal: asks for directories, harnesses, interval; offers login; confirms
cargo run -p path-cli -- sync install --project-under ~/work --interval 15m   # or --all; --harness, --force, --no-load
cargo run -p path-cli -- sync              # one pass (what the timer runs); --verbose for a line per session
cargo run -p path-cli -- sync status       # installed?, interval, scope, last pass
cargo run -p path-cli -- sync uninstall    # removes the agent/timer, keeps [sync] and the records

# Resume a Toolpath document into a coding agent (interactive harness picker)
cargo run -p path-cli -- resume <pathbase-url-or-shorthand-or-file-or-cache-id>
cargo run -p path-cli -- resume <input> --harness claude -C /path/to/project

# Plumbing: export to external formats. <ref> is a cache id or a file path;
# --project writes into the harness's real on-disk store, --output to a file.
cargo run -p path-cli -- p export claude --input <ref> --project /tmp/sandbox
cargo run -p path-cli -- p export pathbase --input <ref>

# Plumbing: manage the cache
cargo run -p path-cli -- p cache ls
cargo run -p path-cli -- p cache rm <cache-id>
cargo run -p path-cli -- p cache sync                # ingest new/changed sessions from every harness
cargo run -p path-cli -- p cache sync claude codex --project-under ~/work/proj  # scope by type and project subtree

# Inspect / analyze
cargo run -p path-cli -- p render dot --input doc.json
cargo run -p path-cli -- p render md --input doc.json --detail full
# Query the whole local cache with a jaq (jq) filter over wrapped steps.
# Queries auto-sync their scope first; --no-sync opts out.
cargo run -p path-cli -- query 'map(select(.dead_end)) | map(.step.id)'
cargo run -p path-cli -- query --source claude 'map(select(any(.change[].structural.token_usage; .input_tokens > 50000)))'
cargo run -p path-cli -- query --input doc.json 'map(select(.step.actor | startswith("agent:")))'
cargo run -p path-cli -- kind agent-coding-session     # print a kind's schema; bare `kind` lists them
cargo run -p path-cli -- p query ancestors --input doc.json --step-id step-003
cargo run -p path-cli -- p merge doc1.json doc2.json --title "Combined"
cargo run -p path-cli -- p list claude --format tsv  # any provider; tsv is one session per line, fzf-friendly
cargo run -p path-cli -- show claude --project /path/to/project --session <session-id>  # markdown summary; used by fzf preview
cargo run -p path-cli -- p track init --file src/main.rs --actor "human:alex"
cargo run -p path-cli -- p validate --input doc.json
cargo run -p path-cli -- auth login   # also: status, whoami, logout
cargo run -p path-cli -- config edit  # $VISUAL/$EDITOR on ~/.toolpath/config.toml, validated after
```

The **cache** at `~/.toolpath/documents/<cache-id>.json` is the single landing zone for every `import` (and for `import pathbase` downloads). Cache id is `<source>-<inner-id>` — e.g. `claude-abc123`, `git-main` (Pathbase paths key on `<owner>-<repo>-<slug>`, anon paths on `anon-pathstash-<uuid>`). Files are `0600`, parent directory `0700`. `$TOOLPATH_CONFIG_DIR` overrides the root. Imports error on cache hit (`--force` overwrites); `--no-cache` sends the JSON to stdout for shell composition. `p cache sync` fills the cache incrementally from the installed agent harnesses (see "Things to know") and always overwrites what it re-derives.

`path auth login` prints `<base>/auth/cli`; the user logs in there and pastes the 8-character code back, which the CLI redeems (`POST /api/v1/auth/cli/redeem`) for a bearer token stored at `~/.toolpath/credentials.json` (`0600`, enforced on every write; `$TOOLPATH_CONFIG_DIR` overrides). The file holds one login per server, keyed by lowercased `scheme://host[:port]` under `sessions`; its top-level `url`/`token`/`user` stay the most recent login, which is what binaries before 0.30.0 read. Login uses `--url`, then `$PATHBASE_URL`, then `https://pathbase.dev`; every other command resolves `--url`, then `$PATHBASE_URL`, then the most recent login, then `https://pathbase.dev` (`cmd_pathbase::resolve_session_url`), and sends only the token stored for that server (`load_session_for`) — never another server's. The redeem endpoint (`operationId: cli_redeem`) is in `crates/pathbase-client/openapi.json`, so the progenitor-derived `pathbase-client` generates it and `cmd_pathbase.rs` calls `client.cli_redeem(&body)` like any other operation — nothing about the auth flow is hand-rolled.

## Key conventions

- Actor strings follow the pattern `type:name` (e.g. `human:alex`, `agent:claude-code`, `tool:rustfmt`)
- Artifact keys in `change` are URLs; bare paths are relative to `path.base`
- Change perspectives: `raw` (unified diff) and `structural` (AST-level operations)
- The `meta` object is always optional; minimal documents need only `step` + `change`
- IDs must be unique within their containing scope (steps within a path, paths within a graph)

## Testing

Tests live alongside the code (`#[cfg(test)] mod tests`); provider crates also have integration tests in `tests/`, and `path-cli` carries the cross-cutting suites (cross-harness conformance matrix at `crates/path-cli/tests/cross_harness_matrix.rs`, pathbase mock-server tests, cache-sync fixtures, query-planner streamed-equals-slurp checks). `cargo test --workspace` runs everything except the `toolpath-cli` shim (which has no tests).

- Live end-to-end check against a real Pathbase deployment: `scripts/test-pathbase-live.sh <url>` (anon round-trip in a sandboxed config dir; plus an authed pathstash round-trip if you're logged into that URL)
- Validate example documents: `for f in examples/*.json; do cargo run -p path-cli -- p validate --input "$f"; done`

## Feature flags

- `toolpath-claude` has a `watcher` feature (default: on) gating `notify`/`tokio` dependencies for filesystem watching
- `toolpath-gemini` has a `watcher` feature (default: on) gating the polling-based `ConversationWatcher` module
- `toolpath-codex`, `toolpath-copilot`, `toolpath-opencode`, `toolpath-cursor` and `toolpath-pi` ship their `watcher` module unconditionally (it needs no dependency the crate lacks)
- `path-cli` has `embedded-picker` (default: on; the skim picker) and `resume-remote` (default: off) gating the `p export claude` flags `--content-addressed-session-id` and `--cwd`, `path resume --remote`, `--dry-run`, and `--no-attach`, `p import claude --remote`, and the code behind them (`crates/path-cli/src/claude_session.rs`, `crates/path-cli/src/cmd_export/remote_session.rs`, `crates/path-cli/src/ssh.rs`, `crates/path-cli/src/cmd_resume/remote.rs` and `crates/path-cli/src/cmd_import/remote.rs` and their `.sh` scripts); the `russh` and `shlex` dependencies are optional on it; `scripts/resume-remote.sh` builds with it. Every gate pairs the feature with the targets the code builds on, and none of them includes emscripten: the feature has no effect on the wasm build. Test both states: `cargo test -p path-cli` and `cargo test -p path-cli --features resume-remote`.

## Desktop app

The Tauri 2 desktop GUI lives in the private [pathbase](https://github.com/empathic/pathbase) repo as `pathbase-app`. It consumes the toolpath crates via git/crates.io deps. Don't look for it in this workspace — it was moved out when Pathbase went closed-source.

## Versioning and release checklist

When changing a crate's public API (new types, new trait impls, new public methods, new dependencies), bump its version. For pre-1.0 library crates, cargo treats the **z** position of `0.y.z` as the compatible slot: bug fixes *and additive changes* bump patch (`0.6.0` → `0.6.1`, so `^0.6` consumers like pathbase-app pick them up for free); bump minor only for potentially-breaking changes. `path-cli` is the app, not a library — it bumps minor per feature.

**Every version bump must update all of the following:**

1. **`crates/<name>/Cargo.toml`** — the crate's own `version` field
2. **`Cargo.toml`** (workspace root) — the `[workspace.dependencies]` entry for that crate
3. **`site/_data/crates.json`** — the `version` field for the crate's entry
4. **`CHANGELOG.md`** — add a new section at the top with the version and changes

**When adding a new crate**, also update:

5. **`Cargo.toml`** (workspace root) — add to `members` and `[workspace.dependencies]`
6. **`CLAUDE.md`** — repository layout, dependency graph
7. **`README.md`** — workspace listing
8. **`site/_data/crates.json`** — add a full entry (name, version, description, docs, crate, role)
9. **`site/pages/crates.md`** — dependency diagram
10. **`scripts/release.sh`** — add to `ALL_CRATES` array and the correct tier in the publish section
11. **Crate README** — create `crates/<name>/README.md` and wire it into lib.rs via `#![doc = include_str!("../README.md")]`

**Release script** (`scripts/release.sh`) publishes in dependency order:
- Tier 1: `toolpath` (no workspace deps)
- Tier 2: `toolpath-convo`; then the provider/render crates
- Tier 3: `path-cli`
- Tier 4: `toolpath-cli` (deprecated shim; ships only the `path` binary)

The `toolpath-cli` shim lives **outside** the workspace (`exclude = ["crates/toolpath-cli"]` in the root `Cargo.toml`): both it and `path-cli` produce a binary literally named `path`, and cargo can't write two bin targets to the same workspace `target/debug/path`. Consequently `cargo build/test --workspace` and `cargo run -p toolpath-cli` **do not** include it — use `--manifest-path crates/toolpath-cli/Cargo.toml`. The release script special-cases it.

Build the site after changes: `cd site && pnpm run build` (should produce 12 pages).

## Things to know

Format references for the agent on-disk formats live at `docs/agents/formats/` — Claude Code gets twelve focused docs at `docs/agents/formats/claude-code/`; single-file references cover codex, gemini, opencode, cursor, and copilot-cli. **Keep them in sync with their derive crates.** Details below are limited to what you need before opening those docs or the code.

### Core types

- `PathOrRef::Path` is `Box<Path>` to avoid a large enum variant size difference.
- Shared derivation: `toolpath-convo` provides the provider-agnostic `ConversationView → Path` mapping (`toolpath_convo::derive_path`). New conversation providers build on it rather than re-implementing the mapping.
- Provider extras: `Turn.extra` and `WatcherEvent::Progress.data` use provider-namespaced keys (e.g. `extra["claude"]`, `extra["gemini"]`) so trait-only consumers can reach provider metadata without importing provider types.
- Path kinds: `PathMeta.kind` is an optional URI naming a hosted kind spec; URIs are immutable and semver-versioned. The only one defined is `https://toolpath.net/kinds/agent-coding-session/v1.1.0` (`toolpath::v1::PATH_KIND_AGENT_CODING_SESSION`); every conversation → `Path` derivation sets it. Spec sources: `site/kinds/<name>/<version>/{index.md,schema.json}` (schema.json symlinks into `crates/path-cli/kinds/`, which `p validate` bundles). RFC section: "Document Kind".

### Token accounting (kind v1.1.0)

- Two optional keys on `conversation.append`/`Turn`: `token_usage` is the total for a provider message, stamped on the message group's final step (`Σ` over a path = session total); `attributed_token_usage` is a step's own attributed spend, populated only where the source genuinely reports per-step spend. `Turn.group_id` groups the steps of one message (remainder = group total − Σ attributed, computed not stored).
- Hard rules: never stamp a cumulative counter, a repeated message total, or zero-filled placeholders onto a step. Claude's per-line `usage` is a cumulative streaming snapshot, not a per-block cost — take the field-wise-max group total and never derive attribution from it. Codex must difference the cumulative `total_token_usage`, never sum `last_token_usage` (re-emitted stale). pi/opencode decode all-zero wire counters as `None`.
- `breakdowns` is an optional decomposition of a top-level class into sub-classes (e.g. `breakdowns["output"]["reasoning"]`). Informational only — **never summed into any total**; invariant `Σ(inner) ≤ parent`; omitted when empty. Gemini and OpenCode fold reasoning tokens into `output_tokens` and record this breakdown (projectors un-fold on the reverse path); Codex differences `reasoning_output_tokens`; Claude reports no breakdown.

### Providers

- Data locations: claude `~/.claude/projects/` (JSONL); gemini `~/.gemini/tmp/<project>/chats/` (project slot is a friendly name or a path SHA-256; sub-agents in sibling UUID dirs); codex `~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl` (date-bucketed, not project-keyed); copilot `~/.copilot/session-state/<id>/events.jsonl` (`COPILOT_HOME` overrides; global, not project-keyed); opencode `~/.local/share/opencode/opencode.db` (read-only SQLite); cursor `state.vscdb` global SQLite under the Cursor app-support dir; pi `~/.pi/agent/sessions/` (tree in a single file, preserved as a DAG).
- `toolpath-claude` follows session chains by default — Claude Code rotates JSONL files on continuation while the chain keeps its oldest segment's id. `read_conversation` merges segments, `list_conversations` returns chain heads, `session_chain` resolves a chain oldest-first; `read_segment`/`list_segments` for single-file access; `ChainIndex` makes it incremental.
- `toolpath-gemini` folds sibling sub-agent files into `DelegatedWork` with populated `turns`; `toolpath-claude` sub-agent turns live in separate session files and stay empty.
- Background work: `ToolInvocation.background: Option<BackgroundWork>` is work a call left running after it returned (a subagent launched in the background, a background command), filled in by providers whose `reports_background_work()` is true: `toolpath-claude` (`src/background.rs`: receipts, `<task-notification>` ends from user entries and `queued_command` attachments, `TaskStop`, monitor expiry), `toolpath-codex` (`src/background.rs`: yielded `exec` cells ended by `wait`, unified-exec processes ended by `write_stdin`, subagents from `SubAgentActivity` items, `FINAL_ANSWER` `inter_agent_communication` lines, v1 `wait_agent`/`close_agent`), `toolpath-gemini` (`src/background.rs`: background shell commands, ended by a `[Background command completed …]` note when the CLI writes one; delegation is synchronous) and `toolpath-opencode` (older schema: background `task` runs, ended by the synthetic `<task … state=…>` message; current schema: subagents, background shell commands and jobs, ended by a `synthetic` `<background-result …>` message). Pi, Cursor and Copilot report `false`. Each provider runs one fold for the whole read and the watcher. Running means no end recorded; consumers scope by `started_at`. Not carried into a derived `Path`.
- Watchers: every provider crate has a `ConversationWatcher` (`src/watcher.rs`) implementing the `toolpath_convo::ConversationWatcher` trait. Each keeps the turns that can still change and emits `TurnUpdated` for late results, launches and ends (including for turns `skip_existing` skipped) and `TurnRemoved` for a turn the source no longer has (a reverted opencode message, a deleted Cursor bubble, a Pi/Copilot file rewritten without it, a Gemini chat rewritten without it), so a consumer adding, replacing and dropping turns by id holds what a whole read gives. Every crate but `toolpath-claude` checks that after every write in `tests/watcher_agreement.rs`; Claude's is checked in `tests/background_work.rs` and the watcher unit tests. JSONL stores (codex, pi, copilot) read only the complete lines past a byte offset; opencode reads the session's message and part rows' keys and `time_updated` (per-session scans, no `data` decoded), compares them row by row with the last poll's (equality only, so an added, deleted or restamped row is seen whatever the stamp; the one blind spot is a same-millisecond rewrite keeping its stamp and committed after the next poll began) and reloads only messages whose rows or place changed, and each changed one once more on the next poll; cursor re-reads the composer header and the bubble keys and sizes, then only new, resized or unfinished bubbles; gemini re-reads the session as a whole read does (its chat JSON is rewritten whole).
- `BackgroundWork::end_recording` (`Recorded` default, `Unknown`) says whether the transcript will record the end: Claude, opencode's current schema and Codex v2 subagents `Recorded`; opencode's older-schema background `task` runs `Unknown` (a cancelled run's end is never written); Codex `exec` cells, unified-exec processes and v1 agents `Unknown` (written only if the model asks again); Gemini background shell commands `Recorded` when the chat holds a completion note outside an assistant turn (it shows the process that wrote it had ends on; a resumed chat can span processes, so scope by `started_at`), else `Unknown` (the end is written only under a `tools.shell.backgroundCompletionBehavior` the chat does not name; settings files are not read). `is_running()` needs `Recorded`; `may_be_running()` is any work with no end.
- `toolpath-opencode` reads both opencode schemas: `session_v2`/`session_message`/`session_part` (current releases; `src/v2.rs`) and `session`/`message`/`part`. A session one schema holds is read from it; a session both hold (opencode's migration copies it lossily and keeps the older tables) is read from the older tables, then from the current schema for the rows after the copy (`v2::copy_of`: older ids and the migration's `syntheticID` rows), continuing from the copy's last row the older tables hold. Both schemas' snapshot diffs go through `provider::turn_mutations`, which attributes the diff's change of a file to the `FileWrite` call that names it. Load, list, the watcher and `derive::derive_session` (path-cli's import, share, show and cache sync) read either; the typed `read_session`, `derive_path` and the projector are older-schema only.
- `toolpath-copilot` is a **preview** provider over a reverse-engineered `events.jsonl` schema; the reader is deliberately tolerant of shape variations and preserves unknown events. It is wired both directions: forward (`p import/list/show copilot`, `share`) and reverse via `CopilotProjector` (`p export copilot`, `resume` — writes `session-state/<id>/` plus a `session-store.db` row, only ever INSERTing a fresh id). The real `copilot --resume` loader is strict; its writer contract is documented in `docs/agents/formats/copilot-cli/writing-compatible.md` — follow it exactly.
- File-change fidelity varies: codex and copilot embed real diffs/file content in the session log, so derived paths get a true `raw` perspective; opencode diffs a sibling snapshot git repo via `git2`, falling back to structural-only changes for gitignored paths; cursor round-trips numeric tool-dispatch ids via `TOOL_TABLE` so projector-written composers render correctly in Cursor.app (the cursor-agent CLI's separate protobuf store is not parsed).
- `ConversationMetadata`/`SessionMeta` for claude/gemini/pi expose `first_user_message: Option<String>` (cheap, populated during the metadata pass) — used by pickers and any "list sessions by topic" surface.

### CLI behaviors

- Interactive pickers: `p import <provider>` auto-launches a fuzzy picker when TTY and no `--session`. Backend: external `fzf` if present, else the embedded skim picker (`embedded-picker` default feature, `crates/path-cli/src/skim_picker.rs`). Multi-select produces a `Graph`; single-select a `Path`. No usable backend falls back to most-recent (with `--project`) or prints the manual recipe. `p list <provider> --format tsv` is the machine-readable surface; the trailing column carries `first_user_message`.
- `path share` is the one-shot `p import <harness> | p export pathbase`: probes installed harnesses, aggregates sessions into one picker ranking current-directory sessions first; `--harness`/`--session`/`--project` skip the picker; pathbase flags match `p export pathbase`. When the sync manifest shows the picked session unchanged (`sync::fresh_cache_id`), it uploads the cached doc instead of re-deriving. Uploads carry the same full derivation as local projection — no egress stripping.
- Streamed upload: an authed upload whose serialized document is over `BATCH_BUDGET` (4 MiB, `cmd_pathbase.rs`) goes through `graphs_post_streamed` instead of the single `graphs_post`: create the graph with `paths: []`, then per inline path pack `Path::to_jsonl_writer` lines into batches of at most the budget (`pack_batches`, a pure function) — batch 1 to `POST …/graphs/{id}/paths` (response carries the server `path_id`), the rest to `POST …/graphs/{id}/paths/{path_id}/steps`. The batches concatenate back to the writer output, nothing is added; a step's `Signature` lines stay with it; `PathOpen`/`ActorDef` lines stay with the first step; an oversized step goes alone; steps are reordered parents-first only when a child precedes its parent. Transport errors and 5xx retry up to 3 times with backoff; any other failure deletes the graph (best effort) and returns the error. Anonymous uploads, documents at or under the budget, and documents with a `$ref` entry or a step-less path stay on the single request. A `404`/`405` on a path's first batch means the server does not serve the batch routes: delete the empty graph, print a note, and fall back to the single `graphs_post` with the full document (no fallback on any other status or on later batches). The batch requests are sent with reqwest directly (`BatchClient` in `cmd_pathbase.rs`: 30 s connect and 120 s read timeouts rather than a total deadline, `Content-Type: application/x-ndjson`, URLs built with `pathbase_client::encode_segment`) because the generated client drops the status of a response whose body it cannot decode and the fallback keys on that status; `crates/pathbase-client/build.rs` still maps `application/x-ndjson` to `text/plain` so the operations generate, and makes `Graph.mutability` optional so an older server's graph response decodes (the committed spec is the server's).
- Share also resolves a **configured share remote** from the session's own directory (the project for path-keyed harnesses, the recorded cwd otherwise — via the doc's `path.base` when no `--project` is in play): `crates/path-cli/src/share_config.rs` checks `~/.toolpath/config.toml` `[[project]]` rules. A rule selects by `dir` (subtree match, `~/`-expandable, most specific wins), by `origin` (the `owner/name` of the enclosing repository's `origin` remote, case-insensitive, first match wins), or by both, which must both hold; a rule with neither selector is a config error. Any matching `origin` rule beats every `dir` rule — identity over location — and the repository is looked up at most once per resolve, only when some rule asks for it. `dir` is pure path logic and so still matches a deleted checkout; `origin` needs the checkout to exist and in exchange follows a repo that moved, was renamed, or is checked out elsewhere, and covers every worktree without naming one. `remote` = bare `owner/name` or a canonical Pathbase repo web URL `https://<host>/u/<owner>/<name>`, which also carries the server — the URL scheme is the extension point for future backends, unknown schemes rejected. Precedence: `--repo` flag > config > `<you>/pathstash`; `--url` beats a URL remote's embedded server. A resolved remote prints `Sharing to <remote> (<origin>)`; hitting one while logged out errors with a `path auth login` hint (no silent anon fall-through), and explicit `--anon` opts out of the mapping. Both sides of the subtree match are prefix-canonicalized (longest existing ancestor resolved, tail re-appended) so macOS `/var`→`/private/var` and deleted checkouts still match. A repo-tracked `.toolpath.toml` is deliberately **not** consulted — a committed file redirecting other users' uploads needs a first-use consent flow (issue #179).
- `path resume` with no input opens a terminal UI: a ratatui page over the agent sessions in the document cache, for every harness. It syncs the cache first (every harness type, no progress line), then reads each cached document the manifest names and takes a row from it (`tui/rows.rs`): the title (`path.meta.title`, as the document holds it), the directory (`path.base.uri`), and the first and last step times; a document with no agent step is no row. The page (`tui/landing.rs`) groups the sessions by project, the current directory first, then newest first, with the 5 newest rows per project and a `… N more` line that Enter expands; time-window tabs (`t`: today, yesterday, this week, 7 days, local time, each running to now; default yesterday) choose the sessions; lanes over the window show each project's sessions as bars. `/` opens a substring filter over title and directory that shows matches from every window. Enter on a row resumes through `path resume <cache id>`: in the source harness when it is installed (else the harness picker), in the session's own directory when it exists (`-C` names the directory for every resume). The UI sits behind the `Chooser` trait (`TerminalChooser`; `FixedChooser` for a headless test). Functional core, imperative shell: `tui/model.rs` (state, `Key`, `Effect`, `update`), `tui/landing.rs`, and `tui/view.rs` (the toolkit-neutral `Screen`) have no IO and no ratatui types; `tui/mod.rs`, `tui/rows.rs`, and `tui/draw.rs` own the cache reads, the terminal, the key mapping, and the resume.
- `path resume <input>` is the inverse: accepts a Pathbase URL, `owner/repo/slug` shorthand, local file, or cache id; validates a single agent-bearing `Path`; opens a harness picker (pre-selecting `path.meta.source` when installed; `--harness` skips); projects the session into the harness's on-disk layout under `-C/--cwd` (default: shell cwd) through `crates/path-cli/src/projection/<harness>.rs`, the module `p export <harness> --project` also writes through, and `execvp`'s the harness's resume command (spawn-and-wait on Windows).
- `path resume <input> --remote <dest>` (behind the `resume-remote` feature; Claude only; `user@host`) resumes on an ssh host under tmux: `crates/path-cli/src/cmd_resume/remote.rs` runs two read-only probes, prints the plan (`--dry-run` stops there), uploads the session only when the remote lacks the file, launches `claude -r <id>` in a detached tmux session named `path-<first 8 of the ID>`, and attaches this terminal to it over a PTY channel (raw mode, resize forwarding, tmux's exit status passed through); without `--dry-run` the command needs a TTY on stdin and stdout, unless `--no-attach`, which ends after the launch and prints the `ssh -t` attach command on stdout for a caller with no terminal (an agent tool call, a script). Arguments after `--` are appended to the remote `claude -r <id>`, quoted into the same shell string tmux runs. `--session <id>` names a Claude session in the local project directory (`--project`, default: the current directory) in place of `<input>`, the way `share` and `p import claude` name one, and the document is derived from the session on disk; the derived text hashes to the same remote ID `p import claude --no-cache` would give. A live tmux session or a present session file is used as is, never overwritten. The launch sets `remain-on-exit failed` (tmux 3.2 or later), so a claude that exits non-zero leaves a dead pane whose error the attach shows; the probe reports the session and whether its pane is dead, and a dead session is killed before the next launch. With `--remote`, `-C` is the remote project directory (default: the local project directory, the cwd unless `--project` names it, with the local home swapped for the remote home); the session ID is the content-addressed hash of the document text. Every remote command goes through `RemoteCommand` (a shell-quoted argv, or a constant `sh` script next to the module that takes its values as positional parameters); never interpolate into shell text. Probe facts are `TP_<NAME>=<value>` lines; a yes-or-no fact is `yes` or `no` and any other value errors.
- `p import claude --remote <dest> --session <id> [-C <remote-dir>] [--project <local-dir>]` (behind the `resume-remote` feature) is the pull-back: `crates/path-cli/src/cmd_import/remote.rs` probes the remote home, lists the remote slug directory (each file's stem, size, and first `sessionId`), resolves the session chain from that listing with `toolpath_claude::resolve_chain_with_map`, fetches each segment with one `cat`, lands them in a temporary directory shaped like `~/.claude`, and derives from there. The document is rooted at the local project directory and records the destination and remote directory under `path.meta.remote`; its manifest record carries no path or stamp, so sync skips the session while no local session carries its ID, and a local session with that ID (`path resume` of the document creates one) wins on the next sync. The remote runs no `path`. `-C` defaults to the local project directory with the local home swapped for the remote home, as for `resume --remote`; `claude_session.rs` owns that swap for both.
- `path query` plans before it scans: `crates/path-cli/src/query/plan.rs` classifies the jaq filter into `PerFileStream` (element-wise, print as you go), `Decompose` (algebraic aggregation with a derived combine), or `Slurp` (the always-correct whole-array fallback). Recognition is conservative so **the planner never changes an answer**; `query/filter.rs` tests assert streamed output equals slurp byte-for-byte. Execution is parallel (`mod.rs::execute_plan`/`for_each_file`): `PerFileStream`/`Decompose` run the whole per-file pipeline (parse → wrap → filter → render/pack) on rayon workers in chunks — partials cross threads as compact JSON bytes since jaq `Val`s are `Rc`-based — while `Slurp` parallelizes only parse/wrap; output stays byte-identical to a sequential scan (ordering, warnings, error precedence), and the emscripten build stays fully sequential. `TOOLPATH_QUERY_EXPLAIN=1` prints the chosen plan; there is no user-facing flag. Caveat: a streamed top-N matches slurp's ranking, but boundary ties may resolve to different rows.

### Cache sync

- `p cache sync [types…]` incrementally ingests artifacts into the cache. Engine in `crates/path-cli/src/sync/` (`engine.rs` loop + `SyncObserver`, `sources.rs` per-provider `ArtifactSource` impls); artifact model in `src/artifact.rs`; progress UI in `cmd_cache.rs`.
- Change detection is **stat-level** (source mtime+size, or DB row updated-at) — a no-op sync reads no session bodies. Claude stamps the *whole session chain* (max segment mtime + summed sizes) because appends land in the newest segment, not the chain head.
- Manifest at `~/.toolpath/manifest.json`: artifact type → id → `{path?, cache_id, modified?, size?, synced_at}`. Atomic temp+rename writes, advisory lock with read-merge-save, checkpointed every 10 writes — concurrent invocations union their records, and an interrupted run keeps what it derived (derives run newest-first).
- Remote records at `~/.toolpath/remotes.json` (`sync/remotes.rs`): `{version: 1, sessions: {<type>: {<id>: {<path URL>: RemoteRecord}}}}`, sessions addressed by artifact type name then id, the manifest's own shape. Kept out of the manifest because the manifest is a rebuildable cache index (its parse error says to delete it) and path-cli before 0.32.0 rewrites it wholesale without unknown fields; this file is the one thing under the config dir nothing can rebuild. Written atomically under the manifest lock; the first locked manifest write lifts any `remotes` a pre-release build left in the manifest into the file (rekeyed to the API URL) and saves the manifest without them. A `sync::RemoteRecord` says where a session's path lives remotely, keyed by the path's resource URL — on Pathbase its API URL `<server>/api/v1/u/<owner>/repos/<repo>/graphs/<graph>/paths/<path>` (`cmd_pathbase::remote_path_url`, owner/repo percent-encoded like the API routes; `derive::parse_pathbase_ref` reads it back, path id included); the containing graph is the key without `/paths/<uuid>` and is not stored. Value `{steps, last_step, head, has_parent, source_stamp?}`: `steps` (how many steps of the derive the remote holds, a prefix), `last_step` (id of step `steps - 1`), `head` (the head the remote was last told), `has_parent` (the remote path carries a `path.parent`: a continuation, whose owned ids are read from the server; absent in older records, read as false), `source_stamp` (the session source's stamp when those were sent, `sync::SourceStamp` `{modified?, size?}` as the manifest record stores them; absent when the source provides neither, so a reader falls back to comparing steps). Written by an authed `path share` / `path share --all` after a successful push (the server id comes from the create response's `paths[].server_id`, or the open response of a streamed path; an anonymous upload records nothing — the graph is frozen and owned by nobody; `p export pathbase` records nothing — it is a full dump, unsettled steps included, and must not become the cursor an append trusts; the share's derive path records under the deriver's provenance id, the entry the cache record sits under; the stamp is taken before the source or cache entry is read). `remote_path_url` is the one builder of the key and normalises it (scheme and host lowercase, no trailing slash, owner/repo encoded once, ids lowercase hyphenated). A session keeps one record per destination (server scheme+host, owner, repo, read back through `parse_pathbase_ref`; `Remotes::at` finds it): a write evicts the session's other entries for that destination, since a continuation or recreation moves the session to a new graph; keys that are not Pathbase path API URLs share a destination with nothing. A server whose create response lists no paths leaves no record: a single share warns, `share --all` deletes the graph and fails the session. `path resume <pathbase url>` writes nothing: the resumed session is a new session and must not append to the path it was pulled from. The records drive the sync client below.
- Path sync client (`share_append.rs`, `share_all.rs`; design in `docs/superpowers/specs/2026-10-13-path-sync-client-design.md`): `share_append::push` is the one write path for an authed `path share` and for `path share --all`. It pushes every step, and re-sends the **open region** each pass until it settles: on a mutable path a re-sent step id replaces the stored payload (id, position and parents fixed), a frozen path's steps are final. `settled_len` marks where the open region starts: the first turn of the last message group — the trailing run of turns sharing the last turn's `group_id`, or that turn alone; no turn, nothing settled. No record on the destination → create a graph of the whole derive; record whose `last_step` is still at `steps - 1` → send `S[settled_len(S[..steps])..]` (the open region the last pass sent, and every new step) to `<record key>/steps` with a trailing `Head`, nothing when the length and the known source stamp are unchanged; otherwise `GET <key>/step-ids?composed=true` and append only what the server lacks, by id, in document order; on that pass every stored step stands, and from the next pass the open region follows the local derive again, so a stored step newer than the local copy is overwritten then (with `truncated_at`, the inherited ids are partial and a refusal recreates). `409 write_to_frozen` on either append → read the ids again and create a new graph holding the steps the server lacks, its path's `parent = {uri: the frozen graph's url from GET …/summary, path, step: the first new step's parent when the frozen path owns it, else record.head}`, parents outside it dropped, record re-keyed with `has_parent`; later appends to a continuation keep only parents among the ids it owns, read from the server. `404 not_found`, `400 invalid_document` on the ids append, or `400 inherited_step_redefined` → a fresh graph. A non-JSON 2xx (a release server's web app page) or a 404 without the `not_found` code means the server lacks the route: the session fails naming it. `path share --all` needs login (preflight with `required_by`, no anonymous fallback) and refuses `--no-cache`; it enumerates through the sync engine's `ArtifactSource`s (record ids, stat stamps), skips a session when any of its records has a known stamp equal to the source's, derives the rest, then resolves each one's destination from the derived path's working directory (`--repo` > configured remote > pathstash, created lazily per server), and pushes one at a time; failures (derive, destination, push) are reported and counted, exit non-zero if any. Anonymous shares upload the whole session and record nothing. Tests run against `fake_pathbase.rs`, an in-memory server that answers as Pathbase does where the tests depend on it; `tests/sync_acceptance.rs` runs the same flow against a real server, ignored by default: `just acceptance` with `TEST_PATHBASE_URL` and `TEST_PATHBASE_TOKEN` set.
- `path sync` (`cmd_sync.rs`, `sync_config.rs`, `sync_service.rs`, `sync/lock.rs`; spec "Periodic job") is a timer around `path share --all`: a bare `path sync` is one pass of `share_all::bulk` (the entry point `share --all` runs, with no prompt) over the `[sync]` scope of `config.toml`, printing one summary line (`Report::summary_line`) plus a line per failed session; `--verbose` or `[sync] verbose = true` passes through the per-session lines. `[sync]`: `include` (directories, absolute or `~/`; `[]` is every session; absent and a pass refuses), `harnesses` (default all), `interval` (`<n>s|m|h`, default 15m), `verbose`. A `[[project]]` rule's `sync = false` takes its sessions out; the rule is chosen as `remote`'s is (origin over dir, most specific dir) but only among rules that set `sync`, so a deeper rule without `sync` does not put a subtree back. Sessions are judged before the derive from the listing's directory, through the harness's own `in_scope` (Claude and Pi compare in their lossy slug space, the same limitation `--project-under` has, so a sibling like `/work/a.b` can count as under `/work/a`), when only `dir` rules set `sync` (`ProjectRules::sync_disabled_by_listing`; planned `Plan::Excluded`, never read); after the derive, `share_all::Filter` holds the recorded working directory to the include roots (`out of scope`) and the exclusions (`excluded`), for `share --all --project-under` too. Destinations come from the `[[project]]` `remote` rules as for `share` (no second mapping), else the user's pathstash. A pass needs login (stored credentials checked with `api_me`); without it, or on any error, it prints one `path sync: …` line and exits 1, and only a 401/403 (`cmd_pathbase::CredentialsRejected`) adds the `path auth login` hint. Passes hold the upload lock (`uploads.lock`, `try_lock`): an overlapping pass prints that it skipped, exits 0 and leaves the status file; `share --all` takes the lock after its prompt (waiting, with a note) and not for `--dry-run`. Each pass that runs writes `sync-status.json` (`started_at`, `finished_at`, `ok`, `summary`, `failures`) through `sync::write_config_file`; the timer appends output to `sync.log`, which a pass restarts past 1 MiB. The job is one per account (one label, one path under `$HOME`) while `[sync]` is per config dir, so job commands go through `cmd_sync::Host`: `status` reads the installed job back (`sync_service::installed_job`: config dir, binary, interval) and suggests `install --force` when the binary is missing or the interval differs from `[sync]`; `uninstall` and `install --force` refuse a job carrying another `TOOLPATH_CONFIG_DIR`; launchctl and systemctl run only when `$HOME` is the account's home from `getpwuid` (otherwise the files are written or removed and the command says so). `path sync install` refuses when the job's files exist unless `--force` (checked before any prompt), and at a terminal with none of `--project-under`/`--all`/`--harness`/`--interval` asks for the settings instead (`cmd_sync::ask_settings` over a `Prompter` of generic `BufRead`/`Write` handles: directories, default `[sync].include` else the cwd, `all` for every session, checked with `validate_include`; harnesses, default `[sync].harnesses` else those `cmd_share::installed_harnesses` detects; interval via `parse_interval`; each re-asked on a bad answer; then `cmd_auth::login` on yes when no login is stored, and a summary with `Install? [Y/n]` that writes nothing on no), building the same `InstallSettings` the flags do; otherwise it requires `--project-under` (repeatable, made absolute) or `--all` unless `[sync].include` is set, writes only the given values into `[sync]` with `toml_edit` (every byte outside `[sync]` kept, checked), then writes `~/Library/LaunchAgents/net.toolpath.path-sync.plist` (`launchctl bootstrap gui/<uid>`, retried while a replaced job's bootout settles) or `~/.config/systemd/user/path-sync.{timer,service}` (`systemctl --user enable --now`), running the current binary by absolute path with `TOOLPATH_CONFIG_DIR`, plus `CLAUDE_CONFIG_DIR`, `COPILOT_HOME` and `XDG_DATA_HOME` when set at install; `--no-load` writes the files without loading them. A systemd user timer runs only while the user manager does: without `loginctl enable-linger`, not while logged out. `uninstall` unloads and removes the files (systemd: then `daemon-reload`) and keeps `[sync]` and the records. Tests render both platforms' files on any host and drive `Host` with a recording runner, never launchctl/systemctl; the pass is tested against `fake_pathbase.rs`.
- Sync writes with refresh semantics and never deletes: artifacts removed upstream keep their cache docs and manifest records (archive, not mirror). Derivation failures warn and tally, they don't abort. A record without `cache_id` is "known, not materialized" (scope-excluded, or downgraded by `p cache rm`); the next in-scope sync re-materializes it, and sync verifies doc files actually exist before skipping.
- `--project-under <dir>` (on both `p cache sync` and `path query`) restricts to sessions whose project directory is under that subtree. Claude compares in *slug space* (its dir slugs are lossy — `/`, `_`, `.` all became `-`); codex/copilot get a one-line cwd peek only when new/changed, memoized into the record. The stat gate always runs before any scope check. Claude derives leave `DeriveConfig.project_path` unset so `path.base` comes from the session's recorded cwd, not the lossy slug.
- `path query` runs sync implicitly, scoped to its flags (`--source X` → that type; `--id`s → their prefixes; bare query → all types; `--input`-only → none), degrading to the cache as-is if sync fails; `--no-sync` opts out.
- `p import` and `share` record provenance for what they write (an `ArtifactRef` stamped *before* the source is read, saved via `sync::record_artifact`), so the next sync skips those artifacts. `--no-cache` paths record nothing: the manifest describes the cache.
- `ArtifactType` (`src/artifact.rs`) names artifact sources — the seven agent harnesses plus `Git`. Git artifacts are recorded by `p import git` but never discovered by sync (no machine-wide registry of repos); github/pathbase are deliberately not artifact types (remote services, not local sources). The parallel `Harness` enum (`src/harness.rs`) names the seven agent *runtimes* — what `share`/`resume` `--harness` take. Keep new code on `ArtifactType` unless it's genuinely harness-only.

### Claude Code plugin

- `.claude-plugin/marketplace.json` (marketplace `toolpath`) + `plugins/claude-code/` (plugin `path`; commands `/path:share`, `/path:query`, `/path:resume`, `/path:link-pr`). No binaries committed — commands bootstrap the CLI via `plugins/claude-code/scripts/ensure-path.sh` (Toolpath `path` on PATH → `~/.local/bin/path` → `~/.toolpath/bin/path` → sha256-verified GitHub release download).
- `/path:resume` projects a shared session into the current project via `p import pathbase` + `p export claude` and hands the user `/resume <id>` — the running TUI cannot be switched programmatically, and the command guards against re-exporting a session that already exists locally (export overwrites the file). With `--remote <user@host>` it sends the current session with `resume --remote --no-attach --session <id> --project <cwd>` and hands the user the printed `ssh -t` attach line; it needs a `path` built with the `resume-remote` feature and checks `resume --help` for `--session` first. `/path:link-pr` runs the share flow and appends the link to a PR description via `gh pr view/edit`.
- Two hard constraints in the command docs: slash-command `!` context commands and model-issued Bash must not contain `$PWD`/variables (Claude Code's permission checker rejects commands it can't statically analyze — hence the `sessions`/`current-session` helper modes), and `--project` must always be absolute (relative values silently match nothing).
- Tests: `scripts/test-plugin.sh` (the `plugin` quality gate); plugin scripts are shellchecked. Dev loop: `claude --plugin-dir ./plugins/claude-code`. Keep `plugins/claude-code/.claude-plugin/plugin.json` and the marketplace entry version in lockstep; `MIN_VERSION` in ensure-path.sh names the oldest CLI the command docs support.
