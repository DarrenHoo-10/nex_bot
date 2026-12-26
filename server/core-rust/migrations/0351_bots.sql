-- D06 extends the existing RLS-protected identity anchor in 0002.
-- Deferred for integration: (wid,workspace_id,owner_user_id) -> memberships,
-- (wid,model_connection_id,workspace_id,owner_user_id) -> model_connections.
ALTER TABLE app.bots
    ADD COLUMN workspace_id text NOT NULL DEFAULT 'personal' CHECK(workspace_id='personal'),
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
  deferred_steps text[] NOT NULL DEFAULT '{}',
  PRIMARY KEY (wid,id),
  UNIQUE (wid,preview_id), UNIQUE (wid,replacement_id),
  FOREIGN KEY(wid,replacement_id) REFERENCES app.bots(wid,id) DEFERRABLE INITIALLY DEFERRED,
  FOREIGN KEY(wid,bot_id) REFERENCES app.bots(wid,id) DEFERRABLE INITIALLY DEFERRED
);
SELECT control.protect('app.bot_lifecycle_operations'), control.guard('app.bot_lifecycle_operations');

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

-- An active Bot's independent sessions take compatible KEY SHARE locks.
-- Stage increments by transaction, not in the shared revision row. The
-- first deferred event drains every Bot in a single deterministic order.
CREATE TABLE control.pending_bot_revision (
    xid xid8, wid uuid, bot_id text, delta bigint NOT NULL CHECK(delta>0),
    PRIMARY KEY(xid,wid,bot_id)
);
SELECT control.register_bot_table('control.pending_bot_revision','不适用','D06 事务内修订增量，提交时按 Bot 排序清空，不是业务引用。');

CREATE FUNCTION control.flush_bot_revisions() RETURNS trigger LANGUAGE plpgsql
SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
BEGIN
    IF NOT EXISTS(SELECT FROM control.pending_bot_revision
        WHERE xid=NEW.xid AND wid=NEW.wid AND bot_id=NEW.bot_id) THEN
        RETURN NULL;
    END IF;
    -- A state event can have been queued before or after a scope change.
    -- Take the same head lock first in both cases, never after a revision.
    IF EXISTS(SELECT FROM control.pending_sync WHERE xid=NEW.xid AND wid=NEW.wid) THEN
        PERFORM 1 FROM app.sync_head WHERE wid=NEW.wid FOR NO KEY UPDATE;
    END IF;
    WITH pending AS (
        DELETE FROM control.pending_bot_revision WHERE xid=NEW.xid AND wid=NEW.wid
        RETURNING wid,bot_id,delta
    )
    INSERT INTO app.bot_lifecycle_revisions AS r(wid,bot_id,revision)
        SELECT wid,bot_id,delta FROM pending ORDER BY bot_id
        ON CONFLICT(wid,bot_id) DO UPDATE SET revision=r.revision+excluded.revision;
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION control.flush_bot_revisions() FROM PUBLIC;
CREATE CONSTRAINT TRIGGER flush_bot_revisions AFTER INSERT ON control.pending_bot_revision
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION control.flush_bot_revisions();

-- Keep the retirement barrier synchronous. A writer behind a deletion
-- must observe the retired Bot before its statement can return.
CREATE FUNCTION app.bump_bot_scope() RETURNS trigger LANGUAGE plpgsql
SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE
  w uuid:=app.current_wid();
  ids text[];
  assigned text;
  unchanged text;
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
    ELSE
      unchanged:=NEW.bot_id;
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
    IF b.status='active' AND TG_ARGV[0]='revision' THEN
      INSERT INTO control.pending_bot_revision AS p(xid,wid,bot_id,delta)
        VALUES(pg_current_xact_id(),w,b.id,b.delta)
        ON CONFLICT(xid,wid,bot_id) DO UPDATE SET delta=p.delta+excluded.delta;
    ELSIF b.status IN ('deleted','archived') AND (TG_OP='INSERT' OR assigned=b.id OR
           (unchanged=b.id
            AND NOT EXISTS (SELECT FROM app.bot_lifecycle_operations
                WHERE wid=w AND bot_id=b.id AND phase<>'done'
                  AND id=current_setting('app.bot_cleanup_operation',true)))) THEN
      RAISE EXCEPTION 'retired bot' USING ERRCODE='23514';
    END IF;
  END LOOP;
  RETURN NULL;
END $$;

REVOKE ALL ON FUNCTION app.bump_bot_scope() FROM PUBLIC;

