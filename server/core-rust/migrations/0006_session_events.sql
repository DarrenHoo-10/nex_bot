CREATE TABLE app.session_event (
  wid uuid, conversation_id text, seq bigint CHECK(seq>=0),
  event_id text NOT NULL CHECK(event_id<>''), parent_id text,
  schema_version integer NOT NULL CHECK(schema_version=1),
  kind text NOT NULL CHECK(kind IN ('session_start','input','assistant','tool_request','tool_result',
    'summary','branch','handover','redaction')),
  payload jsonb NOT NULL, source_ref text, created_ms bigint NOT NULL,
  PRIMARY KEY(wid,conversation_id,seq), UNIQUE(wid,conversation_id,event_id),
  FOREIGN KEY(wid,conversation_id) REFERENCES app.conversations(wid,id),
  FOREIGN KEY(wid,conversation_id,parent_id) REFERENCES app.session_event(wid,conversation_id,event_id)
    DEFERRABLE INITIALLY DEFERRED,
  CHECK(parent_id IS DISTINCT FROM event_id)
);
CREATE UNIQUE INDEX session_origin ON app.session_event(wid,conversation_id,source_ref) WHERE source_ref IS NOT NULL;
CREATE TABLE app.session_branch (
  wid uuid, conversation_id text, branch_id text, base_id text NOT NULL, head_id text NOT NULL,
  PRIMARY KEY(wid,conversation_id,branch_id),
  FOREIGN KEY(wid,conversation_id,base_id) REFERENCES app.session_event(wid,conversation_id,event_id),
  FOREIGN KEY(wid,conversation_id,head_id) REFERENCES app.session_event(wid,conversation_id,event_id)
);
CREATE TABLE app.session_checkpoint (
  wid uuid, conversation_id text, through bigint, branch_head text NOT NULL,
  summary_id text, model text NOT NULL, pending_input_ids text[] NOT NULL,
  PRIMARY KEY(wid,conversation_id,through),
  FOREIGN KEY(wid,conversation_id,through) REFERENCES app.session_event(wid,conversation_id,seq),
  FOREIGN KEY(wid,conversation_id,branch_head) REFERENCES app.session_event(wid,conversation_id,event_id),
  FOREIGN KEY(wid,conversation_id,summary_id) REFERENCES app.session_event(wid,conversation_id,event_id)
);
CREATE TABLE app.pending_tool (
  wid uuid, conversation_id text, through bigint, call_id text, event_id text NOT NULL,
  PRIMARY KEY(wid,conversation_id,through,call_id),
  FOREIGN KEY(wid,conversation_id,through) REFERENCES app.session_checkpoint(wid,conversation_id,through) ON DELETE CASCADE,
  FOREIGN KEY(wid,conversation_id,event_id) REFERENCES app.session_event(wid,conversation_id,event_id)
);
DO $$
DECLARE t regclass;
BEGIN
  FOREACH t IN ARRAY ARRAY['app.session_event','app.session_branch','app.session_checkpoint','app.pending_tool']::regclass[]
  LOOP PERFORM control.protect(t); PERFORM control.guard(t); END LOOP;
END $$;
