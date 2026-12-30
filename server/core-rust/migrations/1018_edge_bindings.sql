-- Keep edge_head, including old rows and import ACLs, for older readers.
-- Match the functions, not trigger names (push_changed, Feishu transition
-- tables and the per-domain constraint triggers all used the same counter).
DO $$
DECLARE t record;
BEGIN
  FOR t IN
    SELECT tgrelid::regclass AS relation, tgname
    FROM pg_catalog.pg_trigger
    WHERE tgfoid IN ('control.edge_changed()'::regprocedure,
                     'control.feishu_statement_changed()'::regprocedure)
      AND NOT tgisinternal
    ORDER BY tgrelid, tgname
  LOOP
    EXECUTE format('DROP TRIGGER %I ON %s', t.tgname, t.relation);
  END LOOP;
END $$;
DROP FUNCTION control.edge_changed(), control.feishu_statement_changed();

-- Like principal and shared_principal, this is owner-managed metadata,
-- never a source of authorization. Both names and OIDs are unique across
-- the two maps. A stale OID is retained, never rebound by name on upgrade.
CREATE TABLE control.principal_binding (
  login name PRIMARY KEY,
  role_oid oid NOT NULL UNIQUE,
  shared boolean NOT NULL,
  UNIQUE (login, role_oid, shared)
);
REVOKE ALL ON control.principal_binding FROM PUBLIC;

-- Take the schema changes before reading either map. Only identical shared
-- pins can be combined. Conflicting historical data aborts the migration.
ALTER TABLE control.principal ADD COLUMN shared boolean NOT NULL DEFAULT false CHECK (NOT shared);
ALTER TABLE control.shared_principal ADD COLUMN shared boolean NOT NULL DEFAULT true CHECK (shared);
INSERT INTO control.principal_binding
  SELECT login,role_oid,false FROM control.principal
  UNION
  SELECT login,role_oid,true FROM control.shared_principal;
-- A disposable restore can rebind a dedicated role OID and its pin together.
ALTER TABLE control.principal ADD CONSTRAINT dedicated_binding
  FOREIGN KEY (login,role_oid,shared) REFERENCES control.principal_binding(login,role_oid,shared)
  DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE control.shared_principal ADD CONSTRAINT shared_binding
  FOREIGN KEY (login,role_oid,shared) REFERENCES control.principal_binding(login,role_oid,shared);

-- A concurrent change of legacy_key cannot turn a shared workspace into G.
ALTER TABLE control.workspace ADD COLUMN non_edge_wid uuid
  GENERATED ALWAYS AS (CASE WHEN legacy_key <> 'edge' THEN wid END) STORED UNIQUE;
ALTER TABLE control.shared_principal ADD CONSTRAINT shared_non_edge
  FOREIGN KEY (wid) REFERENCES control.workspace(non_edge_wid);

DROP TRIGGER guard_principal_not_shared ON control.principal;
DROP TRIGGER guard_shared_principal ON control.shared_principal;
DROP FUNCTION control.guard_principal_not_shared(), control.guard_shared_principal();

-- The temporary seed ticket belongs to the allocating transaction. Extending
-- an already provisioned runtime needs just the new mapping and FK checks.
-- Never create a new pin or rewrite shared catalog ACLs during a signup.
CREATE FUNCTION control.seeding_workspace(w uuid) RETURNS boolean
LANGUAGE sql STABLE SET search_path=pg_catalog,pg_temp AS $$
  SELECT EXISTS(SELECT FROM control.workspace
                WHERE wid=w AND signup_seed_xid=pg_current_xact_id_if_assigned())
$$;
REVOKE ALL ON FUNCTION control.seeding_workspace(uuid) FROM PUBLIC;

