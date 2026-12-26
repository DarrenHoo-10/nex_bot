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
-- An intent is inserted unsealed. Its sole legal transition is the one
-- after fsync. Even a later, overly broad table grant cannot erase a seal.
CREATE FUNCTION control.protection_transition() RETURNS trigger
LANGUAGE plpgsql SET search_path=pg_catalog,pg_temp AS $$
BEGIN
 IF TG_OP='INSERT' THEN
  IF NOT NEW.sealed THEN RETURN NEW; END IF;
 ELSIF TG_OP='UPDATE' THEN
  IF NOT OLD.sealed AND NEW.sealed AND
     (to_jsonb(OLD)-'sealed') IS NOT DISTINCT FROM (to_jsonb(NEW)-'sealed')
  THEN RETURN NEW; END IF;
 END IF;
 RAISE EXCEPTION 'immutable protection receipt' USING ERRCODE='23000';
END $$;
REVOKE EXECUTE ON FUNCTION control.protection_transition FROM PUBLIC;
CREATE TRIGGER protection_transition BEFORE INSERT OR UPDATE OR DELETE ON control.protection_commit
 FOR EACH ROW EXECUTE FUNCTION control.protection_transition();
CREATE TRIGGER protection_transition BEFORE INSERT OR UPDATE OR DELETE ON app.protection_commit
 FOR EACH ROW EXECUTE FUNCTION control.protection_transition();

-- The original provision grants ON ALL TABLES *after* principal triggers.
-- Apply the narrower final ACL in the same call, including on re-provision.
-- Active read leases cannot be acquired while frozen. This narrow probe
-- exposes no other workspace's authority to the pinned runtime/edge login.
CREATE FUNCTION control.protection_frozen(c uuid) RETURNS boolean
LANGUAGE sql STABLE SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
 SELECT EXISTS(SELECT FROM control.authority WHERE wid=app.current_wid()
    AND cut_id=c AND phase='FROZEN' AND control.allowed(wid,ARRAY['runtime','edge']))
$$;
REVOKE EXECUTE ON FUNCTION control.protection_frozen FROM PUBLIC;
ALTER FUNCTION control.provision(uuid,name,text) RENAME TO provision_base;
CREATE FUNCTION control.provision(w uuid,login_role name,p text) RETURNS void
LANGUAGE plpgsql AS $$
BEGIN
 PERFORM control.provision_base(w,login_role,p);
 IF p IN ('runtime','edge') THEN
  EXECUTE format('GRANT EXECUTE ON FUNCTION control.protection_frozen TO %I',login_role);
 END IF;
 IF p='runtime' THEN
  EXECUTE format('REVOKE DELETE,UPDATE ON app.protection_commit FROM %I',login_role);
  EXECUTE format('GRANT UPDATE(sealed) ON app.protection_commit TO %I',login_role);
 ELSIF p='edge' THEN
  EXECUTE format('REVOKE DELETE,UPDATE ON control.protection_commit FROM %I',login_role);
  EXECUTE format('GRANT SELECT,INSERT,UPDATE(sealed) ON control.protection_commit TO %I',login_role);
 ELSIF p='import' THEN
  EXECUTE format('REVOKE INSERT ON app.protection_commit FROM %I',login_role);
 END IF;
END $$;
REVOKE EXECUTE ON FUNCTION control.provision(uuid,name,text) FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION control.provision_base(uuid,name,text) FROM PUBLIC;
