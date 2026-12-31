-- Allow the active runtime or edge writer to voluntarily relinquish its own
-- fencing lease during graceful shutdown (after HTTP and job drains complete)
-- so clean restarts take over immediately instead of waiting out the 15s TTL.
-- Keeps control.authority.owner_boot intact so the released boot still hits
-- P7001 expired if it ever tries to reclaim.
CREATE FUNCTION control.release(c uuid, n bigint, b uuid, e bigint) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
  w uuid := app.current_wid();
BEGIN
  IF NOT control.allowed(w, ARRAY['runtime', 'edge'])
     OR b IS NULL
     OR b = '00000000-0000-0000-0000-000000000000'
  THEN
    RAISE EXCEPTION 'denied' USING ERRCODE = '42501';
  END IF;
  PERFORM 1
  FROM control.authority
  WHERE wid = w
    AND cut_id = c
    AND cut_epoch = n
    AND phase = 'RUST_ACTIVE'
    AND owner_boot = b
    AND epoch = e
  FOR KEY SHARE;
  IF NOT FOUND THEN
    RETURN false;
  END IF;
  DELETE FROM control.lease
  WHERE wid = w
    AND boot = b
    AND epoch = e;
  RETURN FOUND;
END $$;

REVOKE ALL ON FUNCTION control.release(uuid, bigint, uuid, bigint) FROM PUBLIC;

-- Automatically grant EXECUTE on control.release exclusively to runtime and
-- edge logins (both dedicated control.principal and shared
-- control.shared_principal), never to PUBLIC, import, shadow, or controller.
CREATE OR REPLACE FUNCTION control.grant_lease_release() RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog, pg_temp AS $$
BEGIN
  IF NEW.purpose IN ('runtime', 'edge') THEN
    EXECUTE format(
      'GRANT EXECUTE ON FUNCTION control.release(uuid, bigint, uuid, bigint) TO %I',
      NEW.login
    );
  END IF;
  RETURN NEW;
END $$;

REVOKE ALL ON FUNCTION control.grant_lease_release() FROM PUBLIC;

DROP TRIGGER IF EXISTS grant_lease_release_principal ON control.principal;
CREATE TRIGGER grant_lease_release_principal
  AFTER INSERT OR UPDATE ON control.principal
  FOR EACH ROW EXECUTE FUNCTION control.grant_lease_release();

DROP TRIGGER IF EXISTS grant_lease_release_shared ON control.shared_principal;
CREATE TRIGGER grant_lease_release_shared
  AFTER INSERT OR UPDATE ON control.shared_principal
  FOR EACH ROW EXECUTE FUNCTION control.grant_lease_release();

-- Backfill EXECUTE grant for already-provisioned runtime and edge logins.
DO $$
DECLARE p record;
BEGIN
  FOR p IN
    SELECT DISTINCT login FROM (
      SELECT a.login
      FROM control.principal a
      JOIN pg_catalog.pg_roles r ON r.oid = a.role_oid AND r.rolname = a.login
      WHERE a.purpose IN ('runtime', 'edge')
      UNION ALL
      SELECT s.login
      FROM control.shared_principal s
      JOIN pg_catalog.pg_roles r ON r.oid = s.role_oid AND r.rolname = s.login
      WHERE s.purpose = 'runtime'
    ) active_logins
  LOOP
    EXECUTE format(
      'GRANT EXECUTE ON FUNCTION control.release(uuid, bigint, uuid, bigint) TO %I',
      p.login
    );
  END LOOP;
END $$;
