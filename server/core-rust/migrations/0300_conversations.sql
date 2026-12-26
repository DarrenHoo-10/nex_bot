-- Imported positions are assigned by 0010. For an empty new workspace,
-- serialize initialization once before its first business insert.
CREATE FUNCTION app.chat_position() RETURNS trigger LANGUAGE plpgsql
SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
BEGIN
  IF NOT app.importing(NEW.wid) AND NOT EXISTS (
    SELECT FROM control.legacy_sequence WHERE wid=NEW.wid AND target=TG_RELID
  ) THEN
    PERFORM control.check_writer(NEW.wid);
    PERFORM pg_advisory_xact_lock(hashtextextended(NEW.wid::text||':'||TG_RELID::text,0));
    IF NOT EXISTS (SELECT FROM control.legacy_sequence WHERE wid=NEW.wid AND target=TG_RELID) THEN
      PERFORM control.init_legacy_seq(NEW.wid,TG_RELID);
    END IF;
  END IF;
  RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION app.chat_position() FROM PUBLIC;

-- Extend shared identities, retaining the old workspace key for public rows.
-- A reference without a legacy workspace (e.g. an FK seed) isn't published.
CREATE TABLE app.a2a_messages (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  call_id text NOT NULL,
  parent_task_id text NOT NULL,
  sender_bot_id text NOT NULL,
  receiver_bot_id text NOT NULL,
  child_conversation_id text NOT NULL,
  child_task_id text NOT NULL,
  root_task_id text NOT NULL,
  depth bigint NOT NULL CHECK(depth BETWEEN 1 AND 3),
  status text NOT NULL CHECK(status IN ('queued','running','succeeded','failed','cancelled')),
  payload text NOT NULL,
  result text,
  created_at bigint NOT NULL,
  finished_at bigint,
  PRIMARY KEY(wid, id),
  UNIQUE(wid, call_id),
  UNIQUE(wid, child_conversation_id),
  UNIQUE(wid, child_task_id)
);
SELECT control.protect('app.a2a_messages'), control.guard('app.a2a_messages');

ALTER TABLE app.inbox
  ADD COLUMN workspace_id text NOT NULL DEFAULT '';
CREATE TRIGGER inbox_insert AFTER INSERT ON app.inbox FOR EACH ROW WHEN (NEW.workspace_id <> '') EXECUTE FUNCTION app.state_event();
CREATE TRIGGER inbox_state AFTER UPDATE OR DELETE ON app.inbox FOR EACH ROW EXECUTE FUNCTION app.state_event();

CREATE TABLE app.agent_input_receipts (
  wid uuid NOT NULL REFERENCES control.workspace,
  bot_id text NOT NULL,
  client_message_id text NOT NULL,
  request_hash text NOT NULL,
  task_id text NOT NULL,
  conversation_id text NOT NULL,
  PRIMARY KEY(wid, bot_id, client_message_id)
);
SELECT control.protect('app.agent_input_receipts'), control.guard('app.agent_input_receipts');

CREATE TABLE app.agent_journal (
  wid uuid NOT NULL REFERENCES control.workspace,
  task_id text NOT NULL,
  bot_id text NOT NULL,
  objective text NOT NULL,
  result text NOT NULL,
  created_at bigint NOT NULL,
  PRIMARY KEY(wid, task_id)
);
SELECT control.protect('app.agent_journal'), control.guard('app.agent_journal');

ALTER TABLE app.message
  ADD COLUMN workspace_id text NOT NULL DEFAULT '',
  ADD COLUMN legacy_seq bigint NOT NULL;
CREATE UNIQUE INDEX message_legacy ON app.message(wid,legacy_seq);
CREATE TRIGGER ensure_position BEFORE INSERT ON app.message FOR EACH ROW EXECUTE FUNCTION app.chat_position();
CREATE TRIGGER legacy BEFORE INSERT OR UPDATE OF legacy_seq ON app.message FOR EACH ROW EXECUTE FUNCTION control.assign_legacy_seq();
CREATE TRIGGER message_insert AFTER INSERT ON app.message FOR EACH ROW WHEN (NEW.workspace_id <> '') EXECUTE FUNCTION app.state_event();
CREATE TRIGGER message_state AFTER UPDATE OR DELETE ON app.message FOR EACH ROW EXECUTE FUNCTION app.state_event();

