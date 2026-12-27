-- Resolve only this conversation's evidence. Union IDs before loading
-- content: an input can also have a task and a direct conversation link.
-- Keep the probes correlated even before ANALYZE has seen the imported rows.
WITH inputs AS MATERIALIZED (
    SELECT id,bot_id,'agent-input:'||bot_id||':'||client_message_id AS source
    FROM app.conversation_inputs WHERE conversation_id=$1
), candidates AS (
    SELECT id FROM app.message WHERE conversation_id=$1
    UNION
    -- An old legacy:<transcript-id> message can predate the main binding.
    SELECT linked.id FROM app.transcript t CROSS JOIN LATERAL (
        SELECT id FROM app.message WHERE source_key IN (t.source_key,'legacy:'||t.id)
          AND conversation_id IS NULL AND task_id IS NULL
        UNION ALL
        SELECT id FROM app.message WHERE t.source_key LIKE 'message:%' AND id=substr(t.source_key,9)
          AND conversation_id IS NULL AND task_id IS NULL
    ) linked WHERE t.conversation_id=$1
    UNION
    SELECT m.id FROM app.tasks t CROSS JOIN LATERAL (
       SELECT id FROM app.message WHERE task_id=t.id AND conversation_id IS NULL OFFSET 0
    ) m WHERE t.conversation_id=$1
    UNION
    SELECT m.id FROM inputs i CROSS JOIN LATERAL (
       SELECT id FROM app.message WHERE source_key=i.source AND bot_id=i.bot_id AND conversation_id IS NULL OFFSET 0
    ) m
    UNION
    SELECT m.id FROM app.assistant_conversations a CROSS JOIN LATERAL (
       SELECT id FROM app.message WHERE bot_id=a.bot_id AND conversation_id IS NULL AND task_id IS NULL OFFSET 0
    ) m WHERE a.conversation_id=$1
)
SELECT m.id,m.task_id,m.deleted_ms IS NOT NULL,
       m.content IN ('[已遗忘]','[已替换]') OR f.task_id IS NOT NULL,
       i.id,CASE WHEN m.role IN ('user','peer') THEN m.content END
FROM candidates k CROSS JOIN LATERAL (
    SELECT id,task_id,bot_id,role,content,source_key,deleted_ms FROM app.message WHERE id=k.id LIMIT 1
) m
JOIN app.conversations c ON c.id=$1 AND c.bot_id=m.bot_id
LEFT JOIN inputs i ON i.source=m.source_key AND i.bot_id=m.bot_id
LEFT JOIN app.memory_forgotten_tasks f ON f.task_id=m.task_id
