-- Never dispatch a claimed effect twice. Unknown attempts retain their
-- original source key until the supplying port has a definitive receipt.
CREATE TABLE app.cli_tasks (
 wid uuid NOT NULL REFERENCES control.workspace,
 kind text NOT NULL CHECK(kind IN ('summary','translation','next_step','supervision','attention','fork')),
 source_key text NOT NULL, session_key text NOT NULL, input text NOT NULL,
 state text NOT NULL CHECK(state IN ('pending','running','unknown','done','failed')),
 due_at bigint NOT NULL, updated_at bigint NOT NULL, result text, attempts bigint NOT NULL DEFAULT 0,
 PRIMARY KEY(wid,kind,source_key),
 FOREIGN KEY(wid,session_key) REFERENCES app.cli_agent_sessions(wid,key) ON DELETE CASCADE
);
SELECT control.protect('app.cli_tasks'),control.guard('app.cli_tasks');
CREATE TRIGGER cli_state AFTER INSERT OR UPDATE OR DELETE ON app.cli_tasks
 FOR EACH ROW EXECUTE FUNCTION app.state_event();
CREATE INDEX cli_tasks_due ON app.cli_tasks(wid,kind,state,due_at,source_key);
CREATE INDEX cli_tasks_session ON app.cli_tasks(wid,session_key);
CREATE INDEX cli_turns_ended ON app.cli_agent_turns(wid,session_key,ended_at,turn_id) WHERE ended_at IS NOT NULL;
CREATE INDEX cli_span_window ON app.cli_agent_spans(wid,started_at,session_key);
CREATE INDEX cli_turn_window ON app.cli_agent_turns(wid,started_at,session_key);
CREATE INDEX cli_history_object ON app.cli_history_images(wid,file_id);
CREATE INDEX cli_media_object ON app.cli_agent_images(wid,object_key);
CREATE INDEX cli_item_epoch ON app.cli_agent_items(wid,session_key,epoch);
CREATE INDEX cli_conversation_epoch ON app.cli_agent_conversation(wid,session_key,epoch);
CREATE INDEX cli_op_timeout ON app.cli_agent_ops(wid,status,created_at,id);
CREATE INDEX cli_message_receipt ON app.cli_agent_outbox(wid,session_key,request_id,client_message_id);
