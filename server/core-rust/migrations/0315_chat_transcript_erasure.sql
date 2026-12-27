-- Link the two historical publication formats without comparing bodies.
-- A legacy publication can lack a conversation ID. Its source still names
-- a single transcript in the same workspace and under the same bot.
CREATE VIEW app.chat_transcript_sources WITH (security_invoker=true) AS
 WITH links AS NOT MATERIALIZED (
   SELECT m.wid,m.id AS message_id,t.id AS transcript_id,t.conversation_id,
          m.bot_id,m.conversation_id AS source_conversation,m.task_id AS message_task,t.task_id
     FROM app.message m JOIN app.transcript t USING(wid,source_key)
   UNION ALL
   SELECT m.wid,m.id,t.id,t.conversation_id,m.bot_id,m.conversation_id,m.task_id,t.task_id
     FROM app.message m JOIN app.transcript t ON t.wid=m.wid AND t.source_key='message:'||m.id
   UNION ALL
   SELECT m.wid,m.id,t.id,t.conversation_id,m.bot_id,m.conversation_id,m.task_id,t.task_id
     FROM app.message m JOIN app.transcript t ON t.wid=m.wid AND t.id=substr(m.source_key,8)
    WHERE m.source_key LIKE 'legacy:%'
 )
 SELECT l.wid,l.message_id,l.transcript_id,l.conversation_id FROM links l
 JOIN app.conversations c ON c.wid=l.wid AND c.id=l.conversation_id AND c.bot_id=l.bot_id
 WHERE (l.source_conversation IS NULL OR l.source_conversation=l.conversation_id)
   AND (l.message_task IS NULL OR l.task_id IS NULL OR l.message_task=l.task_id);

-- A pending ID is both a read fence and a durable scrub request. The
-- append-only import role must leave verified transcript bytes unchanged.
CREATE TABLE app.chat_transcript_erase (
 wid uuid NOT NULL REFERENCES control.workspace,
 transcript_id text NOT NULL, message_id text NOT NULL,
 PRIMARY KEY(wid,transcript_id)
);
CREATE INDEX chat_erase_by_message ON app.chat_transcript_erase(wid,message_id);
CREATE VIEW app.chat_transcript_stale WITH (security_invoker=true) AS
 -- During import the planner may have no statistics. Do the single
 -- tombstone pass first, then probe links only for those source IDs.
 WITH withdrawn AS MATERIALIZED (
   SELECT m.wid,m.id,m.bot_id,m.conversation_id,m.task_id,m.deleted_ms FROM app.message m
    WHERE m.deleted_ms IS NOT NULL OR m.content IN ('[已遗忘]','[已替换]')
       OR EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=m.wid AND f.task_id=m.task_id)
       OR (m.wid,m.id) IN (SELECT wid,unnest(ids) FROM app.chat_erase_batch WHERE kind='message')
 )
 SELECT m.wid,s.transcript_id,m.id AS message_id FROM withdrawn m
 CROSS JOIN LATERAL (
   SELECT l.transcript_id FROM app.chat_transcript_sources l
   JOIN app.transcript t ON t.wid=l.wid AND t.id=l.transcript_id
    WHERE l.wid=m.wid AND l.message_id=m.id
      AND (t.content<>'[已遗忘]' OR t.stream_progress IS NOT NULL)
   OFFSET 0
 ) s
 UNION ALL
 -- A legacy input and its answer can share only the task ID with the
 -- deleted publication (agent-input: vs input: and answer:). Collapse
 -- duplicate tombstones before probing transcript_by_task.
 SELECT m.wid,t.id,m.message_id
 FROM (
   SELECT wid,bot_id,conversation_id,task_id,min(id) AS message_id
     FROM withdrawn
    WHERE deleted_ms IS NOT NULL AND task_id IS NOT NULL AND task_id<>''
    GROUP BY wid,bot_id,conversation_id,task_id
 ) m
 JOIN app.transcript t ON t.wid=m.wid AND t.task_id=m.task_id
 JOIN app.conversations c ON c.wid=t.wid AND c.id=t.conversation_id AND c.bot_id=m.bot_id
 WHERE (m.conversation_id IS NULL OR m.conversation_id=t.conversation_id)
   AND (t.content<>'[已遗忘]' OR t.stream_progress IS NOT NULL);
