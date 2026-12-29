-- NULL marks an imported route. A durable pending route is a retry of an
-- already authorized signup, never permission to allocate another workspace.
ALTER TABLE control.account_route ADD COLUMN signup_state text
  CHECK (signup_state IN ('pending','ready'));

-- Only the migration owner can write workspace metadata. This ticket exists
-- solely between the fresh INSERT and the end of seed_unified_workspace.
-- Unlike a custom GUC, the caller cannot manufacture it. Keep FORCE RLS,
-- guard_write, the real writer lease, FKs and deferred sync triggers enabled.
ALTER TABLE control.workspace ADD COLUMN signup_seed_xid xid8;

CREATE OR REPLACE FUNCTION control.allowed(w uuid, purposes text[]) RETURNS boolean
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
  SELECT EXISTS(
    SELECT 1 FROM control.principal p
    JOIN pg_catalog.pg_roles r ON r.oid = p.role_oid
    JOIN control.workspace x ON x.wid = p.wid
    WHERE p.login = session_user AND r.rolname = session_user
      AND p.wid = w AND x.status = 'active' AND p.purpose = ANY(purposes)
  ) OR EXISTS(
    SELECT 1 FROM control.shared_principal sp
    JOIN pg_catalog.pg_roles r ON r.oid = sp.role_oid
    JOIN control.workspace x ON x.wid = sp.wid
    WHERE sp.login = session_user AND r.rolname = session_user
      AND sp.wid = w AND x.status = 'active' AND x.legacy_key <> 'edge'
      AND sp.purpose = ANY(purposes)
  ) OR ('runtime' = ANY(purposes) AND EXISTS(
    SELECT FROM control.workspace x
    JOIN control.principal p ON p.login=session_user AND p.purpose='edge'
    JOIN pg_catalog.pg_roles r ON r.oid=p.role_oid AND r.rolname=session_user
    WHERE x.wid=w AND x.legacy_key='unified:' || w::text AND x.status='active'
      AND x.signup_seed_xid=pg_current_xact_id_if_assigned()
  ))
$$;
REVOKE ALL ON FUNCTION control.allowed(uuid,text[]) FROM PUBLIC;

-- The function-local settings restore the caller's entire G writer fence
-- on return, including on an error. Never leave a W lease for the host to
-- wait out. No application-controlled SQL runs in this scope.
CREATE FUNCTION control.seed_unified_workspace(w uuid, c uuid, n bigint) RETURNS void
LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp
SET app.wid = '' SET app.cut_id = '' SET app.cut_epoch = ''
SET app.boot = '' SET app.epoch = '' AS $$
DECLARE b uuid := gen_random_uuid(); e bigint;
BEGIN
  PERFORM set_config('app.wid',w::text,true);
  e := control.claim(c,n,b);
  PERFORM control.bind_writer(c,n,b,e);
  INSERT INTO app.sync_head(wid) VALUES(w);
  INSERT INTO app.users(wid,id,status) VALUES(w,'local-owner','active');
  INSERT INTO app.memberships(wid,workspace_id,user_id,status)
    VALUES(w,'personal','local-owner','active');
  -- app.memberships emits a state event. Flush it while W is still bound.
  SET CONSTRAINTS control.flush_sync IMMEDIATE;
  SET CONSTRAINTS control.flush_sync DEFERRED;
  DELETE FROM control.lease WHERE wid=w AND boot=b AND epoch=e;
  UPDATE control.authority SET owner_boot=NULL WHERE wid=w AND owner_boot=b AND epoch=e;
  UPDATE control.workspace SET signup_seed_xid=NULL
    WHERE wid=w AND signup_seed_xid=pg_current_xact_id();
  IF NOT FOUND THEN RAISE EXCEPTION 'missing seed ticket' USING ERRCODE='42501'; END IF;
END $$;
REVOKE ALL ON FUNCTION control.seed_unified_workspace(uuid,uuid,bigint) FROM PUBLIC;