CREATE FUNCTION control.pin_principal() RETURNS trigger
LANGUAGE plpgsql SET search_path=pg_catalog,pg_temp AS $$
BEGIN
  IF NEW.shared AND EXISTS (
    SELECT FROM control.workspace WHERE wid=NEW.wid AND legacy_key='edge'
  ) THEN
    RAISE EXCEPTION 'invalid shared workspace' USING ERRCODE='42501';
  END IF;
  IF TG_OP='UPDATE' THEN
    IF (NEW.login,NEW.role_oid) = (OLD.login,OLD.role_oid) THEN RETURN NEW; END IF;
    IF NEW.shared OR NEW.login <> OLD.login OR NOT EXISTS (
      SELECT FROM pg_roles WHERE rolname=NEW.login AND oid=NEW.role_oid
    ) THEN RAISE EXCEPTION 'role pinned' USING ERRCODE='42501'; END IF;
    UPDATE control.principal_binding SET role_oid=NEW.role_oid
      WHERE login=OLD.login AND role_oid=OLD.role_oid AND NOT shared;
    IF NOT FOUND THEN RAISE EXCEPTION 'role pinned' USING ERRCODE='42501'; END IF;
    RETURN NEW;
  END IF;

  IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname=NEW.login AND oid=NEW.role_oid) THEN
    RAISE EXCEPTION 'role mismatch' USING ERRCODE='42501';
  END IF;
  -- Concurrent removal of the last two shared scopes may leave an unused
  -- pin if each remover still saw the other mapping. Reclaim only orphans
  -- that would conflict with this registration. FKs protect concurrent use.
  DELETE FROM control.principal_binding b
    WHERE (b.login=NEW.login OR b.role_oid=NEW.role_oid)
      AND (b.login,b.role_oid,b.shared)<>(NEW.login,NEW.role_oid,NEW.shared)
      AND NOT EXISTS (SELECT FROM control.principal WHERE login=b.login)
      AND NOT EXISTS (SELECT FROM control.shared_principal WHERE login=b.login);
  INSERT INTO control.principal_binding VALUES (NEW.login,NEW.role_oid,NEW.shared)
    ON CONFLICT DO NOTHING;
  IF NOT FOUND AND NOT EXISTS (
    SELECT FROM control.principal_binding
    WHERE login=NEW.login AND role_oid=NEW.role_oid AND shared=NEW.shared
  ) THEN RAISE EXCEPTION 'principal conflict' USING ERRCODE='42501'; END IF;
  RETURN NEW;
END $$;

CREATE FUNCTION control.unpin_principal() RETURNS trigger
LANGUAGE plpgsql SET search_path=pg_catalog,pg_temp AS $$
BEGIN
  DELETE FROM control.principal_binding b
    WHERE b.login=OLD.login AND b.role_oid=OLD.role_oid AND b.shared=OLD.shared
      AND NOT EXISTS (SELECT FROM control.shared_principal WHERE login=OLD.login)
      AND NOT EXISTS (SELECT FROM control.principal WHERE login=OLD.login);
  RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION control.pin_principal(), control.unpin_principal() FROM PUBLIC;
CREATE TRIGGER pin_principal BEFORE INSERT OR UPDATE ON control.principal
  FOR EACH ROW EXECUTE FUNCTION control.pin_principal();
CREATE TRIGGER pin_principal BEFORE INSERT OR UPDATE ON control.shared_principal
  FOR EACH ROW WHEN (NOT control.seeding_workspace(NEW.wid)) EXECUTE FUNCTION control.pin_principal();
CREATE TRIGGER unpin_principal AFTER DELETE ON control.principal
  FOR EACH ROW EXECUTE FUNCTION control.unpin_principal();
CREATE TRIGGER unpin_principal AFTER DELETE ON control.shared_principal
  FOR EACH ROW EXECUTE FUNCTION control.unpin_principal();

CREATE OR REPLACE TRIGGER grant_unified_manifest AFTER INSERT OR UPDATE ON control.shared_principal
  FOR EACH ROW WHEN (NOT control.seeding_workspace(NEW.wid))
  EXECUTE FUNCTION control.grant_unified_signup();
CREATE OR REPLACE TRIGGER grant_queue_retention_shared AFTER INSERT OR UPDATE ON control.shared_principal
  FOR EACH ROW WHEN (NOT control.seeding_workspace(NEW.wid))
  EXECUTE FUNCTION control.grant_queue_retention();
CREATE OR REPLACE TRIGGER grant_lease_release_shared AFTER INSERT OR UPDATE ON control.shared_principal
  FOR EACH ROW WHEN (NOT control.seeding_workspace(NEW.wid))
  EXECUTE FUNCTION control.grant_lease_release();
