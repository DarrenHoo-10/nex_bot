-- Only look up keys with deletion evidence. In particular, do not walk
-- every successor of the first message in a long linear conversation.
WITH RECURSIVE direct AS MATERIALIZED (
  SELECT conversation_id,event_id,seq FROM app.session_event
   WHERE source_ref=ANY($2) AND conversation_id=ANY($1)
     AND kind NOT IN ('session_start','branch','redaction')
  UNION
  SELECT e.conversation_id,e.event_id,e.seq FROM app.conversation_inputs i
   JOIN app.session_event e ON e.conversation_id=i.conversation_id AND e.event_id=i.id
   WHERE i.task_id=ANY($3) AND i.conversation_id=ANY($1) AND e.kind='input'
  UNION
  SELECT e.conversation_id,e.event_id,e.seq FROM app.chat_provenance p
   JOIN app.session_event e USING(wid,conversation_id,event_id)
   WHERE p.task_id=ANY($3) AND p.conversation_id=ANY($1)
     AND e.kind NOT IN ('session_start','branch','redaction')
  UNION
  SELECT e.conversation_id,e.event_id,e.seq FROM app.chat_unowned u
   JOIN app.session_event e USING(wid,conversation_id,event_id)
   WHERE u.conversation_id=ANY($1)
), seed AS MATERIALIZED (
  SELECT * FROM direct
  UNION ALL
  -- A message already compacted out of the projection can survive in a
  -- legacy summary. Excerpts only inherit from their actual target.
  SELECT e.conversation_id,e.event_id,e.seq FROM app.session_event e
   WHERE e.conversation_id=ANY($1) AND e.kind IN ('summary','handover')
    AND coalesce(e.payload->>'history_through','0')='0'
    AND NOT EXISTS(SELECT FROM direct d WHERE d.conversation_id=e.conversation_id)
), first_hit AS (
  SELECT conversation_id,min(seq) AS seq FROM seed GROUP BY conversation_id
), derived AS MATERIALIZED (
  SELECT e.conversation_id,e.event_id,e.seq,
    CASE WHEN e.kind='excerpt' THEN e.payload->>'target_id' ELSE e.event_id END AS target,
    h.seq AS first_seq
    FROM app.session_event e JOIN first_hit h USING(conversation_id)
   WHERE e.conversation_id=ANY($1) AND e.kind IN ('summary','handover','excerpt')
     AND e.seq>=h.seq
), candidates AS MATERIALIZED (
  SELECT d.*,t.seq AS target_seq,EXISTS(SELECT FROM app.session_event b
    WHERE b.conversation_id=d.conversation_id AND b.kind='branch' AND b.seq<=t.seq) AS fork
    FROM derived d JOIN app.session_event t ON t.conversation_id=d.conversation_id AND t.event_id=d.target
   WHERE t.seq>=d.first_seq
), paths(conversation_id,event_id,seq,ancestor,first_seq) AS (
  SELECT conversation_id,event_id,seq,target,first_seq FROM candidates WHERE fork
  UNION
  SELECT p.conversation_id,p.event_id,p.seq,e.parent_id,p.first_seq FROM paths p
    JOIN app.session_event e ON e.conversation_id=p.conversation_id AND e.event_id=p.ancestor
    WHERE e.conversation_id=ANY($1) AND e.seq>p.first_seq
), affected AS (
  SELECT * FROM seed
  UNION SELECT conversation_id,event_id,seq FROM candidates WHERE NOT fork
  UNION SELECT p.conversation_id,p.event_id,p.seq FROM paths p
    JOIN seed d ON d.conversation_id=p.conversation_id AND d.event_id=p.ancestor
)
SELECT conversation_id,array_agg(event_id ORDER BY seq) FROM affected GROUP BY conversation_id
