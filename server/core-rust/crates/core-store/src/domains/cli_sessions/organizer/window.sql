-- Page by turn, not session. A workspace with more than the session
-- budget can continue from the inspected turn without skipping a folder.
WITH candidates AS MATERIALIZED (
  SELECT t.wid,t.session_key,t.turn_id,t.ended_at
  FROM app.cli_agent_turns t
  WHERE t.wid=app.current_wid() AND t.ended_at IS NOT NULL
    AND (t.ended_at,t.turn_id COLLATE "C")>($1,$2)
    AND ($3::bigint=0 OR (t.ended_at,t.turn_id COLLATE "C")<=($3,$4))
  ORDER BY t.ended_at,t.turn_id COLLATE "C",t.session_key LIMIT $5
), visible AS MATERIALIZED (
  SELECT t.session_key,t.turn_id,s.cwd,s.repo_root,s.device_id
  FROM candidates t JOIN app.cli_agent_sessions s ON s.wid=t.wid AND s.key=t.session_key
  WHERE s.hidden=0
     AND NOT EXISTS(SELECT FROM app.group_cli_sessions g WHERE g.wid=t.wid AND g.session_key=t.session_key)
     AND NOT EXISTS(SELECT FROM app.cli_team_workers w WHERE w.wid=t.wid AND w.session_key=t.session_key)
     AND NOT EXISTS(SELECT FROM app.cli_agent_ops o WHERE o.wid=t.wid AND o.session_key=t.session_key
       AND o.op='start' AND o.status='succeeded' AND (o.created_by LIKE 'team:%' OR o.created_by LIKE 'group:%'
         OR EXISTS(SELECT FROM app.cli_team_dispatches d WHERE d.wid=o.wid AND d.start_op_id=o.id)))
     AND NOT EXISTS(SELECT FROM app.cli_agent_workbench b WHERE b.wid=t.wid AND b.deleted_at IS NOT NULL
       AND (b.session_key=t.session_key OR EXISTS(SELECT FROM app.cli_agent_workbench_segments x
          WHERE x.wid=b.wid AND x.workbench_id=b.id AND x.session_key=t.session_key)))
     AND EXISTS(SELECT FROM app.cli_current_conversation c WHERE c.wid=t.wid AND c.session_key=t.session_key
       AND c.turn_id IN (t.turn_id,t.turn_id||':started'))
)
SELECT t.ended_at,t.turn_id,v.session_key,v.cwd,coalesce(v.repo_root,(
  SELECT r.repo_root FROM app.cli_agent_sessions r
  WHERE r.wid=t.wid AND r.device_id=v.device_id AND r.repo_root IS NOT NULL AND r.hidden=0
    AND hashtextextended(r.cwd,0)=hashtextextended(v.cwd,0) AND r.cwd=v.cwd
  ORDER BY r.last_activity_at DESC,r.key LIMIT 1))
FROM candidates t LEFT JOIN visible v USING(session_key,turn_id)
ORDER BY t.ended_at,t.turn_id COLLATE "C",t.session_key
