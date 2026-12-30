// Agent mode ("cli-agent") tables, migration 50. The SQL lives in a TS string,
// like todo-schema.ts, because the build copies only a fixed set of .sql files.
// No sync_events triggers: these tables change constantly, and a trigger would
// make every client refetch the whole state each time. The hub calls changed()
// itself when the waiting/running counts move.
export const cliSpanSchema = `
CREATE TABLE cli_agent_spans (
  id INTEGER PRIMARY KEY, session_key TEXT NOT NULL REFERENCES cli_agent_sessions(key) ON DELETE CASCADE,
  state TEXT NOT NULL CHECK(state IN ('running','waiting')), started_at INTEGER NOT NULL, ended_at INTEGER
) STRICT;
CREATE INDEX cli_agent_spans_time ON cli_agent_spans(started_at);
CREATE UNIQUE INDEX cli_agent_spans_open ON cli_agent_spans(session_key) WHERE ended_at IS NULL;
CREATE INDEX cli_agent_spans_session_time ON cli_agent_spans(session_key,started_at);
`;
export const cliSummarySchema = `
CREATE TABLE cli_summary_settings (
  id INTEGER PRIMARY KEY CHECK(id=1), connection_id TEXT REFERENCES model_connections(id), model TEXT,
  version INTEGER NOT NULL, CHECK((connection_id IS NULL) = (model IS NULL))
) STRICT;
CREATE TABLE cli_agent_summaries (
  session_key TEXT PRIMARY KEY REFERENCES cli_agent_sessions(key) ON DELETE CASCADE,
  summary_json TEXT NOT NULL, covered_until INTEGER NOT NULL, covered_turn_id TEXT NOT NULL,
  model TEXT NOT NULL, generated_at INTEGER NOT NULL
) STRICT;
CREATE INDEX assistant_usage_summary_day ON assistant_usage(created_at) WHERE purpose='cli-session-summary';
ALTER TABLE cli_agent_sessions ADD COLUMN summary_attempt_at INTEGER NOT NULL DEFAULT 0;
CREATE INDEX cli_agent_turns_ended ON cli_agent_turns(session_key,ended_at,turn_id) WHERE ended_at IS NOT NULL;
`;
// Progress can exist before a session has produced a valid summary.
export const cliSummaryRetrySchema = `
ALTER TABLE cli_agent_summaries RENAME TO cli_agent_summaries_v73;
CREATE TABLE cli_agent_summaries (
  session_key TEXT PRIMARY KEY REFERENCES cli_agent_sessions(key) ON DELETE CASCADE,
  summary_json TEXT, covered_until INTEGER NOT NULL DEFAULT 0, covered_turn_id TEXT NOT NULL DEFAULT '',
  model TEXT, generated_at INTEGER,
  failures INTEGER NOT NULL DEFAULT 0, failed_batch TEXT, retry_at INTEGER NOT NULL DEFAULT 0
) STRICT;
INSERT INTO cli_agent_summaries(session_key,summary_json,covered_until,covered_turn_id,model,generated_at)
  SELECT session_key,summary_json,covered_until,covered_turn_id,model,generated_at FROM cli_agent_summaries_v73;
DROP TABLE cli_agent_summaries_v73;
`;
// v74 combined parse and transport failures. Carry that history into backoff only.
export const cliSummaryFailureKindsSchema = `
ALTER TABLE cli_agent_summaries RENAME COLUMN failures TO transient_failures;
ALTER TABLE cli_agent_summaries ADD COLUMN parse_failures INTEGER NOT NULL DEFAULT 0;
`;
export const cliTurnSchema = `
CREATE TABLE cli_agent_turns (
  session_key TEXT NOT NULL REFERENCES cli_agent_sessions(key) ON DELETE CASCADE,
  turn_id TEXT NOT NULL, started_at INTEGER NOT NULL, ended_at INTEGER,
  outcome TEXT NOT NULL CHECK(outcome IN ('open','end','error','interrupted')),
  digest_json TEXT NOT NULL, updated_at INTEGER NOT NULL, PRIMARY KEY(session_key,turn_id)
) STRICT;
CREATE INDEX cli_agent_turns_time ON cli_agent_turns(started_at);
`;

