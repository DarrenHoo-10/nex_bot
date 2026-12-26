CREATE INDEX cli_pending_handoffs ON app.cli_agent_workbench(wid,device_id,id)
 WHERE deleted_at IS NULL AND pending_handoff_json IS NOT NULL;
CREATE INDEX cli_worker_children ON app.cli_agent_workbench(wid,parent_id,kind,id)
 WHERE deleted_at IS NULL;
CREATE INDEX cli_starts_cleanup ON app.cli_agent_abandoned_starts(wid,device_id,created_at,op_id)
 WHERE stopped=0;
CREATE INDEX cli_transition_order ON app.cli_agent_workbench_events(wid,workbench_id,created_at,id);
CREATE TABLE app.cli_board_changes (
 wid uuid NOT NULL REFERENCES control.workspace,
 workbench_id text NOT NULL,
 source text NOT NULL,
 version bigint NOT NULL,
 PRIMARY KEY(wid,workbench_id),
 FOREIGN KEY(wid,workbench_id) REFERENCES app.cli_agent_workbench(wid,id) ON DELETE CASCADE
);
SELECT control.protect('app.cli_board_changes'),control.guard('app.cli_board_changes');
CREATE TRIGGER cli_state AFTER INSERT OR UPDATE OR DELETE ON app.cli_board_changes
 FOR EACH ROW EXECUTE FUNCTION app.state_event();
CREATE INDEX cli_board_changes_source ON app.cli_board_changes(wid,source);
