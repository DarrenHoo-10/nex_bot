import { count } from './rows.mjs';

// Reconstruct the legacy restart scans independently from the writer.
const routineReports=`SELECT t.id FROM agent_task_links l JOIN tasks t ON t.id=l.task_id
 WHERE l.origin='routine' AND t.ended_at IS NOT NULL
 AND t.id NOT IN (SELECT task_id FROM memory_forgotten_tasks)
 AND NOT EXISTS(SELECT 1 FROM agent_messages m WHERE m.task_id=t.id AND
   (m.source_key LIKE 'answer:%' OR m.source_key LIKE 'error:%' OR m.source_key='routine-report:'||t.id))
 AND NOT EXISTS(SELECT 1 FROM routine_occurrences o WHERE o.task_id=t.id AND
   (o.status IN ('skipped','retrying','pending','running') OR (o.status='cancelled' AND t.status<>'cancelled')))
 AND NOT EXISTS(SELECT 1 FROM routine_occurrences o JOIN routine_occurrence_attempts a ON a.occurrence_id=o.id
   WHERE a.task_id=t.id AND (o.task_id<>t.id OR o.status IN ('skipped','retrying','pending','running')))`;
const blockedJobs=`SELECT j.id FROM agent_jobs j WHERE j.stopped_at IS NULL AND
   (SELECT state='blocked' AND waiting_for IS NOT NULL FROM agent_job_reports
    WHERE job_id=j.id ORDER BY created_at DESC,rowid DESC LIMIT 1)`;
const recoveredDispatch=`SELECT d.id FROM cli_team_dispatches d WHERE
   d.start_op_id IN (SELECT id FROM cli_agent_ops WHERE status IN ('succeeded','failed')) AND
   (d.status='unknown' OR (d.status='stopped' AND EXISTS(SELECT 1 FROM cli_team_workers w
     WHERE w.id=d.worker_id AND w.session_key IS NULL)))`;
const groupRuns=`SELECT r.id FROM cli_team_runs r WHERE r.status IN ('active','paused') AND EXISTS(
   SELECT 1 FROM bot_cli_dispatches d,json_each(d.team_runs_json) e WHERE d.group_id IS NOT NULL
   AND d.status='cancelled' AND json_extract(e.value,'$.id')=r.id)`;
const recoveredMail=`SELECT m.id FROM cli_team_mail m JOIN cli_team_runs r ON r.id=m.run_id
   WHERE m.status='queued' OR (m.status='held' AND m.hold_reason='uncertain' AND m.outbox_id IS NOT NULL)
   OR (m.status='read' AND r.status IN ('active','paused') AND coalesce(m.hold_reason,'uncertain')='uncertain'
     AND EXISTS (SELECT 1 FROM cli_agent_outbox o JOIN cli_agent_workbench b ON b.id=o.workbench_id
       WHERE b.deleted_at IS NULL AND o.session_key=b.session_key AND o.id=coalesce(m.outbox_id,
         (SELECT outbox_id FROM cli_agent_send_requests WHERE request_id=m.delivery_request_id))
       AND (o.request_id LIKE 'team-%mail:%' OR o.request_id LIKE 'team-steer:%')
       AND (m.delivered_at IS NULL OR m.hold_reason='uncertain' OR o.status IN ('pending','claimed','uncertain','failed'))))`;
const unguardedAnswers=`WITH RECURSIVE
  answer(id,task) AS (
    SELECT a.id,a.task_id FROM agent_messages a LEFT JOIN conversations c ON c.id=a.conversation_id
      WHERE a.deleted_at IS NULL AND (a.conversation_id IS NULL OR c.status<>'deleted')
      AND a.task_id NOT IN (SELECT task_id FROM memory_forgotten_tasks)
      AND NOT EXISTS(SELECT 1 FROM personal_wecom_outbound o WHERE o.answer_id=a.id
        AND (o.state='unknown' OR (o.state='sent' AND o.source_key='answer:'||a.id)))
      AND ((EXISTS (SELECT 1 FROM agent_job_reports r WHERE r.task_id=a.task_id AND r.message_id=a.id
        AND a.source_key='job-report:'||r.id) AND a.role IN ('assistant','system')) OR
        (a.task_id IN (SELECT task_id FROM personal_wecom_task_origins) AND
        ((a.role='assistant' AND a.kind='message' AND a.source_key LIKE 'answer:%') OR (a.role='system' AND a.kind='error'))))),
  parents(child,parent) AS (
    SELECT child_task_id,parent_task_id FROM a2a_messages UNION SELECT child_task_id,root_task_id FROM a2a_messages
    UNION SELECT t.id,j.origin_task_id FROM tasks t JOIN agent_jobs j ON t.conversation_id=j.conversation_id),
  inherited(id,task) AS (SELECT * FROM answer UNION
    SELECT i.id,p.parent FROM inherited i JOIN parents p ON p.child=i.task
    WHERE NOT EXISTS (SELECT 1 FROM personal_wecom_task_origins o WHERE o.task_id=i.task))
  SELECT DISTINCT i.id FROM inherited i JOIN personal_wecom_task_origins o ON o.task_id=i.task
    JOIN personal_wecom_apps w ON w.connector_id=o.connector_id AND w.bot_id=o.bot_id
      AND w.receiver_generation=o.receiver_generation`;

