-- Request only explicit history IDs, notice bodies and input/task links.
-- Also collect tombstones absent from the projection: even one can make
-- an otherwise unowned entry unsafe. Never sort the whole conversation.
WITH scope AS MATERIALIZED (
    SELECT c.bot_id,EXISTS(SELECT FROM app.assistant_conversations a
        WHERE a.wid=c.wid AND a.bot_id=c.bot_id AND a.conversation_id=c.id) AS main
    FROM app.conversations c WHERE c.id=$1
), inputs AS MATERIALIZED (
    SELECT id,task_id,'agent-input:'||bot_id||':'||client_message_id AS source
    FROM app.conversation_inputs WHERE conversation_id=$1 AND id=ANY($4)
), candidates AS MATERIALIZED (
    SELECT unnest($2::text[]) AS id
    UNION
    SELECT m.id FROM scope s CROSS JOIN unnest($3::text[]) notice(body)
    CROSS JOIN LATERAL (
        SELECT id FROM app.message WHERE wid=app.current_wid() AND bot_id=s.bot_id
          AND role IN ('user','peer') AND md5(content)=md5(notice.body)
          AND content=notice.body OFFSET 0
    ) m
    UNION
    SELECT m.id FROM inputs i CROSS JOIN LATERAL (
        SELECT id FROM app.message WHERE task_id=i.task_id
        UNION ALL SELECT id FROM app.message WHERE source_key=i.source
    ) m
    UNION
    SELECT m.id FROM scope s CROSS JOIN LATERAL (
        SELECT id FROM app.message WHERE bot_id=s.bot_id
          AND (conversation_id=$1 OR conversation_id IS NULL)
          AND (deleted_ms IS NOT NULL OR content IN ('[已遗忘]','[已替换]')) OFFSET 0
    ) m
)
SELECT m.id,m.task_id,m.deleted_ms IS NOT NULL,
       m.content IN ('[已遗忘]','[已替换]') OR f.task_id IS NOT NULL,
       CASE WHEN i.conversation_id=$1 THEN i.id END,CASE WHEN m.role IN ('user','peer') THEN m.content END
FROM candidates k CROSS JOIN scope s CROSS JOIN LATERAL (
    SELECT id,task_id,bot_id,role,content,source_key,deleted_ms,conversation_id
      FROM app.message WHERE id=k.id AND bot_id=s.bot_id LIMIT 1
) m
CROSS JOIN LATERAL (
    SELECT CASE WHEN starts_with(m.source_key,'agent-input:'||m.bot_id||':')
        THEN substr(m.source_key,length('agent-input:'||m.bot_id||':')+1) END AS client OFFSET 0
) link
LEFT JOIN LATERAL (
    SELECT id,conversation_id FROM app.conversation_inputs
     WHERE wid=app.current_wid() AND bot_id=m.bot_id AND client_message_id=link.client
     ORDER BY (conversation_id=$1) DESC,id LIMIT 1
) i ON true
LEFT JOIN app.memory_forgotten_tasks f ON f.task_id=m.task_id
WHERE m.conversation_id=$1 OR (m.conversation_id IS NULL AND (
    i.conversation_id=$1 OR EXISTS(SELECT FROM app.tasks WHERE id=m.task_id AND conversation_id=$1)
    OR (m.task_id IS NULL AND i.id IS NULL AND (
        s.main OR EXISTS(SELECT FROM app.transcript t WHERE t.conversation_id=$1
          AND t.source_key IN (m.source_key,'message:'||m.id))
        OR (m.source_key LIKE 'legacy:%' AND EXISTS(SELECT FROM app.transcript t
          WHERE t.conversation_id=$1 AND t.id=substr(m.source_key,8)))
    ))
))
