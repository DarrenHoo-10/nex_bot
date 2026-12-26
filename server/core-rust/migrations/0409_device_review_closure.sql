-- D04. No operation is replayed when an owner removes a device.
CREATE INDEX device_grants_active ON app.device_grants(wid,device_id)
  WHERE status='active';
CREATE INDEX device_calls_unknown ON app.device_calls(wid,device_id,created_at,id)
  WHERE status='unknown';
ALTER TABLE app.device_receipt_reviews DROP CONSTRAINT device_receipt_reviews_decision_check;
ALTER TABLE app.device_receipt_reviews ADD CHECK(decision IN
  ('confirmed_not_executed','confirmed_stopped','closed_unknown','matched_receipt'));

-- The existing guard requires a matching audited decision in the same
-- transaction. Restrict the extra terminal outcome to the two D04 keys.
ALTER TABLE control.effect_decision DROP CONSTRAINT effect_decision_decision_check;
ALTER TABLE control.effect_decision ADD CHECK(
  decision IN ('sent','failed','ready') OR
  (decision='cancelled' AND actor='device-closed-unknown' AND receipt_ref IS NULL
    AND effect_key ~ '^(11:device[.]call|13:device[.]cancel)[0-9]+:'));

-- Late evidence cannot change a closed decision. Deduplicate retransmissions
-- and store no device output, user-entered evidence or credential material.
CREATE TABLE app.device_late_receipts(
  wid uuid,call_id text,wire_hash text CHECK(length(wire_hash)=64),
  received_at bigint NOT NULL,PRIMARY KEY(wid,call_id,wire_hash),
  FOREIGN KEY(wid,call_id) REFERENCES app.device_receipt_reviews(wid,call_id) ON DELETE CASCADE
);
SELECT control.protect('app.device_late_receipts');
SELECT control.guard('app.device_late_receipts');
CREATE TRIGGER device_late_receipt_immutable BEFORE UPDATE ON app.device_late_receipts
 FOR EACH ROW EXECUTE FUNCTION app.immutable();
