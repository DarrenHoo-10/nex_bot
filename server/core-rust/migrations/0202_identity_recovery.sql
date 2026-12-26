ALTER TABLE control.identity_effect ADD COLUMN attempts integer NOT NULL DEFAULT 0,
  ADD COLUMN due_ms bigint NOT NULL DEFAULT 0;
CREATE UNIQUE INDEX one_delete_per_workspace ON control.identity_effect(wid,ref)
  WHERE kind='delete' AND state IN ('sending','unknown');
CREATE TABLE control.refresh_receipt (
  wid uuid REFERENCES control.workspace, previous text, replacement text NOT NULL,
  target_wid uuid NOT NULL, session_id text NOT NULL, version bigint NOT NULL CHECK(version>0),
  expires bigint NOT NULL, reply text NOT NULL, PRIMARY KEY(wid,previous), UNIQUE(wid,replacement)
);
SELECT control.protect_shared('control.refresh_receipt');
SELECT control.guard('control.refresh_receipt');
CREATE CONSTRAINT TRIGGER edge_changed AFTER INSERT OR UPDATE OR DELETE ON control.refresh_receipt
  DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION control.edge_changed();
CREATE FUNCTION control.recovery_grants() RETURNS trigger LANGUAGE plpgsql SET search_path=pg_catalog,pg_temp AS $$
BEGIN
  IF NEW.purpose='edge' THEN
    EXECUTE format('GRANT SELECT,INSERT,UPDATE,DELETE ON control.refresh_receipt TO %I',NEW.login);
  END IF;
  RETURN NEW;
END $$;
REVOKE EXECUTE ON FUNCTION control.recovery_grants FROM PUBLIC;
CREATE TRIGGER provision_identity_recovery AFTER INSERT OR UPDATE ON control.principal
  FOR EACH ROW EXECUTE FUNCTION control.recovery_grants();

-- Expose allocation of a fresh N directory only. The edge role has no
-- UPDATE, DELETE or arbitrary INSERT permission on workspace metadata.
CREATE FUNCTION control.allocate_legacy(account_key text) RETURNS uuid
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE w uuid := app.current_wid(); dest uuid := gen_random_uuid();
BEGIN
  IF NOT control.allowed(w,ARRAY['edge']) OR account_key !~ '^[a-f0-9]{64}$' THEN
    RAISE EXCEPTION 'denied' USING ERRCODE='42501';
  END IF;
  PERFORM control.check_writer(w);
  INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id)
    SELECT dest,account_key,dest::text,public_core_id FROM control.workspace WHERE wid=w;
  RETURN dest;
END $$;
REVOKE EXECUTE ON FUNCTION control.allocate_legacy FROM PUBLIC;
CREATE FUNCTION control.provision_enrollment() RETURNS trigger LANGUAGE plpgsql SET search_path=pg_catalog,pg_temp AS $$
BEGIN
  IF NEW.purpose='edge' THEN
    EXECUTE format('GRANT EXECUTE ON FUNCTION control.allocate_legacy TO %I',NEW.login);
  END IF;
  RETURN NEW;
END $$;
REVOKE EXECUTE ON FUNCTION control.provision_enrollment FROM PUBLIC;
CREATE TRIGGER provision_identity_enrollment AFTER INSERT OR UPDATE ON control.principal
  FOR EACH ROW EXECUTE FUNCTION control.provision_enrollment();
