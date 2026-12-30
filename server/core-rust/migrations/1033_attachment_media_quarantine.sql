-- Quarantine deterministically invalid local media without deleting original
-- files, while keeping a repair-and-recover path once local data is fixed.
ALTER TABLE app.group_files ADD COLUMN archive_error text;
ALTER TABLE app.cli_agent_images ADD COLUMN archive_error text;
ALTER TABLE app.chat_attachments
    ADD COLUMN archive_error text,
    ADD COLUMN archive_revision bigint NOT NULL DEFAULT 0;

DROP INDEX app.group_file_local;
CREATE INDEX group_file_local ON app.group_files(wid,created_at,id)
    WHERE upload_key IS NULL AND object_key IS NULL AND archive_error IS NULL AND ciphertext<>'';
DROP INDEX app.cli_image_local;
CREATE INDEX cli_image_local ON app.cli_agent_images(wid,created_at,id)
    WHERE upload_key IS NULL AND object_key IS NULL AND archive_error IS NULL
      AND ciphertext<>'' AND ciphertext NOT LIKE 'oss-gcm-v1:%';

-- Preserve the in-flight upload guard, allow releasing upload_key only after
-- the unsent outbox attempt is no longer active/unknown, and clear
-- archive_error automatically when local media is published or repaired.
CREATE OR REPLACE FUNCTION app.media_publication() RETURNS trigger LANGUAGE plpgsql
SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF app.importing(OLD.wid) THEN
        RETURN NEW;
    END IF;
    IF OLD.upload_key IS NOT NULL THEN
        IF NEW.upload_key IS NULL
            AND NEW.object_key IS NOT DISTINCT FROM OLD.upload_key
            AND NEW.ciphertext_hash IS NOT NULL AND NEW.ciphertext_hash ~ '^[0-9a-f]{64}$'
            AND NEW.ciphertext='' AND NEW.size=OLD.size AND NEW.id=OLD.id
        THEN
            NEW.archive_error := NULL;
            RETURN NEW;
        END IF;
        IF NEW.upload_key IS NULL
            AND NEW.object_key IS NOT DISTINCT FROM OLD.object_key
            AND NEW.ciphertext_hash IS NOT DISTINCT FROM OLD.ciphertext_hash
            AND NEW.ciphertext=OLD.ciphertext AND NEW.size=OLD.size AND NEW.id=OLD.id
            AND NOT EXISTS (
                SELECT FROM app.outbox o
                WHERE o.wid=OLD.wid AND o.kind='attachment.put'
                  AND o.payload_ref=OLD.upload_key
                  AND o.state IN ('ready','claimed','sending','unknown')
            )
        THEN
            RETURN NEW;
        END IF;
        RAISE EXCEPTION 'invalid media publication' USING ERRCODE='23514';
    END IF;
    IF OLD.archive_error IS NOT NULL
        AND NEW.archive_error IS NOT DISTINCT FROM OLD.archive_error
        AND (
            NEW.ciphertext IS DISTINCT FROM OLD.ciphertext
            OR NEW.size IS DISTINCT FROM OLD.size
            OR NEW.object_key IS DISTINCT FROM OLD.object_key
        )
    THEN
        NEW.archive_error := NULL;
    END IF;
    RETURN NEW;
END $$;
REVOKE EXECUTE ON FUNCTION app.media_publication() FROM PUBLIC;

-- Chat attachments clear quarantine and bump archive_revision whenever local
-- metadata or bytes are repaired, preventing stale worker writes from
-- re-quarantining repaired payloads without adding pessimistic locks.
CREATE FUNCTION app.chat_attachment_archive_reset() RETURNS trigger LANGUAGE plpgsql
SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF app.importing(OLD.wid) THEN
        RETURN NEW;
    END IF;
    IF NEW.size IS DISTINCT FROM OLD.size THEN
        IF NEW.archive_revision = OLD.archive_revision THEN
            NEW.archive_revision := OLD.archive_revision + 1;
        END IF;
        IF NEW.archive_error IS NOT DISTINCT FROM OLD.archive_error THEN
            NEW.archive_error := NULL;
        END IF;
        IF OLD.archive_error IS NOT NULL AND NEW.sweep_at IS NOT DISTINCT FROM OLD.sweep_at THEN
            NEW.sweep_at := 0;
        END IF;
    ELSIF OLD.archive_error IS NOT NULL AND NEW.archive_error IS NULL THEN
        IF NEW.archive_revision = OLD.archive_revision THEN
            NEW.archive_revision := OLD.archive_revision + 1;
        END IF;
        IF NEW.sweep_at IS NOT DISTINCT FROM OLD.sweep_at THEN
            NEW.sweep_at := 0;
        END IF;
    END IF;
    RETURN NEW;
