-- 0416 has shipped on the shared branch. Retain its checksum and remove
-- only the duplicate of 0351's bot_object_waiters(wid,object_key,operation_id).
DROP INDEX app.attachment_bot_object_waiters;
