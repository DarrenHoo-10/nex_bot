-- Keep imported revision rows, their RLS, writer guards, FKs and grants.
-- Neither preview nor confirmation reads these historical counters anymore.
DROP TRIGGER lifecycle_scope_chat_attachments ON app.chat_attachments;
DROP FUNCTION app.attachment_scope();
DROP TRIGGER lifecycle_scope_todos ON app.todos;
DROP TRIGGER routine_lifecycle ON app.agent_routines;
DROP FUNCTION app.todo_lifecycle();
DROP TRIGGER flush_bot_revisions ON control.pending_bot_revision;
DROP FUNCTION control.flush_bot_revisions();
DROP TABLE control.pending_bot_revision;
DELETE FROM control.bot_table_policy WHERE relation_name='control.pending_bot_revision';

-- Keep the live probes selective even for assistants with long histories.
CREATE INDEX bot_pending_topic_inputs ON app.agent_topic_inputs(wid,bot_id) WHERE status='pending';
CREATE INDEX bot_unknown_tools ON app.tool_calls(wid,bot_id,task_id,id) WHERE status='unknown';

-- Preserve 0351's existing KEY SHARE retirement barrier, including the
-- narrow exception for cleanup of an existing link. No staged increments.
CREATE OR REPLACE FUNCTION app.bump_bot_scope() RETURNS trigger LANGUAGE plpgsql
SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE
  w uuid:=app.current_wid();
  ids text[];
  assigned text;
  unchanged text;
  b record;
BEGIN
  IF app.importing(w) THEN RETURN NULL; END IF;
  IF TG_OP='UPDATE' THEN
    ids:=ARRAY[OLD.bot_id];
    IF OLD.bot_id IS DISTINCT FROM NEW.bot_id THEN
      assigned:=NEW.bot_id;
      ids:=array_append(ids,assigned);
    ELSE
      unchanged:=NEW.bot_id;
    END IF;
  ELSE
    SELECT array_agg(DISTINCT bot_id) INTO ids FROM scope_rows WHERE bot_id IS NOT NULL;
    IF ids IS NULL THEN RETURN NULL; END IF;
  END IF;
  FOR b IN SELECT bot.id,bot.status FROM app.bots bot
      WHERE bot.wid=w AND bot.id=ANY(ids) ORDER BY bot.id FOR KEY SHARE OF bot LOOP
    IF b.status IN ('deleted','archived') AND (TG_OP='INSERT' OR assigned=b.id OR
           (unchanged=b.id
            AND NOT EXISTS (SELECT FROM app.bot_lifecycle_operations
                WHERE wid=w AND bot_id=b.id AND phase<>'done'
                  AND id=current_setting('app.bot_cleanup_operation',true)))) THEN
      RAISE EXCEPTION 'retired bot' USING ERRCODE='23514';
    END IF;
  END LOOP;
  RETURN NULL;
END $$;

-- Replace installed hooks and their old 'revision' arguments atomically.
-- A partition's cloned UPDATE trigger is removed with the parent trigger.
DO $$
DECLARE hook record;
BEGIN
    FOR hook IN SELECT tgrelid::regclass AS rel, tgname FROM pg_trigger
      WHERE tgfoid='app.bump_bot_scope()'::regprocedure AND tgparentid=0
        AND tgname IN ('bot_scope_insert','bot_scope_delete','bot_scope_changed')
      ORDER BY tgrelid,tgname
    LOOP
        EXECUTE format('DROP TRIGGER %I ON %s',hook.tgname,hook.rel);
    END LOOP;
END $$;

UPDATE control.bot_table_policy SET scope_mode='guard' WHERE scope_mode='revision';
CREATE OR REPLACE FUNCTION control.register_bot_table(relation_name text, category text, reason text)
RETURNS void LANGUAGE sql AS $$
    INSERT INTO control.bot_table_policy VALUES($1,$2,$3,CASE WHEN $2='清理' THEN 'guard' ELSE 'none' END);
$$;

-- Replacing in place keeps the existing grant to import principals. The
-- post-migration inventory check must never recreate a DELETE transition
-- table: a deletion cannot introduce a reference to a retired assistant.
CREATE OR REPLACE FUNCTION control.attach_bot_scope() RETURNS void LANGUAGE plpgsql
SET search_path=pg_catalog,pg_temp AS $$
DECLARE
    missing text;
    item record;
    trig record;
    existing record;
