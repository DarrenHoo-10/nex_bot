-- D27 also consumes imported, unbatched message review jobs. Its review
-- cursor is never proof that D07 has removed all bodies for a paged job.
CREATE FUNCTION app.chat_require_erased() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF EXISTS (SELECT FROM app.chat_erase_batch
             WHERE wid=NEW.wid AND job_id=NEW.id) THEN
    RAISE EXCEPTION 'chat erasure still pending' USING ERRCODE='40001';
  END IF;
  RETURN NEW;
END $$;
REVOKE EXECUTE ON FUNCTION app.chat_require_erased() FROM PUBLIC;
CREATE TRIGGER chat_require_erased BEFORE UPDATE OF completed_at ON app.message_deletion_jobs
  FOR EACH ROW WHEN (OLD.completed_at IS NULL AND NEW.completed_at IS NOT NULL)
  EXECUTE FUNCTION app.chat_require_erased();
