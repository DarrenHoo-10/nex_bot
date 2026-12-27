-- Tables and unique indexes of the old Core at schema 143, generated from an empty workspace. Keep in step with the old store.
CREATE TABLE model_limit_overrides (provider TEXT NOT NULL, endpoint TEXT NOT NULL, model TEXT NOT NULL, context_window INTEGER, max_output_tokens INTEGER, context_budget INTEGER, PRIMARY KEY(provider,endpoint,model));
CREATE TABLE schema_migrations (
 version INTEGER PRIMARY KEY CHECK (version > 0),
 checksum TEXT NOT NULL,
 applied_at INTEGER NOT NULL
 ) STRICT;
CREATE TABLE users (
 id TEXT PRIMARY KEY,
 display_name TEXT NOT NULL,
 status TEXT NOT NULL CHECK (status IN ('active','disabled','deleted')),
 created_at INTEGER NOT NULL,
 version INTEGER NOT NULL DEFAULT 1 CHECK (version > 0)
 , nickname TEXT, email TEXT) STRICT;
CREATE TABLE workspaces (
 id TEXT PRIMARY KEY,
 core_id TEXT NOT NULL UNIQUE,
 singleton INTEGER NOT NULL DEFAULT 1 UNIQUE CHECK (singleton = 1),
 owner_user_id TEXT NOT NULL REFERENCES users(id) ON DELETE RESTRICT,
 name TEXT NOT NULL,
 status TEXT NOT NULL CHECK (status IN ('active','disabled','deleted')),
 created_at INTEGER NOT NULL,
 version INTEGER NOT NULL DEFAULT 1 CHECK (version > 0)
 ) STRICT;
CREATE TABLE memberships (
 workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE RESTRICT,
 user_id TEXT NOT NULL REFERENCES users(id) ON DELETE RESTRICT,
 status TEXT NOT NULL CHECK (status IN ('active','revoked')),
 created_at INTEGER NOT NULL,
 version INTEGER NOT NULL DEFAULT 1 CHECK (version > 0),
 PRIMARY KEY (workspace_id, user_id)
 ) STRICT;
CREATE TABLE external_identities (
 id TEXT PRIMARY KEY,
 user_id TEXT NOT NULL REFERENCES users(id) ON DELETE RESTRICT,
 protocol TEXT NOT NULL CHECK (protocol IN ('native-v1','oidc')),
 issuer TEXT NOT NULL COLLATE BINARY,
 subject TEXT NOT NULL COLLATE BINARY,
 status TEXT NOT NULL CHECK (status IN ('active','revoked')),
 created_at INTEGER NOT NULL,
 revoked_at INTEGER,
 UNIQUE (protocol, issuer, subject),
 UNIQUE (id, user_id),
 UNIQUE (id, user_id, protocol),
 CHECK ((status = 'revoked') = (revoked_at IS NOT NULL))
 ) STRICT;
CREATE TABLE user_sessions (
 id TEXT PRIMARY KEY,
 workspace_id TEXT NOT NULL,
 user_id TEXT NOT NULL,
 token_hash TEXT NOT NULL UNIQUE CHECK (length(token_hash) = 64),
 protocol TEXT NOT NULL CHECK (protocol IN ('local','native-v1','oidc')),
 external_identity_id TEXT,
 upstream_session_ref TEXT,
 revocation_mode TEXT NOT NULL CHECK (revocation_mode IN ('local','native_status','session_expiry','introspection')),
 status_checked_at INTEGER,
 created_at INTEGER NOT NULL,
 expires_at INTEGER NOT NULL,
 revoked_at INTEGER,
 version INTEGER NOT NULL DEFAULT 1 CHECK (version > 0),
 UNIQUE (id, workspace_id, user_id),
 FOREIGN KEY (workspace_id, user_id) REFERENCES memberships(workspace_id, user_id),
 FOREIGN KEY (external_identity_id, user_id, protocol) REFERENCES external_identities(id, user_id, protocol),
 CHECK (expires_at > created_at),
 CHECK ((protocol = 'local' AND external_identity_id IS NULL AND revocation_mode = 'local')
 OR (protocol = 'native-v1' AND external_identity_id IS NOT NULL AND upstream_session_ref IS NOT NULL AND revocation_mode = 'native_status')
 OR (protocol = 'oidc' AND external_identity_id IS NOT NULL AND revocation_mode IN ('session_expiry','introspection'))),
 CHECK (revocation_mode != 'introspection' OR upstream_session_ref IS NOT NULL)
 ) STRICT;
CREATE TABLE login_transactions (
 id TEXT PRIMARY KEY,
 provider_id TEXT NOT NULL,
 protocol TEXT NOT NULL CHECK (protocol IN ('native-v1','oidc')),
 client_binding_hash TEXT NOT NULL CHECK (length(client_binding_hash) = 64),
 nonce_hash TEXT NOT NULL UNIQUE CHECK (length(nonce_hash) = 64),
 status TEXT NOT NULL CHECK (status IN ('pending','consumed','denied','expired')),
 state_hash TEXT UNIQUE,
 secret_ref TEXT,  challenge_json TEXT CHECK (challenge_json IS NULL OR json_valid(challenge_json)),
 attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
 created_at INTEGER NOT NULL,
 expires_at INTEGER NOT NULL,
 consumed_at INTEGER,
 version INTEGER NOT NULL DEFAULT 1 CHECK (version > 0),
 CHECK (expires_at > created_at),
 CHECK ((status = 'consumed') = (consumed_at IS NOT NULL)),
 CHECK (protocol != 'oidc' OR state_hash IS NOT NULL),
 CHECK (protocol != 'oidc' OR status != 'pending' OR secret_ref IS NOT NULL),
 CHECK (status = 'pending' OR secret_ref IS NULL)
 ) STRICT;
CREATE TABLE model_connections (
 id TEXT PRIMARY KEY,
 workspace_id TEXT NOT NULL,
 owner_user_id TEXT NOT NULL,
 display_name TEXT NOT NULL,
 provider_id TEXT NOT NULL,
 endpoint TEXT NOT NULL,
 credential_ref TEXT,
 default_model TEXT NOT NULL,
 status TEXT NOT NULL CHECK (status IN ('active','disabled','revoked')),
 created_at INTEGER NOT NULL,
 version INTEGER NOT NULL DEFAULT 1 CHECK (version > 0), enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0,1)), is_default INTEGER NOT NULL DEFAULT 0 CHECK (is_default IN (0,1)), sort_order INTEGER NOT NULL DEFAULT 0,
 UNIQUE (id, workspace_id, owner_user_id),
 FOREIGN KEY (workspace_id, owner_user_id) REFERENCES memberships(workspace_id, user_id),
 CHECK (status != 'active' OR credential_ref IS NOT NULL)
 ) STRICT;
CREATE TABLE bots (
 id TEXT PRIMARY KEY,
 workspace_id TEXT NOT NULL,
 owner_user_id TEXT NOT NULL,
 name TEXT NOT NULL,
 instructions TEXT NOT NULL,
 model_connection_id TEXT,
 model_id TEXT,
 status TEXT NOT NULL CHECK (status IN ('active','archived','deleted')),
 legacy_id TEXT UNIQUE,
 created_at INTEGER NOT NULL,
 version INTEGER NOT NULL DEFAULT 1 CHECK (version > 0), memory_epoch INTEGER NOT NULL DEFAULT 0,
 UNIQUE (id, workspace_id, owner_user_id),
 FOREIGN KEY (workspace_id, owner_user_id) REFERENCES memberships(workspace_id, user_id),
 FOREIGN KEY (model_connection_id, workspace_id, owner_user_id) REFERENCES model_connections(id, workspace_id, owner_user_id)
 ) STRICT;
CREATE TABLE conversations (
 id TEXT PRIMARY KEY,
 workspace_id TEXT NOT NULL,
 owner_user_id TEXT NOT NULL,
 bot_id TEXT NOT NULL,
 title TEXT NOT NULL,
 status TEXT NOT NULL CHECK (status IN ('open','archived','deleted')),
 legacy_thread_id TEXT UNIQUE,
 next_input_seq INTEGER NOT NULL DEFAULT 1 CHECK (next_input_seq > 0),
 created_at INTEGER NOT NULL,
 version INTEGER NOT NULL DEFAULT 1 CHECK (version > 0),
 UNIQUE (id, workspace_id, owner_user_id, bot_id),
 FOREIGN KEY (bot_id, workspace_id, owner_user_id) REFERENCES bots(id, workspace_id, owner_user_id)
 ) STRICT;
CREATE TABLE bot_policies (
 bot_id TEXT PRIMARY KEY,
 workspace_id TEXT NOT NULL,
 owner_user_id TEXT NOT NULL,
 policy_json TEXT NOT NULL CHECK (json_valid(policy_json)),
 approval_mode TEXT NOT NULL CHECK (approval_mode IN ('ask','allow_scoped')),
 version INTEGER NOT NULL DEFAULT 1 CHECK (version > 0),
 FOREIGN KEY (bot_id, workspace_id, owner_user_id) REFERENCES bots(id, workspace_id, owner_user_id)
 ) STRICT;
CREATE TABLE runtime_sessions (
 id TEXT PRIMARY KEY,
 workspace_id TEXT NOT NULL,
 owner_user_id TEXT NOT NULL,
 conversation_id TEXT NOT NULL,
 bot_id TEXT NOT NULL,
 storage_key TEXT NOT NULL UNIQUE,
 sdk_version TEXT NOT NULL,
 format_version TEXT NOT NULL,
 status TEXT NOT NULL CHECK (status IN ('active','closed','invalid')),
 created_at INTEGER NOT NULL,
 version INTEGER NOT NULL DEFAULT 1 CHECK (version > 0),
 UNIQUE (id, workspace_id, owner_user_id, conversation_id, bot_id),
 UNIQUE (id, workspace_id, owner_user_id, conversation_id),
 FOREIGN KEY (conversation_id, workspace_id, owner_user_id, bot_id) REFERENCES conversations(id, workspace_id, owner_user_id, bot_id)
 ) STRICT;
CREATE TABLE tasks (
 id TEXT PRIMARY KEY,
 workspace_id TEXT NOT NULL,
 owner_user_id TEXT NOT NULL,
 conversation_id TEXT NOT NULL,
 bot_id TEXT NOT NULL,
 initiated_by_session_id TEXT NOT NULL,
 authorized_session_id TEXT NOT NULL,
 objective TEXT NOT NULL,
 status TEXT NOT NULL CHECK (status IN ('queued','running','awaiting_approval','paused','needs_reconciliation','cancelling','succeeded','failed','cancelled')),
 legacy_max_model_calls INTEGER NOT NULL CHECK (legacy_max_model_calls > 0),
 legacy_max_tool_calls INTEGER NOT NULL CHECK (legacy_max_tool_calls > 0),
 legacy_token_budget INTEGER NOT NULL CHECK (legacy_token_budget > 0),
 legacy_deadline_at INTEGER NOT NULL,
 run_generation INTEGER NOT NULL DEFAULT 0 CHECK (run_generation >= 0),
 result_summary TEXT,
 created_at INTEGER NOT NULL,
 ended_at INTEGER,
 version INTEGER NOT NULL DEFAULT 1 CHECK (version > 0),
 UNIQUE (id, workspace_id, owner_user_id, conversation_id, bot_id),
 UNIQUE (id, workspace_id, owner_user_id),
 FOREIGN KEY (conversation_id, workspace_id, owner_user_id, bot_id) REFERENCES conversations(id, workspace_id, owner_user_id, bot_id),
 FOREIGN KEY (initiated_by_session_id, workspace_id, owner_user_id) REFERENCES user_sessions(id, workspace_id, user_id),
 FOREIGN KEY (authorized_session_id, workspace_id, owner_user_id) REFERENCES user_sessions(id, workspace_id, user_id),
 CHECK (legacy_deadline_at > created_at),
 CHECK ((status IN ('succeeded','failed','cancelled')) = (ended_at IS NOT NULL))
 ) STRICT;
CREATE TABLE task_runs (
 id TEXT PRIMARY KEY,
 task_id TEXT NOT NULL,
 workspace_id TEXT NOT NULL,
 owner_user_id TEXT NOT NULL,
 conversation_id TEXT NOT NULL,
 bot_id TEXT NOT NULL,
 runtime_session_id TEXT NOT NULL,
 run_no INTEGER NOT NULL CHECK (run_no > 0),
 worker_instance_id TEXT NOT NULL,
 model_connection_id TEXT NOT NULL,
 model_connection_version INTEGER NOT NULL CHECK (model_connection_version > 0),
 model_id TEXT NOT NULL,
 status TEXT NOT NULL CHECK (status IN ('active','waiting','ended','interrupted')),
 wait_started_at INTEGER,
 release_after_at INTEGER,
 started_at INTEGER NOT NULL,
 ended_at INTEGER,
 version INTEGER NOT NULL DEFAULT 1 CHECK (version > 0),
 UNIQUE (task_id, run_no),
 UNIQUE (id, task_id, workspace_id, owner_user_id, conversation_id, bot_id, runtime_session_id),
 FOREIGN KEY (task_id, workspace_id, owner_user_id, conversation_id, bot_id) REFERENCES tasks(id, workspace_id, owner_user_id, conversation_id, bot_id),
 FOREIGN KEY (runtime_session_id, workspace_id, owner_user_id, conversation_id, bot_id) REFERENCES runtime_sessions(id, workspace_id, owner_user_id, conversation_id, bot_id),
 FOREIGN KEY (model_connection_id, workspace_id, owner_user_id) REFERENCES model_connections(id, workspace_id, owner_user_id),
 CHECK ((status IN ('ended','interrupted')) = (ended_at IS NOT NULL)),
 CHECK ((wait_started_at IS NULL) = (release_after_at IS NULL)),
 CHECK (release_after_at IS NULL OR release_after_at >= wait_started_at),
 CHECK (status != 'waiting' OR release_after_at IS NOT NULL)
 ) STRICT;
CREATE TABLE model_invocations (
 id TEXT PRIMARY KEY,
 run_id TEXT NOT NULL REFERENCES task_runs(id),
 request_key TEXT NOT NULL,
 purpose TEXT NOT NULL CHECK (purpose IN ('answer','compact','title','runtime_internal')),
 purpose_detail TEXT,
 status TEXT NOT NULL CHECK (status IN ('prepared','in_flight','succeeded','failed','cancelled','unknown')),
 input_tokens INTEGER CHECK (input_tokens IS NULL OR input_tokens >= 0),
 output_tokens INTEGER CHECK (output_tokens IS NULL OR output_tokens >= 0),
 cost_microusd INTEGER CHECK (cost_microusd IS NULL OR cost_microusd >= 0),
 usage_known INTEGER NOT NULL DEFAULT 0 CHECK (usage_known IN (0,1)),
 created_at INTEGER NOT NULL,
 finished_at INTEGER, cache_read INTEGER, cache_write INTEGER, memory_tokens INTEGER,
 UNIQUE (run_id, request_key),
 CHECK (usage_known = 0 OR (input_tokens IS NOT NULL AND output_tokens IS NOT NULL)),
 CHECK ((purpose = 'runtime_internal' AND purpose_detail IS NOT NULL AND length(purpose_detail) BETWEEN 1 AND 64)
 OR (purpose != 'runtime_internal' AND purpose_detail IS NULL))
 ) STRICT;
CREATE TABLE artifacts (
 id TEXT PRIMARY KEY,
 workspace_id TEXT NOT NULL,
 owner_user_id TEXT NOT NULL,
 task_id TEXT,
 storage_key TEXT NOT NULL UNIQUE,
 content_hash TEXT NOT NULL CHECK (length(content_hash) = 64),
 bytes INTEGER NOT NULL CHECK (bytes >= 0),
 media_type TEXT NOT NULL,
 provenance_json TEXT NOT NULL CHECK (json_valid(provenance_json)),
 created_at INTEGER NOT NULL,
 deleted_at INTEGER,
 UNIQUE (id, workspace_id, owner_user_id),
 FOREIGN KEY (workspace_id, owner_user_id) REFERENCES memberships(workspace_id, user_id),
 FOREIGN KEY (task_id, workspace_id, owner_user_id) REFERENCES tasks(id, workspace_id, owner_user_id)
 ) STRICT;
CREATE TABLE tool_calls (
 id TEXT PRIMARY KEY,
 task_id TEXT NOT NULL,
 run_id TEXT NOT NULL,
 workspace_id TEXT NOT NULL,
 owner_user_id TEXT NOT NULL,
 conversation_id TEXT NOT NULL,
 bot_id TEXT NOT NULL,
 runtime_session_id TEXT NOT NULL,
 assistant_entry_id TEXT NOT NULL,
 provider_tool_call_id TEXT NOT NULL,
 tool_name TEXT NOT NULL,
 tool_version TEXT NOT NULL,
 target_kind TEXT NOT NULL CHECK (target_kind IN ('device','memory','connector')),
 target_id TEXT NOT NULL,
 arguments_json TEXT NOT NULL CHECK (json_valid(arguments_json)),
 canonical_envelope TEXT NOT NULL CHECK (json_valid(canonical_envelope)),
 argument_hash TEXT NOT NULL CHECK (length(argument_hash) = 64),
 digest_version INTEGER NOT NULL DEFAULT 1 CHECK (digest_version = 1),
 status TEXT NOT NULL CHECK (status IN ('proposed','awaiting_approval','ready','executing','succeeded','failed','unknown','cancelled','rejected')),
 authorization_snapshot_json TEXT CHECK (authorization_snapshot_json IS NULL OR json_valid(authorization_snapshot_json)),
 result_json TEXT CHECK (result_json IS NULL OR json_valid(result_json)),
 result_hash TEXT CHECK (result_hash IS NULL OR length(result_hash) = 64),
 result_artifact_id TEXT,
 created_at INTEGER NOT NULL,
 version INTEGER NOT NULL DEFAULT 1 CHECK (version > 0), retention_stage INTEGER NOT NULL DEFAULT 0,
 UNIQUE (runtime_session_id, assistant_entry_id, provider_tool_call_id),
 UNIQUE (id, workspace_id, owner_user_id, conversation_id),
 UNIQUE (id, workspace_id, owner_user_id, bot_id, target_kind, target_id),
 UNIQUE (id, workspace_id, owner_user_id, argument_hash),
 FOREIGN KEY (run_id, task_id, workspace_id, owner_user_id, conversation_id, bot_id, runtime_session_id)
 REFERENCES task_runs(id, task_id, workspace_id, owner_user_id, conversation_id, bot_id, runtime_session_id),
 FOREIGN KEY (result_artifact_id, workspace_id, owner_user_id) REFERENCES artifacts(id, workspace_id, owner_user_id),
 CHECK (status NOT IN ('succeeded','failed') OR (result_hash IS NOT NULL AND (result_json IS NOT NULL OR result_artifact_id IS NOT NULL)))
 ) STRICT;
