-- Only a verified edge login may call the global binding function. Handle
-- both already provisioned logins and future control.provision() calls.
REVOKE EXECUTE ON FUNCTION control.push_binding FROM PUBLIC;
DO $$ DECLARE edge_role name;
BEGIN
  FOR edge_role IN SELECT login FROM control.principal WHERE purpose='edge' AND role_oid=to_regrole(quote_ident(login)) LOOP
    EXECUTE format('GRANT EXECUTE ON FUNCTION control.push_binding TO %I',edge_role);
  END LOOP;
END $$;
CREATE FUNCTION control.grant_push_binding() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.purpose='edge' THEN
    EXECUTE format('GRANT EXECUTE ON FUNCTION control.push_binding TO %I',NEW.login);
  END IF;
  RETURN NULL;
END $$;
CREATE TRIGGER grant_push_binding AFTER INSERT OR UPDATE ON control.principal
  FOR EACH ROW EXECUTE FUNCTION control.grant_push_binding();

-- An epoch without IDs has a *fixed* boundary. The serialized head update
-- happens before flush_sync inserts the IDs, so examine them at commit.
ALTER TABLE app.sync_head ADD COLUMN privacy_seq bigint NOT NULL DEFAULT 0,
  ADD COLUMN gap_epoch bigint NOT NULL DEFAULT 0;
CREATE FUNCTION app.track_privacy_gap() RETURNS trigger LANGUAGE plpgsql
SET search_path=pg_catalog,pg_temp AS $$
DECLARE floor_seq bigint:=0; floor_epoch bigint:=0;
BEGIN
  IF NEW.privacy_epoch<>OLD.privacy_epoch+1 OR NOT (
    EXISTS(SELECT FROM app.removal WHERE wid=NEW.wid AND seq=NEW.cursor_value AND privacy_epoch=NEW.privacy_epoch)
    OR EXISTS(SELECT FROM app.sync_retention WHERE wid=NEW.wid AND epoch=NEW.privacy_epoch)
  ) THEN
    floor_seq:=NEW.cursor_value;
    floor_epoch:=NEW.privacy_epoch;
  ELSIF EXISTS(SELECT FROM app.sync_retention WHERE wid=NEW.wid AND epoch=OLD.privacy_epoch) THEN
    -- A removal displaces the previous callRetention proof on the wire.
    floor_seq:=OLD.privacy_seq;
    floor_epoch:=OLD.privacy_epoch;
  END IF;
  UPDATE app.sync_head SET privacy_seq=NEW.cursor_value,
    resume_floor=greatest(resume_floor,floor_seq),gap_epoch=greatest(gap_epoch,floor_epoch)
    WHERE wid=NEW.wid;
  RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER track_privacy_gap AFTER UPDATE OF privacy_epoch ON app.sync_head
  DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN (NEW.privacy_epoch<>OLD.privacy_epoch)
  EXECUTE FUNCTION app.track_privacy_gap();

-- Imported epochs and pre-migration snapshots have no reliable sequence
-- history. Pin their boundary once, before advancing past it.
CREATE FUNCTION app.initial_privacy_floor() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF OLD.privacy_epoch>0 AND OLD.privacy_seq=0 AND OLD.gap_epoch=0 THEN
    NEW.resume_floor:=greatest(NEW.resume_floor,CASE WHEN app.importing(NEW.wid) THEN NEW.cursor_value ELSE OLD.cursor_value END);
    NEW.gap_epoch:=OLD.privacy_epoch;
  END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER initial_privacy_floor BEFORE UPDATE OF cursor_value ON app.sync_head
 FOR EACH ROW EXECUTE FUNCTION app.initial_privacy_floor();

-- A partial delete must never turn a truncated epoch into a complete one.
CREATE FUNCTION app.forget_removals() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  UPDATE app.sync_head h SET resume_floor=greatest(resume_floor,d.seq),
    gap_epoch=greatest(gap_epoch,d.epoch)
    FROM (SELECT wid,max(seq) seq,max(privacy_epoch) epoch FROM lost GROUP BY wid) d
    WHERE h.wid=d.wid AND h.resume_floor<d.seq;
  RETURN NULL;
END $$;
CREATE TRIGGER forget_removals AFTER DELETE ON app.removal REFERENCING OLD TABLE AS lost
  FOR EACH STATEMENT EXECUTE FUNCTION app.forget_removals();
