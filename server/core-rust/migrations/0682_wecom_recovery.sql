-- An unresolved send can be retired by disabling, replacing or removing
-- its receiver. Retain no chat, message contents, provider or user ids.
ALTER TABLE app.personal_wecom_outbound
  DROP CONSTRAINT personal_wecom_outbound_state_check,
  ADD CHECK(state IN ('sending','sent','retry','unknown','closed'));
CREATE INDEX wecom_unresolved ON app.personal_wecom_outbound(wid,wecom_bot_id)
  WHERE state IN ('sending','unknown');
CREATE TABLE app.wecom_closed (
    wid uuid REFERENCES control.workspace,
    attempt uuid NOT NULL,
    connector_id text NOT NULL,
    prior_state text NOT NULL CHECK(prior_state IN ('sending','unknown')),
    reason text NOT NULL CHECK(reason IN ('disabled','replaced','removed')),
    closed_at bigint NOT NULL,
    PRIMARY KEY(wid,attempt)
);
SELECT control.protect('app.wecom_closed'),control.guard('app.wecom_closed');
CREATE TRIGGER wecom_closed_state AFTER INSERT OR UPDATE OR DELETE ON app.wecom_closed
 FOR EACH ROW EXECUTE FUNCTION app.state_event();

CREATE FUNCTION app.wecom_retire() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE why text; item record;
BEGIN
    IF NOT app.importing(OLD.wid) THEN
        IF TG_OP='DELETE' THEN why:='removed';
        ELSIF NEW.bot_id<>OLD.bot_id THEN why:='replaced';
        ELSIF NEW.connection='disabled' AND OLD.connection<>'disabled' THEN why:='disabled';
        END IF;
        IF why IS NOT NULL THEN
            -- Lock before recording the prior state so a concurrent ACK
            -- either settles first or sees the terminal tombstone.
            FOR item IN
                SELECT source_key,state,attempt_id FROM app.personal_wecom_outbound
                WHERE wid=OLD.wid AND wecom_bot_id=OLD.wecom_bot_id
                  AND state IN ('sending','unknown') FOR UPDATE
            LOOP
                UPDATE app.personal_wecom_outbound SET state='closed',actionable=false
                  WHERE wid=OLD.wid AND source_key=item.source_key;
                INSERT INTO app.wecom_closed(wid,attempt,connector_id,prior_state,reason,closed_at)
                VALUES(OLD.wid,coalesce(item.attempt_id,gen_random_uuid()),OLD.connector_id,item.state,why,
                       floor(extract(epoch FROM clock_timestamp())*1000)::bigint);
            END LOOP;
        END IF;
    END IF;
    IF TG_OP='DELETE' THEN RETURN OLD; END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER wecom_retire BEFORE UPDATE OF bot_id,connection OR DELETE ON app.personal_wecom_apps
 FOR EACH ROW EXECUTE FUNCTION app.wecom_retire();

ALTER TABLE app.wecom_releases ADD COLUMN failures integer NOT NULL DEFAULT 0;
CREATE INDEX wecom_release_bot ON app.wecom_releases(wid,wecom_bot_id);
