CREATE TABLE app.devices(
 wid uuid REFERENCES control.workspace,
 id text NOT NULL,
 workspace_id text NOT NULL,
 owner_user_id text NOT NULL,
 name text NOT NULL,
 platform text NOT NULL,
 protocol_version text NOT NULL,
 status text NOT NULL,
 capabilities_json text NOT NULL CHECK(capabilities_json IS NULL OR capabilities_json IS JSON),
 last_seen_at bigint,
 created_at bigint NOT NULL,
 revoked_at bigint,
 version bigint NOT NULL,
 session_id text,
 machine_id text,
 PRIMARY KEY(wid,id),
 connection uuid DEFAULT NULL, upgrade jsonb DEFAULT NULL,
 UNIQUE(wid,id,workspace_id,owner_user_id),
 CHECK(platform IN ('windows','macos','linux','android')),
 CHECK(status IN ('enrolling','bound','revoked') AND version>0),
 CHECK((status='revoked')=(revoked_at IS NOT NULL)),
 CHECK(platform<>'android' OR (session_id IS NOT NULL AND machine_id IS NULL))
);
CREATE TABLE app.device_credentials(
 wid uuid REFERENCES control.workspace,
 id text NOT NULL,
 device_id text NOT NULL,
 family_id text NOT NULL,
 generation bigint NOT NULL,
 access_hash text NOT NULL,
 refresh_hash text NOT NULL,
 status text NOT NULL,
 issued_at bigint NOT NULL,
 access_expires_at bigint NOT NULL,
 refresh_idle_expires_at bigint NOT NULL,
 family_expires_at bigint NOT NULL,
 PRIMARY KEY(wid,id),
 UNIQUE(wid,access_hash), UNIQUE(wid,refresh_hash), UNIQUE(wid,family_id,generation),
 CHECK(length(access_hash)=64 AND length(refresh_hash)=64 AND generation>0),
 CHECK(status IN ('active','revoked','rotated')),
 CHECK(access_expires_at>issued_at AND refresh_idle_expires_at>issued_at AND refresh_idle_expires_at<=family_expires_at),
 FOREIGN KEY(wid,device_id) REFERENCES app.devices(wid,id)
);
CREATE TABLE app.device_enrollments(
 wid uuid REFERENCES control.workspace,
 id text NOT NULL,
 poll_secret_hash text NOT NULL,
 verification_code_hash text NOT NULL,
 registration_json text NOT NULL CHECK(registration_json IS NULL OR registration_json IS JSON),
 status text NOT NULL,
 workspace_id text,
 owner_user_id text,
 approved_by_session_id text,
 device_id text,
 created_at bigint NOT NULL,
 expires_at bigint NOT NULL,
 version bigint NOT NULL,
 PRIMARY KEY(wid,id),
 UNIQUE(wid,poll_secret_hash), UNIQUE(wid,verification_code_hash), UNIQUE(wid,device_id),
 CHECK(length(poll_secret_hash)=64 AND length(verification_code_hash)=64 AND expires_at>created_at AND version>0),
 CHECK(status IN ('pending','approved','consumed','denied','expired')),
 CHECK((workspace_id IS NULL)=(owner_user_id IS NULL)),
 CHECK(status NOT IN ('approved','consumed') OR (workspace_id IS NOT NULL AND approved_by_session_id IS NOT NULL)),
 CHECK(status<>'consumed' OR device_id IS NOT NULL),
 FOREIGN KEY(wid,device_id,workspace_id,owner_user_id) REFERENCES app.devices(wid,id,workspace_id,owner_user_id)
);
CREATE TABLE app.device_local_grants(
 wid uuid REFERENCES control.workspace,
 device_id text NOT NULL,
 local_grant_id text NOT NULL,
 workspace_id text NOT NULL,
 owner_user_id text NOT NULL,
 policy_version bigint NOT NULL,
 scope_json text NOT NULL CHECK(scope_json IS NULL OR scope_json IS JSON),
 status text NOT NULL,
 reported_at bigint NOT NULL,
 PRIMARY KEY(wid,device_id,local_grant_id),
 CHECK(policy_version>0 AND status IN ('active','revoked')),
 UNIQUE(wid,device_id,local_grant_id,workspace_id,owner_user_id),
 FOREIGN KEY(wid,device_id,workspace_id,owner_user_id) REFERENCES app.devices(wid,id,workspace_id,owner_user_id)
);
CREATE TABLE app.device_grants(
 wid uuid REFERENCES control.workspace,
 id text NOT NULL,
 workspace_id text NOT NULL,
 owner_user_id text NOT NULL,
 bot_id text NOT NULL,
 device_id text NOT NULL,
 local_grant_id text NOT NULL,
 local_policy_version bigint NOT NULL,
 scope_json text NOT NULL CHECK(scope_json IS NULL OR scope_json IS JSON),
 status text NOT NULL,
 created_at bigint NOT NULL,
 expires_at bigint NOT NULL,
 version bigint NOT NULL,
 PRIMARY KEY(wid,id),
 CHECK(local_policy_version>0 AND version>0 AND expires_at>created_at AND status IN ('active','revoked','stale')),
 UNIQUE(wid,id,workspace_id,owner_user_id,bot_id,device_id,local_grant_id),
 FOREIGN KEY(wid,device_id,local_grant_id,workspace_id,owner_user_id)
 REFERENCES app.device_local_grants(wid,device_id,local_grant_id,workspace_id,owner_user_id)
);
CREATE TABLE app.device_calls(
 wid uuid REFERENCES control.workspace,
 id text NOT NULL,
 workspace_id text NOT NULL,
 owner_user_id text NOT NULL,
 bot_id text NOT NULL,
 target_kind text NOT NULL,
 device_id text NOT NULL,
 grant_id text NOT NULL,
 local_grant_id text NOT NULL,
 grant_version bigint NOT NULL,
 local_policy_version bigint NOT NULL,
 status text NOT NULL,
 delivery_count bigint NOT NULL,
 lease_seq bigint NOT NULL,
 lease_issued_at bigint,
 lease_expires_at bigint,
 deadline_at bigint NOT NULL,
 result_hash text,
 -- Only the tool ledger may retain the body, including before settlement.
 result_json text NOT NULL DEFAULT 'null' CHECK(result_json='null'),
 received_at bigint,
 created_at bigint NOT NULL,
 version bigint NOT NULL,
 result_in_tool boolean NOT NULL,
 wire_hash text,
 PRIMARY KEY(wid,id),
 CHECK(target_kind='device' AND grant_version>0 AND local_policy_version>0 AND delivery_count>=0 AND lease_seq>=0 AND version>0),
 CHECK(status IN ('queued','delivered','running','succeeded','failed','cancelled','unknown')),
 CHECK(deadline_at>created_at AND (lease_issued_at IS NULL)=(lease_expires_at IS NULL)),
 CHECK(lease_expires_at IS NULL OR (lease_expires_at>lease_issued_at AND lease_expires_at<=lease_issued_at+30000 AND lease_expires_at<=deadline_at)),
 CHECK(status NOT IN ('delivered','running') OR (lease_seq>0 AND lease_expires_at IS NOT NULL)),
 CHECK(status NOT IN ('succeeded','failed') OR (result_hash IS NOT NULL AND received_at IS NOT NULL)),
 CHECK(result_hash IS NULL OR length(result_hash)=64),
 FOREIGN KEY(wid,grant_id,workspace_id,owner_user_id,bot_id,device_id,local_grant_id)
 REFERENCES app.device_grants(wid,id,workspace_id,owner_user_id,bot_id,device_id,local_grant_id)
);
CREATE TABLE app.device_resource_leases(
 wid uuid REFERENCES control.workspace,
 device_id text NOT NULL,
 resource text NOT NULL,
 task_id text NOT NULL,
 acquired_at bigint NOT NULL,
 PRIMARY KEY(wid,device_id,resource),
 FOREIGN KEY(wid,device_id) REFERENCES app.devices(wid,id)
);
CREATE UNIQUE INDEX devices_machine ON app.devices(wid,workspace_id,owner_user_id,machine_id) WHERE machine_id IS NOT NULL;
CREATE UNIQUE INDEX android_session ON app.devices(wid,session_id) WHERE platform='android' AND status='bound';
CREATE UNIQUE INDEX credentials_one_current ON app.device_credentials(wid,device_id) WHERE status='active';
CREATE UNIQUE INDEX device_calls_one_inflight ON app.device_calls(wid,device_id) WHERE status IN ('delivered','running');
CREATE INDEX device_calls_queue ON app.device_calls(wid,device_id,status,created_at,id);
CREATE INDEX device_grants_lookup ON app.device_grants(wid,bot_id,device_id,status,expires_at);
CREATE INDEX device_resource_task ON app.device_resource_leases(wid,task_id);
CREATE INDEX device_enrollment_due ON app.device_enrollments(wid,status,expires_at);
-- Only the digest is retained. A lost response never makes a code reusable.
CREATE TABLE app.device_pair_codes(
 wid uuid REFERENCES control.workspace, digest text, name text NOT NULL,expires_at bigint NOT NULL,
 PRIMARY KEY(wid,digest)
);
-- Separate the immutable wire proof from the tool result, which D08 may
-- redact. Imported SQLite calls acquire a proof from D08 before reconciliation.
CREATE TABLE app.device_dispatch(
 wid uuid,id text,device_id text NOT NULL,credential_id text NOT NULL,connection uuid NOT NULL,
 cut_id uuid NOT NULL, cut_epoch bigint NOT NULL, owner_epoch bigint NOT NULL,
 task_id text NOT NULL,conversation_id text NOT NULL,tool text NOT NULL,operation text,
 argument_hash text NOT NULL,read_only boolean NOT NULL,
 PRIMARY KEY(wid,id), FOREIGN KEY(wid,id) REFERENCES app.device_calls ON DELETE CASCADE,
 FOREIGN KEY(wid,device_id) REFERENCES app.devices
);
CREATE INDEX dispatch_conversation ON app.device_dispatch(wid,conversation_id,device_id);
DO $$
DECLARE t regclass;
BEGIN
 FOREACH t IN ARRAY ARRAY['app.devices',
 'app.device_credentials',
 'app.device_enrollments',
 'app.device_local_grants',
 'app.device_grants',
 'app.device_calls',
 'app.device_resource_leases',
 'app.device_pair_codes',
 'app.device_dispatch']::regclass[] LOOP
  PERFORM control.protect(t);
  PERFORM control.guard(t);
  EXECUTE format('CREATE TRIGGER device_state AFTER INSERT OR UPDATE OR DELETE ON %s FOR EACH ROW EXECUTE FUNCTION app.state_event()',t);
 END LOOP;
END $$;
-- D02: (wid,workspace_id,owner_user_id) on devices/enrollments -> memberships.
-- D02: (wid,approved_by_session_id,workspace_id,owner_user_id) -> user_sessions.
-- D06: device_grants(wid,bot_id,workspace_id,owner_user_id) -> bots.
-- D08: device_calls(wid,id,workspace_id,owner_user_id,bot_id,target_kind,device_id) -> tool_calls.
-- D08: device_resource_leases(wid,task_id) -> tasks.
