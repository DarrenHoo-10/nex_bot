-- D27. Preserve raw JSON and legacy integer flags for round trips and source hashes.

CREATE TABLE app.memory_documents (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  workspace_id text NOT NULL,
  owner_user_id text NOT NULL,
  scope text NOT NULL,
  bot_id text,
  title text NOT NULL,
  storage_key text NOT NULL,
  content_hash text NOT NULL,
  source_json text NOT NULL CHECK(source_json IS JSON),
  status text NOT NULL,
  created_at bigint NOT NULL,
  updated_at bigint NOT NULL,
  version bigint NOT NULL DEFAULT 1,
  book_id text,
  page_slug text,
  page_order bigint NOT NULL DEFAULT 0,
  summary text NOT NULL DEFAULT '',
  access_level text NOT NULL DEFAULT 'L3',
  legacy_seq bigint NOT NULL,
  UNIQUE(wid,legacy_seq),
  PRIMARY KEY(wid,id),
  CHECK(scope IN ('bot','workspace')),
  CHECK(status IN ('active','deleted')),
  CHECK(access_level IN ('L1','L2','L3')),
  CHECK(length(content_hash)=64),
  CHECK(version>0)
);

CREATE TABLE app.assistant_core_memory (
  wid uuid NOT NULL REFERENCES control.workspace,
  scope text NOT NULL,
  bot_id text NOT NULL,
  content text NOT NULL,
  version bigint NOT NULL,
  updated_at bigint NOT NULL,
  PRIMARY KEY(wid,scope,bot_id)
);

CREATE TABLE app.assistant_memories (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  bot_id text NOT NULL,
  kind text NOT NULL,
  title text NOT NULL,
  content text NOT NULL,
  refs_json text NOT NULL CHECK(refs_json IS JSON ARRAY),
  version bigint NOT NULL DEFAULT 1,
  status text NOT NULL DEFAULT 'active',
  created_at bigint NOT NULL,
  updated_at bigint NOT NULL,
  asserted_by text,
  about text,
  sensitivity text NOT NULL DEFAULT 'normal',
  legacy_seq bigint NOT NULL,
  UNIQUE(wid,legacy_seq),
  PRIMARY KEY(wid,id)
);

CREATE TABLE app.assistant_memory_imports (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  bot_id text NOT NULL,
  from_seq bigint NOT NULL,
  to_seq bigint NOT NULL,
  "offset" bigint NOT NULL DEFAULT 0,
  legacy_seq bigint NOT NULL,
  UNIQUE(wid,legacy_seq),
  PRIMARY KEY(wid,id)
);

CREATE TABLE app.assistant_memory_migrations (
  wid uuid NOT NULL REFERENCES control.workspace,
  bot_id text NOT NULL,
  name text NOT NULL,
  state text NOT NULL,
  snapshot_rowid bigint NOT NULL,
  triaged_rowid bigint NOT NULL DEFAULT 0,
  retired bigint NOT NULL DEFAULT 0,
  started_at bigint NOT NULL,
  completed_at bigint,
  PRIMARY KEY(wid,bot_id,name)
);

CREATE TABLE app.assistant_memory_settings (
  wid uuid NOT NULL REFERENCES control.workspace,
  bot_id text NOT NULL,
  enabled bigint NOT NULL DEFAULT 0 CHECK(enabled IN (0,1)),
  model text NOT NULL DEFAULT '',
  daily_budget bigint NOT NULL DEFAULT 100000,
  cursor_seq bigint NOT NULL DEFAULT 0,
  cursor_offset bigint NOT NULL DEFAULT 0,
  version bigint NOT NULL DEFAULT 1,
  updated_at bigint NOT NULL,
  last_success bigint,
  last_error text,
  next_attempt bigint NOT NULL DEFAULT 0,
  consolidated_at bigint NOT NULL DEFAULT 0,
  profile_at bigint NOT NULL DEFAULT 0,
  episode_cursor bigint NOT NULL DEFAULT 0,
  PRIMARY KEY(wid,bot_id)
);

CREATE TABLE app.assistant_memory_steps (
  wid uuid NOT NULL REFERENCES control.workspace,
  bot_id text NOT NULL,
  step text NOT NULL,
  failures bigint NOT NULL DEFAULT 0,
  next_at bigint NOT NULL DEFAULT 0,
  error text,
  updated_at bigint NOT NULL,
  PRIMARY KEY(wid,bot_id,step)
);

