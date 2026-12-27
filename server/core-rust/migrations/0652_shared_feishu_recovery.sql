-- Preserve the idempotency key after an explicit close.
ALTER TABLE control.feishu_sends ADD COLUMN closed_at bigint;
ALTER TABLE control.feishu_router_inbox ADD COLUMN dispatch_count integer NOT NULL DEFAULT 0;
CREATE INDEX feishu_parked_inbox ON control.feishu_router_inbox(wid,target_wid)
 WHERE state='pending' AND dispatch_count>=10;
