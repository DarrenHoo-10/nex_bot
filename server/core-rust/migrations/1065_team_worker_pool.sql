-- A pool identity belongs to exactly one native thread and lead. Historical
-- assignments retain their original run, worker ID and session key.
ALTER TABLE app.cli_team_workers
  ADD COLUMN pool_worker_id text,
  ADD COLUMN reuse_mode text CHECK (reuse_mode IN ('resume','handoff','fresh')),
  ADD COLUMN source_worker_id text,
  ADD COLUMN binding_id text,
  ADD COLUMN parked boolean NOT NULL DEFAULT false,
  ADD COLUMN area text,
  ADD FOREIGN KEY (wid,source_worker_id) REFERENCES app.cli_team_workers(wid,id)
    DEFERRABLE INITIALLY DEFERRED;

CREATE TABLE app.cli_team_worker_pool (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  lead_key text NOT NULL CHECK (lead_key <> ''),
  source_worker_id text NOT NULL,
  session_key text NOT NULL CHECK (session_key <> '' AND session_key <> lead_key),
  checkpoint_at bigint NOT NULL CHECK (checkpoint_at > 0),
  privacy_epoch bigint NOT NULL CHECK (privacy_epoch >= 0),
  state text NOT NULL CHECK (state IN ('available','reserved','bound','disabled')),
  reserved_worker_id text,
  -- A successful report can win the race with the final idle delta. Keep
  -- this binding fenced until the same assignment and report are confirmed.
  pending_assignment_id text,
  pending_fingerprint text,
  -- Removal is independent of an in-flight launch. Its receipt still owns
  -- the reservation, but must never make this thread available again.
  removed boolean NOT NULL DEFAULT false,
  updated_at bigint NOT NULL,
  expires_at bigint NOT NULL,
  CHECK ((state IN ('reserved','bound')) = (reserved_worker_id IS NOT NULL)),
  CHECK ((pending_assignment_id IS NULL) = (pending_fingerprint IS NULL)),
  CHECK (pending_assignment_id IS NULL OR (state='bound' AND reserved_worker_id=source_worker_id)),
  CHECK (state <> 'available' OR NOT removed),
  PRIMARY KEY (wid,id),
  UNIQUE (wid,session_key),
  FOREIGN KEY (wid,source_worker_id) REFERENCES app.cli_team_workers(wid,id) ON DELETE CASCADE,
  FOREIGN KEY (wid,reserved_worker_id) REFERENCES app.cli_team_workers(wid,id)
    DEFERRABLE INITIALLY DEFERRED
);
CREATE INDEX team_pool_lead ON app.cli_team_worker_pool(wid,lead_key,state,expires_at DESC,id)
  WHERE state <> 'disabled';
CREATE UNIQUE INDEX team_pool_reservation ON app.cli_team_worker_pool(wid,reserved_worker_id)
  WHERE reserved_worker_id IS NOT NULL;
CREATE INDEX team_pool_source ON app.cli_team_worker_pool(wid,source_worker_id);
SELECT control.protect('app.cli_team_worker_pool'), control.guard('app.cli_team_worker_pool');
CREATE TRIGGER teams_state AFTER INSERT OR UPDATE OR DELETE ON app.cli_team_worker_pool
  FOR EACH ROW EXECUTE FUNCTION app.state_event();

-- A late launch receipt cannot undo a removal, even when the device proves
-- the launch never ran. Keep disabled rows as session tombstones.
CREATE FUNCTION app.team_pool_transition() RETURNS trigger LANGUAGE plpgsql
SET search_path=pg_catalog AS $$
BEGIN
  IF OLD.state='disabled' THEN RETURN NULL; END IF;
  NEW.removed := OLD.removed OR NEW.removed;
  IF NEW.removed AND NEW.state='available' THEN NEW.state := 'disabled'; END IF;
  IF NEW.state='disabled' THEN
    NEW.reserved_worker_id := NULL;
    NEW.pending_assignment_id := NULL;
    NEW.pending_fingerprint := NULL;
  END IF;
  RETURN NEW;
END $$;
REVOKE EXECUTE ON FUNCTION app.team_pool_transition() FROM PUBLIC;
CREATE TRIGGER team_pool_transition BEFORE UPDATE ON app.cli_team_worker_pool
  FOR EACH ROW EXECUTE FUNCTION app.team_pool_transition();

