import { legacyValue } from './schema.mjs';
import { retentionKey } from '../../../personal-os/call-retention.ts';
import { increment, relation, tableExists } from './rows.mjs';

// Dependency order. Never truncate or REPLACE a referenced table.
export const stateOrder = [
  'users','workspaces','memberships','external_identities','identity_provider','secrets',
  'user_sessions','client_sessions','client_invites','identity_revocations','login_transactions',
  'account_flags','deleted_subjects','user_preferences','devices','device_credentials','device_enrollments',
  'device_local_grants','device_grants','apns_devices','personal_connectors','personal_connector_monitors',
  'personal_connector_deliveries','stock_finance_bindings','stock_finance_sessions','stock_report_cursors',
  'stock_public_report_cursors','stock_history_cursors','external_bots','external_bot_pairing_codes',
  'external_bot_group_cursors','personal_wecom_apps','personal_wecom_messages','personal_wecom_task_origins',
  'personal_wecom_outbound','personal_feishu_apps','feishu_account_codes','feishu_account_bindings',
  'feishu_group_claims','feishu_group_members','feishu_destinations','feishu_subscriptions','feishu_group_settings',
  'feishu_jev_settings','personal_feishu_outbound','feishu_reply_cursors','feishu_task_actions',
  'device_calls','retired_call_keys','cli_team_call_receipts',
  'agent_approval_settings','agent_approval_rules','auto_approval_settings',
];

const disable = {
  user_sessions: 'revoked_at=coalesce(revoked_at,:at),version=version+1',
  identity_provider: 'connected=0,external_identity_id=NULL,version=version+1',
  external_identities: "status='revoked',revoked_at=coalesce(revoked_at,:at)",
  client_invites: 'consumed_at=coalesce(consumed_at,:at)',
  devices: "status='revoked',revoked_at=coalesce(revoked_at,:at),version=version+1",
  device_credentials: "status='revoked'",
  device_enrollments: "status=CASE WHEN status IN ('pending','approved') THEN 'expired' ELSE status END",
  device_local_grants: "status='revoked'",
  device_grants: "status='revoked',version=version+1",
  external_bot_pairing_codes: "status='expired'",
  external_bots: "token_hash=lower(hex(randomblob(32))),signal_key_hash=NULL,linked_device_id=NULL,wake_status='disabled',wake_secret_enc=NULL,pending_secret_enc=NULL",
  personal_connectors: 'enabled=0,credential=NULL,tools_json=\'[]\',version=version+1',
  personal_connector_monitors: 'enabled=0,secret_enc=NULL,version=version+1',
  personal_feishu_apps: "connection='disabled',user_token=NULL,bind_code=NULL,bind_expires_at=NULL",
  personal_wecom_apps: "connection='disabled',bind_code=NULL,bind_expires_at=NULL",
  feishu_account_codes: 'consumed_at=coalesce(consumed_at,:at)',
  feishu_account_bindings: 'enabled=0',
  agent_approval_settings: "mode='standard',version=version+1",
  auto_approval_settings: "enabled=0,script='',version=version+1",
  feishu_group_claims: 'enabled=0',
  feishu_destinations: 'enabled=0,version=version+1',
  feishu_subscriptions: 'enabled=0,version=version+1',
  feishu_group_settings: "trigger='never',in_group=0,version=version+1",
};
const removeMissing = new Set(['agent_approval_rules','account_flags','identity_revocations','client_sessions','apns_devices','stock_finance_sessions','stock_report_cursors',
  'stock_public_report_cursors','stock_history_cursors','feishu_group_members','feishu_account_bindings']);

function retire(s, rel, table, old, at) {
  if (removeMissing.has(table)) return rel.remove(old);
  if (table === 'secrets') {
    if (/^(identity-(session|login):|node-config$|host-node-pair$)/.test(old.id)) rel.remove(old);
    return;
  }
  if (table === 'stock_finance_bindings') {
    s.run('DELETE FROM stock_finance_sessions WHERE instance_id=?', old.instance_id);
    for (const t of ['stock_report_cursors','stock_public_report_cursors']) {
      if (tableExists(s,t)) s.run('DELETE FROM '+t+' WHERE instance_id=?',old.instance_id);
    }
    rel.remove(old);
    return;
  }
  if (!disable[table]) return;
  const set = disable[table].replace(':at','?');
  s.run('UPDATE '+rel.name+' SET '+set+' WHERE '+rel.where,...(set.includes('?')?[at]:[]),...rel.key(old));
  if (table==='personal_feishu_apps' || table==='personal_wecom_apps') {
    s.run("UPDATE personal_connectors SET enabled=0 WHERE id=?",old.connector_id);
  }
}

