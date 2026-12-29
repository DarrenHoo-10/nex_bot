-- Dequeue forgotten or erased chat items from app.wecom_queue in the same
-- transaction as the privacy fence so receiver scans never revisit them.
CREATE FUNCTION app.wecom_dequeue_forgotten() RETURNS trigger LANGUAGE plpgsql
SET search_path = pg_catalog, pg_temp AS $$
DECLARE
  w uuid;
BEGIN
  FOR w IN SELECT DISTINCT wid FROM new_forgotten LOOP
    IF app.importing(w) THEN
      CONTINUE;
    END IF;
    IF NOT EXISTS (SELECT FROM app.wecom_queue WHERE wid = w) THEN
      CONTINUE;
    END IF;
    DELETE FROM app.wecom_queue q
    USING app.message m, new_forgotten f
    WHERE q.wid = w
      AND q.kind = 'answer'
      AND m.wid = w
      AND f.wid = w
      AND q.id = m.id
      AND m.task_id = f.task_id;
    DELETE FROM app.wecom_queue q
    USING app.approvals a, app.tool_calls t, new_forgotten f
    WHERE q.wid = w
      AND q.kind = 'approval'
      AND a.wid = w
      AND t.wid = w
      AND f.wid = w
      AND q.id = a.id
      AND t.id = a.tool_call_id
      AND t.task_id = f.task_id;
  END LOOP;
  RETURN NULL;
END $$;
REVOKE EXECUTE ON FUNCTION app.wecom_dequeue_forgotten() FROM PUBLIC;

CREATE TRIGGER wecom_dequeue_forgotten
  AFTER INSERT ON app.memory_forgotten_tasks
  REFERENCING NEW TABLE AS new_forgotten
  FOR EACH STATEMENT
  EXECUTE FUNCTION app.wecom_dequeue_forgotten();

CREATE FUNCTION app.wecom_dequeue_erased() RETURNS trigger LANGUAGE plpgsql
SET search_path = pg_catalog, pg_temp AS $$
DECLARE
  w uuid;
BEGIN
  FOR w IN SELECT DISTINCT wid FROM new_batches WHERE kind = 'message' LOOP
    IF app.importing(w) THEN
      CONTINUE;
    END IF;
    IF NOT EXISTS (SELECT FROM app.wecom_queue WHERE wid = w AND kind = 'answer') THEN
      CONTINUE;
    END IF;
    DELETE FROM app.wecom_queue q
    WHERE q.wid = w
      AND q.kind = 'answer'
      AND q.id IN (
        SELECT unnest(b.ids)
          FROM new_batches b
         WHERE b.wid = w AND b.kind = 'message'
      );
  END LOOP;
  RETURN NULL;
END $$;
REVOKE EXECUTE ON FUNCTION app.wecom_dequeue_erased() FROM PUBLIC;

CREATE TRIGGER wecom_dequeue_erased
  AFTER INSERT ON app.chat_erase_batch
  REFERENCING NEW TABLE AS new_batches
  FOR EACH STATEMENT
  EXECUTE FUNCTION app.wecom_dequeue_erased();
