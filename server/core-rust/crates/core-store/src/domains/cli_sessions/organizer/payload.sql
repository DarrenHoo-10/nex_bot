-- Limit both ends before selecting the ciphertext. A very long run of
-- intermediate tool output must not crowd out a prompt or the final answer.
WITH requested AS MATERIALIZED (
  SELECT x.n,x.session_key,x.turn_id,t.ended_at,t.wid,s.conversation_generation,
     coalesce(a.target,x.project) AS project, t.digest_json
  FROM unnest($1::text[],$2::text[],$3::text[]) WITH ORDINALITY x(session_key,turn_id,project,n)
  JOIN app.cli_agent_turns t ON t.wid=app.current_wid() AND t.session_key=x.session_key AND t.turn_id=x.turn_id
  JOIN app.cli_agent_sessions s ON s.wid=t.wid AND s.key=t.session_key
  LEFT JOIN app.matter_aliases a ON a.wid=t.wid AND a.project_key=x.project AND x.project<>''
), samples AS MATERIALIZED (
  SELECT p.n, i.item_id, i.seq, i.ts, i.legacy_seq, i.bytes
  FROM requested p CROSS JOIN LATERAL (
    (SELECT c.item_id,c.seq,c.ts,c.legacy_seq,octet_length(c.body) bytes
       FROM app.cli_current_conversation c WHERE c.wid=p.wid AND c.session_key=p.session_key
        AND c.turn_id IN (p.turn_id,p.turn_id||':started')
       ORDER BY c.seq,c.ts,c.legacy_seq LIMIT $4)
    UNION
    (SELECT c.item_id,c.seq,c.ts,c.legacy_seq,octet_length(c.body) bytes
       FROM app.cli_current_conversation c WHERE c.wid=p.wid AND c.session_key=p.session_key
        AND c.turn_id IN (p.turn_id,p.turn_id||':started')
       ORDER BY c.seq DESC,c.ts DESC,c.legacy_seq DESC LIMIT $4)
  ) i
), ranked AS (
  SELECT *, sum(bytes) OVER (PARTITION BY n ORDER BY seq,ts,legacy_seq) AS head,
            sum(bytes) OVER (PARTITION BY n ORDER BY seq DESC,ts DESC,legacy_seq DESC) AS tail
  FROM samples WHERE bytes<=$5
), kept AS MATERIALIZED (
  SELECT * FROM ranked WHERE head<=$5 OR tail<=$5
), sized AS (
  SELECT p.*, sum(least(octet_length(p.digest_json),$5) + coalesce((
    SELECT sum(k.bytes) FROM kept k WHERE k.n=p.n),0)) OVER (ORDER BY p.n) total
  FROM requested p
)
SELECT p.session_key,p.turn_id,p.ended_at,p.conversation_generation,p.project,
       CASE WHEN octet_length(p.digest_json)<=$5 THEN p.digest_json END,
       ARRAY(SELECT c.body FROM kept k JOIN app.cli_agent_conversation c
             ON c.wid=p.wid AND c.session_key=p.session_key AND c.generation=p.conversation_generation
              AND c.item_id=k.item_id WHERE k.n=p.n ORDER BY k.seq,k.ts,k.legacy_seq)
FROM sized p WHERE p.total<=$6::bigint ORDER BY p.n
