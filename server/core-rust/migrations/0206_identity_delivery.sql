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