-- Recheck both sides of the relationship, including the keys of former
-- workbench segments. A missing session is never proof of an idle thread.
CREATE VIEW app.cli_team_pool_sessions WITH (security_invoker=true) AS
SELECT s.wid,s.key,s.device_id,s.engine,s.state,s.last_activity_at,s.cwd,s.account_id,
  s.updated_at,s.conversation_generation
FROM app.cli_agent_sessions s
WHERE s.wid=app.current_wid() AND s.hidden=0 AND s.native_id<>''
  AND s.engine IN ('codex','claude','agy','pi','zcode') AND s.native_id NOT LIKE 'pending-%'
  AND s.key=s.device_id||':'||s.engine||':'||s.native_id
  AND NOT EXISTS (SELECT FROM app.cli_agent_workbench b
    WHERE b.wid=s.wid AND (b.session_key=s.key OR EXISTS (
      SELECT FROM app.cli_agent_workbench_segments g
      WHERE (g.wid,g.workbench_id,g.session_key)=(b.wid,b.id,s.key)))
    AND (b.archived<>0 OR b.deleted_at IS NOT NULL OR b.session_key IS DISTINCT FROM s.key
      OR b.pending_handoff_json IS NOT NULL
      OR b.active_account_id IS NOT NULL AND b.active_account_id IS DISTINCT FROM s.account_id
      OR EXISTS (SELECT FROM app.cli_board_changes c WHERE (c.wid,c.workbench_id)=(b.wid,b.id))))
  AND NOT EXISTS (SELECT FROM app.bot_cli_dispatches b WHERE (b.wid,b.session_key)=(s.wid,s.key))
  AND NOT EXISTS (SELECT FROM app.bot_cli_sessions b WHERE (b.wid,b.session_key)=(s.wid,s.key))
  AND NOT EXISTS (SELECT FROM app.group_cli_sessions g WHERE (g.wid,g.session_key)=(s.wid,s.key))
  AND NOT EXISTS (SELECT FROM app.cli_agent_ops o WHERE (o.wid,o.session_key)=(s.wid,s.key)
    AND o.group_id IS NOT NULL);

-- The last assignment is authoritative. Never reach back through a failed
-- follow-up to an earlier successful report. A live worker may be checked
-- here for park, but only finished or parked sources can be selected.
CREATE VIEW app.cli_team_pool_deliveries WITH (security_invoker=true) AS
SELECT w.wid,w.id AS worker_id,w.run_id,r.lead_key,w.session_key,w.engine,w.role,w.area,
  w.pool_worker_id,w.source_worker_id,w.reuse_mode,w.binding_id,w.parked,r.status AS run_status,
  r.finished_at,r.summary,d.id AS assignment_id,d.settled_at AS success_at,d.created_at AS assigned_at,
  d.task_id,t.title AS task_title,s.updated_at AS session_updated_at,s.conversation_generation,
  s.state IN ('idle','stopped') AND NOT EXISTS (
    SELECT FROM app.cli_turn_wait a WHERE (a.wid,a.session_key)=(w.wid,w.session_key)) AS idle,
  t.result,t.launch_json,s.account_id,s.last_activity_at AS checkpoint_at,h.privacy_epoch
