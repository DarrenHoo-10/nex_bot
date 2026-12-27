CREATE TABLE app.group_defaults (
  wid uuid NOT NULL REFERENCES control.workspace,
  id bigint NOT NULL,
  rules text NOT NULL,
  version bigint NOT NULL,
  PRIMARY KEY(wid,id),
  CHECK(id=1)
);
CREATE TABLE app.native_groups (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  name text NOT NULL,
  rules text NOT NULL,
  version bigint NOT NULL,
  archived bigint NOT NULL,
  read_seq bigint NOT NULL,
  updated_at bigint NOT NULL,
  lead_bot_id text,
  dispatch_consent bigint,
  PRIMARY KEY(wid,id),
  CHECK(archived IN (0,1) AND dispatch_consent IN (0,1))
);
CREATE TABLE app.group_members (
  wid uuid NOT NULL REFERENCES control.workspace,
  group_id text NOT NULL,
  bot_id text NOT NULL,
  position bigint NOT NULL,
  manager bigint NOT NULL,
  PRIMARY KEY(wid,group_id,bot_id),
  FOREIGN KEY(wid,group_id) REFERENCES app.native_groups(wid,id) ON DELETE CASCADE
);
CREATE TABLE app.group_roots (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  used bigint NOT NULL,
  stopped bigint NOT NULL,
  session_id text NOT NULL,
  fallback_used bigint NOT NULL,
  PRIMARY KEY(wid,id),
  CHECK(used BETWEEN 0 AND 20)
);
CREATE TABLE app.group_messages (
  wid uuid NOT NULL REFERENCES control.workspace,
  seq bigint NOT NULL,
  id text NOT NULL,
  group_id text NOT NULL,
  root_id text NOT NULL,
  sender_id text,
  author text NOT NULL,
  content text NOT NULL,
  mentions text NOT NULL,
  quote_id text,
  route text NOT NULL,
  note text NOT NULL,
  snapshot text,
  rule_version bigint,
  defaults_version bigint,
  source_task text,
  created_at bigint NOT NULL,
  return_pending bigint NOT NULL,
  deleted_at bigint,
  PRIMARY KEY(wid,seq),
  UNIQUE(wid,id),FOREIGN KEY(wid,group_id) REFERENCES app.native_groups(wid,id) ON DELETE CASCADE,FOREIGN KEY(wid,root_id) REFERENCES app.group_roots(wid,id)
);
CREATE TABLE app.group_deliveries (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  group_id text NOT NULL,
  root_id text NOT NULL,
  message_id text NOT NULL,
  bot_id text NOT NULL,
  stage text NOT NULL,
  status text NOT NULL,
  detail text NOT NULL,
  task_id text,
  external_unread bigint NOT NULL,
  attempt bigint NOT NULL,
  dispatch_id text,
  dispatch_sent_at bigint,
  legacy_seq bigint NOT NULL,
  UNIQUE(wid,legacy_seq),
  PRIMARY KEY(wid,id),
  UNIQUE(wid,message_id,bot_id,stage),UNIQUE(wid,task_id),FOREIGN KEY(wid,group_id) REFERENCES app.native_groups(wid,id) ON DELETE CASCADE,FOREIGN KEY(wid,root_id) REFERENCES app.group_roots(wid,id),FOREIGN KEY(wid,message_id) REFERENCES app.group_messages(wid,id) ON DELETE CASCADE
);
CREATE TABLE app.group_handoffs (
  wid uuid NOT NULL REFERENCES control.workspace,
  root_id text NOT NULL,
  sender text NOT NULL,
  recipient text NOT NULL,
  legacy_seq bigint NOT NULL,
  PRIMARY KEY(wid,legacy_seq),
  FOREIGN KEY(wid,root_id) REFERENCES app.group_roots(wid,id)
);
CREATE TABLE app.group_files (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  group_id text NOT NULL,
  message_id text,
  session_id text NOT NULL,
  name text NOT NULL,
  size bigint NOT NULL,
  mime text NOT NULL,
  ciphertext text NOT NULL,
  created_at bigint NOT NULL,
  legacy_seq bigint NOT NULL,
  UNIQUE(wid,legacy_seq),
  PRIMARY KEY(wid,id),
  FOREIGN KEY(wid,group_id) REFERENCES app.native_groups(wid,id) ON DELETE CASCADE,FOREIGN KEY(wid,message_id) REFERENCES app.group_messages(wid,id) ON DELETE CASCADE
);
CREATE TABLE app.group_task_origins (
  wid uuid NOT NULL REFERENCES control.workspace,
  task_id text NOT NULL,
  root_id text NOT NULL,
  group_id text NOT NULL,
  execution bigint NOT NULL,
  PRIMARY KEY(wid,task_id),
  FOREIGN KEY(wid,root_id) REFERENCES app.group_roots(wid,id)
);
CREATE TABLE app.group_receipts (
  wid uuid NOT NULL REFERENCES control.workspace,
  actor text NOT NULL,
  operation_id text NOT NULL,
  digest text NOT NULL,
  result text NOT NULL,
  PRIMARY KEY(wid,actor,operation_id)
);
CREATE TABLE app.group_projection_cleanup (
  wid uuid NOT NULL REFERENCES control.workspace,
  runtime_id text NOT NULL,
  PRIMARY KEY(wid,runtime_id)
);
CREATE TABLE app.group_conversations (
  wid uuid NOT NULL REFERENCES control.workspace,
  group_id text NOT NULL,
  bot_id text NOT NULL,
  conversation_id text NOT NULL,
  through_seq bigint NOT NULL,
  PRIMARY KEY(wid,group_id,bot_id),
  FOREIGN KEY(wid,group_id) REFERENCES app.native_groups(wid,id) ON DELETE CASCADE,UNIQUE(wid,conversation_id)
);
CREATE TABLE app.group_dispatch_waits (
  wid uuid NOT NULL REFERENCES control.workspace,
  group_id text NOT NULL,
  bot_id text NOT NULL,
  root_id text NOT NULL,
  message_id text NOT NULL,
  legacy_seq bigint NOT NULL,
  UNIQUE(wid,legacy_seq),
  PRIMARY KEY(wid,group_id,root_id),
  FOREIGN KEY(wid,group_id) REFERENCES app.native_groups(wid,id) ON DELETE CASCADE,FOREIGN KEY(wid,message_id) REFERENCES app.group_messages(wid,id) ON DELETE CASCADE
);
CREATE TABLE app.group_cli_sessions (
  wid uuid NOT NULL REFERENCES control.workspace,
  session_key text NOT NULL,
  group_id text NOT NULL,
  PRIMARY KEY(wid,session_key)
);
-- Keep the continuation past busy items and across the recovery → due transition.
CREATE TABLE app.group_drain (
  wid uuid PRIMARY KEY REFERENCES control.workspace,
  cleanup_after text,
  running_after bigint,
  queued_after bigint,
  recovering boolean NOT NULL
);
DO $$
DECLARE t regclass;
BEGIN
  PERFORM control.protect('app.group_drain');
  PERFORM control.guard('app.group_drain');
  FOREACH t IN ARRAY ARRAY['app.group_defaults','app.native_groups','app.group_members','app.group_roots','app.group_messages','app.group_deliveries','app.group_handoffs','app.group_files','app.group_task_origins','app.group_receipts','app.group_projection_cleanup','app.group_conversations','app.group_dispatch_waits','app.group_cli_sessions']::regclass[] LOOP
    PERFORM control.protect(t);
    PERFORM control.guard(t);
    EXECUTE format('CREATE TRIGGER groups_state AFTER INSERT OR UPDATE OR DELETE ON %s FOR EACH ROW EXECUTE FUNCTION app.state_event()',t);
  END LOOP;