export const cliAgentSchema = `
CREATE TABLE cli_agent_sessions (
  key TEXT PRIMARY KEY,
  device_id TEXT NOT NULL,
  engine TEXT NOT NULL CHECK (engine IN ('claude','codex')),
  native_id TEXT NOT NULL,
  config_dir TEXT NOT NULL,
  cwd TEXT NOT NULL,
  title TEXT NOT NULL DEFAULT '',
  git_branch TEXT,
  state TEXT NOT NULL CHECK (state IN ('running','waiting','idle','stopped')),
  waiting_for TEXT,
  live_in TEXT CHECK (live_in IN ('nexbot','terminal','desktop','background')),
  terminal TEXT,
  model TEXT,
  cli_version TEXT,
  last_activity_at INTEGER NOT NULL,
  hidden INTEGER NOT NULL DEFAULT 0 CHECK (hidden IN (0,1)),
  first_seen_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
) STRICT;
CREATE INDEX cli_agent_sessions_recent ON cli_agent_sessions(device_id, last_activity_at DESC);

CREATE TABLE cli_agent_items (
  session_key TEXT NOT NULL REFERENCES cli_agent_sessions(key) ON DELETE CASCADE,
  item_id TEXT NOT NULL,
  ts INTEGER NOT NULL,
  body TEXT NOT NULL,
  PRIMARY KEY (session_key, item_id)
) STRICT;
CREATE INDEX cli_agent_items_ts ON cli_agent_items(session_key, ts);

CREATE TABLE cli_agent_ops (
  id TEXT PRIMARY KEY,
  device_id TEXT NOT NULL,
  session_key TEXT,
  op TEXT NOT NULL,
  args_json TEXT NOT NULL,
  status TEXT NOT NULL CHECK (status IN ('sent','succeeded','failed','unknown')),
  error_code TEXT,
  created_by TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  finished_at INTEGER
) STRICT;
`;

// Migration 51: pending permission / question requests from the Claude hook
// (design section 8) and the supervisor's settings and action log (section 9).
// The request text is encrypted at rest like cached transcript items; `tool`
// is only a tool name. No sync_events triggers, for the same reason as above.
export const cliAgentRequestSchema = `
CREATE TABLE cli_agent_requests (
  id TEXT PRIMARY KEY,
  session_key TEXT NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('permission','question')),
  tool TEXT NOT NULL,
  summary_json TEXT NOT NULL,
  options_json TEXT,
  status TEXT NOT NULL CHECK (status IN ('pending','answered','resolved','expired')),
  decided_by TEXT,
  decision_json TEXT,
  created_at INTEGER NOT NULL,
  expires_at INTEGER NOT NULL
) STRICT;
CREATE INDEX cli_agent_requests_session ON cli_agent_requests(session_key, status);
CREATE INDEX cli_agent_requests_pending ON cli_agent_requests(status, expires_at);

CREATE TABLE cli_agent_supervision (
  scope TEXT PRIMARY KEY,
  settings_json TEXT NOT NULL,
  updated_at INTEGER NOT NULL
) STRICT;

CREATE TABLE cli_agent_supervision_actions (
  id TEXT PRIMARY KEY,
  session_key TEXT NOT NULL,
  turn INTEGER NOT NULL,
  ended_at INTEGER NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('retry','usage_limit','wakeup')),
  attempt INTEGER NOT NULL,
  due_at INTEGER NOT NULL,
  status TEXT NOT NULL CHECK (status IN ('pending','sent','recovered','skipped','failed','cancelled')),
  reason TEXT,
  created_at INTEGER NOT NULL,
  finished_at INTEGER,
  UNIQUE (session_key, turn, ended_at)
) STRICT;
CREATE INDEX cli_agent_supervision_actions_session ON cli_agent_supervision_actions(session_key, created_at);
CREATE INDEX cli_agent_supervision_actions_due ON cli_agent_supervision_actions(status, due_at);
`;

