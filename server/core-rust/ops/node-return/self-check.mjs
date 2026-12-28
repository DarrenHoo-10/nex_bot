// Writer-side postconditions. The read-only verifier has separate
// queries and recomputes its own expected state from the frozen inputs.
import { existsSync } from 'node:fs';
import { join } from 'node:path';
import { count, tableExists } from './rows.mjs';
import { probe } from './files.mjs';
import { intents } from './directory.mjs';
import { unguardedAnswers } from './channels.mjs';
import { routineReports,blockedJobs,recoveredDispatch,recoveredMail,groupRuns } from './settle.mjs';

export function postconditions(s,projection,ctx,snapshot,events,report) {
  const failures={};
  const check=(name,sql,...args)=>{failures[name]=count(s,sql,...args);};
  for(const [name,sql] of Object.entries({routineReports,blockedJobs,dispatchResults:recoveredDispatch,readMail:recoveredMail,groupRuns})) check(name,sql);
  check('startup.tasks',"SELECT id FROM tasks WHERE ended_at IS NULL OR status NOT IN ('cancelled','succeeded','failed')");
  check('startup.tool_calls',"SELECT id FROM tool_calls WHERE status IN ('ready','executing','proposed','awaiting_approval')");
  check('startup.device_calls',"SELECT id FROM device_calls WHERE status IN ('queued','running','delivered')");
  check('startup.cli_agent_abandoned_starts','SELECT op_id FROM cli_agent_abandoned_starts WHERE stopped=0');
  check('startup.cli_team_tasks',"SELECT id FROM cli_team_tasks WHERE status IN ('waiting','ready','running')");
  check('startup.vault_wakeups',"SELECT 1 FROM vault_wakeups WHERE status='pending'");
  check('startup.external_bot_delegations','SELECT 1 FROM external_bot_delegations WHERE closed_at IS NULL');
  check('activity','SELECT 1 FROM apns_devices WHERE activity_token IS NOT NULL');
  check('schedule','SELECT 1 FROM agent_routines WHERE enabled=1 AND deleted_at IS NULL AND (next_due_at IS NULL OR next_due_at<=?)',report.at);
  check('startup.memory_forget_rules',"SELECT 1 FROM memory_forget_rules WHERE status!='completed'");
  check('startup.bot_lifecycle_operations',"SELECT 1 FROM bot_lifecycle_operations WHERE phase!='done'");
  check('startup.personal_wecom_outbound',"SELECT 1 FROM personal_wecom_outbound WHERE state IN ('sending','retry')");
  check('jobReports',`SELECT t.id FROM tasks t JOIN agent_task_links a ON t.id=a.task_id
    JOIN agent_jobs j ON t.conversation_id=j.conversation_id LEFT JOIN agent_job_reports r ON r.task_id=t.id
    WHERE a.origin='job' AND t.status IN ('succeeded','failed') AND r.message_id IS NULL
      AND (j.todo_id IS NOT NULL OR r.state IS NOT 'dropped')`);
  failures.wecomAnswers=[...unguardedAnswers(s)].length;
  check('deleted_subjects',`SELECT 1 FROM json_each(?) r WHERE NOT EXISTS (
    SELECT 1 FROM deleted_subjects d WHERE d.issuer=? AND d.subject=r.value)`,JSON.stringify(ctx.retired_subjects),ctx.issuer);
  failures.markers=intents(s,ctx,snapshot,events,report.at)
    .filter(m=>!existsSync(join(ctx.candidate,'deleted-workspaces',m.key+'.json'))).length;
  failures.login=Number(!s.get(`SELECT p.id FROM identity_provider p JOIN external_identities e ON e.id=p.external_identity_id
      WHERE p.id=1 AND p.connected=1 AND e.status='active' AND e.revoked_at IS NULL AND e.user_id=? AND e.issuer=p.base_url
        AND e.issuer=? AND e.protocol='native-v1' AND NOT EXISTS(SELECT 1 FROM deleted_subjects d WHERE d.issuer=e.issuer AND d.subject=e.subject)`,s.owner,ctx.issuer));
  failures.decryption=Number(!probe(s,true));
  if(ctx.emergency) for(const [table,condition] of Object.entries({user_sessions:'revoked_at IS NULL',
    device_credentials:"status='active'",feishu_account_bindings:'enabled=1',agent_approval_rules:'1',
    auto_approval_settings:'enabled=1'})) {
    if(tableExists(s,table)) check('emergency.'+table,'SELECT 1 FROM '+table+' WHERE '+condition);
  }
  for(const [name,db] of [['core',s.db],['runtime',projection.db]]) {
    failures[name+'.foreignKeys']=db.prepare('PRAGMA foreign_key_check').all().length;
    failures[name+'.integrity']=db.prepare('PRAGMA integrity_check').all().filter(r=>r.integrity_check!=='ok').length;
  }
  failures.sync=Number(!s.get(`SELECT 1 FROM sync_events WHERE seq=? AND kind='state'
    AND seq=(SELECT seq FROM sqlite_sequence WHERE name='sync_events') AND (SELECT count(*) FROM sync_events)=1`,report.reset.seq));
  failures.privacy=Number(s.get('SELECT privacy_epoch FROM sync_state WHERE id=1').privacy_epoch!==report.reset.privacy);
  return failures;
}
