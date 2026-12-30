-- Optimistic stamps for bounded capacities spanning multiple tables. No
-- content, principals or counters are copied from legacy data. Missing = 0.
CREATE TABLE app.capacity_revisions (
    wid uuid REFERENCES control.workspace,
    budget text NOT NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    PRIMARY KEY (wid, budget)
);
SELECT control.protect('app.capacity_revisions', ARRAY['runtime']);
SELECT control.guard('app.capacity_revisions');

-- Provisioners grant app tables to new writers. Existing dedicated and
-- shared runtimes need access to this newly created table as well.
DO $$
DECLARE p record;
BEGIN
    FOR p IN
        SELECT DISTINCT r.rolname FROM (
            SELECT login,role_oid FROM control.principal WHERE purpose='runtime'
            UNION ALL
            SELECT login,role_oid FROM control.shared_principal WHERE purpose='runtime'
        ) a JOIN pg_catalog.pg_roles r ON r.oid=a.role_oid AND r.rolname=a.login
    LOOP
        EXECUTE format('GRANT SELECT, INSERT, UPDATE ON app.capacity_revisions TO %I',p.rolname);
    END LOOP;
    IF EXISTS (SELECT FROM pg_catalog.pg_roles WHERE rolname='nex_controller') THEN
        GRANT SELECT, MAINTAIN ON app.capacity_revisions TO nex_controller;
    END IF;
    IF EXISTS (SELECT FROM pg_catalog.pg_roles WHERE rolname='nex_return_reader') THEN
        GRANT SELECT ON app.capacity_revisions TO nex_return_reader;
    END IF;
END $$;

-- Uniqueness also covers a concurrent rename, create or restore. Use the
-- same ASCII case folding as the existing scene lookup. Leave deleted
-- versions available for restore without reserving the old name.
CREATE UNIQUE INDEX vault_live_scene ON app.vault_items(wid,lower(scene COLLATE "C"))
    WHERE deleted_at IS NULL;
