// Personal secret vault tables (migration 65, design docs/design/nexbot-secrets.md §4).
// Secret values live encrypted in the existing `secrets` table; these tables hold only
// scene names, form structures, request cards and metadata-only audit events.
export const vaultSchema = `
CREATE TABLE IF NOT EXISTS vault_items (
  id TEXT PRIMARY KEY,
  workspace_id TEXT NOT NULL,
  owner_user_id TEXT NOT NULL,
  scene TEXT NOT NULL,
  form_json TEXT NOT NULL CHECK(json_valid(form_json)),
  secret_ref TEXT NOT NULL REFERENCES secrets(id),
  created_by TEXT NOT NULL,
  version INTEGER NOT NULL DEFAULT 1 CHECK(version>0),
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  last_used_at INTEGER,
  deleted_at INTEGER
) STRICT;
CREATE INDEX IF NOT EXISTS vault_items_live ON vault_items(workspace_id, deleted_at, updated_at);

CREATE TABLE IF NOT EXISTS vault_requests (
  id TEXT PRIMARY KEY,
  kind TEXT NOT NULL CHECK(kind IN ('fill','reveal')),
  item_id TEXT REFERENCES vault_items(id),
  scene TEXT,
  form_json TEXT,
  requester TEXT NOT NULL,
  conversation_id TEXT,
  message_id TEXT REFERENCES agent_messages(id),
  cli_request_id TEXT,
  tool_call_id TEXT REFERENCES tool_calls(id),
  status TEXT NOT NULL CHECK(status IN ('pending','provided','dismissed','superseded','expired','revealed')),
  decided_by_session_id TEXT,
  decided_device TEXT,
  created_at INTEGER NOT NULL,
  expires_at INTEGER NOT NULL,
  decided_at INTEGER,
  CHECK(kind='fill' OR item_id IS NOT NULL)
) STRICT;
CREATE INDEX IF NOT EXISTS vault_requests_message ON vault_requests(message_id);
CREATE INDEX IF NOT EXISTS vault_requests_conversation ON vault_requests(conversation_id, status);
CREATE INDEX IF NOT EXISTS vault_requests_cli ON vault_requests(cli_request_id);

CREATE TABLE IF NOT EXISTS vault_events (
  id TEXT PRIMARY KEY,
  item_id TEXT NOT NULL,
  actor TEXT NOT NULL,
  action TEXT NOT NULL CHECK(action IN ('create','update','rename','reveal','use','delete','restore','purge')),
  tool_call_id TEXT,
  sink TEXT,
  channel TEXT,
  created_at INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS vault_events_item ON vault_events(item_id, created_at DESC);
${["INSERT", "UPDATE", "DELETE"].flatMap((op) =>
  ["vault_items", "vault_requests", "vault_events"].map(
    (table) =>
      `CREATE TRIGGER IF NOT EXISTS sync_${table}_${op} AFTER ${op} ON ${table} BEGIN INSERT INTO sync_events(kind,created_at) VALUES('state',CAST(unixepoch('subsec')*1000 AS INTEGER)); END;`,
  ),
).join("\n")}
`;

// Migration 66: optimistic lock version on update fill cards + durable wakeup queue (never alter migration 65 checksum).
// Update cards created before expected_version existed cannot prove their base version, so they expire.
export const vaultSchemaV66 = `
ALTER TABLE vault_requests ADD COLUMN expected_version INTEGER;

CREATE TABLE IF NOT EXISTS vault_wakeups (
  request_id TEXT PRIMARY KEY,
  target_kind TEXT NOT NULL CHECK(target_kind IN ('bot','cli')),
  target_id TEXT NOT NULL,
  conversation_id TEXT,
  content TEXT NOT NULL,
  session_id TEXT NOT NULL,
  source_key TEXT NOT NULL,
  status TEXT NOT NULL CHECK(status IN ('pending','delivered','dead')) DEFAULT 'pending',
  attempts INTEGER NOT NULL DEFAULT 0,
  next_at INTEGER NOT NULL,
  created_at INTEGER NOT NULL,
  delivered_at INTEGER
) STRICT;
CREATE INDEX IF NOT EXISTS vault_wakeups_pending ON vault_wakeups(status, next_at);

UPDATE vault_requests SET status='expired' WHERE kind='fill' AND status='pending' AND item_id IS NOT NULL AND expected_version IS NULL;
`;
