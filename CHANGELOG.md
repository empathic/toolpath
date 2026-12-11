# Changelog

All notable changes to the Toolpath workspace are documented here.

## Session lineage, and background work that reports — unreleased

Lands in the unreleased `toolpath-convo` 0.12.0, `toolpath-claude`
0.14.0, `toolpath-codex` 0.7.0, `toolpath-gemini` 0.7.0,
`toolpath-opencode` 0.6.0, `toolpath-cursor` 0.3.0, `toolpath-pi` 0.7.0
and `toolpath-copilot` 0.2.0, with the section below: none of these
versions has been published (crates.io has `toolpath-convo` 0.11.1,
`toolpath-claude` 0.13.3, `toolpath-codex` 0.6.1 and `toolpath-gemini`
0.6.1), and each is already a breaking minor bump, so the numbers do not
move again. The last four change only in how they build turns, calls,
results, background work and metadata, and in setting
`Turn::session_id` (the last entries below).

These are meant to be the last breaking changes to the types named here.
`#[non_exhaustive]` now: the structs `Turn`, `ToolInvocation`,
`ToolResult`, `BackgroundWork`, `BackgroundFinish`, `BackgroundReport`,
`BackgroundKey`, `SessionLink`, `SessionChange` and `ConversationMeta`
(built with `new` and `with_*` setters; `ToolResult` with `new` or
`error`), and the enums
`WatcherEvent`, `BackgroundState`, `BackgroundReportKind` and
`SessionVia`, and `BackgroundKind` (a `match` outside the crate ends in
a `_` arm). Not
changed: every other struct of `toolpath-convo` with public fields is
still built with a struct literal, so a field added to one of them is
still a breaking change. That is `ConversationView` (built with
`..Default::default()` nearly everywhere, consumers included, so closing
it would buy little and cost every one of them a rewrite) and
`DelegatedWork`, and the plain records `TokenUsage`, `FileMutation`,
`ConversationEvent`, `EnvironmentSnapshot`, `SessionBase`,
`ProducerInfo`, `ThinkingSignature` and `DeriveConfig`.
`BackgroundStatus`, `EndRecording`, `ToolCategory`, `Role`, `Item` and
`ConvoError` stay exhaustive enums (a provider's unnamed status goes in
`BackgroundStatus::Other`).

- **`toolpath-convo`**: **Breaking** — `Turn` is `#[non_exhaustive]`
  and gains `session_id: Option<String>`: the conversation the turn was
  read from, by the id the provider loads it by (`ConversationView::id`
  of a whole read; for a watcher, the conversation it was on when it read
  the turn). Every provider sets it: Claude Code the chain head (the
  conversation, not the file: a rotation keeps it, a `/clear` begins a
  new one), Codex the rollout's session id, Gemini the chat's session
  uuid, opencode the session's id, Cursor the composer's (or agent's)
  id, Pi the header's id, Copilot the session directory's id. A turn
  nested in a `DelegatedWork` carries what its provider gives it. So
  after a `SessionChanged` to a new conversation, a `TurnUpdated` for a
  turn left behind is told by its `session_id`: no set of the ids held
  at the change is needed. New: `Turn::new(id, role, timestamp)` and a
  `with_*` setter for every other field (`with_tool_use` adds one call);
  `ConversationView::stamp_session_ids()` and
  `WatcherEvent::stamp_session_id(id)` fill it where it is missing;
  `extract_conversation` stamps every turn it extracts with the path's
  session id (`None` when the path names no session), as a provider's
  own whole read does.
  Left out of the JSON when `None`. Every struct literal in the
  workspace outside `toolpath-convo` (55, converted by script) now
  builds through the constructor. Migration:

  ```rust
  // Before
  Turn {
      id: id.into(), parent_id: None, group_id: None, role: Role::User,
      timestamp: ts.into(), text: text.into(), thinking: None,
      thinking_signature: None, tool_uses: vec![], model: None,
      provider: None, stop_reason: None, token_usage: None,
      attributed_token_usage: None, environment: None,
      delegations: vec![], file_mutations: vec![],
  }

  // After
  Turn::new(id, Role::User, ts).with_text(text)

  // A consumer that reset on a /clear:
  if turn.session_id.as_deref() != Some(showing.as_str()) {
      // a turn of the conversation left behind
  }
  ```
- **`toolpath-convo`**: **Breaking** (field) — `BackgroundWork::ordinal:
  u32` and `BackgroundKey { call, work, ordinal }`: a piece of background
  work has a name for its whole life. Codex can give a call a second
  piece under a process id the call already held, so the call's id and
  the work's id were not unique, and `background_work(id)` ("the latest
  launched") was ambiguous. The ordinal is the n-th piece under that id
  on that call, given at launch and never given again on that call,
  even after a piece is taken back; it is the same in every whole read
  and every copy of the turn a watcher sends. `ToolInvocation::
  background_key(&work)`, `background_by_key(&key)` and
  `background_by_key_mut`; `BackgroundWork::with_ordinal`. Left out of
  the JSON when 0 (every piece of every provider but such a Codex
  call). `ToolInvocation::background` documents the guarantee. Migration:

  ```rust
  // Before: keyed by (call, work id, started_at millis), which can be None
  let key = (call.id.clone(), work.id.clone(), work.started_at.map(|t| t.timestamp_millis()));

  // After
  let key = call.background_key(work);          // Hash + Eq + Ord + serde
  let again = call.background_by_key(&key);
  ```
- **`toolpath-convo`**: `SessionChange` is `Serialize`/`Deserialize`
  (`{"from", "to", "via", "at"}`; `via` left out for a continuation and
  read as one when absent, as on `SessionLink`), and gains
  **`at: Option<DateTime<Utc>>`**, when the transcript recorded the move
  (`with_at`; `toolpath-claude`: the new file's first timestamp, for a
  `/clear` when the new conversation began, for a rotation the bridge
  entry's). Two changes are equal only if their times are. Its docs now
  say which id names the conversation after a move: for a continuation
  `to` is a file of the same conversation, which keeps its id; for any
  other way `to` is the new conversation. New:
  `SessionChange::new_conversation() -> Option<&str>` and
  `WatcherEvent::conversation_moved_to(&events) -> Option<&str>` (the last
  move to a new conversation in a batch). Migration:

  ```rust
  // Before: a mirror struct to put a change on the wire, and a helper
  struct Wire { from: String, to: String, via: SessionVia }
  fn moved_to(events: &[WatcherEvent]) -> Option<&str> { /* … */ }

  // After
  let json = serde_json::to_string(&change)?;
  let back: SessionChange = serde_json::from_str(&json)?;
  let to = WatcherEvent::conversation_moved_to(&events);
  let when = change.at;                       // Option<DateTime<Utc>>
  ```
- **`toolpath-convo`**: docs — `BackgroundState` says to prefer the
  predicates (`is_running`, `may_be_running`, `is_waiting`,
  `has_ended`) to a match, whose `_` arm has to guess; `pid` says how to
  guard against reuse (the process's start no later than `started_at`,
  with a second of slack since `ps -o lstart=` gives whole seconds, and
  under the harness's process tree where known).
- **`toolpath-claude`**: a file reached by a move arrives whole in the
  poll that moves, as the first file does on the first poll: no poll is
  bounded, so a move bypasses nothing, and is left so.
- **`toolpath-convo`**: **Breaking** — `ToolInvocation::background` is
  a list: `Vec<BackgroundWork>` where it was `Option<BackgroundWork>`.
  It holds every piece of work the call left running, in the order the
  transcript recorded their launches. One call can leave more than one
  thing running, and `toolpath-codex` reads such calls (below): a
  code-mode script that yields as a cell and starts a process that
  outlives it, or completes with two processes running. With one slot
  the second was dropped. A piece of work is named by its call's id and
  its own id together; the id alone can recur on a later call (an agent
  resumed) and, where a provider gives a spent id to new work (Codex's
  process ids), on the same call. In JSON the key is left out when the
  list is empty and is a list otherwise; JSON written before (the key
  absent, `null`, or one object) still reads, the object as a list of
  one. New on `ToolInvocation`: `background_work(id) ->
  Option<&BackgroundWork>` (the piece under that id; the one launched
  last where there are two), `background_work_mut(id)`,
  `running_background()` (an iterator over the pieces that
  `is_running()`), `has_running_background()`,
  `may_have_running_background()` (any piece with no end recorded,
  whether or not the transcript will record one). New on `Turn`:
  `background_work()`, the turn's `(call, work)` pairs.
  `ConversationView::background_work()` and `running_background_work()`
  keep their signatures and now give a call once for each piece of its
  work. Migration, for a consumer that read the one slot:

  ```rust
  // Before
  if let Some(work) = call.background.as_ref() {
      show(&call.id, work);
  }
  let running = call.background.as_ref().is_some_and(|w| w.is_running());
  let none = call.background.is_none();

  // After
  for work in &call.background {
      show(&call.id, work);                   // key what you keep by call.background_key(work)
  }
  let running = call.has_running_background();
  let none = call.background.is_empty();
  let one = call.background_work("61895");    // a piece you know the id of
  ```

  A consumer that only walked `view.background_work()` or
  `view.running_background_work()` changes nothing. A provider that set
  the slot (`call.background = Some(work)`) pushes
  (`call.background.push(work)`, or `.with_background(work)` when
  building), and finds the piece to end by id
  (`call.background_work_mut(id)`), never as "the call's work".
- **`toolpath-convo`**: **Breaking** — `ToolInvocation` and `ToolResult`
  are `#[non_exhaustive]`: code outside the crate can no longer build
  them with a struct literal (or `..Default::default()`), and a pattern
  that names their fields ends in `..`. Build a call with
  `ToolInvocation::new(id, name, input)` (no result, no category, no
  background work) and `with_result`, `with_category` (each takes the
  value or an `Option` of it) and `with_background(work)` (adds one
  piece; call it once for each). Build a result with
  `ToolResult::new(content)` (no error) or `ToolResult::error(content)`;
  `with_is_error(flag)` is for a reader that has the flag as a value.
  `id`, `name` and `content` take a `&str` or a `String`. The fields
  stay public to read and to change. Migration:

  ```rust
  // Before
  ToolInvocation {
      id: id.clone(),
      name: "Bash".into(),
      input,
      result: Some(ToolResult { content: out, is_error: false }),
      category: Some(ToolCategory::Shell),
      background: None,
  }

  // After
  ToolInvocation::new(id.clone(), "Bash", input)
      .with_category(ToolCategory::Shell)
      .with_result(ToolResult::new(out))
  ```

  `ToolResult { content, is_error: true }` becomes
  `ToolResult::error(content)`, and `ToolResult { content, is_error }`
  becomes `ToolResult::new(content).with_is_error(is_error)`. An
  `"x".into()` passed for `id`, `name` or `content` no longer infers
  its type: pass the `&str`. `ToolResult` is two fields today; it is
  closed off with `ToolInvocation` because a result is the likeliest of
  the small records to grow (when it was written, an exit code, content
  that is not text), and every provider builds one.
- **`toolpath-convo`**: a `TurnUpdated` replaces the turn whole, and can
  hold less than the copy it replaces. `toolpath-codex` takes a launch
  back (below): a piece of background work that was on a call in an
  earlier copy of the turn can be absent from a later one, and appears
  on another call's turn in an update of its own. `WatcherEvent::
  TurnUpdated`, the `ConversationWatcher` trait and
  `ToolInvocation::background` now say so. A consumer that keeps
  anything by a piece of work keys it by its `BackgroundKey` (below), and after
  each update drops what the turn's calls no longer list. No other
  provider removes work.
- **`toolpath-convo`**: one word a later version writes no longer fails
  a whole read. **Breaking** — `BackgroundKind` is `#[non_exhaustive]`
  and gains `Other`, what a kind it has no name for reads as (written
  back as `"other"`, the word not kept, as for `BackgroundReportKind`; no
  provider sets it); a `match` on it needs a `_` arm.
  **Breaking** (JSON) — `BackgroundStatus` is written as a bare word, its
  `Other` as the provider's own word (`"not_found"`, where it was
  `{"other": "not_found"}`), as `SessionVia` is; any word reads, an
  unknown one as `Other(word)`, and the `{"other": word}` form still
  reads. New: `BackgroundStatus::as_str()`, `From<&str>`/`From<String>`
  (the named variant when the word names one) and `Display`; two statuses
  are equal (and hash alike) when they are written the same, so
  `Other("completed")` equals `Completed`. `EndRecording` reads any word
  but `"recorded"` as `Unknown`: the reading that claims nothing, where
  `Recorded` would make work with no end read as running. A
  `ToolInvocation::background` that does not read fails with what is
  wrong with it (`invalid type: integer`, `missing field`), where the
  shim that read the old one-object form said only "data did not match
  any variant of untagged enum". `ConversationMeta` reads
  `"predecessors": null` / `"successors": null` as no links.
- **`toolpath-convo`**: **Breaking** — `BackgroundWork`,
  `BackgroundFinish` and `SessionLink` are `#[non_exhaustive]`, with the
  new `BackgroundReport`: code outside the crate can no longer build
  them with a struct literal. Build them with `BackgroundWork::new(id,
  kind)` and `with_label`, `with_started_at`, `with_finished`,
  `with_end_recording`, `with_pid`, `with_report`;
  `BackgroundFinish::new(status)` and `with_at`, `with_summary`;
  `BackgroundReport::new(kind)` and `with_at`, `with_summary`;
  `SessionLink::new(session_id, via)` or `SessionLink::continuation(id)`.
  A setter for an optional field takes the value or an `Option` of it
  (`with_label` and `with_summary` a `String`, not a `&str`). The fields
  stay public to read and to change. Migration:
  `BackgroundWork { id, kind, label, started_at, finished, end_recording }`
  becomes `BackgroundWork::new(id, kind).with_label(label)
  .with_started_at(started_at).with_finished(finished)
  .with_end_recording(end_recording)`, and
  `BackgroundFinish { at, status, summary }` becomes
  `BackgroundFinish::new(status).with_at(at).with_summary(summary)`.
- **`toolpath-convo`**: background work has a lifecycle of launch,
  reports, end. `BackgroundReport { at, kind, summary }` is something the
  work said before its end; `BackgroundReportKind` (`#[non_exhaustive]`)
  is `Event` (a monitor's event, a word of progress), `Waiting` (the
  work stopped with background work of its own still running; it may
  resume and report or end under the same id, and any result so far is
  interim) or `Other` (what a kind written by a later version reads as,
  so one new word does not fail a whole read; not a waiting report).
  `BackgroundWork::report(report)` records one:
  `last_report: Option<BackgroundReport>` keeps the last and
  `reports: u32` counts them (a monitor can write thousands, so there is
  no list; the two are separate public fields that `report` keeps in
  step). Both are left out of the JSON when empty, and JSON without
  them reads as before. **Breaking** — `BackgroundState` gains
  `Waiting(&BackgroundReport)` and is `#[non_exhaustive]`: a `match` on
  it needs a `_` arm. `state()` gives `Running`, `Waiting(&report)`,
  `Ended(&finish)` or `Unknown`: `Waiting` when no end is recorded, ends
  are recorded, and the last report is a `Waiting` one. Waiting work has
  not ended, so `is_running()` stays `true` for it and
  `running_background_work()` lists it; `is_waiting()` tells it apart.
  An end wins over a report, and work whose end may never be recorded
  (`EndRecording::Unknown`) is `Unknown` whatever it last said.
- **`toolpath-convo`**: `BackgroundWork::pid: Option<u32>`, the
  operating-system process id where the transcript names one:
  `toolpath-gemini` sets it (below), and no other provider. It is never
  a provider's own handle (Codex's `process_id` is Codex's number for a
  process, not a pid). A consumer on the same machine can check whether
  the process is alive, guarding against a reused pid by the session's
  process tree or `started_at`.
- **`toolpath-convo`**: **Breaking** — `SessionLink` says how one
  session came from another. `SessionLinkKind` (one variant, `Rotation`)
  is replaced by `SessionVia` (`#[non_exhaustive]`): `Continuation` (the
  same conversation carried on in the next file; the old `Rotation`, and
  the default), `Clear`, `Compact`, `Resume`, `Subprocess`,
  `Other(String)`; the field `SessionLink::kind` is now `via`.
  `SessionVia` is written as a snake_case string, a word with no variant
  round-trips through `Other`, and `via` is left out of the JSON for a
  continuation, so a link written before (`{"session_id", "kind":
  "Rotation"}`) reads as a continuation. Build one from a provider's
  word with `SessionVia::from(word)`; words are matched as written, case
  and all. Two ways are equal (and hash alike) when they are written the
  same, so an `Other("clear")` built by hand equals `Clear`.
  `is_same_conversation()` holds only for `Continuation`: the one
  relation a reader merges. It is a property of the relation, and says
  nothing of which process wrote the two sessions.
- **`toolpath-convo`**: **Breaking** — `ConversationMeta` is
  `#[non_exhaustive]` (`ConversationMeta::new(id)` and `with_started_at`,
  `with_last_activity`, `with_message_count`, `with_file_path`,
  `with_predecessors`, `with_successors`), and its `predecessor` /
  `successor: Option<SessionLink>` are now `predecessors` /
  `successors: Vec<SessionLink>`, left out of the JSON when empty: a
  session can come from several and several can come from it. JSON with
  the old singular keys still reads, each link as a list of one. The old
  fields have been `None` from every provider since chains became
  transparent; `toolpath-claude` fills the new ones (below).
- **`toolpath-convo`**: **Breaking** — `WatcherEvent` gains
  `SessionChanged(SessionChange)` (with `as_session_change() ->
  Option<&SessionChange>`) and is `#[non_exhaustive]`: a `match` on it
  needs a `_` arm, and an event with no arm is safe to ignore.
  `SessionChange { from, to, via: SessionVia }` (`#[non_exhaustive]`,
  `SessionChange::new(from, to, via)`, `is_same_conversation()`) says
  the watcher moved from one session to another and goes on from `to`,
  and how `to` came from `from`. A watcher sends it only for the links
  it follows, which is the provider's to say. On a continuation a
  consumer keeps everything; on any other followed link `to` is a new
  conversation, so a consumer may reset what it summarises and must not
  stop following. After such a change a watcher may still send
  `TurnUpdated` for a turn of `from` (`toolpath-claude` does, for
  background work launched before a `/clear`).
- **`toolpath-claude`**: **Breaking** — a session rotation is sent as
  `WatcherEvent::SessionChanged` with `via` `Continuation` in place of
  `WatcherEvent::Progress { kind: "session_rotated", data: {from, to} }`,
  which is no longer sent. Migration: match `SessionChanged(change)`, or
  read `event.as_session_change()`. **Breaking** —
  `ConversationWatcher::take_pending_rotations()` is replaced by
  `take_pending_changes() -> Vec<SessionChange>`, which also says how
  each move was made.
- **`toolpath-claude`**: the watcher follows a `/clear`. Claude Code
  begins a new file whose opening `derived-from` record names the
  cleared session with `via: "clear"`; the watcher moves to it and sends
  `SessionChanged` with `via` `Clear`, before the new file's turns. It
  looks for the next file (a continuation first, then a clear) on every
  poll that finds nothing new (one directory listing, a read of the
  opening lines of each file not seen before, and a `stat` of each file
  whose opening lines were not all written yet), since a
  cleared file is never written again to prompt a later look. A cleared
  file is followed only if it began at or after the last entry of the
  file the watcher is on, by the `timestamp`s in the two files: a
  session with a later entry was resumed after that clear and is where
  the process is, so the watcher stays on it. Of several files that
  qualify it takes the one that began last, and it looks at the files
  cleared from every segment of the conversation it is on. A session
  cleared several times is followed through each file, whether the
  files were there at the start or appear later; a session id is
  followed into once. `skip_existing()` follows the same way and skips
  what every file on the way holds, so a watcher given an old id lands
  on the live file with nothing replayed and the moves still reported;
  it returns the entries skipped over all those files. It keeps its
  held turns and its background-work fold across every move, so work
  launched before a clear that reports or ends in the new file updates
  the turn that launched it (`TurnUpdated` for a turn of the old file).
  The entry ids of a conversation left by a clear are let go of. A
  `subprocess` link, or any other kind, is not followed; a `clear`
  recorded only later in a file is not seen; a session written again
  after the watcher left it is not gone back to.
- **`toolpath-claude`**: lineage is indexed beside the succession map,
  never in it. `session_chain`, `read_conversation`,
  `list_conversations`, cache sync and every derived document are
  unchanged: a cleared session and the one it cleared into stay two
  conversations and two documents. `ClaudeConvo::session_lineage(project,
  id) -> Result<SessionLineage>` (`SessionLineage { predecessor,
  successors }`) gives the links
  read from each file's opening `derived-from` record (the lines before
  its first entry, at most 32; the first of `sessions` naming another
  Claude Code session), each naming a conversation by its chain head
  with its `SessionVia` (`Clear`, `Subprocess`, or Claude Code's word);
  a link is never a `Continuation`. `load_metadata` and `list_metadata`
  put all of them in `ConversationMeta.predecessors` / `successors`.
  Compactions and resumes Claude Code records inside one file are not
  links and are not surfaced. A file's opening lines are read once, in
  one pass for both its first `sessionId` and its record; a file whose
  opening lines were not all written is read again only when its length
  or modification time changes; a file with a record is not settled
  until a line says when it began (its first `timestamp`, looked for in
  its first 256 lines: one first timestamped past the 32 opening lines
  was settled not knowing, and never followed). A file's head is written
  once: the `last-prompt` line most files open with names the session's
  first prompt and is not rewritten (57 files sampled;
  `docs/agents/formats/claude-code/session-chains.md`).
  `list_conversation_metadata` (and
  `list_metadata`) look at the directory once for the listing, not once
  for each conversation: 3.4 s to 0.08 s for 3,000 sessions.
- **`toolpath-claude`**: not every `<task-notification>` is an end. A
  `completed` one whose `<note>` says the agent stopped with background
  work of its own still running (or, with no such note, whose
  `<summary>` says it is waiting on its own background work) is a
  `Waiting` report: the run stays running, `state()` is `Waiting`, and
  the end comes later under the same task id. Before, the first such
  notification ended the run. A monitor's event (a block with no
  `<status>` whose `<event>` is not the expiry) is an `Event` report,
  its summary the event's first line; a monitor's events after its end
  are not read. A `completed` notification whose note says the agent is
  being resumed with messages that came too late, and will notify
  again, is an `Event` report too, not an end. Which run a notification
  naming only the task belongs to has changed. Of the runs begun when
  the notification was recorded (whose call was made by then): the
  latest running run of that task that has reported; else the latest run
  a resume ended when news of that run named its call (so the news was
  queued past the resume); else the run that started first; else the
  latest run a resume ended (before: always the oldest running run). A
  notification Claude Code queued carries the time it was queued, which
  can be before a resume written ahead of it: in two real transcripts the
  queued end of a run that never reported ended the resumed run, which
  ran on for 4 and 22 minutes (its own end, naming its call, was then
  ignored); it now ends the run it was of. Over 999 transcripts with
  background work this changes those 2 and nothing else (the 41 times a
  run a resume ended was taken for news naming its call stand). A
  notification that names several
  tasks (the `stopped` summary of the commands an earlier process left
  behind) ends each, not only the first. The tags of a notification are
  read only from the part before its `<result>`, which is the work's
  own words and can quote any of them, a whole notification too: a
  block with a result runs to the entry's last closing tag. A tag
  counts only at the block's own level, so a `<status>` in a monitor's
  event is text. A resume still ends every earlier run of its agent, a waiting
  one too, as `Ended`. The watcher sends a `TurnUpdated` for a report as
  it does for an end.
