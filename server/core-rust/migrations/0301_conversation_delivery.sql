-- D07 accepts a task and its delivery in one transaction. D08 owns
-- execution and the legacy import mappings for these shared records.
CREATE TABLE app.runtime_sessions (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  workspace_id text NOT NULL,
  owner_user_id text NOT NULL,
  conversation_id text NOT NULL,
  bot_id text NOT NULL,
  storage_key text NOT NULL,
  sdk_version text NOT NULL,
  format_version text NOT NULL,
  status text NOT NULL CHECK (status IN ('active','closed','invalid')),
  created_at bigint NOT NULL,
  version bigint NOT NULL DEFAULT 1 CHECK (version > 0),
  legacy_seq bigint NOT NULL,
  PRIMARY KEY(wid, id),
  UNIQUE(wid, storage_key),
  UNIQUE (wid, id, workspace_id, owner_user_id, conversation_id, bot_id),
  UNIQUE (wid, id, workspace_id, owner_user_id, conversation_id)
);
SELECT control.protect('app.runtime_sessions'), control.guard('app.runtime_sessions');
CREATE UNIQUE INDEX runtime_sessions_legacy ON app.runtime_sessions(wid,legacy_seq);
CREATE TRIGGER ensure_position BEFORE INSERT ON app.runtime_sessions FOR EACH ROW EXECUTE FUNCTION app.chat_position();
CREATE TRIGGER legacy BEFORE INSERT OR UPDATE OF legacy_seq ON app.runtime_sessions FOR EACH ROW EXECUTE FUNCTION control.assign_legacy_seq();

ALTER TABLE app.tasks
  ADD COLUMN workspace_id text NOT NULL DEFAULT '',
  ADD COLUMN initiated_by_session_id text NOT NULL DEFAULT '',
  ADD COLUMN authorized_session_id text NOT NULL DEFAULT '',
  ADD COLUMN objective text NOT NULL DEFAULT '',
  ADD COLUMN legacy_max_model_calls bigint NOT NULL CHECK (legacy_max_model_calls > 0) DEFAULT 1,
  ADD COLUMN legacy_max_tool_calls bigint NOT NULL CHECK (legacy_max_tool_calls > 0) DEFAULT 1,
  ADD COLUMN legacy_token_budget bigint NOT NULL CHECK (legacy_token_budget > 0) DEFAULT 1,
  ADD COLUMN legacy_seq bigint NOT NULL;
CREATE UNIQUE INDEX tasks_legacy ON app.tasks(wid,legacy_seq);
CREATE TRIGGER ensure_position BEFORE INSERT ON app.tasks FOR EACH ROW EXECUTE FUNCTION app.chat_position();
CREATE TRIGGER legacy BEFORE INSERT OR UPDATE OF legacy_seq ON app.tasks FOR EACH ROW EXECUTE FUNCTION control.assign_legacy_seq();
CREATE TRIGGER tasks_insert AFTER INSERT ON app.tasks FOR EACH ROW WHEN (NEW.workspace_id <> '') EXECUTE FUNCTION app.state_event();
CREATE TRIGGER tasks_state AFTER UPDATE OR DELETE ON app.tasks FOR EACH ROW EXECUTE FUNCTION app.state_event();

CREATE TABLE app.agent_task_links (
  wid uuid NOT NULL REFERENCES control.workspace,
  task_id text NOT NULL,
  bot_id text NOT NULL,
  origin text NOT NULL CHECK(origin IN ('owner','routine','job')),
  source_key text NOT NULL,
  PRIMARY KEY(wid, task_id),
  UNIQUE(wid, source_key)
);
SELECT control.protect('app.agent_task_links'), control.guard('app.agent_task_links');

