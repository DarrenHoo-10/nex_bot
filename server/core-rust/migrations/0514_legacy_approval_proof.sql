-- Derived from frozen D09 cards by the import principal. No argument text,
-- browser identifiers, vault data or serialized authorization is copied.
CREATE TABLE app.legacy_approval_proof (
  wid uuid NOT NULL, batch_id uuid NOT NULL, cut_id uuid NOT NULL, cut_epoch bigint NOT NULL,
  approval_id text NOT NULL, tool_call_id text NOT NULL, task_id text NOT NULL,
  fingerprint bytea NOT NULL CHECK(octet_length(fingerprint)=32),
  disposition text NOT NULL CHECK(disposition IN ('resume','reissue','reconcile')), mode_version bigint NOT NULL CHECK(mode_version>=0),
  PRIMARY KEY(wid,approval_id), UNIQUE(wid,tool_call_id),
  FOREIGN KEY(wid,batch_id) REFERENCES control.import_batch,
  FOREIGN KEY(wid,approval_id) REFERENCES app.approvals ON DELETE CASCADE,
  FOREIGN KEY(wid,tool_call_id) REFERENCES app.tool_calls ON DELETE CASCADE,
  FOREIGN KEY(wid,task_id) REFERENCES app.tasks ON DELETE CASCADE
);
CREATE INDEX legacy_proof_task ON app.legacy_approval_proof(wid,task_id);
SELECT control.protect('app.legacy_approval_proof',ARRAY['runtime','import']),
       control.guard('app.legacy_approval_proof');
-- Read only the caller's current bound loading batch. The view exposes
-- neither the source snapshot nor another principal's authority.
CREATE VIEW app.legacy_approval_scope WITH (security_barrier=true) AS
  SELECT b.wid,b.batch_id,b.cut_id,b.cut_epoch
  FROM control.import_batch b JOIN control.authority a USING(wid,cut_id,cut_epoch)
  WHERE b.wid=app.current_wid() AND control.allowed(b.wid,ARRAY['import'])
    AND b.batch_id=nullif(current_setting('app.batch',true),'')::uuid
    AND a.phase='IMPORTING' AND b.state='loading' AND a.first_write_at IS NULL
    AND 'legacy-approval-v1'=ANY(string_to_array(b.mapping,':'));
CREATE POLICY imported_only ON app.legacy_approval_proof AS RESTRICTIVE FOR INSERT
    WITH CHECK(control.allowed(wid,ARRAY['import']));