// Migration 55 (workbench plan section 3): the engine column becomes an open
// Harness id, and the workbench gets logical sessions, the outbox queue and
// per-queue state. `cli_agent_sessions` must be rebuilt without the fixed
// engine CHECK; the copy runs with foreign keys off so the drop cannot cascade
// into the cached items. Sensitive text (outbox bodies) is encrypted by the
// store like transcript items, never here.
export const cliAgentSessionsRebuild = `
CREATE TABLE cli_agent_sessions_m55 (
  key TEXT PRIMARY KEY,
  device_id TEXT NOT NULL,
  engine TEXT NOT NULL,
  native_id TEXT NOT NULL,
  config_dir TEXT NOT NULL,
  cwd TEXT NOT NULL,
  title TEXT NOT NULL DEFAULT '',
  git_branch TEXT,
  state TEXT NOT NULL CHECK (state IN ('running','waiting','idle','stopped')),
  waiting_for TEXT,
  live_in TEXT CHECK (live_in IN ('nexbot','terminal','desktop','background')),
  terminal TEXT,
  model TEXT,
  cli_version TEXT,
  last_activity_at INTEGER NOT NULL,
  hidden INTEGER NOT NULL DEFAULT 0 CHECK (hidden IN (0,1)),
  first_seen_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
) STRICT;
INSERT INTO cli_agent_sessions_m55
  SELECT key,device_id,engine,native_id,config_dir,cwd,title,git_branch,state,waiting_for,live_in,terminal,model,cli_version,last_activity_at,hidden,first_seen_at,updated_at
  FROM cli_agent_sessions;
DROP TABLE cli_agent_sessions;
ALTER TABLE cli_agent_sessions_m55 RENAME TO cli_agent_sessions;
CREATE INDEX cli_agent_sessions_recent ON cli_agent_sessions(device_id, last_activity_at DESC);
`;

export const cliAgentWorkbenchSchema = `
CREATE TABLE cli_agent_workbench (
  id TEXT PRIMARY KEY,
  session_key TEXT,
  device_id TEXT,
  engine TEXT,
  cwd TEXT NOT NULL DEFAULT '',
  parent_id TEXT REFERENCES cli_agent_workbench(id),
  kind TEXT NOT NULL DEFAULT 'main' CHECK (kind IN ('main','fork','side')),
  title TEXT NOT NULL DEFAULT '',
  archived INTEGER NOT NULL DEFAULT 0 CHECK (archived IN (0,1)),
  deleted_at INTEGER,
  version INTEGER NOT NULL DEFAULT 1,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
) STRICT;
CREATE INDEX cli_agent_workbench_key ON cli_agent_workbench(session_key);
CREATE INDEX cli_agent_workbench_children ON cli_agent_workbench(parent_id, created_at);

CREATE TABLE cli_agent_outbox (
  id TEXT PRIMARY KEY,
  workbench_id TEXT NOT NULL REFERENCES cli_agent_workbench(id),
  session_key TEXT NOT NULL,
  seq INTEGER NOT NULL,
  client_message_id TEXT NOT NULL,
  request_id TEXT NOT NULL,
  body TEXT NOT NULL,
  revises_message_id TEXT,
  delivery TEXT NOT NULL CHECK (delivery IN ('send','queue','steer')),
  status TEXT NOT NULL CHECK (status IN ('pending','claimed','sent','confirmed','failed','withdrawn','uncertain')),
  error_code TEXT,
  /** the cli_agent_ops row of the dispatch in flight or last attempted */
  op_id TEXT,
  version INTEGER NOT NULL DEFAULT 1,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  UNIQUE (workbench_id, client_message_id)
) STRICT;
CREATE INDEX cli_agent_outbox_queue ON cli_agent_outbox(workbench_id, seq);

CREATE TABLE cli_agent_queue_state (
  workbench_id TEXT PRIMARY KEY REFERENCES cli_agent_workbench(id),
  session_key TEXT NOT NULL,
  paused INTEGER NOT NULL DEFAULT 0 CHECK (paused IN (0,1)),
  pause_reason TEXT,
  next_seq INTEGER NOT NULL DEFAULT 1,
  updated_at INTEGER NOT NULL
) STRICT;

CREATE TABLE cli_agent_send_requests (
  request_id TEXT PRIMARY KEY,
  fingerprint TEXT NOT NULL,
  outbox_id TEXT,
  created_at INTEGER NOT NULL
) STRICT;
`;

