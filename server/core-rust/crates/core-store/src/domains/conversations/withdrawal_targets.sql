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
  SELECT p.conversation_id,p.event_id,e.seq FROM app.chat_provenance p
   CROSS JOIN LATERAL (
     SELECT conversation_id,seq FROM app.session_event
      WHERE wid=p.wid AND event_id=p.event_id
        AND kind NOT IN ('session_start','branch','redaction') OFFSET 0
   ) e
   WHERE p.task_id=ANY($3) AND p.conversation_id=ANY($1) AND e.conversation_id=p.conversation_id
  UNION
  -- Before ANALYZE a join on conversation alone can look cheap, then
  -- rescan the whole parent index for each unowned event. Probe the
  -- event key first and keep the conversation check outside the probe.
  SELECT u.conversation_id,u.event_id,e.seq FROM app.chat_unowned u
   CROSS JOIN LATERAL (
     SELECT conversation_id,seq FROM app.session_event
      WHERE wid=u.wid AND event_id=u.event_id OFFSET 0
   ) e
   WHERE u.conversation_id=ANY($1) AND e.conversation_id=u.conversation_id
), seed AS MATERIALIZED (
  SELECT * FROM direct
  UNION ALL
  -- A message already compacted out of the projection can survive in a
  -- legacy summary even when another message hits a newer event in this
  -- same batch. Excerpts only inherit from their actual target.
  SELECT e.conversation_id,e.event_id,e.seq FROM app.session_event e
   WHERE e.conversation_id=ANY($1) AND e.kind IN ('summary','handover')
    AND coalesce(e.payload->>'history_through','0')='0'
), first_hit AS (
  SELECT conversation_id,min(seq) AS seq FROM seed GROUP BY conversation_id
), derived AS MATERIALIZED (
  SELECT e.conversation_id,e.event_id,e.seq,
    CASE WHEN e.kind='excerpt' THEN e.payload->>'target_id' END AS target
    FROM app.session_event e JOIN first_hit h USING(conversation_id)
   WHERE e.conversation_id=ANY($1) AND e.kind IN ('summary','handover','excerpt')
     AND e.seq>=h.seq
), candidates AS MATERIALIZED (
  SELECT d.*,EXISTS(SELECT FROM app.session_event b
    WHERE b.conversation_id=d.conversation_id AND b.kind='branch' AND b.seq<=d.seq) AS fork
    FROM derived d WHERE d.target IS NULL
), bounds AS (
  SELECT conversation_id,max(seq) AS last_seq FROM candidates WHERE fork GROUP BY conversation_id
), paths(conversation_id,event_id,last_seq) AS (
  -- Only branched conversations with affected derivatives need traversal.
  -- UNION deduplicates shared descendants of nested seeds. The key does
  -- not include the derivative, so the common trunk is visited just once.
  SELECT s.conversation_id,s.event_id,b.last_seq FROM seed s JOIN bounds b USING(conversation_id)
    WHERE s.seq<=b.last_seq
  UNION
  SELECT p.conversation_id,e.event_id,p.last_seq FROM paths p
    CROSS JOIN LATERAL (
      SELECT event_id FROM app.session_event
       WHERE conversation_id=p.conversation_id AND parent_id=p.event_id AND seq<=p.last_seq
       OFFSET 0
    ) e
), affected AS (
  SELECT * FROM seed
  UNION SELECT conversation_id,event_id,seq FROM candidates WHERE NOT fork
  UNION SELECT c.conversation_id,c.event_id,c.seq FROM candidates c
    JOIN paths p ON p.conversation_id=c.conversation_id AND p.event_id=c.event_id WHERE c.fork
), clips AS MATERIALIZED (
  SELECT d.* FROM derived d WHERE d.target IS NOT NULL
    AND NOT EXISTS(SELECT FROM seed s WHERE s.conversation_id=d.conversation_id AND s.event_id=d.event_id)
), withdrawn_clips AS (
  -- A later excerpt can quote a wholly unrelated message. Follow target
  -- links, never the summary watermark, including edits of earlier clips.
  SELECT c.conversation_id,c.event_id,c.seq FROM clips c JOIN affected a
    ON a.conversation_id=c.conversation_id AND a.event_id=c.target
  UNION
  SELECT c.conversation_id,c.event_id,c.seq FROM clips c JOIN withdrawn_clips a
    ON a.conversation_id=c.conversation_id AND a.event_id=c.target
)
SELECT conversation_id,array_agg(event_id ORDER BY seq)
FROM (SELECT * FROM affected UNION ALL SELECT * FROM withdrawn_clips) all_hits
GROUP BY conversation_id
