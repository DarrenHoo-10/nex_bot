-- Tier 1 queue scalability: partial indexes for hot non-terminal queue
-- queries and bounded terminal retention helper with strict runtime-only
-- grants and zero RLS / FK relaxation.

-- 1. Partial indexes for app.cli_team_mail non-terminal delivery hot paths.
CREATE INDEX IF NOT EXISTS cli_team_mail_active_status
  ON app.cli_team_mail(wid, status, created_at)
  WHERE status IN ('pending', 'queued', 'held');

CREATE INDEX IF NOT EXISTS cli_team_mail_active_recipient
  ON app.cli_team_mail(wid, run_id, recipient, seq)
  WHERE status IN ('pending', 'queued', 'held');

-- 2. Partial indexes for app.cli_agent_outbox non-terminal dispatch hot paths.
-- Keep predicate distinct from cli_live_entries / cli_pending_heads so
-- existing workbench head/list query plans stay intact.
CREATE INDEX IF NOT EXISTS cli_agent_outbox_active_workbench
  ON app.cli_agent_outbox(wid, workbench_id, seq)
  WHERE status IN ('pending', 'claimed', 'sent');

CREATE INDEX IF NOT EXISTS cli_agent_outbox_active_updated
  ON app.cli_agent_outbox(wid, status, updated_at)
  WHERE status IN ('pending', 'claimed', 'sent');

-- 3. Partial index for in-flight app.cli_agent_ops timeout sweeps (distinct
-- from cli_resync which serves status = 'unknown').
CREATE INDEX IF NOT EXISTS cli_agent_ops_sent_created
  ON app.cli_agent_ops(wid, created_at, id)
  WHERE status = 'sent';

-- 4. Time-ordered retention/inspection index for immutable app.audit_records.
CREATE INDEX IF NOT EXISTS audit_records_wid_created
  ON app.audit_records(wid, created_at, legacy_seq);

-- 5. Bounded retention scan indexes for terminal queue rows.
CREATE INDEX IF NOT EXISTS outbox_terminal_due
  ON app.outbox(wid, due_at, effect_key)
  WHERE state IN ('sent', 'cancelled', 'failed');

CREATE INDEX IF NOT EXISTS outbox_events_terminal_created
  ON app.outbox_events(wid, created_at, id)
  WHERE status IN ('delivered', 'failed');

CREATE INDEX IF NOT EXISTS cli_agent_send_requests_created
  ON app.cli_agent_send_requests(wid, created_at, request_id);

-- 6. Bounded, FK-safe terminal pruning helper for app.outbox.
-- Runtime logins intentionally lack direct DELETE privilege on app.outbox
-- (0004_authority_guards.sql / 1004_shared_multi_workspace.sql). This
-- SECURITY DEFINER routine scopes strictly to app.current_wid(), verifies
-- writer fencing and runtime authorization, skips every referenced or
-- proof-bearing effect row, and deletes at most p_limit rows per call via ctid.
CREATE OR REPLACE FUNCTION control.prune_terminal_outbox(
  p_before timestamptz,
  p_limit integer
) RETURNS bigint
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, pg_temp AS $$
DECLARE
  w uuid := app.current_wid();
  lim integer;
  deleted_count bigint;
