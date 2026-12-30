-- Keep every one-shot id, even if an older Core admitted two challenges.
-- The Core deadline is fixed at start. Device timestamps are not comparable.
-- The migrator has no workspace writer lease. Suppress only the three
-- business-write hooks for this offline repair, within the migration txn.
DO $$
DECLARE previous_rls text := current_setting('row_security');
BEGIN
  -- Forward-only sites have no app data and a non-bypass owner.
  IF pg_catalog.pg_relation_size('app.cli_environment_flows'::regclass)=0 THEN RETURN; END IF;
  SET LOCAL row_security=off;
  IF EXISTS (SELECT FROM app.cli_environment_flows WHERE NOT closed AND NOT terminal
             GROUP BY wid,device_id,account_id HAVING count(*)>1) THEN
    ALTER TABLE app.cli_environment_flows DISABLE TRIGGER guard_write;
    ALTER TABLE app.cli_environment_flows DISABLE TRIGGER first_update;
    ALTER TABLE app.cli_environment_flows DISABLE TRIGGER cli_environment_state;
    WITH ranked AS (
      SELECT wid,device_id,flow_id,row_number() OVER (
        PARTITION BY wid,device_id,account_id ORDER BY expires_at DESC,flow_id COLLATE "C" DESC
      ) AS position FROM app.cli_environment_flows WHERE NOT closed AND NOT terminal
    )
    UPDATE app.cli_environment_flows f SET closed=true
      FROM ranked r WHERE (f.wid,f.device_id,f.flow_id)=(r.wid,r.device_id,r.flow_id)
        AND r.position>1;
    ALTER TABLE app.cli_environment_flows ENABLE TRIGGER cli_environment_state;
    ALTER TABLE app.cli_environment_flows ENABLE TRIGGER first_update;
    ALTER TABLE app.cli_environment_flows ENABLE TRIGGER guard_write;
  END IF;
  PERFORM set_config('row_security',previous_rls,true);
END $$;
DROP INDEX app.cli_flow_live;
CREATE UNIQUE INDEX cli_flow_live ON app.cli_environment_flows(wid,device_id,account_id)
  WHERE NOT closed AND NOT terminal;

-- Public target id only. Never store device arguments, credentials or a
-- challenge. Legacy receipts without a target cannot identify an account.
ALTER TABLE app.cli_environment_ops ADD COLUMN account_id text;
CREATE UNIQUE INDEX cli_account_mutation ON app.cli_environment_ops(wid,device_id,account_id)
  WHERE account_id IS NOT NULL AND op IN ('account_remove','account_upsert')
    AND state IN ('sending','unknown');
-- Never have two overlapping start RPCs. A timed-out start may be
-- superseded explicitly, but its one-shot flow id stays retired.
CREATE UNIQUE INDEX cli_account_sending ON app.cli_environment_ops(wid,device_id,account_id)
  WHERE account_id IS NOT NULL AND op IN ('auth_start','account_remove','account_upsert')
    AND state='sending';
CREATE INDEX cli_removed_account ON app.cli_environment_ops(wid,device_id,account_id)
  WHERE account_id IS NOT NULL AND op='account_remove' AND state='succeeded';

-- A switch can commit after the stop RPC in a different transaction. Both
-- sides read the same per-account revision before checking for a conflict,
-- then publish the new revision only if that observation still holds.
CREATE FUNCTION app.cli_check_binding() RETURNS trigger LANGUAGE plpgsql
SET search_path=pg_catalog,pg_temp AS $$
DECLARE
  target text;
  stamp text;
  observed bigint;
BEGIN
  IF app.importing(NEW.wid) THEN RETURN NULL; END IF;
  FOR target IN
    SELECT NEW.active_account_id
    UNION
    -- The first handoff can introduce a previously implicit source account.
    -- Its initial segment is recorded before the encrypted handoff is saved.
    SELECT s.account_id FROM app.cli_agent_workbench_segments s
      WHERE NEW.pending_handoff_json IS NOT NULL AND OLD.active_account_id IS NULL
        AND s.wid=NEW.wid AND s.workbench_id=NEW.id AND s.session_key=NEW.session_key
        AND s.account_id IS NOT NULL
    ORDER BY 1
  LOOP
    stamp := 'cli-account:'||NEW.device_id||':'||target;
    SELECT revision INTO observed FROM app.capacity_revisions
      WHERE wid=NEW.wid AND budget=stamp;
    IF EXISTS (SELECT FROM app.cli_environment_ops
        WHERE wid=NEW.wid AND device_id=NEW.device_id AND account_id=target
          AND op IN ('account_remove','account_upsert') AND state IN ('sending','unknown'))
      OR (EXISTS (SELECT FROM app.cli_environment_ops
        WHERE wid=NEW.wid AND device_id=NEW.device_id AND account_id=target
          AND op='account_remove' AND state='succeeded')
        AND NOT EXISTS (SELECT FROM app.cli_agent_accounts
        WHERE wid=NEW.wid AND device_id=NEW.device_id AND account_id=target)) THEN
      RAISE EXCEPTION 'CLI account changed' USING ERRCODE='40001';
    END IF;
    INSERT INTO app.capacity_revisions AS r(wid,budget,revision)
      VALUES(NEW.wid,stamp,1)
      ON CONFLICT(wid,budget) DO UPDATE SET revision=r.revision+1 WHERE r.revision=observed;
    IF NOT FOUND THEN
      RAISE EXCEPTION 'CLI binding changed' USING ERRCODE='40001';
    END IF;
  END LOOP;
  RETURN NULL;
END $$;
REVOKE EXECUTE ON FUNCTION app.cli_check_binding() FROM PUBLIC;
CREATE TRIGGER cli_check_binding AFTER UPDATE OF active_account_id ON app.cli_agent_workbench
  FOR EACH ROW WHEN (NEW.device_id IS NOT NULL AND NEW.active_account_id IS NOT NULL
    AND NEW.deleted_at IS NULL AND OLD.active_account_id IS DISTINCT FROM NEW.active_account_id)
  EXECUTE FUNCTION app.cli_check_binding();
