CREATE TABLE app.bot_cli_tool_records (
 wid uuid NOT NULL, tool_call_id text NOT NULL, task_id text NOT NULL,
 bot_id text NOT NULL, dispatch_id text, session_key text NOT NULL,
 tool_name text NOT NULL, action text NOT NULL, sent_at bigint NOT NULL,
 PRIMARY KEY(wid,tool_call_id)
);
SELECT control.protect('app.bot_cli_tool_records'),control.guard('app.bot_cli_tool_records');
CREATE TRIGGER bot_tool_state AFTER INSERT OR DELETE OR UPDATE ON app.bot_cli_tool_records
 FOR EACH ROW EXECUTE FUNCTION app.state_event();
CREATE INDEX bot_tool_task ON app.bot_cli_tool_records(wid,task_id);
CREATE INDEX bot_tool_dispatch ON app.bot_cli_tool_records(wid,dispatch_id,sent_at DESC);
CREATE INDEX bot_shot_tasks ON app.bot_cli_dispatches USING gin ((shots_tasks_json::jsonb)) WHERE shots_off=0;
CREATE INDEX bot_dispatch_scope ON app.bot_cli_dispatches(wid,group_id,group_root_id,group_message_id) WHERE group_id IS NOT NULL;
-- D25 owns cli_agent_images. Trigger execution occurs only after deployment
-- of the complete schema. No writes to a different workspace or image owner.
CREATE FUNCTION app.team_unpublish_shots() RETURNS trigger LANGUAGE plpgsql SET search_path=pg_catalog AS $$
DECLARE retained jsonb:='[]';
BEGIN
 IF app.importing(OLD.wid) OR OLD.shots_json IS NULL THEN RETURN NULL; END IF;
 IF TG_OP='UPDATE' THEN retained:=coalesce(NEW.shots_json::jsonb,'[]'); END IF;
 IF to_regclass('app.cli_agent_images') IS NOT NULL THEN
   UPDATE app.cli_agent_images SET published=0 WHERE wid=OLD.wid AND id IN (
     SELECT obj->k->>'id' FROM jsonb_array_elements(OLD.shots_json::jsonb) obj CROSS JOIN unnest(ARRAY['before','after']) k
     EXCEPT SELECT obj->k->>'id' FROM jsonb_array_elements(retained) obj CROSS JOIN unnest(ARRAY['before','after']) k
   );
 END IF;
 RETURN NULL;
END $$;
CREATE TRIGGER team_remove_shots AFTER DELETE OR UPDATE OF shots_json ON app.bot_cli_dispatches
 FOR EACH ROW EXECUTE FUNCTION app.team_unpublish_shots();
REVOKE EXECUTE ON FUNCTION app.team_unpublish_shots() FROM PUBLIC;

SELECT control.register_bot_table('app.bot_cli_tool_records','清理','D23 停止派发后删除工具与任务的关联');
