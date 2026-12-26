CREATE TABLE app.personal_connectors (
  wid uuid REFERENCES control.workspace,
  id text NOT NULL,
  workspace_id text NOT NULL DEFAULT 'personal',
  owner_user_id text NOT NULL DEFAULT 'local-owner',
  name text NOT NULL,
  url text NOT NULL,
  transport text NOT NULL DEFAULT 'http',
  provider text NOT NULL DEFAULT 'mcp',
  account text,
  kind text NOT NULL DEFAULT 'mcp',
  enabled boolean NOT NULL DEFAULT true,
  version bigint NOT NULL DEFAULT 1,
  credential text,
  tools_json jsonb NOT NULL DEFAULT '[]',
  checked_at bigint,
  error text,
  created_at bigint NOT NULL,
  PRIMARY KEY(wid,id),
  CHECK(provider IN ('mcp','github','gmail')), CHECK(transport IN ('http','sse'))
);
CREATE TABLE app.personal_connector_monitors (
  wid uuid REFERENCES control.workspace,
  id text NOT NULL,
  workspace_id text NOT NULL DEFAULT 'personal',
  owner_user_id text NOT NULL DEFAULT 'local-owner',
  connector_id text NOT NULL,
  bot_id text NOT NULL,
  name text NOT NULL,
  repos_json jsonb NOT NULL,
  ci_mode text NOT NULL,
  muted_repos_json jsonb NOT NULL,
  ignore_branches_json jsonb NOT NULL,
  delivery text NOT NULL,
  enabled boolean NOT NULL DEFAULT true,
  interval_seconds bigint NOT NULL,
  secret_enc text,
  last_run_at bigint,
  last_error text,
  state_json jsonb NOT NULL DEFAULT '{}',
  version bigint NOT NULL DEFAULT 1,
  created_at bigint NOT NULL,
  legacy_seq bigint NOT NULL,
  PRIMARY KEY(wid,id), UNIQUE(wid,legacy_seq),
  FOREIGN KEY(wid,connector_id) REFERENCES app.personal_connectors ON DELETE CASCADE,
  CHECK(ci_mode IN ('default_branch','mine','all','off')), CHECK(delivery IN ('notify','task'))
);
CREATE TABLE app.personal_connector_deliveries (
  wid uuid REFERENCES control.workspace,
  monitor_id text NOT NULL,
  fingerprint text NOT NULL,
  kind text NOT NULL,
  summary text NOT NULL,
  delivered_at bigint NOT NULL,
  task_id text,
  legacy_seq bigint NOT NULL,
  PRIMARY KEY(wid,monitor_id,fingerprint), UNIQUE(wid,legacy_seq),
  FOREIGN KEY(wid,monitor_id) REFERENCES app.personal_connector_monitors ON DELETE CASCADE
);
CREATE TABLE app.connector_attempts (
  wid uuid REFERENCES control.workspace,
  id text NOT NULL,
  digest text NOT NULL,
  session_id text NOT NULL,
  session_version bigint NOT NULL,
  provider text NOT NULL,
  target text,
  target_version bigint,
  verifier text,
  redirect_uri text NOT NULL,
  expires_at bigint NOT NULL,
  status text NOT NULL,
  connector_id text,
  error text,
  device jsonb,
  next_at bigint,
  PRIMARY KEY(wid,id),
  UNIQUE(wid,digest)
);
CREATE TABLE app.connector_effects (
  wid uuid REFERENCES control.workspace,
  id text NOT NULL,
  connector_id text NOT NULL,
  version bigint NOT NULL,
  action text NOT NULL,
  account text,
  state text NOT NULL,
  created_at bigint NOT NULL,
  PRIMARY KEY(wid,id),
  CHECK(state IN ('sending','unknown','sent','failed'))
);
CREATE UNIQUE INDEX connector_account ON app.personal_connectors(wid,workspace_id,owner_user_id,provider,lower(account)) WHERE provider<>'mcp';
CREATE INDEX connector_list ON app.personal_connectors(wid,created_at,id);
CREATE INDEX connector_monitor_due ON app.personal_connector_monitors(wid,(last_run_at+interval_seconds*1000)) WHERE enabled;
CREATE INDEX connector_monitor_parent ON app.personal_connector_monitors(wid,connector_id);
CREATE INDEX connector_history ON app.personal_connector_deliveries(wid,monitor_id,delivered_at DESC,legacy_seq DESC);
CREATE INDEX connector_expiry ON app.personal_connector_deliveries(wid,delivered_at);
CREATE INDEX connector_pending ON app.connector_effects(wid,created_at) WHERE state='sending';
CREATE UNIQUE INDEX connector_refresh ON app.connector_effects(wid,connector_id,version) WHERE action='refresh' AND state='sending';
DO $$ DECLARE t regclass; BEGIN
  FOREACH t IN ARRAY ARRAY['app.personal_connectors','app.personal_connector_monitors','app.personal_connector_deliveries','app.connector_attempts','app.connector_effects']::regclass[] LOOP
    PERFORM control.protect(t);
    PERFORM control.guard(t);
    EXECUTE format('CREATE TRIGGER connectors_state AFTER INSERT OR UPDATE OR DELETE ON %s FOR EACH ROW EXECUTE FUNCTION app.state_event()', t);
  END LOOP;
END $$;
SELECT control.attach_legacy_seq('app.personal_connector_monitors','legacy_seq');
SELECT control.attach_legacy_seq('app.personal_connector_deliveries','legacy_seq');
-- Cross-domain keys: personal_connector_monitors(wid,bot_id) -> app.bots(wid,id).
-- personal_connectors(wid,owner_user_id) -> app.users(wid,id).
