-- Keep queue order independent of claim time, retry deadlines and textual
-- references. Superseding a callback creates a new position in the queue.
ALTER TABLE control.identity_effect
  ADD COLUMN queue_no bigint GENERATED ALWAYS AS IDENTITY,
  ADD COLUMN rejection text CHECK(rejection IN ('invalid','mismatch','too_large'));
ALTER TABLE app.identity_callbacks
  ADD COLUMN queue_no bigint GENERATED ALWAYS AS IDENTITY,
  ADD COLUMN rejection text CHECK(rejection IN ('invalid','mismatch','too_large'));

DROP INDEX control.identity_ready;
CREATE INDEX identity_ready ON control.identity_effect(wid,queue_no)
  WHERE state='ready' AND NOT paused;
-- Both legacy references are tuples whose first element is the destination.
-- Historical invalid payloads stay individually rejectable by the decoder.
ALTER TABLE control.identity_effect ADD COLUMN legacy_target uuid GENERATED ALWAYS AS (
  CASE WHEN kind IN ('legacy_logout','legacy_hold') AND ref IS JSON ARRAY THEN
    CASE WHEN (ref::jsonb->>0) ~* '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
         THEN (ref::jsonb->>0)::uuid END
  END
) STORED;
CREATE INDEX legacy_delivery_head ON control.identity_effect(wid,legacy_target,queue_no) INCLUDE(kind)
  WHERE legacy_target IS NOT NULL AND state IN ('ready','sending','unknown');
DROP INDEX app.identity_pending;
CREATE INDEX identity_pending ON app.identity_callbacks(wid,queue_no)
  WHERE pending AND failures<10;
-- Paused entries are absent from identity_pending. Include all pending
-- rows for status, targeted resume and restart recovery.
CREATE INDEX identity_callback_admin ON app.identity_callbacks(wid,queue_no)
  WHERE pending;

-- Before this migration a pause could be due entirely to connectivity.
-- Only the active, fenced job can re-open these rows on recovery. A new
-- rejection always carries a reason, so it survives every subsequent boot.
