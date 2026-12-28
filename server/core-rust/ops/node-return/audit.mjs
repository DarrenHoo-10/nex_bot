import { existsSync, readFileSync, readdirSync } from 'node:fs';
import { join } from 'node:path';
import { relation, tableExists, digest, increment } from './rows.mjs';
import { expectedMarkers, decisions, readJournal, checkHistory } from './inspect.mjs';
import { verifyIsolation, verifySearch } from './verify-privacy.mjs';
import { checkReset, queues } from './checks.mjs';
const forgotten='[已遗忘]';
import { privateFile, probe } from './files.mjs';

// Compare the actual access keys, not counts or a connector display name.
// A safety action may further disable access (e.g. an archived assistant).
const access = {
  user_sessions:['revoked_at IS NULL','token_hash','user_id','external_identity_id','upstream_session_ref','expires_at','version'],
  external_identities:["status='active'",'issuer','subject','user_id'],
  agent_approval_settings:["mode='full'",'mode','version'],
  agent_approval_rules:['1','action','bot_id','target_id','operation','policy_version','resource_version'],
  auto_approval_settings:['enabled=1','enabled','script','connection_id','model','version'],
  account_flags:['1','value'],
  client_sessions:['1','client_instance_hash'],
  devices:["status='bound'",'owner_user_id','machine_id','session_id'],
  device_credentials:["status='active'",'device_id','access_hash','refresh_hash','family_id','generation','access_expires_at','family_expires_at','refresh_idle_expires_at'],
  device_grants:["status='active'",'bot_id','device_id','scope_json','version','expires_at','local_policy_version','local_grant_id'],
  device_local_grants:["status='active'",'scope_json','policy_version'],
  external_bots:['1','token_hash','signal_key_hash','linked_device_id','wake_secret_enc','pending_secret_enc'],
  personal_connectors:['enabled=1','credential','tools_json','account','kind','version','url','provider'],
  personal_connector_monitors:['enabled=1','bot_id','connector_id','secret_enc','state_json','last_run_at'],
  personal_wecom_apps:["connection!='disabled'",'bot_id','wecom_bot_id','receiver_generation','bot_secret','bind_code'],
  personal_feishu_apps:["connection!='disabled'",'bot_id','app_id','app_secret','user_token','bind_code','bind_expires_at','user_scopes_json'],
  feishu_account_codes:['consumed_at IS NULL','issuer','subject','app_id','expires_at'],
  feishu_account_bindings:['enabled=1','issuer','subject','version'],
  feishu_group_claims:['enabled=1','issuer','subject','actor_open_id'],
  feishu_group_members:['1','seen_at'],
  feishu_group_settings:["in_group<>0 OR trigger<>'never'",'trigger','session','context','version','in_group','jev_config_json'],
  feishu_destinations:['enabled=1','actor_open_id','version','chat_type'],
  feishu_subscriptions:['enabled=1','app_id','chat_id','instance_id','kinds_json','scenarios_json','audience','version'],
  apns_devices:['1','session_id','token_ciphertext','device_id','bundle_id','environment'],
  stock_finance_bindings:['1','lease','renewal','grant_id','connector_id','subject'],
  stock_finance_sessions:['1','instance_id','grant_id','lease'],
  stock_report_cursors:['1','cursor'],stock_public_report_cursors:['1','cursor'],
  stock_history_cursors:['1','cursor','cursor_version','has_more','tombstones'],
};

