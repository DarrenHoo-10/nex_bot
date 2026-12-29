-- The dispatch itself owns the pending read. No prompt or result bytes are
-- copied into the queue. A new send invalidates the old (id, sent_at) pair.
ALTER TABLE app.bot_cli_dispatches
  ADD COLUMN pending_result_turn bigint,
  ADD COLUMN pending_result_end bigint,
  ADD COLUMN pending_result_sent bigint,
  ADD COLUMN pending_result_due bigint;
CREATE INDEX bot_dispatch_turn_due ON app.bot_cli_dispatches(wid,pending_result_due,id)
 WHERE status='running' AND pending_result_due IS NOT NULL;
