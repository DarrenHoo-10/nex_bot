-- Executed only inside the purpose-built PG17 cluster, as the migration owner.
BEGIN;
SET LOCAL search_path = pg_catalog;
DO $roles$
DECLARE
    n text;
    priv boolean;
    info record;
BEGIN
    IF current_setting('server_version_num')::int / 10000 <> 17 OR current_database() <> 'nex_core'
        OR inet_server_addr() IS NOT NULL THEN RAISE EXCEPTION 'wrong cluster'; END IF;
    FOREACH n IN ARRAY ARRAY['nex_controller','nex_return_reader','nex_backup','nex_edge','nex_workspace',
                             'nex_shadow','nex_import_edge','nex_import_workspace'] LOOP
        priv := n IN ('nex_controller','nex_return_reader','nex_backup');
        SELECT * INTO info FROM pg_roles WHERE rolname=n;
        IF FOUND THEN
            IF info.rolsuper OR info.rolcreatedb OR info.rolcreaterole OR info.rolreplication OR
               info.rolbypassrls <> priv OR info.rolconfig IS NOT NULL OR
               EXISTS (SELECT FROM pg_db_role_setting WHERE setrole=info.oid) OR
               EXISTS (SELECT FROM pg_auth_members m JOIN pg_roles g ON g.oid=m.roleid
                  WHERE m.member=info.oid AND NOT ((n='nex_controller' AND g.rolname='pg_signal_backend')
                    OR (n='nex_backup' AND g.rolname='pg_read_all_data'))) THEN
                RAISE EXCEPTION 'unexpected role attributes';
            END IF;
        ELSE
            EXECUTE format('CREATE ROLE %I LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION %s',
                n,CASE WHEN priv THEN 'BYPASSRLS' ELSE 'NOBYPASSRLS' END);
        END IF;
    END LOOP;
END
$roles$;
REVOKE CONNECT,TEMPORARY,CREATE ON DATABASE nex_core FROM PUBLIC;
GRANT CONNECT ON DATABASE nex_core TO nex_controller,nex_return_reader,nex_backup,nex_edge,nex_workspace,
  nex_import_edge,nex_import_workspace,nex_shadow;
-- This is a new database before public import. import public registers
-- legacy workspaces from the stopped roster, never from the install preview.
DO $fresh$
DECLARE previous_db text;
BEGIN
 IF EXISTS(SELECT FROM control.import_batch) OR EXISTS(
   SELECT FROM control.authority WHERE phase <> 'HOLD' OR first_write_at IS NOT NULL)
 THEN RAISE EXCEPTION 'not a fresh database'; END IF;
 -- A prior sealed database can leave these cluster-wide logins disabled.
 -- Enable them only on first provisioning of a new per-cut database.
 IF current_database() ~ '^nexbot_[0-9a-f]{32}$' AND NOT EXISTS(SELECT FROM control.workspace) THEN
    -- LOGIN is cluster-wide. An abandoned import may have sealed only one
    -- batch, and default PUBLIC grants can give both roles access again.
    GRANT CONNECT ON DATABASE postgres TO nex_backup;
    FOR previous_db IN SELECT datname FROM pg_database WHERE datname <> current_database() LOOP
       EXECUTE format('REVOKE CONNECT ON DATABASE %I FROM PUBLIC,nex_import_edge,nex_import_workspace',
                      previous_db);
       IF has_database_privilege('nex_import_edge',previous_db,'CONNECT')
          OR has_database_privilege('nex_import_workspace',previous_db,'CONNECT')
       THEN RAISE EXCEPTION 'previous database still accessible to import role'; END IF;
    END LOOP;
    ALTER ROLE nex_import_edge LOGIN;
    ALTER ROLE nex_import_workspace LOGIN;
 END IF;
END
$fresh$;
INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id) VALUES
  ('@MAIN@','@KEY@','personal','@CORE@'),('@EDGE@','edge','personal','@CORE@')
  ON CONFLICT(wid) DO NOTHING;
DO $bound$
BEGIN
 IF (SELECT count(*) FROM control.workspace WHERE
    ((wid='@MAIN@' AND legacy_key='@KEY@') OR (wid='@EDGE@' AND legacy_key='edge'))
    AND public_core_id='@CORE@')<>2 OR (SELECT count(*) FROM control.workspace)<>2
    THEN RAISE EXCEPTION 'database identity mismatch'; END IF;
END
$bound$;
INSERT INTO control.authority(wid,cut_id,phase,cut_epoch)
  SELECT wid,gen_random_uuid(),'HOLD',0 FROM control.workspace ON CONFLICT(wid) DO NOTHING;
