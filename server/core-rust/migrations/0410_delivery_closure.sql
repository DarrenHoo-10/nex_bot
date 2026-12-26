-- Keep unknown distinct from "not executed". Only a narrowly scoped
-- cancellation can retire one of these non-replayable delivery keys.
DO $$
DECLARE old_name name;
BEGIN
 SELECT conname INTO STRICT old_name FROM pg_constraint
 WHERE conrelid='control.effect_decision'::regclass AND contype='c'
   AND pg_get_constraintdef(oid) LIKE '%device-closed-unknown%';
 EXECUTE format('ALTER TABLE control.effect_decision DROP CONSTRAINT %I', old_name);
END $$;
ALTER TABLE control.effect_decision ADD CONSTRAINT effect_decision_outcome CHECK(
  decision IN ('sent','failed','ready') OR
  (decision='cancelled' AND receipt_ref IS NULL AND (
    (actor='device-closed-unknown' AND effect_key ~ '^(11:device[.]call|13:device[.]cancel)[0-9]+:') OR
    (actor='device-superseded' AND effect_key ~ '^(11:device[.](wake|node)|13:device[.](rename|logout)|14:device[.]upgrade|16:device[.]collector)[0-9]+:') OR
    (actor='dictation-closed' AND effect_key ~ '^9:dictation[0-9]+:') OR
    (actor='push-expired' AND effect_key ~ '^4:push[0-9]+:')
  )));
CREATE INDEX delivery_unknown_scope ON app.outbox(wid,kind,payload_ref,effect_key)
 WHERE state='unknown' AND kind IN ('device.wake','device.upgrade','device.logout','device.rename','device.node','device.collector');
CREATE INDEX dictation_unknown_session ON app.outbox(wid,payload_ref,effect_key)
 WHERE state='unknown' AND kind LIKE 'dictation.%';
CREATE INDEX push_unknown_due ON app.outbox(wid,due_at,effect_key)
 WHERE state='unknown' AND kind='push';

CREATE TABLE app.device_directory_probe(
 wid uuid, effect_key text, attempt_id uuid NOT NULL, checks integer NOT NULL,
 next_check timestamptz NOT NULL, PRIMARY KEY(wid,effect_key),
 FOREIGN KEY(wid,effect_key) REFERENCES app.outbox ON DELETE CASCADE
);
SELECT control.protect('app.device_directory_probe');
SELECT control.guard('app.device_directory_probe');


-- When the receiver explicitly proves the command was not applied, make
-- subsequent delivery attempts back off even across a service restart.
CREATE FUNCTION app.directory_backoff() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 NEW.due_at:=clock_timestamp()+(1<<least(7,greatest(0,NEW.attempts-1)))*interval '1 second';
 RETURN NEW;
END $$;
CREATE TRIGGER directory_backoff BEFORE UPDATE OF state ON app.outbox FOR EACH ROW
 WHEN (NEW.kind='device.directory' AND OLD.state='unknown' AND NEW.state='ready')
 EXECUTE FUNCTION app.directory_backoff();
