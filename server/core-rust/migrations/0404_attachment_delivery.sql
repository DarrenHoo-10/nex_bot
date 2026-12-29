-- Queue progress is internal. Metadata and annotations retain their state
-- triggers. Do not turn every staged archive piece or probe into a refresh.
DO $$ DECLARE t regclass;
BEGIN
 FOREACH t IN ARRAY ARRAY['app.attachment_bytes','app.attachment_objects',
 'app.pending_attachment_deletions','app.pending_attachment_uploads',
 'app.archive_upload','app.archive_part','app.attachment_revision']::regclass[] LOOP
  EXECUTE format('DROP TRIGGER attachment_state ON %s',t);
 END LOOP;
END $$;

-- Once sealed_hash is set the exact wire ciphertext survives retries, even
-- for multi-part archives. Persist each slice in a bounded transaction.
ALTER TABLE app.archive_part ADD COLUMN wire_piece text;
ALTER TABLE app.archive_upload ADD COLUMN sealed_hash text CHECK(sealed_hash ~ '^[0-9a-f]{64}$');

CREATE INDEX attachment_effects ON app.outbox(wid,kind,payload_ref)
  WHERE kind IN ('attachment.put','attachment.delete');
CREATE UNIQUE INDEX attachment_active ON app.outbox(wid,kind,payload_ref)
  WHERE kind IN ('attachment.put','attachment.delete') AND state IN ('ready','claimed','sending','unknown');
CREATE TABLE app.attachment_probe(
  wid uuid,effect_key text,attempt_id uuid NOT NULL,checks int NOT NULL,next_check bigint NOT NULL,
  PRIMARY KEY(wid,effect_key),FOREIGN KEY(wid,effect_key) REFERENCES app.outbox ON DELETE CASCADE
);
SELECT control.protect('app.attachment_probe');
SELECT control.guard('app.attachment_probe');

-- Both an explicit no-op response and an audited unknown -> ready decision
-- use chat-files.ts's 1/2/4/.../60 minute schedule, without a retry ceiling.
CREATE FUNCTION app.attachment_backoff() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE n bigint:=NEW.attempts;
BEGIN
 IF NEW.kind='attachment.delete' THEN
   UPDATE app.pending_attachment_deletions SET attempts=attempts+1
    WHERE wid=NEW.wid AND object_key=NEW.payload_ref RETURNING attempts INTO n;
 END IF;
 NEW.due_at:=clock_timestamp()+least(60,1<<least(6,greatest(0,coalesce(n,NEW.attempts)-1))::int)*interval '1 minute';
 IF NEW.kind='attachment.delete' THEN
   UPDATE app.pending_attachment_deletions SET next_retry_at=ceil(extract(epoch FROM NEW.due_at)*1000)::bigint
     WHERE wid=NEW.wid AND object_key=NEW.payload_ref;
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER attachment_backoff BEFORE UPDATE OF state ON app.outbox FOR EACH ROW
 WHEN (NEW.kind IN ('attachment.put','attachment.delete') AND OLD.state IN ('unknown','sending') AND NEW.state='ready')
 EXECUTE FUNCTION app.attachment_backoff();

CREATE OR REPLACE FUNCTION app.stage_attachment_delete() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NOT app.importing(OLD.wid) THEN
  INSERT INTO app.pending_attachment_deletions(wid,object_key,created_at)
   SELECT OLD.wid,object_key,floor(extract(epoch FROM clock_timestamp())*1000)::bigint FROM (
    SELECT object_key FROM app.attachment_objects WHERE wid=OLD.wid AND attachment_id=OLD.id
    UNION SELECT object_key FROM app.pending_attachment_uploads WHERE wid=OLD.wid AND attachment_id=OLD.id
   ) keys ON CONFLICT(wid,object_key) DO UPDATE SET next_retry_at=0;
  DELETE FROM app.pending_attachment_uploads WHERE wid=OLD.wid AND attachment_id=OLD.id;
  DELETE FROM app.archive_upload WHERE wid=OLD.wid AND id=OLD.id;
 END IF;
 RETURN OLD;
END $$;