CREATE FUNCTION control.provision_unified_signup(
  g uuid, iss text, sub text, mail_hash text, runtime_login text,
  c uuid, n bigint, display text, provider_version bigint
) RETURNS uuid
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
  w uuid;
  public_id text;
  at_ms bigint := floor(extract(epoch FROM clock_timestamp())*1000)::bigint;
BEGIN
  IF g IS DISTINCT FROM app.current_wid() OR NOT control.allowed(g,ARRAY['edge'])
     OR iss IS NULL OR iss='' OR sub IS NULL OR btrim(sub)='' OR length(sub)>200
     OR sub ~ '[[:cntrl:]]' OR (mail_hash IS NOT NULL AND mail_hash !~ '^[a-f0-9]{64}$')
     OR runtime_login IS NULL OR octet_length(runtime_login) NOT BETWEEN 1 AND 63
     OR c IS NULL OR c IN (g,'00000000-0000-0000-0000-000000000000')
     OR n IS NULL OR n<=0 OR display IS NULL OR length(btrim(display)) NOT BETWEEN 1 AND 160
  THEN RAISE EXCEPTION 'invalid signup' USING ERRCODE='42501'; END IF;
  PERFORM control.check_writer(g);
  SELECT x.public_core_id INTO public_id FROM control.workspace x
    JOIN control.identity_provider p ON p.wid=x.wid AND p.id=1
    WHERE x.wid=g AND x.legacy_key='edge' AND x.status='active'
      AND p.connected AND p.base_url=iss AND p.version=provider_version
    FOR SHARE OF x,p;
  IF NOT FOUND THEN RAISE EXCEPTION 'inactive edge' USING ERRCODE='42501'; END IF;

  -- Same subject mutex as the preallocated signup slots. Check tombstones
  -- before returning even a disabled binding, and never revive or rebind it.
  PERFORM pg_advisory_xact_lock(hashtextextended('signup_subject:' || sub,0));
  -- The regular deletion path does not take the signup mutex. Serialize
  -- with its append-only tombstone INSERT even when the subject is absent.
  LOCK TABLE control.deleted_subjects IN SHARE MODE;
  IF EXISTS(SELECT FROM control.deleted_subjects d
            WHERE d.wid=g AND d.issuer=iss AND d.subject=sub)
     OR EXISTS(SELECT FROM control.signup_subject_registry s
               WHERE s.issuer=iss AND s.subject=sub AND s.origin='deleted_subject')
  THEN RAISE EXCEPTION 'deleted subject' USING ERRCODE='42501'; END IF;
  SELECT a.account_wid INTO w FROM control.account_route a
    WHERE a.wid=g AND a.issuer=iss AND a.subject=sub FOR UPDATE;
  IF FOUND THEN RETURN w; END IF;
  IF EXISTS(SELECT FROM control.signup_subject_registry s WHERE s.issuer=iss AND s.subject=sub)
  THEN RAISE EXCEPTION 'existing identity' USING ERRCODE='42501'; END IF;

  -- Only extend a pre-existing, OID-pinned shared runtime. 1004 rechecks
  -- its full unprivileged-role policy under the same principal mutex.
  PERFORM pg_advisory_xact_lock(hashtextextended('control.principal_mutex',0));
  PERFORM 1 FROM control.shared_principal sp
    JOIN pg_catalog.pg_roles r ON r.oid=sp.role_oid AND r.rolname=sp.login
    JOIN control.workspace x ON x.wid=sp.wid AND x.status='active' AND x.legacy_key<>'edge'
    WHERE sp.login=runtime_login::name AND sp.purpose='runtime' AND r.rolcanlogin
    LIMIT 1 FOR SHARE OF sp,x;
  IF NOT FOUND THEN RAISE EXCEPTION 'invalid shared runtime' USING ERRCODE='42501'; END IF;
  PERFORM control.check_writer(g);
  w := gen_random_uuid();
  INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id,status,signup_seed_xid)
    VALUES(w,'unified:' || w::text,gen_random_uuid()::text,public_id,'active',pg_current_xact_id());
  INSERT INTO control.authority(wid,phase,cut_id,cut_epoch) VALUES(w,'RUST_ACTIVE',c,n);
  PERFORM control.provision_shared(w,runtime_login::name);
  PERFORM control.seed_unified_workspace(w,c,n);
  PERFORM control.check_writer(g);
  INSERT INTO control.account_route(wid,issuer,subject,account_wid,target,state,route_epoch,
                                    email_sha256,updated_at,signup_state)
    VALUES(g,iss,sub,w,'W','active',1,mail_hash,at_ms,'pending');
  INSERT INTO control.users(wid,id,display_name,status,created_at)
    VALUES(g,'account:' || w::text,display,'active',at_ms);
  INSERT INTO control.signup_subject_registry(issuer,subject,wid,origin)
    VALUES(iss,sub,g,'signup_slot');
  RETURN w;
