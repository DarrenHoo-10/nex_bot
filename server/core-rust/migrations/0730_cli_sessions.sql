-- D25. Keep original encrypted envelopes and millisecond timestamps.
CREATE TABLE app.cli_agent_sessions (
  wid uuid NOT NULL REFERENCES control.workspace,
  key text NOT NULL,
  device_id text NOT NULL,
  engine text NOT NULL,
  native_id text NOT NULL,
  config_dir text NOT NULL,
  cwd text NOT NULL,
  title text NOT NULL DEFAULT '',
  git_branch text,
  state text NOT NULL CHECK (state IN ('running','waiting','idle','stopped')),
  waiting_for text,
  live_in text CHECK (live_in IN ('nexbot','terminal','desktop','background')),
  terminal text,
  model text,
  cli_version text,
  last_activity_at bigint NOT NULL,
  hidden bigint NOT NULL DEFAULT 0 CHECK (hidden IN (0,1)),
  first_seen_at bigint NOT NULL,
  updated_at bigint NOT NULL,
  summary_attempt_at bigint NOT NULL DEFAULT 0,
  account_id text,
  created_at bigint,
  sort_order double precision,
  PRIMARY KEY(wid,key)
);

CREATE TABLE app.cli_agent_workbench (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  session_key text,
  device_id text,
  engine text,
  cwd text NOT NULL DEFAULT '',
  parent_id text,
  kind text NOT NULL DEFAULT 'main' CHECK (kind IN ('main','fork','side','worker')),
  title text NOT NULL DEFAULT '',
  archived bigint NOT NULL DEFAULT 0 CHECK (archived IN (0,1)),
  deleted_at bigint,
  version bigint NOT NULL DEFAULT 1,
  created_at bigint NOT NULL,
  updated_at bigint NOT NULL,
  active_account_id text,
  pending_handoff_json text,
  legacy_seq bigint NOT NULL,
  PRIMARY KEY(wid,id),
  FOREIGN KEY(wid,parent_id) REFERENCES app.cli_agent_workbench(wid,id) DEFERRABLE INITIALLY DEFERRED,
  UNIQUE(wid,legacy_seq)
);

CREATE TABLE app.cli_agent_spans (
  wid uuid NOT NULL REFERENCES control.workspace,
  id bigint NOT NULL,
  session_key text NOT NULL,
  state text NOT NULL CHECK(state IN ('running','waiting')),
  started_at bigint NOT NULL,
  ended_at bigint,
  PRIMARY KEY(wid,id),
  FOREIGN KEY(wid,session_key) REFERENCES app.cli_agent_sessions(wid,key) ON DELETE CASCADE
);

CREATE TABLE app.cli_summary_settings (
  wid uuid NOT NULL REFERENCES control.workspace,
  id bigint NOT NULL CHECK(id=1),
  connection_id text,
  model text,
  version bigint NOT NULL,
  PRIMARY KEY(wid,id),
  CHECK((connection_id IS NULL) = (model IS NULL))
);

CREATE TABLE app.cli_agent_summaries (
  wid uuid NOT NULL REFERENCES control.workspace,
  session_key text NOT NULL,
  summary_json text,
  covered_until bigint NOT NULL DEFAULT 0,
  covered_turn_id text NOT NULL DEFAULT '',
  model text,
  generated_at bigint,
  transient_failures bigint NOT NULL DEFAULT 0,
  failed_batch text,
  retry_at bigint NOT NULL DEFAULT 0,
  parse_failures bigint NOT NULL DEFAULT 0,
  PRIMARY KEY(wid,session_key),
  FOREIGN KEY(wid,session_key) REFERENCES app.cli_agent_sessions(wid,key) ON DELETE CASCADE
);

CREATE TABLE app.cli_agent_turns (
  wid uuid NOT NULL REFERENCES control.workspace,
  session_key text NOT NULL,
  turn_id text NOT NULL,
  started_at bigint NOT NULL,
  ended_at bigint,
  outcome text NOT NULL CHECK(outcome IN ('open','end','error','interrupted')),
  digest_json text NOT NULL,
  updated_at bigint NOT NULL,
  legacy_seq bigint NOT NULL,
  PRIMARY KEY(wid,session_key,turn_id),
  FOREIGN KEY(wid,session_key) REFERENCES app.cli_agent_sessions(wid,key) ON DELETE CASCADE,
  UNIQUE(wid,legacy_seq)
);

