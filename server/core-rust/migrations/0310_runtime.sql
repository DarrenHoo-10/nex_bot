CREATE TABLE app.artifacts (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  workspace_id text NOT NULL,
  owner_user_id text NOT NULL,
  task_id text,
  storage_key text NOT NULL,
  content_hash text NOT NULL CHECK (length(content_hash) = 64),
  bytes bigint NOT NULL CHECK (bytes >= 0),
  media_type text NOT NULL,
  provenance_json text NOT NULL CHECK (provenance_json IS JSON),
  created_at bigint NOT NULL,
  deleted_at bigint,
  PRIMARY KEY(wid, id),
  UNIQUE(wid, storage_key),
  UNIQUE (wid, id, workspace_id, owner_user_id)
);
SELECT control.protect('app.artifacts'), control.guard('app.artifacts');

CREATE TABLE app.audit_records (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  workspace_id text NOT NULL,
  actor_user_id text,
  action text NOT NULL,
  entity_type text NOT NULL,
  entity_id text NOT NULL,
  details_json text NOT NULL CHECK (details_json IS JSON),
  created_at bigint NOT NULL,
  legacy_seq bigint NOT NULL,
  PRIMARY KEY(wid, id)
);
SELECT control.protect('app.audit_records'), control.guard('app.audit_records');
ALTER TABLE app.audit_records ADD CONSTRAINT audit_records_legacy UNIQUE(wid,legacy_seq);
SELECT control.attach_legacy_seq('app.audit_records','legacy_seq');

CREATE TABLE app.call_reconciliations (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  tool_call_id text NOT NULL,
  workspace_id text NOT NULL,
  owner_user_id text NOT NULL,
  argument_hash text NOT NULL CHECK (length(argument_hash) = 64),
  decision_key text NOT NULL,
  expected_call_version bigint NOT NULL CHECK (expected_call_version > 0),
  source text NOT NULL CHECK (source IN ('device_result','tool_receipt','owner_attestation')),
  outcome text NOT NULL CHECK (outcome IN ('confirmed_succeeded','confirmed_failed','confirmed_not_executed','confirmed_stopped','inconclusive')),
  evidence_json text NOT NULL CHECK (evidence_json IS JSON),
  evidence_artifact_id text,
  reviewed_by_session_id text,
  created_at bigint NOT NULL,
  PRIMARY KEY(wid, id),
  UNIQUE (wid, tool_call_id, decision_key),
  CHECK (source != 'owner_attestation' OR reviewed_by_session_id IS NOT NULL)
);
SELECT control.protect('app.call_reconciliations'), control.guard('app.call_reconciliations');

CREATE TABLE app.command_receipts (
  wid uuid NOT NULL REFERENCES control.workspace,
  workspace_id text NOT NULL,
  actor_user_id text NOT NULL,
  command_type text NOT NULL,
  idempotency_key text NOT NULL,
  request_hash text NOT NULL CHECK (length(request_hash) = 64),
  result_json text NOT NULL CHECK (result_json IS JSON),
  created_at bigint NOT NULL,
  PRIMARY KEY(wid, workspace_id, actor_user_id, command_type, idempotency_key)
);
SELECT control.protect('app.command_receipts'), control.guard('app.command_receipts');

CREATE TABLE app.compaction_failures (
  wid uuid NOT NULL REFERENCES control.workspace,
  runtime_id text NOT NULL,
  target text NOT NULL,
  attempts bigint NOT NULL,
  next_at bigint NOT NULL,
  last_error text NOT NULL,
  updated_at bigint NOT NULL,
  PRIMARY KEY(wid, runtime_id, target)
);
SELECT control.protect('app.compaction_failures'), control.guard('app.compaction_failures');

CREATE TABLE app.maintenance_runs (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  conversation_id text NOT NULL,
  bot_id text NOT NULL,
  runtime_session_id text NOT NULL,
  model_id text NOT NULL,
  reason text NOT NULL CHECK(reason IN ('digest','budget')),
  status text NOT NULL CHECK(status IN ('active','ended','failed','interrupted')),
  estimate bigint NOT NULL,
  error text,
  started_at bigint NOT NULL,
  ended_at bigint,
  legacy_seq bigint NOT NULL,
  PRIMARY KEY(wid, id),
  CHECK((status='active')=(ended_at IS NULL))
);
SELECT control.protect('app.maintenance_runs'), control.guard('app.maintenance_runs');
SELECT control.register_bot_table('app.maintenance_runs','保留','D08 终止维护后保留运行审计和模型用量关联，供历史核对。');
ALTER TABLE app.maintenance_runs ADD CONSTRAINT maintenance_runs_legacy UNIQUE(wid,legacy_seq);
SELECT control.attach_legacy_seq('app.maintenance_runs','legacy_seq');
SELECT control.register_bot_table('app.maintenance_runs','保留','D08 终止或核对后只留审计和去重标识，敏感正文清除');

