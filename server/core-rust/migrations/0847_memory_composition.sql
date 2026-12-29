-- D07 still fences every task for chat, tools, credentials and delivery.
-- Only an ordinary message deletion can start a document-only review.
-- Existing and imported fences have no such permission.
ALTER TABLE app.memory_forgotten_tasks ADD COLUMN ordinary_deletion boolean NOT NULL DEFAULT false;

ALTER TABLE app.message ADD COLUMN archive_redaction text;
ALTER TABLE app.memory_deletion_reviews
  ADD COLUMN routed boolean NOT NULL DEFAULT false,
  ADD COLUMN shared_only boolean NOT NULL DEFAULT false,
  ADD COLUMN check_at bigint NOT NULL DEFAULT 0,
  ADD COLUMN deferred_documents bigint[] NOT NULL DEFAULT '{}';

CREATE INDEX memory_review_unrouted ON app.memory_deletion_reviews(wid,created_at,id) WHERE NOT routed;
CREATE INDEX memory_review_maintenance ON app.memory_deletion_reviews(wid,check_at,created_at,id) WHERE routed;
-- D06 freezes updates to an archived bot's rows. A receipt records the
-- handoff without changing its local review, even when no model is enabled.
CREATE TABLE app.memory_archived_routes (
    wid uuid NOT NULL,
    review_id text NOT NULL,
    PRIMARY KEY(wid,review_id),
    FOREIGN KEY(wid,review_id) REFERENCES app.memory_deletion_reviews(wid,id) ON DELETE CASCADE
);
SELECT control.protect('app.memory_archived_routes'),control.guard('app.memory_archived_routes');

CREATE TABLE app.memory_document_reviews (
  wid uuid NOT NULL,
  document_id text NOT NULL,
  task_id text NOT NULL,
  call_id text NOT NULL,
  version bigint NOT NULL,
  content_hash text NOT NULL,
  kept boolean NOT NULL DEFAULT false,
  PRIMARY KEY (wid,document_id),
  FOREIGN KEY (wid,document_id) REFERENCES app.memory_documents(wid,id) ON DELETE CASCADE
);
SELECT control.protect('app.memory_document_reviews'),control.guard('app.memory_document_reviews');
CREATE INDEX memory_review_task ON app.memory_document_reviews(wid,task_id);
CREATE INDEX memory_history_source ON app.memory_write_receipts(wid,memory_document_id);
CREATE INDEX memory_document_call ON app.memory_documents(wid,(source_json::jsonb->>'callId'))
 WHERE status='active' AND source_json::jsonb->>'callId' IS NOT NULL;

-- Freeze the exact version once at the first fence, before the tool result
-- can be scrubbed. A later writer cannot reassign an old decision.
CREATE FUNCTION app.memory_freeze_documents() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NOT EXISTS(SELECT FROM fenced WHERE ordinary_deletion) THEN RETURN NULL; END IF;
 INSERT INTO app.memory_document_reviews(wid,document_id,task_id,call_id,version,content_hash)
 SELECT d.wid,d.id,t.task_id,t.id,d.version,d.content_hash
 FROM fenced f JOIN app.tool_calls t ON t.wid=f.wid AND t.task_id=f.task_id
 JOIN app.memory_documents d ON d.wid=t.wid AND d.source_json::jsonb->>'callId'=t.id
 WHERE f.wid=app.current_wid() AND f.ordinary_deletion AND d.status='active'
   AND d.owner_user_id=t.owner_user_id AND d.workspace_id=t.workspace_id
   AND (d.scope='workspace' OR d.bot_id=t.bot_id)
   AND NOT EXISTS(SELECT FROM app.group_task_origins g WHERE g.wid=f.wid AND g.task_id=f.task_id AND g.execution=1)
   AND NOT EXISTS(SELECT FROM app.group_conversations g WHERE g.wid=f.wid AND g.conversation_id=t.conversation_id)
 ON CONFLICT (wid,document_id) DO UPDATE SET
   task_id=excluded.task_id,call_id=excluded.call_id,version=excluded.version,
   content_hash=excluded.content_hash,kept=false;
 RETURN NULL;
END $$;
REVOKE EXECUTE ON FUNCTION app.memory_freeze_documents() FROM PUBLIC;
CREATE TRIGGER memory_freeze_documents AFTER INSERT ON app.memory_forgotten_tasks
 REFERENCING NEW TABLE AS fenced FOR EACH STATEMENT EXECUTE FUNCTION app.memory_freeze_documents();

-- D08 marks are input coordinates, including those imported from SQLite.
-- Only a run which actually opened with the marked input may consume one.
ALTER TABLE app.conversation_topic_marks ADD COLUMN opening_run text;

-- Explicit D27 message archive requests use a different sequence entirely.
-- Freeze the upper bound and keep only identifiers, never message bodies.
CREATE TABLE app.memory_episode_requests (
 wid uuid NOT NULL, conversation_id text NOT NULL,
 request_id uuid NOT NULL DEFAULT gen_random_uuid(),
 through_seq bigint NOT NULL, scan_seq bigint NOT NULL DEFAULT 0,
 created_at bigint NOT NULL,
 PRIMARY KEY(wid,conversation_id),
 FOREIGN KEY(wid,conversation_id) REFERENCES app.conversations(wid,id) ON DELETE CASCADE,
 CHECK (scan_seq >= 0 AND through_seq > scan_seq)
);
SELECT control.protect('app.memory_episode_requests'),control.guard('app.memory_episode_requests');

-- Server-owned provenance, independent of the model's optional refs.
-- Legacy and message-based archives have no exceptions to the time fence.
ALTER TABLE app.conversation_episodes
 ADD COLUMN archive_events text[] NOT NULL DEFAULT '{}',
 ADD COLUMN archive_omissions jsonb NOT NULL DEFAULT '{}';

-- One local-model attempt per committed D26 flight. Never store inputs.
-- Only an authenticated, encrypted answer can be replayed after a restart.
CREATE TABLE app.memory_model_results (
    wid uuid NOT NULL REFERENCES control.workspace,
    request text NOT NULL,
    attempt bigint NOT NULL,
    author text NOT NULL,
    config bigint NOT NULL,
    privacy bigint NOT NULL,
    status text NOT NULL CHECK(status IN ('queued','sending','ready','failed','dropped','unknown')),
    reply text,
    PRIMARY KEY(wid,request,attempt),
    CHECK((status='ready')=(reply IS NOT NULL))
);
SELECT control.protect('app.memory_model_results'),control.guard('app.memory_model_results');
CREATE INDEX memory_model_due ON app.memory_model_results(wid,attempt,request) WHERE status='queued';
