CREATE TABLE app.todo_runs (
  wid uuid REFERENCES control.workspace, client_id text NOT NULL, todo_id text NOT NULL,
  request_hash text NOT NULL, task_id text NOT NULL, PRIMARY KEY(wid,client_id),
  UNIQUE(wid,task_id), FOREIGN KEY(wid,todo_id) REFERENCES app.todos(wid,id)
);
CREATE TABLE app.todo_tool_receipts (
  wid uuid REFERENCES control.workspace, call_id text NOT NULL, argument_hash text NOT NULL, todo_id text NOT NULL,
  PRIMARY KEY(wid,call_id), FOREIGN KEY(wid,todo_id) REFERENCES app.todos(wid,id)
);
CREATE INDEX todo_attachment_lookup ON app.todo_attachments(wid,attachment_id);
CREATE INDEX todo_running_task ON app.todos(wid,task_id) WHERE status='running' AND task_id IS NOT NULL;
CREATE INDEX todo_by_bot ON app.todos(wid,bot_id) WHERE bot_id IS NOT NULL;
CREATE INDEX todo_runs_by_todo ON app.todo_runs(wid,todo_id);
CREATE INDEX todo_receipts_by_todo ON app.todo_tool_receipts(wid,todo_id);
CREATE TRIGGER run_immutable BEFORE UPDATE OR DELETE ON app.todo_runs FOR EACH ROW EXECUTE FUNCTION app.immutable();
CREATE TRIGGER tool_receipt_immutable BEFORE UPDATE OR DELETE ON app.todo_tool_receipts FOR EACH ROW EXECUTE FUNCTION app.immutable();

-- D06 owns the full preview. Keep this contribution separate until the shared revision table lands.
CREATE TABLE app.todo_lifecycle_revisions (
  wid uuid REFERENCES control.workspace, bot_id text NOT NULL, revision bigint NOT NULL, PRIMARY KEY(wid,bot_id)
);
DO $$
DECLARE t regclass;
BEGIN
  FOREACH t IN ARRAY ARRAY['app.todo_runs','app.todo_tool_receipts','app.todo_lifecycle_revisions']::regclass[] LOOP
    PERFORM control.protect(t);
    PERFORM control.guard(t);
    EXECUTE format('CREATE TRIGGER todo_state AFTER INSERT OR UPDATE OR DELETE ON %s FOR EACH ROW EXECUTE FUNCTION app.state_event()',t);
  END LOOP;
END $$;
CREATE TRIGGER todos_state AFTER INSERT OR UPDATE OR DELETE ON app.todos FOR EACH ROW EXECUTE FUNCTION app.state_event();
CREATE TRIGGER todo_attachments_state AFTER INSERT OR UPDATE OR DELETE ON app.todo_attachments FOR EACH ROW EXECUTE FUNCTION app.state_event();
CREATE FUNCTION app.todo_lifecycle() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE w uuid:=coalesce(NEW.wid,OLD.wid);
BEGIN
  IF app.importing(w) THEN RETURN NULL; END IF;
  INSERT INTO app.todo_lifecycle_revisions(wid,bot_id,revision)
    SELECT wid,id,1 FROM app.bots WHERE wid=w AND status='active' AND id IN (OLD.bot_id,NEW.bot_id) ORDER BY id
    ON CONFLICT(wid,bot_id) DO UPDATE SET revision=todo_lifecycle_revisions.revision+1;
  RETURN NULL;
END $$;
REVOKE EXECUTE ON FUNCTION app.todo_lifecycle FROM PUBLIC;
CREATE TRIGGER lifecycle_scope_todos AFTER INSERT OR UPDATE OR DELETE ON app.todos FOR EACH ROW EXECUTE FUNCTION app.todo_lifecycle();
-- preferences_insert and preferences_update are in 0004. D08 calls todo_task_ended in its final transaction.
-- Cross-domain FKs pending integration: todo_runs(wid,task_id) -> tasks(wid,id),
-- todo_tool_receipts(wid,call_id) -> tool_calls(wid,id), todo_lifecycle_revisions(wid,bot_id) -> bots(wid,id).
-- todo_attachments intentionally has no attachment FK. Historical references may outlive the object.