CREATE TABLE app.cli_agent_items (
  wid uuid NOT NULL REFERENCES control.workspace,
  session_key text NOT NULL,
  item_id text NOT NULL,
  ts bigint NOT NULL,
  body text NOT NULL,
  seq bigint NOT NULL DEFAULT 0,
  epoch bigint NOT NULL DEFAULT 1,
  legacy_seq bigint NOT NULL,
  PRIMARY KEY(wid,session_key, item_id),
  FOREIGN KEY(wid,session_key) REFERENCES app.cli_agent_sessions(wid,key) ON DELETE CASCADE,
  UNIQUE(wid,legacy_seq)
);

CREATE TABLE app.cli_agent_ops (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  device_id text NOT NULL,
  session_key text,
  group_id text,
  op text NOT NULL,
  args_json text NOT NULL,
  status text NOT NULL CHECK (status IN ('sent','succeeded','failed','unknown')),
  error_code text,
  created_by text NOT NULL,
  created_at bigint NOT NULL,
  finished_at bigint,
  legacy_seq bigint NOT NULL,
  PRIMARY KEY(wid,id),
  UNIQUE(wid,legacy_seq)
);

-- D13 precedes this table. The first successful (including late) reply
-- and its group label must become visible in the same commit.
CREATE TRIGGER group_cli_started AFTER UPDATE OF session_key ON app.cli_agent_ops
  FOR EACH ROW EXECUTE FUNCTION app.group_cli_started();

CREATE TABLE app.cli_agent_requests (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  session_key text NOT NULL,
  kind text NOT NULL CHECK (kind IN ('permission','question')),
  tool text NOT NULL,
  summary_json text NOT NULL,
  options_json text,
  status text NOT NULL CHECK (status IN ('pending','answered','resolved','expired')),
  decided_by text,
  decision_json text,
  created_at bigint NOT NULL,
  expires_at bigint NOT NULL,
  PRIMARY KEY(wid,id)
);

CREATE TABLE app.cli_agent_supervision (
  wid uuid NOT NULL REFERENCES control.workspace,
  scope text NOT NULL,
  settings_json text NOT NULL,
  updated_at bigint NOT NULL,
  PRIMARY KEY(wid,scope)
);

CREATE TABLE app.cli_agent_supervision_actions (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  session_key text NOT NULL,
  turn bigint NOT NULL,
  ended_at bigint NOT NULL,
  kind text NOT NULL CHECK (kind IN ('retry','usage_limit','wakeup')),
  attempt bigint NOT NULL,
  due_at bigint NOT NULL,
  status text NOT NULL CHECK (status IN ('pending','sent','recovered','skipped','failed','cancelled')),
  reason text,
  created_at bigint NOT NULL,
  finished_at bigint,
  legacy_seq bigint NOT NULL,
  PRIMARY KEY(wid,id),
  UNIQUE(wid,session_key, turn, ended_at),
  UNIQUE(wid,legacy_seq)
);

CREATE TABLE app.cli_agent_outbox (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  workbench_id text NOT NULL,
  session_key text NOT NULL,
  seq bigint NOT NULL,
  client_message_id text NOT NULL,
  request_id text NOT NULL,
  body text NOT NULL,
  revises_message_id text,
  delivery text NOT NULL CHECK (delivery IN ('send','queue','steer')),
  status text NOT NULL CHECK (status IN ('pending','claimed','sent','confirmed','failed','withdrawn','uncertain')),
  error_code text,
  op_id text,
  version bigint NOT NULL DEFAULT 1,
  created_at bigint NOT NULL,
  updated_at bigint NOT NULL,
  PRIMARY KEY(wid,id),
  FOREIGN KEY(wid,workbench_id) REFERENCES app.cli_agent_workbench(wid,id),
  UNIQUE(wid,workbench_id, client_message_id)
);

CREATE TABLE app.cli_agent_queue_state (
  wid uuid NOT NULL REFERENCES control.workspace,
  workbench_id text NOT NULL,
  session_key text NOT NULL,
  paused bigint NOT NULL DEFAULT 0 CHECK (paused IN (0,1)),
  pause_reason text,
  next_seq bigint NOT NULL DEFAULT 1,
  updated_at bigint NOT NULL,
  PRIMARY KEY(wid,workbench_id),
  FOREIGN KEY(wid,workbench_id) REFERENCES app.cli_agent_workbench(wid,id)
);

CREATE TABLE app.cli_agent_send_requests (
  wid uuid NOT NULL REFERENCES control.workspace,
  request_id text NOT NULL,
  fingerprint text NOT NULL,
  outbox_id text,
  created_at bigint NOT NULL,
  PRIMARY KEY(wid,request_id)
);

