-- Retry only the registration of a result, never the transport. The same
-- queue item can be claimed again without advancing its rejection count.
ALTER TABLE control.identity_effect
  ADD COLUMN dispatch_id uuid,
  ADD COLUMN dispatch_result text CHECK(dispatch_result IS NULL OR dispatch_id IS NOT NULL);
