-- D06 extends the existing RLS-protected identity anchor in 0002.
-- Deferred for integration: (wid,workspace_id,owner_user_id) -> memberships,
-- (wid,model_connection_id,workspace_id,owner_user_id) -> model_connections.
ALTER TABLE app.bots
    ADD COLUMN workspace_id text NOT NULL CHECK(workspace_id='personal'),
    ADD COLUMN name text NOT NULL DEFAULT '',
    ADD COLUMN instructions text NOT NULL DEFAULT '',
    ADD COLUMN model_connection_id text,
    ADD COLUMN model_id text,
    ADD COLUMN legacy_id text,
    ADD COLUMN created_at bigint NOT NULL DEFAULT 0,
    ADD COLUMN version bigint NOT NULL DEFAULT 1 CHECK(version>0),
    ADD COLUMN memory_epoch bigint NOT NULL DEFAULT 0,
    ADD COLUMN legacy_seq bigint NOT NULL,
    ADD UNIQUE(wid,legacy_seq), ADD UNIQUE(wid,legacy_id),
    ADD UNIQUE(wid,id,workspace_id,owner_user_id);
SELECT control.attach_legacy_seq('app.bots','legacy_seq');
CREATE TRIGGER bots_state AFTER INSERT OR UPDATE OR DELETE ON app.bots FOR EACH ROW EXECUTE FUNCTION app.state_event();
CREATE TRIGGER bots_deleted AFTER UPDATE OF status ON app.bots FOR EACH ROW
    WHEN (OLD.status <> 'deleted' AND NEW.status='deleted') EXECUTE FUNCTION app.privacy_event();

CREATE TABLE app.agent_bootstrap (
  wid uuid NOT NULL REFERENCES control.workspace,
  id bigint NOT NULL,
  completed_at bigint NOT NULL,
  PRIMARY KEY (wid,id),
  CHECK(id=1)
);
SELECT control.protect('app.agent_bootstrap'), control.guard('app.agent_bootstrap');

CREATE TABLE app.agent_roles (
  wid uuid NOT NULL REFERENCES control.workspace,
  workspace_id text NOT NULL,
  owner_user_id text NOT NULL,
  role text NOT NULL,
  bot_id text NOT NULL,
  PRIMARY KEY (wid,workspace_id,owner_user_id,role),
  FOREIGN KEY(wid,bot_id) REFERENCES app.bots(wid,id) DEFERRABLE INITIALLY DEFERRED
);
SELECT control.protect('app.agent_roles'), control.guard('app.agent_roles');

CREATE TABLE app.bot_appearance (
  wid uuid NOT NULL REFERENCES control.workspace,
  bot_id text NOT NULL,
  appearance_json text NOT NULL,
  version bigint NOT NULL DEFAULT 1,
  PRIMARY KEY (wid,bot_id),
  FOREIGN KEY(wid,bot_id) REFERENCES app.bots(wid,id) DEFERRABLE INITIALLY DEFERRED
);
SELECT control.protect('app.bot_appearance'), control.guard('app.bot_appearance');

CREATE TABLE app.bot_custom_avatars (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  workspace_id text NOT NULL,
  owner_user_id text NOT NULL,
  mime text NOT NULL,
  size bigint NOT NULL,
  ciphertext text NOT NULL,
  created_at bigint NOT NULL,
  PRIMARY KEY (wid,id)
);
SELECT control.protect('app.bot_custom_avatars'), control.guard('app.bot_custom_avatars');

CREATE TABLE app.bot_lifecycle_operations (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  preview_id text NOT NULL,
  bot_id text NOT NULL,
  created_at bigint NOT NULL,
  phase text NOT NULL DEFAULT 'done',
  replacement_id text,
  page_cursor text NOT NULL DEFAULT '',
  retry_at bigint NOT NULL DEFAULT 0,
  cleanup_step smallint NOT NULL DEFAULT 0 CHECK(cleanup_step>=0),
  PRIMARY KEY (wid,id),
  UNIQUE (wid,preview_id), UNIQUE (wid,replacement_id),
  FOREIGN KEY(wid,replacement_id) REFERENCES app.bots(wid,id) DEFERRABLE INITIALLY DEFERRED,
  FOREIGN KEY(wid,bot_id) REFERENCES app.bots(wid,id) DEFERRABLE INITIALLY DEFERRED
);
SELECT control.protect('app.bot_lifecycle_operations'), control.guard('app.bot_lifecycle_operations');