function receipt(s, row, proof, report) {
  const tool = s.get("SELECT argument_hash,target_id FROM tool_calls WHERE id=?", row.id);
  const argument = proof?.dispatch_hash ?? proof?.tool_hash;
  if (!argument) { increment(report.skipped,'device_calls'); return false; }
  if (proof.device_id!==row.device_id || (proof.tool_hash && proof.tool_hash!==argument)
      || (tool && (tool.target_id!==row.device_id || argument!==tool.argument_hash))) throw Error('device proof');
  const old = s.get("SELECT device_id,received_at,coalesce(wire_hash,result_hash) digest FROM device_calls WHERE id=?",row.id);
  const wire = row.wire_hash ?? row.result_hash;
  if (old && (old.device_id!==row.device_id || (old.received_at!=null && old.digest!==wire))) throw Error('device receipt');
  if (!old && row.received_at!=null && wire) {
    s.run("INSERT OR IGNORE INTO retired_call_keys(digest) VALUES(?)",retentionKey('receipt',row.device_id,row.id,argument,wire));
  }
  return !!tool;
}

function evidenceRows(s, evidence, report) {
  for (const table of ['cli_agent_ops','cli_agent_requests','cli_team_dispatches','feishu_delivery_parts','agent_inboxes']) {
    const rows=evidence[table] ?? [];
    if (!rows.length) continue;
    const rel=relation(s,table);
    for (const row of rows) {
      const old=rel.read(row);
      if (!old) { increment(report.skipped,table); continue; }
      if (table==='cli_agent_ops') {
        if (old.device_id!==row.device_id || old.op!==row.op) throw Error('operation owner');
        s.run("UPDATE cli_agent_ops SET status=?,session_key=?,finished_at=?,error_code=? WHERE id=?",
          row.status,row.session_key,row.finished_at,row.error_code,row.id);
      } else if (table==='cli_agent_requests') {
        if (old.session_key!==row.session_key) throw Error('request owner');
        s.run("UPDATE cli_agent_requests SET status=?,decided_by=?,decision_json=? WHERE id=?",row.status,row.decided_by,row.decision_json,row.id);
      } else if (table==='cli_team_dispatches') {
        if (row.worker_id!==old.worker_id || row.task_id!==old.task_id) throw Error('dispatch owner');
        s.run("UPDATE cli_team_dispatches SET status=?,start_op_id=coalesce(?,start_op_id),settled_at=? WHERE id=?",
          row.status,row.start_op_id,row.settled_at,row.id);
      } else if (table==='feishu_delivery_parts') {
        if (row.source_key!==old.source_key || row.app_id!==old.app_id || row.chat_id!==old.chat_id || row.part!==old.part) throw Error('part owner');
        s.run('UPDATE feishu_delivery_parts SET state=?,message_id=?,uuid=?,attempts=?,first_post_at=? WHERE id=?',
          legacyValue(table,'state',row.state),row.message_id,row.uuid,row.attempts,row.first_post_at,row.id);
      } else {
        s.run('UPDATE agent_inboxes SET read_seq=min(next_seq-1,?) WHERE bot_id=?',row.read_seq,row.bot_id);
      }
    }
  }
  for (const table of ['feishu_router_inbox','personal_feishu_messages']) {
    if (!evidence[table]?.length) continue;
    const rel=relation(s,table);
    for (const row of evidence[table]) {
      const closed={...row,payload:'{}',state:['pending','retry'].includes(row.state)?'ignored':legacyValue(table,'state',row.state)};
      if (rel.missingParent(closed)) {increment(report.skipped,table); continue;}
      rel.upsert(closed);
    }
  }
}

