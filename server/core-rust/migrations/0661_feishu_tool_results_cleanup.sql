-- Purge cached Feishu tool results atomically in the same transaction when
-- tool_calls payloads are scrubbed/deleted or when a task is forgotten.
-- Normal execution keeps retention_stage = 0 and a non-empty canonical_envelope,
-- so in-flight and settled calls are never touched.
CREATE FUNCTION app.feishu_drop_tool_results() RETURNS trigger LANGUAGE plpgsql
SET search_path = pg_catalog, pg_temp AS $$
BEGIN
  IF TG_OP = 'DELETE' THEN
    IF NOT app.importing(OLD.wid) THEN
      DELETE FROM app.feishu_tool_results WHERE wid = OLD.wid AND call_id = OLD.id;
    END IF;
    RETURN NULL;
  END IF;
  IF NOT app.importing(NEW.wid) THEN
    DELETE FROM app.feishu_tool_results WHERE wid = NEW.wid AND call_id = NEW.id;
  END IF;
  RETURN NULL;
END $$;
REVOKE EXECUTE ON FUNCTION app.feishu_drop_tool_results() FROM PUBLIC;

CREATE TRIGGER feishu_drop_tool_results_update
  AFTER UPDATE OF retention_stage, arguments_json, canonical_envelope, result_json ON app.tool_calls
  FOR EACH ROW
  WHEN (
    NEW.retention_stage >= 2
    OR (NEW.arguments_json = '{}'
        AND NEW.canonical_envelope = '{}'
        AND (NEW.result_json IS NULL OR NEW.result_json = 'null'))
  )
  EXECUTE FUNCTION app.feishu_drop_tool_results();

CREATE TRIGGER feishu_drop_tool_results_delete
  AFTER DELETE ON app.tool_calls
  FOR EACH ROW
  EXECUTE FUNCTION app.feishu_drop_tool_results();

CREATE FUNCTION app.feishu_forget_task_results() RETURNS trigger LANGUAGE plpgsql
SET search_path = pg_catalog, pg_temp AS $$
BEGIN
  IF NOT app.importing(NEW.wid) THEN
    DELETE FROM app.feishu_tool_results r
    USING app.tool_calls t
    WHERE r.wid = NEW.wid AND t.wid = NEW.wid AND t.task_id = NEW.task_id AND r.call_id = t.id;
  END IF;
  RETURN NULL;
END $$;
REVOKE EXECUTE ON FUNCTION app.feishu_forget_task_results() FROM PUBLIC;

CREATE TRIGGER feishu_forget_task_results
  AFTER INSERT ON app.memory_forgotten_tasks
  FOR EACH ROW
  EXECUTE FUNCTION app.feishu_forget_task_results();
