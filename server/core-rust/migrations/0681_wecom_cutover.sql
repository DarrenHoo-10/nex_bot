-- One atomic manifest per edge cut. It contains no bot credentials.
CREATE TABLE control.wecom_cutover (
    wid uuid REFERENCES control.workspace,
    cut_id uuid NOT NULL, cut_epoch bigint NOT NULL,
    fingerprint text NOT NULL,
    PRIMARY KEY(wid,cut_id,cut_epoch)
);
CREATE TABLE control.wecom_participant (
    wid uuid, cut_id uuid NOT NULL, cut_epoch bigint NOT NULL,
    target_wid uuid NOT NULL REFERENCES control.workspace,
    PRIMARY KEY(wid,cut_id,cut_epoch,target_wid),
    FOREIGN KEY(wid,cut_id,cut_epoch) REFERENCES control.wecom_cutover
);
DO $$ DECLARE t regclass; existing name; BEGIN
  FOREACH t IN ARRAY ARRAY['control.wecom_cutover','control.wecom_participant']::regclass[] LOOP
    PERFORM control.protect_shared(t);
    PERFORM control.guard(t);
    EXECUTE format('CREATE CONSTRAINT TRIGGER edge_changed AFTER INSERT OR UPDATE OR DELETE ON %s
      DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION control.edge_changed()',t);
    FOR existing IN SELECT login FROM control.principal WHERE purpose='edge' LOOP
      EXECUTE format('GRANT SELECT,INSERT ON %s TO %I',t,existing);
    END LOOP;
  END LOOP;
END $$;

CREATE OR REPLACE FUNCTION control.wecom_grants() RETURNS trigger LANGUAGE plpgsql SET search_path=pg_catalog,pg_temp AS $$
BEGIN
  IF NEW.purpose='edge' THEN
    EXECUTE format('GRANT SELECT,INSERT,UPDATE,DELETE ON control.wecom_registry TO %I',NEW.login);
    EXECUTE format('GRANT SELECT,INSERT ON control.wecom_cutover,control.wecom_participant TO %I',NEW.login);
  END IF;
  RETURN NEW;
END $$;

-- W only releases an owner after the receiver has actually stopped. Persist
-- the intent even when the connector disappears through a cascaded delete.
CREATE TABLE app.wecom_releases (
    wid uuid REFERENCES control.workspace,
    connector_id text NOT NULL,
    wecom_bot_id text NOT NULL,
    due_at bigint NOT NULL DEFAULT 0,
    PRIMARY KEY(wid,connector_id)
);
CREATE INDEX wecom_release_due ON app.wecom_releases(wid,due_at,connector_id);
SELECT control.protect('app.wecom_releases'),control.guard('app.wecom_releases');
CREATE TRIGGER wecom_release_state AFTER INSERT OR UPDATE OR DELETE ON app.wecom_releases
 FOR EACH ROW EXECUTE FUNCTION app.state_event();
CREATE FUNCTION app.wecom_release_on_delete() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NOT app.importing(OLD.wid) THEN
        INSERT INTO app.wecom_releases(wid,connector_id,wecom_bot_id)
        VALUES (OLD.wid,OLD.connector_id,OLD.wecom_bot_id);
    END IF;
    RETURN OLD;
END $$;
CREATE TRIGGER wecom_release_after_delete AFTER DELETE ON app.personal_wecom_apps
 FOR EACH ROW EXECUTE FUNCTION app.wecom_release_on_delete();
