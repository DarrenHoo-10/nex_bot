-- Cache the SPI plan of control.allowed per backend connection instead of
-- re-planning the pg_roles joins on every RLS InitPlan in multi-table queries.
-- Semantics, SECURITY DEFINER, search_path, and existing role grants are unchanged.
CREATE OR REPLACE FUNCTION control.allowed(w uuid, purposes text[]) RETURNS boolean
LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
  IF w IS NULL OR purposes IS NULL THEN
    RETURN false;
  END IF;
  IF EXISTS(
    SELECT 1 FROM control.shared_principal sp
    JOIN pg_catalog.pg_roles r ON r.oid = sp.role_oid
    JOIN control.workspace x ON x.wid = sp.wid
    WHERE sp.login = session_user AND r.rolname = session_user
      AND sp.wid = w AND x.status = 'active' AND x.legacy_key <> 'edge'
      AND sp.purpose = ANY(purposes)
  ) THEN
    RETURN true;
  END IF;
  IF EXISTS(
    SELECT 1 FROM control.principal p
    JOIN pg_catalog.pg_roles r ON r.oid = p.role_oid
    JOIN control.workspace x ON x.wid = p.wid
    WHERE p.login = session_user AND r.rolname = session_user
      AND p.wid = w AND x.status = 'active' AND p.purpose = ANY(purposes)
  ) THEN
    RETURN true;
  END IF;
  IF 'runtime' = ANY(purposes) AND EXISTS(
    SELECT 1 FROM control.workspace x
    JOIN control.principal p ON p.login = session_user AND p.purpose = 'edge'
    JOIN pg_catalog.pg_roles r ON r.oid = p.role_oid AND r.rolname = session_user
    WHERE x.wid = w AND x.legacy_key = 'unified:' || w::text AND x.status = 'active'
      AND x.signup_seed_xid = pg_current_xact_id_if_assigned()
  ) THEN
    RETURN true;
  END IF;
  RETURN false;
END
$$;
REVOKE ALL ON FUNCTION control.allowed(uuid, text[]) FROM PUBLIC;