// Migration 56: annotations on a conversation's messages. Keyed by the logical
// workbench session, so a resume that changes the native key keeps the notes.
// The quoted excerpt and the note text are encrypted by the store (one JSON
// blob in `content`) like outbox bodies; offsets, ids and the message id are
// not sensitive. `version` guards concurrent edits from two clients. New
// table only: no existing row is touched.
export const cliAgentNotesSchema = `
CREATE TABLE cli_agent_notes (
  id TEXT PRIMARY KEY,
  workbench_id TEXT NOT NULL REFERENCES cli_agent_workbench(id),
  message_id TEXT NOT NULL,
  num INTEGER NOT NULL DEFAULT 1,
  sel_start INTEGER,
  sel_end INTEGER,
  content TEXT NOT NULL,
  version INTEGER NOT NULL DEFAULT 1,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
) STRICT;
CREATE INDEX cli_agent_notes_session ON cli_agent_notes(workbench_id, created_at, id);
`;

// Migration 62: NexAgent multi-agent collaboration ("协作", code name `team`).
// Rebuilds `cli_agent_workbench` so `kind` accepts 'worker' (rows and FKs are
// preserved with foreign_keys=OFF during the swap), and adds the collaboration
// ledger tables and settings table (docs/design/nexagent-multi-agent.md §8.1).
// Sensitive text (task specs, reports, mail bodies, run summaries) is encrypted
// at rest via CoreStore.encrypt() like transcript items and outbox bodies.
export const cliAgentWorkbenchWorkerRebuild = `
CREATE TABLE cli_agent_workbench_m62 (
  id TEXT PRIMARY KEY,
  session_key TEXT,
  device_id TEXT,
  engine TEXT,
  cwd TEXT NOT NULL DEFAULT '',
  parent_id TEXT REFERENCES cli_agent_workbench(id),
  kind TEXT NOT NULL DEFAULT 'main' CHECK (kind IN ('main','fork','side','worker')),
  title TEXT NOT NULL DEFAULT '',
  archived INTEGER NOT NULL DEFAULT 0 CHECK (archived IN (0,1)),
  deleted_at INTEGER,
  version INTEGER NOT NULL DEFAULT 1,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
) STRICT;
INSERT INTO cli_agent_workbench_m62
  SELECT id,session_key,device_id,engine,cwd,parent_id,kind,title,archived,deleted_at,version,created_at,updated_at
  FROM cli_agent_workbench;
DROP TABLE cli_agent_workbench;
ALTER TABLE cli_agent_workbench_m62 RENAME TO cli_agent_workbench;
CREATE INDEX cli_agent_workbench_key ON cli_agent_workbench(session_key);
CREATE INDEX cli_agent_workbench_children ON cli_agent_workbench(parent_id, created_at);
`;

