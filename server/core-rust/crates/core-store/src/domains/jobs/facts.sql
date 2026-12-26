WITH facts AS (
 SELECT j.*,t.id task_id,t.status task_status,t.ended_at round_end,t.created_at started,
   r.id report_id,r.task_id reported_task,r.state,r.summary,r.question,r.waiting_for,r.automatic,r.message_id,r.created_at reported,r.detail,
   d.status todo_status,d.version todo_version,d.task_id todo_task,
   a.archived_at,a.restored_at,a.batch_id,a.source archive_source,coalesce(a.version,0) version,
   EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=j.wid AND f.task_id=t.id) hidden,
   s.merged_at split_merged,s.stopped_at split_stopped,
   greatest(j.created_at,j.progress_at,t.created_at,t.ended_at,r.created_at,j.stopped_at) activity
 FROM app.agent_jobs j JOIN app.bots b ON b.wid=j.wid AND b.id=j.bot_id
 LEFT JOIN LATERAL (SELECT * FROM app.tasks k WHERE k.wid=j.wid AND k.conversation_id=j.conversation_id
    ORDER BY k.created_at DESC,k.legacy_seq DESC LIMIT 1) t ON true
 LEFT JOIN LATERAL (SELECT * FROM app.agent_job_reports u WHERE u.wid=j.wid AND u.job_id=j.id
    AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=u.wid AND f.task_id=u.task_id)
    ORDER BY u.created_at DESC,u.legacy_seq DESC LIMIT 1) r ON true
 LEFT JOIN app.todos d ON d.wid=j.wid AND d.id=j.todo_id AND d.deleted_at IS NULL
 LEFT JOIN app.job_splits s ON s.wid=j.wid AND s.id=j.split_id
 LEFT JOIN app.job_archive_state a ON a.wid=j.wid AND a.job_id=j.id AND a.task_id=t.id AND t.ended_at IS NOT NULL
 WHERE j.wid=$1 AND b.status<>'deleted' AND b.owner_user_id='local-owner'
   /*scope*/
), stages AS (
 SELECT f.*,CASE
  WHEN stopped_at IS NOT NULL OR task_status='cancelled' THEN 'stopped'
  WHEN task_id IS NOT NULL AND round_end IS NULL THEN CASE
    WHEN EXISTS(SELECT FROM app.tool_calls c JOIN app.approvals p ON (p.wid,p.tool_call_id)=(c.wid,c.id)
      WHERE c.wid=f.wid AND c.task_id=f.task_id AND p.status='pending') THEN 'approval'
    WHEN task_status IN ('paused','needs_reconciliation') THEN 'blocked'
    WHEN task_status='queued' THEN 'queued' ELSE 'running' END
  WHEN report_id IS NULL OR reported_task IS DISTINCT FROM task_id THEN 'done'
  WHEN state IN ('ready','dropped') AND todo_status='review' AND todo_task=task_id THEN 'review'
  WHEN state='ready' THEN 'done' ELSE state END stage
 FROM facts f
), jobs AS (
 SELECT s.*, (stage IN ('done','dropped','stopped') OR archived_at IS NOT NULL OR
    (stage IN ('failed','blocked') AND restored_at IS NULL AND
    coalesce(coalesce(split_merged,split_stopped)>=round_end,false))) history FROM stages s
)
