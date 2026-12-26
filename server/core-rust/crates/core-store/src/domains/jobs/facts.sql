SELECT to_jsonb(q)-'wid' FROM (
 SELECT j.*,t.id task_id,t.status task_status,t.ended_at round_end,t.created_at started,
   r.id report_id,r.task_id reported_task,r.state,r.summary,r.question,r.waiting_for,r.automatic,r.message_id,r.created_at reported,r.detail,
   d.status todo_status,d.version todo_version,d.task_id todo_task,
   a.archived_at,a.restored_at,a.batch_id,a.source archive_source,coalesce(a.version,0) version,
   EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=j.wid AND f.task_id=r.task_id) hidden,
   s.merged_at split_merged,s.stopped_at split_stopped,
   greatest(j.created_at,j.progress_at,t.created_at,t.ended_at,r.created_at,j.stopped_at) activity
 FROM app.agent_jobs j JOIN app.bots b ON b.wid=j.wid AND b.id=j.bot_id
 LEFT JOIN LATERAL (SELECT * FROM app.tasks k WHERE k.wid=j.wid AND k.conversation_id=j.conversation_id
    ORDER BY k.created_at DESC,(to_jsonb(k)->>'legacy_seq')::bigint DESC,k.id DESC LIMIT 1) t ON true
 LEFT JOIN LATERAL (SELECT * FROM app.agent_job_reports u WHERE u.wid=j.wid AND u.job_id=j.id
    ORDER BY u.created_at DESC,u.legacy_seq DESC,u.id DESC LIMIT 1) r ON true
 LEFT JOIN app.todos d ON d.wid=j.wid AND d.id=j.todo_id AND d.deleted_at IS NULL
 LEFT JOIN app.job_splits s ON s.wid=j.wid AND s.id=j.split_id
 LEFT JOIN app.job_archive_state a ON a.wid=j.wid AND a.job_id=j.id AND a.task_id=t.id AND t.ended_at IS NOT NULL
 WHERE j.wid=$1 AND b.status<>'deleted' AND b.owner_user_id='local-owner'
   AND ($2::text IS NULL OR j.bot_id=$2) AND ($3::text IS NULL OR j.id=$3) AND ($4::text IS NULL OR j.split_id=$4)
) q ORDER BY q.created_at DESC,q.legacy_seq DESC,q.id DESC