const pending = {
  tasks:"ended_at IS NULL OR status NOT IN ('succeeded','failed','cancelled')",
  agent_inboxes:'active_task_id IS NOT NULL',
  task_runs:"ended_at IS NULL OR status IN ('active','waiting')",
  maintenance_runs:'ended_at IS NULL',
  runtime_sessions:"status='active'",
  tool_calls:"status IN ('proposed','awaiting_approval','ready','executing')",
  approvals:"status IN ('pending','approved')",
  device_calls:"status IN ('queued','delivered','running')",
  runtime_input_deliveries:"status IN ('pending','applied')",
  runtime_deliveries:"status='pending'",
  model_invocations:"status IN ('prepared','in_flight')",
  agent_topic_inputs:"status='pending'",
  a2a_messages:"status IN ('queued','running')",
  routine_occurrences:"status IN ('pending','running','retrying') OR (status='skipped' AND retry_at IS NOT NULL)",
  routine_occurrence_attempts:"status='running'",
  job_splits:'merged_at IS NULL AND stopped_at IS NULL',
  cli_team_runs:"status='active'",
  cli_team_tasks:"status IN ('waiting','ready','running')",
  cli_team_dispatches:"status IN ('starting','running')",
  cli_team_reviews:"action IS NOT NULL OR pending_phase IS NOT NULL OR phase NOT IN ('accepted','failed','cancelled')",
  cli_team_mail:"status IN ('pending','queued') OR (status='held' AND outbox_id IS NOT NULL)",
  cli_team_call_receipts:"status='in_progress'",
  cli_agent_ops:"status='sent'",
  cli_agent_spans:'ended_at IS NULL',
  cli_agent_requests:"status='pending'",
  cli_agent_supervision_actions:"status='pending'",
  cli_agent_outbox:"status IN ('pending','claimed') OR (status='uncertain' AND op_id IS NULL)",
  cli_agent_workbench:'deleted_at IS NULL AND pending_handoff_json IS NOT NULL',
  cli_agent_abandoned_starts:"stopped=0 AND (session_key IS NOT NULL OR op_id IN (SELECT id FROM cli_agent_ops WHERE status='succeeded'))",
  bot_cli_dispatches:"status IN ('running','reviewing','needs_user')",
  vault_wakeups:"status='pending'",
  vault_requests:"status='pending'",
  external_bot_delegations:'closed_at IS NULL',
  group_deliveries:"status IN ('queued','running','waiting')",
  group_messages:'return_pending<>0',
  group_dispatch_waits:'1',
  bot_lifecycle_operations:"phase!='done'",
  bot_lifecycle_objects:'1',
  pending_attachment_deletions:'1',
  group_projection_cleanup:'1',
  login_transactions:"status='pending'",
  device_enrollments:"status IN ('pending','approved')",
  identity_provider:"connected=1 AND external_identity_id NOT IN (SELECT id FROM external_identities WHERE status='active')",
  feishu_router_inbox:"state='pending' OR payload<>'{}'",
  personal_feishu_messages:"state IN ('pending','retry','parked')",
  personal_feishu_apps:"profile_status IN ('pending','sending','unknown')",
  feishu_delivery_parts:"state IN ('pending','sending','unknown')",
  feishu_reply_waiting:'1',
  personal_wecom_outbound:"state IN ('sending','retry')",
  memory_forget_rules:"status<>'completed'",
  memory_privacy_maintenance:'active<>0',
};

