-- Reuse the guarded, FORCE RLS workspace tables, their existing table grants
-- and the attachment.put/delete outbox. Legacy imports omit these columns.
-- An upload key is only an intent. Readers keep using the encrypted local
-- value until the worker publishes the verified object in one UPDATE.
ALTER TABLE app.group_files
    ADD COLUMN upload_key text,
    ADD COLUMN object_key text,
    ADD COLUMN ciphertext_hash text,
    ADD CONSTRAINT group_file_location CHECK (
        (object_key IS NULL AND ciphertext_hash IS NULL)
        OR (object_key IS NOT NULL AND ciphertext_hash IS NOT NULL
            AND ciphertext_hash ~ '^[0-9a-f]{64}$' AND ciphertext='' AND upload_key IS NULL)
    );
ALTER TABLE app.cli_agent_images ADD COLUMN upload_key text;

CREATE UNIQUE INDEX group_file_upload ON app.group_files(wid,upload_key) WHERE upload_key IS NOT NULL;
CREATE INDEX group_file_object ON app.group_files(wid,object_key) WHERE object_key IS NOT NULL;
CREATE INDEX group_file_local ON app.group_files(wid,created_at,id)
    WHERE upload_key IS NULL AND object_key IS NULL AND ciphertext<>'';
CREATE INDEX group_file_orphan ON app.group_files(wid,created_at,id) WHERE message_id IS NULL;
CREATE UNIQUE INDEX cli_image_upload ON app.cli_agent_images(wid,upload_key) WHERE upload_key IS NOT NULL;
-- Direct uploads contain the wrapped file key here. Never move it to OSS.
CREATE INDEX cli_image_local ON app.cli_agent_images(wid,created_at,id)
    WHERE upload_key IS NULL AND object_key IS NULL AND ciphertext<>'' AND ciphertext NOT LIKE 'oss-gcm-v1:%';

-- Once staged, no writer may replace the source bytes under an in-flight PUT.
-- Message binding and image publication remain independent of storage.
CREATE FUNCTION app.media_publication() RETURNS trigger LANGUAGE plpgsql
SET search_path=pg_catalog,pg_temp AS $$
BEGIN
    IF OLD.upload_key IS NOT NULL AND NOT app.importing(OLD.wid) AND NOT (
        NEW.upload_key IS NULL AND NEW.object_key IS NOT DISTINCT FROM OLD.upload_key
        AND NEW.ciphertext_hash IS NOT NULL AND NEW.ciphertext_hash ~ '^[0-9a-f]{64}$'
        AND NEW.ciphertext='' AND NEW.size=OLD.size AND NEW.id=OLD.id
    ) THEN
        RAISE EXCEPTION 'invalid media publication' USING ERRCODE='23514';
    END IF;
    RETURN NEW;
END $$;

-- A cascade or explicit withdrawal may race a sent PUT. Keep the debt even
-- when the row disappears before the response. The existing delete worker
-- waits for the PUT outcome and rechecks live references before sending.
CREATE FUNCTION app.withdraw_media() RETURNS trigger LANGUAGE plpgsql
SET search_path=pg_catalog,pg_temp AS $$
BEGIN
    IF NOT app.importing(OLD.wid) THEN
        INSERT INTO app.pending_attachment_deletions(wid,object_key,created_at)
        SELECT OLD.wid,k,floor(extract(epoch FROM clock_timestamp())*1000)::bigint
        FROM (SELECT OLD.object_key AS k UNION SELECT OLD.upload_key) keys
        WHERE k IS NOT NULL AND k<>'' AND (TG_OP='DELETE' OR k IS DISTINCT FROM NEW.object_key)
        ON CONFLICT(wid,object_key) DO UPDATE SET next_retry_at=0;
    END IF;
    RETURN NULL;
END $$;

-- Existing sites have already applied the initial blanket revocation.
REVOKE EXECUTE ON FUNCTION app.media_publication(), app.withdraw_media() FROM PUBLIC;

DO $$ DECLARE t regclass;
BEGIN
    FOREACH t IN ARRAY ARRAY['app.group_files','app.cli_agent_images']::regclass[] LOOP
        EXECUTE format('CREATE TRIGGER media_publication BEFORE UPDATE OF id,size,ciphertext,object_key,ciphertext_hash,upload_key ON %s
            FOR EACH ROW EXECUTE FUNCTION app.media_publication()',t);
        EXECUTE format('CREATE TRIGGER withdraw_media AFTER DELETE OR UPDATE OF object_key ON %s
            FOR EACH ROW EXECUTE FUNCTION app.withdraw_media()',t);
    END LOOP;
END $$;

-- A storage-only move leaves the group view and history unchanged.
DROP TRIGGER groups_state ON app.group_files;
CREATE TRIGGER groups_state AFTER INSERT OR DELETE OR UPDATE OF
    id,group_id,message_id,session_id,name,size,mime,created_at,legacy_seq ON app.group_files
    FOR EACH ROW EXECUTE FUNCTION app.state_event();
