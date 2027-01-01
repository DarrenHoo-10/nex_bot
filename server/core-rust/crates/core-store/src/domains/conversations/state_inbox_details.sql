-- Recheck visibility and read text and report fields on the caller's snapshot.
-- The cached index contains no message content or notification body.
SELECT p.bot_id,jsonb_build_object(
    'last_message',CASE WHEN $4 THEN left(l.content,180) ELSE l.content END,
    'last_message_kind',l.kind,'last_message_at',l.created_at,
    'last_message_is_knowledge_reminder',CASE WHEN l.role='system' AND l.source_key LIKE 'knowledge-reminder:%'
      AND l.task_id IS NULL AND l.conversation_id IS NULL THEN 1 ELSE 0 END),
    CASE WHEN m.id IS NOT NULL THEN jsonb_build_object(
      'content',m.content,'seq',m.seq,'source_key',m.source_key,'kind',m.kind,
      'title',j.title,'state',r.state,'summary',r.summary,'question',r.question,
      'routine',o.name,'task_status',k.status,
      'task_created_at',k.created_at,'task_ended_at',k.ended_at,'msg_created_at',m.created_at) END
FROM unnest($1::text[],$2::text[],$3::text[]) AS p(bot_id,last_id,alert_id)
LEFT JOIN app.chat_inbox l ON l.id=p.last_id AND l.bot_id=p.bot_id
LEFT JOIN app.chat_inbox m ON m.id=p.alert_id AND m.bot_id=p.bot_id
LEFT JOIN app.agent_job_reports r ON m.source_key LIKE 'job-report:%' AND r.id=substr(m.source_key,12)
LEFT JOIN app.agent_jobs j ON j.id=r.job_id
LEFT JOIN app.routine_occurrences o ON o.task_id=m.task_id
LEFT JOIN app.tasks k ON k.id=m.task_id