CREATE OR REPLACE TRIGGER grant_sync_publisher AFTER INSERT OR UPDATE ON control.shared_principal
  FOR EACH ROW WHEN (NOT control.seeding_workspace(NEW.wid))
  EXECUTE FUNCTION control.grant_sync_publisher();

-- One admission decision per issuer/subject, separate from 1000's possibly
-- many historical registry entries. As with the registry, only private
-- routines can change this cross-scope metadata. An assignment made by
-- self-provisioning pins the winning W, including while activation is pending.
CREATE TABLE control.signup_subject_state (
  issuer text COLLATE "C" NOT NULL,
  subject text COLLATE "C" NOT NULL,
  wid uuid NOT NULL REFERENCES control.workspace,
  signup_wid uuid,
  deleted boolean NOT NULL DEFAULT false,
  PRIMARY KEY (issuer,subject),
  UNIQUE (issuer,subject,deleted)
);
REVOKE ALL ON control.signup_subject_state FROM PUBLIC;

-- Do not silently miss historical rows under FORCE RLS. The migrator must
-- be able to read the complete inventory, just as for the legacy sequences.
-- Preserve old registry-only claims and prefer any tombstone over live data.
DO $$
DECLARE previous_rls text := current_setting('row_security');
BEGIN
  -- A forward-only site has no identity inventory. Do not perform a
  -- privileged scan on that site; nonempty heaps still require full access.
  IF pg_catalog.pg_relation_size('control.account_route'::regclass)=0
     AND pg_catalog.pg_relation_size('control.signup_subject_registry'::regclass)=0
     AND pg_catalog.pg_relation_size('control.deleted_subjects'::regclass)=0
     AND pg_catalog.pg_relation_size('control.external_identities'::regclass)=0
     AND pg_catalog.pg_relation_size('control.identity'::regclass)=0
  THEN RETURN; END IF;
  SET LOCAL row_security=off;
  IF EXISTS (
    SELECT FROM control.account_route WHERE signup_state IS NOT NULL
    GROUP BY issuer,subject HAVING count(*)>1
  ) THEN RAISE EXCEPTION 'ambiguous unified signup binding'; END IF;
  INSERT INTO control.signup_subject_state(issuer,subject,wid,deleted)
    SELECT issuer,subject,min(wid::text)::uuid,bool_or(deleted)
    FROM (
      SELECT issuer,subject,wid,origin='deleted_subject' AS deleted
        FROM control.signup_subject_registry
      UNION ALL SELECT issuer,subject,wid,true FROM control.deleted_subjects
      UNION ALL SELECT issuer,subject,wid,false FROM control.external_identities
      UNION ALL SELECT issuer,subject,wid,false FROM control.identity
      UNION ALL SELECT issuer,subject,wid,false FROM control.account_route
    ) AS history GROUP BY issuer,subject;
  UPDATE control.signup_subject_state s SET signup_wid=a.account_wid,wid=a.wid
    FROM control.account_route a
    WHERE a.signup_state IS NOT NULL AND (a.issuer,a.subject)=(s.issuer,s.subject);
  PERFORM set_config('row_security',previous_rls,true);
END $$;
-- The fresh workspace is seeded after the unique subject INSERT wins.
ALTER TABLE control.signup_subject_state ADD CONSTRAINT signup_destination
  FOREIGN KEY (signup_wid) REFERENCES control.workspace DEFERRABLE INITIALLY DEFERRED;
CREATE UNIQUE INDEX signup_destination_wid ON control.signup_subject_state(signup_wid)
  WHERE signup_wid IS NOT NULL;

-- New imported/cutover routes also reserve the subject. A route withdrawn
-- before activation can be staged again, but never as a different signup.
CREATE FUNCTION control.record_account_subject() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
BEGIN
  INSERT INTO control.signup_subject_state(issuer,subject,wid)
    VALUES(NEW.issuer,NEW.subject,NEW.wid) ON CONFLICT DO NOTHING;
  IF NOT FOUND AND EXISTS (
    SELECT FROM control.signup_subject_state s
    WHERE s.issuer=NEW.issuer AND s.subject=NEW.subject
      AND ((s.deleted AND NEW.state<>'disabled')
        OR (s.signup_wid IS NOT NULL AND (s.wid,s.signup_wid)<>(NEW.wid,NEW.account_wid)))
  ) THEN RAISE EXCEPTION 'unavailable subject' USING ERRCODE='42501'; END IF;
  RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION control.record_account_subject() FROM PUBLIC;
