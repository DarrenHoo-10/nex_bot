-- Idle recovery needs only a scoped existence check. Keep the queue private
-- and leave the actual claim and publication to the fenced write transaction.
CREATE FUNCTION control.sync_pending() RETURNS boolean LANGUAGE plpgsql STABLE
SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE w uuid:=app.current_wid();
BEGIN
    IF NOT control.allowed(w,ARRAY['runtime']) THEN
        RAISE EXCEPTION 'denied' USING ERRCODE='42501';
    END IF;
    RETURN EXISTS(SELECT FROM control.sync_outbox WHERE wid=w);
END $$;
REVOKE ALL ON FUNCTION control.sync_pending() FROM PUBLIC;

-- Reuse the dedicated and shared principal triggers, including the existing
-- exception for workspace seeding. Do not grant direct table access.
CREATE OR REPLACE FUNCTION control.grant_sync_publisher() RETURNS trigger LANGUAGE plpgsql
SET search_path=pg_catalog,pg_temp AS $$
BEGIN
    IF NEW.purpose='runtime' THEN
        EXECUTE format('GRANT EXECUTE ON FUNCTION control.publish_sync(),control.mark_sync_privacy(),control.finish_sync(uuid,boolean),control.sync_pending() TO %I', NEW.login);
    END IF;
    RETURN NULL;
END $$;

DO $$
DECLARE role_name name;
BEGIN
    FOR role_name IN
        SELECT DISTINCT r.rolname FROM (
            SELECT login,role_oid FROM control.principal WHERE purpose='runtime'
            UNION ALL
            SELECT login,role_oid FROM control.shared_principal WHERE purpose='runtime'
        ) a JOIN pg_catalog.pg_roles r ON r.oid=a.role_oid AND r.rolname=a.login
    LOOP
        EXECUTE format('GRANT EXECUTE ON FUNCTION control.sync_pending() TO %I', role_name);
    END LOOP;
END $$;
