-- R449 forward-only migration encrypted shadow storage and atomic commit receipts.
-- Keeps shadow data strictly isolated in control.forward_* under FORCE RLS,
-- never writes to app.* business tables, never relaxes 0992 activation guards,
-- and never grants shadow privileges to runtime, edge, signup, or live-runtime
-- workspaces.

-- Owner-only enrollment, separate from data RLS so the activation trigger
-- can check the pin without impersonating an import or shadow principal.
CREATE TABLE control.forward_pin (
  wid uuid PRIMARY KEY REFERENCES control.authority,
  generation text NOT NULL CHECK (generation ~ '^[0-9a-f]{32}$'),
  cut_id uuid NOT NULL,
  cut_epoch bigint NOT NULL CHECK (cut_epoch >= 0)
);
REVOKE ALL ON TABLE control.forward_pin FROM PUBLIC;

CREATE TABLE control.forward_receipt (
  wid uuid NOT NULL REFERENCES control.workspace,
  batch_id text COLLATE "C" NOT NULL
    CHECK (batch_id ~ '^[0-9a-f]{64}$'),
  batch jsonb NOT NULL
    CHECK (jsonb_typeof(batch) = 'object'),
  receipt text COLLATE "C" NOT NULL
    CHECK (receipt ~ '^[0-9a-f]{64}$'),
  committed_at_ms bigint NOT NULL
    CHECK (committed_at_ms > 0),
  PRIMARY KEY (wid, batch_id)
);

CREATE TABLE control.forward_stream (
  wid uuid PRIMARY KEY REFERENCES control.workspace,
  workspace_key text COLLATE "C" NOT NULL
    CHECK (workspace_key ~ '^[0-9a-f]{64}$'),
  generation text COLLATE "C" NOT NULL
    CHECK (generation ~ '^[0-9a-f]{32}$'),
  cut_id uuid NOT NULL
    CHECK (cut_id <> '00000000-0000-0000-0000-000000000000'),
  cut_epoch bigint NOT NULL
    CHECK (cut_epoch >= 0),
  batch_id text COLLATE "C" NOT NULL
    CHECK (batch_id ~ '^[0-9a-f]{64}$'),
  checkpoint jsonb NOT NULL
    CHECK (jsonb_typeof(checkpoint) = 'object'),
  FOREIGN KEY (wid, batch_id) REFERENCES control.forward_receipt(wid, batch_id)
    DEFERRABLE INITIALLY DEFERRED
);

CREATE TABLE control.forward_block (
  wid uuid NOT NULL REFERENCES control.workspace,
  projection text COLLATE "C" NOT NULL
    CHECK (char_length(projection) BETWEEN 1 AND 128 AND projection ~ '^[a-z0-9_.]+$'),
  part bigint NOT NULL
    CHECK (part >= 0 AND part < 65536),
  rows_count bigint NOT NULL
    CHECK (rows_count >= 0 AND (part = 0 OR rows_count > 0)),
  digest text COLLATE "C" NOT NULL
    CHECK (digest ~ '^[0-9a-f]{64}$'),
  ciphertext text COLLATE "C" NOT NULL
    CHECK (octet_length(ciphertext) BETWEEN 1 AND 16777216 AND ciphertext ~ '^[!-~]+$'),
  PRIMARY KEY (wid, projection, part)
);

REVOKE ALL ON TABLE control.forward_stream, control.forward_block, control.forward_receipt FROM PUBLIC;

SELECT control.protect('control.forward_stream', ARRAY['import', 'shadow']);
SELECT control.protect('control.forward_block', ARRAY['import', 'shadow']);
SELECT control.protect('control.forward_receipt', ARRAY['import', 'shadow']);

CREATE POLICY import_insert ON control.forward_stream AS RESTRICTIVE FOR INSERT
  WITH CHECK ((SELECT control.allowed(app.current_wid(), ARRAY['import'])));
CREATE POLICY import_update ON control.forward_stream AS RESTRICTIVE FOR UPDATE
  USING ((SELECT control.allowed(app.current_wid(), ARRAY['import'])))
  WITH CHECK ((SELECT control.allowed(app.current_wid(), ARRAY['import'])));

CREATE POLICY import_insert ON control.forward_block AS RESTRICTIVE FOR INSERT
  WITH CHECK ((SELECT control.allowed(app.current_wid(), ARRAY['import'])));
CREATE POLICY import_delete ON control.forward_block AS RESTRICTIVE FOR DELETE
  USING ((SELECT control.allowed(app.current_wid(), ARRAY['import'])));

CREATE POLICY import_insert ON control.forward_receipt AS RESTRICTIVE FOR INSERT
  WITH CHECK ((SELECT control.allowed(app.current_wid(), ARRAY['import'])));