END $$;
REVOKE ALL ON FUNCTION control.provision_unified_signup FROM PUBLIC;

-- The signed W admin request selects only wid and epoch. Resolve the cut
-- and core id from the database, never from an HTTP body or file path.
CREATE FUNCTION control.unified_workspace_manifest(w uuid,n bigint)
RETURNS TABLE(cut_id uuid, workspace_core_id text, public_core_id text, can_initialize boolean)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
  SELECT a.cut_id,x.legacy_core_id,x.public_core_id,a.epoch=1 AND a.owner_boot IS NULL
  FROM control.workspace x JOIN control.authority a USING(wid)
  JOIN control.shared_principal sp USING(wid)
  JOIN pg_catalog.pg_roles r ON r.oid=sp.role_oid AND r.rolname=sp.login
  WHERE x.wid=w AND x.legacy_key='unified:' || w::text AND x.status='active'
    AND a.phase='RUST_ACTIVE' AND a.cut_epoch=n AND x.signup_seed_xid IS NULL
    AND sp.login=session_user AND sp.purpose='runtime' AND control.allowed(w,ARRAY['runtime'])
$$;
REVOKE ALL ON FUNCTION control.unified_workspace_manifest FROM PUBLIC;

CREATE FUNCTION control.grant_unified_signup() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
  IF TG_TABLE_NAME='principal' AND NEW.purpose='edge' THEN
    EXECUTE format('GRANT EXECUTE ON FUNCTION control.provision_unified_signup TO %I',NEW.login);
  ELSIF TG_TABLE_NAME='shared_principal' AND NEW.purpose='runtime' THEN
    EXECUTE format('GRANT EXECUTE ON FUNCTION control.unified_workspace_manifest TO %I',NEW.login);
  END IF;
  RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION control.grant_unified_signup() FROM PUBLIC;
CREATE TRIGGER grant_unified_signup AFTER INSERT OR UPDATE ON control.principal
  FOR EACH ROW EXECUTE FUNCTION control.grant_unified_signup();
CREATE TRIGGER grant_unified_manifest AFTER INSERT OR UPDATE ON control.shared_principal
  FOR EACH ROW EXECUTE FUNCTION control.grant_unified_signup();
DO $$
DECLARE p record;
BEGIN
  FOR p IN SELECT a.login FROM control.principal a
    JOIN pg_catalog.pg_roles r ON r.oid=a.role_oid AND r.rolname=a.login
    WHERE a.purpose='edge'
  LOOP
    EXECUTE format('GRANT EXECUTE ON FUNCTION control.provision_unified_signup TO %I',p.login);
  END LOOP;
  FOR p IN SELECT DISTINCT a.login FROM control.shared_principal a
    JOIN pg_catalog.pg_roles r ON r.oid=a.role_oid AND r.rolname=a.login
    WHERE a.purpose='runtime'
  LOOP
    EXECUTE format('GRANT EXECUTE ON FUNCTION control.unified_workspace_manifest TO %I',p.login);
  END LOOP;
END $$;
