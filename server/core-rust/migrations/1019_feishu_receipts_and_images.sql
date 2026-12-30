-- 0651 allowed multiple stickers with the same hash. Preserve each legacy id,
-- key, image and pending delivery. A metadata-only default change avoids
-- rewriting guarded rows (including workspaces not visible to the migrator).
-- The frozen SQLite import also keeps the full, unmodified set.
ALTER TABLE app.feishu_stickers ADD COLUMN managed_digest boolean NOT NULL DEFAULT false;
ALTER TABLE app.feishu_stickers ALTER COLUMN managed_digest SET DEFAULT true;
CREATE UNIQUE INDEX feishu_sticker_digest ON app.feishu_stickers(wid,content_hash)
    WHERE managed_digest;

CREATE FUNCTION app.feishu_sticker_digest() RETURNS trigger LANGUAGE plpgsql
SET search_path=pg_catalog,pg_temp AS $$
BEGIN
    IF app.importing(NEW.wid) THEN
        NEW.managed_digest := false;
    ELSIF TG_OP='INSERT' OR NEW.content_hash IS DISTINCT FROM OLD.content_hash THEN
        NEW.managed_digest := true;
        IF EXISTS(SELECT FROM app.feishu_stickers s
                  WHERE s.wid=NEW.wid AND s.content_hash=NEW.content_hash AND NOT s.managed_digest)
        THEN
            RETURN NULL;
        END IF;
    ELSE
        NEW.managed_digest := OLD.managed_digest;
    END IF;
    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION app.feishu_sticker_digest() FROM PUBLIC;
CREATE TRIGGER feishu_sticker_digest BEFORE INSERT OR UPDATE OF content_hash,managed_digest
    ON app.feishu_stickers FOR EACH ROW EXECUTE FUNCTION app.feishu_sticker_digest();

-- Keep the old feishu_limits table inert for rollback. Image inserts from the
-- importer, old writers, private chat and sticker.save all enter the same
-- durable transfer queue. Only a verified object may replace the local bytes.
ALTER TABLE app.feishu_images
    ALTER COLUMN bytes DROP NOT NULL,
    ADD COLUMN upload_key text,
    ADD COLUMN object_key text,
    ADD COLUMN object_digest text,
    ADD COLUMN transfer_due bigint NOT NULL DEFAULT 0,
    ADD COLUMN transfer_generation bigint NOT NULL DEFAULT 0,
    ADD CONSTRAINT feishu_image_location CHECK (
        (bytes IS NOT NULL AND object_key IS NULL AND object_digest IS NULL)
        OR (bytes IS NULL AND upload_key IS NULL AND object_key IS NOT NULL
            AND object_digest IS NOT NULL AND object_digest ~ '^[0-9a-f]{64}$')
    );
-- A claim, a retry or a change of storage location leaves the public list
-- and image URL unchanged. Do not fan out a refresh on every worker tick.
DROP TRIGGER feishu_changed ON app.feishu_images;
CREATE TRIGGER feishu_changed AFTER INSERT OR DELETE ON app.feishu_images
    FOR EACH ROW EXECUTE FUNCTION app.state_event();
CREATE INDEX feishu_image_transfer ON app.feishu_images(wid,transfer_due,sticker_id)
    WHERE bytes IS NOT NULL;
CREATE UNIQUE INDEX feishu_image_upload ON app.feishu_images(wid,upload_key) WHERE upload_key IS NOT NULL;
CREATE UNIQUE INDEX feishu_image_object ON app.feishu_images(wid,object_key) WHERE object_key IS NOT NULL;

CREATE TABLE app.feishu_image_deletions(
    wid uuid REFERENCES control.workspace, object_key text, due_at bigint NOT NULL,
    PRIMARY KEY(wid,object_key)
);
CREATE INDEX feishu_image_deletion_due ON app.feishu_image_deletions(wid,due_at,object_key);
SELECT control.protect('app.feishu_image_deletions',ARRAY['runtime']);
SELECT control.guard('app.feishu_image_deletions');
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
        EXECUTE format('GRANT SELECT, INSERT, UPDATE, DELETE ON app.feishu_image_deletions TO %I',p.rolname);
    END LOOP;
    IF EXISTS (SELECT FROM pg_catalog.pg_roles WHERE rolname = 'nex_controller') THEN
        GRANT SELECT, MAINTAIN ON app.feishu_image_deletions TO nex_controller;
    END IF;
    IF EXISTS (SELECT FROM pg_catalog.pg_roles WHERE rolname = 'nex_return_reader') THEN
        GRANT SELECT ON app.feishu_image_deletions TO nex_return_reader;
    END IF;
END $$;