CREATE TABLE app.runtime_input_deliveries (
  wid uuid NOT NULL REFERENCES control.workspace,
  input_id text NOT NULL,
  workspace_id text NOT NULL,
  owner_user_id text NOT NULL,
  bot_id text NOT NULL,
  conversation_id text NOT NULL,
  runtime_session_id text NOT NULL,
  channel text NOT NULL CHECK (channel IN ('prompt','steer')),
  status text NOT NULL CHECK (status IN ('pending','applied','consumed','blocked','discarded')),
  runtime_entry_id text,
  applied_at bigint,
  consumed_at bigint,
  created_at bigint NOT NULL,
  PRIMARY KEY(wid, input_id),
  CHECK (status NOT IN ('applied','consumed') OR (runtime_entry_id IS NOT NULL AND applied_at IS NOT NULL)),
  CHECK ((status = 'consumed') = (consumed_at IS NOT NULL))
);
SELECT control.protect('app.runtime_input_deliveries'), control.guard('app.runtime_input_deliveries');

CREATE TABLE app.task_runs (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  task_id text NOT NULL,
  workspace_id text NOT NULL,
  owner_user_id text NOT NULL,
  conversation_id text NOT NULL,
  bot_id text NOT NULL,
  runtime_session_id text NOT NULL,
  run_no bigint NOT NULL CHECK (run_no > 0),
  worker_instance_id text NOT NULL,
  model_connection_id text NOT NULL,
  model_connection_version bigint NOT NULL CHECK (model_connection_version > 0),
  model_id text NOT NULL,
  status text NOT NULL CHECK (status IN ('active','waiting','ended','interrupted')),
  wait_started_at bigint,
  release_after_at bigint,
  started_at bigint NOT NULL,
  ended_at bigint,
  version bigint NOT NULL DEFAULT 1 CHECK (version > 0),
  PRIMARY KEY(wid, id),
  UNIQUE (wid, task_id, run_no),
  UNIQUE (wid, id, task_id, workspace_id, owner_user_id, conversation_id, bot_id, runtime_session_id),
  CHECK ((status IN ('ended','interrupted')) = (ended_at IS NOT NULL)),
  CHECK ((wait_started_at IS NULL) = (release_after_at IS NULL)),
  CHECK (release_after_at IS NULL OR release_after_at >= wait_started_at),
  CHECK (status != 'waiting' OR release_after_at IS NOT NULL)
);
SELECT control.protect('app.task_runs'), control.guard('app.task_runs');

CREATE TABLE app.tool_calls (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  task_id text NOT NULL,
  run_id text NOT NULL,
  workspace_id text NOT NULL,
  owner_user_id text NOT NULL,
  conversation_id text NOT NULL,
  bot_id text NOT NULL,
  runtime_session_id text NOT NULL,
  assistant_entry_id text NOT NULL,
  provider_tool_call_id text NOT NULL,
  tool_name text NOT NULL,
  tool_version text NOT NULL,
  target_kind text NOT NULL CHECK (target_kind IN ('device','memory','connector')),
  target_id text NOT NULL,
  arguments_json text NOT NULL CHECK (arguments_json IS JSON),
  canonical_envelope text NOT NULL CHECK (canonical_envelope IS JSON),
  argument_hash text NOT NULL CHECK (length(argument_hash) = 64),
  digest_version bigint NOT NULL DEFAULT 1 CHECK (digest_version = 1),
  status text NOT NULL CHECK (status IN ('proposed','awaiting_approval','ready','executing','succeeded','failed','unknown','cancelled','rejected')),
  authorization_snapshot_json text CHECK (authorization_snapshot_json IS NULL OR authorization_snapshot_json IS JSON),
  result_json text CHECK (result_json IS NULL OR result_json IS JSON),
  result_hash text CHECK (result_hash IS NULL OR length(result_hash) = 64),
  result_artifact_id text,
  created_at bigint NOT NULL,
  version bigint NOT NULL DEFAULT 1 CHECK (version > 0),
  retention_stage bigint NOT NULL DEFAULT 0,
  legacy_seq bigint NOT NULL,
  PRIMARY KEY(wid, id),
  UNIQUE (wid, runtime_session_id, assistant_entry_id, provider_tool_call_id),
  UNIQUE (wid, id, workspace_id, owner_user_id, conversation_id),
  UNIQUE (wid, id, workspace_id, owner_user_id, bot_id, target_kind, target_id),
  UNIQUE (wid, id, workspace_id, owner_user_id, argument_hash),
  CHECK (status NOT IN ('succeeded','failed') OR (result_hash IS NOT NULL AND (result_json IS NOT NULL OR result_artifact_id IS NOT NULL)))
);
SELECT control.protect('app.tool_calls'), control.guard('app.tool_calls');
CREATE UNIQUE INDEX tool_calls_legacy ON app.tool_calls(wid,legacy_seq);
CREATE TRIGGER ensure_position BEFORE INSERT ON app.tool_calls FOR EACH ROW EXECUTE FUNCTION app.chat_position();
CREATE TRIGGER legacy BEFORE INSERT OR UPDATE OF legacy_seq ON app.tool_calls FOR EACH ROW EXECUTE FUNCTION control.assign_legacy_seq();

