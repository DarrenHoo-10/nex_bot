-- No message body in the queue. The consumer rechecks the source digest.
CREATE TABLE app.memory_work(
 wid uuid REFERENCES control.workspace,id text,bot_id text NOT NULL,kind text NOT NULL,
 source_ids text[] NOT NULL,source_hash text NOT NULL,config_version bigint NOT NULL,
 import_id text,last_seq bigint NOT NULL,created_at bigint NOT NULL,organizer_stamp text,
 PRIMARY KEY(wid,id),UNIQUE(wid,bot_id)
);
SELECT control.register_bot_table('app.memory_work','清理','D27 取消该助手在途的记忆整理任务，阻止迟到回执写回。');
SELECT control.protect('app.memory_work'),control.guard('app.memory_work');
CREATE TRIGGER memory_work_state AFTER INSERT OR UPDATE OR DELETE ON app.memory_work FOR EACH ROW EXECUTE FUNCTION app.state_event();
CREATE INDEX memory_work_time ON app.memory_work(wid,created_at,id);
CREATE INDEX memory_by_source ON app.assistant_memory_uses(wid,task_id,message_id);
-- Revoke outstanding receipts as soon as a relevant source is removed.
CREATE FUNCTION app.memory_cancel_work() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NOT app.importing(OLD.wid) THEN
   DELETE FROM app.memory_work WHERE wid=OLD.wid AND (bot_id=OLD.bot_id OR OLD.id=ANY(source_ids));
 END IF;
 RETURN NULL;
END $$;
REVOKE EXECUTE ON FUNCTION app.memory_cancel_work FROM PUBLIC;
CREATE TRIGGER memory_cancel AFTER UPDATE OF content,deleted_ms OR DELETE ON app.message
 FOR EACH ROW EXECUTE FUNCTION app.memory_cancel_work();
CREATE TRIGGER memory_cancel AFTER UPDATE OF content,status OR DELETE ON app.assistant_memories
 FOR EACH ROW EXECUTE FUNCTION app.memory_cancel_work();

-- Old task recalls may still contain generated text. They must not be reused
-- after an access change, even if the topic was inherited via a parent.
CREATE FUNCTION app.memory_permissions_changed() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE w uuid:=coalesce(NEW.wid,OLD.wid);
BEGIN
 IF app.importing(w) THEN RETURN NULL; END IF;
 DELETE FROM app.task_recall WHERE wid=w;
 DELETE FROM app.user_topic_indexed WHERE wid=w;
 DELETE FROM app.memory_work WHERE wid=w AND kind='topic';
 RETURN NULL;
END $$;
REVOKE EXECUTE ON FUNCTION app.memory_permissions_changed FROM PUBLIC;
CREATE TRIGGER memory_revoke AFTER INSERT OR UPDATE OR DELETE ON app.user_topic_access
 FOR EACH ROW EXECUTE FUNCTION app.memory_permissions_changed();
CREATE TRIGGER memory_revoke AFTER UPDATE OF sensitivity,owner,parent_id OR DELETE ON app.assistant_topics
 FOR EACH ROW EXECUTE FUNCTION app.memory_permissions_changed();
CREATE TRIGGER memory_revoke AFTER UPDATE OF access_level ON app.memory_documents
 FOR EACH ROW WHEN (OLD.access_level IS DISTINCT FROM NEW.access_level) EXECUTE FUNCTION app.memory_permissions_changed();

CREATE FUNCTION app.memory_document_gone() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF app.importing(OLD.wid) THEN RETURN NULL; END IF;
 DELETE FROM app.memory_posting WHERE wid=OLD.wid AND kind='body' AND ref=OLD.id;
 DELETE FROM app.assistant_topic_members WHERE wid=OLD.wid AND kind='document' AND ref_id=OLD.id;
 DELETE FROM app.assistant_topic_member_scan WHERE wid=OLD.wid AND kind='document' AND ref_id=OLD.id;
 IF to_regclass('app.document_chunks') IS NOT NULL THEN
   DELETE FROM app.document_chunks WHERE wid=OLD.wid AND document_id=OLD.id;
 END IF;
 RETURN NULL;
END $$;
REVOKE EXECUTE ON FUNCTION app.memory_document_gone FROM PUBLIC;
CREATE TRIGGER memory_gone AFTER UPDATE OF status ON app.memory_documents
 FOR EACH ROW WHEN(NEW.status='deleted') EXECUTE FUNCTION app.memory_document_gone();
