CREATE TABLE app.personal_connectors(
 wid uuid REFERENCES control.workspace,id text,workspace_id text NOT NULL DEFAULT 'personal' CHECK(workspace_id='personal'),
 owner_user_id text NOT NULL DEFAULT 'local-owner' CHECK(owner_user_id='local-owner'),name text NOT NULL,url text NOT NULL,
 transport text NOT NULL CHECK(transport IN ('http','sse')),provider text NOT NULL DEFAULT 'mcp' CHECK(provider IN ('mcp','gmail','github')),
 account text,kind text NOT NULL DEFAULT 'mcp',enabled bigint NOT NULL DEFAULT 1,version bigint NOT NULL DEFAULT 1,
 credential text,tools_json text NOT NULL DEFAULT '[]',checked_at bigint,error text,created_at bigint NOT NULL,PRIMARY KEY(wid,id)
);
CREATE UNIQUE INDEX personal_connector_account ON app.personal_connectors(wid,provider,lower(account)) WHERE provider<>'mcp';
CREATE TABLE app.personal_connector_monitors(
 wid uuid REFERENCES control.workspace,id text,workspace_id text NOT NULL DEFAULT 'personal' CHECK(workspace_id='personal'),
 owner_user_id text NOT NULL DEFAULT 'local-owner' CHECK(owner_user_id='local-owner'),connector_id text NOT NULL,bot_id text NOT NULL,
 name text NOT NULL,repos_json text NOT NULL DEFAULT '[]',ci_mode text NOT NULL DEFAULT 'mine' CHECK(ci_mode IN ('default_branch','mine','all','off')),
 muted_repos_json text NOT NULL DEFAULT '[]',ignore_branches_json text NOT NULL DEFAULT '[]',
 delivery text NOT NULL DEFAULT 'notify' CHECK(delivery IN ('notify','task')),enabled bigint NOT NULL DEFAULT 1,interval_seconds bigint NOT NULL DEFAULT 300,
 secret_enc text,last_run_at bigint,last_error text,state_json text NOT NULL DEFAULT '{}',version bigint NOT NULL DEFAULT 1,created_at bigint NOT NULL,
 legacy_seq bigint NOT NULL, PRIMARY KEY(wid,id),UNIQUE(wid,legacy_seq), FOREIGN KEY(wid,connector_id) REFERENCES app.personal_connectors ON DELETE CASCADE
);
CREATE INDEX connector_due ON app.personal_connector_monitors(wid,last_run_at) WHERE enabled=1;
CREATE TABLE app.personal_connector_deliveries(
 wid uuid REFERENCES control.workspace,monitor_id text,fingerprint text,kind text NOT NULL,summary text NOT NULL,
 delivered_at bigint NOT NULL,task_id text,legacy_seq bigint NOT NULL,PRIMARY KEY(wid,monitor_id,fingerprint),UNIQUE(wid,legacy_seq),
 FOREIGN KEY(wid,monitor_id) REFERENCES app.personal_connector_monitors ON DELETE CASCADE
);
CREATE INDEX connector_delivery_age ON app.personal_connector_deliveries(wid,delivered_at);
CREATE INDEX connector_delivery_history ON app.personal_connector_deliveries(wid,monitor_id,delivered_at DESC,legacy_seq DESC);
-- One-time states are bound to both the initiating session and the exact target version.
CREATE TABLE app.connector_oauth(
 wid uuid REFERENCES control.workspace,id text,session_id text NOT NULL,session_version bigint NOT NULL,
 provider text NOT NULL,state_hash text,verifier text,redirect text NOT NULL,target text,target_version bigint,
 expires_at bigint NOT NULL,status text NOT NULL,connector_id text,error text,device text,poll_after bigint,interval_ms bigint,
 PRIMARY KEY(wid,id),UNIQUE(wid,state_hash)
);
CREATE INDEX connector_oauth_expiry ON app.connector_oauth(wid,expires_at);
CREATE INDEX connector_oauth_active ON app.connector_oauth(wid,poll_after) WHERE status IN ('pending','exchanging');
CREATE TABLE app.connector_work(
 wid uuid REFERENCES control.workspace,id text,operation text NOT NULL,provider text NOT NULL,target text NOT NULL,version bigint,
 stamp text,request_hash text NOT NULL,revoke_account text,monitor_id text,session_id text,session_version bigint,material text,created_at bigint NOT NULL,result jsonb,
 PRIMARY KEY(wid,id)
);
CREATE UNIQUE INDEX connector_single_flight ON app.connector_work(wid,target,version,operation,stamp)
 WHERE operation IN ('refresh','scan') AND result IS NULL;
CREATE INDEX connector_pending ON app.connector_work(wid,created_at) WHERE result IS NULL;
CREATE INDEX connector_finished ON app.connector_work(wid,created_at)
 WHERE result IS NOT NULL AND (result->>'unknown') IS DISTINCT FROM 'true';
CREATE INDEX connector_unknown ON app.connector_work(wid,target,operation) WHERE result->>'unknown'='true';
CREATE INDEX connector_abandoned ON app.outbox(wid,payload_ref) WHERE kind='connectors.work' AND state='unknown';
CREATE TABLE app.connector_matches(
 wid uuid REFERENCES control.workspace,monitor_id text,identity text,fingerprint text,via_hook boolean NOT NULL,
 seen_at bigint NOT NULL,paired boolean NOT NULL DEFAULT false,
 PRIMARY KEY(wid,monitor_id,identity,fingerprint),
 FOREIGN KEY(wid,monitor_id) REFERENCES app.personal_connector_monitors ON DELETE CASCADE
);
CREATE INDEX connector_match_age ON app.connector_matches(wid,seen_at);
CREATE INDEX connector_match_clear ON app.connector_matches(wid,monitor_id,fingerprint);
DO $$ DECLARE t regclass; BEGIN
  FOREACH t IN ARRAY ARRAY['app.personal_connectors','app.personal_connector_monitors','app.personal_connector_deliveries','app.connector_oauth','app.connector_work','app.connector_matches']::regclass[] LOOP
    PERFORM control.protect(t);
    PERFORM control.guard(t);
  END LOOP;
  FOREACH t IN ARRAY ARRAY['app.personal_connectors','app.personal_connector_monitors','app.personal_connector_deliveries']::regclass[] LOOP
    EXECUTE format('CREATE TRIGGER connector_state AFTER INSERT OR UPDATE OR DELETE ON %s FOR EACH ROW EXECUTE FUNCTION app.state_event()',t);
  END LOOP;
END $$;
SELECT control.attach_legacy_seq('app.personal_connector_monitors','legacy_seq');
SELECT control.attach_legacy_seq('app.personal_connector_deliveries','legacy_seq');
-- SQLite retains monitor targets after assistant retirement and historical task labels after cleanup.
-- No outbound cross-domain FK in the old schema. D18-D21 attach their connector_id FKs to personal_connectors(wid,id).
