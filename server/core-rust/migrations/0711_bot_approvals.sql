-- A single owner for a live permission request. Seen rows prevent a reconnect
-- from restarting the 120 second timer after transfer to the user.
CREATE TABLE app.bot_cli_approvals(
 wid uuid NOT NULL, session_key text NOT NULL, request_id text NOT NULL,
 bot_id text NOT NULL, conversation_id text, dispatch_id text, tool text NOT NULL,
 allow_always boolean NOT NULL, due_at bigint NOT NULL, updated_at bigint NOT NULL,
 state text NOT NULL CHECK(state IN ('held','deciding','visible','closed')),
 PRIMARY KEY(wid,session_key,request_id)
);
SELECT control.protect('app.bot_cli_approvals'),control.guard('app.bot_cli_approvals');
CREATE INDEX bot_approval_due ON app.bot_cli_approvals(wid,due_at) WHERE state IN ('held','deciding');
CREATE INDEX bot_tool_session ON app.bot_cli_tool_records(wid,session_key,sent_at DESC);
CREATE TRIGGER bot_approval_state AFTER INSERT OR DELETE OR UPDATE ON app.bot_cli_approvals
 FOR EACH ROW EXECUTE FUNCTION app.state_event();

SELECT control.register_bot_table('app.bot_cli_approvals','清理','D23 未决请求转交主人，已结束的关闭');
