ALTER TABLE app.feishu_destinations
 ADD COLUMN ingest_until bigint,
 ADD COLUMN member_sync_at bigint,
 ADD COLUMN member_profiles jsonb NOT NULL DEFAULT '{}';
CREATE INDEX feishu_card_edits ON app.feishu_delivery_parts(wid,app_id,chat_id,target_id,state)
 WHERE operation='patch';
CREATE TABLE app.feishu_tool_results(
 wid uuid NOT NULL REFERENCES control.workspace, call_id text NOT NULL,
 digest text NOT NULL, result jsonb NOT NULL, PRIMARY KEY(wid,call_id));
SELECT control.protect('app.feishu_tool_results');
SELECT control.guard('app.feishu_tool_results');
CREATE TRIGGER feishu_changed AFTER INSERT OR UPDATE OR DELETE ON app.feishu_tool_results
 FOR EACH ROW EXECUTE FUNCTION app.state_event();
CREATE UNIQUE INDEX feishu_edit_inflight ON app.feishu_delivery_parts(wid,app_id,chat_id,target_id)
 WHERE operation='patch' AND state='sending';
