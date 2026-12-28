CREATE TABLE control.shared_feishu_apps (
  wid uuid NOT NULL REFERENCES control.workspace,
  connector_id text NOT NULL,
  app_id text NOT NULL,
  brand text NOT NULL,
  app_secret text NOT NULL,
  owner_open_id text,
  bind_code text,
  bind_expires_at bigint,
  bot_id text NOT NULL,
  bot_open_id text,
  user_token text,
  user_scopes_json text NOT NULL,
  user_token_expires_at bigint,
  connection text NOT NULL,
  error text,
  created_at bigint NOT NULL,
  bot_name text,
  bot_avatar text,
  profile_revision bigint NOT NULL,
  profile_status text,
  PRIMARY KEY(wid,connector_id),
  UNIQUE(wid,app_id),CHECK(brand IN ('feishu','lark')), CHECK(connection IN ('idle','connected','busy','disabled','error'))
);
CREATE TABLE control.feishu_account_bindings (
  wid uuid NOT NULL REFERENCES control.workspace,
  app_id text NOT NULL,
  tenant_key text NOT NULL,
  open_id text NOT NULL,
  issuer text NOT NULL,
  subject text NOT NULL,
  enabled boolean NOT NULL DEFAULT true,
  version bigint NOT NULL DEFAULT 1,
  PRIMARY KEY(wid,app_id,tenant_key,open_id),
  CHECK(version>0)
);
CREATE TABLE control.feishu_account_codes (
  wid uuid NOT NULL REFERENCES control.workspace,
  code_hash text NOT NULL,
  app_id text NOT NULL,
  issuer text NOT NULL,
  subject text NOT NULL,
  expires_at bigint NOT NULL,
  consumed_at bigint,
  PRIMARY KEY(wid,code_hash)
);
CREATE TABLE control.feishu_group_claims (
  wid uuid NOT NULL REFERENCES control.workspace,
  app_id text NOT NULL,
  tenant_key text NOT NULL,
  chat_id text NOT NULL,
  issuer text NOT NULL,
  subject text NOT NULL,
  actor_open_id text NOT NULL,
  enabled boolean NOT NULL DEFAULT true,
  PRIMARY KEY(wid,app_id,tenant_key,chat_id),
  version bigint NOT NULL DEFAULT 1
);
CREATE TABLE control.feishu_group_members (
  wid uuid NOT NULL REFERENCES control.workspace,
  app_id text NOT NULL,
  tenant_key text NOT NULL,
  chat_id text NOT NULL,
  open_id text NOT NULL,
  seen_at bigint NOT NULL,
  PRIMARY KEY(wid,app_id,tenant_key,chat_id,open_id)
);
CREATE TABLE control.feishu_router_inbox (
  wid uuid NOT NULL REFERENCES control.workspace,
  app_id text NOT NULL,
  tenant_key text NOT NULL,
  message_id text NOT NULL,
  chat_id text NOT NULL,
  payload text NOT NULL,
  state text NOT NULL,
  target_issuer text,
  target_subject text,
  binding_version bigint,
  actor_open_id text,
  PRIMARY KEY(wid,app_id,tenant_key,chat_id,message_id),
  target_wid uuid, identity_version bigint, kind text NOT NULL DEFAULT 'message', next_at bigint NOT NULL DEFAULT 0, receipt_id text, digest text, card_response jsonb
);

-- A private actor is not a capability to send to arbitrary chats.
CREATE TABLE control.feishu_private_chats(
 wid uuid NOT NULL REFERENCES control.workspace, app_id text, tenant_key text, chat_id text,
 open_id text NOT NULL, version bigint NOT NULL, PRIMARY KEY(wid,app_id,tenant_key,chat_id));
CREATE TABLE control.feishu_sends(
 wid uuid NOT NULL REFERENCES control.workspace, target_wid uuid, source_key text, app_id text, chat_id text, part bigint,
 payload jsonb NOT NULL, digest text NOT NULL, provider_uuid text NOT NULL, attempt uuid NOT NULL,
 epoch bigint NOT NULL, started_at bigint NOT NULL, state text NOT NULL, message_id text, first_at bigint NOT NULL, evidence text,
 PRIMARY KEY(wid,target_wid,source_key,app_id,chat_id,part), UNIQUE(wid,app_id,provider_uuid));
