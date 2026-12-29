-- Non-session locators carry no authority to read another workspace.
CREATE TABLE control.resource_route (
  wid uuid, kind text, digest bytea, principal text NOT NULL CHECK(principal<>''),
  PRIMARY KEY(wid,kind,digest),
  FOREIGN KEY(wid,kind,digest) REFERENCES control.route ON DELETE CASCADE,
  CHECK(kind IN ('device','device_pair','ext','ext_pair','signal','github','google_oauth','github_oauth','feishu_scan','cli_image','site'))
);
SELECT control.protect_shared('control.resource_route');
SELECT control.guard('control.resource_route');
CREATE CONSTRAINT TRIGGER edge_changed AFTER INSERT OR UPDATE OR DELETE ON control.resource_route
  DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION control.edge_changed();
CREATE FUNCTION control.route_grants() RETURNS trigger LANGUAGE plpgsql SET search_path=pg_catalog,pg_temp AS $$
BEGIN
  IF NEW.purpose='edge' THEN
    EXECUTE format('GRANT SELECT,INSERT,UPDATE,DELETE ON control.resource_route TO %I',NEW.login);
  ELSIF NEW.purpose='import' THEN
    EXECUTE format('GRANT SELECT,INSERT ON control.resource_route TO %I',NEW.login);
  END IF;
  RETURN NEW;
END $$;
REVOKE EXECUTE ON FUNCTION control.route_grants FROM PUBLIC;
CREATE TRIGGER provision_resource_routes AFTER INSERT OR UPDATE ON control.principal
  FOR EACH ROW EXECUTE FUNCTION control.route_grants();
