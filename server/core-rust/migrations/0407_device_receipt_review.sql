-- A late cross-cut receipt is evidence, never permission to settle a task.
-- Keep only the identifiers and hashes needed for an owner's decision.
CREATE TABLE app.device_receipt_reviews(
  wid uuid,call_id text,device_id text NOT NULL,argument_hash text NOT NULL,
  source_cut uuid NOT NULL,source_epoch bigint NOT NULL,
  wire_hash text,recorded_at bigint NOT NULL,
  decision text CHECK(decision IN ('confirmed_not_executed','confirmed_stopped')),
  reviewer_hash text,evidence_hash text,resolved_at bigint,
  PRIMARY KEY(wid,call_id),
  FOREIGN KEY(wid,call_id) REFERENCES app.device_calls(wid,id) ON DELETE CASCADE,
  FOREIGN KEY(wid,device_id) REFERENCES app.devices(wid,id) ON DELETE CASCADE,
  CHECK((resolved_at IS NULL)=(decision IS NULL))
);
SELECT control.protect('app.device_receipt_reviews');
SELECT control.guard('app.device_receipt_reviews');
CREATE INDEX device_review_pending ON app.device_receipt_reviews(wid,recorded_at,call_id) WHERE decision IS NULL;
CREATE TRIGGER device_review_state AFTER INSERT OR UPDATE OR DELETE ON app.device_receipt_reviews
 FOR EACH ROW EXECUTE FUNCTION app.state_event();
