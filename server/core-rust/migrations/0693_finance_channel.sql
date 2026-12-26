-- The old owner is the only safe target for a same-version fencing request.
-- A confirmed outcome stays pending until Core has resumed reception.
ALTER TABLE app.finance_receipts
  ADD COLUMN previous_owner text CHECK(previous_owner IN ('core','stock','paused')),
  ADD COLUMN resume_reason text CHECK(resume_reason IN ('sent','unsent','not_applied','cancelled'));