CREATE TABLE app.agent_topic_children (
  wid uuid NOT NULL REFERENCES control.workspace,
  conversation_id text NOT NULL,
  root_conversation_id text NOT NULL,
  PRIMARY KEY(wid, conversation_id)
);
SELECT control.protect('app.agent_topic_children'), control.guard('app.agent_topic_children');

CREATE TABLE app.agent_topic_edits (
  wid uuid NOT NULL REFERENCES control.workspace,
  bot_id text NOT NULL,
  client_id text NOT NULL,
  request_hash text NOT NULL,
  PRIMARY KEY(wid, bot_id, client_id)
);
SELECT control.protect('app.agent_topic_edits'), control.guard('app.agent_topic_edits');

CREATE TABLE app.agent_topic_inputs (
  wid uuid NOT NULL REFERENCES control.workspace,
  legacy_seq bigint NOT NULL,
  bot_id text NOT NULL,
  client_id text NOT NULL,
  request_hash text NOT NULL,
  conversation_id text NOT NULL,
  message_id text NOT NULL,
  content text NOT NULL,
  session_id text NOT NULL,
  task_id text,
  status text NOT NULL CHECK(status IN ('pending','accepted','cancelled')),
  model_selection_json text,
  PRIMARY KEY(wid, legacy_seq),
  UNIQUE(wid, bot_id,client_id)
);
SELECT control.protect('app.agent_topic_inputs'), control.guard('app.agent_topic_inputs');
CREATE TRIGGER ensure_position BEFORE INSERT ON app.agent_topic_inputs FOR EACH ROW EXECUTE FUNCTION app.chat_position();
CREATE TRIGGER legacy BEFORE INSERT OR UPDATE OF legacy_seq ON app.agent_topic_inputs FOR EACH ROW EXECUTE FUNCTION control.assign_legacy_seq();
CREATE TRIGGER agent_topic_inputs_state AFTER INSERT OR UPDATE OR DELETE ON app.agent_topic_inputs FOR EACH ROW EXECUTE FUNCTION app.state_event();

CREATE TABLE app.agent_topics (
  wid uuid NOT NULL REFERENCES control.workspace,
  conversation_id text NOT NULL,
  bot_id text NOT NULL,
  audience text NOT NULL CHECK(audience IN ('private','public')),
  source_context text NOT NULL,
  read_seq bigint NOT NULL DEFAULT 0,
  created_at bigint NOT NULL,
  PRIMARY KEY(wid, conversation_id)
);
SELECT control.protect('app.agent_topics'), control.guard('app.agent_topics');
CREATE TRIGGER agent_topics_state AFTER INSERT OR UPDATE OR DELETE ON app.agent_topics FOR EACH ROW EXECUTE FUNCTION app.state_event();

CREATE TABLE app.assistant_conversations (
  wid uuid NOT NULL REFERENCES control.workspace,
  bot_id text NOT NULL,
  conversation_id text NOT NULL,
  PRIMARY KEY(wid, bot_id)
);
SELECT control.protect('app.assistant_conversations'), control.guard('app.assistant_conversations');

CREATE TABLE app.conversation_inputs (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  workspace_id text NOT NULL,
  owner_user_id text NOT NULL,
  bot_id text NOT NULL,
  conversation_id text NOT NULL,
  task_id text NOT NULL,
  sender_session_id text NOT NULL,
  client_message_id text NOT NULL,
  input_seq bigint NOT NULL CHECK (input_seq > 0),
  input_kind text NOT NULL CHECK (input_kind IN ('start','steer','supplement')),
  content_json text NOT NULL CHECK (content_json IS JSON),
  request_hash text NOT NULL CHECK (length(request_hash) = 64),
  status text NOT NULL CHECK (status IN ('accepted','discarded')),
  discarded_reason text,
  created_at bigint NOT NULL,
  PRIMARY KEY(wid, id),
  UNIQUE (wid, conversation_id, owner_user_id, client_message_id),
  UNIQUE (wid, conversation_id, input_seq),
  UNIQUE (wid, id, workspace_id, owner_user_id, conversation_id, bot_id),
  CHECK (status != 'discarded' OR discarded_reason IS NOT NULL)
);
SELECT control.protect('app.conversation_inputs'), control.guard('app.conversation_inputs');

CREATE TABLE app.conversation_note_counters (
  wid uuid NOT NULL REFERENCES control.workspace,
  conversation_id text NOT NULL,
  bot_id text NOT NULL,
  next_seq bigint NOT NULL CHECK(next_seq >= 1),
  PRIMARY KEY(wid, conversation_id)
);
SELECT control.protect('app.conversation_note_counters'), control.guard('app.conversation_note_counters');

