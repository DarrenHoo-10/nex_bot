-- Pending rows exist only for post-cutover turns. Seen operations consume
-- them independently of the desktop attention counter.
CREATE TABLE app.cli_mobile_pending (
 wid uuid NOT NULL REFERENCES control.workspace,
 session_key text NOT NULL,
 ended_at bigint NOT NULL,
 due_at bigint NOT NULL,
 desktop_seen boolean NOT NULL DEFAULT false,
 PRIMARY KEY(wid,session_key),
 FOREIGN KEY(wid,session_key) REFERENCES app.cli_agent_sessions(wid,key) ON DELETE CASCADE
);
SELECT control.protect('app.cli_mobile_pending'),control.guard('app.cli_mobile_pending');
CREATE TRIGGER cli_state AFTER INSERT OR UPDATE OR DELETE ON app.cli_mobile_pending
 FOR EACH ROW EXECUTE FUNCTION app.state_event();
CREATE INDEX cli_mobile_due ON app.cli_mobile_pending(wid,due_at,session_key);
CREATE INDEX cli_attention_recent ON app.cli_session_attention(wid,phase_since DESC,session_key)
 WHERE phase IS NOT NULL;
CREATE INDEX cli_pending_on_session ON app.cli_agent_supervision_actions(wid,session_key)
 WHERE status='pending';

-- This is the last gate before persisting any automatic device effect. An
-- intent with a changed turn or cancelled action must roll back with its op.
CREATE FUNCTION app.cli_check_supervision() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
  target app.cli_agent_supervision_actions%ROWTYPE;
BEGIN
  SELECT * INTO target FROM app.cli_agent_supervision_actions
    WHERE wid=NEW.wid AND id=substring(NEW.source_key FROM 13) AND status='pending'
    FOR UPDATE;
  IF NOT FOUND OR NOT EXISTS(
    SELECT FROM app.cli_session_attention a
    JOIN app.cli_agent_sessions s ON s.wid=a.wid AND s.key=a.session_key
    JOIN app.cli_agent_ops o ON o.wid=a.wid AND o.session_key=a.session_key
    WHERE a.wid=NEW.wid AND a.session_key=target.session_key AND a.turn_device_ended_at=target.ended_at
      AND o.id=NEW.op_id AND o.op='send' AND s.state='idle'
      AND coalesce(s.live_in,'') NOT IN ('terminal','desktop')
      AND NOT EXISTS(SELECT FROM app.cli_agent_requests r WHERE r.wid=a.wid AND r.session_key=a.session_key AND r.status='pending')
      AND NOT EXISTS(SELECT FROM app.cli_agent_supervision p WHERE p.wid=a.wid AND p.scope='__pause__' AND (p.settings_json::jsonb->>'paused')::boolean)
    FOR UPDATE OF a,s
  ) THEN RAISE EXCEPTION 'inactive supervisor action'; END IF;
  RETURN NEW;
END $$;

CREATE TRIGGER cli_guard_automatic_send BEFORE INSERT ON app.cli_op_receipts
 FOR EACH ROW WHEN (NEW.source_key LIKE 'supervision:%') EXECUTE FUNCTION app.cli_check_supervision();
-- A delayed device reply may arrive after the bounded reconciliation loop.
-- Re-open receipt lookup only, never enqueue another send.
CREATE FUNCTION app.cli_late_supervision_receipt() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 UPDATE app.cli_tasks SET due_at=0 WHERE wid=NEW.wid AND kind='supervision'
   AND source_key=substring(NEW.source_key FROM 13) AND state='unknown';
 RETURN NEW;
END $$;
CREATE TRIGGER cli_reconcile_supervision AFTER UPDATE OF reply ON app.cli_op_receipts
 FOR EACH ROW WHEN (NEW.source_key LIKE 'supervision:%' AND NEW.reply IS NOT NULL)
 EXECUTE FUNCTION app.cli_late_supervision_receipt();
CREATE INDEX cli_mobile_retire ON app.cli_mobile_pending(wid) WHERE desktop_seen;