INSERT INTO app.chat_transcript_erase SELECT * FROM app.chat_transcript_stale ON CONFLICT DO NOTHING;
SELECT control.protect('app.chat_transcript_erase'),control.guard('app.chat_transcript_erase');

CREATE VIEW app.chat_visible_transcript WITH (security_invoker=true) AS
 SELECT t.* FROM app.transcript t
 WHERE t.content NOT IN ('[已遗忘]','[已替换]')
   AND NOT EXISTS (SELECT FROM app.chat_transcript_erase x WHERE x.wid=t.wid AND x.transcript_id=t.id)
   AND NOT EXISTS (SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=t.wid AND f.task_id=t.task_id)
   AND NOT EXISTS (SELECT FROM app.conversations c WHERE c.wid=t.wid AND c.id=t.conversation_id AND c.status='deleted');

-- The memory eraser can replace a message directly. Also cover a late
-- transcript insert after the message's original job has completed.
CREATE FUNCTION app.chat_fence_transcripts() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF app.importing(app.current_wid()) THEN RETURN NULL; END IF;
  IF TG_TABLE_NAME='message' THEN
    -- Probe only changed source keys. Do not expand the entire link view
    -- while the erasure worker is updating its own 64-message page.
    INSERT INTO app.chat_transcript_erase
      SELECT m.wid,t.id,m.id FROM changed m CROSS JOIN LATERAL (
        SELECT id,conversation_id,task_id FROM app.transcript
         WHERE wid=m.wid AND source_key IN (m.source_key,'message:'||m.id)
           AND (content<>'[已遗忘]' OR stream_progress IS NOT NULL)
        UNION ALL
        SELECT id,conversation_id,task_id FROM app.transcript
         WHERE wid=m.wid AND m.source_key LIKE 'legacy:%' AND id=substr(m.source_key,8)
           AND (content<>'[已遗忘]' OR stream_progress IS NOT NULL)
      ) t JOIN app.conversations c ON c.wid=m.wid AND c.id=t.conversation_id AND c.bot_id=m.bot_id
      WHERE (m.task_id IS NULL OR t.task_id IS NULL OR m.task_id=t.task_id)
        AND (m.deleted_ms IS NOT NULL OR m.content IN ('[已遗忘]','[已替换]'))
        AND (m.conversation_id IS NULL OR m.conversation_id=t.conversation_id)
      ON CONFLICT DO NOTHING;
  ELSE
    INSERT INTO app.chat_transcript_erase
      SELECT t.wid,t.id,m.id FROM changed t
      JOIN app.conversations c ON c.wid=t.wid AND c.id=t.conversation_id
      CROSS JOIN LATERAL (
        SELECT id,conversation_id,bot_id,deleted_ms,content,task_id FROM app.message
         WHERE wid=t.wid AND source_key IN (t.source_key,'legacy:'||t.id)
        UNION ALL
        SELECT id,conversation_id,bot_id,deleted_ms,content,task_id FROM app.message
         WHERE wid=t.wid AND t.source_key LIKE 'message:%' AND id=substr(t.source_key,9)
      ) m
      WHERE (t.task_id IS NULL OR m.task_id IS NULL OR m.task_id=t.task_id) AND m.bot_id=c.bot_id
        AND (m.conversation_id IS NULL OR m.conversation_id=t.conversation_id)
        AND (m.deleted_ms IS NOT NULL OR m.content IN ('[已遗忘]','[已替换]')
          OR EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=t.wid AND f.task_id=m.task_id)
          OR (t.wid,m.id) IN (SELECT wid,unnest(ids) FROM app.chat_erase_batch WHERE kind='message'))
      ON CONFLICT DO NOTHING;
  END IF;
  RETURN NULL;
END $$;
CREATE TRIGGER chat_fence_transcript_update AFTER UPDATE ON app.message
  REFERENCING NEW TABLE AS changed FOR EACH STATEMENT EXECUTE FUNCTION app.chat_fence_transcripts();
CREATE TRIGGER chat_fence_late_transcript AFTER INSERT ON app.transcript
  REFERENCING NEW TABLE AS changed FOR EACH STATEMENT EXECUTE FUNCTION app.chat_fence_transcripts();
