import { nextDaily } from '../../../personal-os/routines.ts';

// Keep the old recovery predicates intact, including cancelled tasks and
// superseded attempts. A run may have finished before its report was posted.
export const routineReports = `SELECT t.id FROM tasks t
 JOIN agent_task_links l ON l.task_id=t.id
 WHERE l.origin='routine' AND t.ended_at IS NOT NULL
 AND NOT EXISTS(SELECT 1 FROM routine_occurrences o WHERE o.task_id=t.id AND (o.status IN ('pending','running','retrying','skipped') OR (o.status='cancelled' AND t.status!='cancelled')))
 AND NOT EXISTS(SELECT 1 FROM routine_occurrence_attempts a JOIN routine_occurrences o ON o.id=a.occurrence_id WHERE a.task_id=t.id AND (o.task_id!=t.id OR o.status IN ('pending','running','retrying','skipped')))
 AND NOT EXISTS(SELECT 1 FROM memory_forgotten_tasks f WHERE f.task_id=t.id)
 AND NOT EXISTS(SELECT 1 FROM agent_messages m WHERE m.task_id=t.id AND (m.source_key='routine-report:'||t.id OR m.source_key LIKE 'answer:%' OR m.source_key LIKE 'error:%'))`;
export const blockedJobs = `SELECT j.id FROM agent_job_reports r JOIN agent_jobs j ON j.id=r.job_id
 WHERE j.stopped_at IS NULL AND r.state='blocked' AND r.waiting_for IS NOT NULL
 AND r.id=(SELECT id FROM agent_job_reports WHERE job_id=j.id ORDER BY created_at DESC,rowid DESC LIMIT 1)`;
export const recoveredDispatch = `SELECT d.id FROM cli_team_dispatches d JOIN cli_team_workers w ON w.id=d.worker_id
 JOIN cli_agent_ops o ON o.id=d.start_op_id
 WHERE (d.status='unknown' OR (d.status='stopped' AND w.session_key IS NULL)) AND o.status IN ('succeeded','failed')`;
export const recoveredMail = `SELECT m.id FROM cli_team_mail m JOIN cli_team_runs r ON r.id=m.run_id
 WHERE (m.status!='read' OR r.status IN ('active','paused')) AND (
 m.status='queued' OR (m.status='held' AND m.hold_reason='uncertain' AND m.outbox_id IS NOT NULL)
 OR (m.status='read' AND (m.hold_reason IS NULL OR m.hold_reason='uncertain')
 AND (m.outbox_id IS NOT NULL OR m.delivery_request_id IS NOT NULL)
 AND EXISTS (SELECT 1 FROM cli_agent_outbox o
 JOIN cli_agent_workbench b ON b.id=o.workbench_id AND b.deleted_at IS NULL AND b.session_key=o.session_key
 WHERE o.id=COALESCE(m.outbox_id,(SELECT outbox_id FROM cli_agent_send_requests WHERE request_id=m.delivery_request_id))
 AND (o.request_id LIKE 'team-mail:%' OR o.request_id LIKE 'team-steer:%')
 AND (o.status IN ('pending','claimed','uncertain','failed') OR m.delivered_at IS NULL OR m.hold_reason='uncertain'))))`;
export const groupRuns = `SELECT r.id FROM bot_cli_dispatches d JOIN json_each(d.team_runs_json) j
 JOIN cli_team_runs r ON r.id=json_extract(j.value,'$.id')
 WHERE d.group_id IS NOT NULL AND d.status='cancelled' AND r.status IN ('active','paused')`;

function reschedule(s, at, evidence) {
  const seen = new Map();
  for (const row of evidence.routine_occurrences ?? []) {
    if (Number.isSafeInteger(row.scheduled_at)) seen.set(row.routine_id, Math.max(seen.get(row.routine_id) ?? 0, row.scheduled_at));
  }
  for (const r of s.all("SELECT * FROM agent_routines WHERE enabled=1 AND deleted_at IS NULL")) {
    const after = Math.max(at, seen.get(r.id) ?? 0);
    if (r.next_due_at > after) continue;
    let due = null;
    if (r.schedule_kind === 'daily') due = nextDaily(r.local_time, r.time_zone, after);
    if (r.schedule_kind === 'interval') due = r.next_due_at + (Math.floor((after - r.next_due_at) / r.interval_ms) + 1) * r.interval_ms;
    if (due !== null && (!Number.isSafeInteger(due) || due <= after)) throw Error('schedule');
    s.run('UPDATE agent_routines SET enabled=?,next_due_at=?,version=version+1 WHERE id=?', Number(due !== null), due, r.id);
  }
  s.run(`UPDATE routine_occurrences SET status='skipped',retry_at=NULL,finished_at=?,reason='切回时跳过'
    WHERE status IN ('pending','retrying','running')`, at);
  s.run("UPDATE routine_occurrence_attempts SET status='skipped',finished_at=? WHERE status='running'", at);
  for (const {id} of s.all(routineReports)) {
    s.run(`UPDATE routine_occurrences SET status='skipped',retry_at=NULL,finished_at=coalesce(finished_at,?)
       WHERE task_id=? OR id IN (SELECT occurrence_id FROM routine_occurrence_attempts WHERE task_id=?)`, at, id, id);
  }
}

