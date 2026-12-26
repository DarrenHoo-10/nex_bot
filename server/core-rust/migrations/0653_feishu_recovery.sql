-- Uncertain work remains fenced until a receipt or an explicit owner decision.
ALTER TABLE app.feishu_delivery_parts ADD COLUMN lookup_count integer NOT NULL DEFAULT 0;
CREATE INDEX feishu_receipt_due ON app.feishu_delivery_parts(wid,next_at,id)
 WHERE state='unknown' AND binding IS NOT NULL AND lookup_count<8;
CREATE INDEX feishu_open_parts ON app.feishu_delivery_parts(wid,created_at DESC,id)
 WHERE state IN ('unknown','needs_reconciliation');
ALTER TABLE app.feishu_reply_waiting
 ADD COLUMN waiting_for text, ADD COLUMN failures integer NOT NULL DEFAULT 0;
CREATE INDEX feishu_waiting_part ON app.feishu_reply_waiting(wid,waiting_for) WHERE waiting_for IS NOT NULL;
ALTER TABLE app.personal_feishu_apps ADD COLUMN profile_epoch bigint, ADD COLUMN profile_started_at bigint;
CREATE TABLE app.feishu_closed_effects(
 wid uuid NOT NULL REFERENCES control.workspace, id uuid NOT NULL DEFAULT gen_random_uuid(),
 kind text NOT NULL, operation_id text NOT NULL, reason text NOT NULL, closed_at bigint NOT NULL,
 PRIMARY KEY(wid,id));
SELECT control.protect('app.feishu_closed_effects');
SELECT control.guard('app.feishu_closed_effects');
CREATE TRIGGER feishu_changed AFTER INSERT OR UPDATE OR DELETE ON app.feishu_closed_effects
 FOR EACH ROW EXECUTE FUNCTION app.state_event();
-- Do not retain tokens, profile data, destinations or message bodies in the audit.
CREATE FUNCTION app.feishu_closed() RETURNS trigger LANGUAGE plpgsql SET search_path=pg_catalog,pg_temp AS $$
DECLARE
 t bigint := floor(extract(epoch FROM clock_timestamp())*1000);
 why text := CASE WHEN TG_OP='DELETE' THEN 'removed' ELSE 'superseded' END;
BEGIN
 IF TG_TABLE_NAME='feishu_flows' THEN
  IF OLD.stage IN ('sending','unknown') AND (TG_OP='DELETE' OR OLD.generation<>NEW.generation) THEN
   INSERT INTO app.feishu_closed_effects(wid,kind,operation_id,reason,closed_at)
    VALUES(OLD.wid,OLD.kind,OLD.generation::text,why,t);
  END IF;
 ELSIF TG_TABLE_NAME='personal_feishu_apps' THEN
  IF OLD.profile_status IN ('sending','unknown') AND (TG_OP='DELETE' OR OLD.profile_revision<>NEW.profile_revision) THEN
   INSERT INTO app.feishu_closed_effects(wid,kind,operation_id,reason,closed_at)
    VALUES(OLD.wid,'profile',OLD.connector_id||':'||OLD.profile_revision,why,t);
  END IF;
  IF OLD.refresh_state IN ('sending','unknown') AND (TG_OP='DELETE' OR NEW.refresh_attempt IS DISTINCT FROM OLD.refresh_attempt) THEN
   INSERT INTO app.feishu_closed_effects(wid,kind,operation_id,reason,closed_at)
    VALUES(OLD.wid,'refresh',coalesce(OLD.refresh_attempt::text,OLD.connector_id),why,t);
  END IF;
 ELSIF OLD.state IN ('sending','unknown','needs_reconciliation') THEN
  INSERT INTO app.feishu_closed_effects(wid,kind,operation_id,reason,closed_at)
   VALUES(OLD.wid,'delivery',OLD.id,why,t);
 END IF;
 RETURN NULL;
END $$;
REVOKE EXECUTE ON FUNCTION app.feishu_closed() FROM PUBLIC;
CREATE TRIGGER feishu_flow_closed AFTER DELETE OR UPDATE OF generation ON app.feishu_flows
 FOR EACH ROW EXECUTE FUNCTION app.feishu_closed();
CREATE TRIGGER feishu_app_closed AFTER DELETE OR UPDATE OF profile_revision,refresh_attempt ON app.personal_feishu_apps
 FOR EACH ROW EXECUTE FUNCTION app.feishu_closed();
CREATE TRIGGER feishu_delivery_removed AFTER DELETE ON app.feishu_delivery_parts
 FOR EACH ROW EXECUTE FUNCTION app.feishu_closed();
ALTER TABLE app.personal_feishu_apps
 ADD COLUMN groups_next_at bigint NOT NULL DEFAULT 0,
 ADD COLUMN groups_failures integer NOT NULL DEFAULT 0;
CREATE INDEX feishu_group_refresh ON app.personal_feishu_apps(wid,groups_next_at,app_id)
 WHERE connection='connected' AND groups_failures<5;
CREATE INDEX feishu_parked_chat ON app.personal_feishu_messages(wid,app_id,chat_id) WHERE state='parked';
