-- Separate a known unsent attempt from the read-only reconciliation queue.
ALTER TABLE app.cli_team_effects ADD COLUMN retry_device text;
CREATE INDEX team_waiting_device ON app.cli_team_effects(wid,retry_device,due_ms)
 WHERE retry_device IS NOT NULL;
CREATE INDEX team_legacy_transient ON app.cli_team_mail(wid,run_id,seq)
 WHERE status='held' AND hold_reason IN ('device_offline','syncing','busy','denied')
 AND read_at IS NULL AND outbox_id IS NULL AND delivered_at IS NULL;
