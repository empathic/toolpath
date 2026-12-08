-- A store opencode migrated: one session written by a release before the
-- current schema (the `session` / `message` / `part` tables, which opencode
-- keeps), and the copy opencode's `database/v1-migration.bun.ts`
-- (`transformSession`) wrote of it into `session_v2` / `session_message`.
-- Loaded after `current_schema.sql`. `{S0}`, `{S1}` and `{S2}` stand for
-- snapshot tree ids the test writes into the snapshot repository.
--
-- Each assistant message is one model step (step-start .. step-finish), as
-- opencode wrote them; the copy keeps the first step-start snapshot as
-- `snapshot.start`, the last step-finish one as `snapshot.end`, and the
-- patch parts' files as `snapshot.files`. A `system` message, the notice
-- the migration appends when the history calls a tool whose name or input
-- changed, closes the copy.

CREATE TABLE session (
  id text PRIMARY KEY, project_id text NOT NULL, parent_id text,
  slug text NOT NULL, directory text NOT NULL, title text NOT NULL,
  version text NOT NULL, share_url text,
  summary_additions integer, summary_deletions integer,
  summary_files integer, summary_diffs text, revert text, permission text,
  time_created integer NOT NULL, time_updated integer NOT NULL,
  time_compacting integer, time_archived integer, workspace_id text
);
CREATE TABLE message (
  id text PRIMARY KEY, session_id text NOT NULL,
  time_created integer NOT NULL, time_updated integer NOT NULL,
  data text NOT NULL
);
CREATE TABLE part (
  id text PRIMARY KEY, message_id text NOT NULL, session_id text NOT NULL,
  time_created integer NOT NULL, time_updated integer NOT NULL,
  data text NOT NULL
);

INSERT INTO project (id, worktree, time_created, time_updated, sandboxes)
  VALUES ('proj', '/work/demo', 900, 900, '[]');

-- ── The older tables ────────────────────────────────────────────────────

INSERT INTO session (id, project_id, slug, directory, title, version, time_created, time_updated)
  VALUES ('ses_mig', 'proj', 'demo', '/work/demo', 'Fix the greeting', '1.14.41', 1000, 1280);

INSERT INTO message (id, session_id, time_created, time_updated, data) VALUES
  ('msg_01', 'ses_mig', 1001, 1001, '{"role":"user","time":{"created":1001},"agent":"build","model":{"providerID":"anthropic","modelID":"claude-sonnet-4-6"}}'),
  ('msg_02', 'ses_mig', 1010, 1050, '{"parentID":"msg_01","role":"assistant","mode":"build","agent":"build","path":{"cwd":"/work/demo","root":"/work/demo"},"cost":0.01,"tokens":{"input":100,"output":20,"reasoning":5,"cache":{"read":0,"write":0}},"modelID":"claude-sonnet-4-6","providerID":"anthropic","time":{"created":1010,"completed":1050},"finish":"tool-calls"}'),
  ('msg_03', 'ses_mig', 1051, 1100, '{"parentID":"msg_01","role":"assistant","mode":"build","agent":"build","path":{"cwd":"/work/demo","root":"/work/demo"},"cost":0.01,"tokens":{"input":20,"output":30,"reasoning":0,"cache":{"read":100,"write":0}},"modelID":"claude-sonnet-4-6","providerID":"anthropic","time":{"created":1051,"completed":1100},"finish":"tool-calls"}'),
  ('msg_04', 'ses_mig', 1101, 1120, '{"parentID":"msg_01","role":"assistant","mode":"build","agent":"build","path":{"cwd":"/work/demo","root":"/work/demo"},"cost":0.01,"tokens":{"input":5,"output":10,"reasoning":0,"cache":{"read":150,"write":0}},"modelID":"claude-sonnet-4-6","providerID":"anthropic","time":{"created":1101,"completed":1120},"finish":"stop"}'),
  ('msg_05', 'ses_mig', 1200, 1200, '{"role":"user","time":{"created":1200},"agent":"build","model":{"providerID":"anthropic","modelID":"claude-sonnet-4-6"}}'),
  ('msg_06', 'ses_mig', 1210, 1260, '{"parentID":"msg_05","role":"assistant","mode":"build","agent":"build","path":{"cwd":"/work/demo","root":"/work/demo"},"cost":0.02,"tokens":{"input":40,"output":60,"reasoning":12,"cache":{"read":160,"write":8}},"modelID":"claude-sonnet-4-6","providerID":"anthropic","time":{"created":1210,"completed":1260},"finish":"tool-calls"}'),
  ('msg_07', 'ses_mig', 1261, 1280, '{"parentID":"msg_05","role":"assistant","mode":"build","agent":"build","path":{"cwd":"/work/demo","root":"/work/demo"},"cost":0.01,"tokens":{"input":6,"output":3,"reasoning":0,"cache":{"read":220,"write":0}},"modelID":"claude-sonnet-4-6","providerID":"anthropic","time":{"created":1261,"completed":1280},"finish":"stop"}');