CREATE TABLE app.assistant_memory_uses (
  wid uuid NOT NULL REFERENCES control.workspace,
  task_id text NOT NULL,
  message_id text NOT NULL,
  PRIMARY KEY(wid,task_id,message_id)
);

CREATE TABLE app.assistant_memory_versions (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  version bigint NOT NULL,
  content text NOT NULL,
  refs_json text NOT NULL CHECK(refs_json IS JSON ARRAY),
  created_at bigint NOT NULL,
  legacy_seq bigint NOT NULL,
  UNIQUE(wid,legacy_seq),
  PRIMARY KEY(wid,id,version)
);

CREATE TABLE app.assistant_topic_evidence (
  wid uuid NOT NULL REFERENCES control.workspace,
  topic_id text NOT NULL,
  memory_id text NOT NULL,
  added_at bigint NOT NULL,
  legacy_seq bigint NOT NULL,
  UNIQUE(wid,legacy_seq),
  PRIMARY KEY(wid,topic_id,memory_id)
);

CREATE TABLE app.assistant_topic_member_scan (
  wid uuid NOT NULL REFERENCES control.workspace,
  bot_id text NOT NULL,
  kind text NOT NULL,
  ref_id text NOT NULL,
  scanned_at bigint NOT NULL,
  PRIMARY KEY(wid,bot_id,kind,ref_id)
);

CREATE TABLE app.assistant_topic_members (
  wid uuid NOT NULL REFERENCES control.workspace,
  topic_id text NOT NULL,
  kind text NOT NULL,
  ref_id text NOT NULL,
  bot_id text NOT NULL,
  placed_by text NOT NULL DEFAULT 'auto',
  added_at bigint NOT NULL,
  PRIMARY KEY(wid,topic_id,kind,ref_id)
);

CREATE TABLE app.assistant_topic_moves (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  bot_id text NOT NULL,
  topic_id text NOT NULL,
  action text NOT NULL,
  before_json text NOT NULL CHECK(before_json IS JSON),
  after_json text NOT NULL CHECK(after_json IS JSON),
  actor text NOT NULL,
  reverted_by text,
  created_at bigint NOT NULL,
  legacy_seq bigint NOT NULL,
  UNIQUE(wid,legacy_seq),
  PRIMARY KEY(wid,id)
);

CREATE TABLE app.assistant_topic_organize (
  wid uuid NOT NULL REFERENCES control.workspace,
  bot_id text NOT NULL,
  checked_at bigint NOT NULL DEFAULT 0,
  rejected_json text NOT NULL DEFAULT '[]' CHECK(rejected_json IS JSON),
  PRIMARY KEY(wid,bot_id)
);

CREATE TABLE app.assistant_topic_state (
  wid uuid NOT NULL REFERENCES control.workspace,
  bot_id text NOT NULL,
  core_patched_at bigint NOT NULL DEFAULT 0,
  facts_since_patch bigint NOT NULL DEFAULT 0,
  PRIMARY KEY(wid,bot_id)
);

CREATE TABLE app.assistant_topics (
  wid uuid NOT NULL REFERENCES control.workspace,
  topic_id text NOT NULL,
  bot_id text NOT NULL,
  summary text NOT NULL,
  indexed_title text,
  indexed_summary text,
  indexed_at bigint,
  owner text NOT NULL DEFAULT 'bot',
  role text NOT NULL DEFAULT 'leaf',
  parent_id text,
  anchor text NOT NULL DEFAULT '',
  aliases_json text NOT NULL DEFAULT '[]' CHECK(aliases_json IS JSON),
  placed_by text NOT NULL DEFAULT 'auto',
  split_from text,
  overview_stale bigint NOT NULL DEFAULT 0 CHECK(overview_stale IN (0,1)),
  overview_at bigint,
  special text,
  resident bigint NOT NULL DEFAULT 0 CHECK(resident IN (0,1)),
  maintainer text,
  resident_at bigint,
  sensitivity text NOT NULL DEFAULT 'normal',
  legacy_seq bigint NOT NULL,
  UNIQUE(wid,legacy_seq),
  PRIMARY KEY(wid,topic_id)
);

