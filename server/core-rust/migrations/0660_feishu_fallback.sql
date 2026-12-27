-- Keep the workspace part and its dependent replies stable. An explicitly
-- rejected request needs its own gateway identity for the alternate send.
ALTER TABLE app.feishu_delivery_parts ADD COLUMN fallback text
  CHECK(fallback IN ('card','sticker'));
