-- The ticket identifies an authorized source revision. A step identifies
-- one provider batch. Unknown batches must survive worker and Core restarts.
ALTER TABLE app.library_work
  ADD COLUMN step bigint NOT NULL DEFAULT 0,
  ADD COLUMN embedding jsonb;
CREATE UNIQUE INDEX library_embedding_key ON app.library_work(wid,(embedding->>'key'))
  WHERE embedding IS NOT NULL;
CREATE FUNCTION app.library_reset_embedding() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  NEW.embedding := NULL;
  NEW.step := 0;
  RETURN NEW;
END $$;
CREATE TRIGGER library_reset_embedding BEFORE UPDATE OF ticket ON app.library_work
 FOR EACH ROW WHEN (NEW.ticket IS DISTINCT FROM OLD.ticket)
 EXECUTE FUNCTION app.library_reset_embedding();

ALTER TABLE app.library_closed DROP CONSTRAINT library_closed_kind_check;
ALTER TABLE app.library_closed ADD CHECK(kind IN ('matters','regroup','compose','review','index'));
