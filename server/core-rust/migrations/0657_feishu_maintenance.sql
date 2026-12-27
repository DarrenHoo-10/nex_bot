-- A removed connector loses its grants in the foreground transaction.
-- Keep its app id reserved until all old routing history has been removed.
CREATE TABLE app.feishu_cleanup (
    wid uuid NOT NULL REFERENCES control.workspace,
    app_id text NOT NULL,
    PRIMARY KEY (wid,app_id)
);
SELECT control.protect('app.feishu_cleanup');
SELECT control.guard('app.feishu_cleanup');
CREATE TRIGGER feishu_changed AFTER INSERT OR UPDATE OR DELETE ON app.feishu_cleanup
    FOR EACH ROW EXECUTE FUNCTION app.state_event();

CREATE INDEX feishu_inbound_probe ON app.personal_feishu_messages(wid,next_at)
    WHERE state='parked' AND attempts<12;
CREATE INDEX feishu_removed_outbound ON app.personal_feishu_outbound(wid,app_id);
CREATE INDEX feishu_removed_actions ON app.feishu_task_actions(wid,app_id);
CREATE INDEX feishu_removed_parts ON app.feishu_delivery_parts(wid,app_id,id);
CREATE INDEX feishu_removed_keys ON app.feishu_sticker_keys(wid,app_id);
CREATE INDEX feishu_removed_subscriptions ON app.feishu_subscriptions(wid,app_id);
