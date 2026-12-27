CREATE TABLE app.job_splits (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  bot_id text NOT NULL,
  conversation_id text NOT NULL,
  origin_task_id text,
  title text NOT NULL,
  source_key text NOT NULL,
  stopped_at bigint,
  merged_at bigint,
  created_at bigint NOT NULL,
  legacy_seq bigint NOT NULL,
  UNIQUE(wid,legacy_seq),
  PRIMARY KEY(wid,id),
  UNIQUE(wid,source_key)
);
CREATE TABLE app.agent_jobs (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  bot_id text NOT NULL,
  conversation_id text NOT NULL,
  origin_task_id text,
  todo_id text,
  title text NOT NULL,
  brief_json text NOT NULL,
  source_key text NOT NULL,
  progress text,
  progress_at bigint,
  stopped_at bigint,
  created_at bigint NOT NULL,
  split_id text,
  split_position bigint,
  kept_bot_id text,
  legacy_seq bigint NOT NULL,
  UNIQUE(wid,legacy_seq),
  PRIMARY KEY(wid,id),
  UNIQUE(wid,source_key), UNIQUE(wid,conversation_id), UNIQUE(wid,split_id,split_position),
  FOREIGN KEY(wid,split_id) REFERENCES app.job_splits(wid,id), FOREIGN KEY(wid,todo_id) REFERENCES app.todos(wid,id),
  CHECK(json_typeof(brief_json::json)='object')
);
CREATE TABLE app.agent_job_reports (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  job_id text NOT NULL,
  task_id text NOT NULL,
  state text NOT NULL,
  summary text NOT NULL,
  question text,
  waiting_for text,
  automatic bigint NOT NULL,
  message_id text,
  created_at bigint NOT NULL,
  detail text,
  legacy_seq bigint NOT NULL,
  UNIQUE(wid,legacy_seq),
  PRIMARY KEY(wid,id),
  UNIQUE(wid,task_id), FOREIGN KEY(wid,job_id) REFERENCES app.agent_jobs(wid,id),
  CHECK(state IN ('ready','question','blocked','failed','dropped') AND (state='question')=(question IS NOT NULL) AND automatic IN (0,1))
);
CREATE TABLE app.job_tool_receipts (
  wid uuid NOT NULL REFERENCES control.workspace,
  call_id text NOT NULL,
  argument_hash text NOT NULL,
  result_json text NOT NULL,
  PRIMARY KEY(wid,call_id),
  CHECK(json_typeof(result_json::json) IS NOT NULL)
);
CREATE TABLE app.job_archive_state (
  wid uuid NOT NULL REFERENCES control.workspace,
  job_id text NOT NULL,
  task_id text NOT NULL,
  version bigint NOT NULL,
  archived_at bigint,
  restored_at bigint,
  source text NOT NULL,
  batch_id text NOT NULL,
  PRIMARY KEY(wid,job_id),
  FOREIGN KEY(wid,job_id) REFERENCES app.agent_jobs(wid,id) ON DELETE CASCADE
);
CREATE TABLE app.job_archive_batches (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  bot_id text NOT NULL,
  request_key text NOT NULL,
  argument_hash text NOT NULL,
  source text NOT NULL,
  message_id text,
  action text NOT NULL,
  result_json text NOT NULL,
  created_at bigint NOT NULL,
  legacy_seq bigint NOT NULL,
  UNIQUE(wid,legacy_seq),
  PRIMARY KEY(wid,id),
  UNIQUE(wid,request_key), CHECK(json_typeof(result_json::json)='object')
);
DO $$
DECLARE t regclass;
BEGIN
  FOREACH t IN ARRAY ARRAY['app.job_splits','app.agent_jobs','app.agent_job_reports','app.job_tool_receipts','app.job_archive_state','app.job_archive_batches']::regclass[] LOOP
    PERFORM control.protect(t);
    PERFORM control.guard(t);
    EXECUTE format('CREATE TRIGGER jobs_state AFTER INSERT OR UPDATE OR DELETE ON %s FOR EACH ROW EXECUTE FUNCTION app.state_event()',t);
  END LOOP;
END $$;
CREATE INDEX agent_jobs_bot ON app.agent_jobs(wid,bot_id,created_at,legacy_seq);
CREATE INDEX agent_jobs_todo ON app.agent_jobs(wid,todo_id,bot_id) WHERE stopped_at IS NULL;
CREATE INDEX job_reports_by_job ON app.agent_job_reports(wid,job_id,created_at DESC,legacy_seq DESC);
CREATE INDEX job_archive_by_bot ON app.job_archive_batches(wid,bot_id,created_at DESC,legacy_seq DESC);
CREATE INDEX job_splits_open ON app.job_splits(wid,created_at) WHERE stopped_at IS NULL AND merged_at IS NULL;
CREATE TRIGGER job_tool_receipt_immutable BEFORE UPDATE OR DELETE ON app.job_tool_receipts FOR EACH ROW EXECUTE FUNCTION app.immutable();
-- Allow assistant-lifecycle cleanup and ON DELETE CASCADE. Never rewrite a batch.
CREATE TRIGGER job_archive_receipt_immutable BEFORE UPDATE ON app.job_archive_batches FOR EACH ROW EXECUTE FUNCTION app.immutable();
-- Pending cross-domain FKs, all scoped by wid:
-- agent_jobs, job_splits: bot_id -> agent_inboxes.bot_id, conversation_id -> conversations.id, origin_task_id -> tasks.id
-- agent_jobs.kept_bot_id -> bots.id, agent_job_reports.task_id -> tasks.id, agent_job_reports.message_id -> agent_messages.id
-- job_archive_batches.bot_id -> bots.id ON DELETE CASCADE, job_tool_receipts.call_id -> tool_calls.id.
