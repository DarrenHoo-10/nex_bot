-- G owns only the nickname prompt. Workspace preferences stay behind W's role.
CREATE TABLE control.user_preferences (
  wid uuid REFERENCES control.workspace,
  key text CHECK (key='user.nickname.onboarding'),
  value_json text NOT NULL,
  version bigint NOT NULL DEFAULT 1,
  updated_at bigint NOT NULL,
  PRIMARY KEY(wid,key)
);
SELECT control.protect_shared('control.user_preferences');
SELECT control.guard('control.user_preferences');
CREATE CONSTRAINT TRIGGER edge_changed AFTER INSERT OR UPDATE OR DELETE ON control.user_preferences
  DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION control.edge_changed();
CREATE FUNCTION control.onboarding_grants() RETURNS trigger LANGUAGE plpgsql SET search_path=pg_catalog,pg_temp AS $$
BEGIN
  IF NEW.purpose IN ('edge','import') THEN
    EXECUTE format('GRANT %s ON control.user_preferences TO %I',
      CASE NEW.purpose WHEN 'edge' THEN 'SELECT,INSERT,UPDATE' ELSE 'SELECT,INSERT' END, NEW.login);
  END IF;
  RETURN NEW;
END $$;
REVOKE EXECUTE ON FUNCTION control.onboarding_grants FROM PUBLIC;
CREATE TRIGGER provision_onboarding AFTER INSERT OR UPDATE ON control.principal
  FOR EACH ROW EXECUTE FUNCTION control.onboarding_grants();

-- The natural end of a session bounds an inconclusive auto-login cleanup.
-- This is not a retry deadline. Never queue it for the logout worker.
ALTER TABLE control.identity_effect ADD COLUMN valid_until bigint;
