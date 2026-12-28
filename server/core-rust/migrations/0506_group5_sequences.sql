-- Business inserts omit these columns. group_members.position is not here: it
-- counts within one group, and membership writes allocate it under the group lock.
SELECT control.attach_legacy_seq(format('app.%I',t)::regclass,col) FROM (VALUES
  ('vault_events','legacy_seq'),('approvals','legacy_seq'),('auto_approval_log','id'),('todo_events','id'),
  ('agent_routines','legacy_seq'),('routine_occurrences','legacy_seq'),
  ('agent_jobs','legacy_seq'),('agent_job_reports','legacy_seq'),
  ('job_splits','legacy_seq'),('job_archive_batches','legacy_seq'),
  ('group_messages','seq'),
  ('group_deliveries','legacy_seq'),('group_handoffs','legacy_seq'),
  ('group_files','legacy_seq'),('group_dispatch_waits','legacy_seq')
) AS x(t,col);