END $$;
CREATE INDEX group_members_bot ON app.group_members(wid,bot_id,group_id);
CREATE INDEX group_history ON app.group_messages(wid,group_id,seq DESC);
CREATE INDEX group_root_messages ON app.group_messages(wid,root_id);
CREATE INDEX group_task_message ON app.group_messages(wid,source_task);
CREATE INDEX group_returns ON app.group_messages(wid,seq) WHERE return_pending=1;
CREATE INDEX group_queue_head ON app.group_deliveries(wid,group_id,bot_id,status,legacy_seq) WHERE status IN ('queued','running');
CREATE INDEX group_pending ON app.group_deliveries(wid,status,legacy_seq);
CREATE INDEX group_serial ON app.group_deliveries(wid,group_id,bot_id,status);
CREATE INDEX group_dispatch ON app.group_deliveries(wid,dispatch_id) WHERE dispatch_id IS NOT NULL;
CREATE INDEX group_direction ON app.group_handoffs(wid,root_id,sender,recipient);
CREATE INDEX group_file_message ON app.group_files(wid,message_id);
CREATE INDEX group_execution_scope ON app.group_task_origins(wid,group_id,execution);
CREATE INDEX group_cli_group ON app.group_cli_sessions(wid,group_id);
CREATE TRIGGER group_removed_update AFTER UPDATE OF deleted_at ON app.group_messages FOR EACH ROW
  WHEN (OLD.deleted_at IS NULL AND NEW.deleted_at IS NOT NULL) EXECUTE FUNCTION app.removed_event('group');
