CREATE TABLE app.external_bots (
  wid uuid REFERENCES control.workspace, bot_id text NOT NULL,
  workspace_id text NOT NULL DEFAULT 'personal' CHECK(workspace_id='personal'),
  owner_user_id text NOT NULL DEFAULT 'local-owner' CHECK(owner_user_id='local-owner'),
  platform text NOT NULL CHECK(platform IN ('grok','dot','muse')),
  token_hash text NOT NULL CHECK(length(token_hash)=64), intro text NOT NULL DEFAULT '',
  linked_device_id text, wake_url text, wake_secret_enc text, pending_secret_enc text,
  wake_signature_header text NOT NULL DEFAULT 'x-hub-signature-256',
  wake_status text NOT NULL DEFAULT 'none' CHECK(wake_status IN ('none','active','failed','disabled')),
  wake_error text, wake_failures bigint NOT NULL DEFAULT 0 CHECK(wake_failures>=0),
  last_wake_at bigint, checkin_every_minutes bigint, last_seen_at bigint,
  signal_key_hash text CHECK(length(signal_key_hash)=64), signal_last_seen_at bigint,
  inbox_read_seq bigint NOT NULL DEFAULT 0 CHECK(inbox_read_seq>=0),
  created_at bigint NOT NULL, updated_at bigint NOT NULL,
  PRIMARY KEY(wid,bot_id), UNIQUE(wid,token_hash), UNIQUE(wid,signal_key_hash), UNIQUE(wid,linked_device_id)
);
CREATE TABLE app.external_bot_pairing_codes (
  wid uuid REFERENCES control.workspace, code_hash text CHECK(length(code_hash)=64),
  workspace_id text NOT NULL DEFAULT 'personal' CHECK(workspace_id='personal'),
  owner_user_id text NOT NULL DEFAULT 'local-owner' CHECK(owner_user_id='local-owner'),
  platform text NOT NULL CHECK(platform IN ('grok','dot','muse')), display_name text NOT NULL,
  rebind_bot_id text, status text NOT NULL CHECK(status IN ('pending','paired','expired')),
  paired_bot_id text, paired_device_id text, created_at bigint NOT NULL, expires_at bigint NOT NULL,
  PRIMARY KEY(wid,code_hash)
);
CREATE INDEX external_pair_expiry ON app.external_bot_pairing_codes(wid,status,expires_at);
CREATE TABLE app.external_bot_group_cursors (
  wid uuid REFERENCES control.workspace, bot_id text NOT NULL, group_id text NOT NULL,
  read_seq bigint NOT NULL DEFAULT 0 CHECK(read_seq>=0), joined_seq bigint NOT NULL DEFAULT 0 CHECK(joined_seq>=0),
  PRIMARY KEY(wid,bot_id,group_id),
  FOREIGN KEY(wid,bot_id) REFERENCES app.external_bots ON DELETE CASCADE,
  FOREIGN KEY(wid,group_id) REFERENCES app.native_groups ON DELETE CASCADE
);
CREATE TABLE app.external_bot_delegations (
  wid uuid REFERENCES control.workspace, call_id text NOT NULL, bot_id text NOT NULL, sender_id text NOT NULL,
  conversation_id text NOT NULL, session_id text NOT NULL, message_id text NOT NULL,
  message_seq bigint NOT NULL, reply_id text, created_at bigint NOT NULL, closed_at bigint,
  wait_until bigint, PRIMARY KEY(wid,call_id), UNIQUE(wid,message_id), UNIQUE(wid,reply_id), UNIQUE(wid,bot_id,message_seq)
);
CREATE INDEX external_delegations_open ON app.external_bot_delegations(wid,created_at,message_seq) WHERE closed_at IS NULL;
-- Wake body, prospective endpoint and key are encrypted. The outbox carries a reference only.
CREATE TABLE app.external_wakes (
  wid uuid REFERENCES control.workspace, id text, bot_id text NOT NULL, kind text NOT NULL,
  binding text NOT NULL, envelope text, created_at bigint NOT NULL, result jsonb,
  PRIMARY KEY(wid,id)
);
CREATE INDEX external_wake_cleanup ON app.external_wakes(wid,created_at);
CREATE INDEX external_wake_pending ON app.external_wakes(wid,created_at) WHERE envelope IS NOT NULL AND result IS NULL;
CREATE INDEX external_wake_finished ON app.external_wakes(wid,created_at) WHERE result IS NOT NULL;
CREATE INDEX external_wake_attempt ON app.outbox(wid,payload_ref,state) WHERE kind='external.wake';
CREATE TABLE app.external_holds (
  wid uuid REFERENCES control.workspace, device_id text, bot_id text NOT NULL, state jsonb NOT NULL, sweep_at bigint NOT NULL DEFAULT 0,
  PRIMARY KEY(wid,device_id), FOREIGN KEY(wid,bot_id) REFERENCES app.external_bots ON DELETE CASCADE
);
CREATE INDEX external_holds_due ON app.external_holds(wid,sweep_at,device_id)
  WHERE jsonb_typeof(state->'current')='object' OR jsonb_typeof(state->'pending')='object'
    OR state->>'unknown'='true' OR state->>'renewing'='true' OR state->>'release'='true';