CREATE TABLE app.model_invocations (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  run_id text NOT NULL,
  request_key text NOT NULL,
  purpose text NOT NULL CHECK (purpose IN ('answer','compact','title','runtime_internal')),
  purpose_detail text,
  status text NOT NULL CHECK (status IN ('prepared','in_flight','succeeded','failed','cancelled','unknown')),
  input_tokens bigint CHECK (input_tokens IS NULL OR input_tokens >= 0),
  output_tokens bigint CHECK (output_tokens IS NULL OR output_tokens >= 0),
  cost_microusd bigint CHECK (cost_microusd IS NULL OR cost_microusd >= 0),
  usage_known bigint NOT NULL DEFAULT 0 CHECK (usage_known IN (0,1)),
  created_at bigint NOT NULL,
  finished_at bigint,
  cache_read bigint,
  cache_write bigint,
  memory_tokens bigint,
  legacy_seq bigint NOT NULL,
  PRIMARY KEY(wid, id),
  UNIQUE (wid, run_id, request_key),
  CHECK (usage_known = 0 OR (input_tokens IS NOT NULL AND output_tokens IS NOT NULL)),
  CHECK ((purpose = 'runtime_internal' AND purpose_detail IS NOT NULL AND length(purpose_detail) BETWEEN 1 AND 64) OR (purpose != 'runtime_internal' AND purpose_detail IS NULL))
);
SELECT control.protect('app.model_invocations'), control.guard('app.model_invocations');
CREATE UNIQUE INDEX model_invocations_legacy ON app.model_invocations(wid,legacy_seq);
CREATE TRIGGER ensure_position BEFORE INSERT ON app.model_invocations FOR EACH ROW EXECUTE FUNCTION app.chat_position();
CREATE TRIGGER legacy BEFORE INSERT OR UPDATE OF legacy_seq ON app.model_invocations FOR EACH ROW EXECUTE FUNCTION control.assign_legacy_seq();

CREATE TABLE app.retired_call_keys (
  wid uuid NOT NULL REFERENCES control.workspace,
  digest text NOT NULL,
  PRIMARY KEY(wid, digest)
);
SELECT control.protect('app.retired_call_keys'), control.guard('app.retired_call_keys');

CREATE TABLE app.conversation_handovers (
  wid uuid NOT NULL REFERENCES control.workspace,
  conversation_id text NOT NULL,
  bot_id text NOT NULL,
  first_entry text NOT NULL,
  last_entry text NOT NULL,
  started_at bigint NOT NULL,
  ended_at bigint NOT NULL,
  body text NOT NULL,
  model text NOT NULL,
  input_tokens bigint NOT NULL DEFAULT 0,
  output_tokens bigint NOT NULL DEFAULT 0,
  cache_read bigint NOT NULL DEFAULT 0,
  cache_write bigint NOT NULL DEFAULT 0,
  duration_ms bigint NOT NULL DEFAULT 0,
  notes_snapshot_json text NOT NULL CHECK (notes_snapshot_json IS JSON),
  gathered_at bigint NOT NULL,
  created_at bigint NOT NULL,
  PRIMARY KEY(wid, conversation_id)
);
SELECT control.protect('app.conversation_handovers'), control.guard('app.conversation_handovers');

CREATE TABLE app.context_checkpoints (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  bot_id text NOT NULL,
  task_id text NOT NULL,
  conversation_id text NOT NULL,
  summary text NOT NULL,
  first_entry text NOT NULL,
  last_entry text NOT NULL,
  tokens_before bigint NOT NULL,
  created_at bigint NOT NULL,
  PRIMARY KEY(wid, id)
);
SELECT control.protect('app.context_checkpoints'), control.guard('app.context_checkpoints');


