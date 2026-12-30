-- A durable local disposition belongs to this exact lease. Expiring its
-- deadline fences new effects and reuses runtime_deadline + the bounded
-- expire queue. Cancellation/erasure deletes the marker with the lease.
ALTER TABLE app.run_lease ADD COLUMN completion_code text;
