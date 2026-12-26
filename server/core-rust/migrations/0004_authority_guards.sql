-- Renewal takes KEY SHARE on authority and writes only lease. First writers
-- take NO KEY UPDATE upfront. Both block takeover/freeze but not each other.
CREATE FUNCTION control.valid_lease(w uuid,b uuid,e bigint) RETURNS boolean
LANGUAGE sql VOLATILE SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
  SELECT EXISTS(SELECT FROM control.lease WHERE wid=w AND boot=b AND epoch=e AND lease_until>clock_timestamp())
$$;

CREATE FUNCTION control.check_read(c uuid,n bigint,b uuid) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE w uuid:=app.current_wid();
BEGIN
  IF NOT EXISTS(SELECT FROM control.authority a WHERE a.wid=w AND a.cut_id=c AND a.cut_epoch=n AND
    ((a.phase='RUST_ACTIVE' AND a.owner_boot=b AND control.valid_lease(w,b,a.epoch) AND control.allowed(w,ARRAY['runtime','edge'])) OR
     (a.phase IN ('SHADOW','RUST_ACTIVE') AND control.allowed(w,ARRAY['shadow']))))
  THEN RAISE EXCEPTION 'inactive' USING ERRCODE='P7001'; END IF;
END $$;

CREATE FUNCTION control.validate(c uuid,n bigint,b uuid,e bigint) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE w uuid:=app.current_wid();
BEGIN
  IF NOT control.allowed(w,ARRAY['runtime','edge']) OR NOT EXISTS(
    SELECT FROM control.authority WHERE wid=w AND phase='RUST_ACTIVE' AND cut_id=c AND cut_epoch=n
      AND owner_boot=b AND epoch=e AND control.valid_lease(w,b,e))
  THEN RAISE EXCEPTION 'stale' USING ERRCODE='P7001'; END IF;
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

-- Controller only. Take the same exclusive lock before changing cut or epoch.
CREATE FUNCTION control.freeze(w uuid,c uuid,n bigint) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
  PERFORM 1 FROM control.authority WHERE wid=w AND cut_id=c AND cut_epoch=n FOR UPDATE;
  IF NOT FOUND THEN RAISE EXCEPTION 'stale' USING ERRCODE='P7001'; END IF;
  UPDATE control.authority SET phase='FROZEN',owner_boot=NULL WHERE wid=w;
  DELETE FROM control.lease WHERE wid=w;
END $$;

CREATE FUNCTION control.renew(c uuid,n bigint,b uuid,e bigint) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE w uuid:=app.current_wid();
BEGIN
  IF NOT control.allowed(w,ARRAY['runtime','edge']) THEN RAISE EXCEPTION 'denied' USING ERRCODE='42501'; END IF;
  PERFORM 1 FROM control.authority WHERE wid=w AND cut_id=c AND cut_epoch=n AND phase='RUST_ACTIVE'
     AND owner_boot=b AND epoch=e FOR KEY SHARE;
  IF NOT FOUND THEN RAISE EXCEPTION 'stale' USING ERRCODE='P7001'; END IF;
  PERFORM 1 FROM control.lease WHERE wid=w FOR UPDATE;
  UPDATE control.lease SET lease_until=clock_timestamp()+interval '15 seconds'
   WHERE wid=w AND boot=b AND epoch=e AND lease_until>clock_timestamp();
  IF NOT FOUND THEN RAISE EXCEPTION 'stale' USING ERRCODE='P7001'; END IF;
END $$;

CREATE FUNCTION control.check_writer(w uuid) RETURNS void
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
    AND control.valid_lease(w,a.owner_boot,a.epoch) THEN RETURN;
  END IF;
  RAISE EXCEPTION 'stale' USING ERRCODE='P7001';
END $$;

CREATE FUNCTION control.bind_writer(c uuid,n bigint,b uuid,e bigint) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
BEGIN
  PERFORM set_config('app.cut_id',c::text,true),set_config('app.cut_epoch',n::text,true),
          set_config('app.boot',b::text,true),set_config('app.epoch',e::text,true);
  PERFORM control.check_writer(app.current_wid());
END $$;

CREATE FUNCTION app.guard_write() RETURNS trigger LANGUAGE plpgsql
SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
BEGIN
  PERFORM control.check_writer(app.current_wid());
  RETURN NULL;