-- Read-only binding check shared by target writer (import) and shadow reader.
-- Takes no locks; exclusive authority locking belongs solely to control.forward_lock.
CREATE FUNCTION control.forward_bound(
  w uuid,
  k text,
  g text,
  c uuid,
  e bigint,
  p text
) RETURNS boolean
LANGUAGE sql STABLE SECURITY DEFINER
SET search_path = pg_catalog, pg_temp AS $$
  SELECT
    w IS NOT NULL
    AND w <> '00000000-0000-0000-0000-000000000000'::uuid
    AND w = app.current_wid()
    AND k IS NOT NULL AND k ~ '^[0-9a-f]{64}$'
    AND g IS NOT NULL AND g ~ '^[0-9a-f]{32}$'
    AND c IS NOT NULL AND c <> '00000000-0000-0000-0000-000000000000'::uuid
    AND e IS NOT NULL AND e >= 0
    AND p IN ('import', 'shadow')
    AND current_setting('role') = 'none'
    AND EXISTS (SELECT FROM control.forward_pin pin WHERE pin.wid = w
        AND pin.generation = g AND pin.cut_id = c AND pin.cut_epoch = e)
    AND (p <> 'import' OR NOT pg_is_in_recovery())
    AND control.allowed(w, ARRAY[p])
    AND EXISTS (
      SELECT FROM control.workspace x
      WHERE x.wid = w
        AND x.status = 'active'
        AND x.legacy_key = k
    )
    AND NOT EXISTS (
      SELECT FROM control.principal o
      WHERE o.wid = w
        AND o.purpose IN ('runtime', 'edge')
    )
    AND EXISTS (
      SELECT FROM control.authority a
      WHERE a.wid = w
        AND a.phase = 'IMPORTING'
        AND a.cut_id = c
        AND a.cut_epoch = e
        AND a.epoch = 0
        AND a.first_write_at IS NULL
        AND a.owner_boot IS NULL
    )
    AND NOT EXISTS (
      SELECT FROM control.lease l
      WHERE l.wid = w
    )
    AND NOT EXISTS (
      SELECT FROM control.import_batch b
      WHERE b.wid = w
    )
    AND NOT EXISTS (
      SELECT FROM control.import_chunk ch
      WHERE ch.wid = w
    )
    AND NOT EXISTS (
      SELECT FROM control.import_watermark wm
      WHERE wm.wid = w
    )
    AND NOT EXISTS (
      SELECT FROM control.forward_stream s
      WHERE s.wid = w
        AND (
          s.workspace_key IS DISTINCT FROM k
          OR s.generation IS DISTINCT FROM g
          OR s.cut_id IS DISTINCT FROM c
          OR s.cut_epoch IS DISTINCT FROM e
        )
    )
$$;
REVOKE ALL ON FUNCTION control.forward_bound(uuid, text, text, uuid, bigint, text) FROM PUBLIC;

-- Exclusive authority fence for target write transactions only (never granted to shadow).
CREATE FUNCTION control.forward_lock(
  w uuid,
  k text,
  g text,
  c uuid,
  e bigint
) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, pg_temp AS $$
DECLARE
  a control.authority;
BEGIN
  IF w IS NULL
     OR w = '00000000-0000-0000-0000-000000000000'::uuid
     OR w IS DISTINCT FROM app.current_wid()
     OR current_setting('role') IS DISTINCT FROM 'none'
     OR pg_is_in_recovery()
     OR NOT control.allowed(w, ARRAY['import'])
  THEN
    RETURN false;
  END IF;
  SELECT * INTO a FROM control.authority WHERE wid = w FOR UPDATE;
  IF NOT FOUND THEN
    RETURN false;
  END IF;
  RETURN control.forward_bound(w, k, g, c, e, 'import');
END $$;
REVOKE ALL ON FUNCTION control.forward_lock(uuid, text, text, uuid, bigint) FROM PUBLIC;

-- Defense-in-depth table write guards enforcing authority phase and principal scope.
CREATE FUNCTION control.guard_forward_write() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, pg_temp AS $$
DECLARE
  w uuid := CASE WHEN TG_OP = 'DELETE' THEN OLD.wid ELSE NEW.wid END;