INSERT INTO part (id, message_id, session_id, time_created, time_updated, data) VALUES
  ('prt_01a', 'msg_01', 'ses_mig', 1001, 1001, '{"type":"text","text":"Fix the greeting in hello.txt."}'),
  ('prt_02a', 'msg_02', 'ses_mig', 1011, 1011, '{"type":"step-start","snapshot":"{S0}"}'),
  ('prt_02b', 'msg_02', 'ses_mig', 1012, 1013, '{"type":"reasoning","text":"Read it first.","time":{"start":1012,"end":1013}}'),
  ('prt_02c', 'msg_02', 'ses_mig', 1014, 1020, '{"type":"tool","tool":"read","callID":"call_read","state":{"status":"completed","input":{"filePath":"/work/demo/hello.txt"},"output":"1: hello","title":"hello.txt","metadata":{},"time":{"start":1014,"end":1020}}}'),
  ('prt_02d', 'msg_02', 'ses_mig', 1049, 1049, '{"type":"step-finish","reason":"tool-calls","snapshot":"{S0}","tokens":{"input":100,"output":20,"reasoning":5,"cache":{"read":0,"write":0}},"cost":0.01}'),
  ('prt_03a', 'msg_03', 'ses_mig', 1052, 1052, '{"type":"step-start","snapshot":"{S0}"}'),
  ('prt_03b', 'msg_03', 'ses_mig', 1053, 1090, '{"type":"tool","tool":"edit","callID":"call_edit","state":{"status":"completed","input":{"filePath":"/work/demo/hello.txt","oldString":"hello","newString":"hello, world"},"output":"Edit applied successfully.","title":"hello.txt","metadata":{},"time":{"start":1053,"end":1090}}}'),
  ('prt_03c', 'msg_03', 'ses_mig', 1098, 1098, '{"type":"step-finish","reason":"tool-calls","snapshot":"{S1}","tokens":{"input":20,"output":30,"reasoning":0,"cache":{"read":100,"write":0}},"cost":0.01}'),
  ('prt_03d', 'msg_03', 'ses_mig', 1099, 1099, '{"type":"patch","hash":"{S0}","files":["/work/demo/hello.txt"]}'),
  ('prt_04a', 'msg_04', 'ses_mig', 1102, 1102, '{"type":"step-start","snapshot":"{S1}"}'),
  ('prt_04b', 'msg_04', 'ses_mig', 1103, 1110, '{"type":"text","text":"Fixed the greeting.","time":{"start":1103,"end":1110}}'),
  ('prt_04c', 'msg_04', 'ses_mig', 1119, 1119, '{"type":"step-finish","reason":"stop","snapshot":"{S1}","tokens":{"input":5,"output":10,"reasoning":0,"cache":{"read":150,"write":0}},"cost":0.01}'),
  ('prt_05a', 'msg_05', 'ses_mig', 1200, 1200, '{"type":"text","text":"Now write the build output, and a note."}'),
  ('prt_06a', 'msg_06', 'ses_mig', 1211, 1211, '{"type":"step-start","snapshot":"{S1}"}'),
  ('prt_06b', 'msg_06', 'ses_mig', 1212, 1220, '{"type":"reasoning","text":"build/ is ignored; the note is not.","time":{"start":1212,"end":1220}}'),
  ('prt_06c', 'msg_06', 'ses_mig', 1221, 1230, '{"type":"tool","tool":"write","callID":"call_write","state":{"status":"completed","input":{"filePath":"/work/demo/build/out.txt","content":"ok\n"},"output":"Wrote file successfully.","title":"build/out.txt","metadata":{},"time":{"start":1221,"end":1230}}}'),
  ('prt_06d', 'msg_06', 'ses_mig', 1231, 1250, '{"type":"tool","tool":"bash","callID":"call_bash","state":{"status":"completed","input":{"command":"echo note > notes.md","description":"Write a note"},"output":"","title":"Write a note","metadata":{"exit":0},"time":{"start":1231,"end":1250}}}'),
  ('prt_06e', 'msg_06', 'ses_mig', 1258, 1258, '{"type":"step-finish","reason":"tool-calls","snapshot":"{S2}","tokens":{"input":40,"output":60,"reasoning":12,"cache":{"read":160,"write":8}},"cost":0.02}'),
  ('prt_06f', 'msg_06', 'ses_mig', 1259, 1259, '{"type":"patch","hash":"{S1}","files":["/work/demo/notes.md"]}'),
  ('prt_07a', 'msg_07', 'ses_mig', 1262, 1262, '{"type":"step-start","snapshot":"{S2}"}'),
  ('prt_07b', 'msg_07', 'ses_mig', 1263, 1270, '{"type":"text","text":"Done.","time":{"start":1263,"end":1270}}'),
  ('prt_07c', 'msg_07', 'ses_mig', 1279, 1279, '{"type":"step-finish","reason":"stop","snapshot":"{S2}","tokens":{"input":6,"output":3,"reasoning":0,"cache":{"read":220,"write":0}},"cost":0.01}');

-- ── The copy in the current schema ──────────────────────────────────────

