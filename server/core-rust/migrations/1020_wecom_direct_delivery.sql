-- Producers now enqueue the individual message/approval before commit.
-- Retain historical progress for a bounded one-time recovery, without
-- serializing unrelated publishers against the scanner's old watermark.
DROP TRIGGER wecom_answer_position ON app.message;
DROP TRIGGER wecom_approval_position ON app.approvals;
DROP FUNCTION app.wecom_check_position();
DROP TRIGGER wecom_state ON app.wecom_progress;

-- Ancestor tasks (such as a WeCom origin spawning a background job or A2A
-- child) can be forgotten without marking every descendant task row directly.
-- Dequeue queued descendants in the same transaction as the privacy fence.
CREATE OR REPLACE FUNCTION app.wecom_dequeue_forgotten() RETURNS trigger LANGUAGE plpgsql
SET search_path = pg_catalog, pg_temp AS $$
DECLARE
  w uuid;
BEGIN
  FOR w IN SELECT DISTINCT wid FROM new_forgotten LOOP
    IF app.importing(w) THEN
      CONTINUE;
    END IF;
    IF NOT EXISTS (SELECT FROM app.wecom_queue WHERE wid = w) THEN
      CONTINUE;
    END IF;
    WITH RECURSIVE queued(kind, id, task_id) AS (
      SELECT 'answer'::text, q.id, m.task_id
      FROM app.wecom_queue q
      JOIN app.message m ON m.wid = w AND m.id = q.id
      WHERE q.wid = w AND q.kind = 'answer' AND m.task_id IS NOT NULL
      UNION ALL
      SELECT 'approval'::text, q.id, t.task_id
      FROM app.wecom_queue q
      JOIN app.approvals a ON a.wid = w AND a.id = q.id
      JOIN app.tool_calls t ON t.wid = w AND t.id = a.tool_call_id
      WHERE q.wid = w AND q.kind = 'approval'
    ),
    lineage(kind, id, task_id) AS (
      SELECT kind, id, task_id FROM queued
      UNION
      SELECT l.kind, l.id, parent
      FROM lineage l
      JOIN app.tasks t ON t.wid = w AND t.id = l.task_id
      LEFT JOIN app.a2a_messages a ON a.wid = w AND a.child_task_id = l.task_id
      LEFT JOIN app.agent_jobs j ON j.wid = w AND j.conversation_id = t.conversation_id
      CROSS JOIN LATERAL unnest(ARRAY[a.parent_task_id, a.root_task_id, j.origin_task_id]) parent
      WHERE parent IS NOT NULL
        AND NOT EXISTS (
          SELECT FROM app.personal_wecom_task_origins o
          WHERE o.wid = w AND o.task_id = l.task_id
        )
    )
    DELETE FROM app.wecom_queue q
    WHERE q.wid = w
      AND EXISTS (
        SELECT FROM lineage l
        JOIN new_forgotten f ON f.wid = w AND f.task_id = l.task_id
        WHERE l.kind = q.kind AND l.id = q.id
      );
  END LOOP;
  RETURN NULL;
END $$;
REVOKE EXECUTE ON FUNCTION app.wecom_dequeue_forgotten() FROM PUBLIC;
