-- D07 withdrawal lookups start with a source or a task, across conversations.
CREATE INDEX chat_source_ref ON app.session_event(wid,source_ref) WHERE source_ref IS NOT NULL;
CREATE INDEX chat_note_history_task ON app.conversation_note_item_history(wid,task_id);
CREATE INDEX chat_note_history_editor ON app.conversation_note_item_history(wid,edited_by_task_id);
CREATE INDEX chat_live_topic ON app.message(wid,bot_id,conversation_id,seq)
    WHERE deleted_ms IS NULL AND content<>'[已遗忘]';