export const cliAgentTeamSchema = `
CREATE TABLE cli_team_runs (
  id TEXT PRIMARY KEY,
  lead_key TEXT NOT NULL,
  device_id TEXT NOT NULL,
  title TEXT NOT NULL,
  cwd TEXT NOT NULL,
  limits_json TEXT NOT NULL,
  status TEXT NOT NULL CHECK (status IN ('active','paused','finished','cancelled')),
  limit_hit TEXT,
  summary TEXT,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  finished_at INTEGER
) STRICT;
CREATE INDEX cli_team_runs_lead ON cli_team_runs(lead_key, created_at DESC);
CREATE UNIQUE INDEX cli_team_runs_one_live ON cli_team_runs(lead_key) WHERE status IN ('active','paused');

CREATE TABLE cli_team_workers (
  id TEXT PRIMARY KEY,
  run_id TEXT NOT NULL REFERENCES cli_team_runs(id),
  name TEXT NOT NULL,
  engine TEXT NOT NULL,
  device_id TEXT NOT NULL,
  session_key TEXT,
  workbench_id TEXT,
  cwd TEXT NOT NULL,
  base_ref TEXT,
  role TEXT,
  title TEXT NOT NULL DEFAULT '',
  permissions TEXT NOT NULL,
  model TEXT,
  effort TEXT,
  status TEXT NOT NULL CHECK (status IN ('starting','active','stopped','failed')),
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  UNIQUE (run_id, name)
) STRICT;
CREATE INDEX cli_team_workers_session ON cli_team_workers(session_key);
CREATE INDEX cli_team_workers_run ON cli_team_workers(run_id, created_at);

CREATE TABLE cli_team_tasks (
  id TEXT PRIMARY KEY,
  run_id TEXT NOT NULL REFERENCES cli_team_runs(id),
  worker_id TEXT REFERENCES cli_team_workers(id),
  role TEXT,
  title TEXT NOT NULL,
  spec TEXT NOT NULL,
  launch_json TEXT,
  after_json TEXT NOT NULL DEFAULT '[]',
  status TEXT NOT NULL CHECK (status IN ('waiting','ready','running','succeeded','failed','blocked','cancelled')),
  rounds INTEGER NOT NULL DEFAULT 0,
  result TEXT,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
) STRICT;
CREATE INDEX cli_team_tasks_run ON cli_team_tasks(run_id, created_at);

CREATE TABLE cli_team_dispatches (
  id TEXT PRIMARY KEY,
  task_id TEXT NOT NULL REFERENCES cli_team_tasks(id),
  worker_id TEXT NOT NULL REFERENCES cli_team_workers(id),
  start_op_id TEXT,
  retry_of TEXT,
  failures INTEGER NOT NULL DEFAULT 0,
  status TEXT NOT NULL CHECK (status IN ('starting','running','reported','failed','stopped','unknown')),
  nudged_turn INTEGER,
  last_action_turn INTEGER,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  settled_at INTEGER
) STRICT;
CREATE INDEX cli_team_dispatches_worker ON cli_team_dispatches(worker_id, created_at DESC);
CREATE INDEX cli_team_dispatches_task ON cli_team_dispatches(task_id, created_at DESC);

CREATE TABLE cli_team_mail (
  id TEXT PRIMARY KEY,
  run_id TEXT NOT NULL REFERENCES cli_team_runs(id),
  seq INTEGER NOT NULL,
  sender TEXT NOT NULL,
  recipient TEXT NOT NULL,
  type TEXT NOT NULL CHECK (type IN ('task','report','question','answer','escalation','message','notice')),
  subject TEXT NOT NULL,
  body TEXT NOT NULL,
  payload_json TEXT,
  status TEXT NOT NULL CHECK (status IN ('pending','queued','delivered','read','held')),
  hold_reason TEXT,
  outbox_id TEXT,
  reply_to TEXT,
  created_at INTEGER NOT NULL,
  delivered_at INTEGER,
  read_at INTEGER,
  UNIQUE (run_id, seq)
) STRICT;
CREATE INDEX cli_team_mail_pending ON cli_team_mail(status, created_at);
CREATE INDEX cli_team_mail_recipient ON cli_team_mail(run_id, recipient, seq);

CREATE TABLE cli_team_settings (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  settings_json TEXT NOT NULL,
  updated_at INTEGER NOT NULL
) STRICT;
`;

/** User-named favorite Git worktrees, migration 80. Stored per account workspace
 * so aliases sync across Web, Windows, Android, macOS, and iOS. */
export const cliWorktreeAliasesSchema = `
CREATE TABLE IF NOT EXISTS cli_worktree_aliases (
  id TEXT PRIMARY KEY,
  device_id TEXT NOT NULL,
  repo_root TEXT NOT NULL,
  repo_root_key TEXT NOT NULL,
  path TEXT NOT NULL,
  path_key TEXT NOT NULL,
  name TEXT NOT NULL,
  last_used_at INTEGER,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  UNIQUE (device_id, path_key)
) STRICT;
CREATE INDEX IF NOT EXISTS cli_worktree_aliases_repo
  ON cli_worktree_aliases(device_id, repo_root_key, last_used_at DESC, updated_at DESC);
`;