CREATE TRIGGER group_removed_delete AFTER DELETE ON app.group_messages FOR EACH ROW EXECUTE FUNCTION app.removed_event('group');
CREATE TRIGGER group_receipt_immutable BEFORE UPDATE OR DELETE ON app.group_receipts FOR EACH ROW EXECUTE FUNCTION app.immutable();

-- A local copy of the visibility boundary. D22 supplies the original joined_seq
-- for existing external memberships and updates its read cursor in the same write.
ALTER TABLE app.group_members ADD COLUMN external_join bigint DEFAULT -1;
CREATE FUNCTION app.group_join() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF app.importing(NEW.wid) THEN RETURN NEW; END IF;
  IF NEW.external_join>=0 THEN
    SELECT coalesce(max(seq),0) INTO NEW.external_join FROM app.group_messages WHERE wid=NEW.wid AND group_id=NEW.group_id;
    UPDATE app.native_groups SET dispatch_consent=NULL WHERE wid=NEW.wid AND id=NEW.group_id AND dispatch_consent=1;
  END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER group_external_join BEFORE INSERT ON app.group_members FOR EACH ROW EXECUTE FUNCTION app.group_join();
CREATE FUNCTION app.group_bot_inactive() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF app.importing(NEW.wid) THEN RETURN NULL; END IF;
  UPDATE app.native_groups g SET lead_bot_id=(SELECT m.bot_id FROM app.group_members m JOIN app.bots b ON b.wid=m.wid AND b.id=m.bot_id
    LEFT JOIN app.external_bots e ON e.wid=m.wid AND e.bot_id=m.bot_id
    WHERE m.wid=NEW.wid AND m.group_id=g.id AND b.status='active' ORDER BY (e.bot_id IS NOT NULL OR m.external_join>=0),m.position,m.bot_id LIMIT 1),version=version+1
    WHERE g.wid=NEW.wid AND g.lead_bot_id=NEW.id;
  UPDATE app.group_deliveries SET status='stopped' WHERE wid=NEW.wid AND bot_id=NEW.id AND status IN ('waiting','queued','running');
  RETURN NULL;
END $$;
CREATE TRIGGER group_bot_inactive AFTER UPDATE OF status ON app.bots FOR EACH ROW
  WHEN(OLD.status='active' AND NEW.status<>'active') EXECUTE FUNCTION app.group_bot_inactive();

-- Session labels outlive group deletion. Also expose a repository method for the
-- D25 receipt path when that table is installed later in the migration sequence.
CREATE FUNCTION app.group_cli_started() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF NOT app.importing(NEW.wid) AND NEW.group_id IS NOT NULL AND NEW.status='succeeded' AND NEW.session_key IS NOT NULL THEN
    INSERT INTO app.group_cli_sessions VALUES(NEW.wid,NEW.session_key,NEW.group_id) ON CONFLICT DO NOTHING;
    IF NOT FOUND AND NOT EXISTS (SELECT FROM app.group_cli_sessions
      WHERE wid=NEW.wid AND session_key=NEW.session_key AND group_id=NEW.group_id) THEN
      RAISE EXCEPTION 'CLI group mismatch' USING ERRCODE='23505';
    END IF;
  END IF;
  RETURN NULL;
END $$;
DO $$ BEGIN
 IF to_regclass('app.cli_agent_ops') IS NOT NULL THEN
   CREATE TRIGGER group_cli_started AFTER UPDATE OF session_key ON app.cli_agent_ops FOR EACH ROW EXECUTE FUNCTION app.group_cli_started();
 END IF;
END $$;
REVOKE EXECUTE ON FUNCTION app.group_join(),app.group_bot_inactive(),app.group_cli_started() FROM PUBLIC;

-- Pending cross-domain FKs, all scoped by wid:
-- native_groups.lead_bot_id and group_members.bot_id -> bots.id
-- group_conversations.bot_id -> bots.id and conversation_id -> conversations.id
-- D22 cursor join/leave and D23 dispatch decisions via transaction ports. Do not FK ext:* task ids or retained CLI labels.

-- D07 history keeps an indexed execution key even after group deletion.
CREATE TRIGGER chat_group_origin AFTER INSERT OR UPDATE OF task_id,execution ON app.group_task_origins
  FOR EACH ROW WHEN (NEW.execution=1) EXECUTE FUNCTION app.chat_track_execution();
CREATE TRIGGER chat_group_delivery AFTER INSERT OR UPDATE OF task_id ON app.group_deliveries
  FOR EACH ROW WHEN (NEW.task_id IS NOT NULL) EXECUTE FUNCTION app.chat_track_execution();
