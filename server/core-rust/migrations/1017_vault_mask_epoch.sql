-- The initial version includes the whole imported / pre-upgrade vault. No
-- rows are required during import, which runs before the workspace is live.
CREATE TABLE app.vault_mask_epochs (
    wid uuid PRIMARY KEY REFERENCES control.workspace,
    epoch bigint NOT NULL CHECK (epoch >= 0),
    -- Never publish a writer's uncommitted masks to other transactions.
    changed_by xid8 NOT NULL DEFAULT pg_current_xact_id(),
    UNIQUE (wid, epoch)
);
SELECT control.protect('app.vault_mask_epochs');
SELECT control.guard('app.vault_mask_epochs');

CREATE FUNCTION app.bump_vault_mask_epoch() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
DECLARE w uuid := CASE WHEN TG_OP = 'DELETE' THEN OLD.wid ELSE NEW.wid END;
BEGIN
    IF app.importing(w) THEN RETURN NULL; END IF;
    INSERT INTO app.vault_mask_epochs AS e (wid, epoch) VALUES (w, 1)
      ON CONFLICT (wid) DO UPDATE SET epoch = e.epoch + 1, changed_by = EXCLUDED.changed_by;
    RETURN NULL;
END $$;
REVOKE EXECUTE ON FUNCTION app.bump_vault_mask_epoch() FROM PUBLIC;

-- Do not invalidate on last_used_at, reveal tickets or unrelated secrets.
-- Inserting / deleting the ciphertext alone cannot change membership: the
-- item has a non-deferrable FK to it. Also cover ciphertext-only rotation.
CREATE TRIGGER vault_mask_membership
    AFTER INSERT OR DELETE OR UPDATE OF id, secret_ref, version, deleted_at ON app.vault_items
    FOR EACH ROW EXECUTE FUNCTION app.bump_vault_mask_epoch();
CREATE TRIGGER vault_mask_rotation AFTER UPDATE OF ciphertext ON app.secrets
    FOR EACH ROW WHEN (NEW.id LIKE 'vault:%' AND OLD.ciphertext IS DISTINCT FROM NEW.ciphertext)
    EXECUTE FUNCTION app.bump_vault_mask_epoch();

-- A write prepared outside the transaction must reference the *current*
-- version until commit. Independent transactions insert independent proofs.
-- The immediate FK also rejects a concurrent rotation committed while the
-- result was being prepared. No receipt rewrites the shared epoch row.
CREATE TABLE app.vault_mask_checks (
    wid uuid NOT NULL,
    epoch bigint NOT NULL,
    xid xid8 NOT NULL DEFAULT pg_current_xact_id(),
    PRIMARY KEY (wid, epoch, xid),
    CONSTRAINT vault_mask_current FOREIGN KEY (wid, epoch)
        REFERENCES app.vault_mask_epochs (wid, epoch)
);
SELECT control.protect('app.vault_mask_checks', ARRAY['runtime']);
SELECT control.guard('app.vault_mask_checks');

-- Initialize lazily: imports must be able to start with every app table
-- empty. A simultaneous first vault insert can win, but never be reset to 0.
CREATE FUNCTION app.ensure_vault_mask_baseline() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF NOT EXISTS (SELECT FROM app.vault_mask_epochs WHERE wid = NEW.wid) THEN
        INSERT INTO app.vault_mask_epochs(wid, epoch) VALUES (NEW.wid, 0)
          ON CONFLICT (wid) DO NOTHING;
    END IF;
    RETURN NEW;
END $$;
REVOKE EXECUTE ON FUNCTION app.ensure_vault_mask_baseline() FROM PUBLIC;
CREATE TRIGGER ensure_vault_mask_baseline BEFORE INSERT ON app.vault_mask_checks
    FOR EACH ROW WHEN (NEW.epoch = 0) EXECUTE FUNCTION app.ensure_vault_mask_baseline();

CREATE FUNCTION app.finish_vault_mask_check() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    DELETE FROM app.vault_mask_checks
      WHERE wid = NEW.wid AND epoch = NEW.epoch AND xid = NEW.xid;
    RETURN NULL;
END $$;
REVOKE EXECUTE ON FUNCTION app.finish_vault_mask_check() FROM PUBLIC;
CREATE CONSTRAINT TRIGGER finish_vault_mask_check AFTER INSERT ON app.vault_mask_checks
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION app.finish_vault_mask_check();

-- Provisioning covers future roles. Upgrade already pinned logins as well.
DO $$
DECLARE p record;
BEGIN
    FOR p IN
        SELECT DISTINCT r.rolname, a.purpose FROM (
            SELECT login, role_oid, purpose FROM control.principal
            UNION ALL
            SELECT login, role_oid, purpose FROM control.shared_principal
        ) a JOIN pg_catalog.pg_roles r ON r.oid = a.role_oid AND r.rolname = a.login
        WHERE a.purpose IN ('runtime', 'shadow', 'import')
          AND has_table_privilege(r.oid,'app.vault_items','SELECT')
    LOOP
        EXECUTE format('GRANT SELECT ON app.vault_mask_epochs TO %I', p.rolname);
        IF p.purpose = 'runtime' THEN
            EXECUTE format('GRANT INSERT, UPDATE ON app.vault_mask_epochs TO %I', p.rolname);
            EXECUTE format('GRANT SELECT, INSERT, DELETE ON app.vault_mask_checks TO %I', p.rolname);
        END IF;
    END LOOP;
    IF EXISTS (SELECT FROM pg_catalog.pg_roles WHERE rolname = 'nex_controller') THEN
        GRANT SELECT, MAINTAIN ON app.vault_mask_epochs, app.vault_mask_checks TO nex_controller;
    END IF;
    IF EXISTS (SELECT FROM pg_catalog.pg_roles WHERE rolname = 'nex_return_reader') THEN
        GRANT SELECT ON app.vault_mask_epochs, app.vault_mask_checks TO nex_return_reader;
    END IF;
END $$;
