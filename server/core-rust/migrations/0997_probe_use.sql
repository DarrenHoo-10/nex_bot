-- First-cut acceptance is not a business write. In particular do not attach
-- control.guard (first_insert), edge_changed, or an application outbox here.
CREATE TABLE control.probe_use (
  wid uuid REFERENCES control.workspace, cut_id uuid NOT NULL,
  cut_epoch bigint NOT NULL CHECK (cut_epoch>0),
  host_boot uuid NOT NULL, boot uuid NOT NULL,
  issued_ms bigint NOT NULL CHECK (issued_ms>0),
  probe_deadline_ms bigint NOT NULL CHECK (probe_deadline_ms>issued_ms AND probe_deadline_ms-issued_ms<=900000),
  owner_boot uuid NOT NULL, epoch bigint NOT NULL CHECK (epoch>0),
  consumed_at timestamptz NOT NULL,
  PRIMARY KEY (wid,cut_id)
);
REVOKE ALL ON TABLE control.probe_use FROM PUBLIC;
SELECT control.protect('control.probe_use', ARRAY['edge']);
CREATE TRIGGER immutable_use BEFORE UPDATE OR DELETE OR TRUNCATE ON control.probe_use
  FOR EACH STATEMENT EXECUTE FUNCTION app.immutable();

-- No caller-supplied wid. The configured login, its OID and its actual
-- writer fence must agree with both the transaction and the cut authority.
CREATE FUNCTION control.consume_probe(
  p_cut_id uuid, p_cut_epoch bigint, p_host_boot uuid, p_boot uuid,
  p_issued_ms bigint, p_probe_deadline_ms bigint, p_owner_boot uuid, p_epoch bigint
) RETURNS boolean LANGUAGE plpgsql SECURITY DEFINER
SET search_path=pg_catalog,pg_temp AS $$
DECLARE
  w uuid := app.current_wid();
  used_at timestamptz;
  at_ms bigint;
  nil CONSTANT uuid := '00000000-0000-0000-0000-000000000000';
BEGIN
  IF w IS NULL OR NOT control.allowed(w,ARRAY['edge']) OR NOT EXISTS (
       SELECT FROM control.workspace x WHERE x.wid=w AND x.legacy_key='edge' AND x.status='active'
     ) THEN
    RAISE EXCEPTION 'edge scope required' USING ERRCODE='42501';
  END IF;
  IF p_host_boot IS NULL OR p_boot IS NULL OR p_host_boot=nil OR p_boot=nil
     OR p_issued_ms IS NULL OR p_issued_ms<=0 OR p_probe_deadline_ms IS NULL
     OR p_probe_deadline_ms<=p_issued_ms OR p_cut_epoch IS NULL OR p_cut_epoch<=0
     OR current_setting('synchronous_commit')<>'on' THEN
    RAISE EXCEPTION 'invalid probe window' USING ERRCODE='22023';
  END IF;
  PERFORM control.check_writer(w);
  IF NOT EXISTS (
    SELECT FROM control.authority a
      WHERE a.wid=w AND a.phase='RUST_ACTIVE' AND a.cut_id=p_cut_id AND a.cut_epoch=p_cut_epoch
        AND a.owner_boot=p_owner_boot AND a.epoch=p_epoch
        AND control.valid_lease(w,a.owner_boot,a.epoch)
  ) THEN
    RAISE EXCEPTION 'stale probe fence' USING ERRCODE='P7001';
  END IF;
  used_at := clock_timestamp();
  at_ms := floor(extract(epoch FROM used_at)*1000)::bigint;
  IF p_probe_deadline_ms-p_issued_ms>900000 OR at_ms<p_issued_ms OR at_ms>=p_probe_deadline_ms THEN
    RAISE EXCEPTION 'inactive probe window' USING ERRCODE='22023';
  END IF;
  INSERT INTO control.probe_use(wid,cut_id,cut_epoch,host_boot,boot,issued_ms,probe_deadline_ms,owner_boot,epoch,consumed_at)
    VALUES (w,p_cut_id,p_cut_epoch,p_host_boot,p_boot,p_issued_ms,p_probe_deadline_ms,p_owner_boot,p_epoch,used_at)
    ON CONFLICT (wid,cut_id) DO NOTHING;
  RETURN FOUND;
END $$;
REVOKE ALL ON FUNCTION control.consume_probe(uuid,bigint,uuid,uuid,bigint,bigint,uuid,bigint) FROM PUBLIC;

CREATE FUNCTION control.grant_probe_use() RETURNS trigger LANGUAGE plpgsql
SET search_path=pg_catalog,pg_temp AS $$
BEGIN
  IF TG_OP<>'INSERT' AND OLD.purpose='edge' AND EXISTS (
    SELECT FROM pg_catalog.pg_roles WHERE oid=OLD.role_oid AND rolname=OLD.login
  ) THEN
    EXECUTE format('REVOKE EXECUTE ON FUNCTION control.consume_probe(uuid,bigint,uuid,uuid,bigint,bigint,uuid,bigint) FROM %I',OLD.login);
  END IF;
  IF TG_OP<>'DELETE' AND NEW.purpose='edge' AND EXISTS (
    SELECT FROM control.workspace w JOIN pg_catalog.pg_roles r ON r.oid=NEW.role_oid AND r.rolname=NEW.login
    WHERE w.wid=NEW.wid AND w.legacy_key='edge' AND w.status='active'
  ) THEN
    EXECUTE format('GRANT EXECUTE ON FUNCTION control.consume_probe(uuid,bigint,uuid,uuid,bigint,bigint,uuid,bigint) TO %I',NEW.login);
  END IF;
  RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION control.grant_probe_use() FROM PUBLIC;
CREATE TRIGGER grant_probe_use AFTER INSERT OR UPDATE OR DELETE ON control.principal
  FOR EACH ROW EXECUTE FUNCTION control.grant_probe_use();

DO $$
DECLARE edge_role name;
BEGIN
  FOR edge_role IN
    SELECT p.login FROM control.principal p
    JOIN pg_catalog.pg_roles r ON r.oid=p.role_oid AND r.rolname=p.login
    JOIN control.workspace w ON w.wid=p.wid
    WHERE p.purpose='edge' AND w.legacy_key='edge' AND w.status='active'
  LOOP
    EXECUTE format('GRANT EXECUTE ON FUNCTION control.consume_probe(uuid,bigint,uuid,uuid,bigint,bigint,uuid,bigint) TO %I',edge_role);
  END LOOP;
END $$;
