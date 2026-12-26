CREATE TABLE agent_task_links (
  task_id TEXT,
  bot_id TEXT,
  origin TEXT,
  source_key TEXT,
  PRIMARY KEY (task_id)
);
CREATE TABLE artifacts (
  id TEXT,
  workspace_id TEXT,
  owner_user_id TEXT,
  task_id TEXT,
  storage_key TEXT,
  content_hash TEXT,
  bytes INTEGER,
  media_type TEXT,
  provenance_json TEXT,
  created_at INTEGER,
  deleted_at INTEGER,
  PRIMARY KEY (id)
);
CREATE TABLE audit_records (
  id TEXT,
  workspace_id TEXT,
  actor_user_id TEXT,
  action TEXT,
  entity_type TEXT,
  entity_id TEXT,
  details_json TEXT,
  created_at INTEGER,
  PRIMARY KEY (id)
);
CREATE TABLE call_reconciliations (
  id TEXT,
  tool_call_id TEXT,
  workspace_id TEXT,
  owner_user_id TEXT,
  argument_hash TEXT,
  decision_key TEXT,
  expected_call_version INTEGER,
  source TEXT,
  outcome TEXT,
  evidence_json TEXT,
  evidence_artifact_id TEXT,
  reviewed_by_session_id TEXT,
  created_at INTEGER,
  PRIMARY KEY (id)
);
CREATE TABLE command_receipts (
  workspace_id TEXT,
  actor_user_id TEXT,
  command_type TEXT,
  idempotency_key TEXT,
  request_hash TEXT,
  result_json TEXT,
  created_at INTEGER,
  PRIMARY KEY (workspace_id,actor_user_id,command_type,idempotency_key)
);
CREATE TABLE compaction_failures (
  runtime_id TEXT,
  target TEXT,
  attempts INTEGER,
  next_at INTEGER,
  last_error TEXT,
  updated_at INTEGER,
  PRIMARY KEY (runtime_id,target)
);
CREATE TABLE context_checkpoints (
  id TEXT,
  bot_id TEXT,
  task_id TEXT,
  conversation_id TEXT,
  summary TEXT,
  first_entry TEXT,
  last_entry TEXT,
  tokens_before INTEGER,
  created_at INTEGER,
  PRIMARY KEY (id)
);
CREATE TABLE conversation_handovers (
  conversation_id TEXT,
  bot_id TEXT,
  first_entry TEXT,
  last_entry TEXT,
  started_at INTEGER,
  ended_at INTEGER,
  body TEXT,
  model TEXT,
  input_tokens INTEGER,
  output_tokens INTEGER,
  cache_read INTEGER,
  cache_write INTEGER,
  duration_ms INTEGER,
  notes_snapshot_json TEXT,
  gathered_at INTEGER,
  created_at INTEGER,
  PRIMARY KEY (conversation_id)
);
CREATE TABLE maintenance_runs (
  id TEXT,
  conversation_id TEXT,
  bot_id TEXT,
  runtime_session_id TEXT,
  model_id TEXT,
  reason TEXT,
  status TEXT,
  estimate INTEGER,
  error TEXT,
  started_at INTEGER,
  ended_at INTEGER,
  PRIMARY KEY (id)
);
CREATE TABLE model_invocations (
  id TEXT,
  run_id TEXT,
  request_key TEXT,
  purpose TEXT,
  purpose_detail TEXT,
  status TEXT,
  input_tokens INTEGER,
  output_tokens INTEGER,
  cost_microusd INTEGER,
  usage_known INTEGER,
  created_at INTEGER,
  finished_at INTEGER,
  cache_read INTEGER,
  cache_write INTEGER,
  memory_tokens INTEGER,
  PRIMARY KEY (id)
);
CREATE TABLE outbox_events (
  id TEXT,
  workspace_id TEXT,
  event_type TEXT,
  aggregate_id TEXT,
  aggregate_version INTEGER,
  payload_json TEXT,
  status TEXT,
  attempts INTEGER,
  available_at INTEGER,
  claim_expires_at INTEGER,
  created_at INTEGER,
  delivered_at INTEGER,
  PRIMARY KEY (id)
);
CREATE TABLE retired_call_keys (
  digest TEXT,
  PRIMARY KEY (digest)
);
CREATE TABLE runtime_deliveries (
  runtime_session_id TEXT,
  tool_call_id TEXT,
  workspace_id TEXT,
  owner_user_id TEXT,
  conversation_id TEXT,
  result_hash TEXT,
  status TEXT,
  runtime_entry_id TEXT,
  created_at INTEGER,
  applied_at INTEGER,
  PRIMARY KEY (runtime_session_id,tool_call_id)
);
CREATE TABLE runtime_input_deliveries (
  input_id TEXT,
  workspace_id TEXT,
  owner_user_id TEXT,
  bot_id TEXT,
  conversation_id TEXT,
  runtime_session_id TEXT,
  channel TEXT,
  status TEXT,
  runtime_entry_id TEXT,
  applied_at INTEGER,
  consumed_at INTEGER,
  created_at INTEGER,
  PRIMARY KEY (input_id)
);
CREATE TABLE task_runs (
  id TEXT,
  task_id TEXT,
  workspace_id TEXT,
  owner_user_id TEXT,
  conversation_id TEXT,
  bot_id TEXT,
  runtime_session_id TEXT,
  run_no INTEGER,
  worker_instance_id TEXT,
  model_connection_id TEXT,
  model_connection_version INTEGER,
  model_id TEXT,
  status TEXT,
  wait_started_at INTEGER,
  release_after_at INTEGER,
  started_at INTEGER,
  ended_at INTEGER,
  version INTEGER,
  PRIMARY KEY (id)
);
CREATE TABLE tasks (
  id TEXT,
  workspace_id TEXT,
  owner_user_id TEXT,
  conversation_id TEXT,
  bot_id TEXT,
  initiated_by_session_id TEXT,
  authorized_session_id TEXT,
  objective TEXT,
  status TEXT,
  legacy_max_model_calls INTEGER,
  legacy_max_tool_calls INTEGER,
  legacy_token_budget INTEGER,
  legacy_deadline_at INTEGER,
  run_generation INTEGER,
  result_summary TEXT,
  created_at INTEGER,
  ended_at INTEGER,
  version INTEGER,
  PRIMARY KEY (id)
);
CREATE TABLE tool_calls (
  id TEXT,
  task_id TEXT,
  run_id TEXT,
  workspace_id TEXT,
  owner_user_id TEXT,
  conversation_id TEXT,
  bot_id TEXT,
  runtime_session_id TEXT,
  assistant_entry_id TEXT,
  provider_tool_call_id TEXT,
  tool_name TEXT,
  tool_version TEXT,
  target_kind TEXT,
  target_id TEXT,
  arguments_json TEXT,
  canonical_envelope TEXT,
  argument_hash TEXT,
  digest_version INTEGER,
  status TEXT,
  authorization_snapshot_json TEXT,
  result_json TEXT,
  result_hash TEXT,
  result_artifact_id TEXT,
  created_at INTEGER,
  version INTEGER,
  retention_stage INTEGER,
  PRIMARY KEY (id)
);
INSERT INTO tasks VALUES('task','personal','fixture','c','b','sess','sess','inspect','succeeded',3,4,500,300,1,'done',100,200,1);
INSERT INTO agent_task_links VALUES('task','b','owner','owner-task:task');
INSERT INTO audit_records VALUES('audit','personal','fixture','task.start','task','task','{}',100);
INSERT INTO conversation_handovers VALUES('c','b','a','b',1735689600000,1735689600000,'预备摘要','mock',5,2,0,0,12,'{}',1735689600000,1735689600001);