CREATE TABLE app.assistant_working_notes (
  wid uuid NOT NULL REFERENCES control.workspace,
  bot_id text NOT NULL,
  content text NOT NULL,
  task_id text NOT NULL,
  version bigint NOT NULL,
  updated_at bigint NOT NULL,
  PRIMARY KEY(wid,bot_id)
);

CREATE TABLE app.cli_memory_state (
  wid uuid NOT NULL REFERENCES control.workspace,
  id bigint NOT NULL,
  covered_until bigint NOT NULL DEFAULT 0,
  covered_turn text NOT NULL DEFAULT '',
  failures bigint NOT NULL DEFAULT 0,
  next_at bigint NOT NULL DEFAULT 0,
  PRIMARY KEY(wid,id)
);

CREATE TABLE app.conversation_episodes (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  bot_id text NOT NULL,
  conversation_id text NOT NULL,
  first_entry text NOT NULL,
  last_entry text NOT NULL,
  started_at bigint NOT NULL,
  ended_at bigint NOT NULL,
  title text NOT NULL,
  summary text NOT NULL,
  open_items text NOT NULL,
  refs_json text NOT NULL CHECK(refs_json IS JSON ARRAY),
  tokens bigint NOT NULL,
  created_at bigint NOT NULL,
  brief text NOT NULL,
  detail_json text NOT NULL CHECK(detail_json IS JSON),
  legacy_seq bigint NOT NULL,
  UNIQUE(wid,legacy_seq),
  PRIMARY KEY(wid,id)
);

CREATE TABLE app.conversation_topic_marks (
  wid uuid NOT NULL REFERENCES control.workspace,
  conversation_id text NOT NULL,
  input_seq bigint NOT NULL,
  created_at bigint NOT NULL,
  PRIMARY KEY(wid,conversation_id)
);

CREATE TABLE app.core_memory_receipts (
  wid uuid NOT NULL REFERENCES control.workspace,
  tool_call_id text NOT NULL,
  scope text NOT NULL,
  bot_id text NOT NULL,
  expected_version bigint NOT NULL,
  committed_version bigint NOT NULL,
  result_json text NOT NULL CHECK(result_json IS JSON),
  committed_at bigint NOT NULL,
  PRIMARY KEY(wid,tool_call_id)
);

CREATE TABLE app.memory_alerts (
  wid uuid NOT NULL REFERENCES control.workspace,
  key text NOT NULL,
  todo_id text,
  raised_at bigint NOT NULL,
  cleared_at bigint,
  PRIMARY KEY(wid,key)
);

CREATE TABLE app.memory_content (
  wid uuid NOT NULL REFERENCES control.workspace,
  document_id text NOT NULL,
  content text NOT NULL,
  PRIMARY KEY(wid,document_id),
  FOREIGN KEY(wid,document_id) REFERENCES app.memory_documents(wid,id) DEFERRABLE INITIALLY DEFERRED
);

CREATE TABLE app.memory_document_versions (
  wid uuid NOT NULL REFERENCES control.workspace,
  document_id text NOT NULL,
  version bigint NOT NULL,
  content text NOT NULL,
  title text NOT NULL,
  content_hash text NOT NULL,
  PRIMARY KEY(wid,document_id,version),
  FOREIGN KEY(wid,document_id) REFERENCES app.memory_documents(wid,id) DEFERRABLE INITIALLY DEFERRED
);

CREATE TABLE app.memory_forget_rules (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  selector_hash text NOT NULL,
  plan_json text NOT NULL CHECK(plan_json IS JSON),
  status text NOT NULL,
  created_at bigint NOT NULL,
  completed_at bigint,
  PRIMARY KEY(wid,id),
  CHECK(status IN ('pending','cleaning','completed'))
);

CREATE TABLE app.memory_privacy_maintenance (
  wid uuid NOT NULL REFERENCES control.workspace,
  id bigint NOT NULL,
  active bigint NOT NULL CHECK(active IN (0,1)),
  PRIMARY KEY(wid,id),
  CHECK(id=1)
);

CREATE TABLE app.memory_retrieval_settings (
  wid uuid NOT NULL REFERENCES control.workspace,
  kind text NOT NULL,
  enabled bigint NOT NULL CHECK(enabled IN (0,1)),
  format text,
  base_url text NOT NULL,
  model text NOT NULL,
  dimensions bigint,
  version bigint NOT NULL DEFAULT 1,
  updated_at bigint NOT NULL,
  PRIMARY KEY(wid,kind),
  CHECK(kind IN ('embedding','rerank')),
  CHECK(dimensions IS NULL OR dimensions>0)
);

