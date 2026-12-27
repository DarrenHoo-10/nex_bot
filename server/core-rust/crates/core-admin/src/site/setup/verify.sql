SELECT (SELECT count(*)=2 FROM control.workspace)
 AND (SELECT count(*)=2 FROM control.workspace WHERE
   (wid='@MAIN@' AND legacy_key='@KEY@' OR wid='@EDGE@' AND legacy_key='edge')
   AND public_core_id='@CORE@' AND status='active')
 AND NOT EXISTS(SELECT FROM pg_roles r WHERE r.rolname IN (
    'nex_controller','nex_return_reader','nex_backup','nex_import_edge','nex_import_workspace',
    'nex_edge','nex_workspace','nex_shadow') AND
   (r.rolconfig IS NOT NULL OR EXISTS(SELECT FROM pg_db_role_setting WHERE setrole=r.oid)))
 AND pg_has_role('nex_controller','pg_signal_backend','MEMBER')
 AND pg_has_role('nex_backup','pg_read_all_data','MEMBER')
 AND (SELECT count(*)=3 FROM pg_roles WHERE rolname IN ('nex_return_reader','nex_controller','nex_backup')
      AND rolbypassrls AND rolcanlogin AND NOT (rolsuper OR rolcreaterole OR rolcreatedb OR rolreplication))
 AND (SELECT count(*)=5 FROM control.principal p JOIN pg_roles r ON r.oid=p.role_oid AND r.rolname=p.login
      WHERE (p.login,p.wid,p.purpose) IN (
       ('nex_import_edge','@EDGE@','import'),('nex_import_workspace','@MAIN@','import'),
       ('nex_edge','@EDGE@','edge'),('nex_workspace','@MAIN@','runtime'),('nex_shadow','@MAIN@','shadow'))
       AND NOT (r.rolsuper OR r.rolbypassrls OR r.rolcreatedb OR r.rolcreaterole OR r.rolreplication)
       AND r.rolcanlogin=(p.purpose<>'import' OR NOT EXISTS(
         SELECT FROM control.import_batch b WHERE b.wid=p.wid AND b.state='sealed')))
 AND NOT EXISTS(SELECT FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
   WHERE c.relkind IN ('r','p') AND n.nspname IN ('app','control') AND (
     NOT has_table_privilege('nex_controller',c.oid,'SELECT')
     OR NOT has_table_privilege('nex_controller',c.oid,'MAINTAIN')
     OR NOT has_table_privilege('nex_return_reader',c.oid,'SELECT')
     OR has_table_privilege('nex_backup',c.oid,'INSERT,UPDATE,DELETE,TRUNCATE,TRIGGER')
     OR has_any_column_privilege('nex_backup',c.oid,'INSERT,UPDATE')
     OR has_table_privilege('nex_return_reader',c.oid,'INSERT,UPDATE,DELETE,TRUNCATE,TRIGGER')
     OR has_any_column_privilege('nex_return_reader',c.oid,'INSERT,UPDATE')
     OR (c.oid NOT IN ('control.authority'::regclass,'control.lease'::regclass) AND (
         has_table_privilege('nex_controller',c.oid,'INSERT,UPDATE,DELETE,TRUNCATE,TRIGGER')
         OR has_any_column_privilege('nex_controller',c.oid,'INSERT,UPDATE')))))
 AND EXISTS(SELECT FROM pg_trigger WHERE tgname='retire_site_import' AND tgenabled='O'
   AND tgrelid='control.import_batch'::regclass);