BEGIN
  IF w IS NULL
     OR w IS DISTINCT FROM app.current_wid()
     OR current_setting('role') IS DISTINCT FROM 'none'
     OR pg_is_in_recovery()
     OR NOT control.allowed(w, ARRAY['import'])
  THEN
    RAISE EXCEPTION 'forward shadow write denied' USING ERRCODE = '42501';
  END IF;
  IF NOT EXISTS (
       SELECT FROM control.workspace x
       WHERE x.wid = w AND x.status = 'active' AND x.legacy_key ~ '^[0-9a-f]{64}$'
     )
     OR EXISTS (
       SELECT FROM control.principal o
       WHERE o.wid = w AND o.purpose IN ('runtime', 'edge')
     )
     OR NOT EXISTS (
       SELECT FROM control.authority a
       WHERE a.wid = w
         AND EXISTS (SELECT FROM control.forward_pin pin WHERE pin.wid = a.wid
              AND pin.cut_id = a.cut_id AND pin.cut_epoch = a.cut_epoch)
         AND a.phase = 'IMPORTING'
         AND a.epoch = 0
         AND a.first_write_at IS NULL
         AND a.owner_boot IS NULL
      )
     OR EXISTS (SELECT FROM control.lease l WHERE l.wid = w)
     OR EXISTS (SELECT FROM control.import_batch b WHERE b.wid = w)
     OR EXISTS (SELECT FROM control.import_chunk ch WHERE ch.wid = w)
     OR EXISTS (SELECT FROM control.import_watermark wm WHERE wm.wid = w)
  THEN
    RAISE EXCEPTION 'forward shadow authority inactive' USING ERRCODE = 'P7001';
  END IF;
  RETURN CASE WHEN TG_OP = 'DELETE' THEN OLD ELSE NEW END;
END $$;
REVOKE ALL ON FUNCTION control.guard_forward_write() FROM PUBLIC;

CREATE FUNCTION control.guard_forward_stream() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, pg_temp AS $$
BEGIN
  IF NEW.wid IS NULL
     OR NEW.wid IS DISTINCT FROM app.current_wid()
     OR current_setting('role') IS DISTINCT FROM 'none'
     OR pg_is_in_recovery()
     OR NOT control.allowed(NEW.wid, ARRAY['import'])
  THEN
    RAISE EXCEPTION 'forward stream write denied' USING ERRCODE = '42501';
  END IF;
  IF TG_OP = 'UPDATE' AND (
       NEW.wid IS DISTINCT FROM OLD.wid
       OR NEW.workspace_key IS DISTINCT FROM OLD.workspace_key
       OR NEW.generation IS DISTINCT FROM OLD.generation
       OR NEW.cut_id IS DISTINCT FROM OLD.cut_id
       OR NEW.cut_epoch IS DISTINCT FROM OLD.cut_epoch
     )
  THEN
    RAISE EXCEPTION 'forward stream binding immutable' USING ERRCODE = '42501';
  END IF;
  IF NOT control.forward_bound(
       NEW.wid, NEW.workspace_key, NEW.generation, NEW.cut_id, NEW.cut_epoch, 'import'
     )
  THEN
    RAISE EXCEPTION 'forward stream authority mismatch' USING ERRCODE = 'P7001';
  END IF;
  RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION control.guard_forward_stream() FROM PUBLIC;

CREATE TRIGGER guard_forward_stream
  BEFORE INSERT OR UPDATE ON control.forward_stream
  FOR EACH ROW EXECUTE FUNCTION control.guard_forward_stream();
CREATE TRIGGER guard_wid_forward_stream
  BEFORE UPDATE OF wid ON control.forward_stream
  FOR EACH ROW EXECUTE FUNCTION app.guard_wid();
CREATE TRIGGER immutable_forward_stream_delete
  BEFORE DELETE OR TRUNCATE ON control.forward_stream
  FOR EACH STATEMENT EXECUTE FUNCTION app.immutable();

CREATE TRIGGER guard_forward_block_write
  BEFORE INSERT OR DELETE ON control.forward_block
  FOR EACH ROW EXECUTE FUNCTION control.guard_forward_write();
CREATE TRIGGER immutable_forward_block_update
  BEFORE UPDATE OR TRUNCATE ON control.forward_block
  FOR EACH STATEMENT EXECUTE FUNCTION app.immutable();

CREATE TRIGGER guard_forward_receipt_write
  BEFORE INSERT ON control.forward_receipt
  FOR EACH ROW EXECUTE FUNCTION control.guard_forward_write();
CREATE TRIGGER immutable_forward_receipt
  BEFORE UPDATE OR DELETE OR TRUNCATE ON control.forward_receipt
  FOR EACH STATEMENT EXECUTE FUNCTION app.immutable();

-- Dedicated shadow databases are never execution targets, even with no blocks yet.
CREATE FUNCTION control.guard_forward_activation() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, pg_temp AS $$
BEGIN
  IF NEW.phase IN ('SHADOW', 'RUST_ACTIVE') AND EXISTS (
    SELECT FROM control.forward_pin WHERE wid = NEW.wid
  ) THEN
    RAISE EXCEPTION 'forward shadow cannot activate' USING ERRCODE = 'P7001';
  END IF;
  RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION control.guard_forward_activation() FROM PUBLIC;

CREATE TRIGGER guard_forward_activation
  BEFORE INSERT OR UPDATE ON control.authority
  FOR EACH ROW EXECUTE FUNCTION control.guard_forward_activation();
