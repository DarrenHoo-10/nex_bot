CREATE INDEX wecom_verified_account ON control.wecom_registry(wid,target_wid,wecom_bot_id)
 WHERE expires_at IS NULL;

-- Only a committed, explicit configuration change can authorize a
-- fresh provisional claim. A background reconnect cannot extend it.
ALTER TABLE app.personal_wecom_apps ADD COLUMN request_claim boolean NOT NULL DEFAULT false;

-- SQLite did not store an inbound generation. The parent app has already
-- been copied when the importer writes messages, including on resume.
CREATE FUNCTION app.wecom_import_generation() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF app.importing(NEW.wid) THEN
        SELECT receiver_generation INTO STRICT NEW.receiver_generation
          FROM app.personal_wecom_apps WHERE wid=NEW.wid AND wecom_bot_id=NEW.wecom_bot_id;
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER wecom_message_generation BEFORE INSERT ON app.personal_wecom_messages
 FOR EACH ROW EXECUTE FUNCTION app.wecom_import_generation();

-- One watermark per source, independent of message timestamps. The
-- collector locks each progress row before reading the next page.
CREATE TABLE app.wecom_progress (
    wid uuid REFERENCES control.workspace, kind text CHECK(kind IN ('approval','answer')),
    through bigint NOT NULL, PRIMARY KEY(wid,kind)
);
CREATE TABLE app.wecom_queue (
    wid uuid REFERENCES control.workspace, kind text CHECK(kind IN ('approval','answer')),
    id text, connector_id text NOT NULL, generation bigint NOT NULL,
    created_at bigint NOT NULL, position bigint NOT NULL, PRIMARY KEY(wid,kind,id),
    FOREIGN KEY(wid,connector_id) REFERENCES app.personal_wecom_apps ON DELETE CASCADE
);
CREATE INDEX wecom_queued_answers ON app.wecom_queue(wid,connector_id,generation,created_at,position)
 WHERE kind='answer';
CREATE INDEX wecom_queued_approvals ON app.wecom_queue(wid,connector_id,generation,id)
 WHERE kind='approval';
CREATE INDEX wecom_new_answers ON app.message(wid,legacy_seq)
 WHERE deleted_ms IS NULL AND role IN ('assistant','system')
 AND (source_key LIKE 'answer:%' OR source_key LIKE 'job-report:%' OR (role='system' AND kind='error'));
CREATE INDEX wecom_new_approvals ON app.approvals(wid,legacy_seq) WHERE status='pending';
DO $$ DECLARE t regclass; BEGIN
  FOREACH t IN ARRAY ARRAY['app.wecom_queue','app.wecom_progress']::regclass[] LOOP
    PERFORM control.protect(t);
    PERFORM control.guard(t);
    EXECUTE format('CREATE TRIGGER wecom_state AFTER INSERT OR UPDATE OR DELETE ON %s FOR EACH ROW EXECUTE FUNCTION app.state_event()',t);
  END LOOP;
END $$;
-- Terminal sends leave the active index. Intermediate fragments stay
-- queued until the last fragment is acknowledged. A late rejection
-- of an unknown send can still be retried through the original row.
CREATE FUNCTION app.wecom_dequeue() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.source_key LIKE 'approval:%' THEN
        DELETE FROM app.wecom_queue WHERE wid=NEW.wid AND kind='approval' AND id=substr(NEW.source_key,10);
    ELSIF NEW.answer_id IS NOT NULL AND
          (NEW.state='closed' OR NEW.source_key='answer:'||NEW.answer_id) THEN
        DELETE FROM app.wecom_queue WHERE wid=NEW.wid AND kind='answer' AND id=NEW.answer_id;
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER wecom_dequeue AFTER UPDATE OF state ON app.personal_wecom_outbound
 FOR EACH ROW WHEN (NEW.state IN ('sent','closed')) EXECUTE FUNCTION app.wecom_dequeue();

-- A publisher outside the workflow lock can allocate a sequence, stall
-- and commit after the next publisher. Serialize just its commit with the
-- watermark and rewind for late inserts. Collection is idempotent.
CREATE FUNCTION app.wecom_check_position() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NOT app.importing(NEW.wid) THEN
        INSERT INTO app.wecom_progress AS p(wid,kind,through)
          VALUES(NEW.wid,TG_ARGV[0],'-9223372036854775808'::bigint)
          ON CONFLICT(wid,kind) DO UPDATE SET through=NEW.legacy_seq-1
          WHERE p.through>=NEW.legacy_seq;
    END IF;
    RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER wecom_answer_position AFTER INSERT ON app.message
 DEFERRABLE INITIALLY DEFERRED FOR EACH ROW
 WHEN(NEW.role IN ('assistant','system') AND (NEW.source_key LIKE 'answer:%'
    OR NEW.source_key LIKE 'job-report:%' OR (NEW.role='system' AND NEW.kind='error')))
 EXECUTE FUNCTION app.wecom_check_position('answer');
CREATE CONSTRAINT TRIGGER wecom_approval_position AFTER INSERT ON app.approvals
 DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN(NEW.status='pending')
 EXECUTE FUNCTION app.wecom_check_position('approval');

CREATE FUNCTION app.wecom_remove_approval() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP='DELETE' OR NEW.status<>'pending' THEN
        DELETE FROM app.wecom_queue WHERE wid=OLD.wid AND kind='approval' AND id=OLD.id;
    END IF;
    RETURN NULL;
END $$;
CREATE TRIGGER wecom_remove_approval AFTER UPDATE OF status OR DELETE ON app.approvals
 FOR EACH ROW WHEN (OLD.status='pending') EXECUTE FUNCTION app.wecom_remove_approval();