CREATE UNIQUE INDEX runtime_one_active ON app.runtime_sessions(wid,conversation_id) WHERE status='active';
CREATE INDEX runtime_ready ON app.runtime_input_deliveries(wid,runtime_session_id,created_at) WHERE status='pending';
CREATE INDEX task_history ON app.tasks(wid,conversation_id,created_at,legacy_seq);
CREATE INDEX task_owner ON app.tasks(wid,bot_id,created_at) WHERE ended_at IS NULL;
CREATE INDEX calls_by_task ON app.tool_calls(wid,task_id,created_at,legacy_seq);
CREATE INDEX task_model ON app.task_runs(wid,conversation_id,model_connection_id,model_id);
CREATE INDEX usage_history ON app.model_invocations(wid,run_id,finished_at DESC,legacy_seq DESC);
ALTER TABLE app.runtime_sessions ADD FOREIGN KEY(wid,conversation_id,bot_id) REFERENCES app.conversations(wid,id,bot_id);
ALTER TABLE app.runtime_input_deliveries ADD FOREIGN KEY(wid,input_id) REFERENCES app.conversation_inputs(wid,id),
  ADD FOREIGN KEY(wid,runtime_session_id) REFERENCES app.runtime_sessions(wid,id);
ALTER TABLE app.agent_task_links ADD FOREIGN KEY(wid,task_id,bot_id) REFERENCES app.tasks(wid,id,bot_id);
ALTER TABLE app.task_runs ADD FOREIGN KEY(wid,task_id,conversation_id) REFERENCES app.tasks(wid,id,conversation_id);
ALTER TABLE app.model_invocations ADD FOREIGN KEY(wid,run_id) REFERENCES app.task_runs(wid,id);
ALTER TABLE app.tool_calls ADD FOREIGN KEY(wid,run_id) REFERENCES app.task_runs(wid,id);

ALTER TABLE app.session_event DROP CONSTRAINT session_event_kind_check,
 ADD CONSTRAINT session_event_kind_check CHECK(kind IN ('session_start','input','notice','excerpt','assistant','tool_request','tool_result','summary','branch','handover','redaction'));
ALTER TABLE app.session_checkpoint ADD COLUMN privacy_epoch bigint NOT NULL DEFAULT 0,
 ADD COLUMN branch_id text NOT NULL DEFAULT 'main', ADD COLUMN applied_input_ids text[] NOT NULL DEFAULT '{}',
 ADD COLUMN consumed_input_ids text[] NOT NULL DEFAULT '{}', ADD COLUMN progress_length bigint NOT NULL DEFAULT 0,
 ADD COLUMN first_kept bigint NOT NULL DEFAULT 0;
CREATE INDEX session_compactions ON app.session_event(wid,conversation_id,seq DESC) WHERE kind IN ('handover','summary');
CREATE TABLE app.chat_dispatch (
 wid uuid, task_id text, selection jsonb NOT NULL, due_ms bigint NOT NULL,
 stream_text text NOT NULL DEFAULT '', retries int NOT NULL DEFAULT 0,
 PRIMARY KEY(wid,task_id), FOREIGN KEY(wid,task_id) REFERENCES app.tasks(wid,id)
);
SELECT control.protect('app.chat_dispatch'),control.guard('app.chat_dispatch');
CREATE INDEX due_chat ON app.chat_dispatch(wid,due_ms);

-- Used for authorizing copied messages and cascading later revocations.
CREATE TABLE app.chat_copies (
 wid uuid, original text, copy text, PRIMARY KEY(wid,original,copy),
 FOREIGN KEY(wid,original) REFERENCES app.message(wid,id),
 FOREIGN KEY(wid,copy) REFERENCES app.message(wid,id)
);
SELECT control.protect('app.chat_copies'),control.guard('app.chat_copies');
-- Integration FKs: tasks.*_session_id -> D02 user_sessions,
-- task_runs.model_connection_id -> D15 model_connections, tool_calls.result_artifact_id -> D08 artifacts.