END $$;
REVOKE EXECUTE ON FUNCTION app.chat_attachment_archive_reset() FROM PUBLIC;
CREATE TRIGGER chat_attachment_archive_reset
    BEFORE UPDATE OF size,archive_error ON app.chat_attachments
    FOR EACH ROW EXECUTE FUNCTION app.chat_attachment_archive_reset();

CREATE FUNCTION app.attachment_bytes_repaired() RETURNS trigger LANGUAGE plpgsql
SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF app.importing(NEW.wid) THEN
        RETURN NULL;
    END IF;
    IF TG_OP = 'INSERT' THEN
        UPDATE app.chat_attachments
           SET archive_error = NULL,
               archive_revision = archive_revision + 1,
               sweep_at = 0
         WHERE wid = NEW.wid AND id = NEW.id
           AND (archive_error IS NOT NULL OR EXISTS (
               SELECT FROM app.pending_attachment_uploads p
               WHERE p.wid = NEW.wid AND p.attachment_id = NEW.id
           ));
    ELSIF NEW.ciphertext IS DISTINCT FROM OLD.ciphertext THEN
        UPDATE app.chat_attachments
           SET archive_error = NULL,
               archive_revision = archive_revision + 1,
               sweep_at = 0
         WHERE wid = NEW.wid AND id = NEW.id;
    END IF;
    RETURN NULL;
END $$;
REVOKE EXECUTE ON FUNCTION app.attachment_bytes_repaired() FROM PUBLIC;
CREATE TRIGGER attachment_bytes_repaired
    AFTER INSERT OR UPDATE OF ciphertext ON app.attachment_bytes
    FOR EACH ROW EXECUTE FUNCTION app.attachment_bytes_repaired();

CREATE FUNCTION app.archive_part_repaired() RETURNS trigger LANGUAGE plpgsql
SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF app.importing(NEW.wid) THEN
        RETURN NULL;
    END IF;
    IF TG_OP = 'INSERT' THEN
        UPDATE app.chat_attachments
           SET archive_error = NULL,
               archive_revision = archive_revision + 1,
               sweep_at = 0
         WHERE wid = NEW.wid AND id = NEW.id
           AND (archive_error IS NOT NULL OR EXISTS (
               SELECT FROM app.pending_attachment_uploads p
               WHERE p.wid = NEW.wid AND p.attachment_id = NEW.id
           ));
    ELSIF NEW.ciphertext IS DISTINCT FROM OLD.ciphertext
       OR (OLD.wire_piece IS NOT NULL AND NEW.wire_piece IS DISTINCT FROM OLD.wire_piece)
    THEN
        UPDATE app.chat_attachments
           SET archive_error = NULL,
               archive_revision = archive_revision + 1,
               sweep_at = 0
         WHERE wid = NEW.wid AND id = NEW.id;
    END IF;
    RETURN NULL;
END $$;
REVOKE EXECUTE ON FUNCTION app.archive_part_repaired() FROM PUBLIC;
CREATE TRIGGER archive_part_repaired
    AFTER INSERT OR UPDATE OF ciphertext,wire_piece ON app.archive_part
    FOR EACH ROW EXECUTE FUNCTION app.archive_part_repaired();

CREATE FUNCTION app.archive_upload_repaired() RETURNS trigger LANGUAGE plpgsql
SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF app.importing(NEW.wid) THEN
        RETURN NULL;
    END IF;
    IF (OLD.sealed_hash IS NOT NULL AND NEW.sealed_hash IS DISTINCT FROM OLD.sealed_hash)
       OR NEW.size IS DISTINCT FROM OLD.size
       OR (NOT OLD.complete AND NEW.complete)
    THEN
        UPDATE app.chat_attachments
           SET archive_error = NULL,
               archive_revision = archive_revision + 1,
               sweep_at = 0
         WHERE wid = NEW.wid AND id = NEW.id
           AND (archive_error IS NOT NULL
                OR (OLD.sealed_hash IS NOT NULL AND NEW.sealed_hash IS DISTINCT FROM OLD.sealed_hash)
                OR NEW.size IS DISTINCT FROM OLD.size);
    END IF;
    RETURN NULL;
END $$;
REVOKE EXECUTE ON FUNCTION app.archive_upload_repaired() FROM PUBLIC;
CREATE TRIGGER archive_upload_repaired
    AFTER UPDATE OF sealed_hash,complete,size ON app.archive_upload
    FOR EACH ROW EXECUTE FUNCTION app.archive_upload_repaired();