FROM app.cli_team_workers w
JOIN app.cli_team_runs r ON (r.wid,r.id)=(w.wid,w.run_id)
JOIN app.cli_team_pool_sessions l ON (l.wid,l.key,l.device_id)=(r.wid,r.lead_key,r.device_id)
JOIN app.cli_team_pool_sessions s ON (s.wid,s.key,s.device_id,s.engine)=(w.wid,w.session_key,w.device_id,w.engine)
JOIN app.sync_head h ON h.wid=w.wid
JOIN LATERAL (
  SELECT a.id,a.task_id,a.status,a.settled_at,a.created_at FROM app.cli_team_dispatches a
  WHERE (a.wid,a.worker_id)=(w.wid,w.id) ORDER BY a.legacy_seq DESC LIMIT 1
) d ON true
JOIN app.cli_team_tasks t ON (t.wid,t.run_id,t.worker_id,t.id)=(w.wid,w.run_id,w.id,d.task_id)
WHERE w.wid=app.current_wid() AND r.status<>'cancelled' AND r.lead_key<>w.session_key
  AND (w.status='active' OR w.parked AND w.status='stopped') AND w.review_replaced_by IS NULL
  AND t.status='succeeded' AND t.result IS NOT NULL AND d.status='reported'
  AND t.updated_at=d.settled_at AND d.settled_at>=d.created_at
  AND s.state IN ('idle','stopped','running') AND s.last_activity_at>0 AND s.cwd=w.cwd
  AND (w.workbench_id IS NULL OR EXISTS (SELECT FROM app.cli_agent_workbench b
    WHERE (b.wid,b.id,b.session_key)=(w.wid,w.workbench_id,w.session_key)))
  AND NOT EXISTS (SELECT FROM app.cli_agent_workbench child
    WHERE (child.wid,child.session_key)=(w.wid,w.session_key) AND child.parent_id IS NOT NULL
      AND NOT EXISTS (SELECT FROM app.cli_agent_workbench parent
        WHERE (parent.wid,parent.id,parent.session_key)=(w.wid,child.parent_id,r.lead_key)))
  AND NOT EXISTS (SELECT FROM app.cli_team_runs other WHERE (other.wid,other.lead_key)=(w.wid,w.session_key))
  AND NOT EXISTS (SELECT FROM app.cli_team_workers other JOIN app.cli_team_runs prev
    ON (prev.wid,prev.id)=(other.wid,other.run_id)
    WHERE (other.wid,other.session_key)=(w.wid,w.session_key) AND other.id<>w.id
    AND (other.legacy_seq>w.legacy_seq OR prev.lead_key<>r.lead_key OR prev.status='cancelled'
      OR prev.status IN ('active','paused') AND NOT other.parked OR w.reuse_mode IS DISTINCT FROM 'resume'))
  AND NOT EXISTS (SELECT FROM app.cli_team_tasks x WHERE (x.wid,x.worker_id)=(w.wid,w.id)
    AND x.status<>'succeeded')
  AND NOT EXISTS (SELECT FROM app.cli_team_dispatches x WHERE (x.wid,x.worker_id)=(w.wid,w.id)
    AND x.status IN ('starting','running','unknown'))
  AND NOT EXISTS (SELECT FROM app.cli_team_reviews g WHERE g.wid=w.wid
    AND w.id IN (g.implementer,g.reviewer) AND (g.phase<>'accepted' OR g.action IS NOT NULL OR g.pending_phase IS NOT NULL))
  AND NOT EXISTS (SELECT FROM app.cli_team_approvals a WHERE (a.wid,a.session_key)=(w.wid,w.session_key)
    AND (a.state<>'closed' OR a.updated_at>d.settled_at))
  AND NOT EXISTS (SELECT FROM app.cli_agent_requests q WHERE (q.wid,q.session_key)=(w.wid,w.session_key)
    AND (q.status='pending' OR q.created_at>d.settled_at))
  AND NOT EXISTS (SELECT FROM app.cli_agent_supervision_actions a
    WHERE (a.wid,a.session_key)=(w.wid,w.session_key) AND a.status IN ('pending','sent'))
  AND NOT EXISTS (SELECT FROM app.cli_team_mail m WHERE (m.wid,m.run_id)=(w.wid,w.run_id)
    AND (m.recipient='worker:'||w.id OR m.sender='worker:'||w.id)
    AND (m.status IN ('pending','queued','held') OR m.hold_reason='uncertain'
      OR m.recipient='worker:'||w.id AND m.created_at>d.settled_at))
  AND NOT EXISTS (SELECT FROM app.cli_team_mail m WHERE (m.wid,m.run_id)=(w.wid,w.run_id)
    AND m.sender='worker:'||w.id AND m.type='question' AND NOT EXISTS (
      SELECT FROM app.cli_team_mail a WHERE (a.wid,a.run_id,a.reply_to)=(m.wid,m.run_id,m.id) AND a.type='answer'))
  AND NOT EXISTS (SELECT FROM app.cli_team_effects e WHERE (e.wid,e.worker_id)=(w.wid,w.id)
    AND e.operation IN ('start','wake-start','send','approve','stop','settle-steer'))
  AND NOT EXISTS (SELECT FROM app.cli_agent_ops o WHERE (o.wid,o.session_key)=(w.wid,w.session_key)
    AND (o.status IN ('sent','unknown') OR o.error_code='unknown'
      OR o.op='stop_session' AND o.status='succeeded' AND o.created_at>=w.created_at
      OR o.status='succeeded' AND o.created_at>d.settled_at
        AND o.op IN ('send','steer','continue','start','answer','interrupt')))
  AND NOT EXISTS (SELECT FROM app.cli_agent_turns a WHERE (a.wid,a.session_key)=(w.wid,w.session_key)
    AND a.started_at>d.settled_at)
  AND NOT EXISTS (SELECT FROM app.cli_session_attention a WHERE (a.wid,a.session_key)=(w.wid,w.session_key)
    AND a.turn_ended_at>=d.settled_at AND a.turn_reason IN ('error','interrupted'))
  AND NOT EXISTS (SELECT FROM app.cli_agent_outbox q WHERE (q.wid,q.session_key)=(w.wid,w.session_key)
    AND (q.status IN ('pending','claimed','uncertain') OR q.created_at>d.settled_at));

