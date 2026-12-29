-- Controlled multi-workspace runtime principal table for shared-DB hosting.
-- Keeps single-login single-wid semantics in control.principal for edge,
-- import, shadow, and legacy dedicated runtime logins while allowing a
-- dedicated shared runtime login to serve multiple non-edge workspaces over
-- one PgPool with strict per-transaction SET LOCAL app.wid + FORCE RLS and
-- independent control.authority / control.lease fencing.
CREATE TABLE control.shared_principal (
  login name NOT NULL,
  role_oid oid NOT NULL,
  wid uuid NOT NULL REFERENCES control.workspace,
  purpose text NOT NULL CHECK (purpose IN ('runtime')),
  PRIMARY KEY (login, wid),
  UNIQUE (role_oid, wid)
);
CREATE INDEX shared_principal_wid ON control.shared_principal(wid);
REVOKE ALL ON TABLE control.shared_principal FROM PUBLIC;

-- Bidirectional mutual exclusion between control.principal and
-- control.shared_principal, edge-workspace refusal, and role_oid consistency
-- across every wid bound to the same shared runtime login.
CREATE FUNCTION control.guard_shared_principal() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
  PERFORM pg_advisory_xact_lock(hashtextextended('control.principal_mutex', 0));
  IF EXISTS (
    SELECT 1 FROM control.principal p
    WHERE p.login = NEW.login OR p.role_oid = NEW.role_oid
  ) THEN
    RAISE EXCEPTION 'principal conflict' USING ERRCODE = '42501';
  END IF;
  IF EXISTS (
    SELECT 1 FROM control.workspace w
    WHERE w.wid = NEW.wid AND w.legacy_key = 'edge'
  ) THEN
    RAISE EXCEPTION 'edge workspace cannot use shared principal' USING ERRCODE = '42501';
  END IF;
  IF EXISTS (
    SELECT 1 FROM control.shared_principal sp
    WHERE (TG_OP = 'INSERT' OR sp.login <> OLD.login OR sp.wid <> OLD.wid)
      AND ((sp.login = NEW.login AND sp.role_oid <> NEW.role_oid)
        OR (sp.role_oid = NEW.role_oid AND sp.login <> NEW.login))
  ) THEN
    RAISE EXCEPTION 'shared principal role mismatch' USING ERRCODE = '42501';
  END IF;
  RETURN NEW;
END $$;

CREATE FUNCTION control.guard_principal_not_shared() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
  PERFORM pg_advisory_xact_lock(hashtextextended('control.principal_mutex', 0));
  IF EXISTS (
    SELECT 1 FROM control.shared_principal sp
    WHERE sp.login = NEW.login OR sp.role_oid = NEW.role_oid
  ) THEN
    RAISE EXCEPTION 'shared principal conflict' USING ERRCODE = '42501';
  END IF;
  RETURN NEW;
END $$;

CREATE FUNCTION control.guard_shared_workspace_key() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
  IF NEW.legacy_key = 'edge' AND EXISTS (
    SELECT 1 FROM control.shared_principal sp WHERE sp.wid = NEW.wid
  ) THEN
    RAISE EXCEPTION 'edge workspace cannot use shared principal' USING ERRCODE = '42501';
  END IF;
  RETURN NEW;
END $$;

REVOKE ALL ON FUNCTION
  control.guard_shared_principal(),
  control.guard_principal_not_shared(),
  control.guard_shared_workspace_key()
FROM PUBLIC;

CREATE TRIGGER guard_shared_principal
  BEFORE INSERT OR UPDATE ON control.shared_principal
  FOR EACH ROW EXECUTE FUNCTION control.guard_shared_principal();

CREATE TRIGGER guard_principal_not_shared
  BEFORE INSERT OR UPDATE ON control.principal
  FOR EACH ROW EXECUTE FUNCTION control.guard_principal_not_shared();

CREATE TRIGGER guard_shared_workspace_key
  BEFORE UPDATE OF legacy_key ON control.workspace
  FOR EACH ROW EXECUTE FUNCTION control.guard_shared_workspace_key();

