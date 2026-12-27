-- Block activation while the current cut still has an unsealed import batch.
-- Fresh empty workspaces have no import_batch row and activate normally.
CREATE FUNCTION control.guard_authority_activation() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
BEGIN
  IF NEW.phase='RUST_ACTIVE' AND EXISTS(
    SELECT FROM control.import_batch i
    WHERE i.wid=NEW.wid AND i.cut_id=NEW.cut_id AND i.cut_epoch=NEW.cut_epoch AND i.state='loading'
  ) THEN
    RAISE EXCEPTION 'unsealed import batch' USING ERRCODE='P7001';
  END IF;
  RETURN NEW;
END $$;

CREATE TRIGGER guard_authority_activation
  BEFORE INSERT OR UPDATE OF phase, cut_id, cut_epoch ON control.authority
  FOR EACH ROW EXECUTE FUNCTION control.guard_authority_activation();

CREATE OR REPLACE FUNCTION control.claim(c uuid,n bigint,b uuid) RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE w uuid:=app.current_wid(); a control.authority;
BEGIN
  IF NOT control.allowed(w,ARRAY['runtime','edge']) OR b IS NULL OR b='00000000-0000-0000-0000-000000000000'
  THEN RAISE EXCEPTION 'denied' USING ERRCODE='42501'; END IF;
  SELECT * INTO a FROM control.authority WHERE wid=w FOR UPDATE;
  IF NOT FOUND OR a.phase<>'RUST_ACTIVE' OR a.cut_id IS DISTINCT FROM c OR a.cut_epoch IS DISTINCT FROM n
     OR EXISTS(SELECT FROM control.import_batch i WHERE i.wid=w AND i.cut_id=a.cut_id
               AND i.cut_epoch=a.cut_epoch AND i.state='loading')
  THEN RAISE EXCEPTION 'inactive' USING ERRCODE='P7001'; END IF;
  IF control.valid_lease(w,a.owner_boot,a.epoch) THEN
    IF a.owner_boot=b THEN RETURN a.epoch; END IF;
    RAISE EXCEPTION 'occupied' USING ERRCODE='P7001';
  END IF;
  IF a.owner_boot=b THEN RAISE EXCEPTION 'expired' USING ERRCODE='P7001'; END IF;
  UPDATE control.authority SET owner_boot=b,epoch=epoch+1 WHERE wid=w RETURNING epoch INTO a.epoch;
  INSERT INTO control.lease VALUES(w,b,a.epoch,clock_timestamp()+interval '15 seconds')
    ON CONFLICT(wid) DO UPDATE SET boot=b,epoch=a.epoch,lease_until=excluded.lease_until;
  RETURN a.epoch;
END $$;

CREATE OR REPLACE FUNCTION control.check_writer(w uuid) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE a control.authority;
BEGIN
  IF w IS DISTINCT FROM app.current_wid() THEN RAISE EXCEPTION 'denied' USING ERRCODE='42501'; END IF;
  -- Never upgrade two concurrent SHARE locks on the first business write.
  SELECT * INTO a FROM control.authority WHERE wid=w AND phase='RUST_ACTIVE'
    AND first_write_at IS NULL FOR NO KEY UPDATE;
  IF NOT FOUND THEN SELECT * INTO a FROM control.authority WHERE wid=w FOR SHARE; END IF;
  IF a.phase='IMPORTING' AND control.allowed(w,ARRAY['import']) THEN
    PERFORM 1 FROM control.import_batch i WHERE i.wid=w AND i.state='loading'
      AND i.batch_id=nullif(current_setting('app.batch',true),'')::uuid
      AND i.cut_id=a.cut_id AND i.cut_epoch=a.cut_epoch FOR SHARE;
    IF FOUND THEN RETURN; END IF;
  ELSIF a.phase='RUST_ACTIVE' AND control.allowed(w,ARRAY['runtime','edge'])
    AND a.cut_id=nullif(current_setting('app.cut_id',true),'')::uuid
    AND a.cut_epoch=nullif(current_setting('app.cut_epoch',true),'')::bigint
    AND a.owner_boot=nullif(current_setting('app.boot',true),'')::uuid
    AND a.epoch=nullif(current_setting('app.epoch',true),'')::bigint
    AND control.valid_lease(w,a.owner_boot,a.epoch)
    AND NOT EXISTS(SELECT FROM control.import_batch i WHERE i.wid=w AND i.cut_id=a.cut_id
                   AND i.cut_epoch=a.cut_epoch AND i.state='loading') THEN RETURN;
  END IF;
  RAISE EXCEPTION 'stale' USING ERRCODE='P7001';
END $$;

REVOKE EXECUTE ON FUNCTION control.guard_authority_activation() FROM PUBLIC;