CREATE TABLE control.feishu_handoffs(
 wid uuid NOT NULL REFERENCES control.workspace, app_id text, generation uuid,
 last_key text, disconnected_at bigint NOT NULL, authenticated_at bigint, first_key text, catchup text, closed_at bigint, latest_key text,
 pending_count bigint NOT NULL, sending_count bigint NOT NULL, unknown_count bigint NOT NULL,
 PRIMARY KEY(wid,app_id,generation));
CREATE UNIQUE INDEX feishu_one_actor ON control.feishu_account_bindings(wid,app_id,tenant_key,issuer,subject) WHERE enabled;
CREATE INDEX feishu_due ON control.feishu_router_inbox(wid,target_wid,next_at,app_id,tenant_key,chat_id,message_id) WHERE state='pending';
CREATE INDEX feishu_target ON control.feishu_router_inbox(wid,target_issuer,target_subject) WHERE state='pending';
CREATE INDEX feishu_actor ON control.feishu_account_bindings(wid,issuer,subject,app_id);
CREATE INDEX feishu_code_owner ON control.feishu_account_codes(wid,app_id,issuer,subject) WHERE consumed_at IS NULL;
CREATE INDEX feishu_unconfirmed ON control.feishu_sends(wid,app_id,state) WHERE state IN ('unknown','sending');
CREATE INDEX feishu_inflight ON control.feishu_sends(wid,epoch) WHERE state='sending';
CREATE INDEX feishu_chat_approval ON control.feishu_sends(wid,app_id,message_id) WHERE state='sent';
DO $$
DECLARE t regclass;
BEGIN
 FOREACH t IN ARRAY ARRAY['control.shared_feishu_apps',
 'control.feishu_account_bindings',
 'control.feishu_account_codes',
 'control.feishu_group_claims',
 'control.feishu_group_members',
 'control.feishu_router_inbox',
 'control.feishu_sends',
 'control.feishu_handoffs',
 'control.feishu_private_chats']::regclass[]
 LOOP
   PERFORM control.protect_shared(t);
   PERFORM control.guard(t);
   EXECUTE format('CREATE CONSTRAINT TRIGGER edge_changed AFTER INSERT OR UPDATE OR DELETE ON %s DEFERRABLE INITIALLY DEFERRED
    FOR EACH ROW EXECUTE FUNCTION control.edge_changed()',t);
 END LOOP;
END $$;
CREATE FUNCTION control.feishu_grants() RETURNS trigger LANGUAGE plpgsql SET search_path=pg_catalog,pg_temp AS $$
BEGIN
 -- The workspace is pinned before either login is provisioned. The
 -- importer can be created first, or provisioned again on the same cut.
 IF NEW.purpose='edge' OR (NEW.purpose='import' AND EXISTS(
     SELECT FROM control.workspace WHERE wid=NEW.wid AND legacy_key='edge'
 )) THEN
   EXECUTE format('GRANT %s ON control.shared_feishu_apps,
    control.feishu_account_bindings,
    control.feishu_account_codes,
    control.feishu_group_claims,
    control.feishu_group_members,
    control.feishu_router_inbox TO %I',
    CASE WHEN NEW.purpose='edge' THEN 'SELECT,INSERT,UPDATE,DELETE' ELSE 'SELECT,INSERT' END, NEW.login);
 END IF;
 -- The controller checks for residue. No importer uses these live tables.
 IF NEW.purpose='edge' THEN
   EXECUTE format('GRANT SELECT,INSERT,UPDATE,DELETE ON control.feishu_sends,
    control.feishu_handoffs,
    control.feishu_private_chats TO %I', NEW.login);
 END IF;
 RETURN NEW;
END $$;
REVOKE EXECUTE ON FUNCTION control.feishu_grants FROM PUBLIC;
CREATE TRIGGER provision_feishu AFTER INSERT OR UPDATE ON control.principal FOR EACH ROW EXECUTE FUNCTION control.feishu_grants();


SELECT control.register_bot_table('control.shared_feishu_apps','不适用','D18 多账号共用入口，不归单个工作区的 Bot');