- **`toolpath-codex`**: current Codex writes an `item_completed` event
  whose item is a `CommandExecution` for every unified-exec process when
  it ends, also after its round's `task_complete`. It is now read as
  the end of record for an `exec_command` process left running, beside
  a `write_stdin` output that says the process exited, whichever is
  read first. And as launch and end together for a process a completed
  code-mode `exec` script left running: the work goes on the one `exec`
  call whose script names `exec_command`, was called in the item's
  round, and whose time from call to output holds the process's start;
  no such call, or more than one, records nothing, as does an item
  whose start Codex lost. Such a process is launched earlier only when
  the script's whole output is the result object `exec_command`
  returned with no `exit_code`: the launch is read from the output
  (`EndRecording::Unknown`, since the text is the script's), and the
  item ends it later. That reading can be taken back: when the item
  shows the process started before the script's call (the script
  printed a `write_stdin` poll of another call's process), that piece
  is removed from the call's background work, the watcher sends the
  turn again without it, and the process goes to the call that held its
  start. Also when a `write_stdin` reported the process's exit before
  its item came, so that the piece has an end already: it is taken back
  all the same (before, it stayed on the call beside the process's real
  launch on another). A printed
  id whose item was already read launches nothing, and an item ends
  work only if its process started no later than the launch was read
  (Codex gives an id to a new process once its last has ended).
  **A call holds every piece of work it left running**, and only a
  code-mode `exec` call holds more than one. A script that yielded is
  its cell, and a process it started that outlives the cell is work of
  the same call beside it, launched and ended by its item: one read
  after the `wait` output that says the cell ended, the only record of
  that end (a process whose item is read before it counts as ended
  inside the script, and a cell never waited on has none of its
  processes recorded). A completed script that left several processes
  running holds each, launched and ended by its own item, one of them
  earlier where the script printed its result. An item under a process
  id the call already holds is a new piece only if its process started
  after that piece's launch was read; an end is for the piece of that id
  launched last that has no end, a taking back for the one launched last
  that has no end or (an ended piece taken back) has one; and a
  `CommandExecution` item is read once, by its `id`. Taking back
  removes that one piece and leaves the call's other work.
  `end_recording` for a process is `Recorded` only in a rollout that
  keeps these items (its first `session_meta` says `history_mode:
  "paginated"`, or an item has already been read; a later
  `session_meta` can be history a fork copied), and `Unknown` in any
  other, where the end is written only if the model asks with
  `write_stdin`. Known gap: unless
  the script printed the result object, a process a script left running
  is invisible while it runs and arrives with its end, and one that
  outlives Codex with no item written is never seen. Every script that
  names `exec_command` may have left a process running, however short
  Codex timed it: a script need not await its command, and when it ends
  the nested call is dropped after its process was stored, with nothing
  killed (Codex source at 0.164.0), so `tools.exec_command({cmd: "npm
  run dev"}); text("started")` completes in 0.0 s with the server
  running. (An earlier bound let go of a script timed under 250 ms, the
  least `exec_command` waits before it returns with its process
  running; such a script's process went unrecorded.) So the watcher
  keeps whole every turn with such a script, for its life, whatever work
  the call already holds (nothing in a rollout says all of a script's
  processes have ended, and no faithful way to release one is in a
  rollout). The cost, on the largest rollout at hand (Codex 0.164, 1339
  lines, 3.6 MB, 101 turns): 22 turns kept at the end, 1.07 MB of turn
  JSON, 87% of what a whole read's turns come to (with the bound: 16
  turns, 0.72 MB). A turn whose background work ended is held through
  the round the end was read in, since Codex writes a process's
  `exec_command_end` at its exit, which a `write_stdin` can report first
  (before, the event could reach a whole read and not the watcher).
  `process_id` is Codex's own handle and is never `BackgroundWork::pid`.
- **`toolpath-gemini`**: a background shell command's `PID` is the
  operating-system process id of the shell the CLI spawned, so it is now
  the work's `BackgroundWork::pid` as well as its `id`; one too long for
  a `u32` is kept as the id alone. With no completion note in the chat
  (`EndRecording::Unknown`), asking the system after that process is how
  a consumer learns whether the command still runs.
- **`toolpath-claude`**, **`toolpath-gemini`**, **`toolpath-opencode`**:
  no change in what is read. A call in these holds one piece of
  background work or none (a Claude Code receipt names one task and a
  resumed subagent runs on the call that resumed it; a Gemini result
  names one PID; an opencode tool part is one task, command or job), so
  `background` is a list of at most one. Each fold finds the piece to
  report on or end by its call and its id.
- The provider crates (`toolpath-claude`, `toolpath-codex`,
  `toolpath-gemini`, `toolpath-opencode`, `toolpath-cursor`,
  `toolpath-copilot`, `toolpath-pi`) and `toolpath-convo`'s own
  `extract_conversation` build calls, results, background work and
  `ConversationMeta` through the constructors.

## Background work, and watchers for every harness — unreleased

Lands in the unreleased `toolpath-convo` 0.12.0, `toolpath-claude`
0.14.0, and the provider crates' next releases.

- **`toolpath-convo`**: **Breaking** — `ToolInvocation` gains
  `background: Option<BackgroundWork>` (a `Vec<BackgroundWork>` as
  released: see the section above, which also replaces the struct
  literal with `ToolInvocation::new`); code that builds a
  `ToolInvocation` with a struct literal must set it (every constructor in
  the workspace does). It records work a call left running after it
  returned: `id` (the provider's id for the work), `kind` (`Delegation`
  for a subagent, `Task` for anything else), `label`, `started_at`, and
  `finished: Option<BackgroundFinish { at, status, summary }>` with
  `status` `Completed | Failed | Stopped | Expired | Ended | Other(String)`
  (`Ended`: ended, how not known). Both enums are exhaustive, like
  `ToolCategory`; a provider's unnamed status goes in `Other`. Running
  means no end recorded; work whose process died reads as running, so
  consumers scope by `started_at` (`BackgroundWork::started_before`).
  `ConversationView::background_work()` and `running_background_work()`
  list it with the call that started it. `ConversationProvider` and
  `ConversationWatcher` gain `reports_background_work()` (default
  `false`), which tells "launched nothing" from "this provider does not
  say". `derive_path` does not carry the field into a `Path`.
  `WatcherEvent::TurnUpdated` is documented to arrive any number of polls
  after its `Turn`, and for turns a watcher never sent as a `Turn`.
- **`toolpath-claude`**: reads background work from receipts (`Agent`,
  `SendMessage` resumes, background or timed-out `Bash`, `Monitor`, MCP
  calls moved to the background) and ends from `<task-notification>`s,
  whether written as a user entry or a `queued_command` attachment: by
  the call they name, by the task's oldest running run when they name
  only the task or a call the transcript never shows (as released, that
  rule is the one the section above states); from `TaskStop` and
  `KillShell`; from a monitor's expiry; and from a resume, which ends
  every earlier run of that agent as `Ended` until a notification naming
  its call says how (final once a later run of the agent has finished,
  when the watcher lets the turn go). An end written before its receipt
  is kept for it, only while a call awaiting its result when the end was
  read still awaits it: in 1598 sampled transcripts no early end met a
  receipt, and none arrived while a call awaited one. A
  result written twice is read once. An entry with an `origin` other
  than `task-notification` is never read as a notification; one with no
  `origin` is, only when its text is nothing but notification blocks.
  **Breaking** (behaviour) — the `ConversationWatcher` trait impl no
  longer drops a tool result written in a later poll than its call: the
  watcher keeps the turns that can still change and emits a
  `TurnUpdated` when a result, a launch or an end arrives, possibly many
  polls later, and for a turn `skip_existing`/`mark_seen` skipped (from
  every file `skip_existing` passes through). A consumer replacing its
  copies converges on a whole read, but for the turns of a conversation
  left by a `/clear`, which the watcher goes on updating and no whole
  read of the new file shows (see the section above). A watcher with a
  role filter holds nothing between polls.
- **`toolpath-convo`** (watchers): **Breaking** — `WatcherEvent` gains
  `TurnRemoved(id)`: a turn sent before that the source no longer has (a
  reverted message, a deleted bubble, a file rewritten without it). The
  `ConversationWatcher` trait now states the consumer contract: `Turn`
  adds, or replaces in place a turn already held (a watcher that reads its
  source again sends every turn again); `TurnUpdated` replaces (adds when
  none is held); `TurnRemoved` drops; within one poll no id is both
  removed and sent; a removal can be transient (a source caught half
  rewritten). **Breaking** — `BackgroundWork` gains `end_recording:
  EndRecording` (`Recorded`, the default and left out of the JSON;
  `Unknown`): whether the transcript will record the
  work's end at all. `is_running()` is now true only for work with no end
  whose end is `Recorded` (so `running_background_work()` lists only
  that); the new `may_be_running()` is any work with no end recorded,
  `has_ended()` any with one, and `state()` gives `BackgroundState::{Running,
  Ended(&finish), Unknown}` (and `Waiting(&report)`, see the section
  above), so `is_running() == false` is never read as ended. A consumer shows `Unknown` work as launched, outcome unknown,
  scoped by `started_at`, or not at all.
- **`toolpath-codex`**: `watcher::ConversationWatcher` follows a rollout:
  each poll reads only the complete lines past its byte offset and feeds
  them to the fold `to_view` now runs one line at a time (ids, parents and
  event ids are fixed when an item is pushed; the whole read is
  unchanged). It holds the latest turns, the current round's, and any
  with a call awaiting output or background work running, and sends
  `TurnUpdated` when one changes. Background work: a yielded `exec` cell
  (ended by `wait`), a unified-exec process (ended by `write_stdin`), and
  subagents (launched by `spawn_agent` or the v2 `SubAgentActivity`
  `started` item, a new run by `followup_task`/`resume_agent`; ended by a
  `completed`/`interrupted` activity, a `FINAL_ANSWER`
  `inter_agent_communication` line, or v1 `wait_agent`/`close_agent`);
  `reports_background_work()` is `true`. A cell's end, and a v1 agent's,
  is written only if the model asks again, so their `end_recording` is
  `Unknown`; a v2 agent's is `Recorded`; a process's is `Recorded` in a
  rollout that keeps `CommandExecution` items and `Unknown` in any other
  (see the section above). A turn the
  watcher let go of forgets its calls, so a command's or patch's end
  written after its round is over (Codex writes it within the round; no
  sampled rollout has one later) reaches a whole read only, a known gap
  pinned by a test (narrowed in the section above: a turn is also held
  through the round its work's end was read in). While the
  rollout does not exist yet, the watcher walks the session tree on its
  first poll and after that lists only the date buckets of today and the
  id's time (`PathResolver::find_recent_rollout_file`), where a new
  rollout lands (for a partial id, today's buckets, matched when exactly
  one stem contains it); `find_rollout_file` looks for a bare
  UUIDv7 in its own day's buckets before walking (and walks, to report
  the id ambiguous, when they hold more than one file with it). The watcher holds
  the turn of `Unknown` work until its end comes. A rollout that shrank
  is read again from its start, with `TurnRemoved` for the turns it no
  longer has. A tool output written as a list
  of content items (`exec` cells) now reads as their text instead of
  dropping the output. `activate_skill` is no longer classed as a
  delegation.
- **`toolpath-gemini`**: `activate_skill` is no longer a `Delegation`: it
  loads a skill's instructions, no other model runs. A background
  `run_shell_command` (`is_background`, or moved to the background) is
  read as `Task` background work, ended by the `[Background command
  completed …]` note the CLI writes under the `inject`/`notify` settings.
  Under the default, `silent`, no end is written, and the chat does not
  name the setting: `end_recording` is `Recorded` for a chat that holds a
  completion note in a turn that is not the model's (a quoted note
  counts for nothing) and `Unknown` otherwise. A note shows the process
  that wrote it had ends on; a resumed chat can span processes, so
  consumers should scope by `started_at`. The settings files are not
  read (they say how the CLI is set now, not when the session ran).
  Delegation is synchronous;
  `reports_background_work()` is `true`. **Breaking** (watcher
  consumers) — the watcher now reads the session as a whole read does (it
  found only the older per-session directory layout before, not
  `session-*.json(l)` files) and sends the whole read's turns (`Turn`,
  `TurnUpdated`, `TurnRemoved`): a sub-agent's turns arrive nested inside
  the delegating turn's delegation, no longer as turns of their own; a
  call's status change that changes no turn sends nothing; a turn carries
  the whole read's parent, group and environment. A poll first stats the
  chat files and the sub-agent folder and reads nothing when none
  changed size or modification time.