-- The journal is written before COMMIT. This row proves the commit.
CREATE TABLE app.bot_return_evidence(
    wid uuid REFERENCES control.workspace, operation_id text, cut_id uuid NOT NULL,
    cut_epoch bigint NOT NULL CHECK(cut_epoch>=0), action text NOT NULL CHECK(action IN ('archive','delete','reset_memory')),
    version bigint NOT NULL CHECK(version>0), PRIMARY KEY(wid,operation_id),
    FOREIGN KEY(wid,operation_id) REFERENCES app.bot_lifecycle_operations(wid,id)
);
SELECT control.protect('app.bot_return_evidence'),control.guard('app.bot_return_evidence');
CREATE TRIGGER preserve_bot_return BEFORE UPDATE OR DELETE ON app.bot_return_evidence FOR EACH ROW EXECUTE FUNCTION app.immutable();

CREATE TABLE app.bot_lifecycle_objects (
  wid uuid NOT NULL REFERENCES control.workspace,
  operation_id text NOT NULL,
  object_key text NOT NULL,
  -- Old rows still need an outbox entry. NULL once queued.
  enqueue_at bigint DEFAULT 0,
  PRIMARY KEY (wid,operation_id,object_key),
  FOREIGN KEY(wid,operation_id) REFERENCES app.bot_lifecycle_operations(wid,id) DEFERRABLE INITIALLY DEFERRED
);
SELECT control.protect('app.bot_lifecycle_objects'), control.guard('app.bot_lifecycle_objects');

CREATE TABLE app.bot_lifecycle_revisions (
  wid uuid NOT NULL REFERENCES control.workspace,
  bot_id text NOT NULL,
  revision bigint NOT NULL DEFAULT 0,
  PRIMARY KEY (wid,bot_id)
);
SELECT control.protect('app.bot_lifecycle_revisions'), control.guard('app.bot_lifecycle_revisions');

CREATE TABLE app.bot_policies (
  wid uuid NOT NULL REFERENCES control.workspace,
  bot_id text NOT NULL,
  workspace_id text NOT NULL,
  owner_user_id text NOT NULL,
  policy_json text NOT NULL,
  approval_mode text NOT NULL,
  version bigint NOT NULL DEFAULT 1,
  PRIMARY KEY (wid,bot_id),
  CHECK (version > 0 AND approval_mode IN ('ask','allow_scoped') AND policy_json IS JSON),
  FOREIGN KEY(wid,bot_id,workspace_id,owner_user_id) REFERENCES app.bots(wid,id,workspace_id,owner_user_id) DEFERRABLE INITIALLY DEFERRED
);
SELECT control.protect('app.bot_policies'), control.guard('app.bot_policies');
CREATE TRIGGER bot_policies_state AFTER INSERT OR UPDATE OR DELETE ON app.bot_policies FOR EACH ROW EXECUTE FUNCTION app.state_event();

CREATE TABLE app.bot_projects (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  workspace_id text NOT NULL,
  owner_user_id text NOT NULL,
  bot_id text NOT NULL,
  device_id text NOT NULL,
  cwd text NOT NULL,
  label text NOT NULL DEFAULT '',
  created_at bigint NOT NULL,
  PRIMARY KEY (wid,id),
  UNIQUE(wid,workspace_id,owner_user_id,device_id,cwd),
  FOREIGN KEY(wid,bot_id) REFERENCES app.bots(wid,id) DEFERRABLE INITIALLY DEFERRED
);
SELECT control.protect('app.bot_projects'), control.guard('app.bot_projects');

CREATE TABLE app.bot_public_profiles (
  wid uuid NOT NULL REFERENCES control.workspace,
  bot_id text NOT NULL,
  workspace_id text NOT NULL,
  owner_user_id text NOT NULL,
  expertise_json text NOT NULL DEFAULT '[]',
  PRIMARY KEY (wid,bot_id),
  CHECK(expertise_json IS JSON ARRAY),
  FOREIGN KEY(wid,bot_id,workspace_id,owner_user_id) REFERENCES app.bots(wid,id,workspace_id,owner_user_id) DEFERRABLE INITIALLY DEFERRED
);
SELECT control.protect('app.bot_public_profiles'), control.guard('app.bot_public_profiles');
CREATE TRIGGER bot_public_profiles_state AFTER INSERT OR UPDATE OR DELETE ON app.bot_public_profiles FOR EACH ROW EXECUTE FUNCTION app.state_event();

CREATE TABLE app.bot_skills (
  wid uuid NOT NULL REFERENCES control.workspace,
  bot_id text NOT NULL,
  id text NOT NULL,
  title text NOT NULL,
  content text NOT NULL,
  version bigint NOT NULL DEFAULT 1,
  PRIMARY KEY (wid,bot_id,id),
  FOREIGN KEY(wid,bot_id) REFERENCES app.bots(wid,id) DEFERRABLE INITIALLY DEFERRED
);
SELECT control.protect('app.bot_skills'), control.guard('app.bot_skills');

