-- D24. Device ids come from authenticated DCP links, never from reply payloads.
CREATE TABLE app.cli_agent_accounts (
 wid uuid NOT NULL REFERENCES control.workspace,
 device_id text NOT NULL, account_id text NOT NULL, engine text NOT NULL, name text NOT NULL,
 built_in boolean NOT NULL, is_default boolean NOT NULL, shared_home boolean NOT NULL,
 continuation_key text NOT NULL, dir_label text NOT NULL DEFAULT '',
 status text NOT NULL CHECK(status IN ('ok','unauth','missing','conflict','unknown')),
 status_detail text, quota_json text, api_json text, team boolean NOT NULL DEFAULT false,
 updated_at bigint NOT NULL, PRIMARY KEY(wid,device_id,account_id)
);
CREATE INDEX cli_accounts_device ON app.cli_agent_accounts
 (wid,device_id,engine,is_default DESC,built_in DESC,lower(name),account_id);

CREATE TABLE app.cli_worktree_aliases (
 wid uuid NOT NULL REFERENCES control.workspace, id text NOT NULL,
 device_id text NOT NULL, repo_root text NOT NULL, repo_root_key text NOT NULL,
 path text NOT NULL, path_key text NOT NULL, name text NOT NULL, last_used_at bigint,
 created_at bigint NOT NULL, updated_at bigint NOT NULL,
 PRIMARY KEY(wid,id), UNIQUE(wid,device_id,path_key)
);
CREATE INDEX cli_alias_repo ON app.cli_worktree_aliases
 (wid,device_id,repo_root_key,coalesce(last_used_at,created_at) DESC,updated_at DESC,id DESC);
CREATE INDEX cli_alias_device ON app.cli_worktree_aliases
 (wid,device_id,coalesce(last_used_at,created_at) DESC,updated_at DESC,id DESC);
CREATE INDEX cli_alias_all ON app.cli_worktree_aliases
 (wid,coalesce(last_used_at,created_at) DESC,updated_at DESC,id DESC);

-- One-shot ids remain tombstoned. The short-lived browser challenge lives in memory.
CREATE TABLE app.cli_environment_flows (
 wid uuid NOT NULL REFERENCES control.workspace, device_id text NOT NULL, flow_id text NOT NULL,
 actor text NOT NULL, account_id text NOT NULL, method text NOT NULL, socket uuid NOT NULL,
 expires_at bigint NOT NULL, submitted boolean NOT NULL DEFAULT false, closed boolean NOT NULL DEFAULT false,
 terminal boolean NOT NULL DEFAULT false, updated_at bigint NOT NULL DEFAULT 0,
 phase text NOT NULL DEFAULT 'starting',
 PRIMARY KEY(wid,device_id,flow_id)
);
CREATE INDEX cli_flow_live ON app.cli_environment_flows(wid,device_id,account_id) WHERE NOT closed AND NOT terminal;

-- Dispatch journal. Never persist cli.op.args or reply text. A sending row can
-- only be settled by a matching receipt; recovery never invokes the executor.
CREATE TABLE app.cli_environment_ops (
 wid uuid NOT NULL REFERENCES control.workspace, op_id uuid NOT NULL, device_id text NOT NULL,
 socket uuid NOT NULL, actor text NOT NULL, op text NOT NULL, engine text, flow_id text,
 state text NOT NULL CHECK(state IN ('sending','unknown','failed','succeeded')),
 created_at bigint NOT NULL, due_at bigint NOT NULL, finished_at bigint, error_code text,
 PRIMARY KEY(wid,op_id)
);
CREATE UNIQUE INDEX cli_install_active ON app.cli_environment_ops(wid,device_id,engine)
 WHERE op IN ('harness_install','harness_upgrade') AND state IN ('sending','unknown');
CREATE INDEX cli_environment_due ON app.cli_environment_ops(wid,due_at,op_id) WHERE state IN ('sending','unknown');
CREATE INDEX cli_environment_resume ON app.cli_environment_ops(wid,device_id,op_id)
 WHERE state IN ('sending','unknown');
CREATE INDEX cli_environment_prune ON app.cli_environment_ops(wid,finished_at,op_id)
 WHERE state IN ('succeeded','failed');

DO $$
DECLARE t regclass;
BEGIN
 FOREACH t IN ARRAY ARRAY['app.cli_agent_accounts','app.cli_worktree_aliases',
   'app.cli_environment_flows','app.cli_environment_ops']::regclass[] LOOP
   PERFORM control.protect(t);
   PERFORM control.guard(t);
   EXECUTE format('CREATE TRIGGER cli_environment_state AFTER INSERT OR UPDATE OR DELETE ON %s FOR EACH ROW EXECUTE FUNCTION app.state_event()',t);
 END LOOP;
END $$;
-- No device FK: aliases and reconciliation evidence outlive device removal.
