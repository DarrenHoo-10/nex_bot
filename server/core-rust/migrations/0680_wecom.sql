-- G has one authority scope for all destination accounts.
CREATE TABLE control.wecom_registry (
  wid uuid REFERENCES control.workspace, wecom_bot_id text NOT NULL UNIQUE,
  target_wid uuid NOT NULL REFERENCES control.workspace, connector_id text NOT NULL,
  expires_at bigint, PRIMARY KEY(wid,wecom_bot_id)
);
CREATE INDEX wecom_expiry ON control.wecom_registry(wid,expires_at) WHERE expires_at IS NOT NULL;
SELECT control.protect_shared('control.wecom_registry'),control.guard('control.wecom_registry');
CREATE CONSTRAINT TRIGGER edge_changed AFTER INSERT OR UPDATE OR DELETE ON control.wecom_registry
  DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION control.edge_changed();
CREATE FUNCTION control.wecom_grants() RETURNS trigger LANGUAGE plpgsql SET search_path=pg_catalog,pg_temp AS $$
BEGIN
  IF NEW.purpose='edge' THEN
    EXECUTE format('GRANT SELECT,INSERT,UPDATE,DELETE ON control.wecom_registry TO %I',NEW.login);
  END IF;
  RETURN NEW;
END $$;
REVOKE EXECUTE ON FUNCTION control.wecom_grants FROM PUBLIC;
CREATE TRIGGER provision_wecom AFTER INSERT OR UPDATE ON control.principal
 FOR EACH ROW EXECUTE FUNCTION control.wecom_grants();

CREATE TABLE app.personal_wecom_apps (
  wid uuid REFERENCES control.workspace, connector_id text, wecom_bot_id text NOT NULL,
  bot_secret text NOT NULL, name text, owner_userid text, bind_code text, bind_expires_at bigint,
  bind_attempts bigint NOT NULL DEFAULT 0, bot_id text NOT NULL,
  receiver_generation bigint NOT NULL DEFAULT 1, verified_at bigint,
  connection text NOT NULL CHECK(connection IN ('idle','connected','disabled','error')),
  error text, created_at bigint NOT NULL, PRIMARY KEY(wid,connector_id), UNIQUE(wid,wecom_bot_id)
);
CREATE INDEX wecom_created ON app.personal_wecom_apps(wid,created_at,connector_id);
CREATE TABLE app.personal_wecom_messages (
  wid uuid REFERENCES control.workspace, message_id text, wecom_bot_id text,
  chat_id text NOT NULL, chat_type text NOT NULL CHECK(chat_type IN ('single','group')),
  req_id text, sender_userid text NOT NULL, task_id text, input_seq bigint, created_at bigint NOT NULL,
  state text NOT NULL CHECK(state IN ('processing','completed','failed')),lease_until bigint,lease_token text,
  receiver_generation bigint NOT NULL DEFAULT 1,
  CHECK((state='processing')=(lease_until IS NOT NULL) AND (state='processing')=(lease_token IS NOT NULL)),
  PRIMARY KEY(wid,wecom_bot_id,message_id),
  FOREIGN KEY(wid,wecom_bot_id) REFERENCES app.personal_wecom_apps(wid,wecom_bot_id) ON DELETE CASCADE
);
CREATE INDEX wecom_message_task ON app.personal_wecom_messages(wid,task_id,input_seq DESC) WHERE state='completed';
CREATE INDEX wecom_message_age ON app.personal_wecom_messages(wid,created_at);
CREATE TABLE app.personal_wecom_task_origins (
  wid uuid REFERENCES control.workspace,task_id text,connector_id text,bot_id text NOT NULL,
  receiver_generation bigint NOT NULL,chat_id text,chat_type text,sender_userid text,
  legacy_seq bigint NOT NULL, PRIMARY KEY(wid,task_id), UNIQUE(wid,legacy_seq),
  FOREIGN KEY(wid,connector_id) REFERENCES app.personal_wecom_apps ON DELETE SET NULL (connector_id)
);
CREATE INDEX wecom_private_origin ON app.personal_wecom_task_origins(wid,connector_id,receiver_generation,chat_type,sender_userid,chat_id,legacy_seq DESC);
CREATE TABLE app.personal_wecom_outbound (
  wid uuid REFERENCES control.workspace,source_key text,wecom_bot_id text NOT NULL,chat_id text NOT NULL,
  message_id text,answer_id text,actionable boolean NOT NULL DEFAULT false,created_at bigint NOT NULL,
  state text NOT NULL DEFAULT 'sending' CHECK(state IN ('sending','sent','retry','unknown')),retry_at bigint,
  attempt_id uuid,claim_epoch bigint,receiver_generation bigint,
  PRIMARY KEY(wid,source_key),
  FOREIGN KEY(wid,wecom_bot_id) REFERENCES app.personal_wecom_apps(wid,wecom_bot_id) ON DELETE CASCADE
);
CREATE INDEX wecom_outbound_answer ON app.personal_wecom_outbound(wid,answer_id,state);
CREATE INDEX wecom_pending ON app.personal_wecom_outbound(wid,created_at) WHERE state='sending';
DO $$ DECLARE t regclass; BEGIN
  FOREACH t IN ARRAY ARRAY['app.personal_wecom_apps','app.personal_wecom_messages','app.personal_wecom_task_origins','app.personal_wecom_outbound']::regclass[] LOOP
    PERFORM control.protect(t);
    PERFORM control.guard(t);
    EXECUTE format('CREATE TRIGGER wecom_state AFTER INSERT OR UPDATE OR DELETE ON %s FOR EACH ROW EXECUTE FUNCTION app.state_event()',t);
  END LOOP;