-- Extend control.allowed while preserving SECURITY DEFINER, search_path, and
-- existing named-role EXECUTE grants.
CREATE OR REPLACE FUNCTION control.allowed(w uuid, purposes text[]) RETURNS boolean
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
  SELECT EXISTS(
    SELECT 1 FROM control.principal p
    JOIN pg_catalog.pg_roles r ON r.oid = p.role_oid
    JOIN control.workspace x ON x.wid = p.wid
    WHERE p.login = session_user
      AND r.rolname = session_user
      AND p.wid = w
      AND x.status = 'active'
      AND p.purpose = ANY(purposes)
  ) OR EXISTS(
    SELECT 1 FROM control.shared_principal sp
    JOIN pg_catalog.pg_roles r ON r.oid = sp.role_oid
    JOIN control.workspace x ON x.wid = sp.wid
    WHERE sp.login = session_user
      AND r.rolname = session_user
      AND sp.wid = w
      AND x.status = 'active'
      AND x.legacy_key <> 'edge'
      AND sp.purpose = ANY(purposes)
  )
$$;
REVOKE ALL ON FUNCTION control.allowed(uuid, text[]) FROM PUBLIC;

-- Provision an unprivileged shared runtime login for one active non-edge
-- workspace with privileges strictly equivalent to a dedicated runtime role.
CREATE FUNCTION control.provision_shared(w uuid, login_role name) RETURNS void
LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
DECLARE r pg_catalog.pg_roles;
BEGIN
  SELECT * INTO STRICT r FROM pg_catalog.pg_roles WHERE rolname = login_role;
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

  PERFORM 1 FROM control.workspace
  WHERE wid = w AND status = 'active' AND legacy_key <> 'edge';
  IF NOT FOUND THEN
    RAISE EXCEPTION 'invalid shared workspace' USING ERRCODE = '42501';
  END IF;

  INSERT INTO control.shared_principal(login, role_oid, wid, purpose)
  VALUES (login_role, r.oid, w, 'runtime')
  ON CONFLICT (login, wid) DO UPDATE
    SET role_oid = excluded.role_oid
    WHERE control.shared_principal.role_oid = excluded.role_oid
      AND control.shared_principal.purpose = 'runtime';
  IF NOT FOUND THEN
    RAISE EXCEPTION 'role pinned' USING ERRCODE = '42501';
  END IF;

  EXECUTE format('GRANT USAGE ON SCHEMA app, control TO %I', login_role);
  EXECUTE format(
    'GRANT EXECUTE ON FUNCTION control.allowed(uuid, text[]), control.check_read(uuid, bigint, uuid), app.current_wid() TO %I',
    login_role
  );
  EXECUTE format(
    'GRANT EXECUTE ON FUNCTION control.import_open(uuid), control.bind_writer(uuid, bigint, uuid, bigint), control.claim(uuid, bigint, uuid), control.renew(uuid, bigint, uuid, bigint), control.validate(uuid, bigint, uuid, bigint), control.check_writer(uuid), app.importing(uuid), app.emit(uuid, text, bigint) TO %I',
    login_role
  );
  EXECUTE format('GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA app TO %I', login_role);
  EXECUTE format('REVOKE UPDATE, DELETE ON app.input_receipt, app.inbound_receipt FROM %I', login_role);
  EXECUTE format('GRANT UPDATE(task_id) ON app.input_receipt TO %I', login_role);
  EXECUTE format('GRANT EXECUTE ON FUNCTION control.reconcile_effect(text, uuid, text, text, text, text) TO %I', login_role);
  EXECUTE format('REVOKE DELETE ON app.outbox FROM %I', login_role);
  EXECUTE format('GRANT EXECUTE ON FUNCTION control.protection_frozen(uuid) TO %I', login_role);
  EXECUTE format('REVOKE DELETE, UPDATE ON app.protection_commit FROM %I', login_role);
  EXECUTE format('GRANT UPDATE(sealed) ON app.protection_commit TO %I', login_role);
  EXECUTE format('REVOKE ALL ON control.stock_import_origin, app.stock_import_origin FROM %I', login_role);
  EXECUTE format('GRANT SELECT ON app.stock_import_origin TO %I', login_role);
  EXECUTE format('GRANT EXECUTE ON FUNCTION app.stock_origin_live(uuid, uuid, uuid, bigint) TO %I', login_role);
  IF to_regprocedure('app.session_metadata(text,jsonb)') IS NOT NULL THEN
    EXECUTE format('GRANT EXECUTE ON FUNCTION app.session_metadata(text, jsonb) TO %I', login_role);
  END IF;
  IF to_regprocedure('app.library_retire_matters(uuid,text[],boolean)') IS NOT NULL THEN
    EXECUTE format('GRANT EXECUTE ON FUNCTION app.library_retire_matters(uuid, text[], boolean) TO %I', login_role);
  END IF;
  IF to_regprocedure('app.library_automatic_content(uuid,text)') IS NOT NULL THEN
    EXECUTE format('GRANT EXECUTE ON FUNCTION app.library_automatic_content(uuid, text) TO %I', login_role);
  END IF;
  IF to_regprocedure('app.chat_group_execution(text)') IS NOT NULL THEN
    EXECUTE format('GRANT EXECUTE ON FUNCTION app.chat_group_execution(text) TO %I', login_role);
  END IF;
  IF to_regprocedure('app.memory_privacy_required(uuid,text)') IS NOT NULL THEN
    EXECUTE format('GRANT EXECUTE ON FUNCTION app.memory_privacy_required(uuid, text) TO %I', login_role);
  END IF;
