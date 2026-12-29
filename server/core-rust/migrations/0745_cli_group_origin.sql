-- Keep the original group on the in-flight CLI operation. The first
-- confirmed result, including a late one, must label the session atomically.
ALTER TABLE app.cli_agent_ops ADD COLUMN group_id text;
CREATE OR REPLACE FUNCTION app.group_cli_started() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF NOT app.importing(NEW.wid) AND NEW.group_id IS NOT NULL AND NEW.status='succeeded' AND NEW.session_key IS NOT NULL THEN
    INSERT INTO app.group_cli_sessions VALUES(NEW.wid,NEW.session_key,NEW.group_id) ON CONFLICT DO NOTHING;
    IF NOT FOUND AND NOT EXISTS (SELECT FROM app.group_cli_sessions
      WHERE wid=NEW.wid AND session_key=NEW.session_key AND group_id=NEW.group_id) THEN
      RAISE EXCEPTION 'CLI group mismatch' USING ERRCODE='23505';
    END IF;
  END IF;
  RETURN NULL;
END $$;
CREATE TRIGGER group_cli_started AFTER UPDATE OF session_key ON app.cli_agent_ops
  FOR EACH ROW EXECUTE FUNCTION app.group_cli_started();