CREATE TABLE app.cli_agent_notes (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  workbench_id text NOT NULL,
  message_id text NOT NULL,
  num bigint NOT NULL DEFAULT 1,
  sel_start bigint,
  sel_end bigint,
  content text NOT NULL,
  version bigint NOT NULL DEFAULT 1,
  created_at bigint NOT NULL,
  updated_at bigint NOT NULL,
  PRIMARY KEY(wid,id),
  FOREIGN KEY(wid,workbench_id) REFERENCES app.cli_agent_workbench(wid,id)
);

CREATE TABLE app.cli_agent_conversation (
  wid uuid NOT NULL REFERENCES control.workspace,
  session_key text NOT NULL,
  item_id text NOT NULL,
  turn_id text NOT NULL,
  ts bigint NOT NULL,
  seq bigint NOT NULL,
  epoch bigint NOT NULL,
  body text NOT NULL,
  legacy_seq bigint NOT NULL,
  PRIMARY KEY(wid,session_key, item_id),
  FOREIGN KEY(wid,session_key) REFERENCES app.cli_agent_sessions(wid,key) ON DELETE CASCADE,
  UNIQUE(wid,legacy_seq)
);

CREATE TABLE app.cli_agent_workbench_segments (
  wid uuid NOT NULL REFERENCES control.workspace,
  workbench_id text NOT NULL,
  seq bigint NOT NULL,
  session_key text NOT NULL,
  account_id text,
  account_name text NOT NULL DEFAULT '',
  transition text NOT NULL DEFAULT 'initial' CHECK (transition IN ('initial','native','handoff')),
  created_at bigint NOT NULL,
  PRIMARY KEY(wid,workbench_id, seq),
  FOREIGN KEY(wid,workbench_id) REFERENCES app.cli_agent_workbench(wid,id) ON DELETE CASCADE,
  UNIQUE(wid,session_key)
);

CREATE TABLE app.cli_agent_workbench_events (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  workbench_id text NOT NULL,
  after_session_key text NOT NULL,
  after_turn_id text,
  account_id text,
  account_name text NOT NULL DEFAULT '',
  transition text NOT NULL CHECK (transition IN ('native','handoff')),
  pending bigint NOT NULL DEFAULT 0 CHECK (pending IN (0,1)),
  created_at bigint NOT NULL,
  PRIMARY KEY(wid,id),
  FOREIGN KEY(wid,workbench_id) REFERENCES app.cli_agent_workbench(wid,id) ON DELETE CASCADE
);

CREATE TABLE app.cli_agent_abandoned_starts (
  wid uuid NOT NULL REFERENCES control.workspace,
  op_id text NOT NULL,
  workbench_id text NOT NULL,
  session_key text,
  device_id text NOT NULL,
  stopped bigint NOT NULL DEFAULT 0 CHECK (stopped IN (0,1)),
  created_at bigint NOT NULL,
  PRIMARY KEY(wid,op_id)
);

CREATE TABLE app.cli_next_step_settings (
  wid uuid NOT NULL REFERENCES control.workspace,
  id bigint NOT NULL CHECK (id = 1),
  enabled bigint NOT NULL DEFAULT 0 CHECK (enabled IN (0, 1)),
  updated_at bigint NOT NULL DEFAULT 0,
  PRIMARY KEY(wid,id)
);

CREATE TABLE app.cli_next_step_usage (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  purpose text NOT NULL DEFAULT 'cli-next-step',
  model text NOT NULL,
  status text NOT NULL,
  reserved_tokens bigint NOT NULL,
  input_tokens bigint,
  cache_read bigint,
  cache_write bigint,
  output_tokens bigint,
  created_at bigint NOT NULL,
  finished_at bigint,
  PRIMARY KEY(wid,id)
);

CREATE TABLE app.cli_translation_settings (
  wid uuid NOT NULL REFERENCES control.workspace,
  id bigint NOT NULL CHECK(id=1),
  connection_id text,
  model text,
  version bigint NOT NULL,
  PRIMARY KEY(wid,id),
  CHECK((connection_id IS NULL) = (model IS NULL))
);

CREATE TABLE app.cli_agent_images (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  device_id text NOT NULL,
  origin text NOT NULL,
  mime text NOT NULL,
  size bigint NOT NULL,
  ciphertext text NOT NULL,
  object_key text,
  ciphertext_hash text,
  created_at bigint NOT NULL,
  published bigint NOT NULL DEFAULT 0,
  PRIMARY KEY(wid,id)
);

CREATE TABLE app.cli_history_images (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  session_key text NOT NULL,
  item_id text NOT NULL,
  locator text NOT NULL,
  file_id text,
  PRIMARY KEY(wid,id),
  FOREIGN KEY(wid,session_key) REFERENCES app.cli_agent_sessions(wid,key) ON DELETE CASCADE,
  FOREIGN KEY(wid,file_id) REFERENCES app.cli_agent_images(wid,id),
  UNIQUE(wid,session_key,item_id,locator)
);