CREATE TABLE app.outbox_events (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  workspace_id text NOT NULL,
  event_type text NOT NULL,
  aggregate_id text NOT NULL,
  aggregate_version bigint NOT NULL CHECK (aggregate_version > 0),
  payload_json text NOT NULL CHECK (payload_json IS JSON),
  status text NOT NULL CHECK (status IN ('pending','processing','delivered','failed')),
  attempts bigint NOT NULL DEFAULT 0 CHECK (attempts >= 0),
  available_at bigint NOT NULL,
  claim_expires_at bigint,
  created_at bigint NOT NULL,
  delivered_at bigint,
  PRIMARY KEY(wid, id),
  CHECK (status != 'processing' OR claim_expires_at IS NOT NULL),
  CHECK ((status = 'delivered') = (delivered_at IS NOT NULL))
);
SELECT control.protect('app.outbox_events'), control.guard('app.outbox_events');

CREATE TABLE app.runtime_deliveries (
  wid uuid NOT NULL REFERENCES control.workspace,
  runtime_session_id text NOT NULL,
  tool_call_id text NOT NULL,
  workspace_id text NOT NULL,
  owner_user_id text NOT NULL,
  conversation_id text NOT NULL,
  result_hash text NOT NULL CHECK (length(result_hash) = 64),
  status text NOT NULL CHECK (status IN ('pending','applied','blocked')),
  runtime_entry_id text,
  created_at bigint NOT NULL,
  applied_at bigint,
  PRIMARY KEY(wid, runtime_session_id, tool_call_id),
  CHECK ((status = 'applied') = (applied_at IS NOT NULL)),
  CHECK (status != 'applied' OR runtime_entry_id IS NOT NULL)
);
SELECT control.protect('app.runtime_deliveries'), control.guard('app.runtime_deliveries');


CREATE INDEX audit_lookup ON app.audit_records(wid,entity_type,entity_id,created_at,legacy_seq);
CREATE INDEX maintenance_history ON app.maintenance_runs(wid,conversation_id,started_at DESC,legacy_seq DESC);
CREATE INDEX call_expiry ON app.tool_calls(wid,retention_stage,created_at);
CREATE UNIQUE INDEX one_live_run ON app.task_runs(wid,task_id) WHERE ended_at IS NULL;
CREATE UNIQUE INDEX one_live_maintenance ON app.maintenance_runs(wid,conversation_id) WHERE status='active';
CREATE INDEX current_tools ON app.tool_calls(wid,run_id,status);
CREATE TRIGGER immutable_audit BEFORE UPDATE OR DELETE ON app.audit_records FOR EACH ROW EXECUTE FUNCTION app.immutable();
CREATE TRIGGER immutable_reconciliation BEFORE UPDATE OR DELETE ON app.call_reconciliations FOR EACH ROW EXECUTE FUNCTION app.immutable();
CREATE TRIGGER immutable_tool BEFORE UPDATE ON app.tool_calls FOR EACH ROW
 WHEN ((NEW.id,NEW.task_id,NEW.run_id,NEW.runtime_session_id,NEW.bot_id,NEW.assistant_entry_id,NEW.provider_tool_call_id,
   NEW.argument_hash,NEW.digest_version,NEW.target_id,NEW.target_kind,NEW.tool_name,NEW.tool_version)
   IS DISTINCT FROM (OLD.id,OLD.task_id,OLD.run_id,OLD.runtime_session_id,OLD.bot_id,OLD.assistant_entry_id,
   OLD.provider_tool_call_id,OLD.argument_hash,OLD.digest_version,OLD.target_id,OLD.target_kind,OLD.tool_name,OLD.tool_version)
   OR ((NEW.arguments_json,NEW.canonical_envelope) IS DISTINCT FROM (OLD.arguments_json,OLD.canonical_envelope)
      AND NOT (NEW.retention_stage>=1 AND NEW.arguments_json='{}' AND NEW.canonical_envelope='{}')))
 EXECUTE FUNCTION app.immutable();

