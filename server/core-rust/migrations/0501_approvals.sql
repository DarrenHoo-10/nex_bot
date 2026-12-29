CREATE TABLE app.agent_approval_settings (
  wid uuid REFERENCES control.workspace, bot_id text NOT NULL, mode text NOT NULL CHECK(mode IN ('standard','full')),
  version bigint NOT NULL DEFAULT 1, PRIMARY KEY(wid,bot_id)
);
CREATE TABLE app.agent_approval_rules (
  wid uuid REFERENCES control.workspace, id text NOT NULL, bot_id text NOT NULL, action text NOT NULL,
  target_id text NOT NULL, operation text NOT NULL, policy_version bigint NOT NULL, resource_version bigint NOT NULL,
  created_at bigint NOT NULL, PRIMARY KEY(wid,id), UNIQUE(wid,bot_id,action,target_id,operation)
);
CREATE TABLE app.approvals (
  wid uuid REFERENCES control.workspace, id text NOT NULL, tool_call_id text NOT NULL,
  workspace_id text NOT NULL CHECK(workspace_id='personal'), owner_user_id text NOT NULL CHECK(owner_user_id='local-owner'),
  argument_hash text NOT NULL CHECK(length(argument_hash)=64), bot_policy_version bigint NOT NULL CHECK(bot_policy_version>0),
  device_grant_id text, grant_version bigint CHECK(grant_version>0), local_policy_version bigint CHECK(local_policy_version>0),
  status text NOT NULL CHECK(status IN ('pending','approved','rejected','expired','cancelled','consumed')),
  decided_by_session_id text, decided_at bigint, consumed_at bigint, effect_key text DEFAULT '', created_at bigint NOT NULL,
  expires_at bigint NOT NULL CHECK(expires_at>created_at), version bigint NOT NULL DEFAULT 1 CHECK(version>0),
  legacy_seq bigint NOT NULL, UNIQUE(wid,legacy_seq),
  PRIMARY KEY(wid,id),
  CHECK(num_nonnulls(device_grant_id,grant_version,local_policy_version) IN (0,3)),
  CHECK(status NOT IN ('approved','rejected','consumed') OR (decided_by_session_id IS NOT NULL AND decided_at IS NOT NULL)),
  CHECK((status='consumed')=(consumed_at IS NOT NULL))
);
CREATE UNIQUE INDEX approvals_one_live ON app.approvals(wid,tool_call_id) WHERE status IN ('pending','approved');
CREATE INDEX approvals_expiry ON app.approvals(wid,expires_at) WHERE status IN ('pending','approved');
CREATE FUNCTION app.approval_transition() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF (NEW.wid,NEW.id,NEW.tool_call_id,NEW.argument_hash,NEW.bot_policy_version,NEW.device_grant_id,
      NEW.grant_version,NEW.local_policy_version,NEW.created_at,NEW.expires_at)
      IS DISTINCT FROM (OLD.wid,OLD.id,OLD.tool_call_id,OLD.argument_hash,OLD.bot_policy_version,OLD.device_grant_id,
      OLD.grant_version,OLD.local_policy_version,OLD.created_at,OLD.expires_at)
      OR NOT ((OLD.status='pending' AND NEW.status IN ('approved','rejected','expired','cancelled'))
        OR (OLD.status='approved' AND NEW.status IN ('consumed','cancelled','expired'))) THEN
    RAISE EXCEPTION 'invalid approval transition' USING ERRCODE='42501';
  END IF;
  RETURN NEW;
END $$;
REVOKE EXECUTE ON FUNCTION app.approval_transition FROM PUBLIC;
CREATE TRIGGER approval_transition BEFORE UPDATE ON app.approvals FOR EACH ROW EXECUTE FUNCTION app.approval_transition();

CREATE TABLE app.auto_approval_settings (
  wid uuid PRIMARY KEY REFERENCES control.workspace, enabled boolean NOT NULL, connection_id text,
  model text, version bigint NOT NULL
);
-- The legacy empty script sentinel is not ciphertext. Absence means the built-in script.
CREATE TABLE app.auto_approval_scripts (
  wid uuid PRIMARY KEY REFERENCES app.auto_approval_settings, script text NOT NULL CHECK(script<>'')
);
CREATE TABLE app.auto_approval_log (
  wid uuid REFERENCES control.workspace, id bigint NOT NULL, source text NOT NULL, request_id text NOT NULL,
  created_at bigint NOT NULL, body text NOT NULL, PRIMARY KEY(wid,id), UNIQUE(wid,source,request_id)
);
CREATE TABLE app.auto_approval_usage (
  wid uuid REFERENCES control.workspace, id text NOT NULL, purpose text NOT NULL, model text NOT NULL, status text NOT NULL,
  reserved_tokens bigint NOT NULL, input_tokens bigint, output_tokens bigint, cache_read bigint, cache_write bigint,
  created_at bigint NOT NULL, finished_at bigint, PRIMARY KEY(wid,id)
);
CREATE TABLE app.approval_reviews (
  wid uuid REFERENCES control.workspace, id text NOT NULL, source text NOT NULL, request_id text NOT NULL,
  digest bytea NOT NULL, settings_version bigint NOT NULL, created_at bigint NOT NULL, deadline bigint NOT NULL,
  PRIMARY KEY(wid,id), UNIQUE(wid,source,request_id)
);
DO $$
DECLARE t regclass;
BEGIN
  FOREACH t IN ARRAY ARRAY['app.agent_approval_settings','app.agent_approval_rules','app.approvals',
      'app.auto_approval_settings','app.auto_approval_scripts','app.auto_approval_log','app.auto_approval_usage','app.approval_reviews']::regclass[]
  LOOP
    PERFORM control.protect(t);
    PERFORM control.guard(t);
    EXECUTE format('CREATE TRIGGER approval_state AFTER INSERT OR UPDATE OR DELETE ON %s FOR EACH ROW EXECUTE FUNCTION app.state_event()',t);
  END LOOP;
END $$;
-- Cross-domain FKs pending integration, all scoped by wid:
-- agent_approval_settings.bot_id, agent_approval_rules.bot_id -> bots.id
-- approvals.(tool_call_id,workspace_id,owner_user_id,argument_hash) -> tool_calls.(id,workspace_id,owner_user_id,argument_hash)
-- approvals.(device_grant_id,workspace_id,owner_user_id) -> device_grants.(id,workspace_id,owner_user_id)
-- decided_by_session_id belongs to G. Revalidate via identity, no cross-authority FK.
