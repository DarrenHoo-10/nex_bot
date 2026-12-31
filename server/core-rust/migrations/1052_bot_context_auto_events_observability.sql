-- Forward-compatible schema additions for:
-- 1. NexBot incremental context compaction, shared cooldown, and distinct maintenance outcomes.
-- 2. Unified persistent auto-event aggregation (optimistic CAS, no pessimistic locks).
-- 3. Metadata-only staged latency observability on model_invocations and task_runs.

-- ============================================================================
-- 1. Incremental context compaction & maintenance outcome tracking
-- ============================================================================

ALTER TABLE app.runtime_maintenance_due
  DROP CONSTRAINT IF EXISTS runtime_maintenance_due_reason_check,
  ADD CONSTRAINT runtime_maintenance_due_reason_check
    CHECK (reason IN ('budget', 'digest', 'prepare'));

ALTER TABLE app.maintenance_runs
  ADD COLUMN IF NOT EXISTS outcome text
    CHECK (outcome IS NULL OR outcome IN (
      'succeeded', 'local_only', 'not_needed', 'interrupted', 'retryable_failure', 'failed'
    )),
  ADD COLUMN IF NOT EXISTS retry_at bigint,
  ADD COLUMN IF NOT EXISTS error_class text,
  ADD COLUMN IF NOT EXISTS batch_input_tokens bigint,
  ADD COLUMN IF NOT EXISTS batch_output_tokens bigint,
  ADD COLUMN IF NOT EXISTS saved_tokens bigint;

-- Preserve explicit 'interrupted' outcome when user input supersedes background maintenance.
CREATE OR REPLACE FUNCTION app.interrupt_chat_maintenance() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF app.importing(NEW.wid) THEN RETURN NEW; END IF;
  UPDATE app.maintenance_runs
    SET status = 'interrupted',
        outcome = 'interrupted',
        ended_at = NEW.created_at
    WHERE conversation_id = NEW.conversation_id AND status = 'active';
  DELETE FROM app.run_lease WHERE conversation_id = NEW.conversation_id AND task_id IS NULL;
  DELETE FROM app.runtime_maintenance_due WHERE conversation_id = NEW.conversation_id;
  RETURN NEW;
END $$;

ALTER TABLE app.compaction_failures
  ADD COLUMN IF NOT EXISTS conversation_id text,
  ADD COLUMN IF NOT EXISTS checkpoint_id text,
  ADD COLUMN IF NOT EXISTS strategy text,
  ADD COLUMN IF NOT EXISTS batch_scale_pct integer NOT NULL DEFAULT 100
    CHECK (batch_scale_pct >= 25 AND batch_scale_pct <= 100),
  ADD COLUMN IF NOT EXISTS max_attempts integer NOT NULL DEFAULT 4
    CHECK (max_attempts >= 1 AND max_attempts <= 20);

CREATE INDEX IF NOT EXISTS compaction_failures_conv_lookup
  ON app.compaction_failures(wid, conversation_id, next_at)
  WHERE conversation_id IS NOT NULL;

-- Stable segmented handover summaries (APEC-style) and rule-revision invalidation proof.
ALTER TABLE app.conversation_handovers
  ADD COLUMN IF NOT EXISTS segments_json text,
  ADD COLUMN IF NOT EXISTS rule_revision bigint;

ALTER TABLE app.context_checkpoints
  ADD COLUMN IF NOT EXISTS segments_json text;

-- First-class constraint management reusing app.conversation_note_items (no parallel memory store).
ALTER TABLE app.conversation_note_items
  ADD COLUMN IF NOT EXISTS scope text NOT NULL DEFAULT 'conversation'
    CHECK (scope IN ('conversation', 'topic', 'task')),
  ADD COLUMN IF NOT EXISTS quote text,
  ADD COLUMN IF NOT EXISTS status text NOT NULL DEFAULT 'active'
    CHECK (status IN ('active', 'superseded', 'revoked')),
  ADD COLUMN IF NOT EXISTS supersedes_id text;

CREATE INDEX IF NOT EXISTS conversation_note_items_active_rules
  ON app.conversation_note_items(wid, conversation_id, kind, seq)
  WHERE deleted_at IS NULL AND status = 'active';

-- ============================================================================
-- 2. Unified auto-event aggregation (optimistic CAS + partial unique indexes)
-- ============================================================================

CREATE TABLE IF NOT EXISTS app.auto_event_batches (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  domain text NOT NULL,
  policy text NOT NULL CHECK (policy IN ('immediate', 'keyed_window', 'latest_only', 'idempotent_dedup')),
  agg_key text NOT NULL,
  bot_id text NOT NULL,
  monitor_id text,
  monitor_version bigint,
  connector_version bigint,
  status text NOT NULL CHECK (status IN ('pending', 'dispatching', 'running', 'completed', 'cancelled')),
  first_event_at bigint NOT NULL,
  due_at bigint NOT NULL,
  max_wait_at bigint NOT NULL,
  max_batch integer NOT NULL DEFAULT 8 CHECK (max_batch >= 1 AND max_batch <= 100),
  item_count integer NOT NULL DEFAULT 0 CHECK (item_count >= 0),
  flush_now boolean NOT NULL DEFAULT false,
  retry_count integer NOT NULL DEFAULT 0 CHECK (retry_count >= 0),
  retry_not_before bigint,
  task_id text,
  version bigint NOT NULL DEFAULT 1 CHECK (version >= 1),
  created_at bigint NOT NULL,
  updated_at bigint NOT NULL,
  PRIMARY KEY (wid, id)
);

