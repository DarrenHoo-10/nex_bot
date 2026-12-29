-- Consume only D03's verified import watermark. MAX(seq) alone would reuse
-- identifiers when an old snapshot lost its tail before cutover.
ALTER TABLE app.sync_head ALTER COLUMN boot_id SET DEFAULT gen_random_uuid(),
 ADD COLUMN resume_floor bigint NOT NULL DEFAULT 0;
CREATE FUNCTION app.restore_sync_cursor() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE w uuid:=app.current_wid();
BEGIN
  IF app.importing(w) AND NEW.wid=w THEN
    UPDATE app.sync_head SET cursor_value=NEW.next_seq-1,
      resume_floor=CASE WHEN NEW.next_seq-1>NEW.max_seq THEN NEW.next_seq-1 ELSE 0 END
      WHERE wid=w;
    IF NOT FOUND THEN RAISE EXCEPTION 'missing sync head'; END IF;
  END IF;
  RETURN NULL;
END $$;
CREATE TRIGGER restore_cursor AFTER INSERT ON control.import_watermark
  FOR EACH ROW WHEN (NEW.source IN ('app."sync_event"','app.sync_event'))
  EXECUTE FUNCTION app.restore_sync_cursor();
CREATE INDEX removal_latest ON app.removal(wid,seq DESC,removed_id);

CREATE TABLE app.apns_devices(
  wid uuid REFERENCES control.workspace, token_hash text, token_ciphertext text NOT NULL,
  workspace_id text NOT NULL,owner_user_id text NOT NULL,session_id text NOT NULL,device_id text NOT NULL,
  platform text NOT NULL CHECK(platform='ios'),environment text NOT NULL CHECK(environment IN ('sandbox','production')),
  bundle_id text NOT NULL,cli_enabled boolean NOT NULL,reply_bot_ids text[] NOT NULL,
  created_at bigint NOT NULL,updated_at bigint NOT NULL,last_error text,retry_after bigint NOT NULL DEFAULT 0,
  activity_token text,activity_hash text,activity_bot_enabled boolean NOT NULL,activity_cli_enabled boolean NOT NULL,
  alerts_enabled boolean NOT NULL,reply_all_bots boolean NOT NULL,muted_bot_ids text[] NOT NULL,
  appearance text NOT NULL CHECK(appearance IN ('system','dark','light')),
  binding uuid NOT NULL DEFAULT gen_random_uuid(),
 activity_seq bigint NOT NULL DEFAULT 0, activity_fingerprint text NOT NULL DEFAULT '',
  PRIMARY KEY(wid,token_hash), UNIQUE(wid,workspace_id,owner_user_id,device_id,bundle_id,environment)
);
CREATE INDEX push_session ON app.apns_devices(wid,session_id);
SELECT control.protect('app.apns_devices');
SELECT control.guard('app.apns_devices');
CREATE TRIGGER apns_state AFTER INSERT OR UPDATE OF binding,activity_token,last_error,retry_after OR DELETE ON app.apns_devices
  FOR EACH ROW EXECUTE FUNCTION app.state_event();

-- D02 invokes this from AFTER UPDATE OF revoked_at on the final session table.
CREATE FUNCTION app.apns_revoke() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.revoked_at IS NOT NULL AND NOT app.importing(NEW.wid) THEN
    DELETE FROM app.apns_devices WHERE wid=NEW.wid AND session_id=NEW.id;
  END IF;
  RETURN NULL;
END $$;

-- Global ownership lives in the edge workspace. Only digests cross the boundary.
CREATE TABLE control.push_owner(
  wid uuid REFERENCES control.workspace, digest text CHECK(digest ~ '^[0-9a-f]{64}$'),
  target_wid uuid NOT NULL, binding uuid NOT NULL, PRIMARY KEY(wid,digest)
);
SELECT control.protect_shared('control.push_owner');
SELECT control.guard('control.push_owner');
CREATE CONSTRAINT TRIGGER push_changed AFTER INSERT OR UPDATE OR DELETE ON control.push_owner
  DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION control.edge_changed();
-- provision() intentionally grants no direct access to new control tables.
CREATE FUNCTION control.push_binding(w uuid,d text,target uuid,b uuid,take boolean) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
BEGIN
  IF w IS DISTINCT FROM app.current_wid() OR NOT control.allowed(w,ARRAY['edge']) THEN
    RAISE EXCEPTION 'denied' USING ERRCODE='42501';
  END IF;
  IF take THEN
    INSERT INTO control.push_owner VALUES(w,d,target,b) ON CONFLICT(wid,digest)
      DO UPDATE SET target_wid=excluded.target_wid,binding=excluded.binding;
  END IF;
  RETURN EXISTS(SELECT FROM control.push_owner WHERE wid=w AND digest=d AND target_wid=target AND binding=b);
END $$;
-- Cross-domain FK (D02): app.apns_devices(wid,session_id) -> user_sessions(wid,id) ON DELETE CASCADE.
-- D07/D13 own the four removed_agent/group update/delete triggers, via app.removed_event.

CREATE TABLE app.sync_retention(
 wid uuid PRIMARY KEY REFERENCES control.workspace, epoch bigint NOT NULL,since bigint NOT NULL,tasks text[] NOT NULL
);
SELECT control.protect('app.sync_retention');
SELECT control.guard('app.sync_retention');
CREATE TRIGGER retention_state AFTER INSERT OR UPDATE OR DELETE ON app.sync_retention
 FOR EACH ROW EXECUTE FUNCTION app.state_event();
CREATE TRIGGER retention_privacy AFTER INSERT OR UPDATE ON app.sync_retention
 FOR EACH ROW EXECUTE FUNCTION app.privacy_event();
