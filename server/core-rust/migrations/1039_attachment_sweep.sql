-- Unbound files are inspected in a repeatable-read snapshot. A new URL can
-- rescue one even when no chat metadata, clock or sync cursor changes.
-- External consumers use substring semantics (including legacy ID prefixes).
ALTER TABLE app.chat_attachments ADD COLUMN reference_xid xid8;
CREATE INDEX attachment_unbound_prefix ON app.chat_attachments(wid,(left(id,8)))
    WHERE message_id IS NULL;

-- Indirect visibility can also change without editing a URL (e.g. unarchive
-- a group, approve a document or restore an episode's source). Keep the last
-- top-level XID per writer and dependency class, never a shared counter.
-- An overwritten stamp is covered by its replacement: a snapshot seeing
-- that backend's later commit necessarily sees its earlier commits too.
CREATE TABLE app.attachment_visibility (
    wid uuid NOT NULL REFERENCES control.workspace,
    memory_only boolean NOT NULL,
    writer integer NOT NULL,
    changed_by xid8 NOT NULL,
    PRIMARY KEY(wid,memory_only,writer)
);
CREATE INDEX attachment_visibility_recent ON app.attachment_visibility(wid,changed_by);
SELECT control.protect('app.attachment_visibility');
SELECT control.guard('app.attachment_visibility');

CREATE FUNCTION app.attachment_link_changed() RETURNS trigger
LANGUAGE plpgsql SET search_path=pg_catalog,pg_temp AS $$
DECLARE body text; prefixes text[]; lost boolean; archived boolean;
BEGIN
    CASE TG_TABLE_NAME
        WHEN 'todo_attachments' THEN
            IF app.importing(NEW.wid) THEN RETURN NULL; END IF;
            -- Historical todo links may outlive both the bot and the
            -- attachment. The sweeper also checks live todos on DELETE.
            IF EXISTS(SELECT FROM app.chat_attachments a WHERE a.wid=NEW.wid AND a.id=NEW.attachment_id
                       AND a.message_id IS NULL AND (a.bot_id IS NULL OR EXISTS(
                         SELECT FROM app.bots b WHERE b.wid=a.wid AND b.id=a.bot_id AND b.status='active'))) THEN
                UPDATE app.chat_attachments SET reference_xid=pg_current_xact_id()
                 WHERE wid=NEW.wid AND id=NEW.attachment_id;
                IF NOT FOUND THEN
                    RAISE EXCEPTION 'attachment withdrawn concurrently' USING ERRCODE='40001';
                END IF;
            END IF;
            RETURN NULL;
        WHEN 'agent_jobs' THEN body := concat_ws(E'\n',NEW.brief_json,NEW.progress);
        WHEN 'agent_job_reports' THEN body := concat_ws(E'\n',NEW.summary,NEW.question,NEW.detail);
        WHEN 'bot_cli_dispatches' THEN body := concat_ws(E'\n',NEW.result_text,NEW.question);
        WHEN 'conversation_episodes' THEN body := concat_ws(E'\n',NEW.title,NEW.summary,NEW.open_items,NEW.refs_json,NEW.detail_json);
        ELSE body := NEW.content;
    END CASE;
    IF strpos(body,'/api/attachments/')>0 AND NOT app.importing(NEW.wid) THEN
        -- Bound the index probes per link even for very long imported IDs.
        -- Split before the trailing slash so adjacent links sharing a slash
        -- are both seen. Reattach the separator for IDs spanning two chunks.
        SELECT array_agg(DISTINCT left(substr(part||'/api/attachments',2),n))
          INTO prefixes FROM unnest(string_to_array(body,'/api/attachments')) part
          CROSS JOIN generate_series(0,8) n;
        WITH targets AS MATERIALIZED (
            SELECT a.id,b.status='archived' AS retired FROM app.chat_attachments a
              LEFT JOIN app.bots b ON b.wid=a.wid AND b.id=a.bot_id
             WHERE (a.bot_id IS NULL OR b.status<>'deleted') AND a.wid=NEW.wid AND a.message_id IS NULL
               AND left(a.id,8)=ANY(prefixes) AND strpos(body,'/api/attachments/'||a.id)>0
               AND a.reference_xid IS DISTINCT FROM pg_current_xact_id()
        ), touched AS (
            UPDATE app.chat_attachments a SET reference_xid=pg_current_xact_id()
              FROM targets t WHERE t.retired IS NOT TRUE AND a.wid=NEW.wid AND a.id=t.id RETURNING a.id
        )
        SELECT EXISTS(SELECT FROM targets t LEFT JOIN touched u USING(id)
                       WHERE t.retired IS NOT TRUE AND u.id IS NULL),
               EXISTS(SELECT FROM targets WHERE retired)
          INTO lost,archived;
        -- D06 forbids metadata writes on an archived bot, including
        -- internal-only columns. Preserve the URL without reviving it.
        IF archived THEN
            INSERT INTO app.attachment_visibility AS v(wid,memory_only,writer,changed_by)
              VALUES(NEW.wid,false,pg_backend_pid(),pg_current_xact_id())
              ON CONFLICT (wid,memory_only,writer) DO UPDATE SET changed_by=excluded.changed_by
                WHERE v.changed_by<>excluded.changed_by;
        END IF;
        IF lost THEN
            RAISE EXCEPTION 'attachment withdrawn concurrently' USING ERRCODE='40001';
        END IF;
    END IF;
    RETURN NULL;
END $$;
REVOKE EXECUTE ON FUNCTION app.attachment_link_changed() FROM PUBLIC;

CREATE FUNCTION app.attachment_visibility_changed() RETURNS trigger
LANGUAGE plpgsql SET search_path=pg_catalog,pg_temp AS $$
DECLARE w uuid := CASE WHEN TG_OP='DELETE' THEN OLD.wid ELSE NEW.wid END;
BEGIN
    IF app.importing(w) THEN RETURN NULL; END IF;
    IF EXISTS(SELECT FROM app.attachment_visibility WHERE wid=w AND memory_only=TG_ARGV[0]::boolean
              AND writer=pg_backend_pid() AND changed_by=pg_current_xact_id()) THEN
        RETURN NULL;
    END IF;
    INSERT INTO app.attachment_visibility AS v(wid,memory_only,writer,changed_by)
      VALUES(w,TG_ARGV[0]::boolean,pg_backend_pid(),pg_current_xact_id())
      ON CONFLICT (wid,memory_only,writer) DO UPDATE SET changed_by=excluded.changed_by
        WHERE v.changed_by<>excluded.changed_by;
    RETURN NULL;
END $$;
REVOKE EXECUTE ON FUNCTION app.attachment_visibility_changed() FROM PUBLIC;

DO $$
DECLARE t text; cols text; mem boolean;
BEGIN
    FOR t,cols IN SELECT * FROM (VALUES
        ('todo_attachments','attachment_id,todo_id'),
        ('message','content,bot_id,deleted_ms,conversation_id,task_id'),
        ('transcript','content,source_key,conversation_id,task_id'),
        ('agent_jobs','brief_json,progress,bot_id'),
        ('agent_job_reports','summary,question,detail,job_id,task_id'),
        ('group_messages','content,deleted_at,group_id'),
        ('bot_cli_dispatches','result_text,question,bot_id'),
        ('memory_content','content,document_id'),
        ('workspace_memories','content'),
        ('assistant_memories','content'),
        ('conversation_episodes','title,summary,open_items,refs_json,detail_json')
    ) AS src(t,cols) LOOP
        IF to_regclass('app.'||t) IS NOT NULL THEN
            EXECUTE format('CREATE TRIGGER attachment_link_changed AFTER INSERT OR UPDATE OF %s ON app.%I
                FOR EACH ROW EXECUTE FUNCTION app.attachment_link_changed()',cols,t);
        END IF;
    END LOOP;

    -- Only the memory graph can make an unrelated plaintext edit relevant
    -- (a source hash, topic evidence or an episode omission can start matching).
    FOR t,cols,mem IN SELECT * FROM (VALUES
        ('bots','status,owner_user_id,id',false),
        ('conversations','status,bot_id,id',false),
        ('native_groups','archived,id',false),
        ('agent_jobs','id,bot_id',false),
        ('chat_erase_batch',NULL,false),
        ('chat_transcript_erase',NULL,false),
        ('memory_forgotten_tasks',NULL,false),
        ('memory_documents',NULL,true),
        ('memory_document_reviews',NULL,true),
        ('workspace_memories',NULL,true),
        ('workspace_memory_versions',NULL,true),
        ('assistant_memories',NULL,true),
        ('assistant_topics',NULL,true),
        ('assistant_topic_evidence',NULL,true),
        ('conversation_episodes',NULL,true),
        ('message','id,bot_id,owner_id,content,conversation_id,task_id,created_ms,deleted_ms,archive_redaction',true),
        ('tool_calls','id,bot_id,task_id',true),
        ('memory_pending_targets',NULL,true),
        ('memory_deletion_reviews',NULL,true),
        ('memory_forget_rules',NULL,true),
        ('kb_books','id,owner_user_id,workspace_id,status,scope,bot_id',true)
    ) AS src(t,cols,mem) LOOP
        IF to_regclass('app.'||t) IS NOT NULL THEN
            EXECUTE format('CREATE TRIGGER attachment_visibility_changed AFTER INSERT OR DELETE OR UPDATE %s ON app.%I
                FOR EACH ROW EXECUTE FUNCTION app.attachment_visibility_changed(%L)',
                coalesce('OF '||cols,''),t,mem);
        END IF;
    END LOOP;
END $$;

-- Ordinary session appends cannot affect episode visibility.
CREATE TRIGGER attachment_redaction_insert AFTER INSERT ON app.session_event
    FOR EACH ROW WHEN (NEW.kind='redaction') EXECUTE FUNCTION app.attachment_visibility_changed('true');
CREATE TRIGGER attachment_redaction_delete AFTER DELETE ON app.session_event
    FOR EACH ROW WHEN (OLD.kind='redaction') EXECUTE FUNCTION app.attachment_visibility_changed('true');
CREATE TRIGGER attachment_redaction_update AFTER UPDATE ON app.session_event
    FOR EACH ROW WHEN (OLD.kind='redaction' OR NEW.kind='redaction') EXECUTE FUNCTION app.attachment_visibility_changed('true');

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
          AND has_table_privilege(r.oid,'app.chat_attachments','SELECT')
    LOOP
        EXECUTE format('GRANT SELECT ON app.attachment_visibility TO %I',p.rolname);
        IF p.purpose='runtime' THEN
            EXECUTE format('GRANT INSERT, UPDATE ON app.attachment_visibility TO %I',p.rolname);
        END IF;
    END LOOP;
    IF EXISTS (SELECT FROM pg_catalog.pg_roles WHERE rolname='nex_controller') THEN
        GRANT SELECT, MAINTAIN ON app.attachment_visibility TO nex_controller;
    END IF;
    IF EXISTS (SELECT FROM pg_catalog.pg_roles WHERE rolname='nex_return_reader') THEN
        GRANT SELECT ON app.attachment_visibility TO nex_return_reader;
    END IF;
END $$;
