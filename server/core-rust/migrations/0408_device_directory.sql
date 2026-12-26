-- D04 scans only its own pending work, including after a worker restart.
CREATE INDEX device_directory_unknown ON app.outbox(wid,effect_key)
 WHERE kind='device.directory' AND state='unknown';
CREATE INDEX device_directory_ready ON app.outbox(wid,due_at,effect_key)
 WHERE kind='device.directory' AND state='ready';
