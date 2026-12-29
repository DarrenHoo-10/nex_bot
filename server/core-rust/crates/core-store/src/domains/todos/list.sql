SELECT json_build_object(
  'id', t.id, 'title', t.title, 'description', t.description,
  'owner', coalesce(nullif(t.bot_id,''),'me'),
  'date', CASE WHEN t.undated THEN '' ELSE coalesce(nullif(t.due_date,''),$3::text) END,
  'priority', t.priority, 'status', t.status, 'version', t.version,
  'steps', t.steps_json::json, 'taskId', nullif(t.task_id,''), 'taskStatus', k.status,
  'result', CASE WHEN f.task_id IS NULL THEN k.result_summary END,
  'createdAt', t.created_at, 'updatedAt', t.updated_at,
  'log', ARRAY(SELECT e.label FROM app.todo_events e
               WHERE e.wid=t.wid AND e.todo_id=t.id ORDER BY e.id DESC LIMIT 50),
  'attachments', coalesce((
    SELECT json_agg(json_build_object(
      'id',a.id, 'name',a.name, 'mime',a.mime, 'size',a.size,
      'url','/api/attachments/'||a.id,
      'previewUrl','/api/attachments/'||a.id||'?preview=1'||
        CASE WHEN a.mime LIKE 'image/%' THEN '&compact=1' ELSE '' END
    ) ORDER BY ta.sort_order,ta.created_at,ta.attachment_id)
    FROM app.todo_attachments ta JOIN app.chat_attachments a
      ON a.wid=ta.wid AND a.id=ta.attachment_id
    WHERE ta.wid=t.wid AND ta.todo_id=t.id
  ),'[]'::json)
)::text
FROM app.todos t
LEFT JOIN app.tasks k ON k.wid=t.wid AND k.id=t.task_id
LEFT JOIN app.memory_forgotten_tasks f ON f.wid=t.wid AND f.task_id=t.task_id
WHERE t.wid=$1 AND t.workspace_id='personal' AND t.owner_user_id=$2 AND t.deleted_at IS NULL AND ($4::text IS NULL OR t.id=$4)
ORDER BY t.created_at DESC,t.id
