-- Roles have no direct access to authority or principal. Bind every writer
-- and hold a share lock through COMMIT, including DML outside repositories.
CREATE FUNCTION control.check_read(c uuid,n bigint) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE w uuid:=app.current_wid();
BEGIN
  IF NOT EXISTS(SELECT 1 FROM control.authority a WHERE a.wid=w AND a.cut_id=c AND a.cut_epoch=n AND
    ((a.phase='RUST_ACTIVE' AND control.allowed(w,ARRAY['runtime','edge'])) OR
     (a.phase IN ('SHADOW','RUST_ACTIVE') AND control.allowed(w,ARRAY['shadow']))))
  THEN RAISE EXCEPTION 'inactive' USING ERRCODE='P7001'; END IF;
END $$;

CREATE FUNCTION control.claim(c uuid,n bigint,b uuid) RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE w uuid:=app.current_wid(); a control.authority;
BEGIN
  IF NOT control.allowed(w,ARRAY['runtime','edge']) OR b IS NULL OR b='00000000-0000-0000-0000-000000000000'
  THEN RAISE EXCEPTION 'denied' USING ERRCODE='42501'; END IF;
  SELECT * INTO a FROM control.authority WHERE wid=w FOR UPDATE;
  IF NOT FOUND OR a.phase<>'RUST_ACTIVE' OR a.cut_id IS DISTINCT FROM c OR a.cut_epoch IS DISTINCT FROM n
  THEN RAISE EXCEPTION 'inactive' USING ERRCODE='P7001'; END IF;
  IF a.owner_boot=b AND a.lease_until>clock_timestamp() THEN RETURN a.epoch; END IF;
  IF a.owner_boot=b OR a.lease_until>clock_timestamp()
  THEN RAISE EXCEPTION 'occupied' USING ERRCODE='P7001'; END IF;
  UPDATE control.authority SET owner_boot=b,epoch=epoch+1,lease_until=clock_timestamp()+interval '15 seconds'
    WHERE wid=w RETURNING epoch INTO a.epoch;
  RETURN a.epoch;
END $$;

CREATE FUNCTION control.renew(c uuid,n bigint,b uuid,e bigint) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE w uuid:=app.current_wid();
BEGIN
  IF NOT control.allowed(w,ARRAY['runtime','edge']) THEN RAISE EXCEPTION 'denied' USING ERRCODE='42501'; END IF;
  PERFORM 1 FROM control.authority WHERE wid=w FOR UPDATE;
  UPDATE control.authority SET lease_until=clock_timestamp()+interval '15 seconds'
   WHERE wid=w AND cut_id=c AND cut_epoch=n AND phase='RUST_ACTIVE'
     AND owner_boot=b AND epoch=e AND lease_until>clock_timestamp();
  IF NOT FOUND THEN RAISE EXCEPTION 'stale' USING ERRCODE='P7001'; END IF;
END $$;

CREATE FUNCTION control.check_writer(w uuid) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE a control.authority;
BEGIN
  IF w IS DISTINCT FROM app.current_wid() OR NOT control.allowed(w,ARRAY['runtime','edge','import'])
    THEN RAISE EXCEPTION 'denied' USING ERRCODE='42501'; END IF;
  SELECT * INTO a FROM control.authority WHERE wid=w FOR SHARE;
  IF FOUND AND a.phase='IMPORTING' AND control.allowed(w,ARRAY['import']) THEN
    PERFORM 1 FROM control.import_batch i WHERE i.wid=w AND i.state='loading'
      AND i.batch_id=nullif(current_setting('app.batch',true),'')::uuid
      AND i.cut_id=a.cut_id AND i.cut_epoch=a.cut_epoch FOR SHARE;
    IF FOUND THEN RETURN; END IF;
  ELSIF FOUND AND a.phase='RUST_ACTIVE' AND control.allowed(w,ARRAY['runtime','edge'])
    AND a.cut_id=nullif(current_setting('app.cut_id',true),'')::uuid
    AND a.cut_epoch=nullif(current_setting('app.cut_epoch',true),'')::bigint
    AND a.owner_boot=nullif(current_setting('app.boot',true),'')::uuid
    AND a.epoch=nullif(current_setting('app.epoch',true),'')::bigint
    AND a.lease_until>clock_timestamp() THEN RETURN;
  END IF;
  RAISE EXCEPTION 'stale' USING ERRCODE='P7001';
END $$;

