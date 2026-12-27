-- Reconciliation is bounded per connection. A ready notification or a
-- matching late reply can wake parked work without re-sending the effect.
ALTER TABLE app.cli_environment_ops ADD COLUMN checks integer NOT NULL DEFAULT 0;
ALTER TABLE app.cli_environment_flows ADD COLUMN engine text;
CREATE INDEX cli_flow_socket ON app.cli_environment_flows(wid,device_id,socket,flow_id)
 WHERE NOT closed AND NOT terminal;
