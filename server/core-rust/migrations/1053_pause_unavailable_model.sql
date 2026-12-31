-- A paused run keeps its original task selection. NULL means there is no
-- model pause. The empty string denotes a legacy selection without a pin.
ALTER TABLE app.runtime_maintenance_due ADD COLUMN paused_connection text;
CREATE INDEX runtime_maintenance_paused_connection
  ON app.runtime_maintenance_due(wid, paused_connection)
  WHERE paused_connection IS NOT NULL;
