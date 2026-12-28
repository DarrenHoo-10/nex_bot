import { randomUUID } from 'node:crypto';
import { copyFileSync, chmodSync, realpathSync, mkdtempSync, rmSync, writeFileSync, mkdirSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { CoreStore } from '../../../personal-os/store.ts';
import { ProjectionStore } from '../../../personal-os/projection.ts';
import { FeishuWorkspaceRouter } from '../../../personal-os/feishu/workspace-router.ts';
import { ensureFeishuDeliverySchema } from '../../../personal-os/feishu/delivery.ts';

import { ChatFiles } from '../../../personal-os/chat-files.ts';
import { StockHistory } from '../../../personal-os/stock-history.ts';
import { StockFinance } from '../../../personal-os/stock-finance.ts';
import { owner } from './review-seed.mjs';

export function fixture(run) {
  const root = realpathSync(mkdtempSync(join(tmpdir(), 'return-site-')));
  const attempt=randomUUID();
  const candidate = join(root, attempt);
  mkdirSync(candidate, { mode: 0o700 });
  const vault = join(root, 'key');
  const key = Buffer.alloc(32, 17);
  writeFileSync(vault, key, {mode:0o600});
  const ctx = {candidate, vault, accounts:{}, retired_subjects:[], report:join(candidate,'report.json'), batch_root:root, issuer:'http://127.0.0.1:48991',
    cut_id:'d064307b-a786-4c7e-89b9-c87cc5244721', cut_epoch:3, epoch:4, rollback_id:randomUUID(),pg_system_id:'9223372036854775797',
    edge:'e', wid:'w', primary_started:true, offline:false, emergency:false, legacy_directory:join(root,'legacy-directory.db')};
  const registry = new DatabaseSync(ctx.legacy_directory);
  registry.exec('CREATE TABLE enrollment(wid TEXT PRIMARY KEY,key TEXT UNIQUE,subject TEXT,material BLOB); CREATE TABLE quarantine(id TEXT PRIMARY KEY,wid TEXT,held INTEGER,inventory TEXT)');
  registry.close();
  chmodSync(ctx.legacy_directory,0o600);
  const primary=join(root,'primary');
  mkdirSync(primary,{mode:0o700});
  const s = new CoreStore(primary,key,null);
  new FeishuWorkspaceRouter(s,()=>[]);
  ensureFeishuDeliverySchema(s);
  new ChatFiles(s);
  new StockHistory(s,{},null,null);
  new StockFinance(s,{});
  s.db.exec(`CREATE TABLE IF NOT EXISTS account_flags(key TEXT PRIMARY KEY,value TEXT NOT NULL,updated_at INTEGER NOT NULL) STRICT;
    CREATE TABLE IF NOT EXISTS deleted_subjects(issuer TEXT NOT NULL,subject TEXT NOT NULL,deleted_at INTEGER NOT NULL,PRIMARY KEY(issuer,subject)) STRICT;
    INSERT INTO user_sessions(id,workspace_id,user_id,token_hash,protocol,revocation_mode,created_at,expires_at)
      VALUES('s','personal','local-owner',lower(hex(randomblob(32))),'local','local',1,8000000000000);
    INSERT INTO bots(id,workspace_id,owner_user_id,name,instructions,status,created_at)
      VALUES('b','personal','local-owner','bot','','active',1);
    INSERT INTO agent_inboxes(bot_id,workspace_id,owner_user_id) VALUES('b','personal','local-owner');
    INSERT INTO conversations(id,workspace_id,owner_user_id,bot_id,title,status,created_at) VALUES('c','personal','local-owner','b','demo','open',1);
    INSERT INTO secrets VALUES('node-config','seed');`);
  s.run("UPDATE secrets SET ciphertext=? WHERE id='node-config'",s.encrypt('{}'));
  s.run("INSERT INTO secrets VALUES('model-key',?)",s.encrypt('synthetic'));
  owner(s,ctx.issuer);
  const runtime = new ProjectionStore(join(primary,'runtime.db'));
  const snapshot = {format:1,public_ready:true,primary_ready:true,frozen:true,captured_ms:Date.now(),unavailable:[],state:{},evidence:{},inventory:{}};
  for (const name of ['core.db','runtime.db']) chmodSync(join(primary,name),0o600);
  let closed=false;
  const close = () => {
    if (closed) return;
    closed=true;
    s.db.close();
    runtime.close();
    for (const name of ['core.db','runtime.db']) copyFileSync(join(primary,name),join(candidate,name));
    ctx.required_checks=['deletions','revocations','forgotten','tasks','tools','outbox','dispatch','delegations','wakeups',
      'routines','jobs','foreign_keys','integrity','login','decryption','sync','privacy'];
    const {cut_id,cut_epoch,rollback_id,epoch,offline,emergency,pg_system_id}=ctx;
    ctx.input={cut_id,cut_epoch,rollback_id,epoch,attempt,offline,emergency,pg_system_id,protection:[null,null],
      frozen_ms:offline?null:snapshot.captured_ms-1,supplement_sha256:emergency?null:'a'.repeat(64)};
    ctx.exported_ms=emergency?null:snapshot.captured_ms;
    if (!emergency) ctx.export={meta:{cut_id,cut_epoch,frozen:snapshot.frozen,captured_ms:ctx.exported_ms,sha256:ctx.input.supplement_sha256}};
  };
  try { return run({ctx,s,runtime,close,snapshot,key}); }
  finally {close();rmSync(root,{force:true,recursive:true});}
}

export function seedQueues(s) {
  s.db.exec(`INSERT INTO tasks(id,workspace_id,owner_user_id,conversation_id,bot_id,initiated_by_session_id,authorized_session_id,
      objective,status,legacy_max_model_calls,legacy_max_tool_calls,legacy_token_budget,legacy_deadline_at,created_at,ended_at) VALUES
      ('r','personal','local-owner','c','b','s','s','private','running',1,1,1,99,1,NULL),
      ('j','personal','local-owner','c','b','s','s','done','succeeded',1,1,1,99,1,4);
    INSERT INTO agent_task_links VALUES('r','b','routine','test');
    INSERT INTO agent_routines(id,bot_id,name,prompt,schedule_kind,interval_ms,time_zone,enabled,next_due_at,created_at)
      VALUES ('alarm','b','A','','interval',60000,'UTC',1,10,1);
    INSERT INTO routine_occurrences(id,routine_id,routine_version,scheduled_at,status,task_id,created_at,name,prompt,task_kind,trigger_source)
      VALUES ('occ','alarm',1,10,'running','r',1,'A','','action','schedule');
    INSERT INTO routine_occurrence_attempts(occurrence_id,attempt,task_id,status,started_at) VALUES('occ',1,'r','running',2);
    INSERT INTO agent_jobs(id,bot_id,conversation_id,title,brief_json,source_key,created_at) VALUES('job','b','c','J','{}','job',1);
    INSERT INTO agent_job_reports(id,job_id,task_id,state,summary,waiting_for,created_at) VALUES('rep','job','j','blocked','','resource:phone',2);
    INSERT INTO cli_team_runs(id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at) VALUES('run','lead','d','run','','{}','paused',1,1);
    INSERT INTO cli_team_workers(id,run_id,name,engine,device_id,cwd,permissions,status,created_at,updated_at) VALUES('w','run','worker','x','d','','','starting',1,1);
    INSERT INTO cli_team_tasks(id,run_id,worker_id,title,spec,status,created_at,updated_at) VALUES('t','run','w','T','','running',1,1);
    INSERT INTO cli_team_dispatches(id,task_id,worker_id,start_op_id,status,created_at,updated_at) VALUES('disp','t','w','op','unknown',1,1);
    INSERT INTO cli_agent_ops(id,device_id,op,args_json,status,created_by,created_at) VALUES('op','d','start','{}','sent','user',1);
    INSERT INTO cli_agent_workbench(id,session_key,created_at,updated_at) VALUES('bench','session',1,1);
    INSERT INTO cli_agent_outbox(id,workbench_id,session_key,seq,client_message_id,request_id,body,delivery,status,created_at,updated_at)
      VALUES('out','bench','session',1,'client','team-mail:a','msg','send','claimed',1,1);
    INSERT INTO cli_team_mail(id,run_id,seq,sender,recipient,type,subject,body,status,outbox_id,created_at)
      VALUES('mail','run',1,'lead','w','message','','','read','out',1);`);
  // Still overdue, with the next interval safely outside the boot check.
  s.run("UPDATE agent_routines SET next_due_at=? WHERE id='alarm'",Date.now()-1000);
  s.run(`INSERT INTO apns_devices(token_hash,token_ciphertext,workspace_id,owner_user_id,session_id,device_id,platform,environment,
    bundle_id,cli_enabled,reply_bot_ids,created_at,updated_at,activity_token,activity_hash)
    VALUES('hash',?,'personal','local-owner','s','phone','ios','sandbox','test',0,'[]',1,1,?,'activity')`,s.encrypt('test'),s.encrypt('test'));
}
export function seedPrivacy(s) {
  s.db.exec(`INSERT INTO todos(id,workspace_id,owner_user_id,title,bot_id,priority,status,created_at,updated_at)
        VALUES('todo','personal','local-owner','sensitive','b','普通','todo',1,1);
    INSERT INTO chat_attachments VALUES('file','b','s','private.txt','text/plain',42,'',1,NULL);
    INSERT INTO todo_attachments VALUES('todo','file',0,1);
    INSERT INTO feishu_chat_history(app_id,chat_id,message_id,sender_open_id,text_content,created_at)
        VALUES('app','chat','m','user','sensitive',3);
    INSERT INTO memory_documents(id,workspace_id,owner_user_id,scope,title,storage_key,content_hash,source_json,status,created_at,updated_at)
        VALUES('doc','personal','local-owner','workspace','old','file',lower(hex(randomblob(32))),'{}','active',1,1);
    INSERT INTO memory_content VALUES('doc','sensitive');
    INSERT INTO matter_pages(document_id,project_key,open,concluded_at,auto_version,updated_at) VALUES('doc','p','sensitive',1,1,1);
    INSERT INTO matter_lookups VALUES('lookup',1,'key','p','find','sensitive','[]',1);
    INSERT INTO personal_connectors(id,workspace_id,owner_user_id,name,url,transport,kind,created_at)
        VALUES('conn','personal','local-owner','F','','http','feishu',1);
    INSERT INTO feishu_account_codes VALUES('old-code','app','issuer','subject',9000000000000,NULL);
    INSERT INTO feishu_group_members VALUES('app','tenant','chat','former',1);
    INSERT INTO feishu_router_inbox(app_id,tenant_key,chat_id,message_id,payload,state)
        VALUES('app','tenant','chat','m','{"sender":"former"}','pending');`);
  s.run("INSERT INTO personal_feishu_apps(connector_id,app_id,brand,app_secret,bot_id,created_at) VALUES('conn','app','feishu',?,'b',1)",s.encrypt('demo'));
}
