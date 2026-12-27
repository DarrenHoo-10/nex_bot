-- Keep only the most recent receipt on the row it settles. Clear it when
-- claiming a new attempt. Never persist unencrypted grants or QR payloads.
ALTER TABLE app.feishu_delivery_parts
    ADD COLUMN send_receipt text,
    ADD COLUMN confirmation jsonb;
ALTER TABLE app.feishu_flows
    ADD COLUMN step_attempt uuid,
    ADD COLUMN step_epoch bigint,
    ADD COLUMN step_receipt text;
ALTER TABLE app.personal_feishu_apps
    ADD COLUMN refresh_receipt text,
    ADD COLUMN profile_receipt text,
    ADD COLUMN socket_attempt uuid,
    ADD COLUMN socket_epoch bigint,
    ADD COLUMN socket_receipt text;
