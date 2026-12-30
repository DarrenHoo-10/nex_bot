-- Keep the transaction fence and fresh lease validation on every statement
-- and at finalization. Session settings must never stand in for authorization.
CREATE OR REPLACE FUNCTION control.check_writer(w uuid) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE a control.authority;
BEGIN
  IF w IS DISTINCT FROM app.current_wid() THEN RAISE EXCEPTION 'denied' USING ERRCODE='42501'; END IF;
  -- Active workspaces with their first write already recorded take one
  -- compatible SHARE lookup. Never upgrade SHARE to record a first write:
  -- two new writers must not wait on each other. Only the cold path can
  -- reach the original NO KEY UPDATE check. Re-read if a competing first
  -- writer finished while we waited for it.
  SELECT * INTO a FROM control.authority
    WHERE wid=w AND (first_write_at IS NOT NULL OR phase<>'RUST_ACTIVE') FOR SHARE;
  IF NOT FOUND THEN
    SELECT * INTO a FROM control.authority
      WHERE wid=w AND phase='RUST_ACTIVE' AND first_write_at IS NULL FOR NO KEY UPDATE;
    IF NOT FOUND THEN
      SELECT * INTO a FROM control.authority WHERE wid=w FOR SHARE;
    END IF;
  END IF;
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
    AND control.valid_lease(w,a.owner_boot,a.epoch) THEN RETURN;
  END IF;
  RAISE EXCEPTION 'stale' USING ERRCODE='P7001';
END $$;