CREATE TABLE device_credentials (
 id TEXT PRIMARY KEY,
 device_id TEXT NOT NULL REFERENCES devices(id),
 family_id TEXT NOT NULL,
 generation INTEGER NOT NULL CHECK (generation > 0),
 access_hash TEXT NOT NULL UNIQUE CHECK (length(access_hash) = 64),
 refresh_hash TEXT NOT NULL UNIQUE CHECK (length(refresh_hash) = 64),
 status TEXT NOT NULL CHECK (status IN ('active','rotated','revoked')),
 issued_at INTEGER NOT NULL,
 access_expires_at INTEGER NOT NULL,
 refresh_idle_expires_at INTEGER NOT NULL,
 family_expires_at INTEGER NOT NULL,
 UNIQUE (family_id, generation),
 CHECK (access_expires_at > issued_at AND refresh_idle_expires_at > issued_at),
 CHECK (refresh_idle_expires_at <= family_expires_at)
 ) STRICT;
CREATE TABLE device_enrollments (
 id TEXT PRIMARY KEY,
 poll_secret_hash TEXT NOT NULL UNIQUE CHECK (length(poll_secret_hash) = 64),
 verification_code_hash TEXT NOT NULL UNIQUE CHECK (length(verification_code_hash) = 64),
 registration_json TEXT NOT NULL CHECK (json_valid(registration_json)),
 status TEXT NOT NULL CHECK (status IN ('pending','approved','consumed','denied','expired')),
 workspace_id TEXT,
 owner_user_id TEXT,
 approved_by_session_id TEXT,
 device_id TEXT UNIQUE,
 created_at INTEGER NOT NULL,
 expires_at INTEGER NOT NULL,
 version INTEGER NOT NULL DEFAULT 1 CHECK (version > 0),
 FOREIGN KEY (workspace_id, owner_user_id) REFERENCES memberships(workspace_id, user_id),
 FOREIGN KEY (approved_by_session_id, workspace_id, owner_user_id) REFERENCES user_sessions(id, workspace_id, user_id),
 FOREIGN KEY (device_id, workspace_id, owner_user_id) REFERENCES devices(id, workspace_id, owner_user_id),
 CHECK (expires_at > created_at),
 CHECK ((workspace_id IS NULL) = (owner_user_id IS NULL)),
 CHECK (status NOT IN ('approved','consumed') OR (workspace_id IS NOT NULL AND approved_by_session_id IS NOT NULL)),
 CHECK (status != 'consumed' OR device_id IS NOT NULL)
 ) STRICT;
CREATE TABLE device_local_grants (
 device_id TEXT NOT NULL,
 local_grant_id TEXT NOT NULL,
 workspace_id TEXT NOT NULL,
 owner_user_id TEXT NOT NULL,
 policy_version INTEGER NOT NULL CHECK (policy_version > 0),
 scope_json TEXT NOT NULL CHECK (json_valid(scope_json)),
 status TEXT NOT NULL CHECK (status IN ('active','revoked')),
 reported_at INTEGER NOT NULL,
 PRIMARY KEY (device_id, local_grant_id),
 UNIQUE (device_id, local_grant_id, workspace_id, owner_user_id),
 FOREIGN KEY (device_id, workspace_id, owner_user_id) REFERENCES devices(id, workspace_id, owner_user_id)
 ) STRICT;
CREATE TABLE device_grants (
 id TEXT PRIMARY KEY,
 workspace_id TEXT NOT NULL,
 owner_user_id TEXT NOT NULL,
 bot_id TEXT NOT NULL,
 device_id TEXT NOT NULL,
 local_grant_id TEXT NOT NULL,
 local_policy_version INTEGER NOT NULL CHECK (local_policy_version > 0),
 scope_json TEXT NOT NULL CHECK (json_valid(scope_json)),
 status TEXT NOT NULL CHECK (status IN ('active','revoked','stale')),
 created_at INTEGER NOT NULL,
 expires_at INTEGER NOT NULL,
 version INTEGER NOT NULL DEFAULT 1 CHECK (version > 0),
 UNIQUE (id, workspace_id, owner_user_id, bot_id, device_id, local_grant_id),
 UNIQUE (id, workspace_id, owner_user_id),
 FOREIGN KEY (bot_id, workspace_id, owner_user_id) REFERENCES bots(id, workspace_id, owner_user_id),
 FOREIGN KEY (device_id, local_grant_id, workspace_id, owner_user_id) REFERENCES device_local_grants(device_id, local_grant_id, workspace_id, owner_user_id),
 CHECK (expires_at > created_at)
 ) STRICT;
CREATE TABLE approvals (
 id TEXT PRIMARY KEY,
 tool_call_id TEXT NOT NULL,
 workspace_id TEXT NOT NULL,
 owner_user_id TEXT NOT NULL,
 argument_hash TEXT NOT NULL CHECK (length(argument_hash) = 64),
 bot_policy_version INTEGER NOT NULL CHECK (bot_policy_version > 0),
 device_grant_id TEXT,
 grant_version INTEGER CHECK (grant_version IS NULL OR grant_version > 0),
 local_policy_version INTEGER CHECK (local_policy_version IS NULL OR local_policy_version > 0),
 status TEXT NOT NULL CHECK (status IN ('pending','approved','rejected','expired','cancelled','consumed')),
 decided_by_session_id TEXT,
 decided_at INTEGER,
 consumed_at INTEGER,
 created_at INTEGER NOT NULL,
 expires_at INTEGER NOT NULL,
 version INTEGER NOT NULL DEFAULT 1 CHECK (version > 0),
 FOREIGN KEY (tool_call_id, workspace_id, owner_user_id, argument_hash) REFERENCES tool_calls(id, workspace_id, owner_user_id, argument_hash),
 FOREIGN KEY (device_grant_id, workspace_id, owner_user_id) REFERENCES device_grants(id, workspace_id, owner_user_id),
 FOREIGN KEY (decided_by_session_id, workspace_id, owner_user_id) REFERENCES user_sessions(id, workspace_id, user_id),
 CHECK (expires_at > created_at),
 CHECK ((device_grant_id IS NULL AND grant_version IS NULL AND local_policy_version IS NULL)
 OR (device_grant_id IS NOT NULL AND grant_version IS NOT NULL AND local_policy_version IS NOT NULL)),
 CHECK (status NOT IN ('approved','rejected','consumed') OR (decided_by_session_id IS NOT NULL AND decided_at IS NOT NULL)),
 CHECK ((status = 'consumed') = (consumed_at IS NOT NULL))
 ) STRICT;
CREATE TABLE device_calls (
 id TEXT PRIMARY KEY,
 workspace_id TEXT NOT NULL,
 owner_user_id TEXT NOT NULL,
 bot_id TEXT NOT NULL,
 target_kind TEXT NOT NULL DEFAULT 'device' CHECK (target_kind = 'device'),
 device_id TEXT NOT NULL,
 grant_id TEXT NOT NULL,
 local_grant_id TEXT NOT NULL,
 grant_version INTEGER NOT NULL CHECK (grant_version > 0),
 local_policy_version INTEGER NOT NULL CHECK (local_policy_version > 0),
 status TEXT NOT NULL CHECK (status IN ('queued','delivered','running','succeeded','failed','cancelled','unknown')),
 delivery_count INTEGER NOT NULL DEFAULT 0 CHECK (delivery_count >= 0),
 lease_seq INTEGER NOT NULL DEFAULT 0 CHECK (lease_seq >= 0),
 lease_issued_at INTEGER,
 lease_expires_at INTEGER,
 deadline_at INTEGER NOT NULL,
 result_hash TEXT CHECK (result_hash IS NULL OR length(result_hash) = 64),
 result_json TEXT CHECK (result_json IS NULL OR json_valid(result_json)),
 received_at INTEGER,
 created_at INTEGER NOT NULL,
 version INTEGER NOT NULL DEFAULT 1 CHECK (version > 0), result_in_tool INTEGER NOT NULL DEFAULT 0, wire_hash TEXT,
 FOREIGN KEY (id, workspace_id, owner_user_id, bot_id, target_kind, device_id)
 REFERENCES tool_calls(id, workspace_id, owner_user_id, bot_id, target_kind, target_id),
 FOREIGN KEY (grant_id, workspace_id, owner_user_id, bot_id, device_id, local_grant_id)
 REFERENCES device_grants(id, workspace_id, owner_user_id, bot_id, device_id, local_grant_id),
 CHECK (deadline_at > created_at),
 CHECK ((lease_issued_at IS NULL) = (lease_expires_at IS NULL)),
 CHECK (lease_expires_at IS NULL OR (lease_expires_at > lease_issued_at AND lease_expires_at <= lease_issued_at + 30000 AND lease_expires_at <= deadline_at)),
 CHECK (status NOT IN ('delivered','running') OR (lease_seq > 0 AND lease_expires_at IS NOT NULL)),
 CHECK (status NOT IN ('succeeded','failed') OR (result_hash IS NOT NULL AND result_json IS NOT NULL AND received_at IS NOT NULL))
 ) STRICT;
CREATE TABLE runtime_deliveries (
 runtime_session_id TEXT NOT NULL,
 tool_call_id TEXT NOT NULL,
 workspace_id TEXT NOT NULL,
 owner_user_id TEXT NOT NULL,
 conversation_id TEXT NOT NULL,
 result_hash TEXT NOT NULL CHECK (length(result_hash) = 64),
 status TEXT NOT NULL CHECK (status IN ('pending','applied','blocked')),
 runtime_entry_id TEXT,
 created_at INTEGER NOT NULL,
 applied_at INTEGER,
 PRIMARY KEY (runtime_session_id, tool_call_id),
 FOREIGN KEY (runtime_session_id, workspace_id, owner_user_id, conversation_id) REFERENCES runtime_sessions(id, workspace_id, owner_user_id, conversation_id),
 FOREIGN KEY (tool_call_id, workspace_id, owner_user_id, conversation_id) REFERENCES tool_calls(id, workspace_id, owner_user_id, conversation_id),
 CHECK ((status = 'applied') = (applied_at IS NOT NULL)),
 CHECK (status != 'applied' OR runtime_entry_id IS NOT NULL)
 ) STRICT;
CREATE TABLE memory_documents (
 id TEXT PRIMARY KEY,
 workspace_id TEXT NOT NULL,
 owner_user_id TEXT NOT NULL,
 scope TEXT NOT NULL CHECK (scope IN ('bot','workspace')),
 bot_id TEXT,
 title TEXT NOT NULL,
 storage_key TEXT NOT NULL UNIQUE,
 content_hash TEXT NOT NULL CHECK (length(content_hash) = 64),
 source_json TEXT NOT NULL CHECK (json_valid(source_json)),
 status TEXT NOT NULL CHECK (status IN ('active','deleted')),
 created_at INTEGER NOT NULL,
 updated_at INTEGER NOT NULL,
 version INTEGER NOT NULL DEFAULT 1 CHECK (version > 0), book_id TEXT REFERENCES kb_books(id), page_slug TEXT, page_order INTEGER NOT NULL DEFAULT 0, summary TEXT NOT NULL DEFAULT '', access_level TEXT NOT NULL DEFAULT 'L3' CHECK (access_level IN ('L1', 'L2', 'L3')),
 UNIQUE (id, workspace_id, owner_user_id),
 FOREIGN KEY (workspace_id, owner_user_id) REFERENCES memberships(workspace_id, user_id),
 FOREIGN KEY (bot_id, workspace_id, owner_user_id) REFERENCES bots(id, workspace_id, owner_user_id),
 CHECK ((scope = 'bot' AND bot_id IS NOT NULL) OR (scope = 'workspace' AND bot_id IS NULL))
 ) STRICT;
CREATE TABLE conversation_inputs (
 id TEXT PRIMARY KEY,
 workspace_id TEXT NOT NULL,
 owner_user_id TEXT NOT NULL,
 bot_id TEXT NOT NULL,
 conversation_id TEXT NOT NULL,
 task_id TEXT NOT NULL,
 sender_session_id TEXT NOT NULL,
 client_message_id TEXT NOT NULL,
 input_seq INTEGER NOT NULL CHECK (input_seq > 0),
 input_kind TEXT NOT NULL CHECK (input_kind IN ('start','steer','supplement')),
 content_json TEXT NOT NULL CHECK (json_valid(content_json)),
 request_hash TEXT NOT NULL CHECK (length(request_hash) = 64),
 status TEXT NOT NULL CHECK (status IN ('accepted','discarded')),
 discarded_reason TEXT,
 created_at INTEGER NOT NULL,
 UNIQUE (conversation_id, owner_user_id, client_message_id),
 UNIQUE (conversation_id, input_seq),
 UNIQUE (id, workspace_id, owner_user_id, conversation_id, bot_id),
 FOREIGN KEY (task_id, workspace_id, owner_user_id, conversation_id, bot_id)
 REFERENCES tasks(id, workspace_id, owner_user_id, conversation_id, bot_id),
 FOREIGN KEY (sender_session_id, workspace_id, owner_user_id) REFERENCES user_sessions(id, workspace_id, user_id),
 CHECK (status != 'discarded' OR discarded_reason IS NOT NULL)
 ) STRICT;
CREATE TABLE runtime_input_deliveries (
 input_id TEXT PRIMARY KEY,
 workspace_id TEXT NOT NULL,
 owner_user_id TEXT NOT NULL,
 bot_id TEXT NOT NULL,
 conversation_id TEXT NOT NULL,
 runtime_session_id TEXT NOT NULL,
 channel TEXT NOT NULL CHECK (channel IN ('prompt','steer')),
 status TEXT NOT NULL CHECK (status IN ('pending','applied','consumed','blocked','discarded')),
 runtime_entry_id TEXT,
 applied_at INTEGER,
 consumed_at INTEGER,
 created_at INTEGER NOT NULL,
 FOREIGN KEY (input_id, workspace_id, owner_user_id, conversation_id, bot_id)
 REFERENCES conversation_inputs(id, workspace_id, owner_user_id, conversation_id, bot_id),
 FOREIGN KEY (runtime_session_id, workspace_id, owner_user_id, conversation_id, bot_id)
 REFERENCES runtime_sessions(id, workspace_id, owner_user_id, conversation_id, bot_id),
 CHECK (status NOT IN ('applied','consumed') OR (runtime_entry_id IS NOT NULL AND applied_at IS NOT NULL)),
 CHECK ((status = 'consumed') = (consumed_at IS NOT NULL))
 ) STRICT;
CREATE TABLE memory_write_receipts (
 tool_call_id TEXT PRIMARY KEY,
 workspace_id TEXT NOT NULL,
 owner_user_id TEXT NOT NULL,
 bot_id TEXT NOT NULL,
 target_kind TEXT NOT NULL DEFAULT 'memory' CHECK (target_kind = 'memory'),
 memory_document_id TEXT NOT NULL,
 expected_version INTEGER NOT NULL CHECK (expected_version >= 0),
 committed_version INTEGER NOT NULL,
 content_hash TEXT NOT NULL CHECK (length(content_hash) = 64),
 storage_key TEXT NOT NULL,
 result_hash TEXT NOT NULL CHECK (length(result_hash) = 64),
 committed_at INTEGER NOT NULL,
 FOREIGN KEY (tool_call_id, workspace_id, owner_user_id, bot_id, target_kind, memory_document_id)
 REFERENCES tool_calls(id, workspace_id, owner_user_id, bot_id, target_kind, target_id),
 FOREIGN KEY (memory_document_id, workspace_id, owner_user_id) REFERENCES memory_documents(id, workspace_id, owner_user_id),
 CHECK (committed_version = expected_version + 1)
 ) STRICT;
CREATE TABLE call_reconciliations (
 id TEXT PRIMARY KEY,
 tool_call_id TEXT NOT NULL,
 workspace_id TEXT NOT NULL,
 owner_user_id TEXT NOT NULL,
 argument_hash TEXT NOT NULL CHECK (length(argument_hash) = 64),
 decision_key TEXT NOT NULL,
 expected_call_version INTEGER NOT NULL CHECK (expected_call_version > 0),
 source TEXT NOT NULL CHECK (source IN ('device_result','tool_receipt','owner_attestation')),
 outcome TEXT NOT NULL CHECK (outcome IN ('confirmed_succeeded','confirmed_failed','confirmed_not_executed','confirmed_stopped','inconclusive')),
 evidence_json TEXT NOT NULL CHECK (json_valid(evidence_json)),
 evidence_artifact_id TEXT,
 reviewed_by_session_id TEXT,
 created_at INTEGER NOT NULL,
 UNIQUE (tool_call_id, decision_key),
 FOREIGN KEY (tool_call_id, workspace_id, owner_user_id, argument_hash) REFERENCES tool_calls(id, workspace_id, owner_user_id, argument_hash),
 FOREIGN KEY (evidence_artifact_id, workspace_id, owner_user_id) REFERENCES artifacts(id, workspace_id, owner_user_id),
 FOREIGN KEY (reviewed_by_session_id, workspace_id, owner_user_id) REFERENCES user_sessions(id, workspace_id, user_id),
 CHECK (source != 'owner_attestation' OR reviewed_by_session_id IS NOT NULL)
 ) STRICT;
