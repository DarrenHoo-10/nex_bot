-- Provisioners grant app tables to new roles. Existing dedicated and shared
-- runtimes, shadow, import, controller, and return-reader roles also need
-- access to app.library_recoveries added in 1048_library_unknown_recovery.sql.
DO $$
DECLARE p record;
BEGIN
    FOR p IN
        SELECT DISTINCT r.rolname, a.purpose FROM (
            SELECT login, role_oid, purpose FROM control.principal
            UNION ALL
            SELECT login, role_oid, purpose FROM control.shared_principal
        ) a JOIN pg_catalog.pg_roles r ON r.oid=a.role_oid AND r.rolname=a.login
        WHERE a.purpose IN ('runtime','shadow','import')
          AND has_table_privilege(r.oid,'app.library_actions','SELECT')
    LOOP
        EXECUTE format('GRANT SELECT ON app.library_recoveries TO %I',p.rolname);
        IF p.purpose IN ('runtime','import') THEN
            EXECUTE format('GRANT INSERT ON app.library_recoveries TO %I',p.rolname);
        END IF;
    END LOOP;
    IF EXISTS (SELECT FROM pg_catalog.pg_roles WHERE rolname='nex_controller') THEN
        GRANT SELECT, MAINTAIN ON app.library_recoveries TO nex_controller;
    END IF;
    IF EXISTS (SELECT FROM pg_catalog.pg_roles WHERE rolname='nex_return_reader') THEN
        GRANT SELECT ON app.library_recoveries TO nex_return_reader;
    END IF;
END $$;