END $$;

SELECT control.attach_legacy_seq('app.personal_wecom_task_origins','legacy_seq');
CREATE FUNCTION app.wecom_receiver_changed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.bot_id<>OLD.bot_id THEN NEW.receiver_generation:=OLD.receiver_generation+1;
  ELSE NEW.receiver_generation:=OLD.receiver_generation; END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER wecom_receiver_changed BEFORE UPDATE ON app.personal_wecom_apps
 FOR EACH ROW EXECUTE FUNCTION app.wecom_receiver_changed();
CREATE FUNCTION app.wecom_config_changed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  UPDATE app.personal_connectors SET name=coalesce(NEW.name,'企业微信'),version=version+1
    WHERE wid=NEW.wid AND id=NEW.connector_id AND kind='wecom';
  IF NOT FOUND THEN RAISE EXCEPTION 'missing connector'; END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER wecom_config_changed AFTER UPDATE OF bot_id,bot_secret,name ON app.personal_wecom_apps
 FOR EACH ROW EXECUTE FUNCTION app.wecom_config_changed();
-- Immutable origin and destination erasure must also run for the FK's SET NULL.
CREATE FUNCTION app.wecom_forget_destination() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.connector_id IS NOT NULL OR (OLD.wid,OLD.task_id,OLD.bot_id,OLD.receiver_generation)
      IS DISTINCT FROM (NEW.wid,NEW.task_id,NEW.bot_id,NEW.receiver_generation) THEN
    RAISE EXCEPTION 'immutable WeCom task origin';
  END IF;
  NEW.chat_id:=NULL; NEW.chat_type:=NULL; NEW.sender_userid:=NULL;
  RETURN NEW;
END $$;
CREATE TRIGGER wecom_immutable_origin BEFORE UPDATE ON app.personal_wecom_task_origins
 FOR EACH ROW EXECUTE FUNCTION app.wecom_forget_destination();
-- Integration FKs: personal_wecom_apps(wid,connector_id) -> personal_connectors(wid,id) ON DELETE CASCADE.
-- apps / task_origins(wid,bot_id) -> bots(wid,id). task_origins(wid,task_id) -> tasks ON DELETE CASCADE.
-- personal_wecom_messages(wid,task_id) -> tasks ON DELETE SET NULL (task_id).

CREATE INDEX wecom_message_candidate ON app.message(wid,created_ms,legacy_seq) WHERE deleted_ms IS NULL AND role IN ('assistant','system');

SELECT control.register_bot_table('app.personal_wecom_apps','清理','停止接收并解除绑定，随连接器一起删除');
SELECT control.register_bot_table('app.personal_wecom_task_origins','清理','只清除回复地址，来源不可改写，随任务删除');