CREATE TRIGGER record_account_subject BEFORE INSERT ON control.account_route
  FOR EACH ROW EXECUTE FUNCTION control.record_account_subject();

-- Disabled routes retain their immutable binding and epoch. All other routes
-- require a live subject, including direct administrative reactivations.
ALTER TABLE control.account_route ADD COLUMN subject_deleted boolean
  GENERATED ALWAYS AS (CASE WHEN state<>'disabled' THEN false END) STORED,
  ADD CONSTRAINT live_route_subject FOREIGN KEY (issuer,subject,subject_deleted)
    REFERENCES control.signup_subject_state(issuer,subject,deleted)
    DEFERRABLE INITIALLY DEFERRED;
CREATE INDEX account_route_subject ON control.account_route(issuer,subject)
  WHERE subject_deleted IS NOT NULL;

-- Both old identities and tombstones compete with allocation on the same
-- unique key. A deletion arriving second retires even a just-committed
-- pending route. The normal delete path has already advanced its epoch.
CREATE OR REPLACE FUNCTION control.record_signup_subject() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
BEGIN
  IF TG_ARGV[0]='deleted_subject' THEN
    INSERT INTO control.signup_subject_state(issuer,subject,wid,deleted)
      VALUES(NEW.issuer,NEW.subject,NEW.wid,true)
      ON CONFLICT (issuer,subject) DO UPDATE SET deleted=true
        WHERE NOT signup_subject_state.deleted;
    IF NOT app.importing(NEW.wid) THEN
      UPDATE control.account_route SET state='disabled',route_epoch=route_epoch+1,
        updated_at=NEW.deleted_at
        WHERE wid=NEW.wid AND issuer=NEW.issuer AND subject=NEW.subject AND state<>'disabled';
    END IF;
  ELSE
    INSERT INTO control.signup_subject_state(issuer,subject,wid)
      VALUES(NEW.issuer,NEW.subject,NEW.wid) ON CONFLICT DO NOTHING;
    IF NOT FOUND AND EXISTS (
      SELECT FROM control.signup_subject_state s
      WHERE s.issuer=NEW.issuer AND s.subject=NEW.subject
        AND (s.signup_wid IS NOT NULL OR (s.deleted AND NOT app.importing(NEW.wid)))
    ) THEN RAISE EXCEPTION 'subject already assigned' USING ERRCODE='42501'; END IF;
  END IF;
  INSERT INTO control.signup_subject_registry(issuer,subject,wid,origin)
    VALUES(NEW.issuer,NEW.subject,NEW.wid,TG_ARGV[0]) ON CONFLICT DO NOTHING;
  RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION control.record_signup_subject() FROM PUBLIC;

DO $$
BEGIN
  IF EXISTS (SELECT FROM pg_roles WHERE rolname='nex_controller') THEN
    GRANT SELECT,MAINTAIN ON control.principal_binding,control.signup_subject_state TO nex_controller;
  END IF;
  IF EXISTS (SELECT FROM pg_roles WHERE rolname='nex_return_reader') THEN
    GRANT SELECT ON control.principal_binding,control.signup_subject_state TO nex_return_reader;
  END IF;
END $$;

