-- Directed edges only. Reading a document never implies forgetting the task
-- which wrote it. Explicit document removal deliberately skips all readers.
WITH RECURSIVE
bot_tasks AS (SELECT * FROM app.tasks WHERE owner_user_id=$1),
messages AS MATERIALIZED (SELECT id,bot_id,task_id,source_key FROM app.message WHERE owner_id=$1),
docs AS (SELECT * FROM app.memory_documents WHERE workspace_id='personal' AND owner_user_id=$1),
target AS (SELECT lower(normalize($3,NFKC)) AS q),
hits AS MATERIALIZED (SELECT unnest($5::text[]) id),
kept AS MATERIALIZED (
 SELECT j.kept_bot_id,m.id FROM app.agent_jobs j
 CROSS JOIN LATERAL (VALUES ('job-kept:'||j.kept_bot_id),('job-kept-page:'||j.kept_bot_id)) source(k)
 JOIN messages m ON m.source_key=source.k WHERE j.kept_bot_id IS NOT NULL
),
matched AS (
 SELECT m.wid,m.id,m.kind FROM app.assistant_memories m,target WHERE m.wid=app.current_wid() AND m.bot_id=$2 AND $4::text IS NULL
 AND (strpos(lower(normalize(title,NFKC)),q)>0 OR strpos(lower(normalize(content,NFKC)),q)>0)
), seeds(kind,k) AS (
 -- Document text and version histories are matched in bounded pages on the
 -- same snapshot by memory_preview and supplied in $6 when $4 IS NULL.
 SELECT 'doc',d.id FROM docs d JOIN app.memory_content c ON c.wid=d.wid AND c.document_id=d.id
 WHERE d.id=$4 OR ($4 IS NULL AND d.id=ANY($6::text[]))
 -- Hits were selected under this same owner/bot snapshot. Only
 -- their outgoing edges participate in recursion. Keep their IDs in
 -- the caller until the final merge, even for a taskless message.
 UNION SELECT 'bot',$2 WHERE cardinality($5)>0
 UNION SELECT 'task',m.task_id FROM messages m WHERE m.id IN (SELECT id FROM hits)
 UNION SELECT 'task',u.task_id FROM app.assistant_memory_uses u
   WHERE u.wid=app.current_wid() AND u.message_id NOT LIKE 'episode:%' AND u.message_id IN (SELECT id FROM hits)
 UNION SELECT 'episode','episode:'||id FROM app.conversation_episodes,target WHERE $4 IS NULL AND bot_id=$2
    AND strpos(lower(normalize(concat_ws(E'\n',title,summary,open_items),NFKC)),q)>0
 UNION SELECT 'topic',id FROM matched WHERE kind='topic'
 UNION SELECT CASE WHEN r.ref_id LIKE 'episode:%' THEN 'episode' ELSE 'msg' END,r.ref_id
   FROM matched m JOIN app.assistant_memory_refs r ON (r.wid,r.memory_id)=(m.wid,m.id)
   WHERE m.kind<>'topic' AND r.history_version IS NULL
 UNION SELECT 'note',n.id FROM app.workspace_memories n,target
   WHERE $4 IS NULL AND n.owner_user_id=$1 AND n.workspace_id='personal' AND (n.scope<>'bot' OR n.bot_id=$2)
   AND (strpos(lower(normalize(concat_ws(E'\n',n.title,n.content,n.tags_json),NFKC)),q)>0 OR
   EXISTS(SELECT FROM app.workspace_memory_versions v WHERE v.memory_id=n.id
   AND strpos(lower(normalize(concat_ws(E'\n',v.title,v.content,v.tags_json),NFKC)),q)>0))
), seed_rows AS MATERIALIZED (
 SELECT kind,k FROM seeds WHERE k IS NOT NULL
), named AS MATERIALIZED (
 SELECT id,bot_id,task_id FROM messages
 WHERE id IN (SELECT k FROM seed_rows WHERE kind='msg' UNION ALL SELECT id FROM kept)
), small_links(src,a,dst,b) AS (
 SELECT 'msg',id,'task',task_id FROM named WHERE bot_id=$2
 UNION ALL SELECT 'msg',id,'bot',bot_id FROM named
 UNION ALL SELECT 'episode','episode:'||id,'bot',bot_id FROM app.conversation_episodes
 -- Collapse task -> message -> bot / consumer. The only other
 -- outbound edge returns to the same task. Expand the terminal
 -- message IDs once, after the fixed point, not at every hop.
 UNION ALL SELECT DISTINCT 'task',task_id,'bot',bot_id FROM messages WHERE task_id IS NOT NULL
 UNION ALL SELECT 'task',id,'bot',bot_id FROM bot_tasks
 UNION ALL SELECT 'bot',bot_id,'task',id FROM bot_tasks WHERE ended_at IS NULL
 UNION ALL SELECT 'task',t.task_id,'doc',r.memory_document_id FROM app.memory_write_receipts r JOIN app.tool_calls t ON t.id=r.tool_call_id
 UNION ALL SELECT 'task',o.task_id,'task',c.task_id FROM app.routine_origins o JOIN app.routine_occurrences c USING(routine_id)
 UNION ALL SELECT 'task',o.task_id,'task',a.task_id FROM app.routine_origins o JOIN app.routine_occurrences c USING(routine_id)
   JOIN app.routine_occurrence_attempts a ON a.occurrence_id=c.id
 UNION ALL SELECT 'task',x,'task',y FROM app.a2a_messages a
   CROSS JOIN LATERAL unnest(ARRAY[parent_task_id,child_task_id,root_task_id]) x
   CROSS JOIN LATERAL unnest(ARRAY[parent_task_id,child_task_id,root_task_id]) y
 UNION ALL SELECT 'task',origin_task_id,'job',id FROM app.agent_jobs
 UNION ALL SELECT 'task',t.id,'job',j.id FROM app.agent_jobs j JOIN bot_tasks t USING(conversation_id)
 UNION ALL SELECT 'job',j.id,'task',t.id FROM app.agent_jobs j JOIN bot_tasks t USING(conversation_id)
 UNION ALL SELECT 'job',id,'kept',kept_bot_id FROM app.agent_jobs
 UNION ALL SELECT 'task',m.task_id,'kept',j.kept_bot_id FROM app.agent_jobs j JOIN messages m ON m.source_key='job-keep:'||j.kept_bot_id
 UNION ALL SELECT 'kept',kept_bot_id,'bot',kept_bot_id FROM app.agent_jobs
 UNION ALL SELECT 'kept',kept_bot_id,'msg',id FROM kept
), small_adj AS MATERIALIZED (
 SELECT coalesce(jsonb_object_agg(node,outs),'{}'::jsonb) AS adj
 FROM (
   SELECT src||':'||a AS node,jsonb_agg(jsonb_build_array(dst,b)) AS outs
   FROM (
     SELECT DISTINCT src,a,dst,b
     FROM small_links
     WHERE a IS NOT NULL AND b IS NOT NULL AND EXISTS(SELECT 1 FROM seed_rows)
   ) d
   GROUP BY src,a
 ) g
), reached(kind,k) AS (
 SELECT kind,k FROM seed_rows
 UNION
 -- Probe large edge tables (assistant_memory_uses, memory_task_dependencies)
 -- by index from each reached node instead of materializing every edge in the workspace.
 SELECT next.dst,next.b
 FROM reached r
 CROSS JOIN LATERAL (
   SELECT e->>0 AS dst,e->>1 AS b
   FROM jsonb_array_elements((SELECT adj FROM small_adj) -> (r.kind||':'||r.k)) e
   UNION ALL
   SELECT 'task',u.task_id
   FROM app.message m
   JOIN app.assistant_memory_uses u ON u.wid=app.current_wid() AND u.message_id=m.id
   WHERE r.kind='task' AND m.wid=app.current_wid() AND m.owner_id=$1 AND m.task_id=r.k
     AND m.id NOT LIKE 'episode:%'
   UNION ALL
   SELECT 'task',d.task_id
   FROM app.memory_task_dependencies d
   WHERE r.kind='task' AND d.wid=app.current_wid() AND d.parent_task_id=r.k
   UNION ALL
   SELECT 'task',u.task_id
   FROM (SELECT 'document:'||r.k AS doc_key WHERE r.kind='doc' AND $4 IS NULL OFFSET 0) dk
   JOIN app.assistant_memory_uses u ON u.wid=app.current_wid() AND u.message_id=dk.doc_key
   WHERE r.kind='doc' AND $4 IS NULL
     AND EXISTS(SELECT 1 FROM app.memory_documents d
       WHERE d.wid=app.current_wid() AND d.id=r.k
         AND d.workspace_id='personal' AND d.owner_user_id=$1)
   UNION ALL
   SELECT 'task',u.task_id
   FROM app.assistant_memory_uses u
   WHERE ((r.kind='episode' AND r.k LIKE 'episode:%') OR (r.kind='msg' AND r.k NOT LIKE 'episode:%'))
     AND u.wid=app.current_wid() AND u.message_id=r.k
 ) next
 WHERE next.b IS NOT NULL
)
SELECT kind,array_agg(k ORDER BY k COLLATE "C") FROM (
 SELECT kind,k FROM reached
 UNION ALL SELECT 'msg',id FROM messages WHERE task_id IN (SELECT k FROM reached WHERE kind='task')
) expanded GROUP BY kind