const jobReports = `SELECT t.id FROM tasks t JOIN agent_task_links l ON l.task_id=t.id
  JOIN agent_jobs j ON j.conversation_id=t.conversation_id WHERE l.origin='job'
  AND j.bot_id NOT IN (SELECT id FROM bots WHERE status='deleted') AND t.ended_at IS NOT NULL
  AND NOT EXISTS(SELECT 1 FROM memory_forgotten_tasks f WHERE f.task_id=t.id)
  AND ((t.status IN ('succeeded','failed') AND NOT EXISTS(SELECT 1 FROM agent_job_reports r WHERE r.task_id=t.id
      AND (r.message_id IS NOT NULL OR (r.state='dropped' AND j.todo_id IS NULL))))
  OR (t.status='cancelled' AND j.stopped_at IS NULL AND t.id=(SELECT id FROM tasks WHERE conversation_id=t.conversation_id ORDER BY created_at DESC,rowid DESC LIMIT 1)))`;

export function queues(s, at, report, result, occurrences) {
  const zero=(name,sql,...args)=>{result[name]=count(s,sql,...args);};
  zero('routineReports',routineReports);
  zero('blockedJobs',blockedJobs);
  zero('jobReports',jobReports);
  zero('dispatchResults',recoveredDispatch);
  zero('readMail',recoveredMail);
  zero('groupRuns',groupRuns);
  zero('activity','SELECT 1 FROM apns_devices WHERE activity_token IS NOT NULL OR activity_hash IS NOT NULL');
  zero('pushSession','SELECT 1 FROM apns_devices WHERE session_id NOT IN (SELECT id FROM user_sessions WHERE revoked_at IS NULL AND expires_at>?)',at);
  zero('inactiveBot',`SELECT 1 FROM personal_feishu_apps a JOIN personal_connectors c ON c.id=a.connector_id
    LEFT JOIN bots b ON b.id=a.bot_id WHERE c.enabled=1 AND b.status IS NOT 'active'`);
  zero('disabledDelivery',`SELECT 1 FROM personal_feishu_apps a JOIN personal_connectors c ON c.id=a.connector_id
    WHERE c.enabled=0 AND (EXISTS(SELECT 1 FROM feishu_subscriptions f WHERE f.app_id=a.app_id AND f.enabled=1)
       OR EXISTS(SELECT 1 FROM feishu_destinations d WHERE d.app_id=a.app_id AND d.enabled=1))`);
  zero('feishuHistory','SELECT 1 FROM feishu_chat_history');
  zero('feishuCursor',`SELECT 1 FROM (SELECT bot_id,max(seq) latest FROM agent_messages GROUP BY bot_id) m
      LEFT JOIN feishu_reply_cursors c ON c.bot_id=m.bot_id WHERE c.seq IS NOT m.latest`);
  zero('wecomAnswers',unguardedAnswers);
  zero('matterPages',`SELECT 1 FROM matter_pages m LEFT JOIN memory_documents d ON d.id=m.document_id WHERE d.status IS NOT 'active'`);
  if (report.matterCacheCleared) zero('matterLookups','SELECT 1 FROM matter_lookups');
  zero('deletedInputs',`SELECT 1 FROM memory_forgotten_tasks f JOIN tasks t ON t.id=f.task_id WHERE t.objective!='[已遗忘]'`);
  zero('schedule',`WITH history AS (
      SELECT json_extract(value,'$.routine_id') id,max(json_extract(value,'$.scheduled_at')) last
      FROM json_each(?) GROUP BY 1)
    SELECT 1 FROM agent_routines r LEFT JOIN history h ON h.id=r.id WHERE r.enabled=1 AND r.deleted_at IS NULL
      AND (r.next_due_at IS NULL OR r.next_due_at<=max(?,coalesce(h.last,0)))`,JSON.stringify(occurrences??[]),at);
  zero('credentialOwner',`SELECT 1 FROM device_credentials c LEFT JOIN devices d ON d.id=c.device_id WHERE c.status='active' AND d.status IS NOT 'bound'`);
  for (const [name,condition] of Object.entries(pending)) zero('startup.'+name,'SELECT 1 FROM '+name+' WHERE '+condition);
}

export function checkReset(s, report) {
  const r=report.reset;
  if (!Number.isSafeInteger(r.seq) || !Number.isSafeInteger(r.privacy) ||
      r.seq!==r.base+1_000_000_000 || r.privacy!==r.privacyBase+1_000_000) return 1;
  return Number(!s.get(`SELECT 1 FROM sync_state WHERE id=1
    AND (SELECT count(*) FROM sync_events)=1 AND EXISTS(SELECT 1 FROM sync_events WHERE seq=? AND kind='state')
    AND (SELECT count(*) FROM sqlite_sequence WHERE name='sync_events')=1
    AND (SELECT seq FROM sqlite_sequence WHERE name='sync_events')=?`,r.seq,r.seq));
}