CREATE TABLE app.memory_task_dependencies (
  wid uuid NOT NULL REFERENCES control.workspace,
  task_id text NOT NULL,
  parent_task_id text NOT NULL,
  PRIMARY KEY(wid,task_id,parent_task_id),
  CHECK(task_id<>parent_task_id)
);

CREATE TABLE app.memory_vectors (
  wid uuid NOT NULL REFERENCES control.workspace,
  kind text NOT NULL,
  ref_id text NOT NULL,
  model text NOT NULL,
  dims bigint NOT NULL,
  vector bytea NOT NULL,
  content_hash text NOT NULL,
  updated_at bigint NOT NULL,
  PRIMARY KEY(wid,kind,ref_id),
  CHECK(dims>0 AND dims<=8000000 AND octet_length(vector)=dims*4),
  CHECK(kind IN ('memory','episode','document','workspace_memory'))
);

CREATE TABLE app.memory_write_receipts (
  wid uuid NOT NULL REFERENCES control.workspace,
  tool_call_id text NOT NULL,
  workspace_id text NOT NULL,
  owner_user_id text NOT NULL,
  bot_id text NOT NULL,
  target_kind text NOT NULL DEFAULT 'memory',
  memory_document_id text NOT NULL,
  expected_version bigint NOT NULL,
  committed_version bigint NOT NULL,
  content_hash text NOT NULL,
  storage_key text NOT NULL,
  result_hash text NOT NULL,
  committed_at bigint NOT NULL,
  PRIMARY KEY(wid,tool_call_id),
  FOREIGN KEY(wid,memory_document_id) REFERENCES app.memory_documents(wid,id) DEFERRABLE INITIALLY DEFERRED
);

CREATE TABLE app.resident_shortened (
  wid uuid NOT NULL REFERENCES control.workspace,
  topic_id text NOT NULL,
  bot_id text NOT NULL,
  since bigint NOT NULL,
  PRIMARY KEY(wid,topic_id,bot_id)
);

CREATE TABLE app.task_recall (
  wid uuid NOT NULL REFERENCES control.workspace,
  task_id text NOT NULL,
  bot_id text NOT NULL,
  input_seq bigint NOT NULL,
  status text NOT NULL,
  block text NOT NULL,
  tokens bigint NOT NULL,
  refs_json text NOT NULL CHECK(refs_json IS JSON ARRAY),
  created_at bigint NOT NULL,
  topic_ids text NOT NULL DEFAULT '[]' CHECK(topic_ids IS JSON ARRAY),
  hints_json text NOT NULL DEFAULT '[]' CHECK(hints_json IS JSON),
  PRIMARY KEY(wid,task_id)
);

CREATE TABLE app.topic_delegations (
  wid uuid NOT NULL REFERENCES control.workspace,
  task_id text NOT NULL,
  topic_id text NOT NULL,
  target_bot_id text NOT NULL,
  call_id text,
  created_at bigint NOT NULL,
  PRIMARY KEY(wid,task_id,topic_id)
);

CREATE TABLE app.topic_pairs_judged (
  wid uuid NOT NULL REFERENCES control.workspace,
  a text NOT NULL,
  b text NOT NULL,
  verdict text NOT NULL,
  judged_at bigint NOT NULL,
  PRIMARY KEY(wid,a,b)
);

CREATE TABLE app.user_topic_access (
  wid uuid NOT NULL REFERENCES control.workspace,
  topic_id text NOT NULL,
  principal text NOT NULL,
  role text NOT NULL,
  granted_by_bot text NOT NULL,
  task_id text NOT NULL,
  quote text NOT NULL,
  updated_at bigint NOT NULL,
  PRIMARY KEY(wid,topic_id,principal),
  CHECK(role IN ('none','steward','reader'))
);

CREATE TABLE app.user_topic_indexed (
  wid uuid NOT NULL REFERENCES control.workspace,
  topic_id text NOT NULL,
  bot_id text NOT NULL,
  title text,
  summary text,
  indexed_at bigint NOT NULL,
  PRIMARY KEY(wid,topic_id,bot_id)
);

