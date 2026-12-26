-- 0002 owns the common metadata row, including RLS and the write guard.
-- A metadata-only Todo row cannot authorize access to chat bytes.
ALTER TABLE app.chat_attachments ADD COLUMN bot_id text,ADD COLUMN session_id text,
 ADD COLUMN created_at bigint,ADD COLUMN message_id text,ADD COLUMN sweep_at bigint NOT NULL DEFAULT 0,
 ADD CHECK ((bot_id IS NULL AND session_id IS NULL AND created_at IS NULL AND message_id IS NULL)
 OR (bot_id IS NOT NULL AND session_id IS NOT NULL AND created_at IS NOT NULL));
CREATE TRIGGER attachment_state AFTER INSERT OR UPDATE OF bot_id,session_id,name,mime,size,created_at,message_id OR DELETE ON app.chat_attachments
 FOR EACH ROW EXECUTE FUNCTION app.state_event();
CREATE INDEX attachment_orphans ON app.chat_attachments(wid,created_at) WHERE message_id IS NULL;
CREATE TABLE app.attachment_bytes(
 wid uuid,id text,ciphertext text NOT NULL CHECK(ciphertext<>''),PRIMARY KEY(wid,id),
 FOREIGN KEY(wid,id) REFERENCES app.chat_attachments ON DELETE CASCADE
);
CREATE TABLE app.attachment_objects(
 wid uuid,attachment_id text,object_key text NOT NULL,ciphertext_hash text NOT NULL,
 PRIMARY KEY(wid,attachment_id),UNIQUE(wid,object_key),
 FOREIGN KEY(wid,attachment_id) REFERENCES app.chat_attachments ON DELETE CASCADE
);
CREATE TABLE app.pending_attachment_deletions(
 wid uuid REFERENCES control.workspace,object_key text,created_at bigint NOT NULL,attempts bigint NOT NULL DEFAULT 0,
 next_retry_at bigint NOT NULL DEFAULT 0,PRIMARY KEY(wid,object_key)
);
CREATE TABLE app.pending_attachment_uploads(
 wid uuid REFERENCES control.workspace,attachment_id text,object_key text,created_at bigint NOT NULL,
 PRIMARY KEY(wid,attachment_id,object_key)
);
CREATE TABLE app.file_annotations(
 wid uuid REFERENCES control.workspace,bot_id text,revision text,id text,
 "start" bigint NOT NULL,"end" bigint NOT NULL CHECK("end">="start" AND "start">=0),ciphertext text NOT NULL,
 added timestamptz NOT NULL DEFAULT clock_timestamp(),PRIMARY KEY(wid,bot_id,revision,id)
);
CREATE TABLE app.archive_upload(
 wid uuid REFERENCES control.workspace,id text,session_id text NOT NULL,bot_id text NOT NULL,
 name text NOT NULL,mime text NOT NULL,size bigint NOT NULL CHECK(size BETWEEN 1 AND 104857600),
 updated bigint NOT NULL,complete boolean NOT NULL DEFAULT false,PRIMARY KEY(wid,id)
);
CREATE TABLE app.archive_part(
 wid uuid,id text,part int CHECK(part BETWEEN 0 AND 16),digest text NOT NULL,ciphertext text NOT NULL,
 PRIMARY KEY(wid,id,part),FOREIGN KEY(wid,id) REFERENCES app.archive_upload ON DELETE CASCADE
);
-- D06 includes this counter in the bot's lifecycle preview fingerprint.
CREATE TABLE app.attachment_revision(
 wid uuid REFERENCES control.workspace,bot_id text,revision bigint NOT NULL,
 PRIMARY KEY(wid,bot_id)
);
DO $$
DECLARE t regclass;
BEGIN
 FOREACH t IN ARRAY ARRAY['app.attachment_bytes','app.attachment_objects',
 'app.file_annotations','app.pending_attachment_deletions','app.pending_attachment_uploads',
 'app.archive_upload','app.archive_part','app.attachment_revision']::regclass[] LOOP
  PERFORM control.protect(t);
  PERFORM control.guard(t);
  EXECUTE format('CREATE TRIGGER attachment_state AFTER INSERT OR UPDATE OR DELETE ON %s FOR EACH ROW EXECUTE FUNCTION app.state_event()',t);
 END LOOP;
END $$;
CREATE FUNCTION app.attachment_scope() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE w uuid:=app.current_wid();
BEGIN
 IF app.importing(w) THEN RETURN NULL; END IF;
 INSERT INTO app.attachment_revision AS r(wid,bot_id,revision)
 SELECT w,id,1 FROM app.bots WHERE wid=w AND status='active' AND id IN (OLD.bot_id,NEW.bot_id) ORDER BY id
 ON CONFLICT(wid,bot_id) DO UPDATE SET revision=r.revision+1;
 RETURN NULL;
END $$;
CREATE TRIGGER lifecycle_scope_chat_attachments AFTER INSERT OR UPDATE OF bot_id,session_id,name,mime,size,created_at,message_id OR DELETE ON app.chat_attachments
 FOR EACH ROW EXECUTE FUNCTION app.attachment_scope();
CREATE FUNCTION app.delete_annotations() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NOT app.importing(NEW.wid) THEN
  DELETE FROM app.file_annotations WHERE wid=NEW.wid AND bot_id=NEW.id;
 END IF;
 RETURN NULL;
END $$;
CREATE TRIGGER delete_bot_file_annotations AFTER UPDATE OF status ON app.bots
 FOR EACH ROW WHEN (NEW.status='deleted') EXECUTE FUNCTION app.delete_annotations();

-- Withdrawal is visible before any network I/O. Direct deletes (including
-- lifecycle cleanup) have exactly the same pending-object handoff.
CREATE FUNCTION app.stage_attachment_delete() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NOT app.importing(OLD.wid) THEN
  INSERT INTO app.pending_attachment_deletions(wid,object_key,created_at)
   SELECT OLD.wid,object_key,floor(extract(epoch FROM clock_timestamp())*1000)::bigint FROM (
    SELECT object_key FROM app.attachment_objects WHERE wid=OLD.wid AND attachment_id=OLD.id
    UNION SELECT object_key FROM app.pending_attachment_uploads WHERE wid=OLD.wid AND attachment_id=OLD.id
   ) keys ON CONFLICT(wid,object_key) DO NOTHING;
  DELETE FROM app.pending_attachment_uploads WHERE wid=OLD.wid AND attachment_id=OLD.id;
  DELETE FROM app.archive_upload WHERE wid=OLD.wid AND id=OLD.id;
 END IF;
 RETURN OLD;
END $$;
CREATE TRIGGER withdraw_attachment BEFORE DELETE ON app.chat_attachments
 FOR EACH ROW EXECUTE FUNCTION app.stage_attachment_delete();
-- Integration FKs: chat_attachments and file_annotations (wid,bot_id) -> app.bots(wid,id)
-- (ON DELETE CASCADE for file_annotations), chat_attachments(wid,message_id) -> D07 messages(wid,id).