-- Keys are unique per transfer and never reused. A delete by FK cascade
-- must also cover an upload whose PUT reply has not arrived yet.
CREATE FUNCTION app.feishu_image_withdraw() RETURNS trigger LANGUAGE plpgsql
SET search_path=pg_catalog,pg_temp AS $$
DECLARE
    k text := coalesce(OLD.object_key,OLD.upload_key);
BEGIN
    IF k IS NOT NULL AND NOT app.importing(OLD.wid)
       AND (TG_OP='DELETE' OR (k IS DISTINCT FROM NEW.object_key AND k IS DISTINCT FROM NEW.upload_key))
    THEN
        INSERT INTO app.feishu_image_deletions AS d(wid,object_key,due_at)
        VALUES(OLD.wid,k,CASE WHEN OLD.upload_key IS NULL THEN 0 ELSE OLD.transfer_due END)
        ON CONFLICT(wid,object_key) DO UPDATE SET due_at=greatest(d.due_at,excluded.due_at);
    END IF;
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION app.feishu_image_withdraw() FROM PUBLIC;
CREATE TRIGGER feishu_image_withdraw AFTER DELETE OR UPDATE OF upload_key,object_key
    ON app.feishu_images FOR EACH ROW EXECUTE FUNCTION app.feishu_image_withdraw();

-- After claim the only legal change of bytes is verified publication.
-- FK deletes remain possible throughout the transfer.
CREATE FUNCTION app.feishu_image_publish() RETURNS trigger LANGUAGE plpgsql
SET search_path=pg_catalog,pg_temp AS $$
BEGIN
    IF NOT app.importing(OLD.wid) AND (
        OLD.upload_key IS NULL OR NEW.object_key IS DISTINCT FROM OLD.upload_key
        OR NEW.bytes IS NOT NULL OR NEW.upload_key IS NOT NULL
        OR NEW.sticker_id IS DISTINCT FROM OLD.sticker_id
    ) THEN
        RAISE EXCEPTION 'invalid sticker publication' USING ERRCODE='23514';
    END IF;
    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION app.feishu_image_publish() FROM PUBLIC;
CREATE TRIGGER feishu_image_publish BEFORE UPDATE OF bytes,object_key,object_digest,sticker_id
    ON app.feishu_images FOR EACH ROW EXECUTE FUNCTION app.feishu_image_publish();

-- D08 creates a durable call before dispatch. Receipt and withdrawal compete
-- for a single transition on that call, without changing its execution version.
-- A consumed claim stays closed even if the result is later physically removed.
ALTER TABLE app.tool_calls ADD COLUMN feishu_receipt_closed boolean NOT NULL DEFAULT false;
CREATE INDEX feishu_receipt_pending_bot ON app.tool_calls(wid,bot_id,id)
    WHERE NOT feishu_receipt_closed AND retention_stage<2
      AND (tool_name IN ('connector.call','sticker.save') OR tool_name LIKE 'feishu%');

CREATE OR REPLACE FUNCTION app.feishu_guard_tool_result() RETURNS trigger LANGUAGE plpgsql
SET search_path=pg_catalog,pg_temp AS $$
BEGIN
    IF app.importing(NEW.wid) THEN RETURN NEW; END IF;
    -- Receipts are immutable. In particular a retry cannot replace a result
    -- or move one to a different call. Missing calls are not authorizations.
    IF TG_OP='UPDATE' THEN RETURN NULL; END IF;
    UPDATE app.tool_calls c SET feishu_receipt_closed=true
    WHERE c.wid=NEW.wid AND c.id=NEW.call_id AND NOT c.feishu_receipt_closed
      AND (c.tool_name IN ('connector.call','sticker.save') OR c.tool_name LIKE 'feishu%')
      AND c.retention_stage<2 AND c.status IN ('executing','succeeded')
      AND NOT (c.arguments_json='{}' AND c.canonical_envelope='{}'
               AND (c.result_json IS NULL OR c.result_json='null'))
      AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f
                     WHERE (f.wid,f.task_id)=(c.wid,c.task_id))
      AND EXISTS(SELECT FROM app.tasks t JOIN app.bots b ON (b.wid,b.id)=(t.wid,t.bot_id)
                 WHERE (t.wid,t.id,t.bot_id)=(c.wid,c.task_id,c.bot_id)
                   AND b.status='active' AND t.status NOT IN ('cancelling','cancelled'));
    IF NOT FOUND THEN RETURN NULL; END IF;
    RETURN NEW;
END $$;