CREATE TABLE app.conversation_note_item_history (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  conversation_id text NOT NULL,
  item_id text NOT NULL,
  bot_id text NOT NULL,
  kind text NOT NULL CHECK(kind IN ('rule','open','fact')),
  text text NOT NULL,
  source text,
  task_id text NOT NULL,
  edited_by_task_id text NOT NULL,
  created_at bigint NOT NULL,
  archived_at bigint NOT NULL,
  PRIMARY KEY(wid, id)
);
SELECT control.protect('app.conversation_note_item_history'), control.guard('app.conversation_note_item_history');

CREATE TABLE app.conversation_note_items (
  wid uuid NOT NULL REFERENCES control.workspace,
  conversation_id text NOT NULL,
  id text NOT NULL,
  seq bigint NOT NULL CHECK(seq > 0),
  bot_id text NOT NULL,
  kind text NOT NULL CHECK(kind IN ('rule','open','fact')),
  text text NOT NULL,
  source text,
  task_id text NOT NULL,
  created_at bigint NOT NULL,
  updated_at bigint NOT NULL,
  deleted_at bigint,
  delete_reason text,
  deleted_by_task_id text,
  delete_source text,
  PRIMARY KEY(wid, conversation_id, id),
  UNIQUE (wid, conversation_id, seq)
);
SELECT control.protect('app.conversation_note_items'), control.guard('app.conversation_note_items');

ALTER TABLE app.conversations
  ADD COLUMN workspace_id text NOT NULL DEFAULT '',
  ADD COLUMN title text NOT NULL DEFAULT '',
  ADD COLUMN legacy_thread_id text,
  ADD COLUMN created_at bigint NOT NULL DEFAULT 1,
  ADD COLUMN version bigint NOT NULL DEFAULT 1 CHECK (version > 0),
  ADD COLUMN legacy_seq bigint NOT NULL;
CREATE UNIQUE INDEX conversations_legacy ON app.conversations(wid,legacy_seq);
CREATE TRIGGER ensure_position BEFORE INSERT ON app.conversations FOR EACH ROW EXECUTE FUNCTION app.chat_position();
CREATE TRIGGER legacy BEFORE INSERT OR UPDATE OF legacy_seq ON app.conversations FOR EACH ROW EXECUTE FUNCTION control.assign_legacy_seq();

CREATE TABLE app.message_deletion_jobs (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  bot_id text,
  group_id text,
  message_ids text NOT NULL CHECK(message_ids IS JSON),
  cursor bigint NOT NULL DEFAULT 0,
  document_cursor bigint NOT NULL DEFAULT 0,
  ledger_cursor bigint NOT NULL DEFAULT 0,
  created_at bigint NOT NULL,
  next_attempt bigint NOT NULL DEFAULT 0,
  attempts bigint NOT NULL DEFAULT 0,
  completed_at bigint,
  PRIMARY KEY(wid, id),
  CHECK((bot_id IS NULL) != (group_id IS NULL))
);
SELECT control.protect('app.message_deletion_jobs'), control.guard('app.message_deletion_jobs');

CREATE TABLE app.message_forward_receipts (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  request_hash text NOT NULL,
  PRIMARY KEY(wid, id)
);
SELECT control.protect('app.message_forward_receipts'), control.guard('app.message_forward_receipts');

CREATE TABLE app.transcript (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  conversation_id text NOT NULL,
  task_id text,
  role text NOT NULL CHECK(role IN ('user','assistant','system','tool')),
  content text NOT NULL,
  source_key text NOT NULL,
  created_at bigint NOT NULL,
  stream_progress text,
  legacy_seq bigint NOT NULL,
  PRIMARY KEY(wid, id),
  UNIQUE(wid, source_key)
);
SELECT control.protect('app.transcript'), control.guard('app.transcript');
CREATE UNIQUE INDEX transcript_legacy ON app.transcript(wid,legacy_seq);
CREATE TRIGGER ensure_position BEFORE INSERT ON app.transcript FOR EACH ROW EXECUTE FUNCTION app.chat_position();
CREATE TRIGGER legacy BEFORE INSERT OR UPDATE OF legacy_seq ON app.transcript FOR EACH ROW EXECUTE FUNCTION control.assign_legacy_seq();