CREATE TABLE app.cli_agent_translations (
  wid uuid NOT NULL REFERENCES control.workspace,
  session_key text NOT NULL,
  item_id text NOT NULL,
  cache_key text NOT NULL,
  ciphertext text,
  updated_at bigint NOT NULL,
  legacy_seq bigint NOT NULL,
  PRIMARY KEY(wid,session_key, item_id, cache_key),
  FOREIGN KEY(wid,session_key) REFERENCES app.cli_agent_sessions(wid,key) ON DELETE CASCADE,
  UNIQUE(wid,legacy_seq)
);

CREATE TABLE app.cli_agent_translation_verdicts (
  wid uuid NOT NULL REFERENCES control.workspace,
  session_key text NOT NULL,
  item_id text NOT NULL,
  source_hash text NOT NULL,
  verdict text NOT NULL,
  offer_manual bigint NOT NULL,
  decided_by text NOT NULL,
  updated_at bigint NOT NULL,
  policy_version bigint NOT NULL DEFAULT 1,
  confidence double precision CHECK(confidence BETWEEN 0 AND 1),
  retry_at bigint,
  selected_parts text NOT NULL DEFAULT '[]',
  PRIMARY KEY(wid,session_key, item_id, source_hash),
  FOREIGN KEY(wid,session_key) REFERENCES app.cli_agent_sessions(wid,key) ON DELETE CASCADE
);

CREATE TABLE app.cli_agent_pastes (
  wid uuid NOT NULL REFERENCES control.workspace,
  op_id text NOT NULL,
  session_key text NOT NULL,
  sent_at bigint NOT NULL,
  item_id text,
  layout text NOT NULL,
  legacy_seq bigint NOT NULL,
  PRIMARY KEY(wid,op_id),
  UNIQUE(wid,session_key, item_id),
  UNIQUE(wid,legacy_seq)
);

CREATE TABLE app.cli_session_attention (
  wid uuid NOT NULL REFERENCES control.workspace,
  session_key text NOT NULL,
  workspace_id text NOT NULL,
  owner_user_id text NOT NULL,
  phase text CHECK (phase IS NULL OR phase IN ('error','needs_you','decide','done','working','dispatched','reviewing','idle')),
  phase_since bigint,
  turn_ended_at bigint,
  turn_device_ended_at bigint,
  turn_reason text CHECK (turn_reason IS NULL OR turn_reason IN ('end','error','interrupted')),
  turn_error text,
  turn_by_bot bigint NOT NULL DEFAULT 0 CHECK (turn_by_bot IN (0, 1)),
  seen_at bigint NOT NULL DEFAULT 0,
  PRIMARY KEY(wid,session_key)
);

CREATE TABLE app.cli_links (wid uuid NOT NULL REFERENCES control.workspace, device_id text NOT NULL, socket uuid NOT NULL, PRIMARY KEY(wid,device_id));
CREATE TABLE app.cli_op_receipts (
  wid uuid NOT NULL REFERENCES control.workspace, source_key text NOT NULL,
  fingerprint text NOT NULL, op_id text NOT NULL, socket uuid NOT NULL,
  deadline bigint NOT NULL, reply text,
  PRIMARY KEY(wid,source_key), UNIQUE(wid,op_id),
  FOREIGN KEY(wid,op_id) REFERENCES app.cli_agent_ops(wid,id) ON DELETE CASCADE
);
CREATE INDEX cli_expiry ON app.cli_op_receipts(wid,deadline) WHERE reply IS NULL;
CREATE UNIQUE INDEX cli_spans_open ON app.cli_agent_spans(wid,session_key) WHERE ended_at IS NULL;
CREATE INDEX cli_span_time ON app.cli_agent_spans(wid,session_key,started_at,id);
CREATE INDEX cli_turn_time ON app.cli_agent_turns(wid,session_key,started_at,legacy_seq);
CREATE INDEX cli_sessions_recent ON app.cli_agent_sessions(wid,device_id,last_activity_at DESC,key);
CREATE INDEX cli_sessions_order ON app.cli_agent_sessions(wid,last_activity_at DESC,key);
CREATE INDEX cli_items_order ON app.cli_agent_items(wid,session_key,seq,ts,legacy_seq);
CREATE INDEX cli_conv_order ON app.cli_agent_conversation(wid,session_key,seq,ts,legacy_seq);
CREATE INDEX cli_conv_turn ON app.cli_agent_conversation(wid,session_key,turn_id);
CREATE INDEX cli_op_session ON app.cli_agent_ops(wid,session_key,created_at,legacy_seq);
CREATE INDEX cli_resync ON app.cli_agent_ops(wid,device_id,status,created_at,id);
CREATE INDEX cli_pending ON app.cli_agent_requests(wid,status,expires_at,id);
CREATE INDEX cli_cards ON app.cli_agent_requests(wid,session_key,status,created_at,id);
CREATE INDEX cli_pending_actions ON app.cli_agent_supervision_actions(wid,status,due_at,legacy_seq);
CREATE INDEX cli_board_key ON app.cli_agent_workbench(wid,session_key,updated_at,legacy_seq);
CREATE INDEX cli_queue ON app.cli_agent_outbox(wid,workbench_id,seq,id);
CREATE INDEX cli_pending_queue ON app.cli_agent_outbox(wid,status,created_at,workbench_id,seq,id);
CREATE INDEX cli_dispatch ON app.cli_agent_outbox(wid,op_id);
CREATE INDEX cli_notes ON app.cli_agent_notes(wid,workbench_id,created_at,id);
CREATE INDEX cli_unpublished ON app.cli_agent_images(wid,created_at,id) WHERE published=0;
CREATE INDEX cli_next_usage ON app.cli_next_step_usage(wid,created_at);
CREATE INDEX cli_attention ON app.cli_session_attention(wid,workspace_id,owner_user_id);
CREATE INDEX cli_translations_age ON app.cli_agent_translations(wid,updated_at,legacy_seq);
CREATE INDEX cli_pending_pastes ON app.cli_agent_pastes(wid,session_key,sent_at,legacy_seq) WHERE item_id IS NULL;