-- provision grants table DELETE to a real runtime writer. Even that writer
-- must see a committed lifecycle fact (or its own transaction's transition).
-- An approved or consumed card alone is not a terminal effect.
CREATE POLICY retired_only ON app.legacy_approval_proof AS RESTRICTIVE FOR DELETE
  USING ((SELECT control.allowed(app.current_wid(),ARRAY['runtime'])) AND (
    EXISTS(SELECT FROM app.approvals a
      WHERE (a.wid,a.id,a.tool_call_id)=(legacy_approval_proof.wid,legacy_approval_proof.approval_id,legacy_approval_proof.tool_call_id)
        AND a.status IN ('expired','cancelled','rejected'))
    OR EXISTS(SELECT FROM app.tool_calls c
      WHERE (c.wid,c.id,c.task_id)=(legacy_approval_proof.wid,legacy_approval_proof.tool_call_id,legacy_approval_proof.task_id)
        AND (c.retention_stage>0 OR c.status IN ('failed','succeeded','rejected','cancelled')))
    OR EXISTS(SELECT FROM app.memory_forgotten_tasks x
      WHERE (x.wid,x.task_id)=(legacy_approval_proof.wid,legacy_approval_proof.task_id))
  ));

-- check_writer verifies phase, cut, epoch, actual session_user and the bound
-- loading batch. A runtime lease with self-set app.batch never suffices.
CREATE FUNCTION app.pin_legacy_approval() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
BEGIN
  IF NEW.wid IS DISTINCT FROM app.current_wid()
     OR NOT control.allowed(NEW.wid,ARRAY['import'])
     OR NEW.batch_id IS DISTINCT FROM nullif(current_setting('app.batch',true),'')::uuid
  THEN RAISE EXCEPTION 'import scope required' USING ERRCODE='42501'; END IF;
  IF NOT pg_try_advisory_xact_lock_shared(hashtextextended('legacy-approval:'||NEW.batch_id::text,0)) THEN
    RAISE EXCEPTION 'approval seal in progress' USING ERRCODE='55P03';
  END IF;
  PERFORM control.check_writer(NEW.wid);
  IF NOT EXISTS(SELECT FROM control.import_batch b WHERE (b.wid,b.batch_id,b.cut_id,b.cut_epoch)=
     (NEW.wid,NEW.batch_id,NEW.cut_id,NEW.cut_epoch) AND b.state='loading'
     AND 'legacy-approval-v1'=ANY(string_to_array(b.mapping,':')))
     OR NOT EXISTS(SELECT FROM app.approvals a JOIN app.tool_calls c
        ON (c.wid,c.id,c.argument_hash,c.workspace_id,c.owner_user_id)=
           (a.wid,a.tool_call_id,a.argument_hash,a.workspace_id,a.owner_user_id)
        WHERE (a.wid,a.id,a.tool_call_id,c.task_id)=(NEW.wid,NEW.approval_id,NEW.tool_call_id,NEW.task_id)
          AND a.status='pending') THEN
    RAISE EXCEPTION 'incorrect approval batch or association' USING ERRCODE='42501';
  END IF;
  RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION app.pin_legacy_approval() FROM PUBLIC;
CREATE TRIGGER pin_legacy_approval BEFORE INSERT ON app.legacy_approval_proof
  FOR EACH ROW EXECUTE FUNCTION app.pin_legacy_approval();
CREATE TRIGGER immutable_legacy_approval BEFORE UPDATE ON app.legacy_approval_proof
  FOR EACH ROW EXECUTE FUNCTION app.immutable();

-- The single consumed command can still require a delivery recheck. Retire
-- its proof at settlement, not between consumption and that check.
CREATE FUNCTION app.retire_legacy_approval() RETURNS trigger
LANGUAGE plpgsql SET search_path=pg_catalog,pg_temp AS $$
BEGIN
  IF app.importing(app.current_wid()) THEN RETURN NULL; END IF;
  IF TG_TABLE_NAME='memory_forgotten_tasks' THEN
    DELETE FROM app.legacy_approval_proof p USING forgotten f
      WHERE p.wid=app.current_wid() AND (p.wid,p.task_id)=(f.wid,f.task_id);
  ELSIF TG_TABLE_NAME='approvals' THEN
    DELETE FROM app.legacy_approval_proof WHERE wid=NEW.wid AND approval_id=NEW.id;
  ELSIF TG_TABLE_NAME='tool_calls' THEN
    DELETE FROM app.legacy_approval_proof WHERE wid=NEW.wid AND tool_call_id=NEW.id;
  END IF;
  RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION app.retire_legacy_approval() FROM PUBLIC;
CREATE TRIGGER retire_legacy_approval AFTER UPDATE OF status ON app.approvals
  FOR EACH ROW WHEN (NEW.status IN ('expired','cancelled','rejected'))
  EXECUTE FUNCTION app.retire_legacy_approval();
CREATE TRIGGER retire_legacy_call AFTER UPDATE OF status,retention_stage ON app.tool_calls
  FOR EACH ROW WHEN (NEW.retention_stage>0 OR NEW.status IN ('failed','succeeded','rejected','cancelled'))
  EXECUTE FUNCTION app.retire_legacy_approval();
CREATE TRIGGER forget_legacy_approval AFTER INSERT ON app.memory_forgotten_tasks
  REFERENCING NEW TABLE AS forgotten FOR EACH STATEMENT EXECUTE FUNCTION app.retire_legacy_approval();