- **`toolpath-opencode`**: reads opencode's current schema
  (`session_v2` / `session_message` / `session_part`, which current
  releases write and copy older sessions into) for load, list and the
  watcher, preferring it over the older `session` / `message` / `part`
  tables; before, a store with only the current schema failed (`no such
  table: session`) and a migrated one listed nothing new. The typed
  `read_session` still reads the older tables only;
  `OpencodeConvo::load_view` / `ConvoIO::load_view_with`,
  `derive::derive_session` and `ConvoIO::list_session_heads` read either,
  and path-cli's opencode import, share and cache sync now derive and
  stamp through them, so a current-schema session it lists also derives;
  so does `path show opencode` (the share and import pickers' preview),
  and `p import opencode` with no session and no picker takes the newest
  session of either schema, within `--project` when one is given (it
  ignored `--project` before). `ConvoIO::list_session_metadata` lists both
  schemas' sessions newest first, and counts a migrated session's
  messages as a whole read reads them (the older tables', then the rows
  after the copy); `ConvoIO::list_sessions`,
  `OpencodeConvo::most_recent_session` and `read_all_sessions` (the older
  tables, typed) give none for a store with only the current schema
  instead of failing.
  An assistant message's `snapshot.start` / `end` are diffed in the same
  snapshot repository, by the same code, as the older tables' step
  snapshots. A session both schemas hold (opencode copies it, lossily,
  and keeps the older tables) is read from the older tables, then from
  the current schema for the rows after the copy (told apart by id: the
  older tables' ids, and the ids opencode's migration gives the rows it
  adds, scanning every row), which continue from the copy's last row the
  older tables hold (its turn, and the last older snapshot up to it): such
  a session derives the document it derived before the upgrade (tested
  against the document toolpath 05aae5c7 derived, and equal to it but for
  the attribution fix below), followed by what came after. Any write to a
  copied row after the upgrade is not seen; after a revert into copied
  rows, the reverted turns stay as dead ends and what follows chains to
  the last surviving copied row. **Behaviour** (both schemas) — a turn's file changes
  are attributed by tool category and path: only a file-writing call
  (`ToolCategory::FileWrite`) is matched to the file its input names, its
  path taken relative to the turn's working directory before it is
  compared with the snapshot diff, and the diff's change of that file is
  attributed to it (`tool_id`). Before, every call naming a file was:
  each `read` (and any other call with a `filePath`) made a `file.write`
  change with `operation: "touch"`, and an `edit`/`write` naming its file
  by absolute path (as opencode does) never matched the diff's relative
  path, so its tool-only change replaced the snapshot diff in the
  derived document. `ConversationView.files_changed` and the document's
  `meta.files_changed` now name each file once, relative. A migrated
  session's document is therefore 05aae5c7's with exactly those changes
  (`tests/migrated_store.rs` pins the difference). A turn whose previous
  snapshot the repository does not hold is diffed from its own first
  snapshot rather than not at all. Content items are read part rows first, then inline content, as
  opencode's `withParts` does. A watcher on a session in the older tables
  follows it into the current schema when opencode copies it there. `ConversationWatcher`
  for one session: each poll, in one read transaction with a 2 s busy
  timeout, reads the session's message and part rows' keys and
  `time_updated` (no `data`), compares them row by row with the last
  poll's, and re-renders only the messages that are new, changed or gone,
  and once more on the next poll a message that changed (a second write
  in the same millisecond keeps a stamp); stamps are compared only for
  equality, so a row added, deleted, or rewritten with any other stamp,
  an old one or one after the clock stepped back, is found (missed only:
  a second write in the same millisecond that commits after the next
  poll began, until the message's next write); a message reverted away is sent as `TurnRemoved`, and a poll that
  fails keeps nothing it read. Background work: `task` runs in the
  background (older schema); subagents, background shell commands and
  jobs — Code Mode scripts started in or moved to the background, image
  and video generations, by `metadata.jobID` (current schema) — each ended
  by the `<background-result …>` message opencode prompts the session
  with, named by its `metadata` (opencode writes commands and
  descriptions into the tag unescaped, so a value can hold a quote); opencode writes none when the
  session is torn down, and may not with a revert staged; `reports_background_work()` is
  `true`. A background `task` of the older schema has `end_recording:
  Unknown`: opencode writes its end only when it completes or fails, never
  when it is cancelled; the current schema's work is `Recorded`. `load_conversation` opens the snapshot repo through the
  provider's resolver.
- **`toolpath-pi`**: `ConversationWatcher` reads only the complete lines
  past its offset (re-reading a file Pi rewrote, told by a shrink or by
  the session header's `id`, `version` or `timestamp` changing, as a
  migration changes `version`; a rewrite under the same header and no
  shorter is not seen, pinned by a test; and sending `TurnRemoved` for a
  turn it no longer has) through the same fold as
  `session_to_view`, holding a turn with calls until its results are in
  and the next user turn has come (a second result before then updates
  it, as a whole read takes it). **Behaviour** — a line that is not JSON
  (one a crash tore, which Pi ends with a newline when it reopens the
  session) is skipped with a warning, by the whole read too, where both
  failed before; Pi itself skips it. The session file is looked up by
  file name before any header is read.
  `reports_background_work()` stays `false`: Pi's own tools finish inside
  the call, but an extension's tool may not, and the session does not say.
- **`toolpath-cursor`**: `ConversationWatcher` follows one composer in
  `state.vscdb`: a poll reads the composer header, its head, and each
  bubble row's key, size and rowid, then only bubbles that are new,
  rewritten (an `INSERT` into the `ON CONFLICT REPLACE` table takes a new
  rowid, so a rewrite at the same size shows too; that Cursor writes with
  `INSERT`, as VS Code writes `ItemTable`, is assumed, not verified, and
  if wrong only the old same-size gap comes back), or still streaming or
  running.
  A whole read and the watcher share the code that renders each bubble on
  its own and places the results (fanned-out calls, system text,
  parents); the watcher renders again only the bubbles it read again and
  puts together and sends only the turns whose fingerprint (their
  bubbles' hashes and parent) changed, so a changed poll no longer
  rebuilds and hashes the whole view (on 6000 bubbles, a streaming poll
  26 → 7.4 ms; `tests/watcher_bench.rs`, ignored by default). It keeps each bubble once and only the blobs the
  composer still names. A deleted bubble's turn is sent as
  `TurnRemoved`; a poll that fails keeps no row it read. A settled
  bubble updated in place by a writer that keeps the rowid (`UPDATE`;
  assumed not Cursor's way) at exactly its old size is missed (pinned by
  a test).
  `reports_background_work()` is `false`: background terminals and
  subagents have not been seen stored.
- **`toolpath-copilot`**: `ConversationWatcher` reads only the lines
  appended to `events.jsonl` through the same fold as `to_view`, holding
  the open turn, turns awaiting results or a sub-agent's end, and the
  last assistant turn; a replaced file (a shorter one, another file at
  the path by device and inode on Unix or creation time elsewhere, or one
  whose first line, the `session.start`, is not byte for byte the one
  read) is read again; one no shorter with a byte-identical first line is
  not seen (pinned by a test). A
  turn the consumer has comes as `TurnUpdated` only when it changed,
  `Turn` is only a turn's first sending, and `TurnRemoved` goes for the
  turns it no longer has. A
  `subagent.completed` repeated after its turn was let go of is not kept.
  The default model is the first `session.start`'s; the watcher gives it
  to the turns after that line. Turns written before the first
  `session.start` (never seen: Copilot writes it first) lack it in the
  watcher, where a whole read gives it to them: a known gap, pinned by a
  test.
  `reports_background_work()` is `false`: only `sync` `task` calls have
  been seen.

## path-cli 0.32.0 — 2026-10-07

- **`path-cli`** (0.32.0): path-cli records where each session's path
  lives remotely, in `$CONFIG_DIR/remotes.json` (`version` 1, then
  harness → session id → path URL → record, keyed as the manifest is),
  apart from the manifest, which older path-cli
  builds rewrite without unknown fields. A record sits under the path's
  API URL
  (`<server>/api/v1/u/<owner>/repos/<repo>/graphs/<graph>/paths/<path>`)
  and holds how many steps of the derive the remote has, the id of the
  last of them, the head the remote was last told, and the local
  source's stamp at the time (`modified` and `size`, typed as in the
  manifest, absent when the source provides neither). `path share` and
  `p export pathbase` write one after a successful upload (for a cache
  id, against the session the entry was derived from; anonymous uploads
  write none; a server that lists no paths in its create response
  leaves no record and warns). A session keeps one record per
  destination (server, owner, repo): a repeat share replaces the
  earlier entry. `path resume` writes none: a pulled path becomes a new
  local session. Nothing reads them yet; incremental append and
  `share --all` will.
- **`pathbase-client`** (0.3.0): regenerate from the Pathbase branch
  whose `POST /graphs` answers `GraphCreatedResponse`: an empty
  `document` and `paths[]` naming each stored path's `path.id` and
  `server_id`, for the anonymous route too. `create_graph` and
  `create_anon_graph` return that type instead of
  `GraphDocumentResponse`, hence the minor bump. `build.rs` makes
  `paths` and `TracePath.mutability` optional at generation time, as it
  does `Graph.mutability`, so an older server's response still decodes.
- **`toolpath-cli`** (0.32.0): lockstep bump of the deprecated shim.

## path-cli 0.31.0 — 2026-09-21

- **`path-cli`** (0.31.0): authenticated uploads (`path share`,
  `p export pathbase`) of a document larger than 4 MiB are sent as
  several requests instead of one. The CLI creates the graph with
  `paths: []`, then sends each path as batches of RFC-jsonl lines of at
  most 4 MiB: the first batch to `POST …/graphs/{id}/paths`, the rest to
  `POST …/graphs/{id}/paths/{path_id}/steps`. The batches concatenate to
  the document's RFC-jsonl serialization; the CLI adds no lines of its
  own. A step's signatures travel with the step, a step larger than the
  budget is sent alone, and steps are sent parents-first. A batch
  that fails with a transport error or a 5xx is retried up to 3 times;
  on any other failure the partly uploaded graph is deleted and the
  error is reported (a 413 names the batch, its size, and its largest
  step). Documents at or under 4 MiB, documents containing a `$ref`
  path entry or a path with no steps, and anonymous uploads still use
  the single request. When the server answers `404` or `405` to a
  path's first batch it does not serve the batch routes: the CLI
  deletes the empty graph, prints a note, and sends the whole document
  in one request as before. A server older than this release's
  Pathbase (no `Graph.mutability`) takes that fallback. The batch
  requests are sent with reqwest directly (`Content-Type:
  application/x-ndjson`, 30 s connect and 120 s read timeouts) so the
  status of a response with an undecodable body is kept.
- **`pathbase-client`** (0.2.1): regenerate from the Pathbase branch
  that adds streamed upload. New operations `open_graph_path`
  (`POST …/graphs/{id}/paths`) and `append_graph_path_steps`
  (`POST …/graphs/{id}/paths/{path_id}/steps`, replacing the old
  bare-steps body and full-path response), plus `get_graph_path_stats`,
  `Graph.mutability` (`mutable` or `frozen`),
  `User.kind`/`User.auth_methods`, `Repo.associated_url`, the
  `write_to_frozen` and `invalid_document` error codes, and `409` on
  path update/delete.
  The committed spec keeps the server's `application/x-ndjson` bodies
  and doc links; `build.rs` maps `x-ndjson` to `text/plain` (progenitor
  cannot name `x-ndjson`; the batch handlers read the raw body without
  checking the header) and strips rustdoc link brackets from
  descriptions. `scripts/refresh-pathbase-openapi.sh` no longer drops
  `x-ndjson` operations. `build.rs` makes `Graph.mutability` optional
  at generation time so an older server's response decodes. New
  `encode_segment` percent-encodes a path segment the way the generated
  operations do.
- **`toolpath-cli`** (0.31.0): lockstep bump of the deprecated shim.

## Turns and events become one ordered item stream — 2026-10-13

`ConversationView` replaces its parallel `turns`/`events` vecs with a
single ordered `items` stream that preserves the source's exact
interleaving, and `derive_path` emits `conversation.event` steps at
their position in that stream.

- **`toolpath-convo`** (0.12.0): **Breaking** —
  `ConversationView.turns`/`.events` are replaced by
  `items: Vec<Item>` (`Turn | Event`), with `turns()`/`events()`
  iterators; `ConversationView::turns_since` is removed (it had no
  callers). `derive_path` emits `conversation.event` steps at their
  item position instead of after all turns, and resolves duplicate step
  ids by renaming to `<id>#<n>`.
  `extract_conversation` strips that suffix from item ids and parent
  ids alike, so a rebuilt view carries the ids the source recorded (a
  projector never writes `<uuid>#2` as an entry's own id) and a parent
  always names an item of the view; `derive_path` resolves an id to the
  latest step emitted under it, so the view derives to the same step
  sequence again. For that to hold, a step byte-identical to a renamed
  holder of its id is dropped like one identical to the first holder,
  and a dropped duplicate no longer rebinds its id: the id keeps naming
  the latest step pushed under it.
  The stripper is public as `toolpath_convo::base_id`, which the gemini
  reader now uses in place of its private copy.
  Readers own linkage: a step's `parents` is the item's `parent_id`
  resolved to the step it names (an event's id resolves like a
  turn's). A turn whose `parent_id` is `None` or names nothing emitted
  has no parents; an event in that position attaches to the step
  emitted just before it, so an unchained trailing event cannot become
  an orphan head that reports every turn as a dead end. `derive_path`
  never rewires a recorded chain, and `extract_conversation` restores
  `parent_id` from `parents[0]` for turns and events alike. No transform-recovery keys
  ride in the document (`source_parent` and `event_source_id` are
  gone). Readers whose harness records no linkage chain over the
  ordered item stream, so events sit on the head's ancestry
  naturally. Because a turn may chain onto an event, a projector whose
  target drops events resolves parents with `KeptAncestors`: built from
  the view and the target's rule for which items it keeps, it maps a
  parent id to the nearest kept ancestor (`Item::id` and
  `Item::parent_id` read either kind). New proptest suite pins unique
  step ids, derive → extract → derive stability over randomized
  interleavings with id collisions, that every turn of a chained stream
  is an ancestor of the head however its events are linked, and that
  the step ids and parents derived from any prefix of a stream start the
  full stream's derive; generated turns carry message groups and token
  usage.
- **`toolpath-claude`** (0.14.0): the projector emits events inline at
  their item position — real Claude interleaves attachments and system
  entries with turns; the old trailing pass regrouped them at end of
  file. `wire_order_roundtrip` pins the projected entry-type sequence
  to the captured fixture. Linkage: uuid-bearing entries chain as
  recorded (a `parentUuid` naming an absorbed tool-result carrier is
  redirected to the assistant turn on the way in and to the
  synthesized carrier on the way out); a `compact_boundary` takes its
  `logicalParentUuid` as `parent_id` and the projector writes
  `parentUuid: null` back. Headerless lines (`last-prompt`,
  `ai-title`, `mode`, `permission-mode`, `file-history-snapshot`, …)
  keep their file position end to end: **Breaking** —
  `Conversation.preamble: Vec<Value>` is replaced by
  `Conversation.headerless: Vec<HeaderlessLine>` (`before` = index of
  the entry the line precedes, `raw` = the line), with
  `Conversation::add_headerless`, `Conversation::lines()` (every line
  in file order) and the `Line` enum; the reader, chain merge, writer,
  `rename_session`/`reroot`, `to_view` and the projector all go
  through that position. Previously every headerless line derived at
  the front of the path, so each turn's `last-prompt`/`ai-title`/`mode`
  group inserted steps before the first turn on every append; now the
  derived step ids and parents only grow as the session file does
  (`wire_order_roundtrip` pins this for every prefix of the fixture).
  An already-derived assistant step's tool results still fill in when
  the result line arrives.
  Each headerless event chains onto the item before it, and the
  uuid-bearing entry after a run chains onto the run's last event when
  its wire parent is the item the run hangs from, so the run sits on the
  head's ancestry; the projector resolves that link back past the run
  (`claude-headerless-N` ids). Events of other harnesses (a Codex
  `token_count`, `turn_context`, `agent_message`, …) have no Claude
  form: the projector drops them and resolves parents past them with
  `KeptAncestors`, so an exported session's entries name only user,
  assistant and other Claude entries. One position the IR cannot express: a
  headerless run between an assistant tool-use entry and its absorbed
  tool-result carrier projects before the carrier. That order is a
  guess: the one captured session in the repository records both of
  its runs after the carrier, and they come back before it.
- **`toolpath-codex`** (0.7.0): events interleave with turns at their
  rollout position — a `compacted` marker now derives between its
  surrounding turns instead of after them, pinned through
  derive → extract. The synthesized chain runs over the merged
  item stream, so events sit between the turns they separate. Whether
  a turn is kept is decided when its line is read: an empty assistant
  message stays dropped, and a function call after it opens a synthetic
  assistant turn instead of reviving it, so the step ids and parents
  derived from a growing rollout only grow (`tests/prefix_stability.rs`
  pins every line prefix of the fixtures).
- **`toolpath-gemini`** (0.7.0): split assistant messages group via
  `group_id` with the snapshot counted once.
- **`toolpath-opencode`** (0.6.0): `items` holds the turns followed by
  the part and message events.
- **`toolpath-cursor`** (0.3.0): builds `items` from its turns.
- **`toolpath-copilot`** (0.2.0): `items` holds the turns followed by
  the non-turn events, and the synthesized chain runs over that
  stream.
- **`toolpath-pi`** (0.7.0): builds `items` from its turns; compaction
  stays a System turn. The projector drops events and resolves each
  turn's parent past them, so a Claude or Codex session exported to Pi
  never names a parent it did not write.
- **`path-cli`** (0.30.0), **`toolpath-cli`** (0.30.0): dependency
  bumps for all of the above.

## path-cli 0.29.0 — 2026-09-29

- **`path-cli`** (0.29.0): `path resume` with no input opens a
  terminal UI over the agent sessions in the document cache. It syncs
  the cache, shows the sessions by project over a time window (`t`)
  with lanes, filters on `/`, and resumes the chosen session in its
  source harness and its own directory.
- **`toolpath-cli`** (0.29.0): lockstep bump of the deprecated shim.

## path-cli 0.28.0 — 2026-09-16

- **`path-cli`** (0.28.0): `path resume --remote <dest> --session <id>
  [--project <dir>]` sends a Claude session named by its ID, the way
  `share` and `p import claude` name one, in place of a document. The
  document is derived in memory from the session on disk, so a session
  goes to a host without an import first, and the derived text hashes
  to the same remote session ID. `--project` defaults to the current
  directory. The Claude Code plugin (0.4.0) `/path:resume --remote`
  sends the current session that way, with no import into the cache
  first. `scripts/resume-remote.sh` hands off the same way, and its
  sync is explicit: `--sync` (implied by `--create`) pushes the
  working tree one way with no delete, in place of a probe that
  guessed from the remote session file.
- **`toolpath-cli`** (0.28.0): lockstep bump of the deprecated shim.

## path-cli 0.27.0 — 2026-09-16

- **`path-cli`** (0.27.0): `p import claude --remote <user@host>
  --session <id>` pulls a Claude session back from an ssh host into
  the local cache (behind the `resume-remote` cargo feature). Two
  read-only calls find the session and its chain; each segment is
  fetched with one `cat` and derived locally. The document is rooted at
  the local project directory and records the destination and the
  remote directory under `path.meta.remote`. `-C` is the remote project
  directory, defaulting as for `resume --remote`.
- **`toolpath-claude`** (0.13.4): `resolve_chain_with_map` and
  `build_succession_map` are public. `build_succession_map` builds the
  predecessor to successor map over `(stem, first sessionId)` pairs
  under the rule the on-disk index applies: a dotted stem (a rotation
  artifact) continues nothing.
- **`toolpath-cli`** (0.27.0): lockstep bump of the deprecated shim.

## path-cli 0.26.0 — 2026-09-16

- **`path-cli`** (0.26.0): `path resume --remote` takes launch
  arguments after `--`, appended to the remote `claude -r <id>` (for
  example `-- --permission-mode acceptEdits`). The plan prints them.
- **Claude Code plugin** (0.3.1): `/path:resume --remote` passes through
  anything after `--`. The version bump ensures installed copies receive
  the command update.
- **Dependencies:** update `h2` to 0.4.16, `rustls` to 0.23.45,
  `quinn-proto` to 0.11.15, and `russh` to 0.63.3 for the latest security
  and maintenance fixes.
- **`toolpath-cli`** (0.26.0): lockstep bump of the deprecated shim.

## path-cli 0.25.0 — 2026-09-16

- **`path-cli`** (0.25.0): `path resume --remote` takes `--no-attach`:
  upload and launch as the remote state requires, then print the `ssh -t`
  command that attaches a terminal to the tmux session on stdout and
  exit 0 instead of attaching. Needs no TTY, so an agent tool call can
  run it. Requires `--remote`, conflicts with `--dry-run`. The Claude
  Code plugin (0.3.0) gains `/path:resume --remote <user@host>`, which
  sends the current session to an ssh host and hands the user the
  attach line.
- **`toolpath-cli`** (0.25.0): lockstep bump of the deprecated shim.

## path-cli 0.24.0 — 2026-09-15

- **`path-cli`** (0.24.0): `path resume --remote` attaches this terminal
  to the tmux session after the upload and the launch, over a PTY
  channel: raw mode, keystrokes, output, and resizes forwarded, tmux's
  exit status passed through. Without `--dry-run` the command needs a
  TTY on stdin and stdout. `crossterm` is a new optional dependency of
  the `resume-remote` feature. `scripts/resume-remote.sh` execs the
  command in place of its own attach step.
- **`toolpath-cli`** (0.24.0): lockstep bump of the deprecated shim.

## path-cli 0.23.0 — 2026-09-15

- **`path-cli`** (0.23.0): `path resume --remote` runs the resume it
  plans (behind the `resume-remote` cargo feature). An absent session
  file is uploaded over ssh stdin: the local host projects the
  conversation in memory under the content-addressed ID and the remote
  project directory, and the remote writes a temporary name (0600),
  checks the byte count, and links it into place, so a file that
  appears between the probe and the upload is kept and the upload errors.
  A present file is launched as is: `claude -r <id>` in a detached
  tmux session named `path-<first 8 of the ID>`, with `remain-on-exit
  failed` so a claude that exits non-zero leaves a dead pane whose
  error the attach shows; the probe reports the session and whether
  its pane is dead, and a dead session is killed before the launch. A
  live session is left as is. The command prints the `ssh -t <dest>
  tmux attach-session` command; the attach is the caller's.
  `scripts/resume-remote.sh` hands off to the command after its
  bootstrap steps (VM creation, `--setup` seeding, working-tree sync)
  and attaches when it returns.
- **`toolpath-cli`** (0.23.0): lockstep bump of the deprecated shim.

## path-cli 0.22.0 — 2026-09-14

- **`path-cli`** (0.22.0): `path resume` takes `--remote <user@host>`
  (Claude only) and `--dry-run` behind the `resume-remote` cargo
  feature. The command plans a resume on an ssh host: two read-only
  ssh calls report the remote home, the claude path, tmux, the physical
  project directory, the tmux session state, and the session file's
  existence. `-C` names the remote project directory; the default is
  the local cwd with the local home swapped for the remote home. The
  session ID is the one `p export claude --content-addressed-session-id` gives.
  The plan prints what a run does (attach, launch, or upload).
  `--dry-run` stops after the plan; without it the command stops with
  an error, because upload, launch, and attach are not implemented yet.
  The transport is the internal ssh module, an in-process SSH client
  (`russh`) compiled only with the feature; each probe has a 60s
  wall-clock timeout.
- **`toolpath-cli`** (0.22.0): lockstep bump of the deprecated shim.

## path-cli 0.21.0 — 2026-09-10

- **Fix:** `path auth login` creates `~/.toolpath/credentials.json` with
  mode 0600 from the first byte instead of writing it and restricting it
  afterwards, so a permissive umask never leaves the token readable by
  other users, even briefly.
- **Fix:** error hints name commands that exist. "run `path cache ls`" and
  "run `path import <source>`" (both removed without alias in 0.10.0)
  now read `path p cache ls` and `path p import <source>`, and the
  multi-path error from `path resume` no longer suggests a `split`
  command that never existed.
- **Fix:** `path query --source <name>` warns on stderr when no cached
  document has that source prefix instead of silently answering the
  empty question.
- **`path-cli`** (0.21.0): `p export claude` takes `--content-addressed-session-id`
  behind the `resume-remote` cargo feature. The flag renames the
  session to a content-addressed ID: a v4-shaped UUID from the first
  128 bits of the SHA-256 of the input document's RFC 8785 (JCS) form.
  The same document yields the same ID on every run, so a second
  export of it into the same project is refused instead of duplicated.
  `--cwd` does not change the ID. The `--output` message names the
  session ID. `scripts/resume-remote.sh` exports with the flag and
  reads the remote session ID back from the JSONL.
- **`path-cli`** (0.21.0): `p export claude` takes `--session-id <UUID>`,
  without the feature. It renames the projected session the way
  `--content-addressed-session-id` does, to the ID the caller gives. The
  document's own session is not touched, so one document exports as
  several sessions. A value that is not a UUID is rejected at parse
  time, and the flag excludes `--content-addressed-session-id`.
- **`path-cli`** (0.21.0): `p export claude` takes `--new-session-id`,
  without the feature. It renames the projected session to a fresh
  random v4 UUID, so a second export of one document gets an address
  of its own. The export names the session it wrote on stderr in
  every output mode, stdout included, because a random ID is
  otherwise only readable out of the JSONL.
- **`toolpath-cli`** (0.21.0): lockstep bump of the deprecated shim.

## toolpath-claude 0.13.3 — 2026-09-10

- **`toolpath-claude`** (0.13.3): `Conversation::rename_session(id)` sets
  the session ID everywhere the format carries it: `session_id`, every
  entry's `sessionId` that is present, and every string-valued
  `sessionId` key in preamble lines at any depth.

## path-cli 0.20.0 — 2026-09-10

- **`path-cli`** (0.20.0): new cargo feature `resume-remote`, off by
  default. It gates `p export claude --cwd <dir>`, which roots the
  session: the directory becomes the `cwd` of every line that carries
  one; it must be an absolute POSIX path in normalized form (no `.`,
  `..`, or empty component; one trailing `/` is dropped), does not have
  to exist on this machine, and conflicts with `--project`. Message
  content and tool results are not touched. `scripts/resume-remote.sh`
  builds with the feature and passes the flag.
- **`toolpath-cli`** (0.20.0): lockstep bump of the deprecated shim.

## toolpath-claude 0.13.2 — 2026-09-10

- **`toolpath-claude`** (0.13.2): `Conversation::reroot(dir)` sets the
  directory everywhere the format carries it: `project_path`, every
  entry's `cwd` that is present, and a top-level `cwd` on a preamble
  line.

## toolpath-cli 0.19.0 — 2026-09-05

- Follow `path-cli` to 0.19.0. The shim's dependency was still pinned to
  `version = "0.18.0"`, which for a `0.y.z` crate means `>=0.18.0, <0.19.0`
  — unsatisfiable once `path-cli` reached 0.19.0, so the shim could not
  resolve at all. Because `toolpath-cli` is excluded from the workspace
  (it and `path-cli` both build a binary named `path`), neither
  `cargo build --workspace` nor CI ever saw it, and the break would first
  have surfaced in `scripts/release.sh` at the Tier 4 publish — after the
  other crates had already gone to crates.io.

## path-cli 0.19.0 — 2026-09-03

- `[[project]]` rules in `~/.toolpath/config.toml` can select by
  `origin` — the `owner/name` of the `origin` remote of the repository
  enclosing the session's directory — instead of, or as well as, `dir`.
  A rule that names the repository rather than a place it sits follows
  the checkout when it moves or is renamed, covers every worktree
  without naming one, and is the same on every machine, so a
  version-controlled config need not carry a directory layout.
  Matching is case-insensitive, and the URL forms git accepts
  (`https://`, scp-style `git@host:owner/name`, `ssh://` with a port,
  with or without `.git`) all resolve to the same pair.
- Precedence: any matching `origin` rule beats every `dir` rule —
  identity over location — and among `origin` rules the first in the
  file wins, since they match exactly. `dir` ranking is unchanged. A
  rule carrying both selectors must satisfy both. The repository is
  looked up at most once per resolve and only when a rule asks for it,
  so a config of pure `dir` rules touches no repository.
- The two selectors differ in what they survive: `dir` is pure path
  logic and still matches a checkout that has been deleted, while
  `origin` needs the checkout to exist.
- `path config edit` now rejects a `[[project]]` rule with neither
  `dir` nor `origin`, and one whose `origin` is not a bare
  `owner/name`. Previously a rule without `dir` failed to parse with a
  serde message; the error now names the rule and what it is missing.

## toolpath-claude 0.13.1 — 2026-08-25

- **Fix:** `.orphaned-*` rotation artifacts are no longer classified as
  chain successors. Their mangled stems made every entry read as a
  bridge entry, silently dropping the whole segment's turns and token
  usage from the merged conversation (#236). Dotted stems are now
  classified standalone — and deliberately excluded from
  `list_conversations`, because a derived document id truncates the stem
  to 8 characters, which for an orphan equals its parent session's
  prefix and would collide in the cache. Ingesting orphans arrives with
  the full-stem id work. `read_segment` reads them directly today.
- **Fix:** bridge-entry filtering in `read_conversation` now skips only
  the *leading* bridge run of a successor segment — the copied
  predecessor tail — instead of every entry with a foreign `sessionId`.
  A foreign id deeper in a segment is data and is kept.

## toolpath-claude 0.13.0 — 2026-08-23

- **Breaking:** `Conversation.segment_ids` replaces `Conversation.session_ids`.
  The field lists the JSONL segment ids merged into a chained
  conversation, in chain order. The name matches the crate's segment
  vocabulary (`read_segment`, `list_segments`) and is distinct from
  `Conversation.session_id`, the chain head. Semantics are unchanged:
  empty for single-segment conversations. `ConversationView.session_ids`
  in `toolpath-convo` keeps its name.

## toolpath-claude 0.12.3 — 2026-08-21

- `ConversationWriter::write_conversation<W: Write>(&conv, w)` writes a conversation in Claude Code session-file layout: preamble lines, then entries, one JSON value per line, newline-terminated. It is the write-side counterpart of `ConversationReader::read_conversation`. `p export claude` writes through it.

## toolpath 0.7.1 — 2026-08-14

Adds an optional `description` field to `StepMeta`, `PathMeta`, and
`GraphMeta` (issue #181): a human-readable summary of the object itself,
distinct from `intent`, which records the initial goal of the work. The
field is promoted from `additionalProperties` to a first-class key in
the JSON Schema and typed structs, and carried through the JSONL
`PathOpen`/`PathMeta` line kinds, so existing documents are unaffected.
The schema and RFC descriptions of `intent` were reworded to match its
actual definition.

## `path config edit` — 2026-08-14

- **`path-cli`** (0.18.0): new `path config` porcelain command, starting
  with `path config edit`: opens `~/.toolpath/config.toml` in
  `$VISUAL`/`$EDITOR` (multi-word values like `code --wait` work; `vi`
  is the fallback), creating the file from a fully commented template
  on first use. After the editor exits, the file is validated — TOML
  parse plus the remote grammar of every `[[project]]` rule — so a typo
  surfaces immediately instead of at the next `share`.
- **`toolpath-cli`** (0.18.0): lockstep bump of the deprecated shim.

## Parallel `path query` execution — 2026-08-14

`path query` now evaluates cache documents on a thread pool. For the
plans that treat every file independently (`PerFileStream`,
`Decompose`), the whole per-file pipeline — read, parse, wrap, filter,
render — runs on rayon workers, with only ordered output assembly on
the main thread; `Slurp` plans parallelize the parse/wrap phase only
(the merged jaq array is `Rc`-based and must be built on one thread).
Output is byte-identical to the sequential scan — same ordering, same
warnings, same error precedence — enforced by tests pinning the
parallel building blocks against the sequential engine.

Measured on a real 97-doc / 114 MB cache (M-series, medians of 5):
streamed and decomposed queries drop from ~0.95 s to ~0.31 s (~3.1×),
slurped queries improve ~1.2×. On an even 60-doc / 56 MB synthetic
cache the same queries run ~4.7× faster (e.g. `length` 966 ms →
206 ms).

- **`path-cli`** (0.17.0):
  - `query/mod.rs`: plan dispatch (`execute_plan`) and a chunked
    parallel driver (`for_each_file`) that preserves selection order,
    per-file warning order, and explicit-file error positions.
  - `query/filter.rs`: per-file worker evaluation (`render_file`,
    `partials_file` — partials cross threads as compact JSON bytes and
    are reparsed on the consuming thread), a per-thread compiled-filter
    cache, and `reduce_partials` shared by the sequential and parallel
    drivers so the zero-file rule lives once.
  - The emscripten (playground) build keeps the sequential engine —
    no threads there.

## Configured share remotes for `path share` — 2026-08-12

- **`path-cli`** (0.17.0): `path share` now resolves a default share
  remote from the session's own directory (the project for path-keyed
  harnesses, the recorded cwd otherwise — from `path.base` when no
  `--project` is in play). The mapping lives in `~/.toolpath/config.toml`:
  `[[project]]` rules with `dir` (subtree match, `~/`-expandable; most
  specific wins) and `remote` — either a bare `owner/name` (a Pathbase
  repo on the credentialed/default server) or a canonical Pathbase repo
  web URL (`https://<host>/u/<owner>/<name>`), which also carries the
  server. The URL scheme is the extension point for future backends;
  unknown schemes are rejected today.

  Precedence: `--repo` flag, then config, then today's behavior
  (`<you>/pathstash`); `--url` beats a URL remote's embedded server. A
  resolved remote prints a `Sharing to <remote> (<origin>)` provenance
  line before uploading. Configured remotes require an authed upload:
  hitting one while logged out is an error with a `path auth login`
  hint rather than a silent anonymous upload; explicit `--anon` opts
  out of the mapping entirely.

  A repo-tracked `.toolpath.toml` variant (team commits the mapping,
  every clone follows it) was built and pulled back out: a committed
  file silently redirecting other users' uploads needs a first-use
  consent flow first — deferred to issue #179.
- **`toolpath-cli`** (0.17.0): lockstep bump of the deprecated shim.

## Plugin `/path:resume` + `/path:link-pr`; export clobber guard — 2026-07-30

Two new plugin commands (plugin `path` 0.2.0), plus the guard that keeps
same-machine round-trips from destroying local history. (The two
resume-blocking projector fixes discovered in the same investigation
shipped separately — see "Projected Claude sessions are resumable
again" below.)

- **`path-cli`** (unreleased): `p export claude --project` refuses to
  overwrite an existing session file (the error names the id and
  suggests `claude -r`); a new `--force` flag restores the old
  clobbering behavior. Found the hard way: same-machine round-trips
  (share your own session, then resume it) silently replaced the richer
  local original with the lossy projection. `path resume`
  short-circuits the same case — an already-local session skips
  projection entirely and resumes the local copy, which may be newer
  than the shared document.
- **Plugin `path` 0.2.0** — two new commands:
  - `/path:resume <pathbase-url>` fetches a shared session and projects
    it into the current project, then hands the user the exact resume
    step (`/resume <id>` in the running UI, or `claude -r <id>`). The
    running TUI cannot be switched programmatically — Claude Code has no
    such mechanism — so the handoff is the floor. The clobber guard
    lives in the CLI (see above), so an already-local session turns
    into a direct `/resume <id>` handoff instead of an overwrite.
  - `/path:link-pr [pr]` shares the current conversation (same selection
    and auth rules as `/path:share`) and appends the Pathbase link to a
    PR description — the PR from the arguments, else the current
    branch's, else the one under discussion. Idempotent: an already
    linked URL is not added twice.

## Projected Claude sessions are resumable again — 2026-07-30

Two fixes found by live-resuming a projected session against the real
API. Together they broke resume for most projected sessions.

- **`toolpath-claude`** (0.12.2): `ContentPart::Thinking` serializes a
  `None` signature as an **absent key** instead of `"signature": null`.
  The Anthropic API rejects a null signature outright
  (`400 …thinking.signature.str: Input should be a valid string`), so
  any projected session containing thinking blocks — most real agent
  sessions — failed on the first message after resume. An absent
  signature is tolerated: the thinking block is dropped on replay, per
  the documented writer contract in
  `docs/agents/formats/claude-code/writing-compatible-jsonl.md`. Real
  signatures still round-trip untouched.
- **`path-cli`** (0.16.1): the Claude JSONL export now ends
  with a trailing newline. Claude Code appends to the projected file on
  resume, and without one the first appended entry landed on the same
  line as the last projected entry, corrupting the JSONL.

## Claude Code plugin — `/path:share` and `/path:query` — 2026-07-29

Adds a Claude Code plugin so users get the `path` CLI without a manual
install: `/plugin marketplace add empathic/toolpath`, then
`/plugin install path@toolpath`.

- **`.claude-plugin/marketplace.json`** (marketplace `toolpath`) +
  **`plugins/claude-code/`** (plugin `path` 0.1.4). Future harness
  integrations land as siblings under `plugins/`.
- Two slash commands: `/path:share` uploads an agent session to Pathbase
  (defaults to the current conversation, identified exactly via
  `$CLAUDE_CODE_SESSION_ID`; takes a session hint, `--harness`, and the
  `share` pass-through flags) and `/path:query` answers questions about
  the local session cache, translating plain English into jaq filters.
  Session listings are fetched lazily as tool output, never embedded in
  the command context: eager embedding re-injects old session titles as
  prompt text, where the harness re-expands `@path` file mentions.
- No committed binaries: both commands run through
  `plugins/claude-code/scripts/ensure-path.sh`, which prefers an
  existing Toolpath install, else downloads the latest GitHub release
  (sha256-verified, same logic as `install.sh`) and installs globally to
  `~/.local/bin` (`~/.toolpath/bin` when a foreign `path` binary claims
  the name). Warns when the resolved CLI predates the plugin's
  `MIN_VERSION`.
- Command docs encode two discovered constraints: inline `!` context
  commands and model-issued Bash must avoid `$PWD` (Claude Code's
  permission checker rejects non-statically-analyzable commands — the
  `sessions` helper mode exists for this), and `--project` must be
  absolute (path-cli does not canonicalize relative values; `.` silently
  matches nothing).
- Tests: `scripts/test-plugin.sh` — manifest consistency plus offline
  bootstrap tests against a stubbed curl/release (resolution order, exec
  and sessions modes, min-version warning, clean install, foreign-name
  fallback, checksum rejection) — wired into `quality_gates.sh` as the
  new `plugin` gate; plugin shell scripts join the shellcheck gate.

## `path p cache sync` — incremental session ingestion — 2026-07-16

Adds `path p cache sync [types…]`, the first step toward a cache that
fills itself: it enumerates sessions across the installed agent
harnesses and derives into the cache only what is new or changed since
the last sync, so users no longer have to `p import` each session by
hand.

- **`path-cli`** (0.16.0):
  - `path p cache sync
    [claude|gemini|codex|opencode|cursor|pi|copilot|git]…` syncs the
    named artifact types; with no arguments it syncs every harness.
    Per-type summary on stderr (`claude   3 new, 1 updated, 240
    unchanged`); on a default run, harnesses with no sessions stay
    silent, explicit types always report. Derivation failures warn and
    tally as `failed` without aborting the run.
  - The provider-specific halves of sync live behind a per-provider
    `ArtifactSource` trait (`sync/sources.rs`: enumerate / stamp /
    derive, one impl per provider) with the engine
    (`sync/engine.rs`) never matching on artifact type — a provider
    change is a change to that provider's source, not to the engine.
    Sources derive through the same provider managers as `p import`
    (the `derive_*_session_with` helpers), so listing and derivation
    always agree on provider roots. The engine draws no UI: it
    reports through a `SyncObserver` trait (`&mut ()` for a silent
    sync), and the stderr progress line + summary live in the
    command layer (`cmd_cache.rs`).
  - The sync manifest at `~/.toolpath/manifest.json` maps artifact type →
    artifact id → `{path?, cache_id?, modified?, size?, synced_at}`.
    Change detection is stat-level — source mtime + size for the
    file-backed providers, the DB row's updated-at for opencode/cursor
    — so deciding "nothing changed" reads no session bodies and a
    no-op sync is milliseconds. An all-`None` stamp can never vouch
    for a record in the unchanged gate — unknowable freshness
    re-derives. The manifest is written atomically (temp file +
    rename, `0600`) and checkpointed every 10 writes with derives
    running newest-first, so an interrupted first run keeps nearly
    everything it derived — and spent its time on the sessions that
    matter most. Pending work reports progress on stderr (live
    `<type> done/total` on a TTY, a plain line every 25 items
    otherwise; no-op syncs stay silent).
  - Manifest writers are serialized by an advisory lock
    (`manifest.json.lock`) and every write is a locked read-merge-save —
    sync checkpoints merge only the records the run wrote — so
    concurrent invocations union their records instead of clobbering
    each other.
  - Sync owns refresh semantics: it overwrites cache entries it
    re-derives (no `--force` needed), while manual `p import` keeps its
    error-on-hit default. Sessions deleted upstream keep both their
    cache document and their manifest record.
  - The manifest is an artifact *index*, not just a cache inventory:
    `cache_id` on a record is optional, and a record without one means
    "known, not materialized". `p cache rm` downgrades records instead
    of orphaning them (the next sync re-materializes the doc), and
    sync verifies doc existence before skipping, so out-of-band
    deletions self-heal too.
  - `p import` and `share` record what they write: session derives
    carry a provenance `ArtifactRef` (source stamped before the read,
    in `DerivedDoc.provenance`), and the cache write upserts the
    manifest — so sync never re-derives an artifact that import or
    share just produced, and re-importing an artifact whose record is
    still fresh is a friendly no-op instead of an exists-error.
    `ArtifactType` gains `Git`: git imports are recorded (repo path +
    `<repo-tag>-<graph-id>` id) but never re-derived by sync, since
    repos aren't discoverable. Github and pathbase stay out of the
    manifest — remote services, not artifact sources.
  - Claude fingerprints cover the whole session chain. Claude Code
    rotates to a new JSONL file on continuation (plan-mode exit,
    resume, fork) while `list_conversations` keys the chain by its
    *oldest* segment — appends land in the newest file, so statting
    the head file would freeze the fingerprint at the first rotation
    and sync would never see later turns. All three stamp sites
    (enumeration, import provenance, the `share` fast path) share
    `claude_chain_stamp`: max mtime across the chain's segments plus
    the sum of their sizes — exactly the files `read_conversation`
    merges, so the fingerprint and the derived doc move in lockstep
    however rotation behavior shifts across Claude Code versions.
    Import also normalizes its manifest key to the chain head, so
    importing a successor-segment id records the artifact sync will
    look for.
  - `share` uploads straight from the cache when the picked session is
    unchanged since its last sync (manifest stamp matches a fresh stat
    and the doc exists) — re-deriving would reproduce the same bytes.
    The freshness stat targets that one artifact directly, no sibling
    enumeration; a grown session steps around the fast path and
    derives as before.
  - Copilot participates in sync like every other harness: an
    `ArtifactType::Copilot` with stat-only enumeration over
    `session-state/<id>/events.jsonl`, and per-session import loops
    with provenance.
  - `path query` now syncs before it reads, scoped to the query's own
    flags: `--source claude` syncs only claude, `--id` prefixes narrow
    likewise, a bare cache-wide query syncs every type, and
    `--input`-only queries never touch the cache. Output is quiet
    unless something was actually ingested (`synced claude: 3 new, 1
    updated`), a sync failure degrades to querying the cache as-is,
    and `--no-sync` opts out. This is the piece that makes the cache
    an implementation detail: a new user can run `path query` with no
    setup and get their sessions.
  - `--project-under <dir>` on `p cache sync` and `path query`
    restricts ingestion (and the query's reads) to sessions whose
    project directory (recorded cwd) is under a directory. Stat gate first, always: unchanged+cached artifacts skip
    before any scope check; only artifacts that would cost a derive get
    the constraint, with a one-line peek for codex and copilot (whose
    cwd lives inside the session file) memoized into the manifest so it
    happens at most once per artifact — and a derive never clobbers the
    memoized peeked cwd. The copilot peek tolerates `session.start`
    anywhere in the first lines and top-level cwd keys. Claude project
    matching happens in slug space (its dir slugs are lossy), and pi
    project scoping compares in its dir-encoded space so hyphenated
    paths match. Out-of-scope artifacts are noted in the manifest
    ("known, not materialized") but not derived, tallied separately
    (`N out of scope`), and never touch a materialized record's stamp.
- **`toolpath-codex`** (0.6.1, extends the bump below):
  `session_id_from_stem` is public — the trailing UUID of a rollout
  filename stem (or the whole stem when it has none), the same
  extraction the reader uses for `Session.id`'s filename fallback.
  Codex sync enumeration and import provenance stamp ids through it
  instead of a CLI-side copy of the filename convention.

## One artifact-type layer and per-session imports — 2026-07-16

Groundwork for a cache that fills itself: one enum for artifact
sources, per-session derive plumbing in every import flow, and cheap
session-fingerprint APIs in the provider crates.

- **`path-cli`** (0.16.0):
  - `ArtifactType` (in `artifact.rs`) is the general enum naming
    artifact sources; `--harness` filters and import cache-id prefixes
    all use it (it absorbs the former `HarnessArg`). The `Harness`
    enum stays as the harness-only layer that `share`/`resume`
    `--harness` take — you can't resume into a git repo — mapping into
    the general enum via `Harness::artifact_type()`. `SessionRow`
    generalizes to `ArtifactRow` (its `message_count` is now optional,
    for future non-session artifact kinds).
  - Cross-command machinery moved out of the command modules into
    modules of its own: `artifact.rs` (`ArtifactType`), `harness.rs`
    (`Harness`, `HarnessBundle`, the provider not-found probes),
    `cache.rs` (the document store: `write_cached`, `cache_ref`,
    `list_cached`, `make_id`, …), and `derive.rs` (`DerivedDoc`, the
    per-session `derive_*_session` helpers, the Pathbase fetch).
    `cmd_*.rs` files hold only their command's argument surface and
    flow.
  - Every import flow loops per-session derive helpers
    (`derive_*_session_with`, one per provider, each usable with an
    injected provider manager) — explicit `--session`, picker
    multi-select, `--all`, and the most-recent fallbacks — and `--all`
    warns-and-skips unreadable sessions instead of aborting the batch.
    **Breaking**: `p import pi --all` now emits one Path document per
    session, consistent with every other provider (it previously
    produced a single combined Graph).
  - **Maximal ingest**: thinking blocks are always derived for claude
    and gemini (**breaking**: `p import gemini` loses its
    `--include-thinking` flag). Uploads, the local cache, and `resume`
    all carry the full derivation.
  - Claude derives leave `DeriveConfig.project_path` unset so
    `path.base` comes from the session's own recorded cwd rather than
    the lossy project-dir slug, falling back to the caller's
    `--project` when no cwd was recorded.
- **`toolpath-gemini`** (0.6.1): new `PathResolver::list_session_entries`
  returns each session's listing id, inner `sessionId`, and backing
  file/dir path, and `peek_session_id` is now bounded — it scans the
  first 4 KiB of a main chat file (identity fields lead the JSON) and
  falls back to a full parse only when they don't (including when a
  small file declines in the prefix). `list_sessions` delegates to it
  unchanged. This lets callers fingerprint gemini sessions without
  reading chat bodies.
- **`toolpath-claude`** (0.12.1): `ClaudeConvo::session_chain` is now
  public — it resolves the full session chain for a session id (oldest
  segment first), which lets callers fingerprint a conversation across
  rotations without reading bodies. It rides the same cached chain
  index as `list_conversations`, so calling it after a listing costs
  no extra IO.
- **`toolpath-codex`** (0.6.1): new `list_session_ids` on
  `CodexConvo`/`ConvoIO` lists session ids (rollout filename stems)
  from a single directory walk with no file reads, and
  `find_rollout_file` resolves a full stem directly through its
  `YYYY/MM/DD` bucket instead of walking the tree. Together these make
  enumerate-then-read (`p import codex --all`) one parse per file.

## Derive: resolve duplicate step ids — 2026-07-01

- **`toolpath-convo`** (0.11.1): `derive_path` now guarantees the derived
  path's step ids are unique. Sources reuse ids across distinct records
  (Claude Code reuses `uuid` on `attachment` lines, so two unrelated events
  arrive with the same id), and carrying a duplicate through breaks any
  consumer that keys on the id (e.g. a store with a
  `UNIQUE (path_id, step_id)` constraint). Collisions are resolved before the
  path is returned: a byte-identical re-emission is dropped, and a
  same-id-but-different step is re-IDed to `<id>#<n>` so no data is lost.
## New provider: GitHub Copilot CLI (preview) — 2026-06-30

Adds **`toolpath-copilot` 0.1.0**, a forward provider that derives Toolpath
documents from GitHub Copilot CLI (`@github/copilot`) sessions under
`~/.copilot/session-state/<id>/events.jsonl`.

- Parses the `events.jsonl` stream (`session.*`, `user.message`,
  `assistant.*`, `tool.execution_*`, `subagent.*`, `skill.*`, `hook.*`,
  `abort`) into `toolpath_convo::ConversationView` and hands off to the shared
  `derive_path`. Tool names are classified into the `ToolCategory` ontology;
  file writes whose args carry full content get a `raw` unified-diff
  perspective. Tool `start`/`complete` pairing uses a correlation id when
  present and falls back to positional pairing when absent (the id field is
  unverified), so an id-less stream doesn't double-count tool calls.
- Reads git context (root / repository / branch / revision) from the sibling
  `workspace.yaml` into `Path.base`, via a tolerant key-scan parser (no YAML
  dependency — the file's schema is itself reverse-engineered).
- **Preview / schema partly verified.** Copilot CLI's `events.jsonl` format is
  undocumented. First built from docs + reverse-engineering, then **verified
  against a first-hand capture at `copilotVersion` 1.0.67** — which corrected
  several guessed field locations (cwd/git under `session.start.context`, tool
  results under `result.content`, `copilotVersion`, `reasoningText`,
  `outputTokens`) and confirmed the envelope + core event types. Types not seen
  in that session (`subagent.*`/`skill`/`hook`/`abort`/`shutdown`/compaction) and
  the `checkpoints/` format remain unverified; the parser stays tolerant.
- Adds the on-disk format reference at `docs/agents/formats/copilot-cli/`
  (folder, every claim confidence-tagged) and its verification checklist.
- Wired into the CLI **both directions**: forward (`path p import/list/show
  copilot`, `path share`) and reverse via a new `CopilotProjector`
  (`path p export copilot`, `path resume`). Resume/export write
  `~/.copilot/session-state/<id>/` + a `session-store.db` `sessions` row
  (INSERTing only a fresh id, never touching existing sessions). **✅ Verified in
  copilot 1.0.67:** a projected session loads and resumes in the real
  `copilot --resume`; the loader's writer contract (UUID `id`/`parentId`,
  offset-ISO timestamps, `turnId`, `messageId`, non-empty `toolCallId`, full
  `session.start` shape) is documented with verbatim errors in
  `docs/agents/formats/copilot-cli/writing-compatible.md`. Also validated by the
  cross-harness conformance matrix (`test-fixtures/copilot/`) + a round-trip test.
- Bumps **`path-cli` to 0.15.0** (new `toolpath-copilot` dependency, the new
  subcommands, Copilot in `path share`/`path resume`, and `uuid` `v4`).
- The Copilot **resume loader contract** was mapped from live `copilot --resume`
  runs and codified in `docs/agents/formats/copilot-cli/writing-compatible.md`
  (9 requirements, each with its verbatim rejection): UUID `id`; offset-ISO
  `timestamp` on every event; present `parentId` (UUID/null); `session-store.db`
  row; full `session.start` shape incl. `startTime`; `turnId` and `messageId` on
  turn-scoped events; non-empty `toolCallId`; and `subagent.*` fields
  (`toolCallId`/`agentName`/`agentDisplayName`/`agentDescription`). Verified on a
  27-event session **and** a 5817-event session with sub-agents.
- **S-tier verification**: a real feature-elicit session (shell, create/edit/
  view, glob+grep, errored read, real sub-agent, reasoning, per-message +
  shutdown tokens) captured live at 1.0.68 now drives the cross-harness matrix
  (`test-fixtures/copilot/convo.jsonl` — tokens and sub-agent included, no
  dodges) and new crate tests (`real_fixture_roundtrip.rs`: forward invariants,
  projection round-trip fidelity, wire-level serde value-identity). The capture
  corrected the `session.shutdown` parser (`tokenDetails.{…}.tokenCount`;
  model-keyed `modelMetrics`), resolved sub-agent semantics (`subagent.*` are
  thin markers sharing the `task` tool's `toolCallId` — delegations pair by it,
  ids preserved through projection), and upgraded file fidelity to
  **Codex-grade** (native `edit`/`create` embed the real file-state diff in
  `result.detailedContent`; the forward path now consumes it). Live loop
  committed as `scripts/verify-copilot-live.sh` (isolated-home loader check +
  resumed-model context probe — the probe answers session-specific questions
  correctly); `scripts/capture-elicit-fixtures.sh` learned copilot.
- File edits now **render as diffs** in a resumed session: `FileWrite` tool calls
  project to Copilot's native `edit`/`create` shape with a git-style unified diff
  in `result.detailedContent` (mapping a Claude `Edit`/`Write` accordingly). See
  `docs/agents/formats/copilot-cli/file-fidelity.md`.
- Adds the missing **`path p export copilot`** plumbing command (the projector
  was previously reachable only via `path resume`): `--project <dir>` writes a
  resume-ready session under `~/.copilot/session-state/<id>/`, `--output <file>`
  or stdout emit the projected `events.jsonl`.
- Session token total now **merges `session.shutdown` totals** even when
  per-message `outputTokens` are present: Copilot only reports `output`
  per-message, so the session's input + cache totals (≈222k in the real
  fixture) live on the shutdown and were being dropped. Output comes from the
  per-message sum; input/cache from the shutdown.
- **`toolpath-pi` 0.6.1**: decode a zero wire `input` as `None` (the wire can't
  express "unknown", so a zero written by a foreign-source projection must not
  round-trip to `Some(0)` — same absence rule already applied to its cache
  fields).

## `path query` — query the local cache with jaq — 2026-06-29

Adds `path query`, a porcelain that loads every step in the local cache
(`~/.toolpath/documents/`) into a single JSON array and transforms it with
an in-process jaq (pure-Rust jq) filter. Selection, projection, ranking,
grouping, and top-N are all just jaq, so one command answers "find every
turn that mentions `RefCell`", "which sessions touched `cmd_resume.rs`?",
"the 10 steps that cost the most tokens", and so on.

- **`path query [scope flags] '<jq filter>'`** — each array element is a
  Toolpath step (`step`/`change`/`meta` verbatim) wrapped with `cache_id`,
  `path` (the parent path's `id`/`base`/`meta`), and `dead_end` (whether the
  step is off the head's ancestry). The filter is required, as in jq (`.`
  emits the array unchanged); running one is the same as piping that array
  to `jq`. Output mirrors jq:
  pretty on a TTY, compact when piped (`-c` forces compact), and `-r`
  prints string results unquoted (pipe a column of ids/paths into another
  command, or read a turn's text/diff unescaped).
- **Scope flags.** File selection (before parse): `--source <name>`
  (cache-id prefix, e.g. `claude`/`git`), `--id <cache-id>` (repeatable),
  `--input <file>` (`-` for stdin, repeatable). Content scoping (per path):
  `--project <path>` (matches a `file://` base) and `--kind <selector>`
  (semver-prefix match, e.g. `agent-coding-session/v1`). Everything else is
  a jaq predicate on the real structure.
- **`path kind`** — the cold-start companion: lists the kinds the binary
  bundles a spec for; `path kind <kind>` prints that kind's bundled
  `schema.json` (the per-field type + semantics reference for writing
  filters). A trailing `/<version>` pins a version with the same prefix
  rule as `--kind`.
- **Streaming executor (no flag).** So the whole cache needn't sit in memory,
  the executor *reads the filter*: it parses the jaq into its AST and, when it
  can prove the shape decomposable, runs per document with a bounded merge —
  element-wise `.[] | …` filters stream one doc at a time, and algebraic
  aggregations split into a per-file partial + combine (`map(…)`, top-N
  `sort_by(k) | .[:N]`, `length`). A global top-N is a subset of the per-file
  top-Ns, so the answer is identical. Anything not provably decomposable falls
  back to the whole-array path — including scalar `add` (float sums
  re-associate), `min`/`max` (empty partitions yield null), `group_by`, and
  `unique` —
  which is still lean (values held once, no whole-cache byte buffer). The
  planner never changes an answer — validated by tests asserting streamed
  output equals slurp byte-for-byte. `TOOLPATH_QUERY_EXPLAIN=1` prints the
  chosen strategy to stderr.

**Breaking** (pre-1.0): the former `path query` subcommands change.
`ancestors` moves to `path p query ancestors`; `dead-ends` and `filter`
are gone in favor of jaq forms — `path query 'map(select(.dead_end))'` and
`path query 'map(select(.step.actor | startswith("agent:")))'`. `path-cli`
0.14.0 → 0.15.0; adds the `jaq-core`/`jaq-std`/`jaq-json` dependencies.

## Token usage: once per message, with per-step attribution + kind v1.1.0 — 2026-06-17

Fixes token over-counting in derived documents (~3× output-token
inflation on real Claude sessions, unbounded on Codex) and adds per-step
token attribution where the source genuinely reports it (Codex). Two
over-counting bugs, one spec gap, plus a capability the corrected reads
make possible. Verified against every Claude session and all Codex
sessions on disk, and cross-checked against the Anthropic streaming API
reference and OpenAI's codex issue tracker.

- **Claude**: Claude Code writes one JSONL line per content block of an
  assistant API message, repeating the message-level `usage` on every
  line. `toolpath-claude` emitted one step per line, each carrying the
  full usage — so summing `token_usage` per step over-counted by the
  block count, and the disambiguating `message.id` was dropped.
- **Codex**: `toolpath-codex` stamped the *cumulative* session counter
  (`total_token_usage`) onto each assistant turn instead of per-step
  spend, so per-step sums grew quadratically.

Core model (kind `agent-coding-session` **v1.1.0**, both fields optional
so any producer can populate per-step attribution later with no further
kind version):

- `token_usage` always means **the total for a message**, on the
  group's final step (`Σ token_usage` over a path = session total).
- `attributed_token_usage` (new) is **this step's own attributed
  spend**, on its own key so the sum above is unaffected. Whether a
  number is a total or a share is structural (the key), never
  positional. The unattributed remainder
  (`group token_usage − Σ attributed`) is computed by consumers, never
  recorded — stored values stay verbatim source observations.
- `breakdowns` (new, optional) is a **decomposition of a top-level
  class into named sub-classes** — keyed by the class being broken down (e.g.
  `"output"`), inner map sub-class → tokens (e.g. `{"output":
  {"reasoning": 243}}`). It is **informational and never summed into
  any total** — the parent class already counts those tokens — so the
  session-total guarantee is untouched. Invariant: `Σ(inner) ≤` the
  parent class's value; the field is omitted when empty. It rides both
  `token_usage` and `attributed_token_usage`.

Changes:

- `toolpath_convo::TokenUsage` gains `breakdowns`
  (`BTreeMap<class, BTreeMap<sub-class, tokens>>`); the kind
  `tokenUsage` `$def` gains a matching optional `breakdowns` property.
- **Gemini under-count FIX**: Gemini reports `thoughts` (reasoning) as
  an additive sibling of `output_tokens` that the derivation was
  **dropping** — so Gemini output totals were under-counted by the
  reasoning spend. `thoughts` is now **folded into `output_tokens`**
  (correcting the total) *and* recorded under
  `breakdowns["output"]["reasoning"]`; the projector **un-folds** it on
  the reverse path for a lossless round-trip (`Some(0)` is preserved as
  a real Gemini-3 zero-reasoning signal, not collapsed to absent).
- **OpenCode**: continues folding `reasoning` into `output_tokens`, and
  now also records it under `breakdowns["output"]["reasoning"]`.
- **Codex**: `reasoning_output_tokens` (a subset of `output_tokens`,
  cumulative → differenced like the other counters) is surfaced under
  `breakdowns["output"]["reasoning"]` on both the per-step
  `attributed_token_usage` and the per-round `token_usage`.
- **Claude**: records no breakdown — its JSONL `usage` does not itemize
  thinking tokens.
- `toolpath_convo::Turn` gains `group_id` (grouping key) and
  `attributed_token_usage`. `derive_path` writes `token_usage` once per
  `group_id` group and `attributed_token_usage` on each step that has
  it; `extract_conversation` reads both back.
- `toolpath-claude`: a split message's lines carry `message.usage` as a
  **cumulative streaming snapshot**, not a per-line bill — per the
  Anthropic streaming API, `message_start` seeds `output_tokens` near
  zero and each `message_delta` reports the running cumulative total
  (confirmed across every session sampled: input/cache constant, output
  climbing to the final-line total; ~27% of multi-line messages vary).
  Each `group_id` run is reduced to the **field-wise maximum** total
  (never under-counts whatever the line order) on its final turn. The
  intermediate snapshots are flush-time artifacts, *not* per-block costs
  (a real prose block routinely shows `output_tokens: 1`), so Claude
  emits **no** `attributed_token_usage`. `total_usage` is deduped by
  group; the projector re-expands the total onto every line of a split.
- `toolpath-codex`: per-step spend is the increase in the cumulative
  `total_token_usage` since the previous count — **differencing the
  cumulative is dedup-safe**, where summing `last_token_usage` would
  double-count because Codex re-emits a stale `last_token_usage` on
  repeated `token_count` events (a documented trap: openai/codex #14489,
  #17539). Each per-call delta is attributed to the step it follows as
  `attributed_token_usage`; a round's `token_usage` total is the sum of
  its steps' attributions (one source of truth — total and shares cannot
  drift). The projector emits a `turn_context` per group and a cumulative
  `token_count` after each step, so grouping and attribution survive the
  round-trip.
- `toolpath-pi` and `toolpath-opencode` decode absent/all-zero wire
  usage counters as `token_usage: None` ("spend unknown") instead of
  `Some(zeros)` — their wires require usage fields, which
  foreign-source projections zero-fill.
- `PATH_KIND_AGENT_CODING_SESSION` now points at v1.1.0;
  `PATH_KIND_AGENT_CODING_SESSION_V1_0_0` names the old URI. `path p
  validate` bundles both schemas. The v1.0.0 spec page gains an erratum
  documenting the historical duplication (consumers of v1.0.0 documents
  still need dedup heuristics; the byte-identical-tuple heuristic does
  not repair Codex documents).

Crates bumped (every crate that depends on `toolpath`, matching the
domain-rename precedent since the emitted kind URI changes): `toolpath`
0.7.0, `toolpath-convo` 0.11.0, `toolpath-git` 0.6.0, `toolpath-github`
0.6.0, `toolpath-claude` 0.12.0, `toolpath-gemini` 0.6.0,
`toolpath-codex` 0.6.0, `toolpath-opencode` 0.5.0, `toolpath-cursor`
0.2.0, `toolpath-pi` 0.6.0, `toolpath-dot` 0.5.0, `toolpath-md` 0.7.0,
`path-cli` 0.14.0, `toolpath-cli` 0.14.0. `pathbase-client` is
unaffected.

## toolpath-claude 0.11.1 + path-cli 0.13.1 + toolpath-cli 0.13.1: derive `project_path` from the file's parent directory — 2026-06-09

`ConversationReader::read_conversation_metadata` used to set
`ConversationMetadata.project_path` from the JSONL's first `cwd`
entry. That broke for sessions projected onto this machine from
elsewhere (e.g. `path resume` of a Pathbase upload): the recorded
`cwd` reflected the original author's machine, and downstream
`read_conversation(meta.project_path, meta.session_id)` calls routed
at a directory that didn't exist locally, crashing with
`Conversation not found`.

Fix: derive `project_path` from the file's parent directory instead
(unsanitized). The parent directory is the on-disk locator by
construction — it's where the file actually lives — so it always
round-trips correctly. JSONL `cwd` is no longer read for any metadata
purpose. The chained variant in
`ClaudeConvo::read_conversation_metadata` drops its now-dead
`project_path` accumulator.

Public API unchanged. `path-cli` and the `toolpath-cli` shim bump to
0.13.1 so a release ships the fix to users on `cargo install path-cli`
/ `cargo install toolpath-cli`.

## Domain rename: toolpath.dev → toolpath.net + hosted install.sh — 2026-06-04

The canonical domain for the site, kind URIs, and schema `$id`s moves from
`toolpath.dev` to `toolpath.net`. This is a breaking change: any saved
`Path` whose `meta.kind` points at the old URI is now treated as a generic
path by `path validate` (base-schema-only; no kind-level constraints
applied). Producers (the shared `toolpath_convo::derive_path` and every
provider crate built on it) now emit the new URI.

- New constant value: `toolpath::v1::PATH_KIND_AGENT_CODING_SESSION =
  "https://toolpath.net/kinds/agent-coding-session/v1.0.0"`.
- The base JSON Schema's `$id` is now
  `https://toolpath.net/schema/toolpath.schema.json`; the kind schema's
  `$id` and `const` constraint move to `toolpath.net` as well.
- `scripts/install.sh` is now served from the site at
  `https://toolpath.net/install.sh` (eleventy passthrough). The
  documented one-liner is
  `curl -fsSL https://toolpath.net/install.sh | bash`.

Crates bumped (every crate that depends on `toolpath`, directly or
transitively): `toolpath` 0.6.0, `toolpath-convo` 0.10.0, `toolpath-git`
0.5.0, `toolpath-github` 0.5.0, `toolpath-claude` 0.11.0,
`toolpath-gemini` 0.5.0, `toolpath-codex` 0.5.0, `toolpath-opencode`
0.4.0, `toolpath-dot` 0.4.0, `toolpath-md` 0.6.0, `toolpath-pi` 0.5.0,
`path-cli` 0.13.0, `toolpath-cli` 0.13.0. `pathbase-client` is
unaffected.

## Cursor (IDE) provider — 2026-06-04

`toolpath-cursor` 0.1.0 (new crate). Reads Cursor.app's bubble store
(`state.vscdb` SQLite at `~/Library/Application Support/Cursor/User/globalStorage/`)
— composer rows, bubble rows, content-addressed `composer.content.<hash>`
blobs, and the `composer.composerHeaders` index. Implements
`ConversationProvider` and derives via `toolpath-convo`'s shared
`derive_path`. Round-trips back to a Cursor-loadable composer via
`CursorProjector` with full `TOOL_TABLE` coverage (53 entries, ids 0–63)
extracted from the workbench bundle for round-trip-correct numeric tool
ids. The cursor-agent CLI uses a different protobuf store at
`~/.cursor/chats/<wsHash>/<chatId>/store.db` and is deferred to a future
`toolpath-cursor-cli` companion.

`path-cli` 0.12.0. Wires cursor into every plumbing surface: `p import
cursor`, `p export cursor`, `p list cursor`, `show cursor`, `share`,
`resume`, and the cross-harness matrix test. `p incept` is now a
provider subcommand surface (`p incept claude` / `p incept cursor`),
replacing the implicit-claude form. `p export cursor --project <ws>`
writes the composer into Cursor.app's SQLite so the chat sidebar can
load it on next workspace open.

For projected sessions to load + render correctly in Cursor.app's
chat, the projector emits the full native field set on each bubble
(48 empty arrays, 6 booleans, capabilities array, `context` skeleton,
`conversationMap`/`codeBlockData`/`originalFileStates`/`usageData: {}`,
and `selectedModels[0].parameters: []`). The full enumeration —
including the dev-console errors that surface when each is missing —
lives in `docs/agents/formats/cursor.md` under "Projecting bubbles
Cursor will render". Diffs render via reconstructed before/after
content blobs (hunks-only when only a `raw_diff` is available, full
content when provider snapshots it).

Cross-provider derive: a Cursor composer's `edit_file_v2` tool calls
land on `Turn.tool_uses` with `tu.input.{file_path, content,
old_string, new_string}` populated from the resolved content blobs,
so projecting to Claude, Codex, opencode, etc. produces an `Edit` /
`Write` tool_use whose UI renders the diff.

## Embedded fuzzy picker — fzf is now optional — 2026-05-27

`path-cli` 0.12.0. The CLI no longer requires the external `fzf` binary
for its interactive flows (`path share`, `path resume`, `path p import
<provider>`). When `fzf` is on `PATH` we still prefer it — so users'
fzf config and keybindings keep working — but absence is no longer a
reason to bail out of an interactive flow.

- New `skim`-backed embedded picker in `crates/path-cli/src/skim_picker.rs`,
  routed through the existing `fzf::pick` API so all call sites work
  unchanged. Same `{1}`/`{2}` preview placeholders and `--with-nth`
  column grammar; existing `path show ...` preview commands work.
- Gated by the `embedded-picker` Cargo feature, on by default. Build
  with `--no-default-features` to drop skim and shave ~2 MB off the
  release binary; the CLI falls back to the manual-recipe printout
  when neither backend is available.
- New global `--picker auto|fzf|skim` flag forces a backend (default
  `auto`). `--picker skim` overrides external fzf even when it's on
  PATH; `--picker fzf` errors out when fzf isn't installed.
- `fzf::available()` is now TTY-only — `fzf::external_fzf_available()`
  and `fzf::embedded_picker_available()` split out the two halves so
  callers (and `print_recipe`) can describe what's actually missing.

## Readable conversation previews — kind-aware rendering + ANSI — 2026-05-27

`toolpath-md` 0.5.0 and `path-cli` 0.12.0. Renders an `agent-coding-session` path as a flat conversation
transcript instead of the generic step/DAG timeline. The active (head-ancestry)
turns render in causal order, speaker-labeled (`**User:**` / `**Assistant:**`),
with the per-step UUID headers, timestamps, parent links, dead-end markers, and
attachment/event steps dropped; abandoned branches collapse to a count.

Full detail shows each turn's text, reasoning (`thinking`), tool calls with
inputs and results, delegations, `file.write` diffs, and a compact
stop/tokens/cwd line. Summary is prose-focused: it keeps user prompts verbatim,
truncates agent responses, drops text-less turns entirely (no bare
`**Assistant:**`), and collapses runs of tool calls into a per-name breakdown
(`*tools: Read (3), Write (1)*`). Paths without a recognized kind are unchanged.

`path show` gains `--ansi`, which renders that Markdown as ANSI-styled terminal
output (bold speakers, dim metadata, cyan inline code, red/green diff lines)
rather than raw markers. The fzf preview panes for `path import` / `path share`
use it, with fzf's `wrap-word` preview wrapping so lines break at word
boundaries and reflow on resize (requires fzf ≥ 0.59). `path show` without the
flag still emits plain Markdown.

Also fixes `truncate_str` slicing on a byte index that could fall inside a
multibyte character (it now truncates by character).

## `meta.kind` — new path-kind field; hosted kind spec registry — 2026-05-27

`toolpath` 0.5.0, `toolpath-convo` 0.9.0, `toolpath-claude` 0.10.0,
`toolpath-gemini` 0.4.0, `toolpath-codex` 0.4.0, `toolpath-opencode` 0.3.0,
`toolpath-pi` 0.4.0, and `path-cli` 0.12.0.

New optional `meta.kind` field on `Path` (`toolpath::v1::PathMeta::kind`,
plus the `toolpath::v1::PATH_KIND_AGENT_CODING_SESSION` constant). `kind` is a
URI naming a *kind specification* — a hosted, immutable, semver-versioned
contract describing the additional shape a path follows on top of the base
format. Absent or unrecognized `kind` ⇒ generic path; existing documents
parse and validate unchanged.

The first defined kind is `https://toolpath.net/kinds/agent-coding-session/v1.0.0`,
which marks a path as an AI coding conversation (each step is a
`conversation.append` change carrying that turn's `role`, `text`, and so
on; `meta.source` names the producing harness). Every conversation → `Path`
derivation now sets it — the shared `toolpath_convo::derive_path` and each
conversation provider crate's own. The JSONL form carries `kind` through
`PathOpen.meta` and `PathMeta` patch lines.

Kind specs are sourced under `site/kinds/<name>/<version>/` (Markdown spec
plus an additive JSON Schema fragment) and published under
`https://toolpath.net/kinds/`. A registry index lives at
`https://toolpath.net/kinds/`. The Toolpath RFC ("Document Kind") and the
JSON Schema (`$defs/pathMeta`) reference the registry rather than carrying
kind-specific contracts inline.

`path validate` is now kind-aware: the kind schemas are bundled into the CLI
and, for each path carrying a recognized `meta.kind`, the matching kind schema
is applied on top of the base schema. An unrecognized `kind` validates against
the base schema only.

Cascading minor bumps with no source changes of their own — only the
dependency on the new `toolpath 0.5` major: `toolpath-git` 0.4.0,
`toolpath-github` 0.4.0, `toolpath-dot` 0.3.0.

## Pathbase 1.1 wire-model refresh — graphs-by-UUID — 2026-05-21

`pathbase-client` 0.2.0 and `path-cli` 0.11.0. **Breaking** (pre-1.0).
The Pathbase HTTP API was restructured around graphs-by-UUID; the
client was regenerated from the live `pathbase-dev` OpenAPI spec and
the CLI was updated to match.

- **`pathbase-client` 0.2.0.** Regenerated from
  `https://pathbase-dev.fly.dev/api/v1/openapi.json`. All endpoints
  now live under `/api/v1/u/{owner}/repos/{repo}/...` (was
  `/api/v1/repos/...`). Graphs are the only addressable upload shape
  — the path-specific endpoints are gone. New tri-state `Visibility`
  enum (`public` / `unlisted` / `private`) replaces the old
  `is_public: bool`. New `ApiErrorResponse` is `{code, error}` with a
  typed `ApiErrorCode` enum. Anon uploads go to
  `/api/v1/u/anon/repos/pathstash/graphs`. The hand-rolled `/logout`
  endpoint is gone; revoke now goes through
  `GET /auth/sessions` + `DELETE /auth/sessions/{id}`. Newly exposed:
  `update_me`, `update_repo`, `update_graph_visibility`,
  `update_repo_visibility`, `list_graph_paths`, `get_graph_path`,
  `update_graph_path`, `delete_graph_path`, `get_graph_path_chat`.
- **`path-cli` 0.11.0.** `path share` / `path export pathbase`:
  `--slug` is renamed to `--name` (kept as a hidden alias). The flag
  is a display label only; graphs are addressed by UUID server-side,
  so the slug never appears in the share URL. `--public` still maps
  to public-vs-unlisted (the historical "secret" semantic). The
  printed share URL now comes from the server response rather than
  being reconstructed locally. `path import pathbase` / `path resume`
  accept `https://host/u/<owner>/repos/<repo>/graphs/<uuid>` URLs
  (plus the short `https://host/<owner>/<repo>/graphs/<uuid>` and
  legacy `paths` delimiter for back-compat); the trailing identifier
  must parse as a UUID — old slug-style refs no longer resolve.
  `path auth logout` revokes the current session via the sessions
  endpoint before clearing local credentials.

## Plumbing/porcelain split — `path p …` — 2026-05-20

`path-cli` 0.10.0. **Breaking** (pre-1.0). The lower-level operations
that compose into the day-to-day flows are now grouped under a single
`path p …` subcommand (`p` for "plumbing"), keeping the top-level
`--help` focused on the porcelain (`show`, `share`, `resume`, `query`,
`auth`, `haiku`).

- New canonical surface under `path p`: `list`, `import`, `export`,
  `cache`, `render`, `merge`, `validate`, `derive`, `project`,
  `incept`, `track`.
- **Hard removal at the top level.** `path import`, `path export`,
  `path cache`, `path list`, `path render`, `path merge`,
  `path validate`, `path derive`, `path project`, `path incept`, and
  `path track` no longer exist as top-level subcommands — they only
  resolve under `path p`. There is no deprecation shim. Scripts will
  fail with `error: unrecognized subcommand`; update call sites to the
  `path p X` form.
- Internal: `cmd_p.rs` owns the `PCommand` enum and dispatches to the
  existing per-command handlers. No behavioral changes to the handlers
  themselves.

## Actor validation fixes — derived paths conform to the base schema — unreleased

`derive_path` produced actor strings the base JSON Schema rejected: event steps
used `provider:<name>`, system turns used `system:<provider>`, and `Role::Other`
turns used `<role>:unknown` — none of those prefixes are in the schema's
`actorRef` vocabulary. Separately the `actorRef` pattern's name segment
disallowed `.`, so dotted model identifiers like `agent:gpt-5.5` failed
validation.

`toolpath`: `actorRef`'s name segment now allows `.`. `toolpath-convo`:
`derive_path` emits `tool:<provider>` for event steps, system turns, and
`Role::Other` turns (the role label stays in the change's `role` field), and a
new test derives a path covering every actor variant and validates it against
the embedded base schema so this can't regress. Touches `toolpath` and
`toolpath-convo`; versions to be bumped at release.

## `path resume` — one-shot resume into a coding agent — 2026-05-09

`path-cli` 0.9.0. New subcommand `path resume <input>` that fetches a
Toolpath document (Pathbase URL, `owner/repo/slug` shorthand, local
file, or cache id), validates it as a single agent-bearing `Path`,
launches an `fzf` picker over installed coding-agent harnesses
(`--harness X` skips the picker), projects the session into that
harness's on-disk layout under `-C, --cwd P` (default: shell cwd),
and `execvp`'s the harness's resume command (`claude -r <id>`,
`gemini --resume <id>`, `codex resume <id>`, `opencode --session <id>`,
`pi --session <id>`). On Windows the harness is spawned and waited on
with the exit code propagated.

Source-harness inference reads `path.meta.source` (`claude-code` /
`gemini-cli` / `codex` / `opencode` / `pi`) with actor-string
fallback; the picker pre-selects the source when it's installed.

Implementation introduces five `pub(crate)` `project_<harness>`
helpers in `cmd_export.rs` that compose the existing build + write
pairs and return the projected session id. `cmd_resume.rs` adds an
`ExecStrategy` trait (`RealExec` for production, `RecordingExec` for
tests) so the integration tests can exercise the full
resolve→pick→project pipeline without launching a real harness.

Also fixed an unrelated env-var race in
`cmd_export::tests::opencode_writes_into_db_with_project` that
cleared `$HOME` on cleanup without restoring; this had been quietly
flaking the parallel test suite.

## Conversation-stack realignment onto `toolpath` 0.4 + path-cli schema vendoring

Republish of every `toolpath-convo`-consuming crate so they pin the
current `toolpath` 0.4.x line. Source-only fix — no API changes — but
required because the previously-published satellites pinned `toolpath
^0.2`, which dragged a second `toolpath` major into any consumer's
graph that combined them with `toolpath 0.4` (and outright broke
publish-verify for `toolpath-pi` 0.3.0).

Also fixes a `path-cli` packaging bug: the schema-validation feature
added in 0.7.0 used `include_str!("../../../schema/toolpath.schema.json")`
to embed the schema, but cargo only packages files inside the crate
directory. The path resolved fine in workspace builds but fails at
`cargo publish` verify time, where the unpacked tarball has no path
back to the workspace root. Hidden by the same dry-run blind spot
(`path-cli` is always "deferred" in dry-runs because its deps are
also being published in the same wave). 0.7.0 never reached
crates.io; the latest live `path-cli` is 0.5.0.

The fix relocates the schema into the foundational `toolpath` crate
as a `pub const SCHEMA_JSON: &str`. `path-cli`'s schema validator
sources from there. `schema/toolpath.schema.json` at the workspace
root is now a symlink into `crates/toolpath/schema/` — preserves
URLs, RFC references, and `tests/schema_examples.rs` runtime reads
without duplicating the file.

### toolpath 0.4.0 → 0.4.1

- New `pub const SCHEMA_JSON: &str` exporting the canonical JSON
  Schema for Toolpath documents. Schema file moves to
  `crates/toolpath/schema/toolpath.schema.json` (inside the crate's
  package boundary so `include_str!` and `cargo publish` agree);
  workspace-root `schema/toolpath.schema.json` becomes a symlink to
  preserve external URL references and existing tests' runtime path.
- Additive (no API change otherwise).

### toolpath-convo 0.7.0 → 0.8.0

- No source change. Republished so the on-registry manifest pins
  `toolpath` 0.4 (the workspace dep was already 0.4 locally; the old
  0.7.0 manifest still recorded `toolpath ^0.2`). Every downstream
  satellite needs to follow.

### toolpath-claude 0.8.0 → 0.9.0

- Republished against `toolpath-convo` 0.8.0 / `toolpath` 0.4.

### toolpath-gemini 0.2.0 → 0.3.0

- Republished against `toolpath-convo` 0.8.0 / `toolpath` 0.4.

### toolpath-codex 0.2.0 → 0.3.0

- `toolpath-codex` 0.2.0 was published earlier in the same release
  run that bumped `toolpath` to 0.4, before this realignment was
  caught. Its on-registry manifest still references the old
  `toolpath-convo` 0.7.0 (which itself pins `toolpath ^0.2`), so any
  consumer pulling it in alongside `toolpath` 0.4 ends up with both
  `toolpath` 0.2 and 0.4 in the graph. 0.3.0 is the first release
  that resolves cleanly. Yank 0.2.0 if you want to force the upgrade.
- No source change relative to 0.2.0.

### toolpath-opencode 0.1.0 → 0.2.0

- Republished against `toolpath-convo` 0.8.0 / `toolpath` 0.4.

### toolpath-pi 0.3.0 (no version change)

- 0.3.0 failed publish-verify in the previous release run with
  `E0308: mismatched types` between `toolpath::v1::Path` 0.2.0 and
  0.4.0 — `toolpath-pi`'s `derive_path` is the only satellite that
  delegates straight through to `toolpath_convo::derive_path` at the
  return-type boundary, so it was the one that surfaced the dual-
  version graph at compile time. With `toolpath-convo` 0.8.0 pinning
  `toolpath` 0.4, the dual graph collapses and 0.3.0 publishes
  cleanly.

### path-cli 0.8.0, toolpath-cli 0.8.0 (no version change)

- Neither was published in the failed run. Their workspace deps now
  resolve to the realigned satellite versions automatically.
- `path-cli` no longer `include_str!`s the schema directly; it
  consumes `toolpath::SCHEMA_JSON` instead, which fixes the
  publish-verify failure that was masked by the dry-run blind spot.

## Pathbase rewire

**Breaking** (pre-1.0). `path import pathbase` / `path export pathbase`
rewire to the real Pathbase HTTP surface — the previous
`/api/v1/traces` endpoints were never implemented server-side. New
typed `pathbase-client` crate, generated at build time from the
committed OpenAPI spec.

### pathbase-client 0.1.0 (new crate)

- New workspace member: an auto-generated typed Rust client for the [Pathbase](https://pathbase.dev) HTTP API. Derived at build time from `schema/pathbase-openapi.json` (also new in this release) via [progenitor](https://github.com/oxidecomputer/progenitor). Spec drift surfaces as a `cargo build` failure rather than runtime HTML-instead-of-JSON.
- `build.rs` downgrades the spec from OAS 3.1 to 3.0 in-memory (nullable arrays → `nullable: true`, permissive schemas for empty media-type bodies) before handing it to the generator. The committed spec stays faithful to what the server publishes.
- `scripts/refresh-pathbase-openapi.sh` repulls the spec (default `https://pathbase.dev`; override via `$PATHBASE_URL`) and pretty-prints it for stable diffs. Writes to `crates/pathbase-client/openapi.json` so the spec ships inside the published crate.
- The CLI auth-redeem endpoint (`POST /api/v1/auth/cli/redeem`) is real in production but absent from the OpenAPI spec, so it is **not** available through this client; `path-cli`'s hand-rolled redeem call remains the source of truth.

### path-cli 0.7.0 → 0.8.0

- **Breaking:** the previous `POST/GET /api/v1/traces[/:id]` endpoints were never implemented server-side. Replaced with the real surface:
  - `POST /api/v1/anon/paths` for unauthenticated public uploads (5 MB cap, rate-limited, **not listable**).
  - `POST /api/v1/repos/{owner}/{repo}/paths` for authenticated repo-scoped uploads, with `is_public` controlling visibility.
  - `POST /api/v1/repos` to create repos (used to ensure `pathstash` exists on first authed upload).
  - `GET /api/v1/repos/{owner}/{repo}/paths/{slug}/download` for fetching path contents.
- **Breaking:** `path import pathbase` no longer accepts the legacy `trc_<id>` shape. The new positional ref is either a full URL like `https://pathbase.dev/<owner>/<repo>/<slug>` or a bare `<owner>/<repo>/<slug>` triple. URLs that wrap the slug as `…/<owner>/<repo>/paths/<slug>` (the shape the anon endpoint returns) are recognized too.
- New `path export pathbase` behavior:
  - Default (logged in): writes a **secret** path under your `pathstash` repo. The repo is auto-created on first upload. Listable from your account; not publicly visible.
  - Default (not logged in): falls through to the anonymous endpoint with a stderr advisory suggesting `path auth login` for a listable upload.
  - `--anon`: force the anonymous endpoint regardless of credentials.
  - `--repo owner/name`: target a specific repo instead of `<you>/pathstash`.
  - `--slug`: override the auto-derived slug (otherwise sanitized from the toolpath document id).
  - `--public`: flip `is_public` to `true` (default: secret/unlisted).
- The URL printed on stdout now reflects how the path is actually shareable:
  - Secret upload (default): `<base>/<owner>/<repo>/paths/<uuid>` — the UUID is the share token; the slug URL would be a dead stub for non-owners.
  - Public upload (`--public`): `<base>/<owner>/<repo>/<slug>` — the listable canonical address.
  - Anonymous: whatever URL the server returns from `AnonUploadResponse` (always UUID-shaped).
- The auth flow (`path auth login` / `whoami` / `logout`) is unchanged; the redeem endpoint stays hand-rolled because the OpenAPI spec doesn't list it.
- Internally, the four documented path operations now go through the typed `pathbase-client` crate. A `OnceLock`-cached current-thread tokio runtime in `cmd_pathbase.rs` bridges sync callers into the async generated client. The whole module — auth, paths, downloads, async upload — runs on a single reqwest version (the workspace dep was unified to 0.13 to match what `pathbase-client`/`progenitor-client 0.14` generate against).
- `scripts/test-pathbase-live.sh <url>`: live-server smoke test. Always runs the same two scenarios in the same order (anon roundtrip, then authed pathstash roundtrip). Preconditions (server reachable, logged into the URL) are checked up-front; failure modes are explicit; no environment-conditional branching.

### toolpath-cli 0.7.0 → 0.8.0 (deprecation shim)

- Lockstep bump with `path-cli` 0.8.0. No behavioral change.

## `path.base` reconciliation — `branch` field, schema-validating `path validate`

**Breaking** (pre-1.0). `path.base` gains a `branch` field and `ref`'s
semantics are tightened. `path validate` now actually validates against
`schema/toolpath.schema.json`, not just the Rust types.

The `commit` field on `path.base` that several example fixtures carried
since the simplification commit was being silently dropped on every
serde round-trip — `Base` had no slot for it. The fix splits those two
distinct pieces of state into proper fields:

- `ref` is the state identifier the origin uses to name a specific
  reproducible state (commit hash, revision number, tag, changeset ID,
  etc.). Branch names no longer overload this slot.
- `branch` is the branch the path was opened against, when one applies.

`toolpath-github`'s derive was the load-bearing bug: it was writing the
PR base's branch name into `ref` and discarding the SHA. After this
change `ref` carries the SHA and `branch` carries the branch name.

### toolpath 0.3.0 → 0.4.0

- `Base` gains `branch: Option<String>` plus a `with_branch` builder.
  Existing `Base::vcs` and `Base::toolpath` constructors still apply;
  they default `branch` to `None`.

### toolpath-github 0.2.1 → 0.3.0

- **Behavioral change.** `Base.ref` is now populated from
  `pr.base.sha` (the commit hash); `Base.branch` is now populated from
  `pr.base.ref` (the branch name). Documents derived by previous
  versions had the SHA missing and the branch name in `ref` —
  re-deriving any PR will produce the corrected shape.

### toolpath-git 0.2.0 → 0.3.0

- `Base.branch` is now populated from the branch spec name.

### toolpath-codex 0.1.0 → 0.2.0

- `Base.branch` is now populated from `session_meta.git.branch` when
  present.

### toolpath-md 0.3.0 → 0.4.0

- Markdown rendering surfaces `Base.branch` alongside `ref`:
  `**Base:** <uri> @ <ref> (<branch>)`. YAML rendering adds
  `base_branch:` line.

### path-cli 0.6.0 → 0.7.0

- New `jsonschema` runtime dep. `path validate` now schema-validates
  canonical `.path.json` documents against the embedded
  `schema/toolpath.schema.json` after the type round-trip; previously
  it only round-tripped through the Rust types (which silently drop
  unknown fields). JSONL still validates via strict streaming parse.
- New `tests/schema_examples.rs` integration test schema-validates
  every `examples/*.json` fixture so future drift is caught at
  `cargo test` time.

### toolpath-cli 0.6.0 → 0.7.0 (deprecation shim)

- Lockstep bump with `path-cli`. No behavioral change.

### Schema (`schema/toolpath.schema.json`)

- `base.branch` added (optional). `base.uri` is the only required
  field.
- `pathIdentity.base` is no longer required, matching the Rust
  `Option<Base>` and the RFC's minimal-step example.
- Descriptions softened: `base` is an "origin identifier" rather than
  strictly "VCS reference"; `ref`/`branch` document what they are
  without claiming the field can only describe a VCS state.

### Examples

- The four PR-shaped fixtures (`path-01-pr.path.json`,
  `path-03-signed-pr.path.json`, `graph-01-release.json` × 2 paths)
  carry their original commit SHAs in `ref` again, with `"main"` moved
  to `branch`. `.path.jsonl` siblings updated to match.
- `path-02-local-session.path.json` had its standalone `commit` field
  renamed to `ref`.

## Format simplification — single-root Graph

**Breaking.** `Graph` is now the only root document type. Every `.path.json`
file deserializes to a `Graph`; every `.path.jsonl` file is a single-path
`Graph` at the boundary. The previous three-variant `Document` enum
(`{"Step": …}` / `{"Path": …}` / `{"Graph": …}` envelopes) is removed.

What was a single Step or single Path at the root is now wrapped in a
single-path Graph: `Graph { graph: { id }, paths: [Path { …, steps: [Step] }] }`.
This unifies file shape — one schema, one parser path, no envelope to detect.

### toolpath 0.3.0

- **Remove `Document` enum.** The new root type is `Graph`. All `Graph::*`
  helpers (`from_json`, `to_json`, `to_json_pretty`) plus `Graph::from_path`,
  `Graph::single_path`, `Graph::into_single_path` cover the previous
  `Document` surface and add ergonomic single-path lifts.
- **JSONL.** `Graph::from_jsonl_*` / `Graph::to_jsonl_*` are the file-level
  API. They wrap a single inline `Path` as a single-path `Graph`. The
  underlying line-streaming machinery on `Path` is unchanged. New
  `JsonlError::NotSinglePathGraph` flags multi-path graphs at write time.

### toolpath-git 0.2.0

- `derive` returns `Graph` (was `Document`). A single branch yields a
  single-path graph; multiple branches yield a multi-path graph.

### toolpath-dot 0.2.0

- `render(&Graph, …)` replaces `render(&Document, …)`. Single-path graphs
  render through the existing path-level layout; multi-path graphs use the
  cluster layout. `render_step`, `render_path`, `render_graph` remain.

### toolpath-md 0.3.0

- `render(&Graph, …)` replaces `render(&Document, …)`. Same single-path /
  multi-path dispatch.

### toolpath-pi 0.3.0

- `derive_project` returns `Graph` (was `Document::Graph(...)`).

### path-cli 0.6.0

- All commands (`validate`, `render`, `query`, `merge`, `import`, `export`,
  `track`, `cache`) read and write `Graph` documents at file boundaries.
- `export claude` / `export gemini` reject multi-path graphs with a clear
  error — projection requires exactly one inline path.
- `examples/` rewritten as graph-rooted JSON. `step-NN.json` examples are
  now single-path single-step graphs; `path-NN.path.json` are single-path
  graphs; `graph-01-release.json` drops its envelope.
- Schema (`schema/toolpath.schema.json`) collapses the root `oneOf` of
  three envelopes into a direct `$ref` to the `graph` definition.

### toolpath-cli 0.6.0 (deprecation shim)

- Bumped in lockstep with `path-cli` 0.6.0 (its only dependency). No
  behavioral change.

## path-cli 0.5.0 + toolpath-cli 0.5.1 + workspace re-alignment

### path-cli 0.5.0 (new crate name)

- Renamed the unified CLI crate from `toolpath-cli` to `path-cli` so the package name matches the binary it installs (`path`). No code changes vs. `toolpath-cli` 0.5.0 — the source moved verbatim to `crates/path-cli/`.
- Extracted a `pub fn run() -> anyhow::Result<()>` library so the deprecated `toolpath-cli` shim can re-export it without duplicating source. The `path` and `gen_synthetic_path` binaries are now thin wrappers around the library.

### toolpath-cli 0.5.1 (deprecation shim)

- `toolpath-cli` is now a tiny shim crate whose only job is to make `cargo install toolpath-cli` keep working — it depends on `path-cli` and ships the same `path` binary. Existing users see no behavioral change on upgrade. The shim will be retired in a future release; pin to `path-cli` directly to avoid the eventual removal.
- The dev-only `gen_synthetic_path` helper is no longer shipped from this crate; it lives in `path-cli` only.

### toolpath-dot 0.1.3, toolpath-md 0.2.1, toolpath-git 0.1.4, toolpath-github 0.2.1 (publish re-alignment)

Patch bumps with no source changes. These four satellite crates were last released when `toolpath` was at 0.1.5, so their on-registry manifests still pin `toolpath = "0.1.5"`. Without these bumps, publishing any new crate (like `path-cli`) that depends on both `toolpath = "0.2.0"` and one of these four would drag two majors of `toolpath` into cargo's publish-time resolution and fail with E0308 type mismatches between `toolpath::types::Document` and `toolpath::v1::Document`. Each crate still uses `toolpath = { workspace = true }`, so the new published versions automatically pick up the workspace's current `toolpath = "0.2.0"` and the skew is closed.

## toolpath-claude 0.8.0 + toolpath-gemini 0.2.0 + toolpath-pi 0.2.0

### toolpath-claude 0.8.0

- Add `ConversationMetadata.first_user_message: Option<String>` — the first non-empty user-prompt text in the conversation. Populated cheaply during the metadata pass so picker UIs can surface what the conversation was *about* without a full read. Chain-aware: aggregated from the oldest segment.
- Fix `sanitize_project_path` to also map `.` → `-`, matching Claude Code's actual encoding. Without this, projects under dotted directories (`github.com/…`, `.claude/worktrees/…`) couldn't be looked up by their original path.

### toolpath-gemini 0.2.0

- Add `ConversationMetadata.first_user_message: Option<String>` — the first non-empty user-prompt text in the main chat. Populated for both main-session-file and orphan-UUID-directory cases.

### toolpath-pi 0.2.0

- Add `SessionMeta.first_user_message: Option<String>` — extracted during `list_sessions` by walking the JSONL until a user-role message with text content is found.

## 0.2.0 — toolpath + 0.4.0 — toolpath-cli

### toolpath 0.2.0

- Add JSONL streaming format for `Path` documents (new `v1::jsonl` module) per [docs/RFC-jsonl.md](docs/RFC-jsonl.md). Read with `Path::from_jsonl_reader` / `Path::from_jsonl_str`, write with `Path::to_jsonl_writer` / `Path::to_jsonl_string`. Line kinds: `PathOpen`, `Step`, `ActorDef`, `Signature`, `PathMeta`, `Head`, `PathClose`.
- Add `PathIdentity.graph_ref: Option<String>` — an optional `$ref`-style URL naming the graph a path belongs to. Additive and backwards-compatible; serialization omits the field when `None`, so existing documents and signatures remain byte-stable.

### toolpath-cli 0.4.0

- Accept `.path.jsonl` files wherever `--input` takes a canonical JSON path: `validate`, `render dot`, `render md`, `query *`, and `merge`. Extension-based routing via a new `io::read_document_auto` helper; stdin paths remain JSON-only in this release.
- Refactor `track` to persist sessions as `.path.jsonl` streams. The session file is still a single file per session, now in JSONL format, with tracking bookkeeping stored in `path.meta.extra["track"]` (stripped on export/close). Strict append-only writes are a future optimization.
- Rename example path documents to the two-part extension: `examples/path-*.json` → `examples/path-*.path.json`, with new `examples/path-*.path.jsonl` siblings.

## [Unreleased]

### Removed

- `toolpath-desktop` moved out of the workspace. The Tauri 2 desktop GUI now lives in the private [pathbase](https://github.com/empathic/pathbase) repo as `pathbase-app`. The toolpath derive/render crates remain open-source and are consumed by `pathbase-app` via git/crates.io deps.

### Changed

- `toolpath-cli` 0.5.0: CLI restructure — external-boundary verbs collapsed into two symmetric verbs with an on-disk document cache at `~/.toolpath/documents/<cache-id>.json`:
  - `path import <source>` replaces `path derive <source>`. Writes each derived document into the cache and prints the resulting path to stdout. `--no-cache` sends JSON to stdout instead (preserving old pipe ergonomics: `path import git --no-cache | path render md`). `--force` overwrites an existing cache entry; default is error-on-exists, uniform across every source.
  - `path export <target>` replaces `path incept` and `path project claude`. `export claude --input <ref> [--project <dir> | --output <file>]` covers both old commands; `<ref>` resolves as a bare cache id first (e.g. `claude-abc123`) or a filesystem path.
  - `path cache ls | rm` list / remove cached documents.
  - **New Pathbase round-trip:** `path import pathbase <id-or-url>` downloads a previously uploaded trace into the cache; `path export pathbase --input <ref>` uploads. Reuses the existing `path auth login` session at `~/.toolpath/credentials.json`. Targets `POST/GET /api/v1/traces[/:id]`. `--url` on `export pathbase` warns when its host differs from the session's.
  - **Cache id** is `<source>-<inner-id>`. Git folds a short hash of the canonical repo path so two repos on the same branch don't collide (`git-a1b2c3d4-path-main` vs `git-e5f6a7b8-path-main`). `make_id` strips any trailing `.json` to avoid round-tripping into a `.json.json` file.
  - **Atomic cache writes:** `write_cached` uses `O_CREAT | O_EXCL` when not forcing, so concurrent imports can't silently stomp each other.
  - **Deprecation aliases** (one-release overlap, hidden, stderr warning): `path derive` → `path import` (stdout preserved via implicit `--no-cache`), `path incept` → `path export claude --project <dir>`, `path project claude` → `path export claude`.
  - Shared HTTP/session plumbing extracted into `cmd_pathbase` (from `cmd_auth`); config-dir resolution lives in a new `config` module so `cmd_cache` builds on wasm/emscripten targets where `cmd_pathbase` is gated out.
- `toolpath-convo` 0.7.0: **breaking** — `file_write_diff` gains a `before_state: Option<&str>` parameter. For the `Write { content }` shape, callers can now supply the prior file contents (e.g. resolved from `git show HEAD:<path>`) so the resulting diff shows `-` lines for replaced content instead of an addition-only hunk. `None` preserves the old behaviour (diff against `""`). `Edit` / `MultiEdit` shapes are unaffected — they carry their own `old_string`. `toolpath-claude`'s Claude-JSONL deriver wires a best-effort git-HEAD lookup for `Write` tool invocations; falls back silently to additions-only when the project isn't a git repo, the file isn't tracked, or `git` isn't on `PATH`. (#35)
- `toolpath-convo` 0.6.0: adds `derive_path(view, config) -> Path` and `DeriveConfig` (moved in from the unreleased `toolpath-derive` crate). `toolpath-convo` now depends on `toolpath`.
- `toolpath-convo` 0.6.0: adds `ConversationProjector` trait, `AnyProjector` type-erasing wrapper, `extract_conversation()` for Path → ConversationView, and conversation sub-protocol (`conversation.init`, `conversation.append`, `tool.invoke`, `agent://` URN scheme).

### Added

- `toolpath-pi` 0.1.0: new crate — reads Pi (pi.dev) coding-agent session JSONL logs, implements `ConversationProvider`, and derives Toolpath `Path` documents via `toolpath-convo`'s shared derivation (`toolpath_convo::derive_path`). Reads from `~/.pi/agent/sessions/` by default; base directory is configurable. Preserves Pi's in-file conversation tree (id/parentId) as a DAG in the derived `Path`, and follows `parentSession` links across session files (bounded depth). CLI subcommands planned: `path derive pi` and `path list pi` (wiring may be merged separately).
- `toolpath-claude` 0.7.0: `ClaudeProjector` for projecting `ConversationView` back to Claude `Conversation`. Enriched derive: full text, tool invocation steps, `agent://` URNs, token usage, tool results via cross-entry assembly, `conversation.init` steps.
- `toolpath-gemini` 0.1.0: new crate — reads Gemini CLI conversation logs from `~/.gemini/tmp/<project>/chats/`, implements `ConversationProvider`, and derives Toolpath `Path` documents. `PathResolver` supports both friendly-name (`projects.json`) and SHA-256 hash-slot layouts. Sub-agent chat files (`kind: "subagent"`) are folded into `DelegatedWork` on the parent `task` tool invocation, with `turns` populated from the sub-agent's messages. Polling-based `ConversationWatcher` (feature `watcher`, default on) emits `Turn` / `TurnUpdated` / `Progress { kind: "subagent_started" | "subagent_complete" }` events. Guarantees round-trip fidelity at the `ChatFile` layer via `Option<Vec<T>>` for absent-vs-empty preservation, `GeminiRole::Other(String)` catch-all, `Option<Value>` on polymorphic `resultDisplay`, and `#[serde(flatten)] extra` at chat and message levels. 163 unit + 12 integration + 4 doc tests.
- `toolpath-codex` 0.1.0: new crate — reads Codex CLI rollout JSONL from `~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl`, implements `ConversationProvider`, and derives Toolpath `Path` documents. Maps the streaming `response_item` / `event_msg` model onto message-shaped `Turn`s: pairs `function_call` / `custom_tool_call` to outputs by `call_id`, buffers `reasoning` onto the next assistant turn, enriches tool invocations with `exec_command_end` stdout/exit code, and surfaces `patch_apply_end.changes` as sibling file artifacts carrying the real unified diff as the `raw` perspective. Non-turn rollout items (`session_meta`, `turn_context`, `task_started`, `task_complete`, `token_count`, etc.) preserved as `ConversationEvent`s for round-trip fidelity. Sessions are global (date-bucketed), not project-keyed; session id is either the UUIDv7 or the filename stem. 69 unit + 33 integration + 1 doc test.
- `toolpath-opencode` 0.1.0: new crate — reads opencode's `~/.local/share/opencode/opencode.db` SQLite database (opened read-only via `rusqlite` with `SQLITE_OPEN_READ_ONLY` so it never interferes with a live opencode process), implements `ConversationProvider`, and derives Toolpath `Path` documents. Strongly types all 12 `part.data` variants (text, reasoning, tool, step-start/-finish, snapshot, patch, file, agent, subtask, retry, compaction) with `#[serde(other)]` catch-alls so new upstream variants round-trip. Each message becomes a step with tool invocations attached; reasoning folds onto `Turn.thinking`. Real unified diffs come from opencode's sibling bare git snapshot repositories via `git2` tree↔tree comparisons, honoring both the current `snapshot/<project-id>/<sha1(worktree)>/` layout and the older `snapshot/<project-id>/` flat layout. Files under `.gitignore`d paths (which opencode never captures in its snapshot store) fall back to tool-input-derived structural changes with `source: "tool_input_gitignored"` labeling. Project id is the SHA of the repo's first root commit (stable across clones and renames). 43 unit + 1 doc test.
- `toolpath-cli` 0.4.0: adds `gen_synthetic_path` binary for generating synthetic `Path` fixtures at configurable step counts (bench support for toolpath-desktop Preview, see issue #41).
- `toolpath-cli` 0.3.1: `path project claude` and `path incept` commands for projecting toolpath documents into Claude sessions; `derive gemini`/`list gemini`, `derive codex`/`list codex`, and `derive opencode [--session ID] [--all] [--project ID] [--no-snapshot-diffs]` / `list opencode [--project ID] [--json]` subcommands.

## 0.3.0 — toolpath-cli

### toolpath-cli 0.3.0

- Add `render md` subcommand for Markdown output (`path render md --input doc.json [--detail full] [--front-matter]`)
- Add `derive github` and `list github` subcommands for GitHub PR provenance
- Update `toolpath-claude` dependency from 0.1.x to 0.6.x (session chaining, enriched conversation data)
- Add `toolpath-md` and `toolpath-github` as new dependencies
- Add insta snapshot integration tests for all 12 example documents

## 0.2.0 — toolpath-github + toolpath-md

### toolpath-github 0.2.0

- Capture `diff_hunk` on review comments as `raw` for code context display
- Capture PR summary stats in path meta: state, merged, additions, deletions, changed_files, draft, number, author
- Capture `author_association` (MEMBER, COLLABORATOR, etc.) stored in `extra["github"]["actor_associations"]`
- Capture `html_url` on CI check runs in structural extra
- Set review body as `meta.intent` on review decision steps for renderer visibility
- Thread review comment replies via `in_reply_to_id` — replies branch off the step they reply to instead of trunk-chaining

### toolpath-md 0.2.0

- Render review comment bodies inline in both summary and full modes (no more opaque `review://` URIs)
- Render CI conclusions with emoji indicators (pass/fail/skip) in summary mode
- Show diff_hunk code context alongside review comments in full mode
- Add PR-level diffstat to context block (`**Changes:** +N −M across K files`)
- Add Review summary section collecting all decisions and inline comments
- Friendly date range display in context block (e.g. `Feb 26–27, 2026`)
- PR identity line when GitHub metadata present (`**PR #6** by author · status · dates`)
- Hide opaque head ID when PR identity is shown
- Strip `review://` and `ci://checks/` prefixes for natural display names

## 0.1.0 — toolpath-md

### toolpath-md 0.1.0

- New crate: render Toolpath documents as Markdown for LLM consumption
- Handles all three document variants: Step, Path, and Graph
- Two detail levels: `Summary` (file-level diffstats) and `Full` (inline diffs as fenced code blocks)
- Optional YAML front matter with machine-readable metadata (step count, actors, artifacts, dead end count)
- Dead ends are marked inline and summarized in a dedicated section with intent and parent references
- Topological sort ensures steps appear in causal order regardless of input ordering
- Actor definitions rendered when present in path/graph metadata
- CLI: `path render md [--input FILE] [--detail summary|full] [--front-matter]`

## 0.1.0 — toolpath-github

### toolpath-github 0.1.0

- New crate: derive Toolpath Path documents from GitHub pull requests via the REST API
- Every PR event becomes a Step: commits (with per-file diffs), inline review comments, PR discussion comments, review decisions (approve/reject), and CI check runs
- Platform-agnostic artifact URIs: `review://` for code review artifacts, `ci://` for CI artifacts
- `derive_pull_request()` fetches all data and builds a complete provenance DAG
- `list_pull_requests()` lists PRs with summary metadata
- `resolve_token()` checks `GITHUB_TOKEN` env var, falls back to `gh auth token`
- Configurable: `--no-ci` and `--no-comments` flags to exclude non-code events
- CLI: `path derive github --repo owner/repo --pr 42` and `path list github --repo owner/repo`

## 0.5.0 — toolpath-convo / 0.6.2 — toolpath-claude

### toolpath-convo 0.5.0

- Added `WatcherEvent::as_turn()` — returns the `Turn` payload for both `Turn` and `TurnUpdated` variants
- Added `WatcherEvent::as_progress()` — returns `(kind, data)` for `Progress` events
- Added `WatcherEvent::is_update()` — returns `true` only for `TurnUpdated`
- Added `WatcherEvent::turn_id()` — returns the turn ID for turn-carrying variants
- Added dispatch loop example to `WatcherEvent` rustdoc

### toolpath-claude 0.6.2

- `to_turn()` now populates `Turn.extra["claude"]` with provider-specific metadata from `ConversationEntry.extra` (e.g. `subtype`, `data`), enabling trait-only consumers to access state-inference signals without importing provider types
- `WatcherEvent::Progress` events now include the full entry payload under `data["claude"]`, carrying fields like `data.type`, `data.hookName`, `data.agentId`, and `data.message` that were previously discarded
- Both changes are additive — previously-empty fields are now populated; no existing behavior changes
- Thanks to the crabcity maintainers for the detailed gap analysis

## 0.6.1 — toolpath-claude

### toolpath-claude 0.6.1

- Fix broken intra-doc links (`read_segment`, `list_segments`, `take_pending_rotations`, `poll`)
- Gate `successor_of` and `entry_to_watcher_event` behind `cfg(any(feature = "watcher", test))` to silence dead-code warnings when building without the `watcher` feature

## 0.6.0 — toolpath-claude

### toolpath-claude 0.6.0

- **Breaking:** `read_conversation` now follows session chains by default — any session ID returns the full merged conversation with bridge entries filtered out and `Conversation.session_ids` populated
- **Breaking:** `list_conversations` returns logical conversations (chain heads only) instead of all file stems
- **Breaking:** `list_conversation_metadata` / `read_conversation_metadata` aggregate across chain segments
- **Breaking:** `session_chain()` / `chain_head()` are now `pub(crate)` — no longer needed externally since `read_conversation` handles chain resolution
- **Breaking:** `ConversationMeta.predecessor` / `successor` are always `None` — chains are transparent, not navigable
- Added `read_segment()` and `list_segments()` for opt-in single-file access
- Added `Conversation.session_ids` field listing merged segment IDs
- Added `ChainIndex` — cached, incrementally-refreshed chain index replacing per-call `build_succession_map` scans
- `ConversationProvider` trait methods simplified to delegate to chain-aware `ClaudeConvo`
- `ConversationWatcher` now uses `read_segment` internally and `ChainIndex` for successor lookup
- Removed standalone `build_succession_map`, `resolve_chain`, `find_successor`, `successor_of`, `build_reverse_map` functions (superseded by `ChainIndex`)

## 0.4.0 — toolpath-convo / 0.5.0 — toolpath-claude

### toolpath-convo 0.4.0

- Added `SessionLinkKind` enum and `SessionLink` type for expressing predecessor/successor relationships between session segments
- Added `ConversationMeta.predecessor` and `ConversationMeta.successor` fields (`Option<SessionLink>`) for session chain navigation
- Added `ConversationView.session_ids` field (`Vec<String>`) listing all merged segment IDs in chronological order
- All new fields use `#[serde(default)]` — existing JSON without them deserializes cleanly

### toolpath-claude 0.5.0

- **Breaking (behavioral):** `load_conversation()` now transparently merges session chains — when Claude Code rotates to a new JSONL file, the segments are combined into a single `ConversationView` with bridge entries filtered out
- `load_metadata()` and `list_metadata()` now populate `predecessor`/`successor` links via the session chain
- `ConversationView.session_ids` populated with the full chain when multiple segments are merged
- `ConversationWatcher` automatically follows session rotations — polls seamlessly continue into successor files
- `ConversationWatcher` trait impl emits `WatcherEvent::Progress { kind: "session_rotated" }` when a rotation is detected
- Added `ClaudeConvo::session_chain()` and `ClaudeConvo::chain_head()` convenience methods
- New internal `chain` module with `build_succession_map`, `resolve_chain`, `find_successor`, `is_bridge_entry`
- Added `ConversationReader::read_first_session_id()` for O(1) bridge detection
- Thanks to the crab city team for reporting the 52 rotation events that motivated this work

## 0.3.0 — toolpath-convo / 0.4.0 — toolpath-claude

### toolpath-convo 0.3.0

- Added `EnvironmentSnapshot` type and `Turn.environment` field for per-turn working directory and VCS branch/revision
- Added `DelegatedWork` type and `Turn.delegations` field for sub-agent delegation tracking
- Added `ToolCategory` enum (`FileRead`, `FileWrite`, `FileSearch`, `Shell`, `Network`, `Delegation`) — toolpath's own classification ontology for tool invocations
- Added `ToolInvocation.category` field (`Option<ToolCategory>`) for semantic classification of tool calls
- Added `TokenUsage.cache_read_tokens` and `TokenUsage.cache_write_tokens` for prompt/context caching visibility
- Added `ConversationView.total_usage` for session-level aggregate token usage
- Added `ConversationView.provider_id` for identifying the conversation source (e.g. `"claude-code"`)
- Added `ConversationView.files_changed` for deduplicated, first-touch-ordered file mutation summary
- All new fields use `#[serde(default)]` — existing JSON without them deserializes cleanly

### toolpath-claude 0.4.0

- Populates `Turn.environment` from entry `cwd` and `gitBranch` fields
- Populates `ToolInvocation.category` by mapping known Claude Code tool names to `ToolCategory` variants
- Populates `Turn.delegations` from `Task` tool invocations, with cross-entry result assembly
- Populates `TokenUsage.cache_read_tokens` and `cache_write_tokens` from Claude usage data
- Computes `ConversationView.total_usage` by summing per-turn token usage
- Sets `ConversationView.provider_id` to `"claude-code"`
- Computes `ConversationView.files_changed` from `FileWrite`-categorized tool invocation inputs
- Thanks to the crabcity maintainers for the detailed enrichment proposal

## 0.2.0 — toolpath-convo / 0.3.0 — toolpath-claude

### toolpath-convo 0.2.0

- Added `WatcherEvent::TurnUpdated` variant for signaling when a previously-emitted turn has been updated with additional data (e.g. tool results that arrived in a later log entry)

### toolpath-claude 0.3.0

- **Breaking (behavioral):** `conversation_to_view()` and `ConversationProvider::load_conversation()` now perform cross-entry tool result assembly — tool-result-only user entries are absorbed into the preceding assistant turn's `ToolInvocation.result` fields instead of being emitted as separate phantom empty turns
- **Breaking (behavioral):** `ConversationWatcher` trait impl now emits `WatcherEvent::TurnUpdated` when tool results arrive, instead of emitting phantom empty user turns
- Added `Message::tool_results()` convenience method and `ToolResultRef` type, symmetric with `tool_uses()`/`ToolUseRef`
- Added shared `merge_tool_results()` that pairs results to invocations by `tool_use_id`
- Thanks to the crabcity maintainers for the detailed design request

## 0.2.1 — toolpath-claude

### toolpath-claude 0.2.1

- Fixed silent data loss when deserializing Claude Code JSONL conversation logs: `stop_reason`, `stop_sequence`, and all `Usage`/`CacheCreation` fields were always `None` because the structs expected camelCase keys but Claude Code writes the inner `message` object in the Anthropic API's native snake_case
- Added `#[serde(alias = "...")]` for snake_case variants on `Message`, `Usage`, and `CacheCreation` fields — both camelCase and snake_case are now accepted during deserialization
- Thanks to the crabcity maintainers for the detailed bug report

## 0.1.0 — toolpath-convo / 0.2.0 — toolpath-claude

### toolpath-convo 0.1.0

- New crate: provider-agnostic conversation types and traits for AI coding tools
- Types: `Turn`, `Role`, `ConversationView`, `ConversationMeta`, `TokenUsage`, `ToolInvocation`, `ToolResult`, `WatcherEvent`
- Traits: `ConversationProvider` (list/load conversations), `ConversationWatcher` (poll for updates)
- Enables consumer apps to code against a common conversation model instead of provider-specific types

### toolpath-claude 0.2.0

- Added convenience methods on `Message`: `text()`, `thinking()`, `tool_uses()`, `is_user()`, `is_assistant()`, `is_role()`
- Added convenience methods on `ConversationEntry`: `text()`, `role()`, `thinking()`, `tool_uses()`, `stop_reason()`, `model()`
- Added convenience methods on `Conversation`: `title(max_len)`, `first_user_text()`
- Implemented `toolpath_convo::ConversationProvider` for `ClaudeConvo`
- Implemented `toolpath_convo::ConversationWatcher` for sync `ConversationWatcher`
- Added `provider::to_view()` and `provider::to_turn()` for direct conversion
- New dependency: `toolpath-convo`

## 0.1.4 — toolpath / 0.2.0 — toolpath-cli

### toolpath 0.1.4

- Added `extra: HashMap<String, serde_json::Value>` with `#[serde(flatten)]` to `PathMeta`, `StepMeta`, and `GraphMeta`, matching the schema's `additionalProperties: true` and enabling round-trip fidelity for extension fields

### toolpath-cli 0.2.0

- **Breaking:** `path track` session files are now valid `{"Path": {...}}` Toolpath documents at all times. Tracking bookkeeping (buffer cache, sequence mappings) lives in `meta.track` and is stripped on export/close. Any Toolpath tool can read a live session file — `path validate`, `path query dead-ends`, `path render dot` all work mid-session without export.

## 0.1.3 — toolpath / 0.1.2 — all other crates

### All crates

- Improved README documentation: added motivating "why" context, cross-links between crates
- READMEs render as docs.rs landing pages with compilable examples

## 0.1.2 — toolpath / 0.1.1 — all other crates

### toolpath 0.1.2

- Added `repository`, `keywords`, and `categories` to crate metadata
- README now renders as the docs.rs landing page via `include_str!`
- All code examples in the README are compiled as doc tests

### toolpath-git 0.1.1

- Added `repository`, `keywords`, and `categories` to crate metadata
- Added `list_branches` to the API table in the README
- Added doc examples to `normalize_git_url` and `slugify_author`
- Module-level doc example for `derive`
- README now renders as the docs.rs landing page

### toolpath-claude 0.1.1

- Added `repository`, `keywords`, and `categories` to crate metadata
- README now renders as the docs.rs landing page

### toolpath-dot 0.1.1

- Added `repository`, `keywords`, and `categories` to crate metadata
- Added module-level documentation with usage example
- Added field docs to `RenderOptions`
- README now renders as the docs.rs landing page

### toolpath-cli 0.1.1

- Renamed crate from `path` to `toolpath-cli` (binary still called `path`)
- Moved crate directory from `crates/path/` to `crates/toolpath-cli/`
- Added `repository`, `keywords`, and `categories` to crate metadata
- Added `haiku` subcommand
- Installable via `cargo install toolpath-cli`

## 0.1.1 — toolpath

- Initial metadata-only release (added `repository`, `keywords`, `categories`)

## 0.1.0 — all crates

- Initial public release
- Core types: `Document`, `Graph`, `Path`, `Step` with builder API
- Query operations: `ancestors`, `dead_ends`, `filter_by_actor`, `filter_by_artifact`, `filter_by_time_range`
- Git derivation via `git2` (single branch -> Path, multiple branches -> Graph)
- Claude conversation derivation with filesystem watching
- Graphviz DOT rendering with actor color-coding and dead-end highlighting
- CLI with `derive`, `query`, `render`, `validate`, `list`, `merge`, `track` commands
- JSON Schema (`schema/toolpath.schema.json`)
- 11 example documents
- Full format specification (RFC.md)
