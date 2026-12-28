import { channelOrigin } from '../../../personal-os/channel-tasks.ts';
// Match the answer scan in wecom/module.ts. Keep a durable placeholder:
// deleting the old outbound row would make the scan send the answer again.
const candidates = `WITH candidates AS (
 SELECT a.id FROM personal_wecom_task_origins o JOIN personal_wecom_apps w ON w.connector_id=o.connector_id
 AND w.bot_id=o.bot_id AND w.receiver_generation=o.receiver_generation JOIN agent_messages a ON a.task_id=o.task_id
 WHERE (a.role='assistant' AND a.kind='message' AND a.source_key LIKE 'answer:%') OR (a.role='system' AND a.kind='error')
 UNION SELECT a.id FROM agent_job_reports r JOIN agent_messages a ON a.id=r.message_id AND a.task_id=r.task_id
 AND a.source_key='job-report:'||r.id WHERE a.role IN ('assistant','system'))
 SELECT a.id,a.task_id FROM candidates p JOIN agent_messages a ON a.id=p.id
 LEFT JOIN conversations c ON c.id=a.conversation_id
 WHERE a.deleted_at IS NULL AND (a.conversation_id IS NULL OR c.status!='deleted')
 AND NOT EXISTS(SELECT 1 FROM memory_forgotten_tasks WHERE task_id=a.task_id)
 AND NOT EXISTS(SELECT 1 FROM personal_wecom_outbound x WHERE x.answer_id=a.id AND
 (x.state='unknown' OR (x.state='sent' AND x.source_key='answer:'||a.id)))`;

export function* unguardedAnswers(s) {
  for (const answer of s.all(candidates)) {
    const origin=channelOrigin(s,answer.task_id,id=>s.get('SELECT * FROM personal_wecom_task_origins WHERE task_id=?',id));
    if (!origin?.connector_id) continue;
    const app=s.get('SELECT wecom_bot_id FROM personal_wecom_apps WHERE connector_id=? AND bot_id=? AND receiver_generation=?',
      origin.connector_id,origin.bot_id,origin.receiver_generation);
    if (app) yield {id:answer.id,wecom_bot_id:app.wecom_bot_id,chat_id:origin.chat_id};
  }
}

export function channels(s, at) {
  s.run("UPDATE login_transactions SET status='expired',secret_ref=NULL,version=version+1 WHERE status='pending'");
  s.run("UPDATE identity_provider SET connected=0,external_identity_id=NULL WHERE external_identity_id IN (SELECT id FROM external_identities WHERE status='revoked')");
  s.run("UPDATE device_enrollments SET status='expired',version=version+1 WHERE status IN ('pending','approved')");
  s.run("UPDATE user_sessions SET revoked_at=?,version=version+1 WHERE revoked_at IS NULL AND external_identity_id IN (SELECT id FROM external_identities WHERE status='revoked')",at);
  s.run("UPDATE devices SET status='revoked',revoked_at=?,version=version+1 WHERE status!='revoked' AND session_id IN (SELECT id FROM user_sessions WHERE revoked_at IS NOT NULL)",at);
  s.run("UPDATE device_credentials SET status='revoked' WHERE status='active' AND device_id NOT IN (SELECT id FROM devices WHERE status='bound')");
  s.run("UPDATE device_local_grants SET status='revoked' WHERE status='active' AND device_id NOT IN (SELECT id FROM devices WHERE status='bound')");
  s.run(`UPDATE device_grants SET status='revoked',version=version+1 WHERE status='active' AND
    (bot_id NOT IN (SELECT id FROM bots WHERE status='active') OR NOT EXISTS(SELECT 1 FROM device_local_grants l
      WHERE l.device_id=device_grants.device_id AND l.local_grant_id=device_grants.local_grant_id AND l.status='active'))`);
  s.run("DELETE FROM apns_devices WHERE session_id NOT IN (SELECT id FROM user_sessions WHERE revoked_at IS NULL AND expires_at>?)",at);
  s.run("UPDATE apns_devices SET activity_token=NULL,activity_hash=NULL WHERE activity_token IS NOT NULL OR activity_hash IS NOT NULL");
  s.run("UPDATE external_bot_pairing_codes SET status='expired' WHERE status='pending'");
  s.run(`UPDATE external_bots SET wake_status='disabled',token_hash=lower(hex(randomblob(32))),signal_key_hash=NULL,
    linked_device_id=NULL,wake_secret_enc=NULL,pending_secret_enc=NULL WHERE bot_id IN (SELECT id FROM bots WHERE status='deleted')`);
  for (const table of ['personal_feishu_apps','personal_wecom_apps']) {
    s.run(`UPDATE personal_connectors SET enabled=0,version=version+1 WHERE enabled=1 AND id IN
       (SELECT connector_id FROM ${table} WHERE bot_id NOT IN (SELECT id FROM bots WHERE status='active'))`);
    s.run(`UPDATE ${table} SET connection='disabled',bind_code=NULL,bind_expires_at=NULL
       WHERE connector_id NOT IN (SELECT id FROM personal_connectors WHERE enabled=1)`);
  }
  s.run("UPDATE personal_connector_monitors SET enabled=0 WHERE bot_id NOT IN (SELECT id FROM bots WHERE status='active')");
  // Stock report ingestion reads subscriptions even without a live socket.
  for (const table of ['feishu_destinations','feishu_subscriptions']) {
    s.run(`UPDATE ${table} SET enabled=0,version=version+1 WHERE enabled=1 AND app_id IN
      (SELECT a.app_id FROM personal_feishu_apps a JOIN personal_connectors c ON c.id=a.connector_id WHERE c.enabled=0)`);
  }
  s.run("UPDATE personal_feishu_apps SET profile_status='error' WHERE profile_status IN ('pending','sending','unknown')");
  s.run("UPDATE feishu_router_inbox SET payload='{}',state=CASE WHEN state='pending' THEN 'ignored' ELSE state END");
  s.run("UPDATE personal_feishu_messages SET state='ignored',payload=CASE WHEN state='parked' THEN '{}' END WHERE state IN ('pending','retry','parked')");
  s.run("DELETE FROM feishu_chat_history");
  s.run("UPDATE feishu_delivery_parts SET state=CASE WHEN state IN ('sending','unknown') OR attempts>0 OR first_post_at IS NOT NULL THEN 'needs_reconciliation' ELSE 'cancelled' END WHERE state IN ('sending','pending','unknown')");
  s.run("DELETE FROM feishu_reply_waiting");
  s.run(`INSERT INTO feishu_reply_cursors(bot_id,seq)
    SELECT b.id,coalesce(max(m.seq),0) FROM bots b LEFT JOIN agent_messages m ON m.bot_id=b.id GROUP BY b.id
    ON CONFLICT(bot_id) DO UPDATE SET seq=excluded.seq`);
  s.run("UPDATE personal_wecom_messages SET state='failed',lease_token=NULL,lease_until=NULL WHERE state='processing'");
  s.run("UPDATE personal_wecom_outbound SET state='unknown',retry_at=NULL WHERE state IN ('sending','retry')");
  for (const row of unguardedAnswers(s)) {
    s.run(`INSERT INTO personal_wecom_outbound(source_key,wecom_bot_id,chat_id,answer_id,created_at,state)
      VALUES(?,?,?,?,?,'unknown') ON CONFLICT(source_key) DO UPDATE SET state='unknown',retry_at=NULL,answer_id=excluded.answer_id`,
      'answer:'+row.id,row.wecom_bot_id,row.chat_id ?? '',row.id,at);
  }
}