-- The durable turn generation fences both pre-launch and running callbacks.
CREATE TABLE app.run_lease (
 wid uuid,conversation_id text,run_id text NOT NULL,generation bigint NOT NULL,
 task_id text,runtime_id text NOT NULL,owner_epoch bigint NOT NULL,checkpoint_id text NOT NULL,
 through bigint NOT NULL,deadline_ms bigint NOT NULL,created_ms bigint NOT NULL,
 PRIMARY KEY(wid,conversation_id),UNIQUE(wid,run_id),
 FOREIGN KEY(wid,conversation_id) REFERENCES app.conversations(wid,id),
 FOREIGN KEY(wid,task_id,conversation_id) REFERENCES app.tasks(wid,id,conversation_id)
);
CREATE TABLE app.runtime_maintenance_due (
 wid uuid,conversation_id text,due_ms bigint NOT NULL,reason text NOT NULL CHECK(reason IN ('budget','digest')),
 estimate bigint NOT NULL, generation bigint NOT NULL DEFAULT 0,
 PRIMARY KEY(wid,conversation_id),FOREIGN KEY(wid,conversation_id) REFERENCES app.conversations(wid,id)
);
CREATE INDEX due_maintenance ON app.runtime_maintenance_due(wid,due_ms);

CREATE TABLE app.runtime_proposal(
 wid uuid,call_id text,conversation_id text NOT NULL,event_id text NOT NULL,task_id text NOT NULL,
 provider_id text NOT NULL, unique(wid,conversation_id,event_id,provider_id),
 PRIMARY KEY(wid,call_id), FOREIGN KEY(wid,conversation_id,event_id) REFERENCES app.session_event(wid,conversation_id,event_id),
 FOREIGN KEY(wid,task_id) REFERENCES app.tasks(wid,id)
);
CREATE INDEX task_proposals ON app.runtime_proposal(wid,task_id);
CREATE TABLE app.runtime_handover_proof (
 wid uuid,conversation_id text,history_through bigint NOT NULL,privacy_epoch bigint NOT NULL,branch_head text NOT NULL CHECK(branch_head<>''),
 PRIMARY KEY(wid,conversation_id), FOREIGN KEY(wid,conversation_id) REFERENCES app.conversation_handovers(wid,conversation_id) ON DELETE CASCADE
);
-- A failing job must not starve later rows sharing the same due queue.
-- Keep only the item key, a fixed category and the next eligible instant.
CREATE TABLE app.runtime_batch_retry (
 wid uuid NOT NULL REFERENCES control.workspace,kind text NOT NULL,item text NOT NULL,
 reason text NOT NULL,attempts integer NOT NULL,next_ms bigint NOT NULL,
 PRIMARY KEY(wid,kind,item)
);
SELECT control.protect('app.runtime_batch_retry'),control.guard('app.runtime_batch_retry');
CREATE INDEX runtime_cancelling ON app.tasks(wid,created_at,legacy_seq) WHERE status='cancelling' AND ended_at IS NULL;
CREATE TABLE app.runtime_receipt (
 wid uuid,run_id text,request_id text,through bigint NOT NULL,digest text NOT NULL,kind text NOT NULL,
 PRIMARY KEY(wid,run_id,request_id)
);
-- Maintenance has no task. Keep its per-invocation usage in the same ledger.
ALTER TABLE app.model_invocations DROP CONSTRAINT model_invocations_wid_run_id_fkey;
ALTER TABLE app.model_invocations ADD COLUMN reserved_tokens bigint NOT NULL DEFAULT 0;
ALTER TABLE app.tool_calls ADD COLUMN effect_key text, ADD COLUMN media jsonb NOT NULL DEFAULT '[]',
 ADD COLUMN delivery_run text, ADD COLUMN interrupted boolean NOT NULL DEFAULT false;
CREATE UNIQUE INDEX tool_effect ON app.tool_calls(wid,effect_key) WHERE effect_key IS NOT NULL;
DO $$
DECLARE t regclass;
BEGIN
 FOREACH t IN ARRAY ARRAY['app.run_lease','app.runtime_maintenance_due','app.runtime_proposal','app.runtime_handover_proof','app.runtime_receipt']::regclass[]
 LOOP PERFORM control.protect(t); PERFORM control.guard(t); END LOOP;
END $$;
-- Cross-domain references for final integration: command_receipts.actor_user_id
-- and audited actor -> D02. External device receipt identity -> D04.

-- A user input supersedes a background attempt before any new permit or
-- checkpoint can be issued, including while the old runner is still draining.
CREATE FUNCTION app.interrupt_chat_maintenance() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF app.importing(NEW.wid) THEN RETURN NEW; END IF;
 UPDATE app.maintenance_runs SET status='interrupted',ended_at=NEW.created_at
   WHERE conversation_id=NEW.conversation_id AND status='active';
 DELETE FROM app.run_lease WHERE conversation_id=NEW.conversation_id AND task_id IS NULL;
 DELETE FROM app.runtime_maintenance_due WHERE conversation_id=NEW.conversation_id;
 RETURN NEW;