// Do this after importing operation outcomes. Paused teams are also scanned
// by recover() and by the device reconnect handler.
function teams(s, at) {
  s.run("UPDATE bot_cli_dispatches SET status='cancelled',updated_at=? WHERE status IN ('running','reviewing','needs_user')", at);
  for (const {id} of s.all(groupRuns)) {
    s.run("UPDATE cli_team_runs SET status='cancelled',updated_at=?,finished_at=? WHERE id=?", at, at, id);
  }
  s.run("UPDATE cli_team_runs SET status='paused',updated_at=? WHERE status='active'", at);
  s.run("UPDATE cli_team_tasks SET status=CASE status WHEN 'running' THEN 'blocked' ELSE 'cancelled' END,updated_at=? WHERE status IN ('waiting','ready','running')", at);
  s.run("UPDATE cli_team_reviews SET action=NULL,pending_phase=NULL,phase='cancelled',updated_at=? WHERE phase NOT IN ('accepted','failed','cancelled') OR action IS NOT NULL OR pending_phase IS NOT NULL", at);
  s.run("UPDATE cli_team_dispatches SET status='unknown',updated_at=? WHERE status IN ('starting','running')", at);
  for (const {id} of s.all(recoveredDispatch)) {
    const op = s.get(`SELECT o.status,o.session_key,d.worker_id,w.session_key AS current_key
      FROM cli_team_dispatches d JOIN cli_team_workers w ON w.id=d.worker_id
      JOIN cli_agent_ops o ON o.id=d.start_op_id AND o.device_id=w.device_id WHERE d.id=?`, id);
    if (!op || (op.session_key && op.current_key && op.session_key !== op.current_key)) throw Error('dispatch owner');
    if (op.status === 'succeeded' && op.session_key && !op.current_key) {
      s.run("UPDATE cli_team_workers SET session_key=?,updated_at=? WHERE id=?", op.session_key, at, op.worker_id);
    }
    // A completed start without a session cannot be stopped by the old
    // handler. Preserve its op in cli_agent_ops and unlink that wake-up.
    const unlink = op.status === 'succeeded' && !op.session_key && !op.current_key;
    s.run(`UPDATE cli_team_dispatches SET status=?,settled_at=coalesce(settled_at,?),updated_at=?,
      start_op_id=CASE WHEN ? THEN NULL ELSE start_op_id END WHERE id=?`,
      op.status === 'failed' ? 'failed' : 'stopped', at, at, Number(unlink), id);
  }
  s.run(`UPDATE cli_team_mail SET status='read',hold_reason='withdrawn',read_at=coalesce(read_at,?),
    outbox_id=NULL,delivery_request_id=NULL WHERE status IN ('pending','queued','held') OR id IN (${recoveredMail})`, at);
  s.run(`UPDATE cli_agent_outbox SET status=CASE WHEN status='pending' OR op_id IS NULL THEN 'withdrawn' ELSE 'uncertain' END,
    updated_at=?,version=version+1 WHERE status IN ('pending','claimed') OR (status='uncertain' AND op_id IS NULL)`, at);
  s.run("UPDATE cli_team_call_receipts SET status='unknown',updated_at=? WHERE status='in_progress'", at);
  s.run("UPDATE cli_agent_ops SET status='unknown',finished_at=? WHERE status='sent'", at);
  s.run('UPDATE cli_agent_abandoned_starts SET stopped=1 WHERE stopped=0');
  s.run("UPDATE cli_agent_spans SET ended_at=? WHERE ended_at IS NULL", at);
  s.run("UPDATE cli_agent_requests SET status='expired' WHERE status='pending'");
  s.run("UPDATE cli_agent_supervision_actions SET status='cancelled',finished_at=? WHERE status='pending'", at);
  s.run("UPDATE cli_agent_workbench SET pending_handoff_json=NULL WHERE pending_handoff_json IS NOT NULL");
  s.run("UPDATE cli_agent_queue_state SET pause_reason=NULL,paused=1 WHERE pause_reason='switching'");
}

