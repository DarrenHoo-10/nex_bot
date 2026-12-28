-- Late domain tables are present by this point. Keep cleanup probes
-- selective even when this workspace owns all the rows in the database.
CREATE INDEX bot_cleanup_attachments ON app.chat_attachments(wid,bot_id) WHERE bot_id IS NOT NULL;
CREATE INDEX bot_cleanup_upload ON app.archive_upload(wid,bot_id);
CREATE INDEX bot_cleanup_splits ON app.job_splits(wid,bot_id);
CREATE INDEX bot_cleanup_journal ON app.agent_journal(wid,bot_id);
CREATE INDEX bot_cleanup_monitors ON app.personal_connector_monitors(wid,bot_id) WHERE enabled=1;
CREATE INDEX bot_cleanup_wakes ON app.vault_wakeups(wid,target_kind,target_id) WHERE status='pending';
CREATE INDEX bot_cleanup_waits ON app.group_dispatch_waits(wid,bot_id);
CREATE INDEX bot_preview_boot ON app.bot_previews(wid,owner_boot,id);

-- Cleanup now checks that retained task and tool anchors are scrubbed.
CREATE INDEX bot_cleanup_message_page ON app.message(wid,bot_id,seq)
 WHERE deleted_ms IS NULL OR content<>'[已遗忘]';
CREATE INDEX bot_cleanup_task_content ON app.tasks(wid,bot_id)
 WHERE ended_at IS NULL OR objective NOT IN ('','[已遗忘]') OR result_summary IS NOT NULL;
CREATE INDEX bot_cleanup_inputs ON app.conversation_inputs(wid,bot_id) WHERE status<>'discarded' OR content_json<>'{}';
CREATE INDEX bot_cleanup_note_items ON app.conversation_note_items(wid,bot_id);
CREATE INDEX bot_cleanup_note_history ON app.conversation_note_item_history(wid,bot_id);
CREATE INDEX bot_cleanup_checkpoints ON app.context_checkpoints(wid,bot_id);
CREATE INDEX bot_cleanup_handovers ON app.conversation_handovers(wid,bot_id);
CREATE INDEX bot_cleanup_tool_content ON app.tool_calls(wid,bot_id)
 WHERE arguments_json<>'{}' OR canonical_envelope<>'{}' OR authorization_snapshot_json IS NOT NULL
    OR result_artifact_id IS NOT NULL OR (result_json IS NOT NULL AND result_json<>'null');
CREATE INDEX bot_cleanup_stream ON app.chat_dispatch(wid,task_id) WHERE stream_text<>'';
CREATE INDEX bot_cleanup_session_content ON app.session_event(wid,conversation_id)
 WHERE kind NOT IN ('session_start','branch','redaction');