CREATE FUNCTION control.bind_writer(c uuid,n bigint,b uuid,e bigint) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
BEGIN
  PERFORM set_config('app.cut_id',c::text,true),set_config('app.cut_epoch',n::text,true),
          set_config('app.boot',b::text,true),set_config('app.epoch',e::text,true);
  -- Serialize just the first business commit to avoid two SHARE holders
  -- upgrading to UPDATE when recording the irreversible write boundary.
  PERFORM 1 FROM control.authority WHERE wid=app.current_wid() AND first_write_at IS NULL
    AND control.allowed(wid,ARRAY['runtime','edge']) FOR UPDATE;
  PERFORM control.check_writer(app.current_wid());
END $$;

CREATE FUNCTION app.guard_write() RETURNS trigger LANGUAGE plpgsql
SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE w uuid:=CASE WHEN TG_OP='DELETE' THEN OLD.wid ELSE NEW.wid END;
BEGIN
  IF TG_OP='UPDATE' AND OLD.wid IS DISTINCT FROM NEW.wid THEN
    RAISE EXCEPTION 'wid immutable' USING ERRCODE='42501';
  END IF;
  PERFORM control.check_writer(w);
  IF TG_TABLE_NAME='sync_head' AND TG_OP='UPDATE' THEN
    IF (to_jsonb(OLD)-'boot_id')=(to_jsonb(NEW)-'boot_id') THEN RETURN NEW; END IF;
  END IF;
  IF NOT control.allowed(w,ARRAY['import']) THEN
    UPDATE control.authority SET first_write_at=clock_timestamp()
      WHERE wid=w AND phase='RUST_ACTIVE' AND first_write_at IS NULL;
  END IF;
  IF TG_OP='DELETE' THEN RETURN OLD; END IF;
  RETURN NEW;