function authorization(s, ctx, snapshot, report, result) {
  const {state,evidence}=snapshot;
  for (const row of state.personal_wecom_outbound??[]) {
    if (row.state==='closed' && s.get("SELECT 1 FROM personal_wecom_apps WHERE wecom_bot_id=?",row.wecom_bot_id)
        && !s.get("SELECT 1 FROM personal_wecom_outbound WHERE source_key=? AND state='unknown' AND actionable=0 AND retry_at IS NULL",row.source_key)) increment(result,'wecomAnswers');
  }
  for (const row of state.personal_feishu_apps??[]) {
    if (['sending','unknown'].includes(row.profile_status) &&
        s.get("SELECT 1 FROM personal_feishu_apps WHERE connector_id=? AND profile_status IS NOT 'error'",row.connector_id)) increment(result,'disabledDelivery');
  }
  for (const row of evidence.personal_feishu_messages??[]) {
    if (row.state==='parked' && !s.get("SELECT 1 FROM personal_feishu_messages WHERE app_id=? AND chat_id=? AND message_id=? AND payload='{}' AND state='ignored'",
        row.app_id,row.chat_id,row.message_id)) increment(result,'disabledDelivery');
  }
  for (const row of evidence.feishu_delivery_parts??[]) {
    if (row.state==='unknown' && s.get("SELECT 1 FROM feishu_delivery_parts WHERE id=? AND state!='needs_reconciliation'",row.id)) increment(result,'disabledDelivery');
  }
  for (const [table,[condition,...fields]] of Object.entries(access)) {
    if (!state[table] && (!ctx.emergency || table==='client_sessions' || table==='account_flags')) continue;
    if (!tableExists(s,table)) {
      if (state[table]?.length) result[table]=state[table].length;
      continue;
    }
    if (table==='personal_feishu_apps' && !ctx.emergency &&
        (!snapshot.primary_ready || snapshot.unavailable.includes('shared_feishu') || snapshot.unavailable.includes('feishu'))) continue;
    const rel=relation(s,table,state[table]??[]);
    result[table]=0;
    for (const old of s.db.prepare('SELECT * FROM '+rel.name+' WHERE '+condition).iterate()) {
      if (ctx.emergency && table==='external_identities' && s.get('SELECT 1 FROM identity_provider WHERE connected=1 AND external_identity_id=?',old.id)) continue;
      const expected=rel.find(old);
      if (table==='external_bots' && !expected && !old.signal_key_hash && !old.linked_device_id &&
          old.wake_status==='disabled' && report.tokens.has(old.bot_id) && report.tokens.get(old.bot_id)!==old.token_hash) continue;
      if (!expected || fields.some(k=>k in expected && expected[k]!==old[k]) ||
          ('status' in old && expected.status!==old.status) || ('enabled' in old && !expected.enabled) ||
          (table==='user_sessions' && expected.revoked_at!=null) ||
          (table==='feishu_account_codes' && expected.consumed_at!=null)) result[table]++;
    }
  }
  for (const table of ['stock_history_cursors','stock_report_cursors','stock_public_report_cursors','personal_connector_deliveries',
    'retired_call_keys','cli_team_call_receipts','apns_devices','device_credentials','device_grants','device_local_grants',
    'personal_connectors','feishu_destinations','feishu_subscriptions','feishu_group_settings','feishu_account_bindings','feishu_group_members']) {
    if (!state[table]?.length) continue;
    const rel=relation(s,table);
    let absent=0;
    for (const row of state[table]) {
      const actual=rel.read(row);
      if (!actual) {
        if (table==='apns_devices' && !s.get('SELECT 1 FROM user_sessions WHERE id=? AND revoked_at IS NULL AND expires_at>?',row.session_id,report.at)) continue;
        if (table==='personal_connectors' && ['personal_feishu_apps','personal_wecom_apps'].some(t=>
          state[t]?.some(a=>a.connector_id===row.id && !s.get('SELECT 1 FROM bots WHERE id=?',a.bot_id)))) continue;
        if (!rel.missingParent(row)) absent++;
      } else if (table==='cli_team_call_receipts' && (actual.status!==(row.status==='in_progress'?'unknown':row.status)
          || actual.result_json!==row.result_json)) absent++;
    }
    result['missing.'+table]=absent;
  }
  for (const row of state.device_calls??[]) {
    const old=s.get('SELECT * FROM device_calls WHERE id=?',row.id);
    if (old && row.received_at!=null && (old.device_id!==row.device_id || old.received_at!==row.received_at ||
      (old.wire_hash??old.result_hash)!==(row.wire_hash??row.result_hash))) increment(result,'receipts');
  }
  for (const row of state.user_preferences??[]) {
    if (row.key==='memory.reminders' && s.get('SELECT value_json FROM user_preferences WHERE key=?',row.key)?.value_json!==row.value_json) increment(result,'reminders');
  }
  for (const row of state.secrets??[]) {
    if (!s.get("SELECT 1 FROM secrets WHERE id=? AND ciphertext=?",row.id,row.ciphertext)) increment(result,'credentials');
  }
  if (snapshot.inventory.secrets) {
    const secretIds=new Set(snapshot.inventory.secrets.map(r=>r.id));
    for (const row of s.all('SELECT id FROM secrets')) {
      if (!/^(identity-(session|login):|node-config$|host-node-pair$)/.test(row.id) && !secretIds.has(row.id)) increment(result,'removedSecret');
    }
  }
  if (ctx.emergency) {
    for (const [table,condition] of Object.entries({user_sessions:'revoked_at IS NULL',device_credentials:"status='active'",
      personal_connectors:'enabled=1',personal_connector_monitors:'enabled=1',feishu_account_bindings:'enabled=1',
      feishu_group_claims:'enabled=1',feishu_group_members:'1',feishu_subscriptions:'enabled=1',
      stock_report_cursors:'1',stock_public_report_cursors:'1',stock_history_cursors:'1'})) {
      if (tableExists(s,table)) result['emergency.'+table]=s.get('SELECT count(*) n FROM '+table+' WHERE '+condition).n;
    }
  }
}