-- Scrubbing and deletion already change the same call. The statement
-- triggers run a new command after an overlapping writer has committed.
CREATE OR REPLACE FUNCTION app.feishu_drop_tool_results_update() RETURNS trigger LANGUAGE plpgsql
SET search_path=pg_catalog,pg_temp AS $$
BEGIN
    IF NOT EXISTS(SELECT FROM new_calls n WHERE n.retention_stage>=2
       OR n.status IN ('cancelled','rejected')
       OR (n.arguments_json='{}' AND n.canonical_envelope='{}'
           AND (n.result_json IS NULL OR n.result_json='null'))) THEN RETURN NULL; END IF;
    IF app.importing(app.current_wid()) THEN RETURN NULL; END IF;
    DELETE FROM app.feishu_tool_results r USING new_calls n
     WHERE (r.wid,r.call_id)=(n.wid,n.id)
       AND (n.retention_stage>=2 OR n.status IN ('cancelled','rejected')
            OR (n.arguments_json='{}' AND n.canonical_envelope='{}'
                AND (n.result_json IS NULL OR n.result_json='null')));
    RETURN NULL;
END $$;

CREATE OR REPLACE FUNCTION app.feishu_drop_tool_results_delete() RETURNS trigger LANGUAGE plpgsql
SET search_path=pg_catalog,pg_temp AS $$
BEGIN
    IF app.importing(app.current_wid()) THEN RETURN NULL; END IF;
    DELETE FROM app.feishu_tool_results r USING old_calls o
     WHERE (r.wid,r.call_id)=(o.wid,o.id);
    RETURN NULL;
END $$;

-- The first statement must run even if no result is visible yet. If a
-- concurrent INSERT won the claim, the following DELETE gets a fresh
-- READ COMMITTED snapshot that includes that INSERT. In the reverse order
-- PostgreSQL rechecks the receipt writer's predicate and skips the INSERT.
-- Do not filter withdrawals by call status: sticker.save may change from
-- ready to executing and store its result in the same transaction.
CREATE OR REPLACE FUNCTION app.feishu_forget_task_results() RETURNS trigger LANGUAGE plpgsql
SET search_path=pg_catalog,pg_temp AS $$
BEGIN
    IF NOT EXISTS(SELECT FROM new_forgotten) OR app.importing(app.current_wid()) THEN RETURN NULL; END IF;
    UPDATE app.tool_calls c SET feishu_receipt_closed=true FROM new_forgotten f
     WHERE (c.wid,c.task_id)=(f.wid,f.task_id) AND NOT c.feishu_receipt_closed
       AND c.retention_stage<2
       AND (c.tool_name IN ('connector.call','sticker.save') OR c.tool_name LIKE 'feishu%');
    DELETE FROM app.feishu_tool_results r USING app.tool_calls c,new_forgotten f
     WHERE (r.wid,r.call_id)=(c.wid,c.id) AND (c.wid,c.task_id)=(f.wid,f.task_id);
    RETURN NULL;
END $$;

CREATE FUNCTION app.feishu_retire_results() RETURNS trigger LANGUAGE plpgsql
SET search_path=pg_catalog,pg_temp AS $$
BEGIN
    IF app.importing(NEW.wid) THEN RETURN NULL; END IF;
    IF TG_TABLE_NAME='tasks' THEN
        UPDATE app.tool_calls c SET feishu_receipt_closed=true
         WHERE c.wid=NEW.wid AND c.task_id=NEW.id AND NOT c.feishu_receipt_closed
           AND c.retention_stage<2
           AND (c.tool_name IN ('connector.call','sticker.save') OR c.tool_name LIKE 'feishu%');
        DELETE FROM app.feishu_tool_results r USING app.tool_calls c
         WHERE (r.wid,r.call_id)=(c.wid,c.id) AND c.wid=NEW.wid AND c.task_id=NEW.id;
    ELSE
        UPDATE app.tool_calls c SET feishu_receipt_closed=true
         WHERE c.wid=NEW.wid AND c.bot_id=NEW.id AND NOT c.feishu_receipt_closed
           AND c.retention_stage<2
           AND (c.tool_name IN ('connector.call','sticker.save') OR c.tool_name LIKE 'feishu%');
        DELETE FROM app.feishu_tool_results r USING app.tool_calls c
         WHERE (r.wid,r.call_id)=(c.wid,c.id) AND c.wid=NEW.wid AND c.bot_id=NEW.id;
    END IF;
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION app.feishu_retire_results() FROM PUBLIC;
CREATE TRIGGER feishu_retire_results AFTER UPDATE OF status ON app.bots
    FOR EACH ROW WHEN (OLD.status='active' AND NEW.status<>'active')
    EXECUTE FUNCTION app.feishu_retire_results();

CREATE TRIGGER feishu_cancel_results AFTER UPDATE OF status ON app.tasks
    FOR EACH ROW WHEN (OLD.status NOT IN ('cancelling','cancelled') AND NEW.status IN ('cancelling','cancelled'))
    EXECUTE FUNCTION app.feishu_retire_results();
