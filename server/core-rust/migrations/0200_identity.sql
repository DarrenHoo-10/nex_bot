-- G owns the primary user's original identifiers and credential bytes. A
-- session does not imply a client row (including sessions predating clients).
CREATE TABLE control.users (
  wid uuid REFERENCES control.workspace, id text, display_name text NOT NULL,
  status text NOT NULL CHECK(status IN ('active','disabled','deleted')),
  created_at bigint NOT NULL, version bigint NOT NULL DEFAULT 1 CHECK(version>0),
  nickname text, email text, PRIMARY KEY(wid,id)
);
CREATE TABLE control.workspaces (
  wid uuid REFERENCES control.workspace, id text, core_id text NOT NULL,
  singleton bigint NOT NULL DEFAULT 1 CHECK(singleton=1), owner_user_id text NOT NULL,
  name text NOT NULL, status text NOT NULL CHECK(status IN ('active','disabled','deleted')),
  created_at bigint NOT NULL, version bigint NOT NULL DEFAULT 1 CHECK(version>0),
  PRIMARY KEY(wid,id), UNIQUE(wid,singleton), UNIQUE(wid,core_id),
  FOREIGN KEY(wid,owner_user_id) REFERENCES control.users
);
CREATE TABLE control.memberships (
  wid uuid, workspace_id text, user_id text, status text NOT NULL CHECK(status IN ('active','revoked')),
  created_at bigint NOT NULL, version bigint NOT NULL DEFAULT 1 CHECK(version>0),
  PRIMARY KEY(wid,workspace_id,user_id), FOREIGN KEY(wid,user_id) REFERENCES control.users,
  FOREIGN KEY(wid,workspace_id) REFERENCES control.workspaces
);
CREATE TABLE control.external_identities (
  wid uuid, id text, user_id text NOT NULL, protocol text NOT NULL CHECK(protocol IN ('native-v1','oidc')),
  issuer text COLLATE "C" NOT NULL, subject text COLLATE "C" NOT NULL,
  status text NOT NULL CHECK(status IN ('active','revoked')), created_at bigint NOT NULL, revoked_at bigint,
  PRIMARY KEY(wid,id), UNIQUE(wid,protocol,issuer,subject), UNIQUE(wid,id,user_id,protocol),
  FOREIGN KEY(wid,user_id) REFERENCES control.users, CHECK((status='revoked')=(revoked_at IS NOT NULL))
);
CREATE TRIGGER external_identity_key_immutable BEFORE UPDATE ON control.external_identities
  FOR EACH ROW WHEN ((OLD.user_id,OLD.protocol,OLD.issuer,OLD.subject) IS DISTINCT FROM
                     (NEW.user_id,NEW.protocol,NEW.issuer,NEW.subject)) EXECUTE FUNCTION app.immutable();