-- Preserve all reserved -> registered -> bound checks from 1000.
CREATE OR REPLACE FUNCTION control.guard_signup_slot() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
BEGIN
  IF TG_OP = 'DELETE' THEN
    RAISE EXCEPTION 'signup slot immutable' USING ERRCODE = '42501';
  END IF;

  IF NOT EXISTS (
    SELECT FROM control.workspace w
    WHERE w.wid = NEW.wid
      AND w.status = 'active'
      AND w.legacy_key = 'signup-edge:' || NEW.slot
  ) OR NOT EXISTS (
    SELECT FROM control.workspace w
    WHERE w.wid = NEW.runtime_wid
      AND w.status = 'active'
      AND w.legacy_key = 'signup-work:' || NEW.slot
  ) THEN
    RAISE EXCEPTION 'invalid signup slot workspace' USING ERRCODE = '42501';
  END IF;

  IF TG_OP = 'INSERT' THEN
    IF NEW.state <> 'reserved'
      OR EXISTS (SELECT FROM control.external_identities e WHERE e.wid = NEW.wid)
      OR EXISTS (SELECT FROM control.user_sessions s WHERE s.wid = NEW.wid)
      OR EXISTS (SELECT FROM control.identity i WHERE i.wid = NEW.wid)
      OR EXISTS (SELECT FROM control.deleted_subjects d WHERE d.wid = NEW.wid)
      OR EXISTS (
        SELECT FROM control.identity_provider p
        WHERE p.wid = NEW.wid
          AND (p.connected OR p.external_identity_id IS NOT NULL OR p.version <> 1)
      )
      OR EXISTS (
        SELECT FROM control.users u
        WHERE u.wid = NEW.wid AND u.id = 'local-owner' AND u.email IS NOT NULL
      )
    THEN
      RAISE EXCEPTION 'invalid initial signup slot state' USING ERRCODE = '42501';
    END IF;
    RETURN NEW;
  END IF;

  IF (NEW.wid, NEW.runtime_wid, NEW.slot, NEW.email_sha256)
     IS DISTINCT FROM
     (OLD.wid, OLD.runtime_wid, OLD.slot, OLD.email_sha256)
  THEN
    RAISE EXCEPTION 'signup slot key immutable' USING ERRCODE = '42501';
  END IF;

  IF OLD.state = 'reserved' THEN
    IF NEW.state = 'reserved' THEN
      IF NEW IS DISTINCT FROM OLD THEN
        RAISE EXCEPTION 'invalid signup slot update' USING ERRCODE = '42501';
      END IF;
      RETURN NEW;
    ELSIF NEW.state = 'registered' THEN
      IF NEW.registered_at IS NULL OR NEW.registered_at <= 0
        OR NEW.issuer IS NOT NULL OR NEW.subject IS NOT NULL
        OR NEW.external_identity_id IS NOT NULL OR NEW.bound_at IS NOT NULL
        OR EXISTS (SELECT FROM control.external_identities e WHERE e.wid = NEW.wid)
        OR EXISTS (SELECT FROM control.user_sessions s WHERE s.wid = NEW.wid)
        OR EXISTS (SELECT FROM control.identity i WHERE i.wid = NEW.wid)
        OR EXISTS (SELECT FROM control.deleted_subjects d WHERE d.wid = NEW.wid)
        OR NOT EXISTS (
          SELECT FROM control.identity_provider p
          WHERE p.wid = NEW.wid AND p.id = 1
            AND NOT p.connected AND p.external_identity_id IS NULL AND p.version = 1
        )
      THEN
        RAISE EXCEPTION 'invalid signup slot registration transition' USING ERRCODE = '42501';
      END IF;
      RETURN NEW;
    END IF;
    RAISE EXCEPTION 'invalid signup slot transition' USING ERRCODE = '42501';
  ELSIF OLD.state = 'registered' THEN
    IF NEW.state = 'registered' THEN
      IF NEW.registered_at IS DISTINCT FROM OLD.registered_at
        OR (OLD.register_effect_id IS NOT NULL
            AND NEW.register_effect_id IS DISTINCT FROM OLD.register_effect_id)
        OR NEW.issuer IS NOT NULL OR NEW.subject IS NOT NULL
        OR NEW.external_identity_id IS NOT NULL OR NEW.bound_at IS NOT NULL
      THEN
        RAISE EXCEPTION 'invalid signup slot update' USING ERRCODE = '42501';
      END IF;
      RETURN NEW;
    ELSIF NEW.state = 'bound' THEN
      IF NEW.registered_at IS DISTINCT FROM OLD.registered_at
        OR (OLD.register_effect_id IS NOT NULL
            AND NEW.register_effect_id IS DISTINCT FROM OLD.register_effect_id)
        OR NEW.issuer IS NULL OR NEW.issuer = ''
        OR NEW.subject IS NULL OR NEW.subject = ''
        OR NEW.external_identity_id IS NULL OR NEW.external_identity_id = ''
        OR NEW.bound_at IS NULL OR NEW.bound_at <= 0
      THEN
        RAISE EXCEPTION 'invalid signup slot bind fields' USING ERRCODE = '42501';
      END IF;

      -- The external identity already reserved this subject in this tx.
      -- A different slot cannot pass the original UNIQUE(subject) either.
      IF NOT EXISTS (
        SELECT FROM control.signup_subject_state s WHERE s.issuer=NEW.issuer
          AND s.subject=NEW.subject AND s.wid=NEW.wid AND NOT s.deleted AND s.signup_wid IS NULL
      ) THEN RAISE EXCEPTION 'subject excluded from signup slot' USING ERRCODE='42501'; END IF;

      IF EXISTS (SELECT FROM control.user_sessions s WHERE s.wid = NEW.wid)
        OR EXISTS (SELECT FROM control.identity i WHERE i.wid = NEW.wid)
        OR EXISTS (SELECT FROM control.deleted_subjects d WHERE d.wid = NEW.wid)
        OR NOT EXISTS (
          SELECT FROM control.external_identities e
          WHERE e.wid = NEW.wid
            AND e.id = NEW.external_identity_id
            AND e.user_id = 'local-owner'
            AND e.protocol = 'native-v1'
            AND e.issuer = NEW.issuer
            AND e.subject = NEW.subject
            AND e.status = 'active'
            AND e.revoked_at IS NULL
        )
        OR EXISTS (
          SELECT FROM control.external_identities e
          WHERE e.wid = NEW.wid AND e.id <> NEW.external_identity_id
        )
        OR NOT EXISTS (
          SELECT FROM control.identity_provider p
          WHERE p.wid = NEW.wid AND p.id = 1
            AND p.connected
            AND p.external_identity_id = NEW.external_identity_id
            AND p.base_url = NEW.issuer
            AND p.version = 1
        )
      THEN
        RAISE EXCEPTION 'invalid signup slot bind state' USING ERRCODE = '42501';
      END IF;

      IF EXISTS (
        SELECT FROM control.signup_subject_registry r
        WHERE r.subject = NEW.subject
          AND (r.origin IN ('legacy_identity', 'deleted_subject') OR r.wid <> NEW.wid)
      ) OR EXISTS (
        SELECT FROM control.deleted_subjects d WHERE d.subject = NEW.subject
      ) OR EXISTS (
        SELECT FROM control.identity i WHERE i.subject = NEW.subject
      ) OR EXISTS (
        SELECT FROM control.external_identities e
        WHERE e.subject = NEW.subject AND e.wid <> NEW.wid
      ) THEN
        RAISE EXCEPTION 'subject excluded from signup slot' USING ERRCODE = '42501';
      END IF;

      RETURN NEW;
    END IF;
    RAISE EXCEPTION 'invalid signup slot transition' USING ERRCODE = '42501';
  END IF;

  RAISE EXCEPTION 'signup slot bound immutable' USING ERRCODE = '42501';
