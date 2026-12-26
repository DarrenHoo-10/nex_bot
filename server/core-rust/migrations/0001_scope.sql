CREATE SCHEMA control;
CREATE SCHEMA app;
CREATE TABLE control.workspace (
  wid uuid PRIMARY KEY,
  legacy_key text NOT NULL UNIQUE,
  legacy_core_id text NOT NULL,
  shard integer NOT NULL DEFAULT 0
);
CREATE TABLE control.authority (
  wid uuid PRIMARY KEY REFERENCES control.workspace,
  phase text NOT NULL,
  epoch bigint NOT NULL CHECK (epoch >= 0),
  owner_boot uuid,
  lease_until timestamptz,
  cut_id uuid,
  cut_epoch bigint NOT NULL DEFAULT 0 CHECK (cut_epoch >= 0),
  first_write_at timestamptz,
  CHECK ((owner_boot IS NULL) = (lease_until IS NULL))
);