const visible = {
  bots:"status='active'",todos:'deleted_at IS NULL',agent_routines:'deleted_at IS NULL',
  chat_attachments:'1',todo_attachments:'1',group_members:'1',group_files:'1',native_groups:'archived=0',
  conversations:"status!='deleted'",agent_topics:"conversation_id IN (SELECT id FROM conversations WHERE status!='deleted')",
  agent_messages:'deleted_at IS NULL',group_messages:'deleted_at IS NULL',vault_items:'deleted_at IS NULL',
  memory_documents:"status='active'",workspace_memories:"status='active'",assistant_memories:"status='active'",
  stock_history_aliases:'deleted_at IS NULL',stock_history_messages:'deleted_at IS NULL',document_chunks:'1',
  kb_books:"status='active'",kb_links:'1',matter_pages:'1',matter_lookups:'1',library_drafts:'1',
  cli_agent_workbench:'deleted_at IS NULL',cli_agent_notes:'1',cli_agent_pastes:'1',cli_agent_images:'1',
  conversation_note_items:'deleted_at IS NULL',agent_jobs:'stopped_at IS NULL',job_splits:'stopped_at IS NULL AND merged_at IS NULL',
  assistant_core_memory:'1',assistant_working_notes:'1',cli_agent_accounts:'1',
};