SELECT control.protect('app.external_bots');
SELECT control.guard('app.external_bots');
CREATE TRIGGER external_bot_state AFTER INSERT OR DELETE OR UPDATE OF intro,linked_device_id,wake_status,wake_error,last_wake_at,
  checkin_every_minutes,last_seen_at,signal_last_seen_at,token_hash,signal_key_hash ON app.external_bots
  FOR EACH ROW EXECUTE FUNCTION app.state_event();
DO $$ DECLARE t regclass; BEGIN
  FOREACH t IN ARRAY ARRAY['app.external_bot_pairing_codes','app.external_bot_group_cursors','app.external_bot_delegations','app.external_wakes','app.external_holds']::regclass[] LOOP
    PERFORM control.protect(t);
    PERFORM control.guard(t);
    EXECUTE format('CREATE TRIGGER external_state AFTER INSERT OR UPDATE OR DELETE ON %s FOR EACH ROW EXECUTE FUNCTION app.state_event()',t);
  END LOOP;
END $$;
-- The D13 membership change and its read boundary commit together. Imports restore their own cursor.
CREATE FUNCTION app.external_membership() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE boundary bigint;
BEGIN
  IF TG_OP='DELETE' THEN
    IF NOT app.importing(OLD.wid) THEN
      DELETE FROM app.external_bot_group_cursors WHERE wid=OLD.wid AND bot_id=OLD.bot_id AND group_id=OLD.group_id;
    END IF;
  ELSIF NOT app.importing(NEW.wid) AND EXISTS(SELECT FROM app.external_bots WHERE wid=NEW.wid AND bot_id=NEW.bot_id) THEN
    SELECT coalesce(max(seq),0) INTO boundary FROM app.group_messages WHERE wid=NEW.wid AND group_id=NEW.group_id;
    INSERT INTO app.external_bot_group_cursors VALUES(NEW.wid,NEW.bot_id,NEW.group_id,boundary,boundary)
      ON CONFLICT(wid,bot_id,group_id) DO UPDATE SET read_seq=excluded.read_seq,joined_seq=excluded.joined_seq;
    UPDATE app.native_groups SET dispatch_consent=NULL WHERE wid=NEW.wid AND id=NEW.group_id AND dispatch_consent=1;
  END IF;
  RETURN NULL;
END $$;
REVOKE EXECUTE ON FUNCTION app.external_membership FROM PUBLIC;
CREATE TRIGGER external_membership AFTER INSERT OR DELETE ON app.group_members FOR EACH ROW EXECUTE FUNCTION app.external_membership();
-- Pending cross-domain FKs scoped by wid: external_bots.bot_id -> bots.id,
-- linked_device_id -> devices.id ON DELETE SET NULL (linked_device_id).
-- Delegations survive source removal so a late reply cannot bind to a later call.
