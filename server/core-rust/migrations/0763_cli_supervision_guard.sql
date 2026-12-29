-- The caller holds the workflow lock, then locks the session, attention and
-- action in that order. A receipt and its legacy sent marker are indivisible.
CREATE INDEX cli_action_chain ON app.cli_agent_supervision_actions(wid,session_key,created_at DESC,legacy_seq DESC)
 WHERE status IN ('sent','recovered');

CREATE OR REPLACE FUNCTION app.cli_check_supervision() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
  target app.cli_agent_supervision_actions%ROWTYPE;
  sess app.cli_agent_sessions%ROWTYPE;
  attention app.cli_session_attention%ROWTYPE;
  path text;
  policy jsonb;
BEGIN
  SELECT s.* INTO STRICT sess FROM app.cli_agent_ops o JOIN app.cli_agent_sessions s
    ON s.wid=o.wid AND s.key=o.session_key
    WHERE o.wid=NEW.wid AND o.id=NEW.op_id AND o.op='send' FOR UPDATE OF s;
  SELECT * INTO STRICT attention FROM app.cli_session_attention
    WHERE wid=NEW.wid AND session_key=sess.key FOR UPDATE;
  SELECT * INTO STRICT target FROM app.cli_agent_supervision_actions
    WHERE wid=NEW.wid AND session_key=sess.key AND id=substring(NEW.source_key FROM 13)
    AND status='pending' FOR UPDATE;
  path := replace(sess.cwd,chr(92),'/');
  IF substr(path,2,1)=':' OR left(path,2)='//' THEN path:=lower(path); END IF;
  path:=coalesce(nullif(rtrim(path,'/'),''),'/');
  policy := '{"transientRetry":true}'::jsonb
    || coalesce((SELECT settings_json::jsonb->'settings' FROM app.cli_agent_supervision WHERE wid=NEW.wid AND scope='*'),'{}')
    || coalesce((SELECT settings_json::jsonb->'settings' FROM app.cli_agent_supervision WHERE wid=NEW.wid AND scope=path),'{}');
  IF attention.turn_device_ended_at IS DISTINCT FROM target.ended_at
    OR (target.kind IN ('retry','usage_limit') AND (attention.turn_reason IS DISTINCT FROM 'error'
        OR nullif(btrim(attention.turn_error),'') IS NULL OR target.attempt>3))
    OR sess.state IS DISTINCT FROM 'idle' OR coalesce(sess.live_in,'') IN ('terminal','desktop')
    OR EXISTS(SELECT FROM app.cli_agent_requests WHERE wid=NEW.wid AND session_key=sess.key AND status='pending')
    OR EXISTS(SELECT FROM app.cli_agent_supervision WHERE wid=NEW.wid AND scope='__pause__' AND (settings_json::jsonb->>'paused')::boolean)
    OR EXISTS(SELECT FROM app.cli_agent_queue_state WHERE wid=NEW.wid AND session_key=sess.key AND paused=1)
    OR EXISTS(SELECT FROM app.cli_agent_workbench w JOIN app.cli_agent_outbox q ON q.wid=w.wid AND q.workbench_id=w.id
        WHERE w.wid=NEW.wid AND w.session_key=sess.key AND q.status IN ('pending','claimed','uncertain'))
    OR EXISTS(SELECT FROM app.cli_agent_workbench WHERE wid=NEW.wid AND session_key=sess.key
        AND (archived=1 OR deleted_at IS NOT NULL OR pending_handoff_json IS NOT NULL))
    OR NOT (CASE WHEN target.kind='retry' THEN policy @> '{"transientRetry":true}'
        WHEN target.kind='usage_limit' THEN policy @> '{"usageLimit":true}'
        WHEN target.reason LIKE 'triage:%' THEN policy @> '{"triage":true,"wake":true}'
        ELSE policy @> '{"wakeup":true}' END)
    THEN RAISE EXCEPTION 'inactive supervisor action'; END IF;
  UPDATE app.cli_agent_supervision_actions SET status='sent',finished_at=(extract(epoch from clock_timestamp())*1000)::bigint
    WHERE wid=NEW.wid AND id=target.id;
  RETURN NEW;
END $$;
