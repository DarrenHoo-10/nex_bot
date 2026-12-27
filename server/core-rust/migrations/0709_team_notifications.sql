-- Coalesce replacements for slow subscribers. A read followed by an ACK must
-- not discard a later mutation of the same run.
CREATE TABLE app.cli_team_notifications(
 wid uuid NOT NULL, run_id text NOT NULL, revision uuid NOT NULL, due_ms bigint NOT NULL,
 PRIMARY KEY(wid,run_id)
);
SELECT control.protect('app.cli_team_notifications'), control.guard('app.cli_team_notifications');
CREATE INDEX team_notices_due ON app.cli_team_notifications(wid,due_ms,run_id);
CREATE TRIGGER team_notice_state AFTER INSERT OR UPDATE OR DELETE ON app.cli_team_notifications
 FOR EACH ROW EXECUTE FUNCTION app.state_event();

CREATE FUNCTION app.team_dirty() RETURNS trigger LANGUAGE plpgsql SET search_path=pg_catalog AS $$
DECLARE target text;
BEGIN
 IF app.importing(NEW.wid) THEN RETURN NEW; END IF;
 IF TG_TABLE_NAME='cli_team_runs' THEN target:=NEW.id;
 ELSIF TG_TABLE_NAME IN ('cli_team_settings','bot_cli_dispatches') THEN target:='';
 ELSE target:=NEW.run_id;
 END IF;
 INSERT INTO app.cli_team_notifications(wid,run_id,revision,due_ms)
 VALUES(NEW.wid,target,gen_random_uuid(),floor(extract(epoch FROM clock_timestamp())*1000)::bigint)
 ON CONFLICT(wid,run_id) DO UPDATE SET revision=excluded.revision;
 RETURN NEW;
END $$;
REVOKE EXECUTE ON FUNCTION app.team_dirty() FROM PUBLIC;
CREATE TRIGGER team_refresh AFTER INSERT OR UPDATE OF updated_at,status,limit_hit ON app.cli_team_runs FOR EACH ROW EXECUTE FUNCTION app.team_dirty();
CREATE TRIGGER team_refresh AFTER INSERT OR UPDATE ON app.cli_team_workers FOR EACH ROW EXECUTE FUNCTION app.team_dirty();
CREATE TRIGGER team_refresh AFTER INSERT OR UPDATE OF phase,round,reviewer,decision_id ON app.cli_team_reviews FOR EACH ROW EXECUTE FUNCTION app.team_dirty();
CREATE TRIGGER team_refresh AFTER UPDATE OF status,hold_reason,read_at ON app.cli_team_mail FOR EACH ROW EXECUTE FUNCTION app.team_dirty();
CREATE TRIGGER team_refresh AFTER INSERT OR UPDATE ON app.cli_team_settings FOR EACH ROW EXECUTE FUNCTION app.team_dirty();
CREATE TRIGGER team_refresh AFTER INSERT OR UPDATE OF updated_at,status ON app.bot_cli_dispatches FOR EACH ROW EXECUTE FUNCTION app.team_dirty();
