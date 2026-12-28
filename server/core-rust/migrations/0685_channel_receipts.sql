-- A receiver incarnation is local to the live application. Profile refresh
-- and reconnect do not replace it. Historical messages have no receipt.
ALTER TABLE app.personal_feishu_apps ADD COLUMN receiver_instance uuid NOT NULL DEFAULT gen_random_uuid();
ALTER TABLE app.personal_feishu_messages
    ADD COLUMN receiver_instance uuid,
    -- W lookup at signed shared intake, never populated by importing an old event.
    ADD COLUMN shared_receiver_pin text,
    ADD COLUMN input_message_id text;
ALTER TABLE app.personal_wecom_task_origins
    ADD COLUMN input_message_id text,
    ADD COLUMN input_client_id text;

CREATE FUNCTION app.feishu_receiver_changed() RETURNS trigger LANGUAGE plpgsql
SET search_path=pg_catalog,pg_temp AS $$
BEGIN
    IF TG_OP='INSERT' OR (NEW.bot_id,NEW.connector_id,NEW.app_id,NEW.owner_open_id)
          IS DISTINCT FROM (OLD.bot_id,OLD.connector_id,OLD.app_id,OLD.owner_open_id)
          OR (NEW.connection='disabled' AND OLD.connection<>'disabled') THEN
        NEW.receiver_instance:=gen_random_uuid();
    ELSE
        NEW.receiver_instance:=OLD.receiver_instance;
    END IF;
    RETURN NEW;
END $$;
REVOKE EXECUTE ON FUNCTION app.feishu_receiver_changed() FROM PUBLIC;
CREATE TRIGGER feishu_receiver_changed BEFORE INSERT OR UPDATE ON app.personal_feishu_apps
    FOR EACH ROW EXECUTE FUNCTION app.feishu_receiver_changed();

-- The intake instance is captured before asynchronous routing. Only that
-- routing transition may attach the local message. Never backfill old rows.
CREATE FUNCTION app.feishu_input_receipt() RETURNS trigger LANGUAGE plpgsql
SET search_path=pg_catalog,pg_temp AS $$
BEGIN
    IF OLD.receiver_instance IS DISTINCT FROM NEW.receiver_instance
       OR OLD.shared_receiver_pin IS DISTINCT FROM NEW.shared_receiver_pin
       OR (OLD.input_message_id IS DISTINCT FROM NEW.input_message_id
           AND NOT (OLD.state IN ('pending','retry') AND NEW.state='routed'
               AND OLD.input_message_id IS NULL)) THEN
        RAISE EXCEPTION 'immutable Feishu input receipt';
    END IF;
    RETURN NEW;
END $$;
REVOKE EXECUTE ON FUNCTION app.feishu_input_receipt() FROM PUBLIC;
CREATE TRIGGER feishu_input_receipt BEFORE UPDATE OF receiver_instance,input_message_id,shared_receiver_pin
    ON app.personal_feishu_messages FOR EACH ROW EXECUTE FUNCTION app.feishu_input_receipt();

-- The existing WeCom origin is immutable except for the receiver FK's
-- ON DELETE SET NULL. That path must also remove the two input keys.
CREATE OR REPLACE FUNCTION app.wecom_forget_destination() RETURNS trigger LANGUAGE plpgsql
SET search_path=pg_catalog,pg_temp AS $$
BEGIN
  IF NEW.connector_id IS NOT NULL OR (OLD.wid,OLD.task_id,OLD.bot_id,OLD.receiver_generation)
      IS DISTINCT FROM (NEW.wid,NEW.task_id,NEW.bot_id,NEW.receiver_generation) THEN
    RAISE EXCEPTION 'immutable WeCom task origin';
  END IF;
  NEW.chat_id:=NULL; NEW.chat_type:=NULL; NEW.sender_userid:=NULL;
  NEW.input_message_id:=NULL; NEW.input_client_id:=NULL;
  RETURN NEW;
END $$;
