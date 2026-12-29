ALTER TABLE app.memory_forget_retry ADD COLUMN attempts integer NOT NULL DEFAULT 1 CHECK(attempts>0);

-- Normal receipts clear uncertain in their transaction. A cancellation
-- (including a source withdrawal) keeps a content-free audit trail.
CREATE FUNCTION app.memory_closed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF OLD.uncertain AND NOT app.importing(OLD.wid) THEN
   INSERT INTO app.memory_changes(wid,id,action,actor,entity,version,created_at)
   VALUES(OLD.wid,gen_random_uuid(),'memory.closed-unknown','memory',OLD.id,
     OLD.config_version,(extract(epoch FROM clock_timestamp())*1000)::bigint);
 END IF;
 RETURN NULL;
END $$;
REVOKE EXECUTE ON FUNCTION app.memory_closed FROM PUBLIC;
CREATE TRIGGER memory_closed AFTER DELETE ON app.memory_work
 FOR EACH ROW EXECUTE FUNCTION app.memory_closed();

CREATE OR REPLACE FUNCTION app.memory_cancel_work() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NOT app.importing(OLD.wid) THEN
   DELETE FROM app.memory_work WHERE wid=OLD.wid AND OLD.id=ANY(source_ids);
 END IF;
 RETURN NULL;
END $$;