-- Initial ownership inventory. Later domains register in their own migrations.
SELECT control.register_bot_table('app.agent_approval_rules','清理','D09 清理规则、偏好，终止相关审批。');
SELECT control.register_bot_table('app.agent_approval_settings','清理','D09 清理规则、偏好，终止相关审批。');
SELECT control.register_bot_table('app.agent_input_receipts','保留','D07 保留幂等凭据，屏蔽已删目标的内容。');
SELECT control.register_bot_table('app.agent_jobs','清理','D12 清除私有任务、拆分和归档数据。');
SELECT control.register_bot_table('app.agent_journal','清理','D07 停止排队，清除独占内容与索引，不删除其他参与者的消息。');
SELECT control.register_bot_table('app.agent_model_settings','清理','D06/15 按 Bot 清除选择，保留共用连接及密钥。');
SELECT control.register_bot_table('app.agent_roles','清理','D06 删除专属行，重置记忆时转交新 Bot。头像仅在最后引用消失后清。');
SELECT control.register_bot_table('app.agent_routines','清理','D11 停用并软删除，停止未执行的 occurrence。');
SELECT control.register_bot_table('app.agent_task_links','清理','D08 停止运行时，清理检查点、召回及会话关联。');
SELECT control.register_bot_table('app.agent_topic_edits','清理','D07 停止排队，清除独占内容与索引，不删除其他参与者的消息。');
SELECT control.register_bot_table('app.agent_topic_inputs','清理','D07 停止排队，清除独占内容与索引，不删除其他参与者的消息。');
SELECT control.register_bot_table('app.agent_topics','清理','D07 停止排队，清除独占内容与索引，不删除其他参与者的消息。');
SELECT control.register_bot_table('app.archive_upload','清理','D14 撤回私有文件和标注，共享引用由 D14 复核，附件对象删除仅用 D14。');
SELECT control.register_bot_table('app.assistant_conversations','清理','D07 停止排队，清除独占内容与索引，不删除其他参与者的消息。');
SELECT control.register_bot_table('app.assistant_usage','保留','D15 保留去重与计量，不带原文。');
SELECT control.register_bot_table('app.attachment_revision','保留','D14 纯修订号，不代表可读权限。');
SELECT control.register_bot_table('app.bot_appearance','清理','D06 删除专属行，重置记忆时转交新 Bot。头像仅在最后引用消失后清。');
SELECT control.register_bot_table('app.bot_lifecycle_operations','保留','D06 操作重放、进度和历史修订，不能用作新授权。');
SELECT control.register_bot_table('app.bot_lifecycle_revisions','保留','D06 操作重放、进度和历史修订，不能用作新授权。');
SELECT control.register_bot_table('app.bot_policies','清理','D06 删除专属行，重置记忆时转交新 Bot。头像仅在最后引用消失后清。');
SELECT control.register_bot_table('app.bot_previews','清理','D06 票据本身不改变预览范围，只校验退役状态，过期回收。');
SELECT control.register_bot_table('app.bot_projects','清理','D06 删除专属行，重置记忆时转交新 Bot。头像仅在最后引用消失后清。');
SELECT control.register_bot_table('app.bot_public_profiles','清理','D06 删除专属行，重置记忆时转交新 Bot。头像仅在最后引用消失后清。');
SELECT control.register_bot_table('app.bot_skills','清理','D06 删除专属行，重置记忆时转交新 Bot。头像仅在最后引用消失后清。');
SELECT control.register_bot_table('app.chat_attachments','清理','D14 撤回私有文件和标注，共享引用由 D14 复核，附件对象删除仅用 D14。');
SELECT control.register_bot_table('app.chat_inbox','不适用','D07 只读视图，随基础表清除。');
SELECT control.register_bot_table('app.chat_visible','不适用','D07 只读视图，随基础表清除。');
SELECT control.register_bot_table('app.context_checkpoints','清理','D08 停止运行时，清理检查点、召回及会话关联。');
SELECT control.register_bot_table('app.conversation_handovers','清理','D07 停止排队，清除独占内容与索引，不删除其他参与者的消息。');
SELECT control.register_bot_table('app.conversation_inputs','清理','D07 停止排队，清除独占内容与索引，不删除其他参与者的消息。');
SELECT control.register_bot_table('app.conversation_note_counters','清理','D07 停止排队，清除独占内容与索引，不删除其他参与者的消息。');
SELECT control.register_bot_table('app.conversation_note_item_history','清理','D07 停止排队，清除独占内容与索引，不删除其他参与者的消息。');
SELECT control.register_bot_table('app.conversation_note_items','清理','D07 停止排队，清除独占内容与索引，不删除其他参与者的消息。');
SELECT control.register_bot_table('app.conversations','清理','D07 清除指针，停用会话，保留必需的外键锚点。');
SELECT control.register_bot_table('app.device_calls','保留','D04 结清或核对副作用，保留审计，禁止重放。');
SELECT control.register_bot_table('app.device_grants','清理','D04 撤销 Bot 授权，不删除设备。');
SELECT control.register_bot_table('app.external_bot_delegations','清理','D22 撤销令牌、停止唤醒，清除游标、配对与委托占位。');
SELECT control.register_bot_table('app.external_bot_group_cursors','清理','D22 撤销令牌、停止唤醒，清除游标、配对与委托占位。');
SELECT control.register_bot_table('app.external_bots','清理','D22 撤销令牌、停止唤醒，清除游标、配对与委托占位。');
SELECT control.register_bot_table('app.external_holds','清理','D22 撤销令牌、停止唤醒，清除游标、配对与委托占位。');
SELECT control.register_bot_table('app.external_wakes','保留','D22 停止重试，仅保留结果和防重证据。');
SELECT control.register_bot_table('app.file_annotations','清理','D14 撤回私有文件和标注，共享引用由 D14 复核，附件对象删除仅用 D14。');
SELECT control.register_bot_table('app.group_conversations','清理','D13 转交主持、停派、解绑，保留共用群及其他成员数据。');
SELECT control.register_bot_table('app.group_deliveries','保留','D13 停止投递、清空内容，仅保留防重放证据。');
SELECT control.register_bot_table('app.group_dispatch_waits','清理','D13 转交主持、停派、解绑，保留共用群及其他成员数据。');
SELECT control.register_bot_table('app.group_members','清理','D13 转交主持、停派、解绑，保留共用群及其他成员数据。');
SELECT control.register_bot_table('app.inbox','清理','D07 清除指针，停用会话，保留必需的外键锚点。');
SELECT control.register_bot_table('app.input_receipt','保留','D07 保留幂等凭据，屏蔽已删目标的内容。');
SELECT control.register_bot_table('app.job_archive_batches','清理','D12 清除私有任务、拆分和归档数据。');
SELECT control.register_bot_table('app.job_splits','清理','D12 清除私有任务、拆分和归档数据。');
SELECT control.register_bot_table('app.message','清理','D07 清空内容与附件，回执所需的已遗忘消息可保留占位。');
SELECT control.register_bot_table('app.message_deletion_jobs','清理','D07 结清删除任务，不得因取消遗留待删内容。');
SELECT control.register_bot_table('app.personal_connector_monitors','清理','D17 停监控并解除该助手关联。');
SELECT control.register_bot_table('app.runtime_input_deliveries','清理','D08 停止运行时，清理检查点、召回及会话关联。');
SELECT control.register_bot_table('app.runtime_sessions','清理','D08 停止运行时，清理检查点、召回及会话关联。');
SELECT control.register_bot_table('app.task_runs','保留','D08 终止或核对后保留必需审计和去重标识，清除敏感正文。');
SELECT control.register_bot_table('app.tasks','保留','D08 终止或核对后保留必需审计和去重标识，清除敏感正文。');
SELECT control.register_bot_table('app.todo_lifecycle_revisions','保留','D10 纯生命周期修订。');
SELECT control.register_bot_table('app.todos','清理','D10 解绑该 Bot，保留用户待办。');
SELECT control.register_bot_table('app.tool_calls','保留','D08 终止或核对后保留必需审计和去重标识，清除敏感正文。');

