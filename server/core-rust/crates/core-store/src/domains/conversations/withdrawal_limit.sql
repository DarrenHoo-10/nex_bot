-- Bound fan-out before erasing a turn. Partial cleanup could leave a live
-- summary or an executable command after the withdrawal has been acknowledged.
-- UNION ALL permits early exit without deduplicating or counting whole tables.
SELECT EXISTS (
    SELECT 1 FROM (
        SELECT 1 FROM app.session_event WHERE conversation_id=ANY($2)
        UNION ALL SELECT 1 FROM app.session_checkpoint WHERE conversation_id=ANY($2)
        UNION ALL SELECT 1 FROM app.conversation_inputs WHERE task_id=ANY($1)
        UNION ALL SELECT 1 FROM app.agent_topic_inputs WHERE message_id=ANY($3) OR task_id=ANY($1)
        UNION ALL SELECT 1 FROM app.transcript WHERE task_id=ANY($1)
        UNION ALL SELECT 1 FROM app.tool_calls WHERE task_id=ANY($1)
        UNION ALL SELECT 1 FROM app.a2a_messages WHERE parent_task_id=ANY($1) OR child_task_id=ANY($1)
        UNION ALL SELECT 1 FROM app.conversation_note_items WHERE task_id=ANY($1)
        UNION ALL SELECT 1 FROM app.conversation_note_item_history WHERE task_id=ANY($1) OR edited_by_task_id=ANY($1)
    ) AS related OFFSET 4096 LIMIT 1
)