END $$;
CREATE FUNCTION control.guard(t regclass) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
  EXECUTE format('CREATE TRIGGER guard_write BEFORE INSERT OR UPDATE OR DELETE ON %s
     FOR EACH ROW EXECUTE FUNCTION app.guard_write()',t);
END $$;
SELECT control.guard(c.oid::regclass) FROM pg_class c
  WHERE c.relnamespace='app'::regnamespace AND relkind='r';

-- Derived effects are suppressed only for a verified, unsealed import batch.
CREATE FUNCTION app.importing(w uuid) RETURNS boolean LANGUAGE plpgsql AS $$
BEGIN
  IF NOT control.allowed(w,ARRAY['import']) THEN RETURN false; END IF;
  PERFORM control.check_writer(w);
  RETURN true;
END $$;
CREATE FUNCTION app.emit(w uuid,k text,ms bigint) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE s bigint;
BEGIN
  UPDATE app.sync_head SET cursor_value=cursor_value+1,revision=revision+1
    WHERE wid=w RETURNING cursor_value INTO STRICT s;
  INSERT INTO app.sync_event(wid,seq,kind,created_ms) VALUES(w,s,k,ms);
  RETURN s;
END $$;
CREATE FUNCTION app.state_event() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE w uuid:=CASE WHEN TG_OP='DELETE' THEN OLD.wid ELSE NEW.wid END;
BEGIN
  IF NOT app.importing(w) THEN
    PERFORM app.emit(w,'state',floor(extract(epoch FROM clock_timestamp())*1000)::bigint);
  END IF;
  RETURN NULL;
END $$;
CREATE FUNCTION app.privacy_event() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE w uuid:=CASE WHEN TG_OP='DELETE' THEN OLD.wid ELSE NEW.wid END;
BEGIN
  IF NOT app.importing(w) THEN
    UPDATE app.sync_head SET privacy_epoch=privacy_epoch+1 WHERE wid=w;
    IF NOT FOUND THEN RAISE EXCEPTION 'missing sync head'; END IF;
  END IF;
  RETURN NULL;
END $$;
-- On tables with removals, replace the ordinary state trigger for those
-- operations. An event and its removed ID must refer to the same cursor.
CREATE FUNCTION app.removed_event() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE s bigint;
BEGIN
  IF NOT app.importing(OLD.wid) THEN
    s:=app.emit(OLD.wid,'state',floor(extract(epoch FROM clock_timestamp())*1000)::bigint);
    INSERT INTO app.removal(wid,seq,kind,removed_id) VALUES(OLD.wid,s,TG_ARGV[0],OLD.id);
  END IF;
  RETURN NULL;
END $$;
-- An uncertain delivery cannot be made sendable by an ordinary update.
CREATE FUNCTION app.guard_effect() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF (OLD.effect_key,OLD.kind,OLD.payload_ref) IS DISTINCT FROM (NEW.effect_key,NEW.kind,NEW.payload_ref)
    OR NOT ((OLD.state='ready' AND NEW.state IN ('claimed','cancelled'))
         OR (OLD.state='claimed' AND NEW.state IN ('sending','ready','cancelled'))
         OR (OLD.state='sending' AND NEW.state IN ('sent','unknown','failed'))) THEN
    RAISE EXCEPTION 'invalid delivery transition' USING ERRCODE='42501';
  END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER guard_effect BEFORE UPDATE ON app.outbox FOR EACH ROW EXECUTE FUNCTION app.guard_effect();

CREATE FUNCTION app.immutable() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  RAISE EXCEPTION 'immutable' USING ERRCODE='42501';
END $$;
CREATE TRIGGER receipt_immutable BEFORE UPDATE OR DELETE ON app.input_receipt
  FOR EACH ROW EXECUTE FUNCTION app.immutable();
CREATE TRIGGER inbound_immutable BEFORE UPDATE OR DELETE ON app.inbound_receipt
  FOR EACH ROW EXECUTE FUNCTION app.immutable();
CREATE TRIGGER preferences_state AFTER INSERT OR UPDATE ON app.user_preferences
  FOR EACH ROW EXECUTE FUNCTION app.state_event();

-- Grant only to pre-created, unprivileged logins. No global role creation or
-- membership changes in migrations. Re-run for future domain tables.
CREATE FUNCTION control.provision(w uuid,login_role name,p text) RETURNS void LANGUAGE plpgsql AS $$
DECLARE r pg_roles; grants text;
BEGIN
  SELECT * INTO STRICT r FROM pg_roles WHERE rolname=login_role;
  IF r.rolsuper OR r.rolbypassrls OR r.rolcreatedb OR r.rolcreaterole OR r.rolreplication OR
     EXISTS(SELECT 1 FROM pg_auth_members WHERE member=r.oid) OR
     EXISTS(SELECT 1 FROM pg_class WHERE relowner=r.oid) OR
     EXISTS(SELECT 1 FROM pg_namespace WHERE nspowner=r.oid OR has_schema_privilege(r.oid,oid,'CREATE')) OR
     has_database_privilege(r.oid,current_database(),'CREATE') OR
     (p<>'import' AND has_database_privilege(r.oid,current_database(),'TEMP')) OR
     EXISTS(SELECT 1 FROM pg_class WHERE relnamespace IN ('control'::regnamespace,'app'::regnamespace)
            AND relkind='r' AND has_table_privilege(r.oid,oid,'TRUNCATE'))
  THEN RAISE EXCEPTION 'privileged role'; END IF;
  INSERT INTO control.principal VALUES(login_role,r.oid,w,p)
    ON CONFLICT(login) DO UPDATE SET role_oid=excluded.role_oid
      WHERE principal.wid=w AND principal.purpose=p AND principal.role_oid=excluded.role_oid;
  IF NOT FOUND THEN RAISE EXCEPTION 'role pinned'; END IF;
  EXECUTE format('GRANT USAGE ON SCHEMA app,control TO %I',login_role);
  EXECUTE format('GRANT EXECUTE ON FUNCTION control.allowed,control.check_read,app.current_wid TO %I',login_role);
  IF p IN ('runtime','edge') THEN
    EXECUTE format('GRANT EXECUTE ON FUNCTION control.bind_writer,control.claim,control.renew,control.check_writer,
      app.importing,app.emit TO %I',login_role);
  END IF;
  IF p='edge' THEN
    EXECUTE format('GRANT SELECT,INSERT,UPDATE,DELETE ON control.identity,control.revocation,
      control.route,control.shared_receipt,control.edge_head TO %I',login_role);
  ELSE
    grants:=CASE p WHEN 'runtime' THEN 'SELECT,INSERT,UPDATE,DELETE' WHEN 'import' THEN 'SELECT,INSERT' ELSE 'SELECT' END;
    EXECUTE format('GRANT %s ON ALL TABLES IN SCHEMA app TO %I',grants,login_role);
    IF p='runtime' THEN
      EXECUTE format('REVOKE UPDATE,DELETE ON app.input_receipt,app.inbound_receipt FROM %I',login_role);
      EXECUTE format('REVOKE DELETE ON app.outbox FROM %I',login_role);
    ELSIF p='import' THEN
      EXECUTE format('GRANT TEMPORARY ON DATABASE %I TO %I',current_database(),login_role);
      EXECUTE format('GRANT EXECUTE ON FUNCTION control.check_writer,app.importing,control.start_batch,
        control.bind_batch,control.finish_batch TO %I',login_role);
      EXECUTE format('GRANT SELECT,INSERT ON control.import_chunk,control.import_watermark TO %I',login_role);
    END IF;
  END IF;
END $$;
REVOKE EXECUTE ON ALL FUNCTIONS IN SCHEMA control,app FROM PUBLIC;
