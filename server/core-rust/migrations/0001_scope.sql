-- Dedicated database, applied by the migration owner only.
CREATE SCHEMA control;
CREATE SCHEMA app;
REVOKE CREATE ON SCHEMA public FROM PUBLIC;
DO $$
BEGIN
  EXECUTE format('REVOKE CREATE,TEMPORARY ON DATABASE %I FROM PUBLIC', current_database());
END $$;

CREATE TABLE control.workspace (
  wid uuid PRIMARY KEY CHECK (wid <> '00000000-0000-0000-0000-000000000000'),
  legacy_key text NOT NULL UNIQUE CHECK (legacy_key <> ''),
  legacy_core_id text NOT NULL CHECK (legacy_core_id <> ''),
  public_core_id text NOT NULL CHECK (public_core_id <> ''),
  shard integer NOT NULL DEFAULT 0 CHECK (shard >= 0),
  status text NOT NULL DEFAULT 'active' CHECK (status IN ('active','disabled','deleted'))
);
CREATE TABLE control.authority (
  wid uuid PRIMARY KEY REFERENCES control.workspace,
  phase text NOT NULL CHECK (phase IN ('HOLD','NODE_ACTIVE','IMPORTING','SHADOW','RUST_ACTIVE','FROZEN')),
  epoch bigint NOT NULL DEFAULT 0 CHECK (epoch >= 0),
  owner_boot uuid,
  lease_until timestamptz,
  cut_id uuid NOT NULL CHECK (cut_id <> '00000000-0000-0000-0000-000000000000'),
  cut_epoch bigint NOT NULL CHECK (cut_epoch >= 0),
  first_write_at timestamptz,
  CHECK ((owner_boot IS NULL) = (lease_until IS NULL)),
  CHECK (owner_boot IS NULL OR (phase='RUST_ACTIVE' AND epoch>0 AND isfinite(lease_until)))
);
CREATE INDEX authority_expiry ON control.authority(lease_until,wid) WHERE owner_boot IS NOT NULL;

-- Pin the login, not a role selected by SET ROLE, to exactly one scope.
CREATE TABLE control.principal (
  login name PRIMARY KEY,
  role_oid oid NOT NULL UNIQUE,
  wid uuid NOT NULL REFERENCES control.workspace,
  purpose text NOT NULL CHECK (purpose IN ('runtime','shadow','import','edge'))
);
