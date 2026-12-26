SELECT c.id,cp.branch_head,cp.branch_id,cp.through,cp.privacy_epoch
FROM app.session_event e JOIN app.conversations c ON c.id=e.conversation_id
JOIN LATERAL (SELECT * FROM app.session_checkpoint WHERE conversation_id=c.id
  ORDER BY through DESC LIMIT 1) cp ON true
WHERE e.event_id=$1 AND c.bot_id=$2 AND c.status<>'deleted'
  AND e.kind NOT IN ('redaction','session_start','branch')
  AND NOT EXISTS (SELECT FROM app.group_conversations g WHERE g.conversation_id=c.id)
  AND NOT EXISTS (WITH RECURSIVE lineage(id) AS (
      SELECT id FROM app.tasks WHERE conversation_id=c.id
      UNION SELECT parent.id FROM lineage l
        JOIN app.tasks t ON t.id=l.id
        LEFT JOIN app.a2a_messages a ON a.child_task_id=t.id
        LEFT JOIN app.agent_jobs j ON j.conversation_id=t.conversation_id
        CROSS JOIN LATERAL (VALUES(a.parent_task_id),(j.origin_task_id)) parent(id)
        WHERE parent.id IS NOT NULL)
      SELECT 1 FROM lineage l JOIN app.group_task_origins g ON g.task_id=l.id AND g.execution=1
  UNION ALL
  SELECT 1 FROM lineage l JOIN app.group_deliveries d ON d.task_id=l.id)
ORDER BY c.legacy_seq LIMIT 1
