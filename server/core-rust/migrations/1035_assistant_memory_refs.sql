-- A NULL version denotes the current row. Historical versions may use the
-- entire bigint range. The JSON, including any extra fields, stays on the
-- source row and can be addressed there by ord - 1.
CREATE TABLE app.assistant_memory_refs (
    wid uuid NOT NULL REFERENCES control.workspace,
    memory_id text NOT NULL,
    history_version bigint,
    ord bigint NOT NULL CHECK (ord > 0),
    ref_id text,
    ref_hash text,
    ref_bot_id text
) PARTITION BY LIST ((octet_length(memory_id) + coalesce(octet_length(ref_id),0) <= 2400));

-- Keep the normal covering index below the PG17 8 KiB btree tuple limit
-- even for incompressible UTF-8. The overflow partition supports the same
-- equality probe with a hash index and a full text recheck. No length
-- predicate or digest comparison is required from readers under RLS.
CREATE TABLE app.assistant_memory_refs_short PARTITION OF app.assistant_memory_refs FOR VALUES IN (true);
CREATE TABLE app.assistant_memory_refs_long PARTITION OF app.assistant_memory_refs FOR VALUES IN (false);
REVOKE ALL ON app.assistant_memory_refs,app.assistant_memory_refs_short,app.assistant_memory_refs_long FROM PUBLIC;

CREATE FUNCTION app.expand_assistant_memory_refs(raw_refs text)
RETURNS TABLE(ord bigint,ref_id text,ref_hash text,ref_bot_id text)
LANGUAGE sql IMMUTABLE STRICT ROWS 8 SET search_path=pg_catalog,pg_temp AS $$
    SELECT n,item->>'id',item->>'hash',item->>'botId'
    FROM jsonb_array_elements(raw_refs::jsonb) WITH ORDINALITY AS refs(item,n)
$$;
REVOKE ALL ON FUNCTION app.expand_assistant_memory_refs(text) FROM PUBLIC;

-- The source statement already passed FORCE RLS and the writer fence.
-- Keep direct writes to this projection out of both runtime and import
-- grants. Transition tables include COPY, upserts and multi-row cleanup.
CREATE FUNCTION app.index_assistant_memory_refs() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE history boolean := TG_TABLE_NAME='assistant_memory_versions';
BEGIN
    IF TG_OP='INSERT' THEN
        IF NOT EXISTS (SELECT FROM refs_after) THEN RETURN NULL; END IF;
        INSERT INTO app.assistant_memory_refs
        SELECT n.wid,n.id,CASE WHEN history THEN n.version END,r.*
        FROM refs_after n CROSS JOIN LATERAL app.expand_assistant_memory_refs(n.refs_json) r;
    ELSIF TG_OP='DELETE' THEN
        IF NOT EXISTS (SELECT FROM refs_before) THEN RETURN NULL; END IF;
        IF history THEN
            DELETE FROM app.assistant_memory_refs r USING refs_before o
            WHERE (r.wid,r.memory_id,r.history_version)=(o.wid,o.id,o.version);
        ELSE
            DELETE FROM app.assistant_memory_refs r USING refs_before o
            WHERE (r.wid,r.memory_id)=(o.wid,o.id) AND r.history_version IS NULL;
        END IF;
    ELSE
        -- Both tables have immutable, unique (wid,legacy_seq). Match even
        -- renamed keys, removing all old positions before inserting any new
        -- ones. A current memory's own version is not part of its key.
        -- Avoid firing projection write guards on metadata-only edits.
        IF NOT EXISTS (
            SELECT FROM refs_before o JOIN refs_after n USING(wid,legacy_seq)
            WHERE o.id<>n.id OR (history AND o.version<>n.version) OR o.refs_json<>n.refs_json
        ) THEN RETURN NULL; END IF;
        DELETE FROM app.assistant_memory_refs r
        USING refs_before o JOIN refs_after n USING(wid,legacy_seq)
        WHERE (r.wid,r.memory_id)=(o.wid,o.id)
          AND ((history AND r.history_version=o.version) OR (NOT history AND r.history_version IS NULL))
          AND (o.id<>n.id OR (history AND o.version<>n.version) OR o.refs_json<>n.refs_json);
        INSERT INTO app.assistant_memory_refs
        SELECT n.wid,n.id,CASE WHEN history THEN n.version END,r.*
        FROM refs_before o JOIN refs_after n USING(wid,legacy_seq)
        CROSS JOIN LATERAL app.expand_assistant_memory_refs(n.refs_json) r
        WHERE o.id<>n.id OR (history AND o.version<>n.version) OR o.refs_json<>n.refs_json;
    END IF;
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION app.index_assistant_memory_refs() FROM PUBLIC;