END $$;

CREATE FUNCTION control.unprovision_shared(w uuid, login_role name) RETURNS void
LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
  DELETE FROM control.shared_principal
  WHERE login = login_role AND wid = w;
END $$;

REVOKE EXECUTE ON FUNCTION
  control.provision_shared(uuid, name),
  control.unprovision_shared(uuid, name)
FROM PUBLIC;

-- Fix 1003_unified_edge_multi_account.sql: import roles only need SELECT
-- (for FK checks) on control.account_route and control.account_sessions,
-- never INSERT, so role_check.sql stays strict.
CREATE OR REPLACE FUNCTION control.account_grants() RETURNS trigger LANGUAGE plpgsql
SET search_path = pg_catalog, pg_temp AS $$
BEGIN
  IF NEW.purpose = 'edge' THEN
    EXECUTE format('GRANT SELECT,INSERT,UPDATE,DELETE ON control.account_route,control.account_sessions TO %I', NEW.login);
  ELSIF NEW.purpose = 'import' THEN
    EXECUTE format('REVOKE INSERT,UPDATE,DELETE ON control.account_route,control.account_sessions FROM %I', NEW.login);
    EXECUTE format('GRANT SELECT ON control.account_route,control.account_sessions TO %I', NEW.login);
  END IF;
  RETURN NEW;
END $$;
REVOKE EXECUTE ON FUNCTION control.account_grants() FROM PUBLIC;

DO $$
DECLARE p record;
BEGIN
  FOR p IN SELECT a.login FROM control.principal a
    JOIN pg_catalog.pg_roles r ON r.oid = a.role_oid AND r.rolname = a.login
    WHERE a.purpose = 'import'
  LOOP
    EXECUTE format('REVOKE INSERT ON control.account_route,control.account_sessions FROM %I', p.login);
    EXECUTE format('GRANT SELECT ON control.account_route,control.account_sessions TO %I', p.login);
  END LOOP;
  -- Backfill read/maintain grants on 1003/1004 control tables for existing
  -- upgraded databases where site/setup/grants.sql already ran prior to 1003.
  IF EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = 'nex_controller') THEN
    GRANT SELECT, MAINTAIN ON control.account_route, control.account_sessions, control.shared_principal TO nex_controller;
  END IF;
  IF EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = 'nex_return_reader') THEN
    GRANT SELECT ON control.account_route, control.account_sessions, control.shared_principal TO nex_return_reader;
  END IF;
END $$;