CREATE FUNCTION app.cli_history_image_removed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  UPDATE app.cli_agent_images SET published=0 WHERE wid=OLD.wid AND id=OLD.file_id;
  RETURN OLD;
END $$;
CREATE TRIGGER cli_history_image_removed AFTER DELETE ON app.cli_history_images
  FOR EACH ROW WHEN (OLD.file_id IS NOT NULL) EXECUTE FUNCTION app.cli_history_image_removed();

DO $$
DECLARE t regclass;
BEGIN
 FOREACH t IN ARRAY ARRAY[
  'app.cli_agent_sessions',
  'app.cli_agent_workbench',
  'app.cli_agent_spans',
  'app.cli_summary_settings',
  'app.cli_agent_summaries',
  'app.cli_agent_turns',
  'app.cli_agent_items',
  'app.cli_agent_ops',
  'app.cli_agent_requests',
  'app.cli_agent_supervision',
  'app.cli_agent_supervision_actions',
  'app.cli_agent_outbox',
  'app.cli_agent_queue_state',
  'app.cli_agent_send_requests',
  'app.cli_agent_notes',
  'app.cli_agent_conversation',
  'app.cli_agent_workbench_segments',
  'app.cli_agent_workbench_events',
  'app.cli_agent_abandoned_starts',
  'app.cli_next_step_settings',
  'app.cli_next_step_usage',
  'app.cli_translation_settings',
  'app.cli_agent_images',
  'app.cli_history_images',
  'app.cli_agent_translations',
  'app.cli_agent_translation_verdicts',
  'app.cli_agent_pastes',
  'app.cli_session_attention',
  'app.cli_links', 'app.cli_op_receipts'
 ]::regclass[] LOOP
  PERFORM control.protect(t);
  PERFORM control.guard(t);
  EXECUTE format('CREATE TRIGGER cli_state AFTER INSERT OR UPDATE OR DELETE ON %s FOR EACH ROW EXECUTE FUNCTION app.state_event()',t);
 END LOOP;
END $$;
SELECT control.attach_legacy_seq('app.cli_agent_items','legacy_seq');
SELECT control.attach_legacy_seq('app.cli_agent_conversation','legacy_seq');
SELECT control.attach_legacy_seq('app.cli_agent_ops','legacy_seq');
SELECT control.attach_legacy_seq('app.cli_agent_pastes','legacy_seq');
SELECT control.attach_legacy_seq('app.cli_agent_supervision_actions','legacy_seq');
SELECT control.attach_legacy_seq('app.cli_agent_translations','legacy_seq');
SELECT control.attach_legacy_seq('app.cli_agent_turns','legacy_seq');
SELECT control.attach_legacy_seq('app.cli_agent_workbench','legacy_seq');
SELECT control.attach_legacy_seq('app.cli_agent_spans','id');
-- D15: cli_{summary,translation}_settings(wid,connection_id) -> model_connections(wid,id).
