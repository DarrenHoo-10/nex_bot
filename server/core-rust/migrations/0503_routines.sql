CREATE TABLE app.agent_routines (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  bot_id text NOT NULL,
  name text NOT NULL,
  prompt text NOT NULL,
  schedule_kind text NOT NULL,
  interval_ms bigint,
  local_time text,
  time_zone text NOT NULL,
  enabled bigint NOT NULL,
  next_due_at bigint,
  version bigint NOT NULL,
  created_at bigint NOT NULL,
  task_kind text NOT NULL,
  run_at bigint,
  deleted_at bigint,
  legacy_seq bigint NOT NULL,
  UNIQUE(wid,legacy_seq),
  PRIMARY KEY(wid,id),
  CHECK(enabled IN(0,1) AND (enabled=0 OR next_due_at IS NOT NULL) AND version>0),
  CHECK(schedule_kind IN ('once','interval','daily') AND (schedule_kind='interval')=(interval_ms IS NOT NULL)
    AND (schedule_kind='daily')=(local_time IS NOT NULL) AND interval_ms>=60000),
  CHECK(task_kind IN ('reminder','monitor','report','action'))
);
CREATE TABLE app.routine_occurrences (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  routine_id text NOT NULL,
  routine_version bigint NOT NULL,
  scheduled_at bigint NOT NULL,
  status text NOT NULL,
  task_id text,
  created_at bigint NOT NULL,
  name text NOT NULL,
  prompt text NOT NULL,
  task_kind text NOT NULL,
  trigger_source text NOT NULL,
  expires_at bigint,
  reason text,
  started_at bigint,
  finished_at bigint,
  attempt bigint NOT NULL,
  max_attempts bigint NOT NULL,
  retry_at bigint,
  legacy_seq bigint NOT NULL,
  UNIQUE(wid,legacy_seq),
  PRIMARY KEY(wid,id),
  FOREIGN KEY(wid,routine_id) REFERENCES app.agent_routines(wid,id),
  UNIQUE(wid,routine_id,scheduled_at), UNIQUE(wid,task_id),
  CHECK(status IN ('pending','running','retrying','succeeded','failed','cancelled','skipped')),
  CHECK(trigger_source IN ('manual','schedule') AND attempt>=0 AND max_attempts>=1),
  CHECK((status<>'running' OR task_id IS NOT NULL) AND (status<>'retrying' OR retry_at IS NOT NULL))
);
CREATE TABLE app.routine_occurrence_attempts (
  wid uuid NOT NULL REFERENCES control.workspace,
  occurrence_id text NOT NULL,
  attempt bigint NOT NULL,
  task_id text NOT NULL,
  status text NOT NULL,
  error text,
  started_at bigint NOT NULL,
  finished_at bigint,
  PRIMARY KEY(wid,occurrence_id,attempt),
  FOREIGN KEY(wid,occurrence_id) REFERENCES app.routine_occurrences(wid,id) ON DELETE CASCADE,
  UNIQUE(wid,task_id), CHECK(attempt>=1 AND status IN ('running','succeeded','failed','cancelled','skipped'))
);
CREATE TABLE app.routine_tool_receipts (
  wid uuid NOT NULL REFERENCES control.workspace,
  call_id text NOT NULL,
  argument_hash text NOT NULL,
  result_json text NOT NULL,
  created_at bigint NOT NULL,
  PRIMARY KEY(wid,call_id),
  CHECK(json_typeof(result_json::json) IS NOT NULL)
);
CREATE TABLE app.routine_origins (
  wid uuid NOT NULL REFERENCES control.workspace,
  routine_id text NOT NULL,
  task_id text NOT NULL,
  PRIMARY KEY(wid,routine_id,task_id),
  FOREIGN KEY(wid,routine_id) REFERENCES app.agent_routines(wid,id)
);
DO $$
DECLARE t regclass;
BEGIN
  FOREACH t IN ARRAY ARRAY['app.agent_routines','app.routine_occurrences','app.routine_occurrence_attempts','app.routine_tool_receipts','app.routine_origins']::regclass[] LOOP
    PERFORM control.protect(t);
    PERFORM control.guard(t);
    EXECUTE format('CREATE TRIGGER routines_state AFTER INSERT OR UPDATE OR DELETE ON %s FOR EACH ROW EXECUTE FUNCTION app.state_event()',t);
  END LOOP;
END $$;
CREATE INDEX routine_due ON app.agent_routines(wid,next_due_at) WHERE enabled=1 AND deleted_at IS NULL;
CREATE INDEX routine_bot ON app.agent_routines(wid,bot_id);
CREATE INDEX routine_pending ON app.routine_occurrences(wid,coalesce(retry_at,scheduled_at),legacy_seq) WHERE status IN ('pending','retrying');
CREATE INDEX routine_running ON app.routine_occurrences(wid,expires_at) WHERE status='running';
CREATE INDEX routine_recent ON app.routine_occurrences(wid,created_at DESC,legacy_seq DESC);
CREATE TRIGGER routine_lifecycle AFTER INSERT OR UPDATE OR DELETE ON app.agent_routines FOR EACH ROW EXECUTE FUNCTION app.todo_lifecycle();
CREATE TRIGGER routine_receipt_immutable BEFORE UPDATE OR DELETE ON app.routine_tool_receipts FOR EACH ROW EXECUTE FUNCTION app.immutable();
-- Pending cross-domain FKs, all scoped by wid:
-- agent_routines.bot_id -> agent_inboxes.bot_id, routine_tool_receipts.call_id -> tool_calls.id,
-- routine_occurrences.task_id, routine_occurrence_attempts.task_id, routine_origins.task_id -> tasks.id.