CREATE INDEX bot_return_cut ON app.bot_return_evidence(wid,cut_id,cut_epoch);
CREATE INDEX bot_object_waiters ON app.bot_lifecycle_objects(wid,object_key,operation_id);
CREATE INDEX bot_objects_due ON app.bot_lifecycle_objects(wid,enqueue_at,operation_id,object_key) WHERE enqueue_at IS NOT NULL;
CREATE INDEX bot_projects_bot ON app.bot_projects(wid,bot_id);
CREATE INDEX bot_custom_avatars_created ON app.bot_custom_avatars(wid,created_at DESC,id);
CREATE INDEX bot_lifecycle_pending ON app.bot_lifecycle_operations(wid,retry_at,created_at,id) WHERE phase<>'done';

-- A ticket is bound to the current writer boot, as in the Node in-memory map.
CREATE TABLE app.bot_previews(
    wid uuid REFERENCES control.workspace, id text, bot_id text NOT NULL, action text NOT NULL,
    revision text NOT NULL, owner_boot uuid NOT NULL, expires_at bigint NOT NULL,
    PRIMARY KEY(wid,id), FOREIGN KEY(wid,bot_id) REFERENCES app.bots(wid,id)
);
SELECT control.protect('app.bot_previews'), control.guard('app.bot_previews');
CREATE INDEX bot_preview_expiry ON app.bot_previews(wid,expires_at);

-- A live reference and a delete claim are mutually exclusive. Remote stores
-- must keep their own durable reservation until the corresponding result.
CREATE TABLE app.bot_avatar_objects(
  wid uuid REFERENCES control.workspace, avatar_id text, object_key text NOT NULL,
  PRIMARY KEY(wid,avatar_id), FOREIGN KEY(wid,avatar_id) REFERENCES app.bot_custom_avatars(wid,id)
);
SELECT control.protect('app.bot_avatar_objects'),control.guard('app.bot_avatar_objects');

-- One reservation per immutable key survives a crash between sending and
-- acknowledgement. A concurrent offload must not resurrect a reserved key.
CREATE TABLE app.bot_object_reservations (
    wid uuid REFERENCES control.workspace, object_key text, token text NOT NULL,
    PRIMARY KEY(wid,object_key)
);
SELECT control.protect('app.bot_object_reservations'),control.guard('app.bot_object_reservations');
CREATE TABLE app.bot_object_cleanup(
    wid uuid REFERENCES control.workspace, token text, object_key text NOT NULL,
    operation_id text, effect_key text NOT NULL, PRIMARY KEY(wid,token),
    checks integer NOT NULL DEFAULT 0 CHECK(checks BETWEEN 0 AND 8),
    check_at timestamptz DEFAULT '-infinity',
    retry_after timestamptz NOT NULL DEFAULT clock_timestamp()+interval '2 minutes',
    UNIQUE(wid,object_key), UNIQUE(wid,effect_key), FOREIGN KEY(wid,operation_id) REFERENCES app.bot_lifecycle_operations(wid,id)
);
SELECT control.protect('app.bot_object_cleanup'),control.guard('app.bot_object_cleanup');
-- An owner close is not evidence of a successful deletion. Preserve the
-- original unknown attempt and permanently retire only its immutable key.
CREATE TABLE app.bot_object_closures(
    wid uuid REFERENCES control.workspace, attempt_id uuid, object_key text NOT NULL,
    effect_key text NOT NULL, reason text NOT NULL CHECK(reason IN ('owner_closed','still_present')),
    actor text NOT NULL, closed_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY(wid,attempt_id), FOREIGN KEY(wid,effect_key) REFERENCES app.outbox(wid,effect_key)
);
CREATE UNIQUE INDEX bot_retired_object ON app.bot_object_closures(wid,object_key) WHERE reason='owner_closed';
SELECT control.protect('app.bot_object_closures'),control.guard('app.bot_object_closures');
CREATE TRIGGER preserve_bot_object_close BEFORE UPDATE OR DELETE ON app.bot_object_closures FOR EACH ROW EXECUTE FUNCTION app.immutable();
CREATE INDEX bot_cleanup_check ON app.bot_object_cleanup(wid,check_at,token) WHERE check_at IS NOT NULL;
CREATE INDEX bot_cleanup_operation ON app.bot_object_cleanup(wid,operation_id);
CREATE INDEX bot_reservation_token ON app.bot_object_reservations(wid,token);
CREATE INDEX bot_avatar_key ON app.bot_avatar_objects(wid,object_key);