END $$;
REVOKE ALL ON FUNCTION control.guard_signup_slot() FROM PUBLIC;

CREATE OR REPLACE FUNCTION control.provision_unified_signup(
  g uuid, iss text, sub text, mail_hash text, runtime_login text,
  c uuid, n bigint, display text, provider_version bigint
) RETURNS uuid
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
  w uuid := gen_random_uuid();
  r pg_catalog.pg_roles;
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
      AND p.connected AND p.base_url=iss AND p.version=provider_version;
  IF NOT FOUND THEN RAISE EXCEPTION 'inactive edge' USING ERRCODE='42501'; END IF;

  -- This INSERT is the admission decision. A loser waits only for its
  -- own unique key, then reads the committed route in a fresh snapshot.
  INSERT INTO control.signup_subject_state(issuer,subject,wid,signup_wid)
    VALUES(iss,sub,g,w) ON CONFLICT DO NOTHING;
  IF NOT FOUND THEN
    SELECT a.account_wid INTO w FROM control.account_route a
      JOIN control.signup_subject_state s USING(issuer,subject)
      WHERE a.wid=g AND a.issuer=iss AND a.subject=sub AND NOT s.deleted
        AND (s.signup_wid IS NULL OR (s.wid=g AND s.signup_wid=a.account_wid));
    IF FOUND THEN RETURN w; END IF;
    RAISE EXCEPTION 'unavailable subject' USING ERRCODE='42501';
  END IF;

  -- Use the pinned OID, not an independently re-resolved login name. Apply
  -- 1004's role policy again without re-granting all app tables on each W.
  SELECT p.* INTO r FROM pg_catalog.pg_roles p
    JOIN control.shared_principal sp ON sp.login=p.rolname AND sp.role_oid=p.oid
    JOIN control.workspace x ON x.wid=sp.wid AND x.status='active' AND x.legacy_key<>'edge'
    WHERE sp.login=runtime_login::name AND sp.purpose='runtime' AND p.rolcanlogin
    LIMIT 1;
  IF NOT FOUND THEN RAISE EXCEPTION 'invalid shared runtime' USING ERRCODE='42501'; END IF;
  IF r.rolsuper OR r.rolbypassrls OR r.rolcreatedb OR r.rolcreaterole OR r.rolreplication OR
     r.rolconfig IS NOT NULL OR EXISTS(SELECT FROM pg_catalog.pg_db_role_setting WHERE setrole = r.oid) OR
     EXISTS(SELECT FROM pg_catalog.pg_proc WHERE proowner = r.oid) OR
     EXISTS(SELECT FROM pg_catalog.pg_database WHERE datdba = r.oid) OR
     EXISTS(SELECT 1 FROM pg_catalog.pg_auth_members WHERE member = r.oid) OR
     EXISTS(SELECT 1 FROM pg_catalog.pg_class WHERE relowner = r.oid) OR
     EXISTS(SELECT 1 FROM pg_catalog.pg_namespace WHERE nspowner = r.oid OR has_schema_privilege(r.oid, oid, 'CREATE')) OR
     has_database_privilege(r.oid, current_database(), 'CREATE') OR
     has_database_privilege(r.oid, current_database(), 'TEMP') OR
     EXISTS(SELECT 1 FROM pg_catalog.pg_class WHERE relnamespace IN ('control'::regnamespace, 'app'::regnamespace)
            AND relkind IN ('r', 'p') AND has_table_privilege(r.oid, oid, 'TRUNCATE'))
  THEN
    RAISE EXCEPTION 'privileged role' USING ERRCODE = '42501';
  END IF;

  PERFORM control.check_writer(g);
  INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id,status,signup_seed_xid)
    VALUES(w,'unified:' || w::text,gen_random_uuid()::text,public_id,'active',pg_current_xact_id());
  INSERT INTO control.authority(wid,phase,cut_id,cut_epoch) VALUES(w,'RUST_ACTIVE',c,n);
  INSERT INTO control.shared_principal(login,role_oid,wid,purpose)
    VALUES(r.rolname,r.oid,w,'runtime');
  PERFORM control.seed_unified_workspace(w,c,n);
  PERFORM control.check_writer(g);
  IF NOT EXISTS (
    SELECT FROM control.identity_provider p JOIN control.workspace x USING(wid)
    WHERE p.wid=g AND p.id=1 AND p.connected AND p.base_url=iss AND p.version=provider_version
      AND x.legacy_key='edge' AND x.status='active' AND x.public_core_id=public_id
  ) THEN RAISE EXCEPTION 'inactive edge' USING ERRCODE='42501'; END IF;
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

-- A delayed signed provision request must not initialize a tombstoned W.
-- The runtime has no access to G's routes or the private subject registry.
CREATE OR REPLACE FUNCTION control.unified_workspace_manifest(w uuid,n bigint)
RETURNS TABLE(cut_id uuid, workspace_core_id text, public_core_id text, can_initialize boolean)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
  SELECT a.cut_id,x.legacy_core_id,x.public_core_id,a.epoch=1 AND a.owner_boot IS NULL
  FROM control.workspace x JOIN control.authority a USING(wid)
  JOIN control.shared_principal sp USING(wid)
  JOIN pg_catalog.pg_roles r ON r.oid=sp.role_oid AND r.rolname=sp.login
  JOIN control.signup_subject_state s ON s.signup_wid=x.wid AND NOT s.deleted
  WHERE x.wid=w AND x.legacy_key='unified:' || w::text AND x.status='active'
    AND a.phase='RUST_ACTIVE' AND a.cut_epoch=n AND x.signup_seed_xid IS NULL
    AND sp.login=session_user AND sp.purpose='runtime' AND control.allowed(w,ARRAY['runtime'])
$$;
REVOKE ALL ON FUNCTION control.unified_workspace_manifest FROM PUBLIC;
