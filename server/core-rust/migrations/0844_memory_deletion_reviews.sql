-- D07 owns the physical job. Each D27 row freezes one bot's expanded
-- message page. D07's original request may be empty (topic deletion).
CREATE TABLE app.memory_deletion_reviews (
    wid uuid NOT NULL,
    id text NOT NULL,
    bot_id text NOT NULL,
    message_ids jsonb NOT NULL CHECK (jsonb_typeof(message_ids)='array'),
    created_at bigint NOT NULL,
    cursor bigint NOT NULL DEFAULT 0,
    document_cursor bigint NOT NULL DEFAULT 0,
    attempts bigint NOT NULL DEFAULT 0,
    next_attempt bigint NOT NULL DEFAULT 0,
    PRIMARY KEY(wid,id)
);
SELECT control.protect('app.memory_deletion_reviews'),control.guard('app.memory_deletion_reviews');
SELECT control.register_bot_table('app.memory_deletion_reviews','清理','D27 独立复查撤回消息的记忆和文档引用');
CREATE INDEX memory_review_due ON app.memory_deletion_reviews(wid,bot_id,next_attempt,created_at,id);
CREATE FUNCTION app.memory_start_review() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    -- Imported legacy jobs have neither callbacks nor D07's physical pages.
    IF app.importing(NEW.wid) THEN
      INSERT INTO app.memory_deletion_reviews(wid,id,bot_id,message_ids,created_at,cursor,document_cursor)
        VALUES(NEW.wid,'import:'||NEW.id,NEW.bot_id,NEW.message_ids::jsonb,NEW.created_at,NEW.cursor,NEW.document_cursor);
    END IF;
    RETURN NULL;
END $$;
CREATE TRIGGER memory_start_review AFTER INSERT ON app.message_deletion_jobs
 FOR EACH ROW WHEN (NEW.completed_at IS NULL AND NEW.bot_id IS NOT NULL) EXECUTE FUNCTION app.memory_start_review();

CREATE VIEW app.memory_pending_reviews WITH (security_invoker=true) AS
 SELECT r.wid,r.id,r.bot_id,r.cursor,r.document_cursor,r.next_attempt,r.created_at,r.message_ids
 FROM app.memory_deletion_reviews r
 WHERE r.wid=app.current_wid();

-- Before sealing, control.finish_batch has bound the import writer and
-- loaded every source table. Replay of a sealed batch does not run again.
CREATE FUNCTION app.memory_finish_targets() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF EXISTS(SELECT FROM app.memory_forget_rules WHERE wid=NEW.wid AND status<>'completed') THEN
   INSERT INTO app.memory_pending_targets(wid,rule_id,kind,target_id)
     SELECT wid,rule_id,kind,target_id FROM app.memory_erasure_scope WHERE wid=NEW.wid
     ON CONFLICT DO NOTHING;
 END IF;
 RETURN NEW;
END $$;
REVOKE EXECUTE ON FUNCTION app.memory_finish_targets(),app.memory_start_review() FROM PUBLIC;
CREATE TRIGGER memory_finish_targets BEFORE UPDATE OF state ON control.import_batch
 FOR EACH ROW WHEN (OLD.state='loading' AND NEW.state='sealed') EXECUTE FUNCTION app.memory_finish_targets();
