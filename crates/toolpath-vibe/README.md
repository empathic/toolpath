# toolpath-vibe

Derive Toolpath provenance documents from the session logs of Mistral
Vibe, the terminal coding agent.

Vibe keeps sessions under `$VIBE_HOME/logs/session` (`VIBE_HOME` defaults
to `~/.vibe`). Two layouts sit there:

| Layout | Files | Read |
|---|---|---|
| `session_*_<id8>/` (Vibe 2.0+ "historical" folders) | `meta.json`, `messages.jsonl` | yes |
| `unified/<session id>/` (the Unified harness, Vibe 3.x) | `meta.json` sidecar; the transcript is in the harness's own journal | metadata only |

A folder with no `messages.jsonl` reads as an empty session. This crate
opens the files read-only and never writes. A session directory moved with
`session_logging.save_dir` in Vibe's config is not found by default; use
`PathResolver::with_session_dir`.

```rust,no_run
use toolpath_vibe::{DeriveConfig, VibeConvo, derive_path};

let vibe = VibeConvo::new();
for meta in vibe.list_sessions()? {
    let session = vibe.read_session(&meta.id)?;
    let path = derive_path(&session, &DeriveConfig::default());
    println!("{} → {} steps", meta.id, path.steps.len());
}
# Ok::<(), toolpath_vibe::VibeError>(())
```

## Limits

Unified sessions (what Vibe 3.1.5 writes) list with their metadata but
show no turns. Their transcript is a hash-chained event log in
`journal/<16-digit>.jsonl`, which would have to be replayed
(`core_input`, the `action_*` records and `projection_delta`). That stays
unread until a real journal exists to check a replay against; a real one
needs a paid Mistral plan. No real session with messages has been
recorded either, so the tests are synthetic and there is no golden.

## What is read

- User messages become user turns (`input_text` when present).
- Each assistant message becomes one assistant turn, with its text,
  reasoning and tool calls; `tool` messages are attached as the results.
- `edit` calls become file mutations. `write_file` is diffed from its
  `content` input.
- `task` calls become delegations, linked to the child session through
  `child_sessions`.
- Compaction boundaries and user shell commands become conversation events.

Vibe records no time, model or token usage per message. Every turn carries
the session's `start_time`, and the model comes from `meta.json`.

The format notes and their sources are in
[`docs/agents/formats/vibe.md`](../../docs/agents/formats/vibe.md).