CREATE TABLE command_receipts (
 workspace_id TEXT NOT NULL,
 actor_user_id TEXT NOT NULL,
 command_type TEXT NOT NULL,
 idempotency_key TEXT NOT NULL,
 request_hash TEXT NOT NULL CHECK (length(request_hash) = 64),
 result_json TEXT NOT NULL CHECK (json_valid(result_json)),
 created_at INTEGER NOT NULL,
 PRIMARY KEY (workspace_id, actor_user_id, command_type, idempotency_key),
 FOREIGN KEY (workspace_id, actor_user_id) REFERENCES memberships(workspace_id, user_id)
 ) STRICT;
CREATE TABLE outbox_events (
 id TEXT PRIMARY KEY,
 workspace_id TEXT NOT NULL REFERENCES workspaces(id),
 event_type TEXT NOT NULL,
 aggregate_id TEXT NOT NULL,
 aggregate_version INTEGER NOT NULL CHECK (aggregate_version > 0),
 payload_json TEXT NOT NULL CHECK (json_valid(payload_json)),
 status TEXT NOT NULL CHECK (status IN ('pending','processing','delivered','failed')),
 attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
 available_at INTEGER NOT NULL,
 claim_expires_at INTEGER,
 created_at INTEGER NOT NULL,
 delivered_at INTEGER,
 CHECK (status != 'processing' OR claim_expires_at IS NOT NULL),
 CHECK ((status = 'delivered') = (delivered_at IS NOT NULL))
 ) STRICT;
CREATE TABLE audit_records (
 id TEXT PRIMARY KEY,
 workspace_id TEXT NOT NULL REFERENCES workspaces(id),
 actor_user_id TEXT,
 action TEXT NOT NULL,
 entity_type TEXT NOT NULL,
 entity_id TEXT NOT NULL,
 details_json TEXT NOT NULL CHECK (json_valid(details_json)),
 created_at INTEGER NOT NULL,
 FOREIGN KEY (workspace_id, actor_user_id) REFERENCES memberships(workspace_id, user_id)
 ) STRICT;
CREATE TABLE agent_model_settings (bot_id TEXT NOT NULL REFERENCES bots(id),provider TEXT NOT NULL,endpoint TEXT NOT NULL,model TEXT NOT NULL,version INTEGER NOT NULL DEFAULT 1, reasoning TEXT,PRIMARY KEY(bot_id,provider,endpoint)) STRICT;
CREATE TABLE secrets(id TEXT PRIMARY KEY, ciphertext TEXT NOT NULL) STRICT;
CREATE TABLE transcript(id TEXT PRIMARY KEY, conversation_id TEXT NOT NULL REFERENCES conversations(id), task_id TEXT REFERENCES tasks(id), role TEXT NOT NULL CHECK(role IN ('user','assistant','system','tool')), content TEXT NOT NULL, source_key TEXT NOT NULL UNIQUE, created_at INTEGER NOT NULL, stream_progress TEXT) STRICT;
CREATE TABLE memory_content(document_id TEXT PRIMARY KEY REFERENCES memory_documents(id), content TEXT NOT NULL) STRICT;
CREATE TABLE a2a_messages(id TEXT PRIMARY KEY, call_id TEXT NOT NULL UNIQUE REFERENCES tool_calls(id), parent_task_id TEXT NOT NULL REFERENCES tasks(id), sender_bot_id TEXT NOT NULL REFERENCES bots(id), receiver_bot_id TEXT NOT NULL REFERENCES bots(id), child_conversation_id TEXT NOT NULL UNIQUE REFERENCES conversations(id), child_task_id TEXT NOT NULL UNIQUE REFERENCES tasks(id), root_task_id TEXT NOT NULL REFERENCES tasks(id), depth INTEGER NOT NULL CHECK(depth BETWEEN 1 AND 3), status TEXT NOT NULL CHECK(status IN ('queued','running','succeeded','failed','cancelled')), payload TEXT NOT NULL, result TEXT, created_at INTEGER NOT NULL, finished_at INTEGER) STRICT;
CREATE TABLE agent_bootstrap(id INTEGER PRIMARY KEY CHECK(id=1),completed_at INTEGER NOT NULL) STRICT;
CREATE TABLE agent_inboxes (
 bot_id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL, owner_user_id TEXT NOT NULL,
 active_task_id TEXT, read_seq INTEGER NOT NULL DEFAULT 0 CHECK(read_seq>=0),
 next_seq INTEGER NOT NULL DEFAULT 1 CHECK(next_seq>read_seq),
 UNIQUE(bot_id,workspace_id,owner_user_id),
 FOREIGN KEY(bot_id,workspace_id,owner_user_id) REFERENCES bots(id,workspace_id,owner_user_id),
 FOREIGN KEY(active_task_id,bot_id) REFERENCES tasks(id,bot_id)
 ) STRICT;
CREATE TABLE agent_messages (
 id TEXT PRIMARY KEY, bot_id TEXT NOT NULL, workspace_id TEXT NOT NULL, owner_user_id TEXT NOT NULL,
 seq INTEGER NOT NULL CHECK(seq>0), role TEXT NOT NULL CHECK(role IN ('user','assistant','peer','system')),
 kind TEXT NOT NULL CHECK(kind IN ('message','request','result','activity','error')),
 sender_bot_id TEXT REFERENCES bots(id), task_id TEXT REFERENCES tasks(id),
 content TEXT NOT NULL, source_key TEXT NOT NULL UNIQUE, created_at INTEGER NOT NULL, conversation_id TEXT REFERENCES conversations(id), deleted_at INTEGER,
 UNIQUE(bot_id,seq),
 FOREIGN KEY(bot_id,workspace_id,owner_user_id) REFERENCES agent_inboxes(bot_id,workspace_id,owner_user_id)
 ) STRICT;
CREATE TABLE agent_input_receipts (
 bot_id TEXT NOT NULL REFERENCES agent_inboxes(bot_id), client_message_id TEXT NOT NULL,
 request_hash TEXT NOT NULL, task_id TEXT NOT NULL REFERENCES tasks(id), conversation_id TEXT NOT NULL REFERENCES conversations(id),
 PRIMARY KEY(bot_id,client_message_id)
 ) STRICT;
CREATE TABLE agent_journal (
 task_id TEXT PRIMARY KEY, bot_id TEXT NOT NULL REFERENCES agent_inboxes(bot_id),
 objective TEXT NOT NULL, result TEXT NOT NULL, created_at INTEGER NOT NULL,
 FOREIGN KEY(task_id,bot_id) REFERENCES tasks(id,bot_id)
 ) STRICT;
CREATE TABLE agent_routines (
 id TEXT PRIMARY KEY, bot_id TEXT NOT NULL REFERENCES agent_inboxes(bot_id), name TEXT NOT NULL, prompt TEXT NOT NULL,
 schedule_kind TEXT NOT NULL CHECK(schedule_kind IN ('once','interval','daily')),
 interval_ms INTEGER, local_time TEXT, time_zone TEXT NOT NULL,
 enabled INTEGER NOT NULL CHECK(enabled IN (0,1)), next_due_at INTEGER,
 version INTEGER NOT NULL DEFAULT 1 CHECK(version>0), created_at INTEGER NOT NULL, task_kind TEXT NOT NULL DEFAULT 'action' CHECK(task_kind IN ('reminder','monitor','report','action')), run_at INTEGER, deleted_at INTEGER,
 CHECK(enabled=0 OR next_due_at IS NOT NULL),
 CHECK((schedule_kind='interval' AND interval_ms>=60000) OR (schedule_kind!='interval' AND interval_ms IS NULL)),
 CHECK((schedule_kind='daily' AND local_time IS NOT NULL) OR (schedule_kind!='daily' AND local_time IS NULL))
 ) STRICT;
CREATE TABLE bot_public_profiles (
 bot_id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL, owner_user_id TEXT NOT NULL,
 expertise_json TEXT NOT NULL DEFAULT '[]' CHECK(json_valid(expertise_json) AND json_type(expertise_json)='array'),
 FOREIGN KEY(bot_id,workspace_id,owner_user_id) REFERENCES bots(id,workspace_id,owner_user_id)
 ) STRICT;
CREATE TABLE memory_document_versions (
 document_id TEXT NOT NULL REFERENCES memory_documents(id), version INTEGER NOT NULL,
 content TEXT NOT NULL, title TEXT NOT NULL, content_hash TEXT NOT NULL,
 PRIMARY KEY(document_id,version)
 ) STRICT;
CREATE TABLE memory_task_dependencies (
 task_id TEXT NOT NULL REFERENCES tasks(id), parent_task_id TEXT NOT NULL REFERENCES tasks(id),
 PRIMARY KEY(task_id,parent_task_id), CHECK(task_id!=parent_task_id)
 ) STRICT;
CREATE TABLE memory_forget_rules (
 id TEXT PRIMARY KEY, selector_hash TEXT NOT NULL, plan_json TEXT NOT NULL CHECK(json_valid(plan_json)),
 status TEXT NOT NULL CHECK(status IN ('pending','cleaning','completed')), created_at INTEGER NOT NULL, completed_at INTEGER
 ) STRICT;
CREATE TABLE memory_forgotten_tasks (task_id TEXT PRIMARY KEY REFERENCES tasks(id)) STRICT;
CREATE TABLE memory_privacy_maintenance (id INTEGER PRIMARY KEY CHECK(id=1),active INTEGER NOT NULL CHECK(active IN (0,1))) STRICT;
CREATE TABLE client_invites (
 id TEXT PRIMARY KEY, token_hash TEXT NOT NULL UNIQUE, name TEXT NOT NULL,
 expires_at INTEGER NOT NULL, consumed_at INTEGER, created_at INTEGER NOT NULL
 ) STRICT;
CREATE TABLE client_sessions (
 session_id TEXT PRIMARY KEY REFERENCES user_sessions(id), name TEXT NOT NULL,
 last_seen_at INTEGER NOT NULL
 , client_instance_hash TEXT) STRICT;
CREATE TABLE sync_state (id INTEGER PRIMARY KEY CHECK(id=1), privacy_epoch INTEGER NOT NULL DEFAULT 0) STRICT;
CREATE TABLE sync_events (seq INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT NOT NULL, created_at INTEGER NOT NULL) STRICT;
CREATE TABLE routine_tool_receipts (
 call_id TEXT PRIMARY KEY REFERENCES tool_calls(id), argument_hash TEXT NOT NULL,
 result_json TEXT NOT NULL, created_at INTEGER NOT NULL
 ) STRICT;
CREATE TABLE routine_origins (
 routine_id TEXT NOT NULL REFERENCES agent_routines(id), task_id TEXT NOT NULL REFERENCES tasks(id),
 PRIMARY KEY(routine_id,task_id)
 ) STRICT;
CREATE TABLE identity_provider (
 id INTEGER PRIMARY KEY CHECK(id=1), type TEXT NOT NULL CHECK(type='nex-user'),
 base_url TEXT NOT NULL, display_name TEXT NOT NULL,
 external_identity_id TEXT REFERENCES external_identities(id),
 connected INTEGER NOT NULL DEFAULT 0 CHECK(connected IN (0,1)),
 version INTEGER NOT NULL DEFAULT 1 CHECK(version>0),
 CHECK(connected=0 OR external_identity_id IS NOT NULL)
 ) STRICT;
CREATE TABLE identity_revocations (
 session_id TEXT PRIMARY KEY REFERENCES user_sessions(id),
 secret_ref TEXT NOT NULL REFERENCES secrets(id),
 attempts INTEGER NOT NULL DEFAULT 0 CHECK(attempts>=0),
 next_attempt_at INTEGER NOT NULL,
 expires_at INTEGER NOT NULL
 ) STRICT;