/** Canonical (epoch, seq) ordering for cached transcript items, migration 88.
 * Additive columns keep legacy rows (seq=0, epoch=1) valid while letting new
 * harness records sort strictly by native sequence instead of clock timestamps. */
export const cliItemsSeqSchema = `
ALTER TABLE cli_agent_items ADD COLUMN seq INTEGER NOT NULL DEFAULT 0;
ALTER TABLE cli_agent_items ADD COLUMN epoch INTEGER NOT NULL DEFAULT 1;
CREATE INDEX IF NOT EXISTS cli_agent_items_order
  ON cli_agent_items(session_key, seq, ts);
`;

/** The raw item cache serves old clients and tools. A long run must not evict
 * its own prompt or previous answers from the offline conversation. */
export const cliConversationSchema = `
CREATE TABLE cli_agent_conversation (
  session_key TEXT NOT NULL REFERENCES cli_agent_sessions(key) ON DELETE CASCADE,
  item_id TEXT NOT NULL, turn_id TEXT NOT NULL,
  ts INTEGER NOT NULL, seq INTEGER NOT NULL, epoch INTEGER NOT NULL,
  body TEXT NOT NULL,
  PRIMARY KEY(session_key, item_id)
) STRICT;
CREATE INDEX cli_agent_conversation_turn ON cli_agent_conversation(session_key, turn_id);
CREATE INDEX cli_agent_conversation_order ON cli_agent_conversation(session_key, seq, ts);
`;

/** End-to-end durable idempotency receipts for mutating `cli.team.call` writes keyed by stable `requestId` (R09, migration 116). */
export const cliTeamCallReceiptsSchema = `
CREATE TABLE IF NOT EXISTS cli_team_call_receipts (
  caller_key TEXT NOT NULL,
  command TEXT NOT NULL,
  request_id TEXT NOT NULL,
  status TEXT NOT NULL CHECK (status IN ('in_progress','done','unknown')),
  result_json TEXT,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  PRIMARY KEY (caller_key, command, request_id)
) STRICT;
CREATE INDEX IF NOT EXISTS cli_team_call_receipts_updated ON cli_team_call_receipts(updated_at);
`;

/** Migration 133: which accounts are an endpoint and key, and which of them lead agents may use.
 * The key stays on the computer; `api_json` has the endpoint, the model and the key's last characters. */
export const cliAccountApiSchema = `
ALTER TABLE cli_agent_accounts ADD COLUMN api_json TEXT;
ALTER TABLE cli_agent_accounts ADD COLUMN team INTEGER NOT NULL DEFAULT 0 CHECK (team IN (0,1));
`;

/** Migration 144: non-secret AGY account-pool endpoint metadata (`gatewayUrl` only; machine tokens stay on device). */
export const cliAccountPoolSchema = `
ALTER TABLE cli_agent_accounts ADD COLUMN pool_json TEXT;
`;

/** Migration 101: per-device CLI account metadata cache, logical session segments
 * (for in-place cross-account switching / handoff), and synthetic switch events.
 * Account credentials stay strictly on the device node; never stored here. */