REVOKE EXECUTE ON ALL FUNCTIONS IN SCHEMA app,control FROM PUBLIC;
SELECT control.provision('@EDGE@','nex_edge','edge');
SELECT control.provision('@MAIN@','nex_workspace','runtime');
SELECT control.provision('@MAIN@','nex_shadow','shadow');
SELECT control.provision('@EDGE@','nex_import_edge','import');
SELECT control.provision('@MAIN@','nex_import_workspace','import');
-- Stored generated columns and invoker triggers run with the writer's
-- privileges. Read-only shadow queries never compute session metadata.
GRANT EXECUTE ON FUNCTION app.session_metadata(text,jsonb) TO nex_workspace,nex_import_workspace;
GRANT EXECUTE ON FUNCTION app.library_retire_matters(uuid,text[],boolean),
  app.library_automatic_content(uuid,text) TO nex_workspace;
-- 0320 is present in the chat candidate, absent on the older 159-migration site.
DO $history$
BEGIN
 IF to_regprocedure('app.chat_group_execution(text)') IS NOT NULL THEN
    GRANT EXECUTE ON FUNCTION app.chat_group_execution(text) TO nex_workspace,nex_shadow;
 END IF;
END
$history$;
GRANT pg_signal_backend TO nex_controller;
GRANT pg_read_all_data TO nex_backup;
GRANT USAGE ON SCHEMA app,control TO nex_return_reader,nex_controller;
GRANT SELECT ON ALL TABLES IN SCHEMA app,control TO nex_controller,nex_return_reader;
GRANT SELECT ON ALL SEQUENCES IN SCHEMA app,control TO nex_controller;
GRANT EXECUTE ON FUNCTION pg_control_system() TO nex_controller;
GRANT UPDATE(phase,cut_id,cut_epoch,owner_boot) ON control.authority TO nex_controller;
GRANT DELETE ON control.lease TO nex_controller;
GRANT EXECUTE ON FUNCTION control.freeze(uuid,uuid,bigint) TO nex_controller;
DO $targets$
DECLARE t regclass;
BEGIN
 FOR t IN SELECT c.oid FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
     WHERE n.nspname IN ('app','control') AND c.relkind IN ('r','p') LOOP
   EXECUTE format('GRANT MAINTAIN ON TABLE %s TO nex_controller',t);
   IF has_table_privilege('nex_backup',t,'INSERT,UPDATE,DELETE,TRUNCATE,TRIGGER')
     OR has_any_column_privilege('nex_backup',t,'INSERT,UPDATE')
     OR has_table_privilege('nex_return_reader',t,'INSERT,UPDATE,DELETE,TRUNCATE,TRIGGER')
     OR has_any_column_privilege('nex_return_reader',t,'INSERT,UPDATE')
     OR (t NOT IN ('control.authority'::regclass,'control.lease'::regclass) AND
        (has_table_privilege('nex_controller',t,'INSERT,UPDATE,DELETE,TRUNCATE,TRIGGER')
        OR has_any_column_privilege('nex_controller',t,'INSERT,UPDATE')))
   THEN RAISE EXCEPTION 'unexpected writer'; END IF;
 END LOOP;
END
$targets$;
-- A sealed import must not acquire another login, even on reinstallation.
CREATE OR REPLACE FUNCTION control.retire_site_import() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER
SET search_path=pg_catalog,pg_temp AS $retire$
BEGIN
 -- Login is cluster-wide. A subsequent cut may re-enable it for a
 -- different database, so also remove access to this sealed target.
 IF NEW.wid='@EDGE@' THEN
    ALTER ROLE nex_import_edge NOLOGIN;
    EXECUTE format('REVOKE CONNECT ON DATABASE %I FROM nex_import_edge', current_database());
 ELSIF NEW.wid='@MAIN@' THEN
    ALTER ROLE nex_import_workspace NOLOGIN;
    EXECUTE format('REVOKE CONNECT ON DATABASE %I FROM nex_import_workspace', current_database());
 ELSE RAISE EXCEPTION 'unbound import'; END IF;
 RETURN NEW;
END
$retire$;
REVOKE ALL ON FUNCTION control.retire_site_import() FROM PUBLIC;
CREATE OR REPLACE TRIGGER retire_site_import AFTER INSERT OR UPDATE OF state ON control.import_batch
 FOR EACH ROW WHEN (NEW.state='sealed') EXECUTE FUNCTION control.retire_site_import();
COMMIT;
