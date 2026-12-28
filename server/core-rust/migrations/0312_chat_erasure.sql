-- Keep pending work in the same transaction as the privacy fence. No
-- plaintext, leases or process-local cursors. Completed pages disappear.
CREATE TABLE app.chat_erase_batch (
  wid uuid NOT NULL, job_id text NOT NULL, part bigint NOT NULL,
  kind text NOT NULL CHECK (kind IN ('message','task','event','closed')),
  scope text NOT NULL, ids text[] NOT NULL CHECK (cardinality(ids) BETWEEN 1 AND 100),
  epoch bigint NOT NULL, hard boolean NOT NULL,
  PRIMARY KEY(wid,job_id,part),
  FOREIGN KEY(wid,job_id) REFERENCES app.message_deletion_jobs(wid,id)
);
SELECT control.protect('app.chat_erase_batch'),control.guard('app.chat_erase_batch');
CREATE TRIGGER chat_erasure_epoch AFTER INSERT ON app.message_deletion_jobs
  FOR EACH ROW WHEN (NEW.bot_id IS NOT NULL) EXECUTE FUNCTION app.privacy_event();
CREATE TRIGGER chat_erasure_state AFTER INSERT ON app.message_deletion_jobs
  FOR EACH ROW WHEN (NEW.bot_id IS NOT NULL) EXECUTE FUNCTION app.state_event();

-- Unnest the pending set once, including copies in other, still open chats.
CREATE VIEW app.chat_hidden_messages WITH (security_invoker=true) AS
  SELECT unnest(ids) AS id FROM app.chat_erase_batch WHERE kind='message';
CREATE OR REPLACE VIEW app.chat_visible WITH (security_invoker=true) AS
 SELECT m.id,m.bot_id,m.workspace_id,m.owner_id AS owner_user_id,m.seq,m.role,m.kind,
   m.sender_bot_id,m.task_id,m.content,m.source_key,m.created_ms AS created_at,
   m.conversation_id,m.legacy_seq AS rowid
 FROM app.message m
 -- Preserve the ordered page scan. Pulling all three predicates up as
 -- anti-joins can force a full sort after ANALYZE on a single large topic.
 WHERE m.deleted_ms IS NULL
   AND (m.conversation_id IS NULL OR NOT EXISTS (
      SELECT FROM app.conversations c WHERE c.id=m.conversation_id AND c.status='deleted'))
   AND (m.task_id IS NULL OR m.content='[已遗忘]' OR NOT EXISTS (
      SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=m.task_id))
   AND m.id NOT IN (SELECT id FROM app.chat_hidden_messages WHERE id IS NOT NULL);

-- Negative provenance is otherwise an anti-join over the entire session.
-- Maintain its small complement at append/import, not at withdrawal.
CREATE TABLE app.chat_unowned (
  wid uuid NOT NULL, conversation_id text NOT NULL, event_id text NOT NULL,
  PRIMARY KEY(wid,conversation_id,event_id),
  FOREIGN KEY(wid,conversation_id,event_id) REFERENCES app.session_event(wid,conversation_id,event_id) ON DELETE CASCADE
);
INSERT INTO app.chat_unowned
 SELECT wid,conversation_id,event_id FROM app.session_event e
 WHERE (kind IN ('assistant','tool_request','tool_result')
        OR (kind='notice' AND (source_ref IS NULL OR source_ref NOT LIKE 'message:%')))
 AND NOT EXISTS (SELECT FROM app.chat_provenance p WHERE (p.wid,p.conversation_id,p.event_id)=(e.wid,e.conversation_id,e.event_id));
SELECT control.protect('app.chat_unowned'),control.guard('app.chat_unowned');

CREATE FUNCTION app.chat_track_origin() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  -- The import role is append-only. Its data CTE writes the exact
  -- unowned subset alongside the provenance rows in one statement.
  IF app.importing(app.current_wid()) THEN RETURN NULL; END IF;
  IF TG_OP='UPDATE' OR TG_TABLE_NAME='chat_provenance' THEN
    DELETE FROM app.chat_unowned u USING changed e
      WHERE (u.wid,u.conversation_id,u.event_id)=(e.wid,e.conversation_id,e.event_id);
  END IF;
  IF TG_TABLE_NAME='session_event' THEN
    INSERT INTO app.chat_unowned
      SELECT e.wid,e.conversation_id,e.event_id FROM changed e
      WHERE (e.kind IN ('assistant','tool_request','tool_result')
           OR (e.kind='notice' AND (e.source_ref IS NULL OR e.source_ref NOT LIKE 'message:%')))
        AND NOT EXISTS(SELECT FROM app.chat_provenance p
          WHERE (p.wid,p.conversation_id,p.event_id)=(e.wid,e.conversation_id,e.event_id))
      ON CONFLICT DO NOTHING;
  END IF;
  RETURN NULL;
END $$;
CREATE TRIGGER track_chat_insert AFTER INSERT ON app.session_event
  REFERENCING NEW TABLE AS changed FOR EACH STATEMENT EXECUTE FUNCTION app.chat_track_origin();
CREATE TRIGGER track_chat_update AFTER UPDATE ON app.session_event
  REFERENCING NEW TABLE AS changed FOR EACH STATEMENT EXECUTE FUNCTION app.chat_track_origin();
CREATE TRIGGER track_chat_owner AFTER INSERT ON app.chat_provenance
  REFERENCING NEW TABLE AS changed FOR EACH STATEMENT EXECUTE FUNCTION app.chat_track_origin();

CREATE INDEX chat_derivatives ON app.session_event(wid,conversation_id,seq) WHERE kind IN ('summary','handover','excerpt');
CREATE INDEX chat_erasable ON app.session_event(wid,conversation_id,seq) WHERE kind NOT IN ('session_start','branch','redaction');
CREATE INDEX chat_context ON app.context_checkpoints(wid,conversation_id);
CREATE INDEX chat_message_scope ON app.message(wid,conversation_id,id);
CREATE INDEX chat_child_task ON app.a2a_messages(wid,child_task_id);
CREATE INDEX chat_input_scope ON app.agent_topic_inputs(wid,conversation_id) WHERE content<>'[已遗忘]';
CREATE INDEX chat_transcript_scope ON app.transcript(wid,conversation_id) WHERE content<>'[已遗忘]' OR stream_progress IS NOT NULL;
CREATE INDEX chat_branch_point ON app.session_event(wid,conversation_id,seq) WHERE kind='branch';
