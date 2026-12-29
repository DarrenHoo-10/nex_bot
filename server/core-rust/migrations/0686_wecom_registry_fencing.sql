-- Edge-only generation fencing and idempotent receipt ledger for the D20
-- legacy-zone (G <-> N) WeCom bridge. Touches control.* exclusively; app.*
-- tables and core-admin import mappings are unchanged.
ALTER TABLE control.wecom_registry
    ADD COLUMN generation bigint NOT NULL DEFAULT 0 CHECK (generation >= 0),
    ADD COLUMN claim_op_id uuid,
    ADD CHECK (generation > 0 OR claim_op_id IS NULL);

CREATE UNIQUE INDEX wecom_registry_connector
    ON control.wecom_registry (wid, target_wid, connector_id);

CREATE TABLE control.wecom_connector_fence (
    wid uuid REFERENCES control.workspace,
    cut_id uuid NOT NULL,
    cut_epoch bigint NOT NULL,
    target_wid uuid NOT NULL REFERENCES control.workspace,
    connector_id text NOT NULL,
    wecom_bot_id text NOT NULL CHECK (btrim(wecom_bot_id) <> ''),
    provisional_expires_at bigint,
    max_generation bigint NOT NULL DEFAULT 0 CHECK (max_generation >= 0),
    released_generation bigint NOT NULL DEFAULT 0
        CHECK (released_generation >= 0 AND released_generation <= max_generation),
    active_claim_op_id uuid,
    updated_at bigint NOT NULL,
    CHECK (max_generation > 0 OR active_claim_op_id IS NULL),
    PRIMARY KEY (wid, cut_id, cut_epoch, target_wid, connector_id),
    FOREIGN KEY (wid, cut_id, cut_epoch) REFERENCES control.wecom_cutover
);

CREATE FUNCTION control.wecom_fence_monotonic() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.wid <> OLD.wid
        OR NEW.cut_id <> OLD.cut_id
        OR NEW.cut_epoch <> OLD.cut_epoch
        OR NEW.target_wid <> OLD.target_wid
        OR NEW.connector_id <> OLD.connector_id
        OR NEW.wecom_bot_id <> OLD.wecom_bot_id
        OR NEW.provisional_expires_at IS DISTINCT FROM OLD.provisional_expires_at
        OR NEW.max_generation < OLD.max_generation
        OR NEW.released_generation < OLD.released_generation THEN
        RAISE EXCEPTION 'wecom connector fence cannot move backwards or change identity' USING ERRCODE='42501';
    END IF;
    RETURN NEW;
END $$;
REVOKE EXECUTE ON FUNCTION control.wecom_fence_monotonic FROM PUBLIC;
CREATE TRIGGER wecom_fence_monotonic BEFORE UPDATE ON control.wecom_connector_fence
    FOR EACH ROW EXECUTE FUNCTION control.wecom_fence_monotonic();

CREATE TABLE control.wecom_op_receipt (
    wid uuid REFERENCES control.workspace,
    cut_id uuid NOT NULL,
    cut_epoch bigint NOT NULL,
    target_wid uuid NOT NULL REFERENCES control.workspace,
    op_id uuid NOT NULL,
    request_hash text NOT NULL,
    action text NOT NULL CHECK (action IN ('claim','verify','cancel','release')),
    wecom_bot_id text NOT NULL,
    connector_id text NOT NULL,
    generation bigint NOT NULL CHECK (generation >= 1),
    created_at_op bigint NOT NULL CHECK (created_at_op >= 0),
    ok boolean NOT NULL,
    error_code text CHECK (
        error_code IS NULL
        OR error_code IN ('invalid','mismatch','stale','expired','conflict','denied','busy')
    ),
    verified boolean,
    expires_at bigint,
    recorded_at bigint NOT NULL,
    PRIMARY KEY (wid, cut_id, cut_epoch, target_wid, op_id),
    FOREIGN KEY (wid, cut_id, cut_epoch) REFERENCES control.wecom_cutover
);

CREATE INDEX wecom_op_receipt_age ON control.wecom_op_receipt (wid, recorded_at);

DO $$ DECLARE t regclass; existing name; BEGIN
  FOREACH t IN ARRAY ARRAY['control.wecom_connector_fence','control.wecom_op_receipt']::regclass[] LOOP
    PERFORM control.protect_shared(t);
    PERFORM control.guard(t);
    EXECUTE format('CREATE CONSTRAINT TRIGGER edge_changed AFTER INSERT OR UPDATE OR DELETE ON %s
      DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION control.edge_changed()', t);
    FOR existing IN SELECT login FROM control.principal WHERE purpose='edge' LOOP
      IF t = 'control.wecom_connector_fence'::regclass THEN
        EXECUTE format('GRANT SELECT,INSERT,UPDATE ON %s TO %I', t, existing);
      ELSE
        EXECUTE format('GRANT SELECT,INSERT,DELETE ON %s TO %I', t, existing);
      END IF;
    END LOOP;
  END LOOP;
END $$;

CREATE OR REPLACE FUNCTION control.wecom_grants() RETURNS trigger LANGUAGE plpgsql SET search_path=pg_catalog,pg_temp AS $$
BEGIN
  IF NEW.purpose='edge' THEN
    EXECUTE format('GRANT SELECT,INSERT,UPDATE,DELETE ON control.wecom_registry TO %I', NEW.login);
    EXECUTE format('GRANT SELECT,INSERT ON control.wecom_cutover,control.wecom_participant TO %I', NEW.login);
    EXECUTE format('GRANT SELECT,INSERT,UPDATE ON control.wecom_connector_fence TO %I', NEW.login);
    EXECUTE format('GRANT SELECT,INSERT,DELETE ON control.wecom_op_receipt TO %I', NEW.login);
  END IF;
  RETURN NEW;
END $$;