export function restore(s, snapshot, at, report) {
  const {state,evidence,primary_ready:primary}=snapshot;
  // A completed upstream logout no longer has a secret. Remove only its
  // obsolete dependency before applying the scoped secret projection.
  if (state.identity_revocations) {
    const revocations=relation(s,'identity_revocations',state.identity_revocations);
    for (const old of s.all('SELECT * FROM identity_revocations')) {
      if (!revocations.find(old)) revocations.remove(old);
    }
  }
  const proofs=new Map((evidence.device_proof??[]).map(p=>[p.id,p]));
  const omittedConnectors = new Set();
  for (const table of ['personal_feishu_apps','personal_wecom_apps']) {
    for (const app of state[table]??[]) {
      if (!s.get('SELECT 1 FROM bots WHERE id=?',app.bot_id)) omittedConnectors.add(app.connector_id);
    }
  }
  // Split identity secrets and primary pairing keys have different coverage.
  for (const table of stateOrder) {
    const rows=state[table];
    if (!rows) continue;
    if (!tableExists(s,table) && !rows.length) continue;
    const rel=relation(s,table,rows);
    if (table==='feishu_account_bindings') {
      for (const old of s.all('SELECT * FROM feishu_account_bindings')) {
        const fresh=rel.find(old);
        if (fresh && (fresh.issuer!==old.issuer || fresh.subject!==old.subject)) rel.remove(old);
      }
    }
    if (disable[table] || removeMissing.has(table) || ['stock_finance_bindings','secrets'].includes(table)) {
      for (const old of s.all('SELECT * FROM '+rel.name)) {
        if (table==='secrets' && !primary && !old.id.startsWith('identity-')) continue;
        if (table==='personal_feishu_apps' && (!primary || snapshot.unavailable.includes('shared_feishu')
           || snapshot.unavailable.includes('feishu'))) continue;
        const fresh=rel.find(old);
        if (!fresh || (table==='device_credentials' && old.status==='active' && fresh.status!=='active')) {
          retire(s,rel,table,old,at);
        }
      }
    }
    for (const row of rows) {
      if (table.startsWith('agent_approval_') && !s.get("SELECT 1 FROM bots WHERE id=?",row.bot_id)) {
        increment(report.skipped,table);
        continue;
      }
      if (table==='personal_connectors' && omittedConnectors.has(row.id)) {
        const old=rel.read(row);
        if (old) retire(s,rel,table,old,at);
        increment(report.skipped,table);
        continue;
      }
      if (table==='device_calls' && !receipt(s,row,proofs.get(row.id),report)) continue;
      if (rel.missingParent(row)) {
        const old=rel.read(row);
        if (old) retire(s,rel,table,old,at);
        increment(report.skipped,table);
        continue;
      }
      if (table==='personal_wecom_outbound' && row.state==='closed') {
        rel.upsert({...row,state:legacyValue(table,'state',row.state),actionable:0,retry_at:null});
      } else if (table==='personal_feishu_apps' && row.profile_status!=null) {
        rel.upsert({...row,profile_status:legacyValue(table,'profile_status',row.profile_status)});
      } else rel.upsert(row);
    }
  }
  evidenceRows(s,evidence,report);
  for (const proof of [...(evidence.revocation??[]),...(evidence.route??[]).filter(r=>r.revoked_at)]) {
    if (proof.kind==='session') revokeSession(s,proof.digest,at);
  }
}

export function revokeSession(s, digest, at) {
  s.run("UPDATE user_sessions SET revoked_at=?,version=version+1 WHERE token_hash=? AND revoked_at IS NULL",at,digest);
}

export function emergency(s, at) {
  for (const table of [...Object.keys(disable),'apns_devices','stock_finance_sessions','stock_report_cursors','stock_public_report_cursors','stock_history_cursors','stock_finance_bindings']) {
    if (!tableExists(s,table) || table==='identity_provider' || table==='feishu_account_bindings') continue;
    const rel=relation(s,table);
    for (const row of s.all('SELECT * FROM '+rel.name)) {
      if (table==='external_identities' && row.status==='active' && row.revoked_at==null &&
          s.get(`SELECT 1 FROM identity_provider p JOIN workspaces w ON w.owner_user_id=?
            WHERE p.connected=1 AND p.external_identity_id=? AND p.base_url=? AND w.id='personal'
            AND NOT EXISTS(SELECT 1 FROM deleted_subjects WHERE issuer=p.base_url AND subject=?)`,
            row.user_id,row.id,row.issuer,row.subject)) continue;
      retire(s,rel,table,row,at);
    }
  }
  if (tableExists(s,'feishu_account_bindings')) s.run('UPDATE feishu_account_bindings SET enabled=0,version=version+1 WHERE enabled=1');
  if (tableExists(s,'agent_approval_rules')) s.run('DELETE FROM agent_approval_rules');
  s.run("DELETE FROM secrets WHERE id IN ('node-config','host-node-pair')");
  if (tableExists(s,"feishu_group_members")) s.run("DELETE FROM feishu_group_members");
}