BEGIN
  PERFORM control.check_writer(w);
  IF NOT control.allowed(w, ARRAY['runtime']) THEN
    RAISE EXCEPTION 'forbidden' USING ERRCODE = '42501';
  END IF;
  IF p_before IS NULL OR NOT isfinite(p_before) OR p_limit IS NULL OR p_limit <= 0 THEN
    RAISE EXCEPTION 'invalid retention parameters' USING ERRCODE = '22023';
  END IF;
  lim := LEAST(p_limit, 1000);

  DELETE FROM app.outbox
  WHERE ctid IN (
    SELECT o.ctid
    FROM app.outbox o
    WHERE o.wid = w
      AND o.state IN ('sent', 'cancelled', 'failed')
      AND o.due_at < p_before
      AND o.kind NOT IN (
        'attachment.delete',
        'attachment.put',
        'bots.object.delete',
        'external.wake',
        'connectors.work'
      )
      AND NOT EXISTS (
        SELECT 1 FROM app.bot_object_closures c
        WHERE c.wid = o.wid AND c.effect_key = o.effect_key
      )
      AND NOT EXISTS (
        SELECT 1 FROM app.bot_object_cleanup c
        WHERE c.wid = o.wid AND c.effect_key = o.effect_key
      )
      AND NOT EXISTS (
        SELECT 1 FROM app.tool_calls tc
        WHERE tc.wid = o.wid AND tc.effect_key = o.effect_key
      )
      AND NOT EXISTS (
        SELECT 1 FROM app.attachment_probe p
        WHERE p.wid = o.wid AND p.effect_key = o.effect_key
      )
      AND NOT EXISTS (
        SELECT 1 FROM app.device_directory_probe p
        WHERE p.wid = o.wid AND p.effect_key = o.effect_key
      )
      AND NOT EXISTS (
        SELECT 1 FROM app.approvals a
        WHERE a.wid = o.wid AND a.effect_key = o.effect_key
      )
      AND NOT EXISTS (
        SELECT 1 FROM app.cli_team_effects e
        WHERE e.wid = o.wid AND e.effect_key = o.effect_key
      )
      AND NOT EXISTS (
        SELECT 1 FROM app.cli_team_result_receipts r
        WHERE r.wid = o.wid AND r.effect_key = o.effect_key
      )
      AND NOT EXISTS (
        SELECT 1 FROM app.cli_bridge_images b
        WHERE b.wid = o.wid AND b.effect_key = o.effect_key
      )
      AND NOT EXISTS (
        SELECT 1 FROM control.effect_decision d
        WHERE d.wid = o.wid AND d.effect_key = o.effect_key
      )
    ORDER BY o.due_at, o.effect_key
    LIMIT lim
    FOR UPDATE SKIP LOCKED
  );
  GET DIAGNOSTICS deleted_count = ROW_COUNT;
  RETURN deleted_count;
END $$;

REVOKE ALL ON FUNCTION control.prune_terminal_outbox(timestamptz, integer) FROM PUBLIC;

-- Automatically grant EXECUTE on control.prune_terminal_outbox exclusively to
-- runtime logins (both dedicated control.principal and shared
-- control.shared_principal), never to PUBLIC, edge, import, shadow, or
-- controller roles.
CREATE OR REPLACE FUNCTION control.grant_queue_retention() RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog, pg_temp AS $$
BEGIN
  IF NEW.purpose = 'runtime' THEN
    EXECUTE format(
      'GRANT EXECUTE ON FUNCTION control.prune_terminal_outbox(timestamptz, integer) TO %I',
      NEW.login
    );
  END IF;
  RETURN NEW;
END $$;

REVOKE ALL ON FUNCTION control.grant_queue_retention() FROM PUBLIC;

DROP TRIGGER IF EXISTS grant_queue_retention_principal ON control.principal;
CREATE TRIGGER grant_queue_retention_principal
  AFTER INSERT OR UPDATE ON control.principal
  FOR EACH ROW EXECUTE FUNCTION control.grant_queue_retention();

DROP TRIGGER IF EXISTS grant_queue_retention_shared ON control.shared_principal;
CREATE TRIGGER grant_queue_retention_shared
  AFTER INSERT OR UPDATE ON control.shared_principal
  FOR EACH ROW EXECUTE FUNCTION control.grant_queue_retention();

-- Backfill EXECUTE grant for already-provisioned runtime logins (dedicated and
-- shared, e.g. nex_workspace / nex_runtime_shared).
DO $$
DECLARE p record;
BEGIN
  FOR p IN
    SELECT DISTINCT login FROM (
      SELECT a.login
      FROM control.principal a
      JOIN pg_catalog.pg_roles r ON r.oid = a.role_oid AND r.rolname = a.login
      WHERE a.purpose = 'runtime'
      UNION ALL
      SELECT s.login
      FROM control.shared_principal s
      JOIN pg_catalog.pg_roles r ON r.oid = s.role_oid AND r.rolname = s.login
      WHERE s.purpose = 'runtime'
    ) runtime_logins
  LOOP
    EXECUTE format(
      'GRANT EXECUTE ON FUNCTION control.prune_terminal_outbox(timestamptz, integer) TO %I',
      p.login
    );
  END LOOP;
END $$;