export function settle(s, at, evidence) {
  // Legacy settle retries even stopped jobs unless a non-todo round has
  // been dropped. Never manufacture an assistant message or delivery id.
  for (const row of s.all(`SELECT j.id,t.id AS task FROM tasks t JOIN agent_task_links l ON l.task_id=t.id
    JOIN agent_jobs j ON j.conversation_id=t.conversation_id LEFT JOIN agent_job_reports r ON r.task_id=t.id
    WHERE l.origin='job' AND t.ended_at IS NOT NULL AND t.status IN ('succeeded','failed')
    AND r.message_id IS NULL AND (r.state IS NOT 'dropped' OR j.todo_id IS NOT NULL)`)) {
    s.run("UPDATE todos SET status='review',task_id=NULL,updated_at=?,version=version+1 WHERE task_id=? AND status='running'",at,row.task);
    s.run("UPDATE agent_jobs SET stopped_at=coalesce(stopped_at,?),todo_id=NULL WHERE id=?",at,row.id);
    s.run(`INSERT INTO agent_job_reports(id,job_id,task_id,state,summary,automatic,created_at)
        VALUES(?,?,?,'dropped','',1,?) ON CONFLICT(task_id) DO UPDATE SET state='dropped',question=NULL,waiting_for=NULL`,
        'return:'+row.task,row.id,row.task,at);
  }
  s.run(`UPDATE agent_jobs SET stopped_at=? WHERE stopped_at IS NULL AND
    (conversation_id IN (SELECT conversation_id FROM tasks WHERE ended_at IS NULL OR status='cancelled')
      OR id IN (${blockedJobs}))`, at);
  s.run("UPDATE job_splits SET stopped_at=? WHERE stopped_at IS NULL AND merged_at IS NULL", at);
  s.run(`UPDATE todos SET task_id=NULL,status='todo',version=version+1,updated_at=?
     WHERE status='running' AND task_id IN (SELECT id FROM tasks WHERE ended_at IS NULL)`, at);
  s.run(`UPDATE tasks SET status='cancelled',ended_at=?,result_summary='切回时结束',
     run_generation=run_generation+1,version=version+1 WHERE ended_at IS NULL`, at);
  s.run("UPDATE agent_inboxes SET active_task_id=NULL WHERE active_task_id IS NOT NULL");
  s.run("UPDATE task_runs SET status='interrupted',ended_at=?,version=version+1 WHERE ended_at IS NULL", at);
  s.run("UPDATE maintenance_runs SET status='interrupted',ended_at=? WHERE ended_at IS NULL", at);
  s.run("UPDATE runtime_sessions SET status='closed',version=version+1 WHERE status='active'");
  s.run("UPDATE runtime_input_deliveries SET status='discarded' WHERE status IN ('pending','applied')");
  s.run("UPDATE runtime_deliveries SET status='blocked' WHERE status='pending'");
  s.run("UPDATE approvals SET status='cancelled',version=version+1 WHERE status IN ('pending','approved')");
  s.run(`UPDATE tool_calls SET status=CASE WHEN status='executing' THEN 'unknown' ELSE 'cancelled' END,
    version=version+1 WHERE status IN ('proposed','awaiting_approval','ready','executing')`);
  s.run("UPDATE model_invocations SET status=CASE status WHEN 'prepared' THEN 'cancelled' ELSE 'unknown' END,finished_at=? WHERE status IN ('prepared','in_flight')", at);
  for (const table of ['assistant_usage','auto_approval_usage','cli_next_step_usage']) {
    s.run(`UPDATE ${table} SET status='unknown',finished_at=? WHERE status='running'`, at);
  }
  s.run("UPDATE device_calls SET status=CASE WHEN status='queued' AND delivery_count=0 THEN 'cancelled' ELSE 'unknown' END,version=version+1 WHERE status IN ('queued','delivered','running')");
  s.run("DELETE FROM device_resource_leases");
  s.run("UPDATE agent_topic_inputs SET status='cancelled' WHERE status='pending'");
  s.run("UPDATE a2a_messages SET status='cancelled',finished_at=? WHERE status IN ('queued','running')", at);
  s.run("UPDATE group_deliveries SET status='stopped' WHERE status IN ('queued','running','waiting')");
  s.run("UPDATE group_messages SET return_pending=0 WHERE return_pending<>0");
  s.run("DELETE FROM group_dispatch_waits");
  s.run("UPDATE external_bot_delegations SET closed_at=? WHERE closed_at IS NULL", at);
  s.run("UPDATE vault_requests SET status='expired',decided_at=? WHERE status='pending'", at);
  s.run("UPDATE vault_wakeups SET status='dead' WHERE status='pending'");
  reschedule(s, at, evidence);
  teams(s, at);
}