-- Install the triggers before taking the backfill snapshot. SQLx applies
-- the file in one transaction. Fail closed if the migration owner would
-- see only a subset of the two FORCE RLS tables.
DO $$
DECLARE t regclass; previous_rls text := current_setting('row_security');
BEGIN
    FOREACH t IN ARRAY ARRAY['app.assistant_memories','app.assistant_memory_versions']::regclass[] LOOP
        EXECUTE format('CREATE TRIGGER memory_refs_insert AFTER INSERT ON %s
            REFERENCING NEW TABLE AS refs_after FOR EACH STATEMENT
            EXECUTE FUNCTION app.index_assistant_memory_refs()',t);
        EXECUTE format('CREATE TRIGGER memory_refs_delete AFTER DELETE ON %s
            REFERENCING OLD TABLE AS refs_before FOR EACH STATEMENT
            EXECUTE FUNCTION app.index_assistant_memory_refs()',t);
        EXECUTE format('CREATE TRIGGER memory_refs_update AFTER UPDATE ON %s
            REFERENCING OLD TABLE AS refs_before NEW TABLE AS refs_after FOR EACH STATEMENT
            EXECUTE FUNCTION app.index_assistant_memory_refs()',t);
    END LOOP;
    -- A fresh forward-only database can have an owner subject to FORCE
    -- RLS. Only skip the scan for physically empty heaps; a filtered
    -- SELECT or a row estimate cannot prove absence of data.
    IF pg_catalog.pg_relation_size('app.assistant_memories'::regclass)=0
       AND pg_catalog.pg_relation_size('app.assistant_memory_versions'::regclass)=0
    THEN RETURN; END IF;
    SET LOCAL row_security=off;
    INSERT INTO app.assistant_memory_refs
    SELECT m.wid,m.id,m.history_version,r.*
    FROM (
        SELECT wid,id,NULL::bigint AS history_version,refs_json FROM app.assistant_memories
        UNION ALL
        SELECT wid,id,version,refs_json FROM app.assistant_memory_versions
    ) m CROSS JOIN LATERAL app.expand_assistant_memory_refs(m.refs_json) r;
    PERFORM set_config('row_security',previous_rls,true);
END $$;

CREATE INDEX assistant_memory_refs_source ON app.assistant_memory_refs_short(wid,ref_id,memory_id);
CREATE INDEX assistant_memory_refs_overflow ON app.assistant_memory_refs_long USING hash(ref_id);
CREATE UNIQUE INDEX assistant_memory_refs_order ON app.assistant_memory_refs_short
    (wid,memory_id,history_version,ord) NULLS NOT DISTINCT;
CREATE UNIQUE INDEX assistant_memory_refs_long_order ON app.assistant_memory_refs_long
    (wid,memory_id,history_version,ord) NULLS NOT DISTINCT;

SELECT control.protect('app.assistant_memory_refs');
SELECT control.protect('app.assistant_memory_refs_short');
SELECT control.protect('app.assistant_memory_refs_long');
-- All maintenance targets the parent. PostgreSQL clones its row guard on
-- both partitions and runs its statement guards once for the entire batch.
SELECT control.guard('app.assistant_memory_refs');

-- The provisioners grant ALL TABLES IN SCHEMA app before applying exceptions.
-- Follow 0695 and narrow the grants after the blanket grant on every call.
ALTER FUNCTION control.provision(uuid,name,text) RENAME TO provision_before_memory_refs;
CREATE FUNCTION control.provision(w uuid,login_role name,p text) RETURNS void
LANGUAGE plpgsql SET search_path=pg_catalog,pg_temp AS $$
BEGIN
    PERFORM control.provision_before_memory_refs(w,login_role,p);
    IF p IN ('runtime','import') THEN
        EXECUTE format('REVOKE INSERT,UPDATE,DELETE ON app.assistant_memory_refs,
            app.assistant_memory_refs_short,app.assistant_memory_refs_long FROM %I',login_role);
    END IF;
END $$;
ALTER FUNCTION control.provision_shared(uuid,name) RENAME TO provision_shared_before_memory_refs;
CREATE FUNCTION control.provision_shared(w uuid,login_role name) RETURNS void
LANGUAGE plpgsql SET search_path=pg_catalog,pg_temp AS $$
BEGIN
    PERFORM control.provision_shared_before_memory_refs(w,login_role);
    EXECUTE format('REVOKE INSERT,UPDATE,DELETE ON app.assistant_memory_refs,
        app.assistant_memory_refs_short,app.assistant_memory_refs_long FROM %I',login_role);
END $$;
REVOKE ALL ON FUNCTION control.provision(uuid,name,text),control.provision_before_memory_refs(uuid,name,text),
    control.provision_shared(uuid,name),control.provision_shared_before_memory_refs(uuid,name) FROM PUBLIC;

-- Match both role name and OID. Forward-only shadow/import principals
-- have had all app table access revoked and must remain excluded.
DO $$
DECLARE role_name name;
BEGIN
    FOR role_name IN
        SELECT DISTINCT r.rolname FROM (
            SELECT login,role_oid FROM control.principal WHERE purpose IN ('runtime','shadow','import')
            UNION ALL
            SELECT login,role_oid FROM control.shared_principal WHERE purpose='runtime'
        ) a JOIN pg_catalog.pg_roles r ON r.oid=a.role_oid AND r.rolname=a.login
        WHERE has_table_privilege(r.oid,'app.assistant_memories','SELECT')
          AND has_table_privilege(r.oid,'app.assistant_memory_versions','SELECT')
    LOOP
        EXECUTE format('GRANT SELECT ON app.assistant_memory_refs,
            app.assistant_memory_refs_short,app.assistant_memory_refs_long TO %I',role_name);
    END LOOP;
    IF EXISTS (SELECT FROM pg_catalog.pg_roles WHERE rolname='nex_controller') THEN
        GRANT SELECT,MAINTAIN ON app.assistant_memory_refs,
            app.assistant_memory_refs_short,app.assistant_memory_refs_long TO nex_controller;
    END IF;
    IF EXISTS (SELECT FROM pg_catalog.pg_roles WHERE rolname='nex_return_reader') THEN
        GRANT SELECT ON app.assistant_memory_refs,
            app.assistant_memory_refs_short,app.assistant_memory_refs_long TO nex_return_reader;
    END IF;
END $$;
