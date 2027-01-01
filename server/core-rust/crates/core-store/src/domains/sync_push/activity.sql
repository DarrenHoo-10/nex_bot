-- Candidate rows for live activity. Only the final masked view may leave W.
WITH active AS (
    SELECT id,name FROM app.bots WHERE owner_user_id='local-owner' AND workspace_id='personal' AND status='active'
), approvals AS (
    SELECT 'approval' AS kind,a.id,c.bot_id,b.name,coalesce(j.title,o.name) AS title,
           c.tool_name AS state,NULL::text AS content,a.created_at AS since,j.id AS job,
           a.argument_hash,c.arguments_json,c.authorization_snapshot_json,d.name AS device_name
    FROM app.approvals a JOIN app.tool_calls c ON c.id=a.tool_call_id
    JOIN app.tasks t ON t.id=c.task_id JOIN active b ON b.id=c.bot_id
    LEFT JOIN app.agent_jobs j ON j.conversation_id=c.conversation_id AND j.stopped_at IS NULL
    LEFT JOIN app.routine_occurrences o ON o.task_id=t.id
    LEFT JOIN app.devices d ON c.tool_name LIKE 'device.%' AND d.status<>'revoked'
      AND d.id=CASE
        WHEN pg_input_is_valid(c.arguments_json, 'jsonb')
             AND jsonb_typeof(c.arguments_json::jsonb)='object'
             AND NULLIF(btrim(c.arguments_json::jsonb->>'deviceId'),'') IS NOT NULL
        THEN btrim(c.arguments_json::jsonb->>'deviceId')
        ELSE NULL
      END
    WHERE a.status='pending' AND a.expires_at>$1 AND t.ended_at IS NULL
      AND NOT EXISTS(SELECT FROM app.chat_external WHERE conversation_id=t.conversation_id)
      AND NOT EXISTS(SELECT FROM app.group_task_origins WHERE task_id=t.id AND execution=1)
      AND NOT EXISTS(SELECT FROM app.approval_reviews WHERE source='NexBot' AND request_id=a.id AND deadline>$1)
), jobs AS (
    SELECT 'job',j.id,j.bot_id,b.name,j.title,t.status,NULL::text,
       CASE WHEN t.status IN ('paused','needs_reconciliation') THEN greatest(t.created_at,j.progress_at,j.created_at) ELSE t.created_at END,j.id AS job,
       NULL::text,NULL::text,NULL::text,NULL::text
    FROM app.agent_jobs j JOIN active b ON b.id=j.bot_id
    JOIN LATERAL (SELECT id,created_at,ended_at,status FROM app.tasks
       WHERE conversation_id=j.conversation_id ORDER BY created_at DESC,legacy_seq DESC LIMIT 1) t ON true
    WHERE j.stopped_at IS NULL AND t.ended_at IS NULL AND t.status<>'cancelled'
      AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=t.id)
      AND NOT EXISTS(SELECT FROM app.chat_external WHERE conversation_id=j.conversation_id)
      AND NOT EXISTS(SELECT FROM approvals WHERE job=j.id)
), unread AS (
    SELECT m.id,m.bot_id,m.task_id,m.kind,m.source_key,m.content,m.created_at,m.rowid,b.name
    FROM app.chat_visible m JOIN active b ON b.id=m.bot_id JOIN app.inbox i ON i.bot_id=m.bot_id
    LEFT JOIN app.agent_topics p ON p.conversation_id=m.conversation_id
    WHERE m.seq>coalesce(p.read_seq,i.read_seq) AND m.created_at>=$1-86400000
      AND m.content<>'[已遗忘]'
      AND NOT EXISTS(SELECT FROM app.chat_external WHERE conversation_id=m.conversation_id)
      AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=m.task_id)
      AND (m.source_key LIKE 'job-report:%' OR (m.source_key LIKE 'routine-report:%'
          AND (m.role='assistant' OR (m.role='system' AND m.kind='error'))))
), routines AS (
    SELECT DISTINCT ON (o.routine_id,CASE WHEN o.routine_id IS NULL THEN m.id END)
       'report',m.id,m.bot_id,m.name,o.name AS title,
       CASE WHEN m.kind='error' OR t.status='failed' THEN 'error' ELSE 'ready' END,m.content,m.created_at,NULL::text,
       NULL::text,NULL::text,NULL::text,NULL::text
    FROM unread m LEFT JOIN app.tasks t ON t.id=m.task_id
    LEFT JOIN app.routine_occurrences o ON o.task_id=m.task_id
    WHERE m.source_key LIKE 'routine-report:%' AND t.status IS DISTINCT FROM 'cancelled'
      AND (m.kind='error' OR t.status='failed' OR m.created_at>=$1-43200000)
    ORDER BY o.routine_id,CASE WHEN o.routine_id IS NULL THEN m.id END,m.created_at DESC,m.rowid DESC
), cards AS (
    SELECT * FROM approvals
    UNION ALL SELECT * FROM jobs WHERE status<>'awaiting_approval'
    UNION ALL SELECT * FROM routines
    UNION ALL SELECT 'report',m.id,j.bot_id,b.name,j.title,r.state,
        CASE WHEN r.state='question' THEN coalesce(nullif(r.question,''),r.summary) ELSE r.summary END,
        m.created_at,j.id,NULL::text,NULL::text,NULL::text,NULL::text
    FROM app.agent_jobs j JOIN active b ON b.id=j.bot_id
    JOIN LATERAL (SELECT * FROM app.agent_job_reports WHERE job_id=j.id
                  ORDER BY created_at DESC,legacy_seq DESC LIMIT 1) r ON true
    JOIN unread m ON m.id=r.message_id
    LEFT JOIN app.job_archive_state a ON a.job_id=j.id AND a.task_id=r.task_id
    WHERE j.stopped_at IS NULL AND a.archived_at IS NULL
      AND NOT EXISTS(SELECT FROM app.chat_external WHERE conversation_id=j.conversation_id)
      AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=r.task_id)
      AND NOT EXISTS(SELECT FROM approvals WHERE job=j.id)
      AND NOT EXISTS(SELECT FROM jobs WHERE job=j.id)
      AND (r.state IN ('question','blocked','failed') OR
           (m.created_at>=$1-43200000 AND (r.state='ready' OR (r.state='dropped' AND j.todo_id IS NOT NULL))))
)
SELECT to_jsonb(c)-'job' FROM cards c
