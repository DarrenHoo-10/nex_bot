WITH active AS (
  SELECT b.id,i.read_seq,coalesce(a.mode,'full') AS setting,coalesce(a.version,0) AS version
  FROM app.bots b JOIN app.inbox i ON i.bot_id=b.id
  LEFT JOIN app.agent_approval_settings a ON a.bot_id=b.id
  WHERE b.owner_user_id=$1 AND b.status='active' AND b.workspace_id='personal'
), unread AS (
  SELECT m.bot_id,count(*) AS n,count(p.conversation_id) AS topics
  FROM active a JOIN app.chat_inbox m ON m.bot_id=a.id
  LEFT JOIN app.agent_topics p ON p.conversation_id=m.conversation_id
  WHERE m.seq>coalesce(p.read_seq,a.read_seq) AND m.role<>'user'
    AND NOT (m.source_key LIKE ANY(ARRAY['stock-history:%','cli-dispatch:%','cli-dispatch-start:%','cli-dispatch-approval:%','cli-approval:%']))
    AND NOT EXISTS(SELECT FROM app.chat_external e WHERE e.conversation_id=m.conversation_id)
  GROUP BY m.bot_id
), topics AS (
  SELECT p.bot_id,count(*) AS n FROM app.agent_topics p
  JOIN app.conversations c ON c.id=p.conversation_id WHERE c.status<>'deleted' GROUP BY p.bot_id
)
SELECT a.id,jsonb_build_object('read_seq',a.read_seq,'unread_count',coalesce(u.n,0),
  'topic_count',coalesce(t.n,0),'topic_unread_count',coalesce(u.topics,0),
  'approval_setting',a.setting,'approval_setting_version',a.version,
  'last_message',CASE WHEN $2 THEN left(l.content,180) ELSE l.content END,
  'last_message_kind',l.kind,'last_message_at',l.created_at,
  'last_message_is_knowledge_reminder',CASE WHEN l.role='system' AND l.source_key LIKE 'knowledge-reminder:%'
     AND l.task_id IS NULL AND l.conversation_id IS NULL THEN 1 ELSE 0 END),to_jsonb(alert)
FROM active a LEFT JOIN unread u ON u.bot_id=a.id LEFT JOIN topics t ON t.bot_id=a.id
LEFT JOIN LATERAL (
  SELECT m.* FROM app.chat_inbox m WHERE m.bot_id=a.id
    AND NOT EXISTS(SELECT FROM app.chat_external e WHERE e.conversation_id=m.conversation_id)
  ORDER BY m.seq DESC LIMIT 1
) l ON true
LEFT JOIN LATERAL (
  SELECT m.content,m.seq,m.source_key,m.kind,j.title,r.state,r.summary,r.question,
    o.name AS routine,k.status AS task_status
  FROM app.chat_inbox m
  LEFT JOIN app.agent_topics p ON p.conversation_id=m.conversation_id
  LEFT JOIN app.agent_job_reports r ON m.source_key LIKE 'job-report:%' AND r.id=substr(m.source_key,12)
  LEFT JOIN app.agent_jobs j ON j.id=r.job_id
  LEFT JOIN app.routine_occurrences o ON o.task_id=m.task_id
  LEFT JOIN app.tasks k ON k.id=m.task_id
  WHERE m.bot_id=a.id AND u.n>0 AND m.seq>coalesce(p.read_seq,a.read_seq)
    AND m.content<>'[已遗忘]' AND trim(m.content)<>''
    AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=m.task_id)
    AND NOT EXISTS(SELECT FROM app.chat_external e WHERE e.conversation_id=m.conversation_id)
    AND (((m.source_key LIKE 'knowledge-reminder:%' OR m.source_key LIKE 'memory-health:%')
          AND m.role='system' AND m.task_id IS NULL AND m.conversation_id IS NULL)
      OR (m.source_key LIKE 'answer:%' AND m.role='assistant')
      OR ((m.source_key LIKE 'job-report:%' OR (m.source_key LIKE 'routine-report:%' AND k.status IS DISTINCT FROM 'cancelled'))
          AND (m.role='assistant' OR (m.role='system' AND m.kind='error'))))
  ORDER BY m.seq DESC LIMIT 1
) alert ON true