function deletion(s,projection,snapshot,result) {
  for (const [table,condition] of Object.entries(visible)) {
    if (!snapshot.inventory[table] || (!snapshot.inventory[table].length && !tableExists(s,table))) continue;
    const rel=relation(s,table,snapshot.inventory[table]);
    const columns=[...rel.pk,...(table==='agent_routines'?['enabled']:[])];
    const sql='SELECT '+columns.join(',')+' FROM '+rel.name+' WHERE '+condition;
    result['deleted.'+table]=0;
    for (const old of s.db.prepare(sql).iterate()) {
      const row=rel.find(old);
      if (table==='bots' && !row && s.get("SELECT 1 FROM bot_lifecycle_operations WHERE replacement_id=? AND phase='done'",old.id)) continue;
      if (!row || row.deleted_at!=null || ['deleted','retired','superseded'].includes(row.status) || row.stopped_at!=null ||
        (table==='native_groups' && row.archived) || (table==='bots' && row.status==='archived') ||
        (table==='agent_routines' && row.enabled===0 && old.enabled)) result['deleted.'+table]++;
    }
  }
  const models=new Map(snapshot.inventory.model_connections?.map(row=>[row.id,row]));
  for (const row of snapshot.inventory.cli_agent_accounts??[]) {
    if (row.status!=='ok' && s.get("SELECT 1 FROM cli_agent_accounts WHERE device_id=? AND account_id=? AND (is_default=1 OR status='ok')",
      row.device_id,row.account_id)) increment(result,'deleted.cli_agent_accounts');
  }
  if(snapshot.inventory.model_connections || snapshot.inventory.secrets) for(const row of s.all('SELECT * FROM model_connections WHERE enabled=1 OR is_default=1')) {
    const current=models.get(row.id);
    if ((snapshot.inventory.model_connections && (!current || current.status!=='active' || !current.enabled ||
      current.credential_ref!==row.credential_ref)) || !s.get('SELECT 1 FROM secrets WHERE id=?',row.credential_ref)) increment(result,'deleted.model_connections');
  }
  const entries=readJournal(s);
  const logged=new Map(entries.map(r=>[r.id,r.plan.selectorHash]));
  for (const row of [...s.all('SELECT id,selector_hash FROM memory_forget_rules'),...(snapshot.state.memory_forget_rules??[])]) {
    if (logged.get(row.id)!==row.selector_hash) increment(result,'journal');
  }
  for (const {task_id} of snapshot.state.memory_forgotten_tasks??[]) {
    if (s.get('SELECT id FROM tasks WHERE id=? AND NOT EXISTS(SELECT 1 FROM memory_forgotten_tasks WHERE task_id=?)',task_id,task_id)) increment(result,'forgottenTasks');
  }
  for (const {plan} of entries) {
    for (const id of plan.documents) {
      if (s.get(`SELECT 1 FROM memory_documents d LEFT JOIN memory_content c ON c.document_id=d.id
          WHERE d.id=? AND (d.status!='deleted' OR coalesce(c.content,'')!='' OR d.summary!='' OR d.page_slug IS NOT NULL)
          UNION ALL SELECT 1 FROM memory_document_versions WHERE document_id=? AND content!=''
          UNION ALL SELECT 1 FROM document_chunks WHERE document_id=? LIMIT 1`,id,id,id)) increment(result,'documentText');
    }
    for (const id of plan.messages) {
      if (s.get("SELECT 1 FROM agent_messages WHERE id=? AND content<>?",id,forgotten)) increment(result,'message');
    }
  }
  for (const row of snapshot.evidence.redacted_messages??[]) {
    if (row.forgotten && s.get('SELECT 1 FROM agent_messages WHERE id=? AND content<>?',row.id,forgotten)) increment(result,'message');
  }
  for (const row of s.all(`SELECT DISTINCT r.id FROM runtime_sessions r JOIN tasks t ON t.conversation_id=r.conversation_id
    JOIN memory_forgotten_tasks f ON f.task_id=t.id`)) {
    if (projection.db.prepare('SELECT 1 FROM projections WHERE id=? UNION ALL SELECT 1 FROM projection_entries WHERE runtime_id=? LIMIT 1').get(row.id,row.id)) increment(result,'projection');
  }
}