CREATE TABLE bot_appearance ( bot_id TEXT PRIMARY KEY REFERENCES bots(id), appearance_json TEXT NOT NULL, version INTEGER NOT NULL DEFAULT 1 );
CREATE TABLE agent_approval_settings(bot_id TEXT PRIMARY KEY REFERENCES bots(id),mode TEXT NOT NULL CHECK(mode IN ('standard','full')),version INTEGER NOT NULL DEFAULT 1) STRICT;
CREATE TABLE chat_attachments(id TEXT PRIMARY KEY,bot_id TEXT NOT NULL REFERENCES bots(id),session_id TEXT NOT NULL,name TEXT NOT NULL,mime TEXT NOT NULL,size INTEGER NOT NULL,ciphertext TEXT NOT NULL,created_at INTEGER NOT NULL,message_id TEXT REFERENCES agent_messages(id)) STRICT;
CREATE TABLE assistant_conversations(bot_id TEXT PRIMARY KEY REFERENCES bots(id),conversation_id TEXT NOT NULL REFERENCES conversations(id)) STRICT;
CREATE TABLE assistant_working_notes(bot_id TEXT PRIMARY KEY REFERENCES bots(id),content TEXT NOT NULL,task_id TEXT NOT NULL,version INTEGER NOT NULL,updated_at INTEGER NOT NULL) STRICT;
CREATE TABLE assistant_memory_uses(task_id TEXT NOT NULL,message_id TEXT NOT NULL,PRIMARY KEY(task_id,message_id)) STRICT;
CREATE TABLE assistant_memory_imports(id TEXT PRIMARY KEY,bot_id TEXT NOT NULL REFERENCES bots(id),from_seq INTEGER NOT NULL,to_seq INTEGER NOT NULL,offset INTEGER NOT NULL DEFAULT 0) STRICT;
CREATE TABLE assistant_memory_settings(bot_id TEXT PRIMARY KEY REFERENCES bots(id),enabled INTEGER NOT NULL DEFAULT 0,model TEXT NOT NULL DEFAULT '',daily_budget INTEGER NOT NULL DEFAULT 100000,cursor_seq INTEGER NOT NULL DEFAULT 0,cursor_offset INTEGER NOT NULL DEFAULT 0,version INTEGER NOT NULL DEFAULT 1,updated_at INTEGER NOT NULL,last_success INTEGER,last_error TEXT,next_attempt INTEGER NOT NULL DEFAULT 0,consolidated_at INTEGER NOT NULL DEFAULT 0,profile_at INTEGER NOT NULL DEFAULT 0, episode_cursor INTEGER NOT NULL DEFAULT 0) STRICT;
CREATE TABLE assistant_memory_versions(id TEXT NOT NULL,version INTEGER NOT NULL,content TEXT NOT NULL,refs_json TEXT NOT NULL,created_at INTEGER NOT NULL,PRIMARY KEY(id,version)) STRICT;
CREATE TABLE assistant_usage(id TEXT PRIMARY KEY,bot_id TEXT NOT NULL REFERENCES bots(id),task_id TEXT,purpose TEXT NOT NULL,model TEXT NOT NULL,status TEXT NOT NULL,reserved_tokens INTEGER NOT NULL,input_tokens INTEGER,cache_read INTEGER,cache_write INTEGER,output_tokens INTEGER,created_at INTEGER NOT NULL,finished_at INTEGER, conversation_id TEXT) STRICT;
CREATE TABLE context_checkpoints(id TEXT PRIMARY KEY,bot_id TEXT NOT NULL REFERENCES bots(id),task_id TEXT NOT NULL,conversation_id TEXT NOT NULL,summary TEXT NOT NULL,first_entry TEXT NOT NULL,last_entry TEXT NOT NULL,tokens_before INTEGER NOT NULL,created_at INTEGER NOT NULL) STRICT;
CREATE TABLE model_visibility(provider TEXT NOT NULL,endpoint TEXT NOT NULL,models_json TEXT,version INTEGER NOT NULL,PRIMARY KEY(provider,endpoint)) STRICT;
CREATE TABLE workspace_memory_settings(id INTEGER PRIMARY KEY CHECK(id=1),enabled INTEGER NOT NULL CHECK(enabled IN (0,1)),version INTEGER NOT NULL DEFAULT 0, model TEXT NOT NULL DEFAULT '', fallback_model TEXT NOT NULL DEFAULT '', model_connection_id TEXT, fallback_connection_id TEXT, organizer_bot_id TEXT) STRICT;
CREATE TABLE image_models(id TEXT PRIMARY KEY,name TEXT NOT NULL,endpoint TEXT NOT NULL,model TEXT NOT NULL,ciphertext TEXT NOT NULL,version INTEGER NOT NULL) STRICT;
CREATE TABLE image_model_selections(provider TEXT NOT NULL,endpoint TEXT NOT NULL,models_json TEXT NOT NULL,version INTEGER NOT NULL,PRIMARY KEY(provider,endpoint)) STRICT;
CREATE TABLE attachment_objects(attachment_id TEXT PRIMARY KEY REFERENCES chat_attachments(id) ON DELETE CASCADE,object_key TEXT NOT NULL,ciphertext_hash TEXT NOT NULL) STRICT;
CREATE TABLE agent_approval_rules(id TEXT PRIMARY KEY,bot_id TEXT NOT NULL REFERENCES bots(id),action TEXT NOT NULL,target_id TEXT NOT NULL,operation TEXT NOT NULL,policy_version INTEGER NOT NULL,resource_version INTEGER NOT NULL,created_at INTEGER NOT NULL,UNIQUE(bot_id,action,target_id,operation)) STRICT;
CREATE TABLE personal_feishu_apps ( connector_id TEXT PRIMARY KEY REFERENCES personal_connectors(id) ON DELETE CASCADE, app_id TEXT NOT NULL UNIQUE, brand TEXT NOT NULL CHECK(brand IN ('feishu','lark')), app_secret TEXT NOT NULL, owner_open_id TEXT, bind_code TEXT, bind_expires_at INTEGER, bot_id TEXT NOT NULL REFERENCES bots(id), bot_open_id TEXT, user_token TEXT, user_scopes_json TEXT NOT NULL DEFAULT '[]', user_token_expires_at INTEGER, connection TEXT NOT NULL DEFAULT 'idle' CHECK(connection IN ('idle','connected','busy','disabled','error')), error TEXT, created_at INTEGER NOT NULL , bot_name TEXT, bot_avatar TEXT, profile_revision INTEGER NOT NULL DEFAULT 0, profile_status TEXT) STRICT;
CREATE TABLE personal_feishu_outbound ( source_key TEXT PRIMARY KEY, app_id TEXT NOT NULL, chat_id TEXT NOT NULL, message_id TEXT, created_at INTEGER NOT NULL , job_id TEXT) STRICT;
CREATE TABLE model_calibration(provider TEXT NOT NULL,endpoint TEXT NOT NULL,model TEXT NOT NULL,ratio REAL NOT NULL,samples INTEGER NOT NULL,updated_at INTEGER NOT NULL,PRIMARY KEY(provider,endpoint,model)) STRICT;
CREATE TABLE conversation_episodes(id TEXT PRIMARY KEY,bot_id TEXT NOT NULL REFERENCES bots(id),conversation_id TEXT NOT NULL,first_entry TEXT NOT NULL,last_entry TEXT NOT NULL,started_at INTEGER NOT NULL,ended_at INTEGER NOT NULL,title TEXT NOT NULL,summary TEXT NOT NULL,open_items TEXT NOT NULL,refs_json TEXT NOT NULL,tokens INTEGER NOT NULL,created_at INTEGER NOT NULL,brief TEXT NOT NULL,detail_json TEXT NOT NULL,UNIQUE(conversation_id,last_entry)) STRICT;
CREATE TABLE conversation_topic_marks(conversation_id TEXT PRIMARY KEY REFERENCES conversations(id),input_seq INTEGER NOT NULL,created_at INTEGER NOT NULL) STRICT;
CREATE TABLE assistant_memory_steps(bot_id TEXT NOT NULL REFERENCES bots(id),step TEXT NOT NULL,failures INTEGER NOT NULL DEFAULT 0,next_at INTEGER NOT NULL DEFAULT 0,error TEXT,updated_at INTEGER NOT NULL,PRIMARY KEY(bot_id,step)) STRICT;
CREATE TABLE compaction_failures(runtime_id TEXT NOT NULL,target TEXT NOT NULL,attempts INTEGER NOT NULL,next_at INTEGER NOT NULL,last_error TEXT NOT NULL,updated_at INTEGER NOT NULL,PRIMARY KEY(runtime_id,target)) STRICT;
CREATE VIRTUAL TABLE assistant_memory_search USING fts5(memory_id UNINDEXED,body,tokenize='trigram');
CREATE VIRTUAL TABLE conversation_episode_search USING fts5(episode_id UNINDEXED,body,tokenize='trigram');
CREATE VIRTUAL TABLE memory_search USING fts5(document_id UNINDEXED,title,content,tokenize='trigram');
CREATE TABLE memory_retrieval_settings(kind TEXT PRIMARY KEY CHECK(kind IN ('embedding','rerank')),enabled INTEGER NOT NULL CHECK(enabled IN (0,1)),format TEXT,base_url TEXT NOT NULL,model TEXT NOT NULL,dimensions INTEGER,version INTEGER NOT NULL DEFAULT 1,updated_at INTEGER NOT NULL) STRICT;
CREATE TABLE assistant_core_memory(scope TEXT NOT NULL CHECK(scope IN ('bot','workspace')),bot_id TEXT NOT NULL,content TEXT NOT NULL,version INTEGER NOT NULL,updated_at INTEGER NOT NULL,PRIMARY KEY(scope,bot_id),CHECK((scope='workspace')=(bot_id=''))) STRICT;
CREATE TABLE core_memory_receipts(tool_call_id TEXT PRIMARY KEY,scope TEXT NOT NULL,bot_id TEXT NOT NULL,expected_version INTEGER NOT NULL,committed_version INTEGER NOT NULL,result_json TEXT NOT NULL,committed_at INTEGER NOT NULL) STRICT;
CREATE TABLE task_recall(task_id TEXT PRIMARY KEY,bot_id TEXT NOT NULL,input_seq INTEGER NOT NULL,status TEXT NOT NULL,block TEXT NOT NULL,tokens INTEGER NOT NULL,refs_json TEXT NOT NULL,created_at INTEGER NOT NULL, topic_ids TEXT NOT NULL DEFAULT '[]', hints_json TEXT NOT NULL DEFAULT '[]') STRICT;
CREATE TABLE "assistant_memories"(id TEXT PRIMARY KEY,bot_id TEXT NOT NULL REFERENCES bots(id),kind TEXT NOT NULL CHECK(kind IN ('fact','experience','observation','understanding','topic')),title TEXT NOT NULL,content TEXT NOT NULL,refs_json TEXT NOT NULL,version INTEGER NOT NULL DEFAULT 1,status TEXT NOT NULL DEFAULT 'active',created_at INTEGER NOT NULL,updated_at INTEGER NOT NULL, asserted_by TEXT, about TEXT, sensitivity TEXT NOT NULL DEFAULT 'normal') STRICT;
CREATE TABLE assistant_topic_evidence(topic_id TEXT NOT NULL,memory_id TEXT NOT NULL,added_at INTEGER NOT NULL,PRIMARY KEY(topic_id,memory_id)) STRICT;
CREATE TABLE assistant_topics(topic_id TEXT PRIMARY KEY,bot_id TEXT NOT NULL,summary TEXT NOT NULL,indexed_title TEXT,indexed_summary TEXT,indexed_at INTEGER, owner TEXT NOT NULL DEFAULT 'bot', role TEXT NOT NULL DEFAULT 'leaf', parent_id TEXT, anchor TEXT NOT NULL DEFAULT '', aliases_json TEXT NOT NULL DEFAULT '[]', placed_by TEXT NOT NULL DEFAULT 'auto', split_from TEXT, overview_stale INTEGER NOT NULL DEFAULT 0, overview_at INTEGER, special TEXT, resident INTEGER NOT NULL DEFAULT 0, maintainer TEXT, resident_at INTEGER, sensitivity TEXT NOT NULL DEFAULT 'normal') STRICT;
CREATE TABLE assistant_topic_state(bot_id TEXT PRIMARY KEY,core_patched_at INTEGER NOT NULL DEFAULT 0,facts_since_patch INTEGER NOT NULL DEFAULT 0) STRICT;
CREATE TABLE assistant_memory_migrations(bot_id TEXT NOT NULL,name TEXT NOT NULL,state TEXT NOT NULL CHECK(state IN ('running','done')),snapshot_rowid INTEGER NOT NULL,triaged_rowid INTEGER NOT NULL DEFAULT 0,retired INTEGER NOT NULL DEFAULT 0,started_at INTEGER NOT NULL,completed_at INTEGER,PRIMARY KEY(bot_id,name)) STRICT;
CREATE TABLE todos ( id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL REFERENCES workspaces(id), owner_user_id TEXT NOT NULL REFERENCES users(id), title TEXT NOT NULL, description TEXT NOT NULL DEFAULT '', bot_id TEXT REFERENCES bots(id), due_date TEXT NOT NULL DEFAULT '', priority TEXT NOT NULL CHECK(priority IN ('高','普通','低')), status TEXT NOT NULL CHECK(status IN ('todo','running','review','done')), steps_json TEXT NOT NULL DEFAULT '[]', task_id TEXT REFERENCES tasks(id), version INTEGER NOT NULL DEFAULT 1, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, deleted_at INTEGER , undated INTEGER NOT NULL DEFAULT 0 CHECK(undated IN (0,1))) STRICT;
CREATE TABLE todo_events(id INTEGER PRIMARY KEY, todo_id TEXT NOT NULL REFERENCES todos(id), label TEXT NOT NULL, created_at INTEGER NOT NULL) STRICT;
CREATE TABLE todo_runs(client_id TEXT PRIMARY KEY, todo_id TEXT NOT NULL REFERENCES todos(id), request_hash TEXT NOT NULL, task_id TEXT NOT NULL UNIQUE REFERENCES tasks(id)) STRICT;
CREATE TABLE assistant_topic_members(topic_id TEXT NOT NULL,kind TEXT NOT NULL CHECK(kind IN ('episode','document')),ref_id TEXT NOT NULL,bot_id TEXT NOT NULL,placed_by TEXT NOT NULL DEFAULT 'auto',added_at INTEGER NOT NULL,PRIMARY KEY(topic_id,kind,ref_id)) STRICT;
CREATE TABLE assistant_topic_member_scan(bot_id TEXT NOT NULL,kind TEXT NOT NULL,ref_id TEXT NOT NULL,scanned_at INTEGER NOT NULL,PRIMARY KEY(bot_id,kind,ref_id)) STRICT;
CREATE TABLE assistant_topic_moves(id TEXT PRIMARY KEY,bot_id TEXT NOT NULL,topic_id TEXT NOT NULL,action TEXT NOT NULL CHECK(action IN ('contain','release','create','promote','merge','dissolve','rename','grant','revoke','resident','revert')),before_json TEXT NOT NULL,after_json TEXT NOT NULL,actor TEXT NOT NULL CHECK(actor IN ('auto','owner','model')),reverted_by TEXT,created_at INTEGER NOT NULL) STRICT;
CREATE TABLE assistant_topic_organize(bot_id TEXT PRIMARY KEY,checked_at INTEGER NOT NULL DEFAULT 0,rejected_json TEXT NOT NULL DEFAULT '[]') STRICT;
CREATE TABLE user_topic_access(topic_id TEXT NOT NULL,principal TEXT NOT NULL,role TEXT NOT NULL CHECK(role IN ('steward','reader','none')),granted_by_bot TEXT NOT NULL,task_id TEXT NOT NULL,quote TEXT NOT NULL,updated_at INTEGER NOT NULL,PRIMARY KEY(topic_id,principal)) STRICT;
CREATE TABLE user_topic_indexed(topic_id TEXT NOT NULL,bot_id TEXT NOT NULL,title TEXT,summary TEXT,indexed_at INTEGER NOT NULL,PRIMARY KEY(topic_id,bot_id)) STRICT;
CREATE TABLE topic_delegations(task_id TEXT NOT NULL,topic_id TEXT NOT NULL,target_bot_id TEXT NOT NULL,call_id TEXT,created_at INTEGER NOT NULL,PRIMARY KEY(task_id,topic_id)) STRICT;
CREATE TABLE resident_shortened(topic_id TEXT NOT NULL,bot_id TEXT NOT NULL,since INTEGER NOT NULL,PRIMARY KEY(topic_id,bot_id)) STRICT;
CREATE TABLE todo_tool_receipts (call_id TEXT PRIMARY KEY REFERENCES tool_calls(id), argument_hash TEXT NOT NULL, todo_id TEXT NOT NULL REFERENCES todos(id));
CREATE TABLE "agent_task_links" ( task_id TEXT PRIMARY KEY, bot_id TEXT NOT NULL REFERENCES agent_inboxes(bot_id), origin TEXT NOT NULL CHECK(origin IN ('owner','routine','job')), source_key TEXT NOT NULL UNIQUE, FOREIGN KEY(task_id,bot_id) REFERENCES tasks(id,bot_id) ) STRICT;
CREATE TABLE agent_jobs ( id TEXT PRIMARY KEY, bot_id TEXT NOT NULL REFERENCES agent_inboxes(bot_id), conversation_id TEXT NOT NULL UNIQUE REFERENCES conversations(id), origin_task_id TEXT REFERENCES tasks(id), todo_id TEXT REFERENCES todos(id), title TEXT NOT NULL, brief_json TEXT NOT NULL, source_key TEXT NOT NULL UNIQUE, progress TEXT, progress_at INTEGER, stopped_at INTEGER, created_at INTEGER NOT NULL , split_id TEXT REFERENCES job_splits(id), split_position INTEGER, kept_bot_id TEXT REFERENCES bots(id)) STRICT;
CREATE TABLE agent_job_reports ( id TEXT PRIMARY KEY, job_id TEXT NOT NULL REFERENCES agent_jobs(id), task_id TEXT NOT NULL REFERENCES tasks(id), state TEXT NOT NULL CHECK(state IN ('ready','question','blocked','failed','dropped')), summary TEXT NOT NULL, question TEXT, waiting_for TEXT, automatic INTEGER NOT NULL DEFAULT 0 CHECK(automatic IN (0,1)), message_id TEXT REFERENCES agent_messages(id), created_at INTEGER NOT NULL, detail TEXT, CHECK((state='question') = (question IS NOT NULL)) ) STRICT;
CREATE TABLE job_tool_receipts (call_id TEXT PRIMARY KEY REFERENCES tool_calls(id), argument_hash TEXT NOT NULL, result_json TEXT NOT NULL) STRICT;
CREATE TABLE device_resource_leases ( device_id TEXT NOT NULL REFERENCES devices(id), resource TEXT NOT NULL, task_id TEXT NOT NULL REFERENCES tasks(id), acquired_at INTEGER NOT NULL, PRIMARY KEY(device_id,resource) ) STRICT;
CREATE TABLE model_options ( connection_id TEXT NOT NULL REFERENCES model_connections(id), model TEXT NOT NULL, image_input INTEGER CHECK (image_input IS NULL OR image_input IN (0,1)), reasoning_levels_json TEXT NOT NULL DEFAULT '[]', version INTEGER NOT NULL DEFAULT 1 CHECK (version > 0), PRIMARY KEY (connection_id, model) ) STRICT;
CREATE TABLE model_display_names ( provider TEXT NOT NULL, endpoint TEXT NOT NULL, model TEXT NOT NULL, display_name TEXT NOT NULL, PRIMARY KEY (provider, endpoint, model) ) STRICT;
CREATE TABLE agent_topic_edits(bot_id TEXT NOT NULL REFERENCES bots(id),client_id TEXT NOT NULL,request_hash TEXT NOT NULL,PRIMARY KEY(bot_id,client_id)) STRICT;
CREATE TABLE agent_topic_children(conversation_id TEXT PRIMARY KEY REFERENCES conversations(id),root_conversation_id TEXT NOT NULL REFERENCES conversations(id)) STRICT;
CREATE TABLE agent_roles(workspace_id TEXT NOT NULL,owner_user_id TEXT NOT NULL,role TEXT NOT NULL,bot_id TEXT NOT NULL REFERENCES bots(id),PRIMARY KEY(workspace_id,owner_user_id,role)) STRICT;
CREATE TABLE agent_topics(conversation_id TEXT PRIMARY KEY REFERENCES conversations(id),bot_id TEXT NOT NULL REFERENCES bots(id),audience TEXT NOT NULL CHECK(audience IN ('private','public')),source_context TEXT NOT NULL,read_seq INTEGER NOT NULL DEFAULT 0,created_at INTEGER NOT NULL) STRICT;
CREATE TABLE agent_topic_inputs(position INTEGER PRIMARY KEY AUTOINCREMENT,bot_id TEXT NOT NULL REFERENCES bots(id),client_id TEXT NOT NULL,request_hash TEXT NOT NULL,conversation_id TEXT NOT NULL REFERENCES agent_topics(conversation_id),message_id TEXT NOT NULL,content TEXT NOT NULL,session_id TEXT NOT NULL,task_id TEXT REFERENCES tasks(id),status TEXT NOT NULL CHECK(status IN ('pending','accepted','cancelled')), model_selection_json TEXT,UNIQUE(bot_id,client_id)) STRICT;
CREATE TABLE task_model_selections(task_id TEXT PRIMARY KEY REFERENCES tasks(id),selection_json TEXT NOT NULL) STRICT;
CREATE TABLE bot_lifecycle_operations(id TEXT PRIMARY KEY,preview_id TEXT NOT NULL UNIQUE,bot_id TEXT NOT NULL REFERENCES bots(id),created_at INTEGER NOT NULL, phase TEXT NOT NULL DEFAULT 'done', replacement_id TEXT REFERENCES bots(id), page_cursor TEXT NOT NULL DEFAULT '', retry_at INTEGER NOT NULL DEFAULT 0) STRICT;
CREATE TABLE bot_lifecycle_objects(operation_id TEXT NOT NULL REFERENCES bot_lifecycle_operations(id),object_key TEXT NOT NULL,PRIMARY KEY(operation_id,object_key)) STRICT;
CREATE TABLE bot_lifecycle_revisions(bot_id TEXT PRIMARY KEY, revision INTEGER NOT NULL DEFAULT 0) STRICT;
CREATE TABLE cli_agent_items ( session_key TEXT NOT NULL REFERENCES cli_agent_sessions(key) ON DELETE CASCADE, item_id TEXT NOT NULL, ts INTEGER NOT NULL, body TEXT NOT NULL, seq INTEGER NOT NULL DEFAULT 0, epoch INTEGER NOT NULL DEFAULT 1, PRIMARY KEY (session_key, item_id) ) STRICT;
CREATE TABLE cli_agent_ops ( id TEXT PRIMARY KEY, device_id TEXT NOT NULL, session_key TEXT, op TEXT NOT NULL, args_json TEXT NOT NULL, status TEXT NOT NULL CHECK (status IN ('sent','succeeded','failed','unknown')), error_code TEXT, created_by TEXT NOT NULL, created_at INTEGER NOT NULL, finished_at INTEGER , group_id TEXT) STRICT;
CREATE TABLE cli_agent_requests ( id TEXT PRIMARY KEY, session_key TEXT NOT NULL, kind TEXT NOT NULL CHECK (kind IN ('permission','question')), tool TEXT NOT NULL, summary_json TEXT NOT NULL, options_json TEXT, status TEXT NOT NULL CHECK (status IN ('pending','answered','resolved','expired')), decided_by TEXT, decision_json TEXT, created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL ) STRICT;
CREATE TABLE cli_agent_supervision ( scope TEXT PRIMARY KEY, settings_json TEXT NOT NULL, updated_at INTEGER NOT NULL ) STRICT;
CREATE TABLE cli_agent_supervision_actions ( id TEXT PRIMARY KEY, session_key TEXT NOT NULL, turn INTEGER NOT NULL, ended_at INTEGER NOT NULL, kind TEXT NOT NULL CHECK (kind IN ('retry','usage_limit','wakeup')), attempt INTEGER NOT NULL, due_at INTEGER NOT NULL, status TEXT NOT NULL CHECK (status IN ('pending','sent','recovered','skipped','failed','cancelled')), reason TEXT, created_at INTEGER NOT NULL, finished_at INTEGER, UNIQUE (session_key, turn, ended_at) ) STRICT;
CREATE TABLE "personal_connectors" ( id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL, owner_user_id TEXT NOT NULL, name TEXT NOT NULL, url TEXT NOT NULL, transport TEXT NOT NULL CHECK(transport IN ('http','sse')), provider TEXT NOT NULL DEFAULT 'mcp' CHECK(provider IN ('mcp','gmail','github')), account TEXT, kind TEXT NOT NULL DEFAULT 'mcp', enabled INTEGER NOT NULL DEFAULT 1, version INTEGER NOT NULL DEFAULT 1, credential TEXT, tools_json TEXT NOT NULL DEFAULT '[]', checked_at INTEGER, error TEXT, created_at INTEGER NOT NULL ) STRICT;
CREATE TABLE personal_connector_monitors ( id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL, owner_user_id TEXT NOT NULL, connector_id TEXT NOT NULL REFERENCES personal_connectors(id) ON DELETE CASCADE, bot_id TEXT NOT NULL, name TEXT NOT NULL, repos_json TEXT NOT NULL DEFAULT '[]', ci_mode TEXT NOT NULL DEFAULT 'mine' CHECK(ci_mode IN ('default_branch','mine','all','off')), muted_repos_json TEXT NOT NULL DEFAULT '[]', ignore_branches_json TEXT NOT NULL DEFAULT '[]', delivery TEXT NOT NULL DEFAULT 'notify' CHECK(delivery IN ('notify','task')), enabled INTEGER NOT NULL DEFAULT 1, interval_seconds INTEGER NOT NULL DEFAULT 300, secret_enc TEXT, last_run_at INTEGER, last_error TEXT, state_json TEXT NOT NULL DEFAULT '{}', version INTEGER NOT NULL DEFAULT 1, created_at INTEGER NOT NULL ) STRICT;
CREATE TABLE personal_connector_deliveries ( monitor_id TEXT NOT NULL REFERENCES personal_connector_monitors(id) ON DELETE CASCADE, fingerprint TEXT NOT NULL, kind TEXT NOT NULL, summary TEXT NOT NULL, delivered_at INTEGER NOT NULL, task_id TEXT, PRIMARY KEY(monitor_id, fingerprint) ) STRICT;
CREATE TABLE "cli_agent_sessions" ( key TEXT PRIMARY KEY, device_id TEXT NOT NULL, engine TEXT NOT NULL, native_id TEXT NOT NULL, config_dir TEXT NOT NULL, cwd TEXT NOT NULL, title TEXT NOT NULL DEFAULT '', git_branch TEXT, state TEXT NOT NULL CHECK (state IN ('running','waiting','idle','stopped')), waiting_for TEXT, live_in TEXT CHECK (live_in IN ('nexbot','terminal','desktop','background')), terminal TEXT, model TEXT, cli_version TEXT, last_activity_at INTEGER NOT NULL, hidden INTEGER NOT NULL DEFAULT 0 CHECK (hidden IN (0,1)), first_seen_at INTEGER NOT NULL, updated_at INTEGER NOT NULL , summary_attempt_at INTEGER NOT NULL DEFAULT 0, created_at INTEGER, sort_order REAL, account_id TEXT, repo_root TEXT) STRICT;
CREATE TABLE cli_agent_outbox ( id TEXT PRIMARY KEY, workbench_id TEXT NOT NULL REFERENCES cli_agent_workbench(id), session_key TEXT NOT NULL, seq INTEGER NOT NULL, client_message_id TEXT NOT NULL, request_id TEXT NOT NULL, body TEXT NOT NULL, revises_message_id TEXT, delivery TEXT NOT NULL CHECK (delivery IN ('send','queue','steer')), status TEXT NOT NULL CHECK (status IN ('pending','claimed','sent','confirmed','failed','withdrawn','uncertain')), error_code TEXT, /** the cli_agent_ops row of the dispatch in flight or last attempted */ op_id TEXT, version INTEGER NOT NULL DEFAULT 1, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, UNIQUE (workbench_id, client_message_id) ) STRICT;
CREATE TABLE cli_agent_queue_state ( workbench_id TEXT PRIMARY KEY REFERENCES cli_agent_workbench(id), session_key TEXT NOT NULL, paused INTEGER NOT NULL DEFAULT 0 CHECK (paused IN (0,1)), pause_reason TEXT, next_seq INTEGER NOT NULL DEFAULT 1, updated_at INTEGER NOT NULL ) STRICT;
CREATE TABLE cli_agent_send_requests ( request_id TEXT PRIMARY KEY, fingerprint TEXT NOT NULL, outbox_id TEXT, created_at INTEGER NOT NULL ) STRICT;
CREATE TABLE cli_agent_notes ( id TEXT PRIMARY KEY, workbench_id TEXT NOT NULL REFERENCES cli_agent_workbench(id), message_id TEXT NOT NULL, num INTEGER NOT NULL DEFAULT 1, sel_start INTEGER, sel_end INTEGER, content TEXT NOT NULL, version INTEGER NOT NULL DEFAULT 1, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL ) STRICT;
CREATE TABLE cli_translation_settings ( id INTEGER PRIMARY KEY CHECK(id=1), connection_id TEXT REFERENCES model_connections(id), model TEXT, version INTEGER NOT NULL, CHECK((connection_id IS NULL) = (model IS NULL)) ) STRICT;
CREATE TABLE cli_agent_images ( id TEXT PRIMARY KEY, device_id TEXT NOT NULL, origin TEXT NOT NULL, mime TEXT NOT NULL, size INTEGER NOT NULL, ciphertext TEXT NOT NULL, object_key TEXT, ciphertext_hash TEXT, created_at INTEGER NOT NULL, published INTEGER NOT NULL DEFAULT 0 ) STRICT;
CREATE TABLE cli_history_images ( id TEXT PRIMARY KEY, session_key TEXT NOT NULL REFERENCES cli_agent_sessions(key) ON DELETE CASCADE, item_id TEXT NOT NULL, locator TEXT NOT NULL, file_id TEXT REFERENCES cli_agent_images(id), UNIQUE(session_key,item_id,locator) ) STRICT;
CREATE TABLE "cli_agent_workbench" ( id TEXT PRIMARY KEY, session_key TEXT, device_id TEXT, engine TEXT, cwd TEXT NOT NULL DEFAULT '', parent_id TEXT REFERENCES cli_agent_workbench(id), kind TEXT NOT NULL DEFAULT 'main' CHECK (kind IN ('main','fork','side','worker')), title TEXT NOT NULL DEFAULT '', archived INTEGER NOT NULL DEFAULT 0 CHECK (archived IN (0,1)), deleted_at INTEGER, version INTEGER NOT NULL DEFAULT 1, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL , active_account_id TEXT, pending_handoff_json TEXT) STRICT;
CREATE TABLE cli_team_runs ( id TEXT PRIMARY KEY, lead_key TEXT NOT NULL, device_id TEXT NOT NULL, title TEXT NOT NULL, cwd TEXT NOT NULL, limits_json TEXT NOT NULL, status TEXT NOT NULL CHECK (status IN ('active','paused','finished','cancelled')), limit_hit TEXT, summary TEXT, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, finished_at INTEGER ) STRICT;
CREATE TABLE cli_team_workers ( id TEXT PRIMARY KEY, run_id TEXT NOT NULL REFERENCES cli_team_runs(id), name TEXT NOT NULL, engine TEXT NOT NULL, device_id TEXT NOT NULL, session_key TEXT, workbench_id TEXT, cwd TEXT NOT NULL, base_ref TEXT, role TEXT, title TEXT NOT NULL DEFAULT '', permissions TEXT NOT NULL, model TEXT, effort TEXT, status TEXT NOT NULL CHECK (status IN ('starting','active','stopped','failed')), created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, git_changes_json TEXT CHECK (git_changes_json IS NULL OR json_valid(git_changes_json)), review_replaced_by TEXT REFERENCES cli_team_workers(id), progress_note TEXT, progress_at INTEGER, UNIQUE (run_id, name) ) STRICT;
CREATE TABLE cli_team_tasks ( id TEXT PRIMARY KEY, run_id TEXT NOT NULL REFERENCES cli_team_runs(id), worker_id TEXT REFERENCES cli_team_workers(id), role TEXT, title TEXT NOT NULL, spec TEXT NOT NULL, launch_json TEXT, after_json TEXT NOT NULL DEFAULT '[]', status TEXT NOT NULL CHECK (status IN ('waiting','ready','running','succeeded','failed','blocked','cancelled')), rounds INTEGER NOT NULL DEFAULT 0, result TEXT, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL ) STRICT;
CREATE TABLE cli_team_dispatches ( id TEXT PRIMARY KEY, task_id TEXT NOT NULL REFERENCES cli_team_tasks(id), worker_id TEXT NOT NULL REFERENCES cli_team_workers(id), start_op_id TEXT, retry_of TEXT, failures INTEGER NOT NULL DEFAULT 0, status TEXT NOT NULL CHECK (status IN ('starting','running','reported','failed','stopped','unknown')), nudged_turn INTEGER, last_action_turn INTEGER, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, settled_at INTEGER , followup_spec TEXT, review_result TEXT) STRICT;
CREATE TABLE cli_team_mail ( id TEXT PRIMARY KEY, run_id TEXT NOT NULL REFERENCES cli_team_runs(id), seq INTEGER NOT NULL, sender TEXT NOT NULL, recipient TEXT NOT NULL, type TEXT NOT NULL CHECK (type IN ('task','report','question','answer','escalation','message','notice')), subject TEXT NOT NULL, body TEXT NOT NULL, payload_json TEXT, status TEXT NOT NULL CHECK (status IN ('pending','queued','delivered','read','held')), hold_reason TEXT, outbox_id TEXT, reply_to TEXT, created_at INTEGER NOT NULL, delivered_at INTEGER, read_at INTEGER, delivery_request_id TEXT, UNIQUE (run_id, seq) ) STRICT;
CREATE TABLE cli_team_settings ( id INTEGER PRIMARY KEY CHECK (id = 1), settings_json TEXT NOT NULL, updated_at INTEGER NOT NULL ) STRICT;
CREATE TABLE cli_agent_translations ( session_key TEXT NOT NULL REFERENCES cli_agent_sessions(key) ON DELETE CASCADE, item_id TEXT NOT NULL, cache_key TEXT NOT NULL, ciphertext TEXT, updated_at INTEGER NOT NULL, PRIMARY KEY (session_key, item_id, cache_key) ) STRICT;
CREATE TABLE bot_custom_avatars ( id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL, owner_user_id TEXT NOT NULL, mime TEXT NOT NULL, size INTEGER NOT NULL, ciphertext TEXT NOT NULL, created_at INTEGER NOT NULL ) STRICT;
CREATE TABLE cli_agent_translation_verdicts ( session_key TEXT NOT NULL REFERENCES cli_agent_sessions(key) ON DELETE CASCADE, item_id TEXT NOT NULL, source_hash TEXT NOT NULL, verdict TEXT NOT NULL, offer_manual INTEGER NOT NULL, decided_by TEXT NOT NULL, updated_at INTEGER NOT NULL, policy_version INTEGER NOT NULL DEFAULT 1, confidence REAL CHECK(confidence BETWEEN 0 AND 1), retry_at INTEGER, selected_parts TEXT NOT NULL DEFAULT '[]', PRIMARY KEY (session_key, item_id, source_hash) ) STRICT;
CREATE TABLE vault_items ( id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL, owner_user_id TEXT NOT NULL, scene TEXT NOT NULL, form_json TEXT NOT NULL CHECK(json_valid(form_json)), secret_ref TEXT NOT NULL REFERENCES secrets(id), created_by TEXT NOT NULL, version INTEGER NOT NULL DEFAULT 1 CHECK(version>0), created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, last_used_at INTEGER, deleted_at INTEGER ) STRICT;
CREATE TABLE vault_requests ( id TEXT PRIMARY KEY, kind TEXT NOT NULL CHECK(kind IN ('fill','reveal')), item_id TEXT REFERENCES vault_items(id), scene TEXT, form_json TEXT, requester TEXT NOT NULL, conversation_id TEXT, message_id TEXT REFERENCES agent_messages(id), cli_request_id TEXT, tool_call_id TEXT REFERENCES tool_calls(id), status TEXT NOT NULL CHECK(status IN ('pending','provided','dismissed','superseded','expired','revealed')), decided_by_session_id TEXT, decided_device TEXT, created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL, decided_at INTEGER, expected_version INTEGER, CHECK(kind='fill' OR item_id IS NOT NULL) ) STRICT;
CREATE TABLE vault_events ( id TEXT PRIMARY KEY, item_id TEXT NOT NULL, actor TEXT NOT NULL, action TEXT NOT NULL CHECK(action IN ('create','update','rename','reveal','use','delete','restore','purge')), tool_call_id TEXT, sink TEXT, channel TEXT, created_at INTEGER NOT NULL ) STRICT;
CREATE TABLE vault_wakeups ( request_id TEXT PRIMARY KEY, target_kind TEXT NOT NULL CHECK(target_kind IN ('bot','cli')), target_id TEXT NOT NULL, conversation_id TEXT, content TEXT NOT NULL, session_id TEXT NOT NULL, source_key TEXT NOT NULL, status TEXT NOT NULL CHECK(status IN ('pending','delivered','dead')) DEFAULT 'pending', attempts INTEGER NOT NULL DEFAULT 0, next_at INTEGER NOT NULL, created_at INTEGER NOT NULL, delivered_at INTEGER ) STRICT;
CREATE TABLE group_defaults(id INTEGER PRIMARY KEY CHECK(id=1), rules TEXT NOT NULL, version INTEGER NOT NULL DEFAULT 1) STRICT;
CREATE TABLE native_groups ( id TEXT PRIMARY KEY, name TEXT NOT NULL, rules TEXT NOT NULL, version INTEGER NOT NULL DEFAULT 1, archived INTEGER NOT NULL DEFAULT 0, read_seq INTEGER NOT NULL DEFAULT 0, updated_at INTEGER NOT NULL , lead_bot_id TEXT REFERENCES bots(id), dispatch_consent INTEGER CHECK(dispatch_consent IN (0,1))) STRICT;
CREATE TABLE group_members ( group_id TEXT NOT NULL REFERENCES native_groups(id) ON DELETE CASCADE, bot_id TEXT NOT NULL REFERENCES bots(id), position INTEGER NOT NULL, manager INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(group_id,bot_id) ) STRICT;
CREATE TABLE group_messages ( seq INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT NOT NULL UNIQUE, group_id TEXT NOT NULL REFERENCES native_groups(id) ON DELETE CASCADE, root_id TEXT NOT NULL REFERENCES group_roots(id), sender_id TEXT, author TEXT NOT NULL, content TEXT NOT NULL, mentions TEXT NOT NULL, quote_id TEXT, route TEXT NOT NULL, note TEXT NOT NULL DEFAULT '', snapshot TEXT, rule_version INTEGER, defaults_version INTEGER, source_task TEXT, created_at INTEGER NOT NULL , deleted_at INTEGER, return_pending INTEGER NOT NULL DEFAULT 0) STRICT;
CREATE TABLE group_deliveries ( id TEXT PRIMARY KEY, group_id TEXT NOT NULL REFERENCES native_groups(id) ON DELETE CASCADE, root_id TEXT NOT NULL REFERENCES group_roots(id), message_id TEXT NOT NULL REFERENCES group_messages(id) ON DELETE CASCADE, bot_id TEXT NOT NULL, stage TEXT NOT NULL, status TEXT NOT NULL, detail TEXT NOT NULL DEFAULT '', task_id TEXT UNIQUE, external_unread INTEGER NOT NULL DEFAULT 0, attempt INTEGER NOT NULL DEFAULT 0, dispatch_id TEXT, dispatch_sent_at INTEGER, UNIQUE(message_id,bot_id,stage) ) STRICT;
CREATE TABLE group_task_origins(task_id TEXT PRIMARY KEY, root_id TEXT NOT NULL REFERENCES group_roots(id), group_id TEXT NOT NULL, execution INTEGER NOT NULL DEFAULT 0) STRICT;
CREATE TABLE group_projection_cleanup(runtime_id TEXT PRIMARY KEY) STRICT;
CREATE TABLE group_receipts(actor TEXT NOT NULL, operation_id TEXT NOT NULL, digest TEXT NOT NULL, result TEXT NOT NULL, PRIMARY KEY(actor,operation_id)) STRICT;
CREATE TABLE group_files(id TEXT PRIMARY KEY, group_id TEXT NOT NULL REFERENCES native_groups(id) ON DELETE CASCADE, message_id TEXT REFERENCES group_messages(id) ON DELETE CASCADE, session_id TEXT NOT NULL, name TEXT NOT NULL, size INTEGER NOT NULL, mime TEXT NOT NULL, ciphertext TEXT NOT NULL, created_at INTEGER NOT NULL) STRICT;
CREATE TABLE bot_skills ( bot_id TEXT NOT NULL REFERENCES bots(id), id TEXT NOT NULL, title TEXT NOT NULL, content TEXT NOT NULL, version INTEGER NOT NULL DEFAULT 1, PRIMARY KEY(bot_id,id) ) STRICT;
CREATE TABLE file_annotations ( bot_id TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE, revision TEXT NOT NULL, id TEXT NOT NULL, start INTEGER NOT NULL, end INTEGER NOT NULL, ciphertext TEXT NOT NULL, PRIMARY KEY(bot_id,revision,id) ) STRICT;
CREATE TABLE personal_wecom_apps ( connector_id TEXT PRIMARY KEY REFERENCES personal_connectors(id) ON DELETE CASCADE, wecom_bot_id TEXT NOT NULL UNIQUE, bot_secret TEXT NOT NULL, name TEXT, owner_userid TEXT, bind_code TEXT, bind_expires_at INTEGER, bind_attempts INTEGER NOT NULL DEFAULT 0, bot_id TEXT NOT NULL REFERENCES bots(id), receiver_generation INTEGER NOT NULL DEFAULT 1, verified_at INTEGER, connection TEXT NOT NULL CHECK(connection IN ('idle','connected','disabled','error')), error TEXT, created_at INTEGER NOT NULL ) STRICT;
CREATE TABLE personal_wecom_messages ( message_id TEXT NOT NULL, wecom_bot_id TEXT NOT NULL REFERENCES personal_wecom_apps(wecom_bot_id) ON DELETE CASCADE, chat_id TEXT NOT NULL, chat_type TEXT NOT NULL CHECK(chat_type IN ('single','group')), req_id TEXT, sender_userid TEXT NOT NULL, task_id TEXT REFERENCES tasks(id) ON DELETE SET NULL, input_seq INTEGER, created_at INTEGER NOT NULL, state TEXT NOT NULL CHECK(state IN ('processing','completed','failed')), lease_until INTEGER, lease_token TEXT, CHECK((state='processing')=(lease_until IS NOT NULL) AND (state='processing')=(lease_token IS NOT NULL)), PRIMARY KEY(wecom_bot_id,message_id) ) STRICT;
CREATE TABLE personal_wecom_task_origins ( task_id TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE, connector_id TEXT REFERENCES personal_connectors(id) ON DELETE SET NULL, bot_id TEXT NOT NULL REFERENCES bots(id), receiver_generation INTEGER NOT NULL, chat_id TEXT, chat_type TEXT, sender_userid TEXT ) STRICT;
CREATE TABLE personal_wecom_outbound ( source_key TEXT PRIMARY KEY, wecom_bot_id TEXT NOT NULL REFERENCES personal_wecom_apps(wecom_bot_id) ON DELETE CASCADE, chat_id TEXT NOT NULL, message_id TEXT, answer_id TEXT, actionable INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL, state TEXT NOT NULL DEFAULT 'sending' CHECK(state IN ('sending','sent','retry','unknown')), retry_at INTEGER ) STRICT;
CREATE TABLE message_deletion_jobs(id TEXT PRIMARY KEY,bot_id TEXT REFERENCES bots(id),group_id TEXT, message_ids TEXT NOT NULL CHECK(json_valid(message_ids)),cursor INTEGER NOT NULL DEFAULT 0, document_cursor INTEGER NOT NULL DEFAULT 0,ledger_cursor INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL,next_attempt INTEGER NOT NULL DEFAULT 0,attempts INTEGER NOT NULL DEFAULT 0,completed_at INTEGER, CHECK((bot_id IS NULL) != (group_id IS NULL))) STRICT;
CREATE TABLE message_forward_receipts(id TEXT PRIMARY KEY,request_hash TEXT NOT NULL) STRICT;
CREATE TABLE retired_call_keys (digest TEXT PRIMARY KEY) WITHOUT ROWID;
CREATE TABLE user_preferences ( key TEXT PRIMARY KEY, value_json TEXT NOT NULL, version INTEGER NOT NULL DEFAULT 1, updated_at INTEGER NOT NULL ) STRICT;
CREATE TABLE cli_agent_spans ( id INTEGER PRIMARY KEY, session_key TEXT NOT NULL REFERENCES cli_agent_sessions(key) ON DELETE CASCADE, state TEXT NOT NULL CHECK(state IN ('running','waiting')), started_at INTEGER NOT NULL, ended_at INTEGER ) STRICT;
CREATE TABLE cli_agent_turns ( session_key TEXT NOT NULL REFERENCES cli_agent_sessions(key) ON DELETE CASCADE, turn_id TEXT NOT NULL, started_at INTEGER NOT NULL, ended_at INTEGER, outcome TEXT NOT NULL CHECK(outcome IN ('open','end','error','interrupted')), digest_json TEXT NOT NULL, updated_at INTEGER NOT NULL, PRIMARY KEY(session_key,turn_id) ) STRICT;
CREATE TABLE cli_summary_settings ( id INTEGER PRIMARY KEY CHECK(id=1), connection_id TEXT REFERENCES model_connections(id), model TEXT, version INTEGER NOT NULL, CHECK((connection_id IS NULL) = (model IS NULL)) ) STRICT;
CREATE TABLE cli_agent_summaries ( session_key TEXT PRIMARY KEY REFERENCES cli_agent_sessions(key) ON DELETE CASCADE, summary_json TEXT, covered_until INTEGER NOT NULL DEFAULT 0, covered_turn_id TEXT NOT NULL DEFAULT '', model TEXT, generated_at INTEGER, transient_failures INTEGER NOT NULL DEFAULT 0, failed_batch TEXT, retry_at INTEGER NOT NULL DEFAULT 0 , parse_failures INTEGER NOT NULL DEFAULT 0) STRICT;
CREATE TABLE cli_worktree_aliases ( id TEXT PRIMARY KEY, device_id TEXT NOT NULL, repo_root TEXT NOT NULL, repo_root_key TEXT NOT NULL, path TEXT NOT NULL, path_key TEXT NOT NULL, name TEXT NOT NULL, last_used_at INTEGER, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, UNIQUE (device_id, path_key) ) STRICT;
CREATE TABLE topic_pairs_judged(a TEXT NOT NULL,b TEXT NOT NULL,verdict TEXT NOT NULL,judged_at INTEGER NOT NULL,PRIMARY KEY(a,b)) STRICT;
CREATE TABLE memory_alerts(key TEXT PRIMARY KEY,todo_id TEXT,raised_at INTEGER NOT NULL,cleared_at INTEGER) STRICT;
CREATE TABLE cli_memory_state(id INTEGER PRIMARY KEY CHECK(id=1),covered_until INTEGER NOT NULL DEFAULT 0,covered_turn TEXT NOT NULL DEFAULT '',failures INTEGER NOT NULL DEFAULT 0,next_at INTEGER NOT NULL DEFAULT 0) STRICT;
CREATE TABLE cli_agent_conversation ( session_key TEXT NOT NULL REFERENCES cli_agent_sessions(key) ON DELETE CASCADE, item_id TEXT NOT NULL, turn_id TEXT NOT NULL, ts INTEGER NOT NULL, seq INTEGER NOT NULL, epoch INTEGER NOT NULL, body TEXT NOT NULL, PRIMARY KEY(session_key, item_id) ) STRICT;
CREATE TABLE library_settings( id INTEGER PRIMARY KEY CHECK(id=1), initialized INTEGER NOT NULL DEFAULT 0, compose_enabled INTEGER NOT NULL DEFAULT 0, version INTEGER NOT NULL DEFAULT 0 ) STRICT;
CREATE TABLE library_reading( chapter_id TEXT PRIMARY KEY, book_id TEXT NOT NULL, saved INTEGER NOT NULL DEFAULT 0, seen_revision TEXT, seen_blocks TEXT, position_block TEXT, position_offset REAL, opened_at INTEGER ) STRICT;
CREATE TABLE library_drafts( chapter_id TEXT PRIMARY KEY, fingerprint TEXT NOT NULL, ciphertext TEXT, failures INTEGER NOT NULL, next_at INTEGER NOT NULL ) STRICT;
CREATE TABLE library_inputs( source TEXT NOT NULL, chapter_id TEXT NOT NULL REFERENCES library_drafts(chapter_id) ON DELETE CASCADE, PRIMARY KEY(source,chapter_id) ) STRICT;
CREATE TABLE "devices" ( id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL, owner_user_id TEXT NOT NULL, name TEXT NOT NULL, platform TEXT NOT NULL CHECK (platform IN ('windows','macos','linux','android')), protocol_version TEXT NOT NULL, status TEXT NOT NULL CHECK (status IN ('enrolling','bound','revoked')), capabilities_json TEXT NOT NULL CHECK (json_valid(capabilities_json)), last_seen_at INTEGER, created_at INTEGER NOT NULL, revoked_at INTEGER, version INTEGER NOT NULL DEFAULT 1 CHECK (version > 0), session_id TEXT, machine_id TEXT, UNIQUE (id, workspace_id, owner_user_id), FOREIGN KEY (workspace_id, owner_user_id) REFERENCES memberships(workspace_id, user_id), CHECK ((status = 'revoked') = (revoked_at IS NOT NULL)), CHECK (platform != 'android' OR (session_id IS NOT NULL AND machine_id IS NULL)) ) STRICT;
CREATE TABLE workspace_memories ( id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL, owner_user_id TEXT NOT NULL, scope TEXT NOT NULL CHECK (scope IN ('workspace', 'project', 'bot')), project_key TEXT, bot_id TEXT, kind TEXT NOT NULL CHECK (kind IN ('fact', 'decision', 'rule', 'lesson', 'observation')), title TEXT NOT NULL DEFAULT '', content TEXT NOT NULL, tags_json TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(tags_json) AND json_type(tags_json) = 'array'), source_kind TEXT NOT NULL DEFAULT 'cli', source_ref TEXT NOT NULL DEFAULT '', sensitivity TEXT NOT NULL DEFAULT 'normal' CHECK (sensitivity IN ('normal', 'restricted')), status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'superseded', 'deleted')), superseded_by TEXT REFERENCES workspace_memories(id), version INTEGER NOT NULL DEFAULT 1 CHECK (version > 0), content_hash TEXT NOT NULL CHECK (length(content_hash) = 64), created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, FOREIGN KEY (workspace_id, owner_user_id) REFERENCES memberships(workspace_id, user_id), CHECK ((scope != 'project') OR (project_key IS NOT NULL AND length(trim(project_key)) > 0)) ) STRICT;
CREATE VIRTUAL TABLE workspace_memory_search USING fts5( memory_id UNINDEXED, project_key UNINDEXED, title, content, tags, tokenize='trigram' );
CREATE TABLE workspace_memory_versions ( memory_id TEXT NOT NULL REFERENCES workspace_memories(id), version INTEGER NOT NULL CHECK (version > 0), title TEXT NOT NULL, content TEXT NOT NULL, tags_json TEXT NOT NULL CHECK (json_valid(tags_json)), content_hash TEXT NOT NULL CHECK (length(content_hash) = 64), actor TEXT NOT NULL DEFAULT 'owner', created_at INTEGER NOT NULL, PRIMARY KEY (memory_id, version) ) STRICT;
CREATE TABLE kb_books ( id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL, owner_user_id TEXT NOT NULL, slug TEXT NOT NULL, title TEXT NOT NULL, description TEXT NOT NULL DEFAULT '', scope TEXT NOT NULL DEFAULT 'workspace' CHECK (scope IN ('workspace', 'bot')), bot_id TEXT, cover TEXT, index_document_id TEXT REFERENCES memory_documents(id), status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'deleted')), version INTEGER NOT NULL DEFAULT 1 CHECK (version > 0), created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, project_key TEXT, FOREIGN KEY (workspace_id, owner_user_id) REFERENCES memberships(workspace_id, user_id) ) STRICT;
CREATE TABLE kb_links ( from_document_id TEXT NOT NULL REFERENCES memory_documents(id), to_document_id TEXT NOT NULL REFERENCES memory_documents(id), book_id TEXT NOT NULL REFERENCES kb_books(id), link_text TEXT NOT NULL DEFAULT '', kind TEXT NOT NULL DEFAULT 'ref' CHECK (kind IN ('index', 'ref', 'supersedes')), PRIMARY KEY (from_document_id, to_document_id, kind) ) STRICT;
CREATE TABLE "memory_vectors" ( kind TEXT NOT NULL CHECK (kind IN ('memory', 'episode', 'document', 'workspace_memory')), ref_id TEXT NOT NULL, model TEXT NOT NULL, dims INTEGER NOT NULL, vector BLOB NOT NULL, content_hash TEXT NOT NULL, updated_at INTEGER NOT NULL, PRIMARY KEY (kind, ref_id) ) STRICT;
CREATE TABLE todo_attachments ( todo_id TEXT NOT NULL REFERENCES todos(id) ON DELETE CASCADE, attachment_id TEXT NOT NULL, sort_order INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL, PRIMARY KEY (todo_id, attachment_id) ) STRICT;
CREATE TABLE bot_projects ( id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL, owner_user_id TEXT NOT NULL, bot_id TEXT NOT NULL REFERENCES bots(id), device_id TEXT NOT NULL, cwd TEXT NOT NULL, label TEXT NOT NULL DEFAULT '', created_at INTEGER NOT NULL, UNIQUE (workspace_id, owner_user_id, device_id, cwd) ) STRICT;
CREATE TABLE bot_cli_sessions ( session_key TEXT PRIMARY KEY, workspace_id TEXT NOT NULL, owner_user_id TEXT NOT NULL, bot_id TEXT NOT NULL REFERENCES bots(id), origin TEXT NOT NULL CHECK (origin IN ('started','linked','assigned')), created_at INTEGER NOT NULL ) STRICT;
CREATE TABLE bot_cli_dispatches ( id TEXT PRIMARY KEY, bot_id TEXT NOT NULL REFERENCES bots(id), session_key TEXT NOT NULL, conversation_id TEXT, session_id TEXT, title TEXT NOT NULL, done_when_json TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(done_when_json)), status TEXT NOT NULL CHECK (status IN ('running','reviewing','accepted','needs_user','cancelled')), rework_count INTEGER NOT NULL DEFAULT 0 CHECK (rework_count BETWEEN 0 AND 2), after_turn INTEGER NOT NULL DEFAULT 0, base_turn INTEGER, base_ended_at INTEGER, prompt_hash TEXT, sent_at INTEGER NOT NULL, result_turn INTEGER, result_reason TEXT, result_error TEXT, result_text TEXT, question TEXT, delivered_at INTEGER, delivery_task_id TEXT, delivery_attempts INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL , git_base TEXT, checks_json TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(checks_json)), team_runs_json TEXT CHECK (team_runs_json IS NULL OR json_valid(team_runs_json)), git_changes_json TEXT CHECK (git_changes_json IS NULL OR json_valid(git_changes_json)), group_id TEXT, group_root_id TEXT, group_message_id TEXT, question_id TEXT, options_json TEXT, answered_id TEXT, answer_text TEXT, answer_at INTEGER, answer_ref TEXT, relay_json TEXT, result_at INTEGER, shots_dir TEXT, shots_off INTEGER NOT NULL DEFAULT 0 CHECK (shots_off IN (0,1)), shots_tasks_json TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(shots_tasks_json)), shots_json TEXT CHECK (shots_json IS NULL OR json_valid(shots_json))) STRICT;
CREATE TABLE cli_session_attention ( session_key TEXT PRIMARY KEY, workspace_id TEXT NOT NULL, owner_user_id TEXT NOT NULL, phase TEXT CHECK (phase IS NULL OR phase IN ('error','needs_you','decide','done','working','dispatched','reviewing','idle')), phase_since INTEGER, turn_ended_at INTEGER, turn_device_ended_at INTEGER, turn_reason TEXT CHECK (turn_reason IS NULL OR turn_reason IN ('end','error','interrupted')), turn_error TEXT, turn_by_bot INTEGER NOT NULL DEFAULT 0 CHECK (turn_by_bot IN (0, 1)), seen_at INTEGER NOT NULL DEFAULT 0 , mobile_seen_at INTEGER NOT NULL DEFAULT 0) STRICT;
CREATE TABLE cli_agent_accounts ( device_id TEXT NOT NULL, account_id TEXT NOT NULL, engine TEXT NOT NULL, name TEXT NOT NULL, built_in INTEGER NOT NULL CHECK (built_in IN (0,1)), is_default INTEGER NOT NULL CHECK (is_default IN (0,1)), shared_home INTEGER NOT NULL CHECK (shared_home IN (0,1)), continuation_key TEXT NOT NULL, dir_label TEXT NOT NULL DEFAULT '', status TEXT NOT NULL CHECK (status IN ('ok','unauth','missing','conflict','unknown')), status_detail TEXT, quota_json TEXT, updated_at INTEGER NOT NULL, api_json TEXT, team INTEGER NOT NULL DEFAULT 0 CHECK (team IN (0,1)), PRIMARY KEY (device_id, account_id) ) STRICT;
CREATE TABLE cli_agent_workbench_segments ( workbench_id TEXT NOT NULL REFERENCES cli_agent_workbench(id) ON DELETE CASCADE, seq INTEGER NOT NULL, session_key TEXT NOT NULL, account_id TEXT, account_name TEXT NOT NULL DEFAULT '', transition TEXT NOT NULL DEFAULT 'initial' CHECK (transition IN ('initial','native','handoff')), created_at INTEGER NOT NULL, PRIMARY KEY (workbench_id, seq), UNIQUE (session_key) ) STRICT;
CREATE TABLE cli_agent_workbench_events ( id TEXT PRIMARY KEY, workbench_id TEXT NOT NULL REFERENCES cli_agent_workbench(id) ON DELETE CASCADE, after_session_key TEXT NOT NULL, after_turn_id TEXT, account_id TEXT, account_name TEXT NOT NULL DEFAULT '', transition TEXT NOT NULL CHECK (transition IN ('native','handoff')), pending INTEGER NOT NULL DEFAULT 0 CHECK (pending IN (0,1)), created_at INTEGER NOT NULL ) STRICT;
CREATE TABLE cli_agent_abandoned_starts ( op_id TEXT PRIMARY KEY, workbench_id TEXT NOT NULL, session_key TEXT, device_id TEXT NOT NULL, stopped INTEGER NOT NULL DEFAULT 0 CHECK (stopped IN (0,1)), created_at INTEGER NOT NULL ) STRICT;
CREATE TABLE apns_devices ( token_hash TEXT PRIMARY KEY, token_ciphertext TEXT NOT NULL, workspace_id TEXT NOT NULL, owner_user_id TEXT NOT NULL, session_id TEXT NOT NULL REFERENCES user_sessions(id) ON DELETE CASCADE, device_id TEXT NOT NULL, platform TEXT NOT NULL CHECK(platform='ios'), environment TEXT NOT NULL CHECK(environment IN ('sandbox','production')), bundle_id TEXT NOT NULL, cli_enabled INTEGER NOT NULL, reply_bot_ids TEXT NOT NULL CHECK(json_valid(reply_bot_ids)), created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, last_error TEXT, retry_after INTEGER NOT NULL DEFAULT 0, activity_token TEXT, activity_hash TEXT, activity_bot_enabled INTEGER NOT NULL DEFAULT 0, alerts_enabled INTEGER NOT NULL DEFAULT 1, reply_all_bots INTEGER NOT NULL DEFAULT 0, muted_bot_ids TEXT NOT NULL DEFAULT '[]', activity_cli_enabled INTEGER NOT NULL DEFAULT 0, appearance TEXT NOT NULL DEFAULT 'system' CHECK (appearance IN ('system','light','dark')), UNIQUE(workspace_id, owner_user_id, device_id, bundle_id, environment) ) STRICT;
CREATE TABLE cli_dispatch_defaults ( id INTEGER PRIMARY KEY CHECK (id = 1), settings_json TEXT NOT NULL, updated_at INTEGER NOT NULL ) STRICT;
CREATE TABLE job_archive_state ( job_id TEXT PRIMARY KEY REFERENCES agent_jobs(id) ON DELETE CASCADE, task_id TEXT NOT NULL, version INTEGER NOT NULL, archived_at INTEGER, restored_at INTEGER, source TEXT NOT NULL, batch_id TEXT NOT NULL ) STRICT;
CREATE TABLE job_archive_batches ( id TEXT PRIMARY KEY, bot_id TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE, request_key TEXT NOT NULL UNIQUE, argument_hash TEXT NOT NULL, source TEXT NOT NULL, message_id TEXT, action TEXT NOT NULL, result_json TEXT NOT NULL, created_at INTEGER NOT NULL ) STRICT;
CREATE TABLE cli_next_step_settings ( id INTEGER PRIMARY KEY CHECK (id = 1), enabled INTEGER NOT NULL DEFAULT 0 CHECK (enabled IN (0, 1)), updated_at INTEGER NOT NULL DEFAULT 0 ) STRICT;
CREATE TABLE cli_next_step_usage ( id TEXT PRIMARY KEY, purpose TEXT NOT NULL DEFAULT 'cli-next-step', model TEXT NOT NULL, status TEXT NOT NULL, reserved_tokens INTEGER NOT NULL, input_tokens INTEGER, cache_read INTEGER, cache_write INTEGER, output_tokens INTEGER, created_at INTEGER NOT NULL, finished_at INTEGER ) STRICT;
CREATE TABLE cli_agent_pastes ( op_id TEXT PRIMARY KEY, session_key TEXT NOT NULL, sent_at INTEGER NOT NULL, item_id TEXT, layout TEXT NOT NULL, UNIQUE(session_key, item_id) ) STRICT;
CREATE TABLE auto_approval_settings ( id INTEGER PRIMARY KEY CHECK(id=1), enabled INTEGER NOT NULL CHECK(enabled IN (0,1)), connection_id TEXT, model TEXT, script TEXT NOT NULL, version INTEGER NOT NULL ) STRICT;
CREATE TABLE auto_approval_log ( id INTEGER PRIMARY KEY, source TEXT NOT NULL, request_id TEXT NOT NULL, created_at INTEGER NOT NULL, body TEXT NOT NULL, UNIQUE(source,request_id) ) STRICT;
CREATE TABLE auto_approval_usage ( id TEXT PRIMARY KEY, purpose TEXT NOT NULL, model TEXT NOT NULL, status TEXT NOT NULL, reserved_tokens INTEGER NOT NULL, input_tokens INTEGER, output_tokens INTEGER, cache_read INTEGER, cache_write INTEGER, created_at INTEGER NOT NULL, finished_at INTEGER ) STRICT;
CREATE TABLE cli_team_call_receipts ( caller_key TEXT NOT NULL, command TEXT NOT NULL, request_id TEXT NOT NULL, status TEXT NOT NULL CHECK (status IN ('in_progress','done','unknown')), result_json TEXT, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, PRIMARY KEY (caller_key, command, request_id) ) STRICT;
CREATE TABLE user_nickname_changes ( id TEXT PRIMARY KEY, user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE, nickname TEXT NOT NULL, changed_at INTEGER NOT NULL ) STRICT;
CREATE TABLE external_bots ( bot_id TEXT PRIMARY KEY REFERENCES bots(id), workspace_id TEXT NOT NULL, owner_user_id TEXT NOT NULL, platform TEXT NOT NULL CHECK(platform IN ('grok','muse','dot')), token_hash TEXT NOT NULL UNIQUE CHECK(length(token_hash) = 64), intro TEXT NOT NULL DEFAULT '', linked_device_id TEXT REFERENCES devices(id) ON DELETE SET NULL, wake_url TEXT, wake_secret_enc TEXT, pending_secret_enc TEXT, wake_signature_header TEXT NOT NULL DEFAULT 'x-hub-signature-256', wake_status TEXT NOT NULL DEFAULT 'none' CHECK(wake_status IN ('none','active','failed','disabled')), wake_error TEXT, wake_failures INTEGER NOT NULL DEFAULT 0 CHECK(wake_failures >= 0), last_wake_at INTEGER, checkin_every_minutes INTEGER, last_seen_at INTEGER, signal_key_hash TEXT CHECK(signal_key_hash IS NULL OR length(signal_key_hash) = 64), signal_last_seen_at INTEGER, inbox_read_seq INTEGER NOT NULL DEFAULT 0 CHECK(inbox_read_seq >= 0), created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL ) STRICT;
CREATE TABLE external_bot_group_cursors ( bot_id TEXT NOT NULL REFERENCES external_bots(bot_id) ON DELETE CASCADE, group_id TEXT NOT NULL REFERENCES native_groups(id) ON DELETE CASCADE, read_seq INTEGER NOT NULL DEFAULT 0 CHECK(read_seq >= 0), joined_seq INTEGER NOT NULL DEFAULT 0 CHECK(joined_seq>=0), PRIMARY KEY(bot_id, group_id) ) STRICT;
CREATE TABLE external_bot_pairing_codes ( code_hash TEXT PRIMARY KEY CHECK(length(code_hash) = 64), workspace_id TEXT NOT NULL, owner_user_id TEXT NOT NULL, platform TEXT NOT NULL CHECK(platform IN ('grok','muse','dot')), display_name TEXT NOT NULL DEFAULT '', rebind_bot_id TEXT, status TEXT NOT NULL CHECK(status IN ('pending','paired','expired')), paired_bot_id TEXT, paired_device_id TEXT, created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL ) STRICT;
CREATE TABLE "routine_occurrences" ( id TEXT PRIMARY KEY, routine_id TEXT NOT NULL REFERENCES agent_routines(id), routine_version INTEGER NOT NULL, scheduled_at INTEGER NOT NULL, status TEXT NOT NULL CHECK(status IN ('pending','running','retrying','succeeded','failed','cancelled','skipped')), task_id TEXT UNIQUE REFERENCES tasks(id), created_at INTEGER NOT NULL, name TEXT NOT NULL, prompt TEXT NOT NULL, task_kind TEXT NOT NULL, trigger_source TEXT NOT NULL CHECK(trigger_source IN ('schedule','manual')), expires_at INTEGER, reason TEXT, started_at INTEGER, finished_at INTEGER, attempt INTEGER NOT NULL DEFAULT 0 CHECK(attempt>=0), max_attempts INTEGER NOT NULL DEFAULT 5 CHECK(max_attempts>=1), retry_at INTEGER, UNIQUE(routine_id,scheduled_at), CHECK((status='running') <= (task_id IS NOT NULL)), CHECK((status='retrying') <= (retry_at IS NOT NULL)) ) STRICT;
CREATE TABLE routine_occurrence_attempts ( occurrence_id TEXT NOT NULL REFERENCES routine_occurrences(id) ON DELETE CASCADE, attempt INTEGER NOT NULL CHECK(attempt>=1), task_id TEXT NOT NULL UNIQUE REFERENCES tasks(id), status TEXT NOT NULL CHECK(status IN ('running','succeeded','failed','cancelled','skipped')), error TEXT, started_at INTEGER NOT NULL, finished_at INTEGER, PRIMARY KEY(occurrence_id,attempt) ) STRICT;
CREATE TABLE matter_pages ( document_id TEXT PRIMARY KEY REFERENCES memory_documents(id) ON DELETE CASCADE, project_key TEXT NOT NULL, aliases_json TEXT NOT NULL DEFAULT '[]', open TEXT NOT NULL DEFAULT '', ongoing INTEGER NOT NULL DEFAULT 0 CHECK(ongoing IN (0,1)), concluded_at INTEGER NOT NULL, turns_json TEXT NOT NULL DEFAULT '[]', absorbed_json TEXT NOT NULL DEFAULT '[]', auto_version INTEGER NOT NULL, edits_json TEXT NOT NULL DEFAULT '{}', updated_at INTEGER NOT NULL ) STRICT;
CREATE TABLE matter_state ( project_key TEXT PRIMARY KEY, covered_until INTEGER NOT NULL DEFAULT 0, covered_turn TEXT NOT NULL DEFAULT '', failures INTEGER NOT NULL DEFAULT 0, next_at INTEGER NOT NULL DEFAULT 0, retry_until INTEGER NOT NULL DEFAULT 0, retry_turn TEXT NOT NULL DEFAULT '', last_error TEXT, last_success INTEGER ) STRICT;
CREATE TABLE matter_vectors ( document_id TEXT NOT NULL, piece INTEGER NOT NULL, model TEXT NOT NULL, dims INTEGER NOT NULL, vector BLOB NOT NULL, content_hash TEXT NOT NULL, PRIMARY KEY(document_id,piece,model) ) STRICT;
CREATE TABLE matter_lookups ( id TEXT PRIMARY KEY, at INTEGER NOT NULL, session_key TEXT NOT NULL, project_key TEXT NOT NULL, kind TEXT NOT NULL CHECK(kind IN ('find','open','source')), query TEXT NOT NULL, results_json TEXT NOT NULL, ms INTEGER NOT NULL ) STRICT;
CREATE TABLE "group_roots" ( id TEXT PRIMARY KEY, used INTEGER NOT NULL DEFAULT 0 CHECK(used BETWEEN 0 AND 20), stopped INTEGER NOT NULL DEFAULT 0, session_id TEXT NOT NULL, fallback_used INTEGER NOT NULL DEFAULT 0 ) STRICT;
CREATE TABLE group_handoffs ( root_id TEXT NOT NULL REFERENCES group_roots(id), sender TEXT NOT NULL, recipient TEXT NOT NULL ) STRICT;
CREATE TABLE external_bot_delegations ( call_id TEXT PRIMARY KEY, bot_id TEXT NOT NULL, sender_id TEXT NOT NULL, conversation_id TEXT NOT NULL, session_id TEXT NOT NULL, message_id TEXT NOT NULL UNIQUE, message_seq INTEGER NOT NULL, reply_id TEXT UNIQUE, created_at INTEGER NOT NULL, closed_at INTEGER, UNIQUE(bot_id,message_seq) ) STRICT;
CREATE TABLE cli_team_reviews ( run_id TEXT NOT NULL REFERENCES cli_team_runs(id), implementer TEXT PRIMARY KEY REFERENCES cli_team_workers(id), reviewer TEXT NOT NULL UNIQUE REFERENCES cli_team_workers(id), phase TEXT NOT NULL CHECK (phase IN ('waiting','implementing','reviewing','fixing','accepted','needs_decision','failed','cancelled')), round INTEGER NOT NULL DEFAULT 0, max_rounds INTEGER NOT NULL, extensions INTEGER NOT NULL DEFAULT 0 CHECK (extensions BETWEEN 0 AND 2), action TEXT CHECK (action IN ('baseline','review','recheck','fix')), implementer_inputs INTEGER NOT NULL DEFAULT 0, decision_id TEXT, pending_phase TEXT CHECK (pending_phase IN ('waiting','implementing','fixing')), decision_kind TEXT CHECK (decision_kind IN ('fail','error')), decision_reason TEXT, decision_version_json TEXT, version_json TEXT, stalled_at INTEGER, updated_at INTEGER NOT NULL ) STRICT;
CREATE TABLE group_conversations ( group_id TEXT NOT NULL REFERENCES native_groups(id) ON DELETE CASCADE, bot_id TEXT NOT NULL REFERENCES bots(id), conversation_id TEXT NOT NULL UNIQUE REFERENCES conversations(id), through_seq INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(group_id,bot_id) ) STRICT;
CREATE TABLE group_dispatch_waits ( group_id TEXT NOT NULL REFERENCES native_groups(id) ON DELETE CASCADE, bot_id TEXT NOT NULL, root_id TEXT NOT NULL, message_id TEXT NOT NULL REFERENCES group_messages(id) ON DELETE CASCADE, PRIMARY KEY(group_id,root_id) ) STRICT;
CREATE TABLE group_cli_sessions (session_key TEXT PRIMARY KEY, group_id TEXT NOT NULL) STRICT;
CREATE TABLE matter_aliases ( project_key TEXT PRIMARY KEY, target TEXT NOT NULL ) STRICT;
CREATE TABLE matter_sorting ( id INTEGER PRIMARY KEY CHECK(id=1), since INTEGER NOT NULL, failures INTEGER NOT NULL DEFAULT 0, next_at INTEGER NOT NULL DEFAULT 0, done_at INTEGER ) STRICT;
CREATE TABLE conversation_note_items ( conversation_id TEXT NOT NULL, id TEXT NOT NULL, seq INTEGER NOT NULL CHECK(seq > 0), bot_id TEXT NOT NULL, kind TEXT NOT NULL CHECK(kind IN ('rule','open','fact')), text TEXT NOT NULL, source TEXT, task_id TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, deleted_at INTEGER, delete_reason TEXT, deleted_by_task_id TEXT, delete_source TEXT, PRIMARY KEY (conversation_id, id), UNIQUE (conversation_id, seq) ) STRICT;
CREATE TABLE conversation_note_item_history ( id TEXT PRIMARY KEY, conversation_id TEXT NOT NULL, item_id TEXT NOT NULL, bot_id TEXT NOT NULL, kind TEXT NOT NULL CHECK(kind IN ('rule','open','fact')), text TEXT NOT NULL, source TEXT, task_id TEXT NOT NULL, edited_by_task_id TEXT NOT NULL, created_at INTEGER NOT NULL, archived_at INTEGER NOT NULL, FOREIGN KEY (conversation_id, item_id) REFERENCES conversation_note_items(conversation_id, id) ON DELETE CASCADE ) STRICT;
CREATE TABLE conversation_note_counters ( conversation_id TEXT PRIMARY KEY, bot_id TEXT NOT NULL, next_seq INTEGER NOT NULL CHECK(next_seq >= 1) ) STRICT;
CREATE TABLE conversation_handovers ( conversation_id TEXT PRIMARY KEY REFERENCES conversations(id), bot_id TEXT NOT NULL, first_entry TEXT NOT NULL, last_entry TEXT NOT NULL, started_at INTEGER NOT NULL, ended_at INTEGER NOT NULL, body TEXT NOT NULL, model TEXT NOT NULL, input_tokens INTEGER NOT NULL DEFAULT 0, output_tokens INTEGER NOT NULL DEFAULT 0, cache_read INTEGER NOT NULL DEFAULT 0, cache_write INTEGER NOT NULL DEFAULT 0, duration_ms INTEGER NOT NULL DEFAULT 0, notes_snapshot_json TEXT NOT NULL CHECK (json_valid(notes_snapshot_json)), gathered_at INTEGER NOT NULL, created_at INTEGER NOT NULL ) STRICT;
CREATE TABLE "maintenance_runs"( id TEXT PRIMARY KEY, conversation_id TEXT NOT NULL, bot_id TEXT NOT NULL, runtime_session_id TEXT NOT NULL, model_id TEXT NOT NULL, reason TEXT NOT NULL CHECK(reason IN ('digest','budget','prepare')), status TEXT NOT NULL CHECK(status IN ('active','ended','failed','interrupted')), estimate INTEGER NOT NULL, error TEXT, started_at INTEGER NOT NULL, ended_at INTEGER, CHECK((status='active')=(ended_at IS NULL)) ) STRICT;
CREATE TABLE document_chunks ( document_id TEXT NOT NULL REFERENCES memory_documents(id) ON DELETE CASCADE, chunk_index INTEGER NOT NULL, heading_path TEXT NOT NULL DEFAULT '', start_line INTEGER NOT NULL, end_line INTEGER NOT NULL, content TEXT NOT NULL, content_hash TEXT NOT NULL, updated_at INTEGER NOT NULL, PRIMARY KEY(document_id, chunk_index) ) STRICT;
CREATE VIRTUAL TABLE document_chunk_search USING fts5( document_id UNINDEXED, chunk_index UNINDEXED, heading_path, content, tokenize='trigram' );
CREATE TABLE document_chunk_vectors ( document_id TEXT NOT NULL REFERENCES memory_documents(id) ON DELETE CASCADE, chunk_index INTEGER NOT NULL, line_index INTEGER NOT NULL, model TEXT NOT NULL, dims INTEGER NOT NULL, vector BLOB NOT NULL, line_hash TEXT NOT NULL, updated_at INTEGER NOT NULL, PRIMARY KEY(document_id, chunk_index, line_index, model) ) STRICT;
CREATE TABLE job_splits ( id TEXT PRIMARY KEY, bot_id TEXT NOT NULL REFERENCES agent_inboxes(bot_id), conversation_id TEXT NOT NULL REFERENCES conversations(id), origin_task_id TEXT REFERENCES tasks(id), title TEXT NOT NULL, source_key TEXT NOT NULL UNIQUE, stopped_at INTEGER, merged_at INTEGER, created_at INTEGER NOT NULL ) STRICT;
CREATE TABLE account_flags(key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at INTEGER NOT NULL) STRICT;
CREATE TABLE stock_finance_bindings ( instance_id TEXT PRIMARY KEY, issuer TEXT NOT NULL, subject TEXT NOT NULL, grant_id TEXT NOT NULL, lease TEXT NOT NULL, expires_at INTEGER NOT NULL, connector_id TEXT NOT NULL, auto_grant INTEGER NOT NULL DEFAULT 1 , renewal TEXT) STRICT;
CREATE TABLE stock_finance_sessions ( session_id TEXT PRIMARY KEY REFERENCES user_sessions(id), instance_id TEXT NOT NULL REFERENCES stock_finance_bindings(instance_id), grant_id TEXT NOT NULL, lease TEXT NOT NULL ) STRICT;
CREATE TABLE stock_report_cursors (instance_id TEXT PRIMARY KEY, cursor INTEGER NOT NULL) STRICT;
CREATE TABLE stock_public_report_cursors (instance_id TEXT PRIMARY KEY, cursor INTEGER NOT NULL) STRICT;
CREATE TABLE stock_history_cursors(scope_id TEXT PRIMARY KEY,cursor INTEGER NOT NULL DEFAULT 0,has_more INTEGER NOT NULL DEFAULT 0,tombstones INTEGER NOT NULL DEFAULT 0,last_error TEXT,updated_at INTEGER NOT NULL, cursor_version INTEGER NOT NULL DEFAULT 1) STRICT;
CREATE TABLE stock_history_aliases(scope_id TEXT NOT NULL,session_id TEXT NOT NULL,bot_id TEXT NOT NULL REFERENCES bots(id),conversation_id TEXT REFERENCES conversations(id),deleted_at INTEGER,PRIMARY KEY(scope_id,session_id)) STRICT;
CREATE TABLE stock_history_messages(scope_id TEXT NOT NULL,external_id TEXT NOT NULL,session_id TEXT NOT NULL,message_id TEXT REFERENCES agent_messages(id),source_hash TEXT NOT NULL,source_cursor INTEGER NOT NULL,deleted_at INTEGER,PRIMARY KEY(scope_id,external_id)) STRICT;
CREATE TABLE stock_history_compactions(conversation_id TEXT PRIMARY KEY REFERENCES conversations(id),entry_id TEXT NOT NULL,summary TEXT NOT NULL,covered_count INTEGER NOT NULL,source_hash TEXT NOT NULL,created_at INTEGER NOT NULL) STRICT;
CREATE TABLE pending_attachment_deletions(object_key TEXT PRIMARY KEY, created_at INTEGER NOT NULL, attempts INTEGER NOT NULL DEFAULT 0, next_retry_at INTEGER NOT NULL DEFAULT 0) STRICT;
CREATE TABLE pending_attachment_uploads(attachment_id TEXT NOT NULL, object_key TEXT NOT NULL, created_at INTEGER NOT NULL, PRIMARY KEY(attachment_id, object_key)) STRICT;
CREATE TABLE personal_feishu_messages(message_id TEXT NOT NULL, app_id TEXT NOT NULL, chat_id TEXT NOT NULL,chat_type TEXT NOT NULL,sender_open_id TEXT NOT NULL,task_id TEXT,created_at INTEGER NOT NULL, conversation_id TEXT, root_id TEXT, parent_id TEXT, thread_id TEXT, payload TEXT, state TEXT NOT NULL DEFAULT 'pending', attempts INTEGER NOT NULL DEFAULT 0, next_at INTEGER NOT NULL DEFAULT 0, error TEXT, inline INTEGER NOT NULL DEFAULT 0, trigger_reason TEXT, PRIMARY KEY(app_id,chat_id,message_id)) STRICT;
CREATE TABLE feishu_topic_aliases(app_id TEXT NOT NULL,chat_id TEXT NOT NULL,alias TEXT NOT NULL, conversation_id TEXT NOT NULL,root_id TEXT NOT NULL,job_id TEXT,PRIMARY KEY(app_id,chat_id,alias)) STRICT;
CREATE TABLE feishu_destinations(app_id TEXT NOT NULL,chat_id TEXT NOT NULL,chat_type TEXT NOT NULL, actor_open_id TEXT NOT NULL,version INTEGER NOT NULL DEFAULT 1,enabled INTEGER NOT NULL DEFAULT 1, PRIMARY KEY(app_id,chat_id)) STRICT;
CREATE TABLE feishu_subscription_receipts(call_id TEXT PRIMARY KEY,request_hash TEXT NOT NULL,result_json TEXT NOT NULL) STRICT;
CREATE TABLE feishu_subscriptions(id TEXT PRIMARY KEY,app_id TEXT NOT NULL,chat_id TEXT NOT NULL, instance_id TEXT NOT NULL,kinds_json TEXT NOT NULL,scenarios_json TEXT NOT NULL,audience TEXT NOT NULL, enabled INTEGER NOT NULL,version INTEGER NOT NULL,updated_at INTEGER NOT NULL, UNIQUE(app_id,chat_id,instance_id)) STRICT;
CREATE TABLE feishu_delivery_parts(id TEXT PRIMARY KEY,source_key TEXT NOT NULL,app_id TEXT NOT NULL,chat_id TEXT NOT NULL, conversation_id TEXT NOT NULL,root_id TEXT,job_id TEXT,content TEXT NOT NULL,part INTEGER NOT NULL, operation TEXT NOT NULL DEFAULT 'send',target_id TEXT,message_id TEXT,uuid TEXT NOT NULL, state TEXT NOT NULL DEFAULT 'pending',attempts INTEGER NOT NULL DEFAULT 0,next_at INTEGER NOT NULL DEFAULT 0, subscription_id TEXT,subscription_version INTEGER,content_kind TEXT,audience TEXT NOT NULL DEFAULT 'private', actor_open_id TEXT,created_at INTEGER NOT NULL, scenario TEXT NOT NULL DEFAULT 'proactive', first_post_at INTEGER, post_tracking_version INTEGER NOT NULL DEFAULT 0, error TEXT, inline INTEGER NOT NULL DEFAULT 0, msg_type TEXT NOT NULL DEFAULT 'interactive',UNIQUE(source_key,app_id,chat_id,part)) STRICT;
CREATE TABLE feishu_delivery_reconciliations( id TEXT PRIMARY KEY,part_id TEXT NOT NULL,action TEXT NOT NULL,actor TEXT NOT NULL, evidence TEXT NOT NULL,message_id TEXT,previous_uuid TEXT NOT NULL,first_post_at INTEGER, recorded_at INTEGER NOT NULL) STRICT;
CREATE TABLE feishu_reply_cursors(bot_id TEXT PRIMARY KEY,seq INTEGER NOT NULL) STRICT;
CREATE TABLE feishu_reply_waiting(message_id TEXT PRIMARY KEY,created_at INTEGER NOT NULL) STRICT;
CREATE TABLE feishu_group_settings(app_id TEXT NOT NULL,chat_id TEXT NOT NULL, name TEXT,kind TEXT NOT NULL DEFAULT 'group' CHECK(kind IN ('group','topic')),members INTEGER, trigger TEXT NOT NULL DEFAULT 'topic' CHECK(trigger IN ('always','topic','ambient','never','jev')), session TEXT NOT NULL DEFAULT 'new-topic' CHECK(session IN ('chat-topic','chat','new-topic')), context TEXT NOT NULL DEFAULT '',conversation_id TEXT,in_group INTEGER NOT NULL DEFAULT 1, version INTEGER NOT NULL DEFAULT 1,refreshed_at INTEGER,updated_at INTEGER NOT NULL, avatar_url TEXT, reply_in_thread INTEGER NOT NULL DEFAULT 0, jev_config_json TEXT NOT NULL DEFAULT '{}', PRIMARY KEY(app_id,chat_id)) STRICT;
CREATE TABLE feishu_jev_settings( id INTEGER PRIMARY KEY CHECK(id = 1), config_json TEXT NOT NULL DEFAULT '{}', version INTEGER NOT NULL DEFAULT 1, updated_at INTEGER NOT NULL ) STRICT;
CREATE TABLE feishu_users( app_id TEXT NOT NULL, open_id TEXT NOT NULL, name TEXT NOT NULL, updated_at INTEGER NOT NULL, PRIMARY KEY(app_id, open_id) ) STRICT;
CREATE TABLE feishu_chat_history( app_id TEXT NOT NULL, chat_id TEXT NOT NULL, message_id TEXT NOT NULL, sender_open_id TEXT NOT NULL, sender_name TEXT NOT NULL DEFAULT '', is_bot INTEGER NOT NULL DEFAULT 0, msg_type TEXT NOT NULL DEFAULT 'text', text_content TEXT NOT NULL DEFAULT '', parent_id TEXT, root_id TEXT, thread_id TEXT, mentions_json TEXT NOT NULL DEFAULT '[]', image_key TEXT, file_key TEXT, created_at INTEGER NOT NULL, PRIMARY KEY(app_id, chat_id, message_id) ) STRICT;
CREATE TABLE feishu_task_actions( id TEXT PRIMARY KEY, task_id TEXT NOT NULL, app_id TEXT NOT NULL, chat_id TEXT NOT NULL, action TEXT NOT NULL, message_id TEXT, detail_json TEXT NOT NULL DEFAULT '{}', created_at INTEGER NOT NULL ) STRICT;
CREATE TABLE feishu_stickers( id TEXT PRIMARY KEY, name TEXT NOT NULL, tags_json TEXT NOT NULL DEFAULT '[]', usage_hint TEXT NOT NULL DEFAULT '', source_kind TEXT NOT NULL DEFAULT 'local_image' CHECK(source_kind IN ('feishu_sticker','local_image')), local_path TEXT, mime TEXT NOT NULL DEFAULT 'image/png', content_hash TEXT, use_count INTEGER NOT NULL DEFAULT 0, last_used_at INTEGER, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL ) STRICT;
CREATE TABLE feishu_sticker_keys( sticker_id TEXT NOT NULL REFERENCES feishu_stickers(id) ON DELETE CASCADE, app_id TEXT NOT NULL, sticker_file_key TEXT, image_key TEXT, updated_at INTEGER NOT NULL, PRIMARY KEY(sticker_id, app_id) ) STRICT;
CREATE TABLE feishu_jev_decisions( id TEXT PRIMARY KEY, app_id TEXT NOT NULL, chat_id TEXT NOT NULL, message_id TEXT NOT NULL, sender_name TEXT NOT NULL DEFAULT '', preview TEXT NOT NULL DEFAULT '', outcome TEXT NOT NULL, reason TEXT NOT NULL, named REAL, followup REAL, banter REAL, error TEXT, created_at INTEGER NOT NULL , interaction_json TEXT) STRICT;
CREATE TABLE deleted_subjects(issuer TEXT NOT NULL, subject TEXT NOT NULL, deleted_at INTEGER NOT NULL, PRIMARY KEY(issuer, subject)) STRICT;
CREATE TABLE feishu_account_bindings(app_id TEXT NOT NULL,tenant_key TEXT NOT NULL,open_id TEXT NOT NULL,issuer TEXT NOT NULL,subject TEXT NOT NULL,enabled INTEGER NOT NULL DEFAULT 1,version INTEGER NOT NULL DEFAULT 1,PRIMARY KEY(app_id,tenant_key,open_id),UNIQUE(app_id,tenant_key,issuer,subject)) STRICT;
CREATE TABLE feishu_account_codes(code_hash TEXT PRIMARY KEY,app_id TEXT NOT NULL,issuer TEXT NOT NULL,subject TEXT NOT NULL,expires_at INTEGER NOT NULL,consumed_at INTEGER) STRICT;
CREATE TABLE feishu_group_claims(app_id TEXT NOT NULL,tenant_key TEXT NOT NULL,chat_id TEXT NOT NULL,issuer TEXT NOT NULL,subject TEXT NOT NULL,actor_open_id TEXT NOT NULL,enabled INTEGER NOT NULL DEFAULT 1,PRIMARY KEY(app_id,tenant_key,chat_id)) STRICT;
CREATE TABLE feishu_group_members(app_id TEXT NOT NULL,tenant_key TEXT NOT NULL,chat_id TEXT NOT NULL,open_id TEXT NOT NULL,seen_at INTEGER NOT NULL,PRIMARY KEY(app_id,tenant_key,chat_id,open_id)) STRICT;
CREATE TABLE feishu_router_inbox(app_id TEXT NOT NULL,tenant_key TEXT NOT NULL,message_id TEXT NOT NULL,chat_id TEXT NOT NULL,payload TEXT NOT NULL,state TEXT NOT NULL DEFAULT 'pending',target_issuer TEXT,target_subject TEXT,binding_version INTEGER,actor_open_id TEXT,PRIMARY KEY(app_id,tenant_key,chat_id,message_id)) STRICT;
CREATE UNIQUE INDEX runtime_one_active ON runtime_sessions(conversation_id) WHERE status = 'active';
CREATE UNIQUE INDEX tasks_one_open ON tasks(conversation_id) WHERE ended_at IS NULL;
CREATE UNIQUE INDEX runs_one_active ON task_runs(conversation_id) WHERE ended_at IS NULL;
CREATE UNIQUE INDEX credentials_one_current ON device_credentials(device_id) WHERE status = 'active';
CREATE UNIQUE INDEX approvals_one_live ON approvals(tool_call_id) WHERE status IN ('pending','approved');
CREATE UNIQUE INDEX tasks_agent_identity ON tasks(id,bot_id);
CREATE UNIQUE INDEX agent_job_reports_task ON agent_job_reports(task_id);
CREATE UNIQUE INDEX bot_lifecycle_replacement ON bot_lifecycle_operations(replacement_id);
CREATE UNIQUE INDEX personal_connector_account ON personal_connectors(workspace_id,owner_user_id,provider,account) WHERE provider!='mcp';
CREATE UNIQUE INDEX cli_team_runs_one_live ON cli_team_runs(lead_key) WHERE status IN ('active','paused');
CREATE UNIQUE INDEX cli_agent_spans_open ON cli_agent_spans(session_key) WHERE ended_at IS NULL;
CREATE UNIQUE INDEX android_session ON devices(session_id) WHERE platform='android' AND status='bound';
CREATE UNIQUE INDEX devices_machine ON devices(workspace_id, owner_user_id, machine_id) WHERE machine_id IS NOT NULL;
CREATE UNIQUE INDEX kb_books_active_slug ON kb_books(workspace_id, owner_user_id, slug) WHERE status = 'active';
CREATE UNIQUE INDEX bot_cli_dispatches_active ON bot_cli_dispatches(session_key) WHERE status IN ('running','reviewing');
CREATE UNIQUE INDEX device_calls_one_inflight ON device_calls(device_id) WHERE status IN ('delivered','running');
CREATE UNIQUE INDEX external_bots_device ON external_bots(linked_device_id) WHERE linked_device_id IS NOT NULL;
CREATE UNIQUE INDEX external_bots_signal_key ON external_bots(signal_key_hash) WHERE signal_key_hash IS NOT NULL;
CREATE UNIQUE INDEX maintenance_one_active ON maintenance_runs(conversation_id) WHERE ended_at IS NULL;
INSERT INTO schema_migrations VALUES(143,'fixture',0);