CREATE TABLE control.identity_secrets (
  wid uuid REFERENCES control.workspace, id text, ciphertext text NOT NULL,
  PRIMARY KEY(wid,id), CHECK(id LIKE 'identity-session:%' OR id LIKE 'identity-login:%')
);
CREATE TABLE control.user_sessions (
  wid uuid, id text, workspace_id text NOT NULL, user_id text NOT NULL,
  token_hash text NOT NULL CHECK(token_hash ~ '^[0-9a-f]{64}$'),
  protocol text NOT NULL, external_identity_id text, upstream_session_ref text, revocation_mode text NOT NULL,
  status_checked_at bigint, created_at bigint NOT NULL, expires_at bigint NOT NULL, revoked_at bigint,
  version bigint NOT NULL DEFAULT 1 CHECK(version>0),
  PRIMARY KEY(wid,id), UNIQUE(wid,token_hash), CHECK(expires_at>created_at),
  FOREIGN KEY(wid,workspace_id,user_id) REFERENCES control.memberships,
  FOREIGN KEY(wid,external_identity_id,user_id,protocol) REFERENCES control.external_identities(wid,id,user_id,protocol),
  CHECK((protocol='local' AND external_identity_id IS NULL AND revocation_mode='local') OR
    (protocol='native-v1' AND external_identity_id IS NOT NULL AND upstream_session_ref IS NOT NULL AND revocation_mode='native_status') OR
    (protocol='oidc' AND external_identity_id IS NOT NULL AND revocation_mode IN ('session_expiry','introspection'))),
  CHECK(revocation_mode<>'introspection' OR upstream_session_ref IS NOT NULL)
);
CREATE INDEX session_expiry ON control.user_sessions(wid,expires_at) WHERE revoked_at IS NULL;
CREATE TABLE control.client_sessions (
  wid uuid, session_id text, name text NOT NULL, last_seen_at bigint NOT NULL, client_instance_hash text,
  PRIMARY KEY(wid,session_id), FOREIGN KEY(wid,session_id) REFERENCES control.user_sessions
);
CREATE TABLE control.client_invites (
  wid uuid REFERENCES control.workspace, id text, token_hash text NOT NULL, name text NOT NULL,
  expires_at bigint NOT NULL, consumed_at bigint, created_at bigint NOT NULL,
  PRIMARY KEY(wid,id), UNIQUE(wid,token_hash)
);
CREATE TABLE control.identity_provider (
  wid uuid REFERENCES control.workspace, id bigint CHECK(id=1), type text NOT NULL CHECK(type='nex-user'),
  base_url text NOT NULL, display_name text NOT NULL, external_identity_id text, connected boolean NOT NULL,
  version bigint NOT NULL CHECK(version>0), PRIMARY KEY(wid,id),
  FOREIGN KEY(wid,external_identity_id) REFERENCES control.external_identities,
  CHECK(NOT connected OR external_identity_id IS NOT NULL)
);
CREATE TABLE control.identity_revocations (
  wid uuid, session_id text, secret_ref text NOT NULL, attempts bigint NOT NULL DEFAULT 0 CHECK(attempts>=0),
  next_attempt_at bigint NOT NULL, expires_at bigint NOT NULL, PRIMARY KEY(wid,session_id),
  FOREIGN KEY(wid,session_id) REFERENCES control.user_sessions,
  FOREIGN KEY(wid,secret_ref) REFERENCES control.identity_secrets
);
CREATE TABLE control.login_transactions (
  wid uuid REFERENCES control.workspace, id text, provider_id text NOT NULL,
  protocol text NOT NULL CHECK(protocol IN ('native-v1','oidc')), client_binding_hash text NOT NULL,
  nonce_hash text NOT NULL, status text NOT NULL CHECK(status IN ('pending','consumed','denied','expired')),
  state_hash text, secret_ref text, challenge_json text, attempts bigint NOT NULL DEFAULT 0 CHECK(attempts>=0),
  created_at bigint NOT NULL, expires_at bigint NOT NULL, consumed_at bigint, version bigint NOT NULL DEFAULT 1 CHECK(version>0),
  PRIMARY KEY(wid,id), UNIQUE(wid,nonce_hash), UNIQUE(wid,state_hash),
  CHECK(expires_at>created_at AND length(client_binding_hash)=64 AND length(nonce_hash)=64),
  CHECK((status='consumed')=(consumed_at IS NOT NULL)), CHECK(protocol<>'oidc' OR state_hash IS NOT NULL),
  CHECK((status='pending')=(secret_ref IS NOT NULL)),
  FOREIGN KEY(wid,secret_ref) REFERENCES control.identity_secrets
);
CREATE INDEX challenge_expiry ON control.login_transactions(wid,status,expires_at);
CREATE TABLE control.user_nickname_changes (
  wid uuid, id text, user_id text NOT NULL, nickname text NOT NULL, changed_at bigint NOT NULL,
  PRIMARY KEY(wid,id), FOREIGN KEY(wid,user_id) REFERENCES control.users ON DELETE CASCADE
);
CREATE INDEX nickname_window ON control.user_nickname_changes(wid,user_id,changed_at);
CREATE TABLE control.account_flags (
  wid uuid REFERENCES control.workspace, key text, value text NOT NULL, updated_at bigint NOT NULL, PRIMARY KEY(wid,key)
);
CREATE TABLE control.deleted_subjects (
  wid uuid REFERENCES control.workspace, issuer text, subject text, deleted_at bigint NOT NULL, PRIMARY KEY(wid,issuer,subject)
);
CREATE TRIGGER permanent_tombstone BEFORE UPDATE OR DELETE ON control.deleted_subjects
  FOR EACH ROW EXECUTE FUNCTION app.immutable();

-- Only a digest, version and locator cross the legacy boundary.
CREATE TABLE control.legacy_session (
  wid uuid, kind text NOT NULL DEFAULT 'session' CHECK(kind='session'), digest bytea,
  session_id text NOT NULL CHECK(session_id<>''), issuer text NOT NULL, subject text NOT NULL,
  imported boolean NOT NULL DEFAULT false,
  PRIMARY KEY(wid,digest), FOREIGN KEY(wid,kind,digest) REFERENCES control.route,
  FOREIGN KEY(wid,issuer,subject) REFERENCES control.identity
);
-- The normal guard still requires a bound loading batch or a live writer.
-- Compute provenance from session_user and the pinned principal on INSERT.
CREATE FUNCTION control.set_legacy_origin() RETURNS trigger
LANGUAGE plpgsql SET search_path=pg_catalog,pg_temp AS $$
DECLARE actual boolean := app.importing(NEW.wid);
BEGIN
  IF NEW.imported AND NOT actual THEN
    RAISE EXCEPTION 'invalid legacy origin' USING ERRCODE='42501';
  END IF;
  NEW.imported := actual;
  RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION control.set_legacy_origin() FROM PUBLIC;
CREATE TRIGGER legacy_origin BEFORE INSERT ON control.legacy_session
  FOR EACH ROW EXECUTE FUNCTION control.set_legacy_origin();
CREATE TRIGGER legacy_origin_update BEFORE UPDATE ON control.legacy_session
  FOR EACH ROW WHEN (OLD.imported OR NEW.imported) EXECUTE FUNCTION app.immutable();