export const cliAccountsAndSegmentsSchema = `
CREATE TABLE IF NOT EXISTS cli_agent_accounts (
  device_id TEXT NOT NULL,
  account_id TEXT NOT NULL,
  engine TEXT NOT NULL,
  name TEXT NOT NULL,
  built_in INTEGER NOT NULL CHECK (built_in IN (0,1)),
  is_default INTEGER NOT NULL CHECK (is_default IN (0,1)),
  shared_home INTEGER NOT NULL CHECK (shared_home IN (0,1)),
  continuation_key TEXT NOT NULL,
  dir_label TEXT NOT NULL DEFAULT '',
  status TEXT NOT NULL CHECK (status IN ('ok','unauth','missing','conflict','unknown')),
  status_detail TEXT,
  quota_json TEXT,
  updated_at INTEGER NOT NULL,
  PRIMARY KEY (device_id, account_id)
) STRICT;
CREATE INDEX IF NOT EXISTS cli_agent_accounts_device_engine
  ON cli_agent_accounts(device_id, engine);

CREATE TABLE IF NOT EXISTS cli_agent_workbench_segments (
  workbench_id TEXT NOT NULL REFERENCES cli_agent_workbench(id) ON DELETE CASCADE,
  seq INTEGER NOT NULL,
  session_key TEXT NOT NULL,
  account_id TEXT,
  account_name TEXT NOT NULL DEFAULT '',
  transition TEXT NOT NULL DEFAULT 'initial' CHECK (transition IN ('initial','native','handoff')),
  created_at INTEGER NOT NULL,
  PRIMARY KEY (workbench_id, seq),
  UNIQUE (session_key)
) STRICT;
CREATE INDEX IF NOT EXISTS cli_agent_workbench_segments_key
  ON cli_agent_workbench_segments(session_key);

CREATE TABLE IF NOT EXISTS cli_agent_workbench_events (
  id TEXT PRIMARY KEY,
  workbench_id TEXT NOT NULL REFERENCES cli_agent_workbench(id) ON DELETE CASCADE,
  after_session_key TEXT NOT NULL,
  after_turn_id TEXT,
  account_id TEXT,
  account_name TEXT NOT NULL DEFAULT '',
  transition TEXT NOT NULL CHECK (transition IN ('native','handoff')),
  pending INTEGER NOT NULL DEFAULT 0 CHECK (pending IN (0,1)),
  created_at INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS cli_agent_workbench_events_wb
  ON cli_agent_workbench_events(workbench_id, created_at, id);

CREATE TABLE IF NOT EXISTS cli_agent_abandoned_starts (
  op_id TEXT PRIMARY KEY,
  workbench_id TEXT NOT NULL,
  session_key TEXT,
  device_id TEXT NOT NULL,
  stopped INTEGER NOT NULL DEFAULT 0 CHECK (stopped IN (0,1)),
  created_at INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS cli_agent_abandoned_starts_key
  ON cli_agent_abandoned_starts(session_key) WHERE session_key IS NOT NULL;

ALTER TABLE cli_agent_sessions ADD COLUMN account_id TEXT;
ALTER TABLE cli_agent_workbench ADD COLUMN active_account_id TEXT;
ALTER TABLE cli_agent_workbench ADD COLUMN pending_handoff_json TEXT;
`;

/** Global and per-Bot default harness/model/effort for Bot-initiated `cli.start` dispatches (migration 106). */
export const cliDispatchDefaultsSchema = `
CREATE TABLE IF NOT EXISTS cli_dispatch_defaults (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  settings_json TEXT NOT NULL,
  updated_at INTEGER NOT NULL
) STRICT;
`;

/** Workspace toggle for automatic next-step prompt suggestions in Agent sessions (migration 108). */
export const cliNextStepSchema = `
CREATE TABLE IF NOT EXISTS cli_next_step_settings (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  enabled INTEGER NOT NULL DEFAULT 0 CHECK (enabled IN (0, 1)),
  updated_at INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX IF NOT EXISTS assistant_usage_next_step_day ON assistant_usage(created_at) WHERE purpose='cli-next-step';
`;

/** Workspace-level usage tracking for automatic next-step prompt suggestions (migration 109). */
export const cliNextStepUsageSchema = `
CREATE TABLE IF NOT EXISTS cli_next_step_usage (
  id TEXT PRIMARY KEY,
  purpose TEXT NOT NULL DEFAULT 'cli-next-step',
  model TEXT NOT NULL,
  status TEXT NOT NULL,
  reserved_tokens INTEGER NOT NULL,
  input_tokens INTEGER,
  cache_read INTEGER,
  cache_write INTEGER,
  output_tokens INTEGER,
  created_at INTEGER NOT NULL,
  finished_at INTEGER
) STRICT;
CREATE INDEX IF NOT EXISTS cli_next_step_usage_day ON cli_next_step_usage(created_at);
`;
