CREATE INDEX chat_legacy_message_task ON app.message(wid,task_id) WHERE conversation_id IS NULL;
CREATE INDEX chat_legacy_bot ON app.message(wid,bot_id) WHERE conversation_id IS NULL AND task_id IS NULL;
-- Probe the fixed-size key, then compare the full text. Notices can be
-- considerably larger than the maximum btree entry.
CREATE INDEX chat_notice_match ON app.message(wid,bot_id,hashtext(content)) WHERE role IN ('user','peer');
CREATE INDEX chat_hidden_source ON app.message(wid,bot_id,conversation_id)
    WHERE deleted_ms IS NOT NULL OR content IN ('[已遗忘]','[已替换]');
CREATE INDEX chat_private_input ON app.conversation_inputs(wid,conversation_id) WHERE discarded_reason='privacy';
