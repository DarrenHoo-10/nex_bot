-- One cutover uses one fresh empty database. Abandoned cuts are discarded
-- intact rather than cleaned in place, so any prior cut's batch (loading or
-- sealed) forbids reusing the workspace for a new cut, and any loading batch
-- or mismatched cut blocks both SHADOW and RUST_ACTIVE activation.
DROP INDEX control.one_loading_batch;
CREATE UNIQUE INDEX one_loading_batch ON control.import_batch(wid) WHERE state='loading';

CREATE OR REPLACE FUNCTION control.start_batch(s bytea,m text) RETURNS uuid LANGUAGE plpgsql
SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE w uuid:=app.current_wid(); a control.authority; id uuid;
BEGIN
  IF NOT control.allowed(w,ARRAY['import']) THEN RAISE EXCEPTION 'denied' USING ERRCODE='42501'; END IF;
  SELECT * INTO STRICT a FROM control.authority WHERE wid=w FOR UPDATE;
  IF EXISTS(SELECT FROM control.import_batch WHERE wid=w
     AND (cut_id IS DISTINCT FROM a.cut_id OR cut_epoch IS DISTINCT FROM a.cut_epoch)) THEN
    RAISE EXCEPTION 'workspace has prior cut import batch; use a fresh database' USING ERRCODE='P7003';
  END IF;
  IF a.phase<>'IMPORTING' OR a.first_write_at IS NOT NULL OR a.epoch<>0 THEN
    RAISE EXCEPTION 'inactive' USING ERRCODE='P7001';
  END IF;
  IF EXISTS(SELECT FROM control.import_batch WHERE wid=w AND cut_id=a.cut_id
     AND cut_epoch=a.cut_epoch AND snapshot=s AND mapping=m AND state='sealed') THEN
    RAISE EXCEPTION 'batch already sealed' USING ERRCODE='P7002';
  END IF;
  IF EXISTS(SELECT FROM control.import_batch WHERE wid=w AND state='sealed') THEN
    RAISE EXCEPTION 'inactive' USING ERRCODE='P7001';
  END IF;
  INSERT INTO control.import_batch VALUES(w,gen_random_uuid(),s,m,a.cut_id,a.cut_epoch,'loading')
    ON CONFLICT(wid,cut_id,cut_epoch,snapshot,mapping) DO NOTHING;
  SELECT batch_id INTO STRICT id FROM control.import_batch WHERE wid=w AND snapshot=s AND mapping=m
    AND cut_id=a.cut_id AND cut_epoch=a.cut_epoch AND state='loading';
  RETURN id;
END $$;

CREATE FUNCTION control.guard_authority_activation() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
BEGIN
  IF NEW.phase IN ('SHADOW','RUST_ACTIVE') THEN
    IF EXISTS(
      SELECT FROM control.import_batch i
      WHERE i.wid=NEW.wid AND i.state='loading'
    ) THEN
      RAISE EXCEPTION 'unsealed import batch' USING ERRCODE='P7001';
    END IF;
    IF EXISTS(
      SELECT FROM control.import_batch i
      WHERE i.wid=NEW.wid
        AND (i.cut_id IS DISTINCT FROM NEW.cut_id OR i.cut_epoch IS DISTINCT FROM NEW.cut_epoch)
    ) THEN
      RAISE EXCEPTION 'import batch belongs to a different cut' USING ERRCODE='P7001';
    END IF;
  END IF;
  RETURN NEW;
END $$;

CREATE TRIGGER guard_authority_activation
  BEFORE INSERT OR UPDATE ON control.authority
  FOR EACH ROW EXECUTE FUNCTION control.guard_authority_activation();

REVOKE EXECUTE ON FUNCTION control.guard_authority_activation() FROM PUBLIC;