END $$;
CREATE TRIGGER stop_maintenance AFTER INSERT ON app.conversation_inputs FOR EACH ROW EXECUTE FUNCTION app.interrupt_chat_maintenance();
CREATE FUNCTION app.chat_cancel_audit() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NOT app.importing(NEW.wid) THEN
   INSERT INTO app.audit_records(wid,id,workspace_id,actor_user_id,action,entity_type,entity_id,details_json,created_at)
      VALUES(NEW.wid,gen_random_uuid()::text,NEW.workspace_id,NEW.owner_user_id,'task.cancel','task',NEW.id,'{"kind":"user"}',
       floor(extract(epoch FROM clock_timestamp())*1000)::bigint);
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER chat_cancel_audit AFTER UPDATE OF status ON app.tasks FOR EACH ROW
 WHEN(NEW.status='cancelling' AND OLD.status<>'cancelling') EXECUTE FUNCTION app.chat_cancel_audit();
CREATE INDEX run_lookup ON app.task_runs(wid,run_no,task_id);
CREATE INDEX retention_requests ON app.pending_tool(wid,call_id);
CREATE INDEX task_open_delivery ON app.tasks(wid,status,created_at,legacy_seq) WHERE ended_at IS NULL;
CREATE INDEX runtime_source_input ON app.conversation_inputs(wid,bot_id,client_message_id);
CREATE INDEX runtime_history_task ON app.transcript(wid,task_id,created_at,legacy_seq);
CREATE INDEX runtime_job_parent ON app.a2a_messages(wid,child_task_id);

CREATE INDEX runtime_deadline ON app.run_lease(wid,owner_epoch,deadline_ms);
-- Cancellation/forgetting closes the outbox in the same transaction. A
-- dispatch already marked sending can only be reconciled with evidence.
CREATE FUNCTION app.runtime_stop_effect() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NEW.effect_key IS NOT NULL AND NOT app.importing(NEW.wid) THEN
   UPDATE app.outbox SET state=CASE WHEN state='sending' THEN 'unknown' ELSE 'cancelled' END, claim_until=NULL
     WHERE wid=NEW.wid AND effect_key=NEW.effect_key AND state IN ('ready','claimed','sending');
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER runtime_stop_effect AFTER UPDATE OF status,retention_stage ON app.tool_calls FOR EACH ROW
 WHEN (NEW.status IN ('unknown','cancelled') OR NEW.retention_stage>0) EXECUTE FUNCTION app.runtime_stop_effect();
-- Precomputed at append/import so idle-work discovery never decodes history.
ALTER TABLE app.session_event ADD COLUMN work_tokens bigint NOT NULL DEFAULT 0 CHECK(work_tokens>=0);
CREATE INDEX runtime_cost ON app.session_event(wid,conversation_id,seq) INCLUDE(kind,work_tokens);
CREATE INDEX runtime_last_end ON app.tasks(wid,conversation_id,created_at DESC,legacy_seq DESC) INCLUDE(ended_at);

-- The supervisor needs the complete parent chain and every withdrawal.
-- Store the fields needed to prove the cut separately so cold reads never
-- fetch covered message bodies, media references or tool arguments.
CREATE FUNCTION app.session_metadata(kind text, body jsonb)
RETURNS jsonb LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE AS $$
 SELECT CASE kind
   WHEN 'assistant' THEN jsonb_build_object('content',coalesce((
       SELECT jsonb_agg(CASE WHEN part->>'type'='tool_request'
         THEN part || '{"arguments":{}}'::jsonb ELSE '{"type":"text","text":""}'::jsonb END ORDER BY n)
       FROM jsonb_array_elements(body->'content') WITH ORDINALITY t(part,n)
     ),'[]'::jsonb))
   WHEN 'tool_request' THEN body || '{"arguments":{}}'::jsonb
   WHEN 'tool_result' THEN body || '{"result":null,"media":[]}'::jsonb
   WHEN 'handover' THEN body || '{"summary":""}'::jsonb
   WHEN 'branch' THEN body
   WHEN 'redaction' THEN body
   WHEN 'session_start' THEN body
   ELSE body || '{"content":[]}'::jsonb END
$$;
ALTER TABLE app.session_event ADD COLUMN metadata jsonb
 GENERATED ALWAYS AS (app.session_metadata(kind,payload)) STORED;
CREATE INDEX runtime_parent ON app.session_event(wid,conversation_id,parent_id);