-- Selection, launch authorization, park and pre-upgrade history all require
-- a settled session. Only finish and delayed confirmation read deliveries.
CREATE VIEW app.cli_team_pool_sources WITH (security_invoker=true) AS
SELECT * FROM app.cli_team_pool_deliveries WHERE idle;

-- A Codex tail and the idle/session delta can arrive in either order. Only
-- the final marker accepted by the device binding check may advance the
-- saved position. A later poll must not extend the original ten minutes.
-- Keep the exact same predicate for read-only previews and the final CAS.
CREATE VIEW app.cli_team_pool_confirmations WITH (security_invoker=true) AS
SELECT s.*,p.id AS pool_id,p.expires_at,p.pending_fingerprint AS fingerprint,
  p.checkpoint_at AS original_checkpoint_at,p.updated_at+600000 AS deadline,
  s.idle AND s.session_updated_at>p.updated_at AND (
    (s.checkpoint_at=p.checkpoint_at
      AND (s.engine<>'codex' OR e.ended_at IS NULL OR e.ended_at<=p.checkpoint_at)
      AND (s.session_updated_at<=p.updated_at+600000 OR EXISTS (
        SELECT FROM app.cli_session_attention a
        WHERE (a.wid,a.session_key)=(p.wid,p.session_key) AND a.turn_reason='end'
          AND a.turn_ended_at BETWEEN s.success_at AND p.updated_at+600000
          AND a.turn_device_ended_at>=p.checkpoint_at)))
    OR (s.engine='codex' AND s.checkpoint_at>p.checkpoint_at AND e.turn>0
      AND e.ended_at=s.checkpoint_at AND e.ended_at BETWEEN s.success_at AND p.updated_at+600000)
  ) AS confirmed
FROM app.cli_team_worker_pool p
JOIN app.cli_team_pool_deliveries s
  ON (s.wid,s.worker_id,s.lead_key,s.session_key,s.privacy_epoch,s.assignment_id,s.pool_worker_id)
    =(p.wid,p.source_worker_id,p.lead_key,p.session_key,p.privacy_epoch,p.pending_assignment_id,p.id)
LEFT JOIN app.cli_turn_end e ON (e.wid,e.session_key)=(p.wid,p.session_key)
WHERE p.wid=app.current_wid() AND p.state='bound' AND NOT p.removed
  AND p.pending_assignment_id IS NOT NULL AND s.run_status='finished' AND NOT s.parked
  AND s.finished_at=p.updated_at
  AND (s.checkpoint_at=p.checkpoint_at OR s.engine='codex' AND s.checkpoint_at>p.checkpoint_at);

DO $$
DECLARE runtime_role name;
BEGIN
  FOR runtime_role IN
    SELECT p.login FROM control.principal p JOIN pg_roles r
      ON r.oid=p.role_oid AND r.rolname=p.login WHERE p.purpose='runtime'
    UNION
    SELECT p.login FROM control.shared_principal p JOIN pg_roles r
      ON r.oid=p.role_oid AND r.rolname=p.login WHERE p.purpose='runtime'
  LOOP
    EXECUTE format('GRANT SELECT, INSERT, UPDATE, DELETE ON app.cli_team_worker_pool TO %I',runtime_role);
    EXECUTE format('GRANT SELECT ON app.cli_team_pool_sessions, app.cli_team_pool_deliveries,
      app.cli_team_pool_sources, app.cli_team_pool_confirmations TO %I',runtime_role);
  END LOOP;
END $$;