END $$;

-- A zero-row recovery query or a boot-only change is not a business write.
CREATE FUNCTION app.mark_first() RETURNS trigger LANGUAGE plpgsql
SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE w uuid:=app.current_wid();
BEGIN
  IF EXISTS(SELECT FROM control.authority WHERE wid=w AND first_write_at IS NULL AND phase='RUST_ACTIVE')
     AND EXISTS(SELECT FROM changed) THEN
    IF TG_TABLE_SCHEMA='app' AND TG_TABLE_NAME='sync_head' AND TG_OP='UPDATE' THEN
      IF NOT EXISTS(SELECT 1 FROM changed n JOIN previous o USING(wid)
                    WHERE (to_jsonb(n)-'boot_id')<>(to_jsonb(o)-'boot_id')) THEN RETURN NULL; END IF;
    END IF;
    UPDATE control.authority SET first_write_at=clock_timestamp() WHERE wid=w AND first_write_at IS NULL;
  END IF;
  RETURN NULL;
END $$;
CREATE FUNCTION app.guard_wid() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF OLD.wid IS DISTINCT FROM NEW.wid THEN RAISE EXCEPTION 'wid immutable' USING ERRCODE='42501'; END IF;
  RETURN NEW;
END $$;
CREATE FUNCTION control.guard(t regclass) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
  EXECUTE format('CREATE TRIGGER guard_write BEFORE INSERT OR UPDATE OR DELETE ON %s
     FOR EACH STATEMENT EXECUTE FUNCTION app.guard_write()',t);
  EXECUTE format('CREATE TRIGGER guard_wid BEFORE UPDATE OF wid ON %s FOR EACH ROW EXECUTE FUNCTION app.guard_wid()',t);
  EXECUTE format('CREATE TRIGGER first_insert AFTER INSERT ON %s REFERENCING NEW TABLE AS changed
     FOR EACH STATEMENT EXECUTE FUNCTION app.mark_first()',t);
  EXECUTE format('CREATE TRIGGER first_update AFTER UPDATE ON %s REFERENCING NEW TABLE AS changed OLD TABLE AS previous
     FOR EACH STATEMENT EXECUTE FUNCTION app.mark_first()',t);
  EXECUTE format('CREATE TRIGGER first_delete AFTER DELETE ON %s REFERENCING OLD TABLE AS changed
     FOR EACH STATEMENT EXECUTE FUNCTION app.mark_first()',t);
END $$;
SELECT control.guard(c.oid::regclass) FROM pg_class c
  WHERE c.relnamespace='app'::regnamespace AND relkind='r';

-- The queue is private to the transaction. Deferred delivery also covers
-- direct DML. No sync_head lock is taken while acquiring business locks.
CREATE TABLE control.pending_sync (
  xid xid8, wid uuid, state_ms bigint, privacy boolean NOT NULL DEFAULT false,
  removed jsonb NOT NULL DEFAULT '[]', events jsonb NOT NULL DEFAULT '[]',
  PRIMARY KEY(xid,wid)
);
CREATE FUNCTION app.importing(w uuid) RETURNS boolean LANGUAGE sql STABLE AS $$
  SELECT control.allowed(w,ARRAY['import'])
$$;

CREATE FUNCTION app.emit(w uuid,k text,ms bigint) RETURNS void LANGUAGE plpgsql
SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
BEGIN
  IF w IS DISTINCT FROM app.current_wid() OR NOT control.allowed(w,ARRAY['runtime']) OR k='' OR k IS NULL OR ms IS NULL
    THEN RAISE EXCEPTION 'denied' USING ERRCODE='42501'; END IF;
  IF k='state' THEN
    INSERT INTO control.pending_sync(xid,wid,state_ms) VALUES(pg_current_xact_id(),w,ms)
      ON CONFLICT(xid,wid) DO UPDATE SET state_ms=ms WHERE pending_sync.state_ms IS NULL;
  ELSE
    INSERT INTO control.pending_sync(xid,wid,events)
      VALUES(pg_current_xact_id(),w,jsonb_build_array(jsonb_build_object('kind',k,'ms',ms)))
      ON CONFLICT(xid,wid) DO UPDATE SET events=pending_sync.events||excluded.events;
  END IF;
END $$;

CREATE FUNCTION app.state_event() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE w uuid:=app.current_wid();
BEGIN
  IF TG_LEVEL='STATEMENT' THEN
    IF NOT EXISTS(SELECT FROM changed) THEN RETURN NULL; END IF;
  END IF;
  IF NOT app.importing(w) THEN
    PERFORM app.emit(w,'state',floor(extract(epoch FROM clock_timestamp())*1000)::bigint);
  END IF;
  RETURN NULL;
END $$;
CREATE FUNCTION app.privacy_event() RETURNS trigger LANGUAGE plpgsql
SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE w uuid:=app.current_wid();
BEGIN
  IF NOT app.importing(w) THEN
    INSERT INTO control.pending_sync(xid,wid,privacy) VALUES(pg_current_xact_id(),w,true)
      ON CONFLICT(xid,wid) DO UPDATE SET privacy=true WHERE NOT pending_sync.privacy;
  END IF;
  RETURN NULL;
END $$;
CREATE FUNCTION app.removed_event() RETURNS trigger LANGUAGE plpgsql
SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
BEGIN
  IF NOT app.importing(OLD.wid) THEN
    INSERT INTO control.pending_sync(xid,wid,state_ms,privacy,removed) VALUES(
      pg_current_xact_id(),OLD.wid,floor(extract(epoch FROM clock_timestamp())*1000)::bigint,true,
      jsonb_build_array(jsonb_build_object('kind',TG_ARGV[0],'id',OLD.id)))
      ON CONFLICT(xid,wid) DO UPDATE SET state_ms=coalesce(pending_sync.state_ms,excluded.state_ms),
        privacy=true,removed=pending_sync.removed||excluded.removed;
  END IF;
  RETURN NULL;
END $$;

CREATE FUNCTION control.flush_sync() RETURNS trigger LANGUAGE plpgsql
SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE p control.pending_sync; s bigint; privacy bigint; n bigint;
BEGIN
  DELETE FROM control.pending_sync WHERE xid=NEW.xid AND wid=NEW.wid RETURNING * INTO STRICT p;
  n:=jsonb_array_length(p.events)+(p.state_ms IS NOT NULL)::int;
  UPDATE app.sync_head SET cursor_value=cursor_value+n,revision=revision+n,
    privacy_epoch=privacy_epoch+p.privacy::int WHERE wid=p.wid RETURNING cursor_value,privacy_epoch INTO STRICT s,privacy;
  INSERT INTO app.sync_event(wid,seq,kind,created_ms)
    SELECT p.wid,s-n+ord,item->>'kind',(item->>'ms')::bigint
    FROM jsonb_array_elements(p.events) WITH ORDINALITY e(item,ord);
  IF p.state_ms IS NOT NULL THEN
    INSERT INTO app.sync_event VALUES(p.wid,s,'state',p.state_ms);
    INSERT INTO app.removal(wid,seq,kind,removed_id,privacy_epoch)
      SELECT DISTINCT p.wid,s,item->>'kind',item->>'id',privacy FROM jsonb_array_elements(p.removed) item;
  END IF;
  RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER flush_sync AFTER INSERT ON control.pending_sync DEFERRABLE INITIALLY DEFERRED
  FOR EACH ROW EXECUTE FUNCTION control.flush_sync();

-- Only reconcile_effect can create the audit record authorizing this exact
-- transition in this transaction. There is no general unknown -> ready edge.
CREATE TABLE control.effect_decision (
  wid uuid, effect_key text, attempt_id uuid, decided_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  actor text NOT NULL CHECK(btrim(actor)<>''), evidence text NOT NULL CHECK(btrim(evidence)<>''),
  decision text NOT NULL CHECK(decision IN ('sent','failed','ready')), receipt_ref text,
  xid xid8 NOT NULL DEFAULT pg_current_xact_id(), PRIMARY KEY(wid,effect_key,attempt_id)
);
CREATE FUNCTION control.reconcile_effect(k text,a uuid,operator_id text,proof text,result text,receipt text)
RETURNS void LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE w uuid:=app.current_wid();
BEGIN
  PERFORM control.check_writer(w);
  IF NOT control.allowed(w,ARRAY['runtime']) OR (result='sent') IS DISTINCT FROM (receipt IS NOT NULL)
    THEN RAISE EXCEPTION 'invalid decision' USING ERRCODE='42501'; END IF;
  PERFORM 1 FROM app.outbox WHERE wid=w AND effect_key=k AND attempt_id=a AND state='unknown' FOR UPDATE;
  IF NOT FOUND THEN RAISE EXCEPTION 'changed' USING ERRCODE='23505'; END IF;
  INSERT INTO control.effect_decision(wid,effect_key,attempt_id,actor,evidence,decision,receipt_ref)
    VALUES(w,k,a,operator_id,proof,result,receipt);
  UPDATE app.outbox SET state=result,receipt_ref=receipt,
    claim_epoch=CASE WHEN result<>'ready' THEN claim_epoch END,
    attempt_id=CASE WHEN result<>'ready' THEN attempt_id END,
    due_at=CASE WHEN result='ready' THEN clock_timestamp()+interval '1 second' ELSE due_at END
    WHERE wid=w AND effect_key=k;
END $$;
CREATE FUNCTION app.guard_effect() RETURNS trigger LANGUAGE plpgsql
SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
BEGIN
  IF (OLD.effect_key,OLD.kind,OLD.payload_ref) IS DISTINCT FROM (NEW.effect_key,NEW.kind,NEW.payload_ref)
    OR NEW.attempts<>OLD.attempts+(NEW.state='sending')::int
    OR (OLD.state<>'ready' AND NEW.state<>'ready' AND
      (OLD.attempt_id,OLD.claim_epoch) IS DISTINCT FROM (NEW.attempt_id,NEW.claim_epoch))
    OR NOT ((OLD.state='ready' AND NEW.state IN ('claimed','cancelled'))
         OR (OLD.state='claimed' AND NEW.state IN ('sending','ready','cancelled'))
         OR (OLD.state='sending' AND NEW.state IN ('sent','unknown','failed','ready'))
         OR (OLD.state='unknown' AND EXISTS(SELECT FROM control.effect_decision d
              WHERE d.wid=OLD.wid AND d.effect_key=OLD.effect_key AND d.attempt_id=OLD.attempt_id
              AND d.decision=NEW.state AND d.xid=pg_current_xact_id()))) THEN
    RAISE EXCEPTION 'invalid delivery transition' USING ERRCODE='42501';
  END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER guard_effect BEFORE UPDATE ON app.outbox FOR EACH ROW EXECUTE FUNCTION app.guard_effect();

CREATE FUNCTION app.immutable() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  RAISE EXCEPTION 'immutable' USING ERRCODE='42501';
END $$;
CREATE FUNCTION app.fill_task() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF TG_OP='UPDATE' AND OLD.task_id IS NULL AND NEW.task_id IS NOT NULL AND
      (to_jsonb(NEW)-'task_id'-'bot_id')=(to_jsonb(OLD)-'task_id'-'bot_id') THEN RETURN NEW; END IF;
  RAISE EXCEPTION 'immutable' USING ERRCODE='42501';
END $$;
CREATE TRIGGER receipt_immutable BEFORE UPDATE OR DELETE ON app.input_receipt
  FOR EACH ROW EXECUTE FUNCTION app.fill_task();
CREATE TRIGGER inbound_immutable BEFORE UPDATE OR DELETE ON app.inbound_receipt
  FOR EACH ROW EXECUTE FUNCTION app.immutable();
CREATE TRIGGER preferences_insert AFTER INSERT ON app.user_preferences REFERENCING NEW TABLE AS changed
  FOR EACH STATEMENT EXECUTE FUNCTION app.state_event();
CREATE TRIGGER preferences_update AFTER UPDATE ON app.user_preferences REFERENCING NEW TABLE AS changed
  FOR EACH STATEMENT EXECUTE FUNCTION app.state_event();

-- Grant only to pre-created, unprivileged logins. No global role creation or
-- membership changes in migrations. Re-run for future domain tables.
CREATE FUNCTION control.provision(w uuid,login_role name,p text) RETURNS void LANGUAGE plpgsql AS $$
DECLARE r pg_roles; grants text;
BEGIN
  SELECT * INTO STRICT r FROM pg_roles WHERE rolname=login_role;
  IF r.rolsuper OR r.rolbypassrls OR r.rolcreatedb OR r.rolcreaterole OR r.rolreplication OR
     r.rolconfig IS NOT NULL OR EXISTS(SELECT FROM pg_db_role_setting WHERE setrole=r.oid) OR
     EXISTS(SELECT FROM pg_proc WHERE proowner=r.oid) OR EXISTS(SELECT FROM pg_database WHERE datdba=r.oid) OR
     EXISTS(SELECT 1 FROM pg_auth_members WHERE member=r.oid) OR
     EXISTS(SELECT 1 FROM pg_class WHERE relowner=r.oid) OR
     EXISTS(SELECT 1 FROM pg_namespace WHERE nspowner=r.oid OR has_schema_privilege(r.oid,oid,'CREATE')) OR
     has_database_privilege(r.oid,current_database(),'CREATE') OR
     (p<>'import' AND has_database_privilege(r.oid,current_database(),'TEMP')) OR
     EXISTS(SELECT 1 FROM pg_class WHERE relnamespace IN ('control'::regnamespace,'app'::regnamespace)
            AND relkind IN ('r','p') AND has_table_privilege(r.oid,oid,'TRUNCATE'))
  THEN RAISE EXCEPTION 'privileged role'; END IF;
  INSERT INTO control.principal VALUES(login_role,r.oid,w,p)
    ON CONFLICT(login) DO UPDATE SET role_oid=excluded.role_oid
      WHERE principal.wid=w AND principal.purpose=p AND principal.role_oid=excluded.role_oid;
  IF NOT FOUND THEN RAISE EXCEPTION 'role pinned'; END IF;
  EXECUTE format('GRANT USAGE ON SCHEMA app,control TO %I',login_role);
  EXECUTE format('GRANT EXECUTE ON FUNCTION control.allowed,control.check_read,app.current_wid TO %I',login_role);
  IF p IN ('runtime','edge') THEN
    EXECUTE format('GRANT EXECUTE ON FUNCTION control.import_open,control.bind_writer,control.claim,control.renew,control.validate,control.check_writer,
      app.importing,app.emit TO %I',login_role);
  END IF;
  IF p='edge' THEN
    EXECUTE format('GRANT SELECT,INSERT,UPDATE,DELETE ON control.identity,control.route,control.edge_head TO %I',login_role);
    EXECUTE format('GRANT SELECT,INSERT ON control.revocation,control.shared_receipt TO %I',login_role);
    EXECUTE format('GRANT UPDATE(state) ON control.shared_receipt TO %I',login_role);
    EXECUTE format('REVOKE DELETE ON control.revocation,control.shared_receipt FROM %I',login_role);
    EXECUTE format('REVOKE UPDATE ON control.revocation FROM %I',login_role);
  ELSE
    grants:=CASE p WHEN 'runtime' THEN 'SELECT,INSERT,UPDATE,DELETE' WHEN 'import' THEN 'SELECT,INSERT' ELSE 'SELECT' END;
    EXECUTE format('GRANT %s ON ALL TABLES IN SCHEMA app TO %I',grants,login_role);
    IF p='runtime' THEN
      EXECUTE format('REVOKE UPDATE,DELETE ON app.input_receipt,app.inbound_receipt FROM %I',login_role);
      EXECUTE format('GRANT UPDATE(task_id) ON app.input_receipt TO %I',login_role);
      EXECUTE format('GRANT EXECUTE ON FUNCTION control.reconcile_effect TO %I',login_role);
      EXECUTE format('REVOKE DELETE ON app.outbox FROM %I',login_role);
    ELSIF p='import' THEN
      EXECUTE format('GRANT TEMPORARY ON DATABASE %I TO %I',current_database(),login_role);
      EXECUTE format('GRANT EXECUTE ON FUNCTION control.check_writer,app.importing,control.start_batch,
        control.bind_batch,control.finish_batch TO %I',login_role);
      EXECUTE format('GRANT SELECT,INSERT ON control.identity,control.route,control.revocation,control.shared_receipt,control.edge_head TO %I',login_role);
      EXECUTE format('GRANT EXECUTE ON FUNCTION control.import_open TO %I',login_role);
      EXECUTE format('GRANT SELECT,INSERT ON control.import_chunk,control.import_watermark TO %I',login_role);
    END IF;
  END IF;
END $$;
REVOKE EXECUTE ON ALL FUNCTIONS IN SCHEMA control,app FROM PUBLIC;