function accounts(s,ctx,snapshot,events,report,result) {
  const dir=join(ctx.candidate,'deleted-workspaces');
  const {markers:expected,gone}=expectedMarkers(ctx,snapshot,events,report.deletedSubjects);
  if ((existsSync(dir)?readdirSync(dir).length:0)!==expected.length) increment(result,'markers');
  for (const row of expected) {
    const path=join(dir,row.key+'.json');
    if (!existsSync(path)) {increment(result,'markers');continue;}
    privateFile(path);
    const saved=JSON.parse(readFileSync(path,'utf8'));
    if (saved.state!==row.state || saved.key!==row.key || saved.subject!==row.subject || !Number.isSafeInteger(saved.at)) increment(result,'markers');
    if (row.subject) {
      const deleted=!!s.get('SELECT 1 FROM deleted_subjects WHERE issuer=? AND subject=?',ctx.issuer,row.subject);
      if ((row.state==='confirmed')!==deleted || digest([ctx.issuer,row.subject])!==row.key) increment(result,'markers');
    }
  }
  for (const {issuer,subject} of s.db.prepare('SELECT issuer,subject FROM deleted_subjects').iterate()) {
    if (!gone.delete(digest([issuer,subject]))) increment(result,'deleted_subjects');
  }
  if(gone.size) result.deleted_subjects=(result.deleted_subjects??0)+gone.size;
  if (s.get(`SELECT 1 FROM deleted_subjects d JOIN external_identities e USING(issuer,subject)
      WHERE e.status!='revoked' OR e.revoked_at IS NULL OR EXISTS(
        SELECT 1 FROM user_sessions u WHERE u.external_identity_id=e.id AND u.revoked_at IS NULL)`)) increment(result,'session');
  for(const table of ['feishu_account_bindings','feishu_group_claims','feishu_account_codes']) {
    const active=table==='feishu_account_codes'?'a.consumed_at IS NULL':'a.enabled=1';
    if(tableExists(s,table) && s.get(`SELECT 1 FROM ${table} a JOIN deleted_subjects d USING(issuer,subject) WHERE ${active}`))
      increment(result,'revocations');
  }
  for (const r of events) {
    if (r.result==='uncommitted') continue;
    if (r.action.startsWith('session') && s.get("SELECT 1 FROM user_sessions WHERE token_hash=? AND revoked_at IS NULL",r.object)) increment(result,'session');
    if (r.action.startsWith('bot_') && s.get("SELECT 1 FROM bots WHERE id=? AND status='active'",r.object)) increment(result,'retired');
    if (r.action==='topic_forget' && s.get("SELECT 1 FROM conversations WHERE id=? AND status!='deleted'",r.object)) increment(result,'topic');
    if (r.action==='message_forget' && s.get("SELECT 1 FROM agent_messages WHERE id=? AND content<>? AND deleted_at IS NULL",r.object,forgotten)) increment(result,'message');
  }
}

export function audit(s,projection,ctx,snapshot,records,source) {
  const report={...source,at:Date.now()};
  report.matterCacheCleared=source.matters.some(id=>!!s.get("SELECT 1 FROM memory_documents WHERE id=? AND status='deleted'",id))
    || (snapshot.state.memory_forget_rules??[]).some(r=>JSON.parse(r.plan_json).documents.length);
  const result={};
  result['schema.integrity']=Number(digest(s.all("SELECT type,name,sql FROM sqlite_schema ORDER BY type,name"))!==source.schema);
  queues(s,Math.max(Date.now(),report.at),report,result,snapshot.evidence.routine_occurrences);
  authorization(s,ctx,snapshot,report,result);
  deletion(s,projection,snapshot,result);
  const events=decisions(ctx,snapshot,records);
  accounts(s,ctx,snapshot,events,report,result);
  checkHistory(s,projection,snapshot,events,result,source.closedReviews);
  verifyIsolation(s,ctx,events,result);
  verifySearch(s,snapshot.evidence,source.priorMemories,result);
  result.sync=checkReset(s,report);
  result.privacy=Number(!s.get('SELECT 1 FROM sync_state WHERE id=1 AND privacy_epoch=?',source.reset.privacy));
  for (const [name,db] of [['core',s.db],['runtime',projection.db]]) {
    result[name+'.foreignKeys']=db.prepare('PRAGMA foreign_key_check').all().length;
    const integrity=db.prepare('PRAGMA integrity_check').all();
    result[name+'.integrity']=integrity.length===1 && integrity[0].integrity_check==='ok' ? 0 : Math.max(1,integrity.length);
  }
  result.login=Number(!s.get(`SELECT 1 FROM workspaces w JOIN users u ON u.id=w.owner_user_id
    JOIN memberships m ON m.user_id=u.id AND w.id=m.workspace_id
    JOIN external_identities e ON e.user_id=u.id AND e.protocol='native-v1'
    JOIN identity_provider p ON p.external_identity_id=e.id AND p.base_url=e.issuer AND p.connected=1
    WHERE w.id='personal' AND u.status='active' AND m.status='active' AND w.status='active'
      AND e.status='active' AND e.revoked_at IS NULL AND e.issuer=? AND p.id=1
      AND NOT EXISTS(SELECT 1 FROM deleted_subjects d WHERE d.issuer=e.issuer AND d.subject=e.subject)`,ctx.issuer));
  result.decryption=Number(!probe(s,true));
  return result;
}
