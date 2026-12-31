SELECT (SELECT count(*)=2 FROM control.workspace)
 AND (SELECT count(*)=2 FROM control.workspace WHERE
   (wid='@MAIN@' AND legacy_key='@KEY@' OR wid='@EDGE@' AND legacy_key='edge')
   AND public_core_id='@CORE@' AND status='active')
 AND NOT EXISTS(SELECT FROM pg_roles r WHERE r.rolname IN (
    'nex_controller','nex_return_reader','nex_backup','nex_import_edge','nex_import_workspace',
    'nex_edge','nex_workspace','nex_shadow') AND
   (r.rolconfig IS NOT NULL OR EXISTS(SELECT FROM pg_db_role_setting WHERE setrole=r.oid)))
 AND NOT EXISTS (
   SELECT FROM control.principal p CROSS JOIN (VALUES
     ('app.session_metadata(text,jsonb)',ARRAY['nex_workspace','nex_import_workspace']),
     ('app.memory_source_hash(text)',ARRAY['nex_workspace','nex_import_workspace']),
     ('app.library_retire_matters(uuid,text[],boolean)',ARRAY['nex_workspace']),
     ('app.library_automatic_content(uuid,text)',ARRAY['nex_workspace']),
     ('app.chat_group_execution(text)',ARRAY['nex_workspace','nex_shadow'])
   ) f(signature,allowed)
   WHERE (f.signature <> 'app.chat_group_execution(text)' OR to_regprocedure(f.signature) IS NOT NULL)
     AND has_function_privilege(p.role_oid,to_regprocedure(f.signature),'EXECUTE')
         IS DISTINCT FROM (p.login::text=ANY(f.allowed)))
 AND has_table_privilege('nex_workspace','app.assistant_memory_refs','SELECT')
 AND NOT EXISTS (
   SELECT FROM control.principal p CROSS JOIN pg_catalog.pg_partition_tree('app.assistant_memory_refs') t
   WHERE has_any_column_privilege(p.role_oid,t.relid,'INSERT,UPDATE')
      OR has_table_privilege(p.role_oid,t.relid,'DELETE,TRUNCATE,TRIGGER'))
 AND pg_has_role('nex_controller','pg_signal_backend','MEMBER')
 AND has_function_privilege('nex_controller','control.freeze(uuid,uuid,bigint)','EXECUTE')
 AND NOT EXISTS(SELECT FROM pg_proc p JOIN pg_namespace n ON n.oid=p.pronamespace
     WHERE n.nspname IN ('app','control')
       AND p.oid <> 'control.freeze(uuid,uuid,bigint)'::regprocedure
       AND has_function_privilege('nex_controller',p.oid,'EXECUTE'))
 AND pg_has_role('nex_backup','pg_read_all_data','MEMBER')
 AND (SELECT count(*)=3 FROM pg_roles WHERE rolname IN ('nex_return_reader','nex_controller','nex_backup')
      AND rolbypassrls AND rolcanlogin AND NOT (rolsuper OR rolcreaterole OR rolcreatedb OR rolreplication))
 AND (SELECT count(*)=5 FROM control.principal p JOIN pg_roles r ON r.oid=p.role_oid AND r.rolname=p.login
      WHERE (p.login,p.wid,p.purpose) IN (
       ('nex_import_edge','@EDGE@','import'),('nex_import_workspace','@MAIN@','import'),
       ('nex_edge','@EDGE@','edge'),('nex_workspace','@MAIN@','runtime'),('nex_shadow','@MAIN@','shadow'))
       AND NOT (r.rolsuper OR r.rolbypassrls OR r.rolcreatedb OR r.rolcreaterole OR r.rolreplication)
       AND (p.purpose<>'import' OR has_database_privilege(r.oid,current_database(),'CONNECT')=r.rolcanlogin)
       AND r.rolcanlogin=(p.purpose<>'import' OR NOT EXISTS(
         SELECT FROM control.import_batch b WHERE b.wid=p.wid AND b.state='sealed')))
 -- Use effective privileges (including role inheritance and PUBLIC).
 -- Required access must cover the whole table. A single extra column,
 -- or the ability to grant even an allowed privilege, is a mismatch.
 AND NOT EXISTS (
   SELECT FROM (VALUES
     ('control.shared_feishu_apps'::regclass,true),
     ('control.feishu_account_bindings'::regclass,true),
     ('control.feishu_account_codes'::regclass,true),
     ('control.feishu_group_claims'::regclass,true),
     ('control.feishu_group_members'::regclass,true),
     ('control.feishu_router_inbox'::regclass,true),
     ('control.feishu_sends'::regclass,false),
     ('control.feishu_handoffs'::regclass,false),
     ('control.feishu_private_chats'::regclass,false)
   ) t(rel,importable)
   CROSS JOIN LATERAL (VALUES
     ('nex_edge'::regrole,ARRAY['SELECT','INSERT','UPDATE','DELETE']),
     ('nex_import_edge'::regrole,CASE WHEN t.importable THEN ARRAY['SELECT','INSERT'] ELSE '{}'::text[] END),
     ('nex_import_workspace'::regrole,'{}'::text[]),
     ('nex_controller'::regrole,ARRAY['SELECT','MAINTAIN'])
   ) r(role_id,allowed)
   CROSS JOIN (VALUES
     ('SELECT',true),('INSERT',true),('UPDATE',true),('REFERENCES',true),
     ('DELETE',false),('TRUNCATE',false),('TRIGGER',false),('MAINTAIN',false)
   ) p(priv,has_columns)
   WHERE has_table_privilege(r.role_id,t.rel,p.priv) IS DISTINCT FROM (p.priv=ANY(r.allowed))
      OR has_table_privilege(r.role_id,t.rel,p.priv||' WITH GRANT OPTION')
      OR CASE WHEN p.has_columns THEN
           has_any_column_privilege(r.role_id,t.rel,
             CASE WHEN p.priv=ANY(r.allowed) THEN p.priv||' WITH GRANT OPTION' ELSE p.priv END)
         ELSE false END)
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
