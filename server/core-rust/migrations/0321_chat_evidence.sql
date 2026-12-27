CREATE INDEX chat_legacy_message_task ON app.message(wid,task_id) WHERE conversation_id IS NULL;
CREATE INDEX chat_legacy_bot ON app.message(wid,bot_id) WHERE conversation_id IS NULL AND task_id IS NULL;
-- Use a fixed-size search key (not an identity or security digest).
-- PG17 can push md5(text) through RLS, unlike hashtext(text). Always
-- recheck the actual text: equality of the index keys never links rows.
CREATE INDEX chat_notice_match ON app.message(wid,bot_id,md5(content)) WHERE role IN ('user','peer');
CREATE INDEX chat_hidden_source ON app.message(wid,bot_id,conversation_id)
    WHERE deleted_ms IS NOT NULL OR content IN ('[已遗忘]','[已替换]');
CREATE INDEX chat_private_input ON app.conversation_inputs(wid,conversation_id) WHERE discarded_reason='privacy';
