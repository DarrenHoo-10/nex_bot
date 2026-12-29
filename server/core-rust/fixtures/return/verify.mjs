import assert from 'node:assert/strict';
import { test } from 'node:test';
import { readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { createHash, randomUUID } from 'node:crypto';
import { fixture,seedQueues,seedPrivacy } from './seed.mjs';
import { sanitize } from '../../ops/node-return/sanitize.mjs';
import { verify as runVerification } from '../../ops/node-return/verify.mjs';

function verify(req) {
  return runVerification({...req,ctx:{...req.ctx,report:join(req.ctx.candidate,'verify.json')}});
}
function blocked(req,code) {
  assert.equal(verify(req),false,code);
  const group=({routineReports:'routines',activity:'outbox',blockedJobs:'jobs',dispatchResults:'dispatch',
    readMail:'dispatch',feishuHistory:'forgotten',matterPages:'forgotten',matterLookups:'forgotten',
    todos:'deletions',markers:'deletions',sync:'sync'})[code]??'revocations';
  const result=JSON.parse(readFileSync(join(req.ctx.candidate,'verify.json'),'utf8'));
  assert.equal(result.ok,false);
  assert.ok(result.violations[group]>0,code);
}
const fingerprint = path=>readdirSync(path).filter(name=>name!=='verify.json').sort().map(name=>createHash('sha256').update(readFileSync(join(path,name))).digest('hex'));
test('clean copy verifies twice without any write and each recovery path blocks independently',()=>fixture(f=>{
  seedQueues(f.s);
  seedPrivacy(f.s);
  // Reopen the same bytes many times. Do not let the next real minute
  // turn these negative control copies into overdue schedules.
  f.s.run('UPDATE agent_routines SET next_due_at=?',Date.now()+3600_000);
  f.s.db.exec("INSERT INTO feishu_destinations VALUES('app','chat','group','owner',1,1); INSERT INTO feishu_subscriptions VALUES('subscription','app','chat','stock','[]','[]','public',1,1,1); INSERT INTO feishu_group_settings(app_id,chat_id,updated_at) VALUES('app','chat',1)");
  f.snapshot.state.feishu_destinations=[];
  f.snapshot.state.feishu_subscriptions=[];
  f.snapshot.state.feishu_group_settings=[];
  f.snapshot.state.feishu_account_codes=[];
  f.snapshot.state.feishu_group_members=[];
  f.snapshot.state.personal_connectors=f.s.all('SELECT * FROM personal_connectors');
  f.snapshot.state.apns_devices=f.s.all('SELECT * FROM apns_devices');
  f.snapshot.inventory={bots:[{id:'b',status:'archived'}],memory_documents:[],todos:[],chat_attachments:[]};
  f.snapshot.evidence.cli_agent_ops=[{id:'op',op:'start',device_id:'d',status:'succeeded',session_key:'key',finished_at:5,error_code:null}];
  f.close();
  const request={ctx:f.ctx,snapshot:f.snapshot,records:[]};
  assert.ok(sanitize(request));
  const candidate=f.ctx.candidate;
  const before=fingerprint(candidate);
  assert.ok(verify(request));
  assert.ok(verify(request));
  assert.deepEqual(fingerprint(candidate),before);
  const dbPath=join(candidate,'core.db');
  const original=readFileSync(dbPath);
  for (const [code,sql] of [
    ['routineReports',"UPDATE routine_occurrences SET status='cancelled'"],
    ['activity',"UPDATE apns_devices SET activity_token=token_ciphertext"],
    ['blockedJobs',"UPDATE agent_jobs SET stopped_at=NULL"],
    ['dispatchResults',"UPDATE cli_team_dispatches SET status='unknown'"],
    ['readMail',"UPDATE cli_team_mail SET hold_reason=NULL,outbox_id='out'"],
    ['inactiveBot',"UPDATE personal_connectors SET enabled=1"],
    ['feishu_account_codes',"UPDATE feishu_account_codes SET consumed_at=NULL"],
    ['feishu_destinations',"UPDATE feishu_destinations SET enabled=1"],
    ['feishu_subscriptions',"UPDATE feishu_subscriptions SET enabled=1"],
    ['feishu_group_settings',"UPDATE feishu_group_settings SET trigger='always',in_group=1"],
    ['feishu_group_members',"INSERT INTO feishu_group_members VALUES('app','tenant','chat','former',1)"],
    ['feishuHistory',"INSERT INTO feishu_chat_history(app_id,chat_id,message_id,sender_open_id,created_at) VALUES('x','y','m','z',1)"],
    ['matterPages',"INSERT INTO matter_pages(document_id,project_key,concluded_at,auto_version,updated_at) VALUES('doc','p',1,1,1)"],
    ['matterLookups',"INSERT INTO matter_lookups VALUES('q',1,'s','p','find','old','[]',1)"],
    ['todos',"UPDATE todos SET deleted_at=NULL"],
    ['sync',"UPDATE sqlite_sequence SET seq=seq-1 WHERE name='sync_events'"],
  ]) {
    const db=new DatabaseSync(dbPath);
    try {db.exec(sql);} finally {db.close();}
    blocked(request,code);
    writeFileSync(dbPath,original);
  }
  assert.ok(verify(request),JSON.stringify(JSON.parse(readFileSync(join(candidate,'verify.json'))).violations));
  const report=readFileSync(f.ctx.report,'utf8');
  assert.ok(!report.includes('sensitive'));
  assert.throws(()=>verify({...request,ctx:{...request.ctx,rollback_id:'other'}}));
}));

test('later changes to credentials, access grants and directory quarantine cannot pass verify',()=>fixture(f=>{
  const s=f.s;
  const ctx=f.ctx;
  const snapshot=f.snapshot;
  s.db.exec(`INSERT INTO devices(id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at)
    VALUES('d','personal','local-owner','fixture','windows','1','bound','{}',1);
    INSERT INTO device_credentials VALUES('cred','d','family',1,lower(hex(randomblob(32))),lower(hex(randomblob(32))),'active',1,2,3,4);
    INSERT INTO device_local_grants VALUES('d','local','personal','local-owner',1,'{}','active',1);
    INSERT INTO device_grants VALUES('grant','personal','local-owner','b','d','local',1,'{}','active',1,4,1);
    INSERT INTO external_bots(bot_id,workspace_id,owner_user_id,platform,token_hash,signal_key_hash,created_at,updated_at)
      VALUES('b','personal','local-owner','muse',lower(hex(randomblob(32))),lower(hex(randomblob(32))),1,1);
    INSERT INTO personal_connectors(id,workspace_id,owner_user_id,name,url,transport,kind,created_at)
      VALUES('connector','personal','local-owner','test','','http','mcp',1);`);
  for (const table of ['devices','device_credentials','device_local_grants','device_grants','external_bots','personal_connectors','user_sessions']) {
    snapshot.state[table]=s.all('SELECT * FROM '+table);
  }
  const held=randomUUID();
  ctx.accounts={[held]:'a'.repeat(64)};
  const legacy=new DatabaseSync(ctx.legacy_directory);
  legacy.prepare("INSERT INTO quarantine VALUES('hold',?,1,NULL)").run(held);
  legacy.close();
  f.close();
  const request={ctx,snapshot,records:[]};
  sanitize(request);
  assert.ok(verify(request));
  const path=join(ctx.candidate,'core.db');
  const before=readFileSync(path);
  for (const [code,clause] of [
    ['devices',"machine_id='replaced'"],
    ['device_credentials','access_hash=lower(hex(randomblob(32)))'],
    ['device_local_grants','policy_version=4'],
    ['device_grants','version=8'],
    ['external_bots','token_hash=lower(hex(randomblob(32)))'],
    ['personal_connectors',"tools_json='[1]'"],
    ['user_sessions','token_hash=lower(hex(randomblob(32)))'],
  ]) {
    const db=new DatabaseSync(path);
    try {db.exec('UPDATE '+code+' SET '+clause);} finally {db.close();}
    blocked(request,code);
    writeFileSync(path,before);
  }
  const marker=join(ctx.candidate,'deleted-workspaces','a'.repeat(64)+'.json');
  const original=JSON.parse(readFileSync(marker));
  assert.equal(original.state,'unknown');
  writeFileSync(marker,JSON.stringify({...original,state:'confirmed'}));
  blocked(request,'markers');
}));
