-- Planning and the post-device recheck share the same bounded ownership query.
-- Never silently truncate the deletion set. A partial set cannot prove ownership.
WITH boards AS NOT MATERIALIZED (
    SELECT id,session_key,kind,parent_id,deleted_at FROM app.cli_agent_workbench
    WHERE wid=app.current_wid()
), segments AS NOT MATERIALIZED (
    SELECT workbench_id AS board,session_key AS key FROM app.cli_agent_workbench_segments
    WHERE wid=app.current_wid()
    UNION SELECT id,session_key FROM boards WHERE session_key IS NOT NULL
), parent AS (
    SELECT b.id FROM boards b JOIN segments s ON s.board=b.id
    WHERE b.deleted_at IS NULL AND s.key=$2
), children AS (
    SELECT b.id FROM boards b JOIN parent p ON b.parent_id=p.id
    WHERE b.kind='worker' AND b.deleted_at IS NULL
), targets AS (
    SELECT w.session_key AS key FROM app.cli_team_workers w
    JOIN app.cli_team_runs r ON (w.wid,w.run_id)=(r.wid,r.id)
    WHERE w.wid=app.current_wid() AND r.lead_key=ANY($1) AND w.session_key IS NOT NULL
      AND (EXISTS(SELECT FROM app.cli_agent_sessions x WHERE (x.wid,x.key)=(w.wid,w.session_key))
           OR NOT EXISTS(SELECT FROM segments s JOIN boards b ON b.id=s.board
                         WHERE s.key=w.session_key AND b.deleted_at IS NOT NULL))
    UNION SELECT key FROM segments s JOIN children c ON c.id=s.board
    LIMIT 1001
), linked AS (
    SELECT DISTINCT b.id,b.kind,b.parent_id FROM boards b
    JOIN segments s ON s.board=b.id JOIN targets t USING(key) WHERE b.deleted_at IS NULL
), members AS (
    SELECT key FROM targets UNION SELECT key FROM segments s JOIN linked b ON s.board=b.id
    LIMIT 1001
), scope AS (
    SELECT key FROM members UNION SELECT unnest($1::text[])
), occupied AS (
    SELECT w.wid,w.id,w.status,w.session_key,r.lead_key FROM app.cli_team_workers w
    JOIN app.cli_team_runs r ON (w.wid,w.run_id)=(r.wid,r.id)
    WHERE w.wid=app.current_wid() AND (w.session_key IN (SELECT key FROM scope) OR r.lead_key=ANY($1))
)
SELECT ARRAY(SELECT key FROM members ORDER BY key),
    (SELECT count(*) FROM parent)>1
    OR EXISTS(SELECT FROM parent) AND ARRAY(SELECT s.key FROM segments s JOIN parent p ON p.id=s.board ORDER BY 1)
        <>ARRAY(SELECT unnest($1::text[]) ORDER BY 1)
    OR EXISTS(SELECT FROM linked WHERE kind IN ('fork','side') OR parent_id IS NOT NULL
              AND NOT EXISTS(SELECT FROM parent WHERE parent.id=linked.parent_id))
    OR EXISTS(SELECT FROM members WHERE key=ANY($1))
    OR EXISTS(SELECT FROM app.cli_team_runs WHERE wid=app.current_wid() AND lead_key IN (SELECT key FROM members))
    OR EXISTS(SELECT FROM occupied WHERE session_key IN (SELECT key FROM members) AND NOT lead_key=ANY($1))
    OR EXISTS(SELECT FROM occupied WHERE session_key=ANY($1) AND EXISTS(
              SELECT FROM app.cli_team_runs WHERE wid=app.current_wid() AND lead_key=ANY($1))),
    $3 AND (
      EXISTS(SELECT FROM occupied w WHERE w.status='starting' OR EXISTS(
        SELECT FROM app.cli_team_dispatches d WHERE (d.wid,d.worker_id)=(w.wid,w.id)
          AND d.status IN ('starting','unknown')))
      OR EXISTS(SELECT FROM app.bot_cli_dispatches d WHERE d.wid=app.current_wid()
        AND d.session_key IN (SELECT key FROM scope) AND d.status IN ('running','reviewing','needs_user')
        AND (d.send_uncertain OR EXISTS(SELECT FROM app.cli_team_effects e JOIN app.outbox o USING(wid,effect_key)
          WHERE e.wid=d.wid AND e.bot_dispatch_id=d.id AND e.operation='bot-send'
          AND o.state IN ('claimed','sending','unknown'))))
      OR EXISTS(SELECT FROM occupied w JOIN app.cli_team_effects e ON (e.wid,e.worker_id)=(w.wid,w.id)
          JOIN app.outbox o ON (o.wid,o.effect_key)=(e.wid,e.effect_key)
          WHERE e.operation IN ('send','start') AND o.state IN ('sending','unknown')))
