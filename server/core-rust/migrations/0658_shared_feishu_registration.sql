-- Fence the reply to each G -> W/N dispatch independently of the event key.
ALTER TABLE control.feishu_router_inbox ADD COLUMN dispatch_attempt uuid, ADD COLUMN receipt_hash text;
CREATE UNIQUE INDEX feishu_send_attempt ON control.feishu_sends(wid,attempt);
ALTER TABLE control.feishu_handoffs ADD COLUMN registration_hash text;
