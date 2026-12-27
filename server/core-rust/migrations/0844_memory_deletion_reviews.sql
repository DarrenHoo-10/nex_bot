-- D07 owns the physical job. A completed chat page is not a memory review.
CREATE TABLE app.memory_deletion_reviews (
    wid uuid NOT NULL,
    job_id text NOT NULL,
    bot_id text,
    cursor bigint NOT NULL DEFAULT 0,
    document_cursor bigint NOT NULL DEFAULT 0,
    attempts bigint NOT NULL DEFAULT 0,
    next_attempt bigint NOT NULL DEFAULT 0,
    PRIMARY KEY(wid,job_id),
    FOREIGN KEY(wid,job_id) REFERENCES app.message_deletion_jobs(wid,id) ON DELETE CASCADE
);
SELECT control.protect('app.memory_deletion_reviews'),control.guard('app.memory_deletion_reviews');
SELECT control.register_bot_table('app.memory_deletion_reviews','清理','D27 独立复查撤回消息的记忆和文档引用');
CREATE INDEX memory_review_due ON app.memory_deletion_reviews(wid,bot_id,next_attempt,job_id);
CREATE FUNCTION app.memory_start_review() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO app.memory_deletion_reviews(wid,job_id,bot_id,cursor,document_cursor)
      VALUES(NEW.wid,NEW.id,NEW.bot_id,NEW.cursor,NEW.document_cursor);
    RETURN NULL;
END $$;
CREATE TRIGGER memory_start_review AFTER INSERT ON app.message_deletion_jobs
 FOR EACH ROW WHEN (NEW.completed_at IS NULL) EXECUTE FUNCTION app.memory_start_review();

CREATE VIEW app.memory_pending_reviews WITH (security_invoker=true) AS
 SELECT r.wid,r.job_id AS id,r.bot_id,r.cursor,r.document_cursor,r.next_attempt,j.created_at,j.message_ids
 FROM app.memory_deletion_reviews r JOIN app.message_deletion_jobs j ON j.wid=r.wid AND j.id=r.job_id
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
