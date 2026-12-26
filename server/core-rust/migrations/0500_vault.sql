-- D16. Keep the two authorities physically separate, even for the original workspace.
CREATE TABLE control.secrets (
  wid uuid REFERENCES control.workspace, id text NOT NULL, ciphertext text NOT NULL,
  PRIMARY KEY(wid,id), CHECK(id LIKE 'identity-login:%' OR id LIKE 'identity-session:%')
);
SELECT control.protect_shared('control.secrets');
SELECT control.guard('control.secrets');
CREATE CONSTRAINT TRIGGER edge_changed AFTER INSERT OR UPDATE OR DELETE ON control.secrets
  DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION control.edge_changed();

-- Invoke as migration owner after control.provision until the shared grant list includes this table.
CREATE FUNCTION control.provision_vault_roles() RETURNS void LANGUAGE plpgsql AS $$
DECLARE r record;
BEGIN
  FOR r IN SELECT p.login,p.purpose FROM control.principal p JOIN pg_roles g
    ON g.oid=p.role_oid AND g.rolname=p.login WHERE p.purpose IN ('edge','import')
  LOOP
    EXECUTE format('GRANT %s ON control.secrets TO %I',
      CASE WHEN r.purpose='edge' THEN 'SELECT,INSERT,UPDATE,DELETE' ELSE 'SELECT,INSERT' END,r.login);
  END LOOP;
END $$;
REVOKE EXECUTE ON FUNCTION control.provision_vault_roles FROM PUBLIC;
SELECT control.provision_vault_roles();

CREATE TABLE app.secrets (
  wid uuid REFERENCES control.workspace, id text NOT NULL, ciphertext text NOT NULL,
  PRIMARY KEY(wid,id), CHECK(id NOT LIKE 'identity-%')
);
CREATE TABLE app.vault_items (
  wid uuid REFERENCES control.workspace, id text NOT NULL, workspace_id text NOT NULL CHECK(workspace_id='personal'),
  owner_user_id text NOT NULL CHECK(owner_user_id='local-owner'), scene text NOT NULL,
  form_json jsonb NOT NULL, secret_ref text NOT NULL CHECK(secret_ref='vault:'||id), created_by text NOT NULL,
  version bigint NOT NULL DEFAULT 1 CHECK(version BETWEEN 1 AND 9007199254740991),
  created_at bigint NOT NULL, updated_at bigint NOT NULL, last_used_at bigint, deleted_at bigint,
  PRIMARY KEY(wid,id), FOREIGN KEY(wid,secret_ref) REFERENCES app.secrets(wid,id)
);
CREATE INDEX vault_items_live ON app.vault_items(wid,deleted_at,updated_at);
CREATE TABLE app.vault_requests (
  wid uuid REFERENCES control.workspace, id text NOT NULL, kind text NOT NULL CHECK(kind IN ('fill','reveal')),
  item_id text, scene text, form_json jsonb, requester text NOT NULL, conversation_id text, message_id text,
  cli_request_id text, tool_call_id text, status text NOT NULL CHECK(status IN ('pending','provided','dismissed','superseded','expired','revealed')),
  decided_by_session_id text, decided_device text, created_at bigint NOT NULL, expires_at bigint NOT NULL,
  decided_at bigint, expected_version bigint, CHECK(kind='fill' OR item_id IS NOT NULL),
  PRIMARY KEY(wid,id), FOREIGN KEY(wid,item_id) REFERENCES app.vault_items(wid,id)
);
CREATE INDEX vault_pending ON app.vault_requests(wid,expires_at) WHERE status='pending';
CREATE INDEX vault_request_message ON app.vault_requests(wid,message_id,created_at DESC);
CREATE INDEX vault_request_cli ON app.vault_requests(wid,cli_request_id,created_at DESC);
CREATE INDEX vault_request_item ON app.vault_requests(wid,item_id);
CREATE TABLE app.vault_events (
  wid uuid REFERENCES control.workspace, id text NOT NULL, item_id text NOT NULL, actor text NOT NULL,
  action text NOT NULL CHECK(action IN ('create','update','rename','reveal','use','delete','restore','purge')),
  tool_call_id text, sink text, channel text, created_at bigint NOT NULL, legacy_seq bigint NOT NULL,
  UNIQUE(wid,legacy_seq),
  PRIMARY KEY(wid,id)
);
CREATE INDEX vault_events_item ON app.vault_events(wid,item_id,created_at DESC,legacy_seq DESC);
CREATE INDEX vault_reveals ON app.vault_events(wid,created_at) WHERE action='reveal';
CREATE TABLE app.vault_wakeups (
  wid uuid REFERENCES control.workspace, request_id text NOT NULL, target_kind text NOT NULL CHECK(target_kind IN ('bot','cli')),
  target_id text NOT NULL, conversation_id text, content text NOT NULL, session_id text NOT NULL, source_key text NOT NULL,
  status text NOT NULL DEFAULT 'pending' CHECK(status IN ('pending','delivered','dead')), attempts bigint NOT NULL DEFAULT 0,
  next_at bigint NOT NULL, created_at bigint NOT NULL, delivered_at bigint, PRIMARY KEY(wid,request_id), UNIQUE(wid,source_key)
);
CREATE INDEX vault_due ON app.vault_wakeups(wid,next_at,created_at,request_id) WHERE status='pending';
DO $$
DECLARE t regclass;
BEGIN
  FOREACH t IN ARRAY ARRAY['app.secrets','app.vault_items','app.vault_requests','app.vault_events','app.vault_wakeups']::regclass[]
  LOOP
    PERFORM control.protect(t);
    PERFORM control.guard(t);
    EXECUTE format('CREATE TRIGGER vault_state AFTER INSERT OR UPDATE OR DELETE ON %s
      FOR EACH ROW EXECUTE FUNCTION app.state_event()',t);
  END LOOP;
END $$;
CREATE TRIGGER vault_card_privacy AFTER UPDATE OF status ON app.vault_requests FOR EACH ROW
  WHEN (OLD.status='pending' AND NEW.status<>'pending' AND (OLD.message_id IS NOT NULL OR OLD.requester LIKE 'bot:%'))
  EXECUTE FUNCTION app.privacy_event();
-- Pending cross-domain FKs (wid + column): vault_requests.message_id -> agent_messages.id,
-- vault_requests.tool_call_id -> tool_calls.id. Events intentionally survive item purge.
