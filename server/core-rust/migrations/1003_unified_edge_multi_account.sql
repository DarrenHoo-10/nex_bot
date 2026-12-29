-- G is still the sole RLS/lease scope. A destination never grants G access
-- to W. One issuer/subject identifies the owner of one W for the life of
-- the binding. Disable it in place to retain its epoch and credentials.
CREATE TABLE control.account_route (
  wid uuid NOT NULL REFERENCES control.workspace,
  issuer text COLLATE "C" NOT NULL CHECK (issuer <> ''),
  subject text COLLATE "C" NOT NULL CHECK (subject <> ''),
  account_wid uuid NOT NULL REFERENCES control.workspace CHECK (account_wid <> wid),
  target text NOT NULL DEFAULT 'W' CHECK (target IN ('W')),
  state text NOT NULL CHECK (state IN ('active','draining','disabled')),
  route_epoch bigint NOT NULL DEFAULT 1 CHECK (route_epoch > 0),
  email_sha256 text CHECK (email_sha256 IS NULL OR email_sha256 ~ '^[0-9a-f]{64}$'),
  updated_at bigint NOT NULL,
  is_internal boolean NOT NULL DEFAULT false,
  PRIMARY KEY (wid,issuer,subject),
  UNIQUE (wid,account_wid)
);
CREATE INDEX account_route_state ON control.account_route(wid,state);
CREATE INDEX account_route_email ON control.account_route(wid,email_sha256)
  WHERE email_sha256 IS NOT NULL;
CREATE TRIGGER account_binding_immutable BEFORE UPDATE ON control.account_route
  FOR EACH ROW WHEN ((OLD.issuer,OLD.subject,OLD.account_wid) IS DISTINCT FROM
                     (NEW.issuer,NEW.subject,NEW.account_wid)) EXECUTE FUNCTION app.immutable();

-- Keep the original NULL namespace a singleton, including old positional
-- INSERTs. Explicitly mapped workspaces can share core_id. Existing PKs
-- and all references to (wid,id) remain intact.
ALTER TABLE control.workspaces
  ADD COLUMN account_wid uuid,
  ADD FOREIGN KEY (wid,account_wid) REFERENCES control.account_route(wid,account_wid),
  ADD UNIQUE NULLS NOT DISTINCT (wid,account_wid),
  DROP CONSTRAINT workspaces_wid_singleton_key,
  DROP CONSTRAINT workspaces_wid_core_id_key;

-- The SQLite mapper copies local IDs verbatim (typically personal/local-owner).
-- They can repeat across accounts, as can client IDs, external identity IDs
-- and secret references. Never insert those into G's single-owner tables.
-- W retains the full profile and memberships. G stores the owner binding
-- above and the per-account session projection, including the optional
-- client and encrypted secret inline. Only a token digest must identify
-- exactly one account across G. No legacy rows are rewritten or guessed.
CREATE TABLE control.account_sessions (
  wid uuid NOT NULL,
  account_wid uuid NOT NULL,
  id text NOT NULL CHECK (id <> ''),
  workspace_id text NOT NULL CHECK (workspace_id <> ''),
  user_id text NOT NULL CHECK (user_id <> ''),
  token_hash text NOT NULL CHECK (token_hash ~ '^[0-9a-f]{64}$'),
  protocol text NOT NULL,
  external_identity_id text,
  upstream_session_ref text,
  revocation_mode text NOT NULL,
  status_checked_at bigint,
  created_at bigint NOT NULL,
  expires_at bigint NOT NULL CHECK (expires_at > created_at),
  revoked_at bigint,
  version bigint NOT NULL CHECK (version > 0),
  ciphertext text CHECK (ciphertext <> ''),
  client_name text,
  last_seen_at bigint,
  client_instance_hash text,
  PRIMARY KEY (wid,account_wid,id),
  UNIQUE (wid,token_hash),
  FOREIGN KEY (wid,account_wid) REFERENCES control.account_route(wid,account_wid),
  CHECK ((client_name IS NULL) = (last_seen_at IS NULL)),
  CHECK (client_name IS NOT NULL OR client_instance_hash IS NULL),
  CHECK ((protocol='local' AND external_identity_id IS NULL AND revocation_mode='local') OR
         (protocol='native-v1' AND external_identity_id IS NOT NULL AND upstream_session_ref IS NOT NULL
          AND revocation_mode='native_status' AND (revoked_at IS NOT NULL OR ciphertext IS NOT NULL)) OR
         (protocol='oidc' AND external_identity_id IS NOT NULL AND revocation_mode IN ('session_expiry','introspection'))),
  CHECK (revocation_mode <> 'introspection' OR upstream_session_ref IS NOT NULL)
);

-- The original route key already scopes all eleven non-session kinds to G.
-- Leave imported legacy_session pins and immutable revocations untouched.
CREATE INDEX account_resource_digests ON control.route(wid,target_wid,kind,digest)
  WHERE target='W';

DO $$
DECLARE t regclass;
BEGIN
  FOREACH t IN ARRAY ARRAY['control.account_route','control.account_sessions']::regclass[]
  LOOP
    PERFORM control.protect_shared(t);
    PERFORM control.guard(t);
    EXECUTE format('CREATE CONSTRAINT TRIGGER edge_changed AFTER INSERT OR UPDATE OR DELETE ON %s
      DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION control.edge_changed()',t);
  END LOOP;
END $$;

CREATE FUNCTION control.account_grants() RETURNS trigger LANGUAGE plpgsql
SET search_path=pg_catalog,pg_temp AS $$
BEGIN
  IF NEW.purpose IN ('edge','import') THEN
    EXECUTE format('GRANT %s ON control.account_route,control.account_sessions TO %I',
      CASE NEW.purpose WHEN 'edge' THEN 'SELECT,INSERT,UPDATE,DELETE' ELSE 'SELECT,INSERT' END, NEW.login);
  END IF;
  RETURN NEW;
END $$;
REVOKE EXECUTE ON FUNCTION control.account_grants() FROM PUBLIC;
CREATE TRIGGER provision_accounts AFTER INSERT OR UPDATE ON control.principal
  FOR EACH ROW EXECUTE FUNCTION control.account_grants();

DO $$
DECLARE p record;
BEGIN
  FOR p IN SELECT a.login,a.purpose FROM control.principal a
    JOIN pg_catalog.pg_roles r ON r.oid=a.role_oid AND r.rolname=a.login
    WHERE a.purpose IN ('edge','import')
  LOOP
    EXECUTE format('GRANT %s ON control.account_route,control.account_sessions TO %I',
      CASE p.purpose WHEN 'edge' THEN 'SELECT,INSERT,UPDATE,DELETE' ELSE 'SELECT,INSERT' END, p.login);
  END LOOP;
END $$;
