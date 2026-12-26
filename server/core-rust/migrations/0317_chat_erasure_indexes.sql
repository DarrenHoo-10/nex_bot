CREATE INDEX chat_deleted_conversations ON app.conversations(wid,id) WHERE status='deleted';
CREATE INDEX chat_note_history_item ON app.conversation_note_item_history(wid,conversation_id,item_id);
