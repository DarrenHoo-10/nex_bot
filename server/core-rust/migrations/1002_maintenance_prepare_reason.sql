ALTER TABLE app.maintenance_runs
  DROP CONSTRAINT maintenance_runs_reason_check,
  ADD CONSTRAINT maintenance_runs_reason_check CHECK (reason IN ('digest', 'budget', 'prepare'));