-- At most one pending batch and at most one running/dispatching batch per (wid, domain, agg_key).
CREATE UNIQUE INDEX IF NOT EXISTS auto_event_one_pending_per_key
  ON app.auto_event_batches(wid, domain, agg_key)
  WHERE status = 'pending';

CREATE UNIQUE INDEX IF NOT EXISTS auto_event_one_running_per_key
  ON app.auto_event_batches(wid, domain, agg_key)
  WHERE status IN ('dispatching', 'running');

CREATE INDEX IF NOT EXISTS auto_event_due
  ON app.auto_event_batches(wid, retry_not_before NULLS FIRST, due_at)
  WHERE status = 'pending';

CREATE INDEX IF NOT EXISTS auto_event_terminal
  ON app.auto_event_batches(wid, updated_at)
  WHERE status IN ('completed', 'cancelled');

CREATE INDEX IF NOT EXISTS auto_event_task
  ON app.auto_event_batches(wid, task_id)
  WHERE task_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS auto_event_monitor
  ON app.auto_event_batches(wid, monitor_id)
  WHERE status = 'pending';

CREATE INDEX IF NOT EXISTS auto_event_bot
  ON app.auto_event_batches(wid, bot_id)
  WHERE status IN ('pending', 'dispatching', 'running');

CREATE TABLE IF NOT EXISTS app.auto_event_items (
  wid uuid NOT NULL REFERENCES control.workspace,
  batch_id text NOT NULL,
  seq integer NOT NULL CHECK (seq >= 1),
  event_id text NOT NULL,
  event_kind text NOT NULL,
  title text NOT NULL,
  summary text NOT NULL,
  body text NOT NULL,
  source_key text NOT NULL,
  occurred_at bigint NOT NULL,
  superseded boolean NOT NULL DEFAULT false,
  PRIMARY KEY (wid, batch_id, seq),
  UNIQUE (wid, source_key),
  FOREIGN KEY (wid, batch_id) REFERENCES app.auto_event_batches(wid, id) ON DELETE CASCADE
);

SELECT control.protect('app.auto_event_batches'), control.guard('app.auto_event_batches');
SELECT control.protect('app.auto_event_items'), control.guard('app.auto_event_items');
SELECT control.register_bot_table(
  'app.auto_event_batches',
  '清理',
  '自动事件聚合批次，随助手停用/清理取消并清除'
);

DO $$
DECLARE p record;
BEGIN
  FOR p IN
    SELECT DISTINCT r.rolname, a.purpose FROM (
      SELECT login, role_oid, purpose FROM control.principal
      UNION ALL
      SELECT login, role_oid, purpose FROM control.shared_principal
    ) a JOIN pg_catalog.pg_roles r ON r.oid = a.role_oid AND r.rolname = a.login
    WHERE a.purpose IN ('runtime', 'shadow', 'import')
      AND has_table_privilege(r.oid, 'app.personal_connector_monitors', 'SELECT')
  LOOP
    EXECUTE format('GRANT SELECT ON app.auto_event_batches, app.auto_event_items TO %I', p.rolname);
    IF p.purpose IN ('runtime', 'import') THEN
      EXECUTE format(
        'GRANT INSERT, UPDATE, DELETE ON app.auto_event_batches, app.auto_event_items TO %I',
        p.rolname
      );
    END IF;
  END LOOP;
  IF EXISTS (SELECT FROM pg_catalog.pg_roles WHERE rolname = 'nex_controller') THEN
    GRANT SELECT, MAINTAIN ON app.auto_event_batches, app.auto_event_items TO nex_controller;
  END IF;
  IF EXISTS (SELECT FROM pg_catalog.pg_roles WHERE rolname = 'nex_return_reader') THEN
    GRANT SELECT ON app.auto_event_batches, app.auto_event_items TO nex_return_reader;
  END IF;
END $$;

SELECT control.attach_bot_scope();

-- ============================================================================
-- 3. Metadata-only staged latency observability (no per-token DB writes)
-- ============================================================================

ALTER TABLE app.model_invocations
  ADD COLUMN IF NOT EXISTS first_valid_text_ms bigint,
  ADD COLUMN IF NOT EXISTS context_prep_ms bigint;

ALTER TABLE app.task_runs
  ADD COLUMN IF NOT EXISTS queue_ms bigint,
  ADD COLUMN IF NOT EXISTS recall_ms bigint,
  ADD COLUMN IF NOT EXISTS context_ms bigint,
  ADD COLUMN IF NOT EXISTS first_answer_call_ms bigint,
  ADD COLUMN IF NOT EXISTS model_first_text_ms bigint,
  ADD COLUMN IF NOT EXISTS client_first_visible_ms bigint,
  ADD COLUMN IF NOT EXISTS client_platform text
    CHECK (client_platform IS NULL OR client_platform IN ('web', 'windows', 'android', 'macos', 'ios')),
  ADD COLUMN IF NOT EXISTS total_ms bigint;

CREATE INDEX IF NOT EXISTS task_runs_latency_window
  ON app.task_runs(wid, started_at DESC)
  WHERE first_answer_call_ms IS NOT NULL
     OR total_ms IS NOT NULL
     OR client_first_visible_ms IS NOT NULL;

-- Lightweight indexes for cache-aware compaction activation (recent same-session/model answer hits).
CREATE INDEX IF NOT EXISTS model_invocations_answer_cache_lookup
  ON app.model_invocations(wid, run_id, finished_at DESC)
  WHERE purpose = 'answer' AND status = 'succeeded' AND usage_known = 1;

CREATE INDEX IF NOT EXISTS task_runs_conv_model_recent
  ON app.task_runs(wid, conversation_id, started_at DESC);