-- KEY SHARE coexists with the child's FOR SHARE. The revision upsert
-- serializes increments. Preview and retirement take FOR UPDATE first. A message
-- queued behind a deletion cannot become part of an already confirmed purge.
CREATE FUNCTION app.bump_bot_scope() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
  w uuid:=app.current_wid();
  ids text[];
  assigned text;
  b record;
BEGIN
  IF app.importing(w) THEN RETURN NULL; END IF;
  IF TG_OP='UPDATE' THEN
    -- Keep the OLD/NEW pair for a reassignment. Updating an existing link
    -- during retirement is legal, adding a new one to a retired bot is not.
    ids:=ARRAY[OLD.bot_id];
    IF OLD.bot_id IS DISTINCT FROM NEW.bot_id THEN
      assigned:=NEW.bot_id;
      ids:=array_append(ids,assigned);
    END IF;
  ELSE
    -- Bulk inserts and deletes count every child, with one lock and one
    -- revision write per affected bot instead of one per history row.
    SELECT array_agg(bot_id) INTO ids FROM scope_rows WHERE bot_id IS NOT NULL;
  END IF;
  IF ids IS NULL THEN RETURN NULL; END IF;
  FOR b IN SELECT bot.id,bot.status,changes.delta
      FROM app.bots bot JOIN (
        SELECT id,count(*) AS delta FROM unnest(ids) AS touched(id) GROUP BY id
      ) changes ON changes.id=bot.id
      WHERE bot.wid=w ORDER BY bot.id FOR KEY SHARE OF bot LOOP
    IF b.status='active' THEN
      INSERT INTO app.bot_lifecycle_revisions AS r(wid,bot_id,revision) VALUES(w,b.id,b.delta)
        ON CONFLICT(wid,bot_id) DO UPDATE SET revision=r.revision+excluded.revision;
    ELSIF b.status IN ('deleted','archived') AND (TG_OP='INSERT' OR assigned=b.id) THEN
      RAISE EXCEPTION 'retired bot' USING ERRCODE='23514';
    END IF;
  END LOOP;
  RETURN NULL;
END $$;

-- The final migration attaches to tables installed by later domains.
-- D07 calls its agent_messages table app.message. D14 owns the separate
-- delete_bot_file_annotations trigger. Do not replace other domains' hooks.
CREATE FUNCTION control.attach_bot_scope() RETURNS void LANGUAGE plpgsql AS $$
DECLARE t text; rel regclass;
BEGIN
  FOREACH t IN ARRAY ARRAY['message','conversations','memory_documents','assistant_memories',
      'agent_routines','todos','tasks','chat_attachments','memory_bank_bindings','assistant_topics',
      'workspace_memories','kb_books','agent_jobs','job_splits','agent_topic_inputs',
      'agent_approval_rules','agent_approval_settings','archive_upload','agent_topics',
      'personal_connector_monitors','device_grants','external_bot_delegations','group_dispatch_waits'] LOOP
    rel:=to_regclass('app.'||t);
    IF rel IS NULL OR NOT EXISTS(SELECT FROM pg_attribute WHERE attrelid=rel AND attname='bot_id' AND NOT attisdropped) THEN
        CONTINUE;
    END IF;
    IF NOT EXISTS(SELECT FROM pg_trigger WHERE tgrelid=rel AND tgname='bot_scope_changed') THEN
        EXECUTE format('CREATE TRIGGER bot_scope_insert AFTER INSERT ON %s REFERENCING NEW TABLE AS scope_rows
              FOR EACH STATEMENT EXECUTE FUNCTION app.bump_bot_scope()',rel);
        EXECUTE format('CREATE TRIGGER bot_scope_delete AFTER DELETE ON %s REFERENCING OLD TABLE AS scope_rows
              FOR EACH STATEMENT EXECUTE FUNCTION app.bump_bot_scope()',rel);
        EXECUTE format('CREATE TRIGGER bot_scope_changed AFTER UPDATE ON %s
              FOR EACH ROW EXECUTE FUNCTION app.bump_bot_scope()',rel);
    END IF;
    IF (SELECT count(*) FROM pg_trigger WHERE tgrelid=rel AND tgenabled IN ('O','A')
        AND tgfoid='app.bump_bot_scope()'::regprocedure
        AND tgname IN ('bot_scope_insert','bot_scope_delete','bot_scope_changed')) <> 3 THEN
        RAISE EXCEPTION 'incomplete bot scope on %',rel;
    END IF;
  END LOOP;
END $$;
REVOKE ALL ON FUNCTION control.attach_bot_scope() FROM PUBLIC;