INSERT INTO session_v2 (id, project_id, slug, directory, title, version, cost,
                        tokens_input, tokens_output, tokens_reasoning, tokens_cache_read, tokens_cache_write,
                        agent, model, time_created, time_updated)
  VALUES ('ses_mig', 'proj', 'demo', '/work/demo', 'Fix the greeting', '1.14.41', 0.06,
          171, 123, 17, 630, 8,
          'build', '{"id":"claude-sonnet-4-6","providerID":"anthropic","variant":"default"}', 1000, 1280);

INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data) VALUES
  ('msg_01', 'ses_mig', 'user', 0, 1001, 1001, '{"text":"Fix the greeting in hello.txt.","time":{"created":1001}}'),
  ('msg_02', 'ses_mig', 'assistant', 1, 1010, 1050, '{"agent":"build","model":{"providerID":"anthropic","id":"claude-sonnet-4-6","variant":"default"},"content":[{"type":"reasoning","text":"Read it first.","time":{"created":1012,"completed":1013}},{"type":"tool","id":"call_read","name":"read","state":{"status":"completed","input":{"filePath":"/work/demo/hello.txt"},"content":[{"type":"text","text":"1: hello"}],"metadata":{}},"time":{"created":1014,"completed":1020}}],"snapshot":{"start":"{S0}","end":"{S0}"},"finish":"tool-calls","cost":0.01,"tokens":{"input":100,"output":20,"reasoning":5,"cache":{"read":0,"write":0}},"time":{"created":1010,"completed":1050}}'),
  ('msg_03', 'ses_mig', 'assistant', 2, 1051, 1100, '{"agent":"build","model":{"providerID":"anthropic","id":"claude-sonnet-4-6","variant":"default"},"content":[{"type":"tool","id":"call_edit","name":"edit","state":{"status":"completed","input":{"filePath":"/work/demo/hello.txt","oldString":"hello","newString":"hello, world"},"content":[{"type":"text","text":"Edit applied successfully."}],"metadata":{}},"time":{"created":1053,"completed":1090}}],"snapshot":{"start":"{S0}","end":"{S1}","files":["/work/demo/hello.txt"]},"finish":"tool-calls","cost":0.01,"tokens":{"input":20,"output":30,"reasoning":0,"cache":{"read":100,"write":0}},"time":{"created":1051,"completed":1100}}'),
  ('msg_04', 'ses_mig', 'assistant', 3, 1101, 1120, '{"agent":"build","model":{"providerID":"anthropic","id":"claude-sonnet-4-6","variant":"default"},"content":[{"type":"text","text":"Fixed the greeting."}],"snapshot":{"start":"{S1}","end":"{S1}"},"finish":"stop","cost":0.01,"tokens":{"input":5,"output":10,"reasoning":0,"cache":{"read":150,"write":0}},"time":{"created":1101,"completed":1120}}'),
  ('msg_05', 'ses_mig', 'user', 4, 1200, 1200, '{"text":"Now write the build output, and a note.","time":{"created":1200}}'),
  ('msg_06', 'ses_mig', 'assistant', 5, 1210, 1260, '{"agent":"build","model":{"providerID":"anthropic","id":"claude-sonnet-4-6","variant":"default"},"content":[{"type":"reasoning","text":"build/ is ignored; the note is not.","time":{"created":1212,"completed":1220}},{"type":"tool","id":"call_write","name":"write","state":{"status":"completed","input":{"filePath":"/work/demo/build/out.txt","content":"ok\n"},"content":[{"type":"text","text":"Wrote file successfully."}],"metadata":{}},"time":{"created":1221,"completed":1230}},{"type":"tool","id":"call_bash","name":"bash","state":{"status":"completed","input":{"command":"echo note > notes.md","description":"Write a note"},"content":[{"type":"text","text":""}],"metadata":{"exit":0}},"time":{"created":1231,"completed":1250}}],"snapshot":{"start":"{S1}","end":"{S2}","files":["/work/demo/notes.md"]},"finish":"tool-calls","cost":0.02,"tokens":{"input":40,"output":60,"reasoning":12,"cache":{"read":160,"write":8}},"time":{"created":1210,"completed":1260}}'),
  ('msg_07', 'ses_mig', 'assistant', 6, 1261, 1280, '{"agent":"build","model":{"providerID":"anthropic","id":"claude-sonnet-4-6","variant":"default"},"content":[{"type":"text","text":"Done."}],"snapshot":{"start":"{S2}","end":"{S2}"},"finish":"stop","cost":0.01,"tokens":{"input":6,"output":3,"reasoning":0,"cache":{"read":220,"write":0}},"time":{"created":1261,"completed":1280}}'),
  ('msg_07FikcNxu5ReG6HX', 'ses_mig', 'system', 7, 1261, 1280, '{"text":"The available tools have changed.\n\nThe `bash` tool is now `shell` and must be called by that name.\n\nThe following tools now take `path` instead of `filePath`: `read`, `edit`, `write`.","time":{"created":1261}}');
