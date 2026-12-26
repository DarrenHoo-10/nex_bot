-- W never receives a browser credential, even as a digest. 0990 should use
-- these keys for W foreign keys, including ON DELETE CASCADE for APNs.
CREATE TABLE app.memberships(
 wid uuid REFERENCES control.workspace,workspace_id text,user_id text,status text NOT NULL CHECK(status IN ('active','revoked')),
 PRIMARY KEY(wid,workspace_id,user_id),FOREIGN KEY(wid,user_id) REFERENCES app.users
);
CREATE TABLE app.user_sessions(
 wid uuid,id text,workspace_id text NOT NULL,user_id text NOT NULL,protocol text NOT NULL,
 expires_at bigint NOT NULL,revoked_at bigint,version bigint NOT NULL CHECK(version>0),
 PRIMARY KEY(wid,id),UNIQUE(wid,id,workspace_id,user_id),
 FOREIGN KEY(wid,workspace_id,user_id) REFERENCES app.memberships
);
CREATE TABLE app.client_sessions(
 wid uuid,session_id text,name text NOT NULL,client_instance_hash text,PRIMARY KEY(wid,session_id),
 FOREIGN KEY(wid,session_id) REFERENCES app.user_sessions ON DELETE CASCADE
);
CREATE INDEX live_identity ON app.user_sessions(wid,workspace_id,user_id,expires_at) WHERE revoked_at IS NULL;
CREATE TABLE app.identity_callbacks(
 wid uuid REFERENCES control.workspace,kind text CHECK(kind IN ('github','google_oauth','github_oauth')),
 digest text CHECK(digest ~ '^[a-f0-9]{64}$'),principal text NOT NULL,expires bigint NOT NULL,
 version bigint NOT NULL CHECK(version>0),pending boolean NOT NULL,PRIMARY KEY(wid,kind,digest)
);
CREATE INDEX identity_pending ON app.identity_callbacks(wid,kind,digest) WHERE pending;
DO $$
DECLARE t regclass;
BEGIN
 FOREACH t IN ARRAY ARRAY['app.memberships','app.user_sessions','app.client_sessions','app.identity_callbacks']::regclass[]
 LOOP
   PERFORM control.protect(t);
   PERFORM control.guard(t);
   EXECUTE format('CREATE TRIGGER identity_state AFTER INSERT OR UPDATE OR DELETE ON %s FOR EACH ROW EXECUTE FUNCTION app.state_event()',t);
 END LOOP;
END $$;
-- 0990: app.apns_devices(wid,session_id) -> app.user_sessions(wid,id) ON DELETE CASCADE.
-- 0990: AFTER UPDATE OF revoked_at ON app.user_sessions FOR EACH ROW EXECUTE FUNCTION app.apns_revoke().

-- G keeps a monotonic watermark including tombstones. An out-of-order
-- registration must never revive an earlier credential or monitor.
CREATE TABLE control.directory_head(
 wid uuid REFERENCES control.workspace,target_wid uuid NOT NULL REFERENCES control.workspace,
 kind text,object_id text,version bigint NOT NULL CHECK(version>0),digest text,
 PRIMARY KEY(wid,target_wid,kind,object_id)
);
CREATE TABLE control.directory_receipt(
 wid uuid REFERENCES control.workspace,target_wid uuid NOT NULL REFERENCES control.workspace,
 effect_key text,request_hash text NOT NULL,PRIMARY KEY(wid,target_wid,effect_key)
);
CREATE INDEX directory_device ON control.resource_route(wid,principal) WHERE kind='device';
DO $$
DECLARE t regclass;
BEGIN
 FOREACH t IN ARRAY ARRAY['control.directory_head','control.directory_receipt']::regclass[]
 LOOP
   PERFORM control.protect_shared(t);
   PERFORM control.guard(t);
   EXECUTE format('CREATE CONSTRAINT TRIGGER edge_changed AFTER INSERT OR UPDATE OR DELETE ON %s DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION control.edge_changed()',t);
 END LOOP;
END $$;
CREATE FUNCTION control.directory_grants() RETURNS trigger LANGUAGE plpgsql SET search_path=pg_catalog,pg_temp AS $$
BEGIN
 IF NEW.purpose='edge' THEN
   EXECUTE format('GRANT SELECT,INSERT,UPDATE ON control.directory_head TO %I',NEW.login);
   EXECUTE format('GRANT SELECT,INSERT ON control.directory_receipt TO %I',NEW.login);
 END IF;
 RETURN NEW;
END $$;
REVOKE EXECUTE ON FUNCTION control.directory_grants FROM PUBLIC;
CREATE TRIGGER provision_directory AFTER INSERT OR UPDATE ON control.principal
 FOR EACH ROW EXECUTE FUNCTION control.directory_grants();