CREATE TABLE app.workspace_memories (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  workspace_id text NOT NULL,
  owner_user_id text NOT NULL,
  scope text NOT NULL,
  project_key text,
  bot_id text,
  kind text NOT NULL,
  title text NOT NULL DEFAULT '',
  content text NOT NULL,
  tags_json text NOT NULL DEFAULT '[]' CHECK(tags_json IS JSON ARRAY),
  source_kind text NOT NULL DEFAULT 'cli',
  source_ref text NOT NULL DEFAULT '',
  sensitivity text NOT NULL DEFAULT 'normal',
  status text NOT NULL DEFAULT 'active',
  superseded_by text,
  version bigint NOT NULL DEFAULT 1,
  content_hash text NOT NULL,
  created_at bigint NOT NULL,
  updated_at bigint NOT NULL,
  PRIMARY KEY(wid,id),
  FOREIGN KEY(wid,superseded_by) REFERENCES app.workspace_memories(wid,id) DEFERRABLE INITIALLY DEFERRED,
  CHECK(scope IN ('workspace','project','bot')),
  CHECK(scope<>'project' OR coalesce(trim(project_key),'')<>''),
  CHECK(sensitivity IN ('normal','restricted')),
  CHECK(status IN ('active','superseded','deleted')),
  CHECK(version>0),
  CHECK(length(content_hash)=64)
);

CREATE TABLE app.workspace_memory_settings (
  wid uuid NOT NULL REFERENCES control.workspace,
  id bigint NOT NULL,
  enabled bigint NOT NULL CHECK(enabled IN (0,1)),
  version bigint NOT NULL DEFAULT 0,
  model text NOT NULL DEFAULT '',
  fallback_model text NOT NULL DEFAULT '',
  model_connection_id text,
  fallback_connection_id text,
  organizer_bot_id text,
  PRIMARY KEY(wid,id),
  CHECK(id=1)
);

CREATE TABLE app.workspace_memory_versions (
  wid uuid NOT NULL REFERENCES control.workspace,
  memory_id text NOT NULL,
  version bigint NOT NULL,
  title text NOT NULL,
  content text NOT NULL,
  tags_json text NOT NULL CHECK(tags_json IS JSON ARRAY),
  content_hash text NOT NULL,
  actor text NOT NULL DEFAULT 'owner',
  created_at bigint NOT NULL,
  PRIMARY KEY(wid,memory_id,version),
  FOREIGN KEY(wid,memory_id) REFERENCES app.workspace_memories(wid,id) DEFERRABLE INITIALLY DEFERRED
);

-- 0002 already protects and guards memory_forgotten_tasks. Its SQLite row has only task_id.
CREATE TRIGGER memory_forget_state AFTER INSERT OR UPDATE OR DELETE ON app.memory_forgotten_tasks
  FOR EACH ROW EXECUTE FUNCTION app.state_event();
DO $$
DECLARE t regclass;
BEGIN
  FOREACH t IN ARRAY ARRAY[
    'app.memory_documents',
    'app.assistant_core_memory',
    'app.assistant_memories',
    'app.assistant_memory_imports',
    'app.assistant_memory_migrations',
    'app.assistant_memory_settings',
    'app.assistant_memory_steps',
    'app.assistant_memory_uses',
    'app.assistant_memory_versions',
    'app.assistant_topic_evidence',
    'app.assistant_topic_member_scan',
    'app.assistant_topic_members',
    'app.assistant_topic_moves',
    'app.assistant_topic_organize',
    'app.assistant_topic_state',
    'app.assistant_topics',
    'app.assistant_working_notes',
    'app.cli_memory_state',
    'app.conversation_episodes',
    'app.conversation_topic_marks',
    'app.core_memory_receipts',
    'app.memory_alerts',
    'app.memory_content',
    'app.memory_document_versions',
    'app.memory_forget_rules',
    'app.memory_privacy_maintenance',
    'app.memory_retrieval_settings',
    'app.memory_task_dependencies',
    'app.memory_vectors',
    'app.memory_write_receipts',
    'app.resident_shortened',
    'app.task_recall',
    'app.topic_delegations',
    'app.topic_pairs_judged',
    'app.user_topic_access',
    'app.user_topic_indexed',
    'app.workspace_memories',
    'app.workspace_memory_settings',
    'app.workspace_memory_versions'
  ]::regclass[] LOOP
    PERFORM control.protect(t);
    PERFORM control.guard(t);
    EXECUTE format('CREATE TRIGGER memory_state AFTER INSERT OR UPDATE OR DELETE ON %s FOR EACH ROW EXECUTE FUNCTION app.state_event()',t);
  END LOOP;