CREATE UNIQUE INDEX conversation_thread ON app.conversations(wid,legacy_thread_id);
CREATE INDEX conversation_owner ON app.conversations(wid,bot_id,created_at,legacy_seq);
CREATE INDEX message_history ON app.transcript(wid,conversation_id,created_at,legacy_seq);
CREATE INDEX message_task ON app.message(wid,task_id);
CREATE INDEX message_page ON app.message(wid,bot_id,conversation_id,seq) WHERE deleted_ms IS NULL;
CREATE INDEX pending_position ON app.agent_topic_inputs(wid,conversation_id,legacy_seq) WHERE status='pending';
CREATE UNIQUE INDEX topic_message ON app.agent_topic_inputs(wid,message_id);
CREATE INDEX topic_roots ON app.agent_topic_children(wid,root_conversation_id);
CREATE INDEX conversation_task_inputs ON app.conversation_inputs(wid,task_id,input_seq);
CREATE INDEX pending_removals ON app.message_deletion_jobs(wid,next_attempt) WHERE completed_at IS NULL;
CREATE INDEX chat_delegations ON app.a2a_messages(wid,parent_task_id);

ALTER TABLE app.assistant_conversations ADD FOREIGN KEY(wid,conversation_id,bot_id) REFERENCES app.conversations(wid,id,bot_id);
ALTER TABLE app.transcript ADD FOREIGN KEY(wid,conversation_id) REFERENCES app.conversations(wid,id);
ALTER TABLE app.agent_topics ADD FOREIGN KEY(wid,conversation_id,bot_id) REFERENCES app.conversations(wid,id,bot_id);
ALTER TABLE app.agent_topic_inputs ADD FOREIGN KEY(wid,conversation_id) REFERENCES app.agent_topics(wid,conversation_id),
 ADD FOREIGN KEY(wid,message_id,bot_id) REFERENCES app.message(wid,id,bot_id);
ALTER TABLE app.agent_topic_children ADD FOREIGN KEY(wid,conversation_id) REFERENCES app.conversations(wid,id),
 ADD FOREIGN KEY(wid,root_conversation_id) REFERENCES app.conversations(wid,id);
ALTER TABLE app.conversation_inputs ADD FOREIGN KEY(wid,task_id,conversation_id) REFERENCES app.tasks(wid,id,conversation_id);
ALTER TABLE app.conversation_note_item_history ADD FOREIGN KEY(wid,conversation_id,item_id)
 REFERENCES app.conversation_note_items(wid,conversation_id,id) ON DELETE CASCADE;
ALTER TABLE app.agent_input_receipts ADD FOREIGN KEY(wid,bot_id) REFERENCES app.inbox(wid,bot_id),
 ADD FOREIGN KEY(wid,task_id,conversation_id) REFERENCES app.tasks(wid,id,conversation_id);

CREATE TRIGGER chat_private AFTER UPDATE OF content ON app.message FOR EACH ROW
 WHEN (OLD.content IS DISTINCT FROM NEW.content) EXECUTE FUNCTION app.privacy_event();
CREATE TRIGGER chat_removed AFTER UPDATE OF content,deleted_ms ON app.message FOR EACH ROW
 WHEN ((OLD.deleted_ms IS NULL AND NEW.deleted_ms IS NOT NULL) OR
   (NEW.content IN ('[已遗忘]','[已替换]') AND NEW.content<>OLD.content)) EXECUTE FUNCTION app.removed_event('agent');
CREATE TRIGGER chat_deleted AFTER DELETE ON app.message FOR EACH ROW EXECUTE FUNCTION app.removed_event('agent');

-- Accepted text can only be erased, never edited or restored. Identity and
-- digest are immutable even when forgetting.
CREATE TRIGGER accepted_identity BEFORE UPDATE ON app.conversation_inputs FOR EACH ROW
 WHEN ((NEW.request_hash,NEW.client_message_id,NEW.input_seq,NEW.task_id,NEW.input_kind,NEW.conversation_id,NEW.bot_id)
   IS DISTINCT FROM (OLD.request_hash,OLD.client_message_id,OLD.input_seq,OLD.task_id,OLD.input_kind,OLD.conversation_id,OLD.bot_id)
   OR (NEW.content_json<>OLD.content_json AND
       NOT (NEW.status='discarded' AND NEW.discarded_reason='privacy' AND NEW.content_json='{}')))
 EXECUTE FUNCTION app.immutable();
-- Integration FKs: sender_session_id / session_id -> D02 user_sessions,
-- a2a_messages.call_id -> D08 tool_calls, message_deletion_jobs.group_id -> D13 native_groups.
