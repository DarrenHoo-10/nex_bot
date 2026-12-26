-- /api/state exposes just cliAgents.{running,waiting,paused,needsYou}.
-- Protocol history, receipts and task leases have their own push channels.
DO $$
DECLARE item record;
BEGIN
 FOR item IN SELECT c.oid::regclass AS relation
 FROM pg_trigger t JOIN pg_class c ON c.oid=t.tgrelid
 WHERE c.relnamespace='app'::regnamespace AND t.tgname='cli_state'
 AND left(c.relname,4)='cli_' AND t.tgfoid='app.state_event()'::regprocedure LOOP
   EXECUTE format('DROP TRIGGER cli_state ON %s',item.relation);
 END LOOP;
END $$;

CREATE TABLE app.cli_overview (
 wid uuid PRIMARY KEY REFERENCES control.workspace,
 payload jsonb NOT NULL
);
SELECT control.protect('app.cli_overview'),control.guard('app.cli_overview');
CREATE TRIGGER cli_overview_insert AFTER INSERT ON app.cli_overview
 REFERENCING NEW TABLE AS changed FOR EACH STATEMENT EXECUTE FUNCTION app.state_event();
CREATE TRIGGER cli_overview_update AFTER UPDATE ON app.cli_overview
 REFERENCING NEW TABLE AS changed FOR EACH STATEMENT EXECUTE FUNCTION app.state_event();

CREATE INDEX cli_ready_device ON app.cli_agent_workbench(wid,device_id,id)
 WHERE deleted_at IS NULL AND archived=0;
CREATE INDEX cli_board_recent ON app.cli_agent_workbench(wid,updated_at DESC,legacy_seq DESC)
 WHERE deleted_at IS NULL;
CREATE INDEX cli_pastes_recent ON app.cli_agent_pastes(wid,session_key,sent_at DESC,legacy_seq DESC);
CREATE INDEX cli_attention_recent ON app.cli_session_attention(wid,phase_since DESC,session_key) WHERE phase IS NOT NULL;
CREATE INDEX cli_overview_active ON app.cli_agent_sessions(wid,device_id,key) WHERE hidden=0 AND state IN ('running','waiting');
CREATE INDEX cli_open_requests ON app.cli_agent_requests(wid,expires_at,session_key) WHERE status='pending';
CREATE INDEX cli_session_queue ON app.cli_agent_queue_state(wid,session_key);
CREATE INDEX cli_op_inflight ON app.cli_agent_ops(wid,session_key,op) WHERE status='sent';

-- Keep withdrawn rows for request replay without occupying a live client id.
DO $$
DECLARE cname name;
BEGIN
 SELECT conname INTO STRICT cname FROM pg_constraint
 WHERE conrelid='app.cli_agent_outbox'::regclass AND contype='u'
 AND pg_get_constraintdef(oid)='UNIQUE (wid, workbench_id, client_message_id)';
 EXECUTE format('ALTER TABLE app.cli_agent_outbox DROP CONSTRAINT %I',cname);
END $$;
CREATE UNIQUE INDEX cli_active_client ON app.cli_agent_outbox(wid,workbench_id,client_message_id)
 WHERE status<>'withdrawn';