CREATE TRIGGER legacy_origin_delete BEFORE DELETE ON control.legacy_session
  FOR EACH ROW WHEN (OLD.imported) EXECUTE FUNCTION app.immutable();

-- The two FKs prevent replacement of the referenced keys. Pin their
-- destinations too, while retaining expiry, revocation and version changes.
CREATE FUNCTION control.guard_legacy_destination() RETURNS trigger
LANGUAGE plpgsql SET search_path=pg_catalog,pg_temp AS $$
DECLARE pinned boolean;
BEGIN
  IF TG_TABLE_NAME='route' THEN
    SELECT EXISTS(SELECT FROM control.legacy_session
      WHERE wid=OLD.wid AND digest=OLD.digest AND imported) INTO pinned;
  ELSE
    SELECT EXISTS(SELECT FROM control.legacy_session
      WHERE wid=OLD.wid AND issuer=OLD.issuer AND subject=OLD.subject AND imported) INTO pinned;
  END IF;
  IF pinned THEN RAISE EXCEPTION 'immutable legacy destination' USING ERRCODE='42501'; END IF;
  RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION control.guard_legacy_destination() FROM PUBLIC;
CREATE TRIGGER legacy_route_destination BEFORE UPDATE OF target,target_wid ON control.route
  FOR EACH ROW WHEN (OLD.kind='session' AND
    (NEW.target IS DISTINCT FROM OLD.target OR NEW.target_wid IS DISTINCT FROM OLD.target_wid))
  EXECUTE FUNCTION control.guard_legacy_destination();
CREATE TRIGGER legacy_identity_destination BEFORE UPDATE OF target_wid ON control.identity
  FOR EACH ROW WHEN (NEW.target_wid IS DISTINCT FROM OLD.target_wid)
  EXECUTE FUNCTION control.guard_legacy_destination();

CREATE TABLE control.identity_nonce (
  wid uuid REFERENCES control.workspace, nonce text, deadline bigint NOT NULL, PRIMARY KEY(wid,nonce)
);
CREATE INDEX nonce_deadline ON control.identity_nonce(wid,deadline);
-- G has no privileges on app.outbox. Store only operation references here.
-- Synchronous password requests are never persisted or retried.
CREATE TABLE control.identity_effect (
  wid uuid REFERENCES control.workspace, id text, kind text NOT NULL, ref text NOT NULL,
  state text NOT NULL CHECK(state IN ('ready','sending','done','failed','unknown')),
  updated_at bigint NOT NULL, PRIMARY KEY(wid,id)
);
CREATE INDEX identity_due ON control.identity_effect(wid,state,updated_at);

DO $$
DECLARE t regclass;
BEGIN
  FOREACH t IN ARRAY ARRAY['control.users','control.workspaces','control.memberships',
    'control.external_identities','control.identity_secrets','control.user_sessions','control.client_sessions',
    'control.client_invites','control.identity_provider','control.identity_revocations','control.login_transactions',
    'control.user_nickname_changes','control.account_flags','control.deleted_subjects','control.legacy_session',
    'control.identity_nonce','control.identity_effect']::regclass[]
  LOOP
    PERFORM control.protect_shared(t);
    PERFORM control.guard(t);
    EXECUTE format('CREATE CONSTRAINT TRIGGER edge_changed AFTER INSERT OR UPDATE OR DELETE ON %s DEFERRABLE INITIALLY DEFERRED
      FOR EACH ROW EXECUTE FUNCTION control.edge_changed()',t);
  END LOOP;
END $$;
-- Extend provision without changing the shared migration or granting G access
-- to business tables. Provision must be rerun for existing principals.
CREATE FUNCTION control.identity_grants() RETURNS trigger LANGUAGE plpgsql SET search_path=pg_catalog,pg_temp AS $$
BEGIN
  IF NEW.purpose IN ('edge','import') THEN
    EXECUTE format('GRANT %s ON control.users,control.workspaces,control.memberships,
      control.external_identities,control.identity_secrets,control.user_sessions,control.client_sessions,
      control.client_invites,control.identity_provider,control.identity_revocations,control.login_transactions,
      control.user_nickname_changes,control.account_flags,control.deleted_subjects,control.legacy_session,
      control.identity_nonce,control.identity_effect TO %I',
      CASE NEW.purpose WHEN 'edge' THEN 'SELECT,INSERT,UPDATE,DELETE' ELSE 'SELECT,INSERT' END, NEW.login);
  END IF;
  RETURN NEW;
END $$;
REVOKE EXECUTE ON FUNCTION control.identity_grants FROM PUBLIC;
CREATE TRIGGER provision_identity AFTER INSERT OR UPDATE ON control.principal
  FOR EACH ROW EXECUTE FUNCTION control.identity_grants();
-- sync_users_UPDATE, sync_identity_provider_insert/update and client/session
-- changes advance edge_head above. W receives scoped invalidations through
-- identity_effect (including apns_revoke), never cross-wid foreign keys.
