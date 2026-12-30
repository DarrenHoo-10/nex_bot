-- One inventory for doctor and the importer. Check actual grants, including
-- column grants and privileges inherited from PUBLIC.
WITH objects AS MATERIALIZED (
  SELECT c.oid,c.relkind,n.nspname
  FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid=c.relnamespace
  WHERE n.nspname IN ('app','control','public')
), imports AS MATERIALIZED (
  SELECT p.wid,p.login,p.role_oid,w.legacy_key='edge' AS gateway,
         NOT EXISTS(SELECT FROM control.import_batch b WHERE b.wid=p.wid AND b.state='sealed') AS active
  FROM control.principal p JOIN control.workspace w ON w.wid=p.wid
  WHERE p.purpose='import'
), subjects AS MATERIALIZED (
  SELECT r.oid,r.rolname,r.rolcanlogin,r.rolbypassrls,
         r.rolsuper OR r.rolcreatedb OR r.rolcreaterole OR r.rolreplication
             OR r.rolconfig IS NOT NULL AS privileged,
         i.gateway,i.active,i.role_oid IS NULL AS controller
  FROM pg_catalog.pg_roles r LEFT JOIN imports i ON i.role_oid=r.oid AND i.login=r.rolname
  WHERE r.rolname=current_user OR i.role_oid IS NOT NULL
), required_functions AS (
  SELECT unnest(ARRAY[
    'control.allowed(uuid,text[])'::regprocedure,
    'control.check_read(uuid,bigint,uuid)'::regprocedure,
    'control.check_writer(uuid)'::regprocedure,
    'control.import_open(uuid)'::regprocedure,
    'control.start_batch(bytea,text)'::regprocedure,
    'control.bind_batch(uuid)'::regprocedure,
    'control.finish_batch(uuid)'::regprocedure,
    'control.attach_bot_scope()'::regprocedure
  ]) AS oid
), control_targets AS (
  SELECT t::regclass::oid AS oid FROM unnest($1::text[]) t
), workspace_targets AS (
  SELECT t::regclass::oid AS oid FROM unnest($2::text[]) t
), feishu_tables AS (
  SELECT t::regclass::oid AS oid, true AS imported FROM unnest($3::text[]) t
  UNION ALL
  SELECT unnest(ARRAY['control.feishu_sends','control.feishu_handoffs',
                      'control.feishu_private_chats']::regclass[])::oid, false
), feishu_roles AS (
  SELECT oid, controller, NOT controller AND gateway AS public_import, false AS live
    FROM subjects
  UNION ALL
  SELECT r.oid, false, false, true
    FROM control.principal p JOIN control.workspace w USING(wid)
    JOIN pg_catalog.pg_roles r ON r.oid=p.role_oid AND r.rolname=p.login
    WHERE p.purpose='edge' AND w.legacy_key='edge'
), feishu_access AS (
  SELECT r.oid AS who,t.oid AS tbl,r.controller,r.live,
         r.live OR (r.public_import AND t.imported) AS can_insert
    FROM feishu_roles r CROSS JOIN feishu_tables t
)
SELECT session_user=current_user AND NOT pg_is_in_recovery()
  -- The legacy table and restore grants can survive the cutover, but
  -- a left-over writer would put account operations back on one counter.
  AND NOT EXISTS (
    SELECT FROM pg_catalog.pg_trigger t
      JOIN pg_catalog.pg_proc p ON p.oid=t.tgfoid
      WHERE p.pronamespace='control'::regnamespace AND t.tgenabled<>'D'
        AND p.proname IN ('edge_changed','feishu_statement_changed')
  )
  AND (SELECT count(*)=2 AND count(DISTINCT gateway)=2 FROM imports)
  AND (SELECT count(*)=3 FROM subjects)
  -- All writes to the projection, including its physical partitions,
  -- belong to the source triggers. Only runtime and W import generate hashes.
  AND NOT EXISTS (
    SELECT FROM control.principal p JOIN control.workspace w USING(wid)
    WHERE has_function_privilege(p.role_oid,'app.memory_source_hash(text)','EXECUTE')
          IS DISTINCT FROM (p.purpose IN ('runtime','import') AND w.legacy_key<>'edge')
       OR (p.purpose='runtime' AND NOT has_table_privilege(p.role_oid,'app.assistant_memory_refs','SELECT'))
       OR EXISTS(SELECT FROM pg_catalog.pg_partition_tree('app.assistant_memory_refs') t
                 WHERE has_any_column_privilege(p.role_oid,t.relid,'INSERT,UPDATE')
                    OR has_table_privilege(p.role_oid,t.relid,'DELETE,TRUNCATE,TRIGGER'))
  )
  AND (SELECT count(*)=4 FROM feishu_roles)
  AND (SELECT count(*)=9 AND count(DISTINCT oid)=9 FROM feishu_tables)
  -- Whole-table grants are required for the intended operations. Even
  -- one extra column, via PUBLIC or an inherited role, is too much.
  AND NOT EXISTS (
    SELECT FROM feishu_access WHERE
      CASE WHEN controller OR can_insert THEN NOT has_table_privilege(who,tbl,'SELECT')
           ELSE has_any_column_privilege(who,tbl,'SELECT') END
      OR CASE WHEN can_insert THEN NOT has_table_privilege(who,tbl,'INSERT')
              ELSE has_any_column_privilege(who,tbl,'INSERT') END
      OR CASE WHEN live THEN NOT has_table_privilege(who,tbl,'UPDATE')
              ELSE has_any_column_privilege(who,tbl,'UPDATE') END
      OR has_table_privilege(who,tbl,'DELETE') <> live
      OR has_table_privilege(who,tbl,'MAINTAIN') <> controller
      OR has_table_privilege(who,tbl,'TRUNCATE,TRIGGER')
      OR has_any_column_privilege(who,tbl,'REFERENCES')
      -- No role may delegate its otherwise permitted operations. These
      -- effective checks include inherited grants and column-only options.
      OR has_table_privilege(who,tbl,'SELECT WITH GRANT OPTION,INSERT WITH GRANT OPTION,
          UPDATE WITH GRANT OPTION,DELETE WITH GRANT OPTION,MAINTAIN WITH GRANT OPTION')
      OR has_any_column_privilege(who,tbl,'SELECT WITH GRANT OPTION,INSERT WITH GRANT OPTION,
          UPDATE WITH GRANT OPTION')
  )
  AND NOT EXISTS (
    SELECT FROM subjects r WHERE r.privileged OR r.rolbypassrls<>r.controller
      OR EXISTS(SELECT FROM pg_catalog.pg_db_role_setting WHERE setrole=r.oid)
      OR EXISTS(SELECT FROM pg_catalog.pg_database WHERE datdba=r.oid)
      OR has_database_privilege(r.oid,current_database(),'CREATE')
      OR NOT has_schema_privilege(r.oid,'app','USAGE')
      OR NOT has_schema_privilege(r.oid,'control','USAGE')
      OR EXISTS(SELECT FROM pg_catalog.pg_namespace n
                WHERE n.nspowner=r.oid OR has_schema_privilege(r.oid,n.oid,'CREATE'))
      OR EXISTS(SELECT FROM pg_catalog.pg_proc WHERE proowner=r.oid)
      -- Stored generated columns run as their writer. Only W's import
      -- writes session metadata and memory source hashes.
      OR has_function_privilege(r.oid,'app.session_metadata(text,jsonb)','EXECUTE')
         IS DISTINCT FROM (NOT r.controller AND NOT r.gateway)
      OR (r.controller AND has_function_privilege(r.oid,'app.memory_source_hash(text)','EXECUTE'))
      OR has_function_privilege(r.oid,'app.library_retire_matters(uuid,text[],boolean)','EXECUTE')
      OR has_function_privilege(r.oid,'app.library_automatic_content(uuid,text)','EXECUTE')
      OR has_function_privilege(r.oid,'app.chat_group_execution(text)','EXECUTE')
      -- Plan owns TEMP staging tables through the last page. A just-closed
      -- importer may still be ending its session when the controller checks.
      OR EXISTS(SELECT FROM pg_catalog.pg_class WHERE relowner=r.oid
                AND (r.controller OR relpersistence<>'t'))
      OR EXISTS(SELECT FROM pg_catalog.pg_auth_members m WHERE m.member=r.oid
                AND (NOT r.controller OR m.roleid<>'pg_signal_backend'::regrole OR m.admin_option))
      OR EXISTS(SELECT FROM objects o WHERE
          (o.relkind='S' AND has_sequence_privilege(r.oid,o.oid,'USAGE,UPDATE'))
          OR (o.relkind IN ('r','p','v','f','m') AND (
             has_table_privilege(r.oid,o.oid,'UPDATE,TRUNCATE,TRIGGER')
             OR ((NOT r.controller OR o.oid<>'control.lease'::regclass)
                 AND has_table_privilege(r.oid,o.oid,'DELETE'))
             OR ((NOT r.controller OR o.oid<>'control.authority'::regclass)
                 AND has_any_column_privilege(r.oid,o.oid,'UPDATE'))
             OR ((r.controller OR (o.nspname<>'app' AND o.oid NOT IN (SELECT oid FROM control_targets)))
                 AND has_any_column_privilege(r.oid,o.oid,'INSERT'))
          )))
      OR EXISTS(SELECT FROM pg_catalog.pg_proc p
          WHERE p.pronamespace='control'::regnamespace
            AND has_function_privilege(r.oid,p.oid,'EXECUTE')
            AND NOT (CASE WHEN r.controller THEN p.oid='control.freeze(uuid,uuid,bigint)'::regprocedure
                 ELSE p.oid IN (SELECT oid FROM required_functions)
                 END))
  )
  AND EXISTS(
    SELECT FROM subjects r WHERE r.controller AND r.rolcanlogin
      AND has_database_privilege(r.oid,current_database(),'CONNECT')
      AND pg_has_role(r.oid,'pg_signal_backend','USAGE')
      AND has_function_privilege(r.oid,'pg_catalog.pg_control_system()','EXECUTE')
      AND has_function_privilege(r.oid,'control.freeze(uuid,uuid,bigint)','EXECUTE')
      AND has_table_privilege(r.oid,'control.lease','DELETE')
      AND NOT EXISTS(
          SELECT FROM pg_catalog.pg_attribute a WHERE a.attrelid='control.authority'::regclass
          AND a.attnum>0 AND NOT a.attisdropped
          AND has_column_privilege(r.oid,a.attrelid,a.attnum,'UPDATE')
              <> (a.attname IN ('phase','cut_id','cut_epoch','owner_boot')))
      AND NOT EXISTS(
          SELECT FROM objects o WHERE o.nspname IN ('app','control') AND (
            (o.relkind='S' AND NOT has_sequence_privilege(r.oid,o.oid,'SELECT'))
            OR (o.relkind IN ('r','p','v','f','m') AND NOT has_table_privilege(r.oid,o.oid,'SELECT'))
            OR (o.relkind IN ('r','p') AND NOT has_table_privilege(r.oid,o.oid,'MAINTAIN'))))
  )
  AND NOT EXISTS(
    SELECT FROM subjects r WHERE NOT r.controller AND (
        r.rolcanlogin<>r.active
        OR has_database_privilege(r.oid,current_database(),'CONNECT')<>r.active
        OR NOT has_database_privilege(r.oid,current_database(),'TEMP')
        OR NOT has_function_privilege(r.oid,'app.current_wid()','EXECUTE')
        OR NOT has_function_privilege(r.oid,'app.importing(uuid)','EXECUTE')
        OR NOT has_table_privilege(r.oid,'control.bot_table_policy','SELECT')
        OR EXISTS(SELECT FROM required_functions f WHERE NOT has_function_privilege(r.oid,f.oid,'EXECUTE'))
        OR EXISTS(
           SELECT FROM (
             SELECT oid FROM control_targets WHERE r.gateway
             UNION ALL SELECT oid FROM workspace_targets WHERE NOT r.gateway
             UNION ALL SELECT 'control.import_chunk'::regclass
             UNION ALL SELECT 'control.import_watermark'::regclass
           ) t WHERE NOT has_table_privilege(r.oid,t.oid,'INSERT')
                  OR NOT has_table_privilege(r.oid,t.oid,'SELECT'))
    )
  )
