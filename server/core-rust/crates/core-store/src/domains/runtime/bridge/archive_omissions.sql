-- The caller holds the workflow lock and proved the branch, lease and
-- privacy epoch. This proof must come from the live projection, never the
-- summary's refs, timestamps alone or a client-supplied deletion stamp.
WITH covered AS MATERIALIZED (
  SELECT e.event_id,e.source_ref,coalesce(i.task_id,p.task_id) AS task_id
  FROM app.session_event e
  LEFT JOIN app.chat_provenance p ON (p.wid,p.conversation_id,p.event_id)=(e.wid,e.conversation_id,e.event_id)
  LEFT JOIN app.conversation_inputs i ON (i.wid,i.conversation_id,i.id)=(e.wid,e.conversation_id,e.event_id)
  WHERE e.wid=app.current_wid() AND e.conversation_id=$1 AND e.event_id=ANY($4)
), sources AS (
  SELECT m.id,m.task_id,m.archive_redaction AS token
  FROM app.message m
  WHERE m.wid=app.current_wid() AND m.conversation_id=$1 AND m.created_ms BETWEEN $2 AND $3
    AND m.archive_redaction IS NOT NULL
    AND ((m.archive_redaction LIKE 'edit:%' AND m.task_id IS NULL AND m.content='[已替换]')
      OR m.archive_redaction LIKE 'image:%'
      OR (m.content='[已遗忘]' AND EXISTS (
          SELECT FROM app.message_deletion_jobs j WHERE j.wid=m.wid AND j.id=m.archive_redaction
            AND j.completed_at IS NOT NULL)))
), excluded AS (
  SELECT s.* FROM sources s
  WHERE NOT EXISTS (SELECT FROM covered c
    WHERE c.event_id=s.id OR c.source_ref IN (s.id,'message:'||s.id)
       OR (s.token NOT LIKE 'image:%' AND c.task_id=s.task_id))
    AND NOT EXISTS (SELECT FROM app.chat_transcript_sources t
      JOIN covered c ON c.source_ref='transcript:'||t.transcript_id
      WHERE t.wid=app.current_wid() AND t.message_id=s.id)
)
SELECT CASE WHEN
  EXISTS (SELECT FROM covered c JOIN app.memory_forgotten_tasks f ON f.task_id=c.task_id AND f.wid=app.current_wid())
  OR EXISTS (SELECT FROM covered c JOIN app.memory_pending_targets p ON p.wid=app.current_wid()
       AND p.kind='tasks' AND p.target_id=c.task_id)
  OR EXISTS (SELECT FROM app.session_event e
     CROSS JOIN LATERAL jsonb_array_elements_text(e.payload->'event_ids') x(id)
     WHERE e.wid=app.current_wid() AND e.conversation_id=$1 AND e.kind='redaction'
       AND x.id IN (SELECT r[1] FROM regexp_matches($5::text,'entry:([A-Za-z0-9_-]+)','g') r))
 THEN 'null'::jsonb ELSE coalesce((SELECT jsonb_object_agg(id,token) FROM excluded),'{}'::jsonb) END
