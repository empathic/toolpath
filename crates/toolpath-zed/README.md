# toolpath-zed

Derive Toolpath provenance documents from threads of Zed's native agent,
the agent panel running a Zed-hosted or bring-your-own-key model.

Zed keeps every such thread as one row of a SQLite database,
`threads.db`, in Zed's data directory:

| Platform | Location |
|---|---|
| macOS | `~/Library/Application Support/Zed/threads/threads.db` |
| Linux | `$XDG_DATA_HOME/zed/threads/threads.db` (`~/.local/share/zed/…`; Flatpak: `$FLATPAK_XDG_DATA_HOME/zed/…`) |
| Windows | `%LOCALAPPDATA%\Zed\threads\threads.db` |

Each row's `data` is the thread as JSON (`"version": "0.3.0"`),
zstd-compressed when `data_type` is `zstd`. This crate opens the
database read-only. It never writes to it.

Threads that Zed runs through an external agent (Claude Code, Codex,
Gemini CLI and others, over the Agent Client Protocol) are not in
`threads.db`. Those agents write their own harness's session logs, and
the matching toolpath crate reads them.

```rust,no_run
use toolpath_zed::{DeriveConfig, ZedConvo, derive_path};

let zed = ZedConvo::new();
for meta in zed.list_threads()? {
    let thread = zed.read_thread(&meta.id)?;
    let path = derive_path(&thread, &DeriveConfig::default());
    println!("{} → {} steps", meta.title, path.steps.len());
}
# Ok::<(), toolpath_zed::ZedError>(())
```

## What is read

- User messages become user turns. Mentions render as `@kind:target`.
- Each agent message becomes one assistant turn, with its text,
  thinking, tool calls, and the tool results Zed stored with that message.
- `edit_file`, `delete_path` and `move_path` calls become file
  mutations. `write_file` is diffed from its `content` input.
- `Resume` and `Compaction` markers become conversation events.

Zed records no time for each message. Every turn carries the thread's
`created_at`, or `updated_at` when there is no `created_at`.

Threads in the older (agent-1) format, which Zed upgrades in memory when
it loads them, are reported as `ZedError::UnsupportedVersion`.

The format notes and their sources are in
[`docs/agents/formats/zed.md`](../../docs/agents/formats/zed.md).
