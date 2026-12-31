-- One row per active personal account. No content, session keys or client IDs leave SQL.
WITH owners AS (
  SELECT u.wid FROM app.users u
  JOIN app.memberships m ON m.wid=u.wid AND m.user_id=u.id
  WHERE u.id='local-owner' AND u.status='active' AND m.workspace_id='personal' AND m.status='active'
), cli AS (
  SELECT o.wid,o.session_key,o.created_at,false AS inferred
  FROM app.cli_agent_ops o JOIN owners p USING(wid)
  WHERE o.created_at >= :start_ms AND o.created_at < :end_ms
    AND o.op IN ('send','steer') AND o.status='succeeded'
    AND o.session_key IS NOT NULL AND o.group_id IS NULL
    AND (o.created_by='user'
       OR CASE WHEN pg_input_is_valid(o.args_json,'jsonb') THEN o.args_json::jsonb->>'human'='true' ELSE false END
       OR EXISTS (SELECT FROM app.user_sessions s WHERE s.wid=o.wid AND s.user_id='local-owner' AND s.id=o.created_by))
    AND NOT EXISTS(SELECT FROM app.cli_agent_outbox q WHERE q.wid=o.wid AND q.op_id=o.id AND q.seq=0)
  UNION ALL
  -- Old queue entries without their original operation are estimates only.
  SELECT q.wid,q.session_key,q.created_at,true
  FROM app.cli_agent_outbox q JOIN owners p USING(wid)
  WHERE q.created_at >= :start_ms AND q.created_at < :end_ms
    AND q.seq>0 AND q.status IN ('sent','confirmed') AND q.op_id IS NOT NULL
    AND q.request_id ~* '^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$'
    AND q.client_message_id ~* '^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$'
    AND NOT EXISTS(SELECT FROM app.cli_agent_ops o WHERE o.wid=q.wid AND o.id=q.op_id)
), activity AS (
  SELECT c.wid, 'agent' AS channel, c.session_key AS thread, c.created_at AS stamp,c.inferred
  FROM cli c
  WHERE NOT EXISTS(SELECT FROM app.cli_team_workers w WHERE w.wid=c.wid AND w.session_key=c.session_key)
    AND NOT EXISTS(SELECT FROM app.cli_agent_workbench w WHERE w.wid=c.wid AND w.session_key=c.session_key AND w.kind='worker')
    AND NOT EXISTS(SELECT FROM app.group_cli_sessions g WHERE g.wid=c.wid AND g.session_key=c.session_key)
    AND NOT EXISTS(SELECT FROM app.bot_cli_sessions b WHERE b.wid=c.wid AND b.session_key=c.session_key)
  UNION ALL
  SELECT m.wid,'bot',m.conversation_id,m.created_ms,false
  FROM app.message m JOIN owners p USING(wid)
  WHERE m.created_ms >= :start_ms AND m.created_ms < :end_ms
    AND m.owner_id='local-owner' AND m.conversation_id IS NOT NULL AND m.sender_bot_id IS NULL
    AND m.role='user' AND m.kind='message' AND m.source_key LIKE 'agent-input:%'
    AND NOT EXISTS(SELECT FROM app.agent_topics t WHERE t.wid=m.wid AND t.conversation_id=m.conversation_id AND t.audience='public')
    AND NOT EXISTS(SELECT FROM app.agent_task_links l WHERE l.wid=m.wid AND l.task_id=m.task_id AND l.origin<>'owner')
  UNION ALL
  SELECT g.wid,'group',g.group_id,g.created_at,false
  FROM app.group_messages g JOIN owners p USING(wid)
  WHERE g.created_at >= :start_ms AND g.created_at < :end_ms
    AND g.sender_id IS NULL AND g.source_task IS NULL AND g.author='我'
), rollup AS (
  SELECT a.wid,k.bucket,a.channel,
         count(*) FILTER(WHERE NOT a.inferred) AS messages,
         count(DISTINCT a.thread) FILTER(WHERE NOT a.inferred) AS sessions,
         count(*) AS inclusive_messages, count(DISTINCT a.thread) AS inclusive_sessions,
         max(a.stamp) FILTER(WHERE NOT a.inferred) AS last_confirmed, max(a.stamp) AS last_seen
  FROM activity a
  CROSS JOIN LATERAL (VALUES (((a.stamp-:start_ms)/86400000)::int),
                        (CASE WHEN a.stamp>=:start_ms+23::bigint*86400000 THEN 30 END),(31)) AS k(bucket)
  WHERE k.bucket IS NOT NULL
  GROUP BY a.wid,k.bucket,a.channel
)
SELECT json_build_array(p.wid,coalesce(json_agg(json_build_array(bucket,channel,messages,sessions,inclusive_messages,inclusive_sessions,last_confirmed,last_seen))
  FILTER(WHERE bucket IS NOT NULL),'[]'::json))
FROM owners p LEFT JOIN rollup r USING(wid) GROUP BY p.wid;
