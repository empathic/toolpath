# Agent session formats

This directory holds our working reference for the on-disk formats emitted by
coding agents whose sessions we derive `toolpath` documents from. These are the
documents we would like external consumers (other toolpath crates, workshop,
etc.) to be able to trust without having to reverse-engineer the format
themselves from a sampled `~/.claude/projects/…` directory.

The goal is **practitioner-grade reference**: exactly what fields appear, what
they mean, where the format has quirks or bugs, and how our own code copes with
them. Not a spec — we don't own any of these formats. But close enough that a
new contributor can add a derivation or a projector without a week of cargo-
culting.

## Contents

Each harness's note is prose. The facts it states about fields
("optional = seen without it, required = never seen missing") are also
generated from the baseline's recordings into [`observed/`](observed/),
one table per harness, and checked: a recording that adds a field, an
entry type or a version fails `cargo test -p toolpath-goldens --test
observed` until the table is regenerated and the note names the new
entry type or version.

- **[`claude-code/`](claude-code/README.md)** — Claude Code
  (`~/.claude/projects/…` JSONL). Split into focused docs covering
  directory layout, the JSONL line envelope, entry types, the `message`
  object and content parts, tool invocation lifecycle, session chains
  and compaction, peripheral files, writing-compatible JSONL, known
  issues, a line-by-line walkthrough, and a version-keyed format
  changelog. Each revision of the reference carries a date stamp at
  the top of the subdirectory's README.
- **[`codex.md`](codex.md)** — Codex CLI rollout files under
  `~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl`. Single-file reference
  covering the date-bucketed session format and the `patch_apply_end`
  events that drive file-change fidelity.
- **[`copilot-cli/`](copilot-cli/README.md)** — the standalone agentic
  GitHub Copilot CLI (`@github/copilot`), whose sessions live under
  `~/.copilot/session-state/<id>/` (`events.jsonl` + `workspace.yaml` +
  `checkpoints/`) alongside a cross-session `session-store.db` SQLite
  index. Split into a folder because the format has several moving parts.
  Grounded in captured sessions (1.0.67, and the baseline's 1.0.68
  recording); claims are confidence-tagged, and the rows still tagged
  `[reverse-eng]` are the event types no recording contains yet. Start at
  its README's sourcing-posture note.
- **[`cursor.md`](cursor.md)** — Cursor's split storage: the JSONL
  agent transcript at `~/.cursor/projects/<slug>/agent-transcripts/`
  and the rich SQLite bubble store at
  `~/Library/Application Support/Cursor/User/globalStorage/state.vscdb`,
  with content-addressed file blobs and the `cursor-commits`
  checkpoint directory.
- **[`gemini.md`](gemini.md)** — Gemini CLI chats under
  `~/.gemini/tmp/<project>/chats/`, including the main-file + sibling
  sub-agent UUID directory layout.
- **[`antigravity.md`](antigravity.md)** — Antigravity CLI (`agy`), the
  product Google moved individual Gemini CLI users to: a flat
  `~/.gemini/antigravity-cli/conversations/<uuid>.{db,pb}` store of
  protobuf trajectories (SQLite with protobuf BLOBs, or one serialized
  message) plus a `conversation_summaries.db` index. Sample-grounded as
  of 2026-11-25 (three real conversations captured headlessly, see the
  doc's sourcing note and `test-fixtures/antigravity/SOURCE.md`); every
  claim is still tagged observed / binary / docs / 3p / inferred. Not a
  Gemini CLI revision — nothing in `gemini.md` applies. The derive-only
  **`toolpath-antigravity`** crate reads this format; there is no
  writer/projector yet (see the doc's "What a toolpath adapter costs"
  section for why).
- **[`opencode.md`](opencode.md)** — opencode's SQLite database
  (`~/.local/share/opencode/opencode.db`), its 12 typed message-part
  variants, and the sibling bare-git snapshot repo used for file diffs.
- **[`pi.md`](pi.md)** — Pi (pi.dev) terminal coding agent sessions
  under `~/.pi/agent/sessions/--<encoded-cwd>--/`, JSONL with a
  session header line plus tree-shaped entries.
- **[`validation.md`](validation.md)** — across seven harnesses: what
  each loader does on resume with extra or missing keys, wrong types,
  unknown entry types, malformed lines and broken parent links, and
  whether it rewrites the file; plus the rules our writers must meet.
- **[`vibe.md`](vibe.md)** — Mistral Vibe sessions under
  `~/.vibe/logs/session/` (legacy `session_*_<id8>/` and `unified/<id>/`
  folders), `meta.json` plus `messages.jsonl`. Read by **`toolpath-vibe`**;
  unified journal not read, no projector.

The Claude Code reference is the most detailed because it's the
longest-standing provider and has the most moving parts (JSONL
envelope variants, session chaining, compaction, sidechains, and the
loader's own undocumented strictness on what it will accept). Claude
Code and Copilot CLI get folders; the rest sit in single files because
their formats are either simpler or sufficiently covered there. The
Copilot CLI folder is the odd one out on sourcing: it's the only
reference not yet built on first-hand session samples, so it leans on
official docs plus reverse-engineering and tags every claim with a
confidence level.

Draft references for agents with no adapter yet, each written as input
for a future provider crate:

- **[`droid.md`](droid.md)** — Factory's `droid` CLI, from one observed
  run of droid 0.242.0.
- **[`goose.md`](goose.md)** — Block's goose CLI, from goose 1.49.0 run
  under a scratch `GOOSE_PATH_ROOT`.
- **[`qwen-code.md`](qwen-code.md)** — Alibaba's Qwen Code CLI (a Gemini
  CLI fork), from qwen 0.23.4.
- **[`cline.md`](cline.md)** — the Cline CLI; the VS Code extension's
  separate store is out of scope.
- **[`hermes.md`](hermes.md)** — Nous Research's Hermes Agent, compiled
  from source only; no session was observed.

## Conventions used in these docs

- **"In the wild"** = observed in real JSONL files on disk, not just in types
  we've defined.
- **Field tables** show the name as it appears in JSON (so `parentUuid`, not
  `parent_uuid`), its shape, and whether it's optional. "Optional" means we've
  seen entries without it; "required" means we've never seen an entry missing
  it (not that the format promises it'll always be there).
- **Citations** point either to files under this repo (`crates/<name>/src/…`)
  or to external sources (marked with URLs). Repo citations dominate — we
  trust our own parsers and tests more than we trust blog posts.
- **Version numbers** when quoted (e.g. "Claude Code 2.1.90") are what we've
  seen in sample data, not what Anthropic has officially tagged a format
  change at.

## Maintenance

When `toolpath-claude` (or its siblings) learns about a new field, entry type,
or edge case, update the corresponding doc here in the same change. The point
of this directory is to be the single place where format knowledge
accumulates; if the knowledge only lives in code comments or commit messages,
it effectively doesn't exist.
