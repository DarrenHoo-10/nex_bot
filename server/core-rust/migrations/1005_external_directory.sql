-- D22 publishes only digests, through the existing D02 transactional queue.
ALTER TABLE app.identity_callbacks DROP CONSTRAINT identity_callbacks_kind_check;
ALTER TABLE app.identity_callbacks ADD CONSTRAINT identity_callbacks_kind_check
  CHECK(kind IN ('github','google_oauth','github_oauth','ext','signal','ext_pair'));
