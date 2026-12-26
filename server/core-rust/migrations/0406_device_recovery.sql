-- Failed per-call callbacks must not monopolize the recovery batch.
ALTER TABLE app.device_calls ADD COLUMN recovery_after bigint NOT NULL DEFAULT 0;
CREATE INDEX device_call_recovery ON app.device_calls(wid,recovery_after,deadline_at,id)
 WHERE status IN ('delivered','running');
CREATE INDEX device_pair_expiry ON app.device_pair_codes(wid,expires_at,digest);
CREATE INDEX device_dispatch_task ON app.device_dispatch(wid,task_id,device_id,id);
CREATE INDEX device_directory_order ON app.devices(wid,workspace_id,owner_user_id,created_at,id);
