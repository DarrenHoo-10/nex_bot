-- Security invoker keeps the caller's pinned workspace and role on all joins.
CREATE VIEW app.chat_visible WITH (security_invoker=true) AS
 SELECT m.id,m.bot_id,m.workspace_id,m.owner_id AS owner_user_id,m.seq,m.role,m.kind,
   m.sender_bot_id,m.task_id,m.content,m.source_key,m.created_ms AS created_at,
   m.conversation_id,m.legacy_seq AS rowid
 FROM app.message m
 WHERE m.deleted_ms IS NULL AND NOT EXISTS (
    SELECT FROM app.conversations c WHERE c.id=m.conversation_id AND c.status='deleted'
 ) AND NOT EXISTS (SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=m.task_id AND m.content<>'[已遗忘]');
CREATE VIEW app.chat_inbox WITH (security_invoker=true) AS
 SELECT * FROM app.chat_visible WHERE source_key NOT LIKE 'secret-submit:%' AND source_key NOT LIKE 'secret-dismiss:%';
CREATE VIEW app.chat_external WITH (security_invoker=true) AS
 SELECT conversation_id FROM app.agent_topics WHERE audience='public' OR
   CASE WHEN source_context IS JSON THEN source_context::jsonb->>'chatType'='group' ELSE false END
 UNION
 SELECT ch.conversation_id FROM app.agent_topic_children ch
 JOIN app.agent_topics p ON (p.wid,p.conversation_id)=(ch.wid,ch.root_conversation_id)
 WHERE p.audience='public' OR
   CASE WHEN p.source_context IS JSON THEN p.source_context::jsonb->>'chatType'='group' ELSE false END;
CREATE INDEX transcript_by_task ON app.transcript(wid,task_id);
CREATE INDEX chat_entry_id ON app.session_event(wid,event_id);
CREATE INDEX topic_by_bot ON app.agent_topics(wid,bot_id,conversation_id);
CREATE INDEX chat_note_task ON app.conversation_note_items(wid,task_id);
CREATE INDEX pending_input_lookup ON app.runtime_input_deliveries(wid,conversation_id,status);

CREATE TABLE app.chat_provenance (
  wid uuid, conversation_id text, event_id text, task_id text NOT NULL,
  PRIMARY KEY(wid,conversation_id,event_id),
  FOREIGN KEY(wid,conversation_id,event_id) REFERENCES app.session_event(wid,conversation_id,event_id),
  FOREIGN KEY(wid,task_id) REFERENCES app.tasks(wid,id)
);
SELECT control.protect('app.chat_provenance'),control.guard('app.chat_provenance');
CREATE INDEX chat_evidence ON app.chat_provenance(wid,task_id);
CREATE INDEX transcript_link ON app.transcript(wid,source_key);
CREATE INDEX chat_legacy_task ON app.agent_topic_inputs(wid,task_id);