-- Tickets cannot invalidate themselves. Task state, including its completion,
-- changes the scope even though the audit row survives deletion.
UPDATE control.bot_table_policy SET scope_mode='guard' WHERE relation_name='app.bot_previews';
UPDATE control.bot_table_policy SET scope_mode='revision' WHERE relation_name='app.tasks';

CREATE FUNCTION control.attach_bot_scope() RETURNS void LANGUAGE plpgsql
SET search_path=pg_catalog,pg_temp AS $$
DECLARE
    missing text;
    item record;
    trig record;
    existing record;
BEGIN
    SELECT string_agg(n.nspname||'.'||c.relname, ', ' ORDER BY n.nspname,c.relname)
      INTO missing
      FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
      JOIN pg_attribute a ON a.attrelid=c.oid AND a.attname='bot_id' AND NOT a.attisdropped
      LEFT JOIN control.bot_table_policy p ON p.relation_name=n.nspname||'.'||c.relname
      WHERE n.nspname IN ('app','control') AND c.relkind IN ('r','p') AND p.relation_name IS NULL;
    IF missing IS NOT NULL THEN
        RAISE EXCEPTION 'unregistered bot_id tables: %',missing;
    END IF;
    -- PostgreSQL clones row triggers when the partitioned parent gains
    -- one. Visit ancestors first so a leaf never creates a conflicting
    -- UPDATE trigger. Plain INHERITS children own all three triggers.
    FOR item IN
        SELECT c.oid AS rel,p.scope_mode,i.inhparent AS parent_rel,c.relispartition,
                 pp.scope_mode AS parent_mode
          FROM control.bot_table_policy p
          JOIN pg_class c ON c.oid=to_regclass(p.relation_name)
          JOIN pg_attribute a ON a.attrelid=c.oid AND a.attname='bot_id' AND NOT a.attisdropped
          LEFT JOIN pg_inherits i ON i.inhrelid=c.oid AND EXISTS(
              SELECT FROM pg_attribute pa WHERE pa.attrelid=i.inhparent
               AND pa.attname='bot_id' AND NOT pa.attisdropped)
          LEFT JOIN control.bot_table_policy pp ON to_regclass(pp.relation_name)=i.inhparent
          WHERE c.relkind IN ('r','p')
          ORDER BY (SELECT count(*) FROM pg_partition_ancestors(c.oid) AS a(rel) WHERE a.rel<>c.oid),
                   p.relation_name
    LOOP
        IF item.parent_rel IS NOT NULL AND item.scope_mode IS DISTINCT FROM item.parent_mode THEN
            RAISE EXCEPTION 'inconsistent bot scope modes on % and %',item.parent_rel::regclass,item.rel::regclass;
        END IF;
        CONTINUE WHEN item.scope_mode='none';
        -- Statement triggers only fire on the named target, including
        -- direct writes to an intermediate partition or a leaf.
        FOR trig IN SELECT * FROM (VALUES
          ('bot_scope_insert','INSERT','REFERENCING NEW TABLE AS scope_rows FOR EACH STATEMENT',4),
          ('bot_scope_delete','DELETE','REFERENCING OLD TABLE AS scope_rows FOR EACH STATEMENT',8),
          ('bot_scope_changed','UPDATE','FOR EACH ROW',17)
        ) AS hooks(name,op,bind_rows,bits) LOOP
            SELECT t.tgfoid,t.tgenabled,t.tgtype,t.tgargs,t.tgnewtable,t.tgoldtable,
                   t.tgqual IS NOT NULL OR cardinality(t.tgattr)>0 AS restricted,
                   parent.tgrelid AS cloned_from
              INTO existing FROM pg_trigger t
              LEFT JOIN pg_trigger parent ON parent.oid=t.tgparentid AND parent.tgname=t.tgname
              WHERE t.tgrelid=item.rel AND t.tgname=trig.name;
            IF NOT FOUND THEN
                IF trig.op='UPDATE' AND item.relispartition THEN
                    RAISE EXCEPTION 'missing cloned bot scope trigger on %',item.rel::regclass;
                END IF;
                EXECUTE format('CREATE TRIGGER %I AFTER %s ON %s %s EXECUTE FUNCTION app.bump_bot_scope(%L)',
                  trig.name,trig.op,item.rel::regclass,trig.bind_rows,item.scope_mode);
            ELSIF existing.tgfoid<>'app.bump_bot_scope()'::regprocedure
                OR existing.tgenabled NOT IN ('O','A') OR existing.tgtype<>trig.bits OR existing.restricted
                OR (trig.op='UPDATE' AND existing.cloned_from IS DISTINCT FROM
                    (CASE WHEN item.relispartition THEN item.parent_rel END))
                OR existing.tgargs<>convert_to(item.scope_mode,'UTF8')||decode('00','hex')
                OR (trig.op='INSERT' AND existing.tgnewtable IS DISTINCT FROM 'scope_rows')
                OR (trig.op='DELETE' AND existing.tgoldtable IS DISTINCT FROM 'scope_rows') THEN
                RAISE EXCEPTION 'invalid bot scope trigger % on %',trig.name,item.rel::regclass;
            END IF;
        END LOOP;
    END LOOP;
END $$;
REVOKE ALL ON FUNCTION control.attach_bot_scope() FROM PUBLIC;

-- Import workers may verify the installed schema. They cannot create missing
-- hooks or change the inventory. Only the migration owner has those privileges.
CREATE FUNCTION control.grant_bot_inventory() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.purpose='import' THEN
        EXECUTE format('GRANT SELECT ON control.bot_table_policy TO %I',NEW.login);
        EXECUTE format('GRANT EXECUTE ON FUNCTION control.attach_bot_scope() TO %I',NEW.login);
    END IF;
    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION control.grant_bot_inventory() FROM PUBLIC;
CREATE TRIGGER grant_bot_inventory AFTER INSERT OR UPDATE ON control.principal
 FOR EACH ROW EXECUTE FUNCTION control.grant_bot_inventory();