END $$;

SELECT control.attach_legacy_seq('app.assistant_memories','legacy_seq');

SELECT control.attach_legacy_seq('app.assistant_memory_imports','legacy_seq');

SELECT control.attach_legacy_seq('app.assistant_memory_versions','legacy_seq');

SELECT control.attach_legacy_seq('app.assistant_topic_evidence','legacy_seq');

SELECT control.attach_legacy_seq('app.assistant_topic_moves','legacy_seq');

SELECT control.attach_legacy_seq('app.assistant_topics','legacy_seq');

SELECT control.attach_legacy_seq('app.conversation_episodes','legacy_seq');

SELECT control.attach_legacy_seq('app.memory_documents','legacy_seq');

SELECT control.register_bot_table('app.memory_documents','清理','D27 清理私有文档、历史和索引，回执引用仅留已删除空行，共享知识按独立归属处理。');
SELECT control.register_bot_table('app.assistant_core_memory','清理','D27 清理助手专属核心记忆，保留工作区共用内容。');
SELECT control.register_bot_table('app.assistant_memories','清理','D27 清理助手私有记忆、索引和版本，用户主题只解除引用。');
SELECT control.register_bot_table('app.assistant_memory_imports','清理','D27 清理该助手未完成的历史导入和游标。');
SELECT control.register_bot_table('app.assistant_memory_migrations','清理','D27 清理该助手迁移快照及进度。');
SELECT control.register_bot_table('app.assistant_memory_settings','清理','D27 清理该助手的整理配置和游标。');
SELECT control.register_bot_table('app.assistant_memory_steps','清理','D27 清理该助手的整理步骤和失败退避记录。');
SELECT control.register_bot_table('app.assistant_topic_member_scan','清理','D27 清理该助手的主题成员扫描进度。');
SELECT control.register_bot_table('app.assistant_topic_members','清理','D27 移除该助手的主题成员关联，保留其他助手和用户的独立内容。');
SELECT control.register_bot_table('app.assistant_topic_moves','清理','D27 清理该助手的主题移动历史。');
SELECT control.register_bot_table('app.assistant_topic_organize','清理','D27 清理该助手的主题整理进度。');
SELECT control.register_bot_table('app.assistant_topic_state','清理','D27 清理该助手的主题状态。');
SELECT control.register_bot_table('app.assistant_topics','清理','D27 清理私有主题和索引，用户主题仅移除指向该助手的引用。');
SELECT control.register_bot_table('app.assistant_working_notes','清理','D27 清理该助手的工作笔记。');
SELECT control.register_bot_table('app.conversation_episodes','清理','D27 清理该助手的会话摘要及相关索引。');
SELECT control.register_bot_table('app.core_memory_receipts','保留','D27 仅保留无正文的核心记忆幂等凭据，防止重复写入。');
SELECT control.register_bot_table('app.memory_write_receipts','保留','D27 保留文档外键和无正文回执，仅用于幂等及依赖追踪。');
SELECT control.register_bot_table('app.resident_shortened','清理','D27 清理该助手的常驻主题缩短记录。');
SELECT control.register_bot_table('app.task_recall','清理','D27 清理该助手的任务召回缓存及来源引用。');
SELECT control.register_bot_table('app.user_topic_indexed','清理','D27 移除指向该助手的用户主题索引记录。');
SELECT control.register_bot_table('app.workspace_memories','清理','D27 清理助手私有笔记、索引和版本，保留独立的共用笔记。');

-- Cross-domain FKs for integration (all prefixed by wid):
-- assistant_memories, assistant_memory_imports/settings/steps, assistant_working_notes,
-- conversation_episodes and memory_documents.bot_id -> bots.id.
-- conversation_topic_marks.conversation_id -> conversations.id.
-- memory_documents.book_id -> kb_books.id. Documents and workspace notes -> memberships.
-- memory_task_dependencies.(task_id,parent_task_id), memory_forgotten_tasks.task_id -> tasks.id.
-- memory_write_receipts.tool_call_id -> tool_calls.id.
