-- Purge cached Feishu tool results atomically in the same transaction when
-- tool_calls payloads are scrubbed/deleted or when a task is forgotten, and
-- block late writes after scrub, forget, or bot retirement.
-- A workspace-scoped advisory xact lock serializes late-write guards against
-- concurrent revoke/forget/scrub statements without introducing row-lock cycles.

CREATE FUNCTION app.feishu_guard_tool_result() RETURNS trigger LANGUAGE plpgsql
SET search_path = pg_catalog, pg_temp AS $$
DECLARE
  v_task_id text;
  v_bot_id text;
  v_stage bigint;
  v_args text;
  v_env text;
  v_res text;
BEGIN
  IF app.importing(NEW.wid) THEN
    RETURN NEW;
  END IF;
  PERFORM pg_advisory_xact_lock(hashtextextended('feishu_tool_results:' || NEW.wid::text, 0));
  SELECT t.task_id, t.bot_id, t.retention_stage, t.arguments_json, t.canonical_envelope, t.result_json
    INTO v_task_id, v_bot_id, v_stage, v_args, v_env, v_res
    FROM app.tool_calls t
   WHERE t.wid = NEW.wid AND t.id = NEW.call_id;
  IF NOT FOUND THEN
    RETURN NEW;
  END IF;
  IF v_stage >= 2
     OR (v_args = '{}' AND v_env = '{}' AND (v_res IS NULL OR v_res = 'null'))
     OR EXISTS (SELECT FROM app.memory_forgotten_tasks f WHERE f.wid = NEW.wid AND f.task_id = v_task_id)
     OR NOT EXISTS (SELECT FROM app.bots b WHERE b.wid = NEW.wid AND b.id = v_bot_id AND b.status = 'active')
  THEN
    RETURN NULL;
  END IF;
  RETURN NEW;
END $$;
REVOKE EXECUTE ON FUNCTION app.feishu_guard_tool_result() FROM PUBLIC;

CREATE TRIGGER z_feishu_guard_tool_result
  BEFORE INSERT OR UPDATE ON app.feishu_tool_results
  FOR EACH ROW
  EXECUTE FUNCTION app.feishu_guard_tool_result();

CREATE FUNCTION app.feishu_drop_tool_results_update() RETURNS trigger LANGUAGE plpgsql
SET search_path = pg_catalog, pg_temp AS $$
DECLARE
  w uuid;
BEGIN
  FOR w IN
    SELECT DISTINCT wid
      FROM new_calls
     WHERE retention_stage >= 2
        OR (arguments_json = '{}'
            AND canonical_envelope = '{}'
            AND (result_json IS NULL OR result_json = 'null'))
  LOOP
    IF app.importing(w) THEN
      CONTINUE;
    END IF;
    PERFORM pg_advisory_xact_lock(hashtextextended('feishu_tool_results:' || w::text, 0));
    IF NOT EXISTS (SELECT FROM app.feishu_tool_results WHERE wid = w) THEN
      CONTINUE;
    END IF;
    DELETE FROM app.feishu_tool_results r
    USING new_calls n
    WHERE r.wid = w
      AND n.wid = w
      AND r.call_id = n.id
      AND (
        n.retention_stage >= 2
        OR (n.arguments_json = '{}'
            AND n.canonical_envelope = '{}'
            AND (n.result_json IS NULL OR n.result_json = 'null'))
      );
  END LOOP;
  RETURN NULL;
END $$;
REVOKE EXECUTE ON FUNCTION app.feishu_drop_tool_results_update() FROM PUBLIC;

CREATE TRIGGER feishu_drop_tool_results_update
  AFTER UPDATE ON app.tool_calls
  REFERENCING NEW TABLE AS new_calls
  FOR EACH STATEMENT
  EXECUTE FUNCTION app.feishu_drop_tool_results_update();

CREATE FUNCTION app.feishu_drop_tool_results_delete() RETURNS trigger LANGUAGE plpgsql
SET search_path = pg_catalog, pg_temp AS $$
DECLARE
  w uuid;
BEGIN
  FOR w IN SELECT DISTINCT wid FROM old_calls LOOP
    IF app.importing(w) THEN
      CONTINUE;
    END IF;
    PERFORM pg_advisory_xact_lock(hashtextextended('feishu_tool_results:' || w::text, 0));
    IF NOT EXISTS (SELECT FROM app.feishu_tool_results WHERE wid = w) THEN
      CONTINUE;
    END IF;
    DELETE FROM app.feishu_tool_results r
    USING old_calls o
    WHERE r.wid = w AND o.wid = w AND r.call_id = o.id;
  END LOOP;
  RETURN NULL;
END $$;
REVOKE EXECUTE ON FUNCTION app.feishu_drop_tool_results_delete() FROM PUBLIC;

CREATE TRIGGER feishu_drop_tool_results_delete
  AFTER DELETE ON app.tool_calls
  REFERENCING OLD TABLE AS old_calls
  FOR EACH STATEMENT
  EXECUTE FUNCTION app.feishu_drop_tool_results_delete();

CREATE FUNCTION app.feishu_forget_task_results() RETURNS trigger LANGUAGE plpgsql
SET search_path = pg_catalog, pg_temp AS $$
DECLARE
  w uuid;
BEGIN
  FOR w IN SELECT DISTINCT wid FROM new_forgotten LOOP
    IF app.importing(w) THEN
      CONTINUE;
    END IF;
    PERFORM pg_advisory_xact_lock(hashtextextended('feishu_tool_results:' || w::text, 0));
    IF NOT EXISTS (SELECT FROM app.feishu_tool_results WHERE wid = w) THEN
      CONTINUE;
    END IF;
    DELETE FROM app.feishu_tool_results r
    USING app.tool_calls t, new_forgotten f
    WHERE r.wid = w
      AND t.wid = w
      AND f.wid = w
      AND t.task_id = f.task_id
      AND r.call_id = t.id;
  END LOOP;
  RETURN NULL;
END $$;
REVOKE EXECUTE ON FUNCTION app.feishu_forget_task_results() FROM PUBLIC;

CREATE TRIGGER feishu_forget_task_results
  AFTER INSERT ON app.memory_forgotten_tasks
  REFERENCING NEW TABLE AS new_forgotten
  FOR EACH STATEMENT
  EXECUTE FUNCTION app.feishu_forget_task_results();
