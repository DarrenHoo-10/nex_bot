-- The log is a durable intent. Only a row visible after commit proves that
-- the corresponding business change was committed in this exact cut.
CREATE TABLE control.protection_commit(
 wid uuid REFERENCES control.workspace,cut_id uuid,event_id text CHECK(event_id ~ '^[0-9a-f]{64}$'),
 operation_id text NOT NULL CHECK(operation_id<>''),sealed boolean NOT NULL DEFAULT false,
 PRIMARY KEY(wid,cut_id,event_id)
);
CREATE TABLE app.protection_commit(LIKE control.protection_commit INCLUDING ALL);
ALTER TABLE app.protection_commit ADD FOREIGN KEY(wid) REFERENCES control.workspace;
SELECT control.protect_shared('control.protection_commit');
SELECT control.protect('app.protection_commit');
SELECT control.guard('control.protection_commit');
SELECT control.guard('app.protection_commit');
CREATE FUNCTION control.require_protection_seal() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE synced boolean;
BEGIN
 EXECUTE format('SELECT sealed FROM %I.protection_commit WHERE wid=$1 AND cut_id=$2 AND event_id=$3',TG_TABLE_SCHEMA)
   INTO synced USING NEW.wid,NEW.cut_id,NEW.event_id;
 IF synced IS DISTINCT FROM TRUE THEN RAISE EXCEPTION 'missing durable protection'; END IF;
 RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER protection_sealed AFTER INSERT OR UPDATE ON control.protection_commit
 DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION control.require_protection_seal();
CREATE CONSTRAINT TRIGGER protection_sealed AFTER INSERT OR UPDATE ON app.protection_commit
 DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION control.require_protection_seal();
CREATE FUNCTION control.protection_grants() RETURNS trigger LANGUAGE plpgsql SET search_path=pg_catalog,pg_temp AS $$
BEGIN
 IF NEW.purpose='edge' THEN
  EXECUTE format('GRANT SELECT,INSERT,UPDATE ON control.protection_commit TO %I',NEW.login);
 ELSIF NEW.purpose='runtime' THEN
  EXECUTE format('REVOKE DELETE ON app.protection_commit FROM %I',NEW.login);
 END IF;
 RETURN NEW;
END $$;
REVOKE EXECUTE ON FUNCTION control.protection_grants FROM PUBLIC;
CREATE TRIGGER provision_protection AFTER INSERT OR UPDATE ON control.principal
 FOR EACH ROW EXECUTE FUNCTION control.protection_grants();