BEGIN
    SELECT string_agg(n.nspname||'.'||c.relname, ', ' ORDER BY n.nspname,c.relname)
      INTO missing
      FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
      JOIN pg_attribute a ON a.attrelid=c.oid AND a.attname='bot_id' AND NOT a.attisdropped
      LEFT JOIN control.bot_table_policy p ON p.relation_name=n.nspname||'.'||c.relname
      WHERE n.nspname IN ('app','control') AND c.relkind IN ('r','p') AND p.relation_name IS NULL;
    IF missing IS NOT NULL THEN
        RAISE EXCEPTION 'unregistered bot_id tables: %',missing;
    END IF;
    -- PostgreSQL clones row triggers when the partitioned parent gains
    -- one. Visit ancestors first so a leaf never creates a conflicting
    -- UPDATE trigger. Plain INHERITS children own both triggers.
    FOR item IN
        SELECT c.oid AS rel,p.scope_mode,i.inhparent AS parent_rel,c.relispartition,
                 pp.scope_mode AS parent_mode
          FROM control.bot_table_policy p
          JOIN pg_class c ON c.oid=to_regclass(p.relation_name)
          JOIN pg_attribute a ON a.attrelid=c.oid AND a.attname='bot_id' AND NOT a.attisdropped
          LEFT JOIN pg_inherits i ON i.inhrelid=c.oid AND EXISTS(
              SELECT FROM pg_attribute pa WHERE pa.attrelid=i.inhparent
               AND pa.attname='bot_id' AND NOT pa.attisdropped)
          LEFT JOIN control.bot_table_policy pp ON to_regclass(pp.relation_name)=i.inhparent
          WHERE c.relkind IN ('r','p')
          ORDER BY (SELECT count(*) FROM pg_partition_ancestors(c.oid) AS a(rel) WHERE a.rel<>c.oid),
                   p.relation_name
    LOOP
        IF item.parent_rel IS NOT NULL AND item.scope_mode IS DISTINCT FROM item.parent_mode THEN
            RAISE EXCEPTION 'inconsistent bot scope modes on % and %',item.parent_rel::regclass,item.rel::regclass;
        END IF;
        CONTINUE WHEN item.scope_mode='none';
        -- Statement triggers only fire on the named target, including
        -- direct writes to an intermediate partition or a leaf.
        FOR trig IN SELECT * FROM (VALUES
          ('bot_scope_insert','INSERT','REFERENCING NEW TABLE AS scope_rows FOR EACH STATEMENT',4),
          ('bot_scope_changed','UPDATE','FOR EACH ROW',17)
        ) AS hooks(name,op,bind_rows,bits) LOOP
            SELECT t.tgfoid,t.tgenabled,t.tgtype,t.tgnargs,t.tgnewtable,t.tgoldtable,
                   t.tgqual IS NOT NULL OR cardinality(t.tgattr)>0 AS restricted,
                   parent.tgrelid AS cloned_from
              INTO existing FROM pg_trigger t
              LEFT JOIN pg_trigger parent ON parent.oid=t.tgparentid AND parent.tgname=t.tgname
              WHERE t.tgrelid=item.rel AND t.tgname=trig.name;
            IF NOT FOUND THEN
                IF trig.op='UPDATE' AND item.relispartition THEN
                    RAISE EXCEPTION 'missing cloned bot scope trigger on %',item.rel::regclass;
                END IF;
                EXECUTE format('CREATE TRIGGER %I AFTER %s ON %s %s EXECUTE FUNCTION app.bump_bot_scope()',
                  trig.name,trig.op,item.rel::regclass,trig.bind_rows);
            ELSIF existing.tgfoid<>'app.bump_bot_scope()'::regprocedure
                OR existing.tgenabled NOT IN ('O','A') OR existing.tgtype<>trig.bits OR existing.restricted
                OR (trig.op='UPDATE' AND existing.cloned_from IS DISTINCT FROM
                    (CASE WHEN item.relispartition THEN item.parent_rel END))
                OR existing.tgnargs<>0
                OR (trig.op='INSERT' AND existing.tgnewtable IS DISTINCT FROM 'scope_rows')
                OR existing.tgoldtable IS NOT NULL THEN
                RAISE EXCEPTION 'invalid bot scope trigger % on %',trig.name,item.rel::regclass;
            END IF;
        END LOOP;
    END LOOP;
END $$;
SELECT control.attach_bot_scope();
