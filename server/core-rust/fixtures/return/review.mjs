import './compat.mjs';
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { join } from 'node:path';
import { readFileSync,existsSync } from 'node:fs';
import { randomUUID } from 'node:crypto';
import { DatabaseSync } from 'node:sqlite';
import { fixture } from './seed.mjs';
import { binding,permissions,jobs,projection,group,message,taskSources } from './review-seed.mjs';
import { sanitize } from '../../ops/node-return/sanitize.mjs';
import { verify } from '../../ops/node-return/verify.mjs';
import { openCopy } from '../../ops/node-return/files.mjs';
import { digest } from '../../ops/node-return/rows.mjs';

const verifyRequest=req=>({...req,ctx:{...req.ctx,report:join(req.ctx.candidate,'verify.json')}});
const run=(f,records=[],extra={})=>{
  f.close();
  const req={ctx:f.ctx,snapshot:f.ctx.emergency?null:f.snapshot,records,...extra};
  assert.equal(sanitize(req),true,'sanitize');
  assert.equal(verify(verifyRequest(req)),true,'verify');
  return req;
};
function inspect(f,read) {
  const view=openCopy(f.ctx,'verify');
  try {read(view.s,view.projection.db);} finally {view.close();}
}
function corrupt(req,sql,file='core.db') {
  const db=new DatabaseSync(join(req.ctx.candidate,file));
  try {db.exec(sql);} finally {db.close();}
  assert.equal(verify(verifyRequest(req)),false,sql);
}
test('P0-1 active shared binding is disabled in emergency',()=>fixture(f=>{
  f.ctx.emergency=true;
  binding(f.s,f.ctx.issuer);
  const req=run(f);
  inspect(f,s=>assert.ok(!s.get('SELECT 1 FROM feishu_account_bindings WHERE enabled=1')));
  corrupt(req,'UPDATE feishu_account_bindings SET enabled=1');
}));
test('P0-2 emergency preserves owner login and detects disconnected provider',()=>fixture(f=>{
  f.ctx.emergency=true;
  const req=run(f);
  inspect(f,s=>assert.equal(s.get('SELECT connected FROM identity_provider').connected,1));
  corrupt(req,'UPDATE identity_provider SET connected=0');
}));
test('P0-3 deleted group history resets cursor, shots and both projections',()=>fixture(f=>{
  group(f.s);projection(f.s,f.runtime);
  f.snapshot.inventory.group_messages=[{id:'g',seq:1,group_id:'group',deleted_at:9}];
  const req=run(f);
  inspect(f,(s,db)=>{
    assert.ok(!db.prepare('SELECT 1 FROM projection_entries UNION SELECT 1 FROM projections').get());
    assert.equal(s.get('SELECT through_seq FROM group_conversations').through_seq,0);
    assert.equal(s.get('SELECT shots_off FROM bot_cli_dispatches').shots_off,1);
  });
  corrupt(req,'UPDATE group_conversations SET through_seq=1');
  corrupt(req,"UPDATE group_conversations SET through_seq=0; UPDATE bot_cli_dispatches SET shots_off=0");
}));
for (const action of ['topic_forget','message_forget']) test('P0-4 unknown '+action+' keeps only isolated body',()=>fixture(f=>{
  f.ctx.offline=true;message(f.s);projection(f.s,f.runtime);
  const req=run(f,[{action,eventId:'e',object:action==='topic_forget'?'c':'m',operationId:'op'}]);
  inspect(f,(s,db)=>{
    assert.equal(s.get("SELECT content FROM agent_messages WHERE id='m' AND deleted_at IS NOT NULL")?.content,'private');
    assert.ok(!db.prepare('SELECT 1 FROM projection_entries UNION SELECT 1 FROM projections').get());
    assert.ok(!s.get("SELECT 1 FROM chat_attachments UNION SELECT 1 FROM assistant_working_notes UNION SELECT 1 FROM assistant_memories WHERE status='active'"));
  });
  corrupt(req,"INSERT INTO projections VALUES('rt','leaked')",'runtime.db');
}));
test('P1-1 guard inherited WeCom reports',()=>fixture(f=>{
  jobs(f.s);f.s.run('UPDATE cli_agent_abandoned_starts SET stopped=1');f.s.run("DELETE FROM agent_task_links WHERE task_id='late'");
  const req=run(f);
  inspect(f,s=>assert.equal(s.get("SELECT state FROM personal_wecom_outbound WHERE answer_id='report'")?.state,'unknown'));
  corrupt(req,'DELETE FROM personal_wecom_outbound');
}));
test('P1-2 no sanitizer predicates in verification dependency tree',()=>{
  const visited=new Set();
  function walk(url) {
    if (visited.has(url.href)) return;
    visited.add(url.href);
    assert.doesNotMatch(url.pathname,/\/(settle|channels|privacy|directory|state|sanitize|isolate|redactions|self-check)\.mjs$/);
    for (const [,relative] of readFileSync(url,'utf8').matchAll(/from ['"](\.\/[^'"]+\.mjs)['"]/g)) walk(new URL(relative,url));
  }
  walk(new URL('../../ops/node-return/verify.mjs',import.meta.url));
});
test('P1-3 settle abandoned starts and ended unreported jobs',()=>fixture(f=>{
  jobs(f.s);
  const req=run(f);
  inspect(f,s=>assert.equal(s.get('SELECT stopped FROM cli_agent_abandoned_starts').stopped,1));
  corrupt(req,"DELETE FROM agent_job_reports WHERE task_id='late'");
  corrupt(req,"UPDATE agent_task_links SET origin='routine' WHERE task_id='late'; UPDATE cli_agent_abandoned_starts SET stopped=0");
}));
for(const emergency of [false,true]) test('P1-4 automatic approvals revoked, emergency='+emergency,()=>fixture(f=>{
  permissions(f.s);f.ctx.emergency=emergency;
  Object.assign(f.snapshot.state,{agent_approval_settings:[{bot_id:'b',mode:'standard',version:2}],agent_approval_rules:[],
    auto_approval_settings:[{id:1,enabled:0,connection_id:null,model:null,script:'',version:2}]});
  const req=run(f);
  inspect(f,s=>assert.ok(!s.get("SELECT 1 FROM agent_approval_settings WHERE mode='full' UNION SELECT 1 FROM agent_approval_rules UNION SELECT 1 FROM auto_approval_settings WHERE enabled=1")));
  corrupt(req,"UPDATE agent_approval_settings SET mode='full'");
}));
for (const emergency of [false,true]) test('verified prefix revokes, isolates, deletes and forgets, emergency='+emergency,()=>fixture(f=>{
  const {ctx,s,snapshot}=f;
  ctx.emergency=emergency;
  ctx.offline=emergency;
  message(s);
  s.run("INSERT INTO assistant_memories(id,bot_id,kind,title,content,refs_json,created_at,updated_at) VALUES('keep','b','fact','other','keep','[]',1,1)");
  if (!emergency) {
    s.run("INSERT INTO assistant_memories(id,bot_id,kind,title,content,refs_json,created_at,updated_at) VALUES('mixed','b','fact','revised','current','[]',1,1)");
    s.run("INSERT INTO assistant_memory_versions VALUES('mixed',1,'prior',?,1)",JSON.stringify([{id:'m'}]));
  }
  const [hold,removed]=[randomUUID(),randomUUID()];
  const registry=new DatabaseSync(ctx.legacy_directory);
  try {
    for (const [wid,subject] of [[hold,'held'],[removed,'gone']]) {
      ctx.accounts[wid]=digest([ctx.issuer,subject]);
      registry.prepare('INSERT INTO enrollment VALUES(?,?,?,?)').run(wid,ctx.accounts[wid],subject,Buffer.alloc(32,1));
    }
  } finally {registry.close();}
  const token=s.get("SELECT token_hash FROM user_sessions WHERE id='s'").token_hash;
  snapshot.evidence['app.protection_commit']=[{event_id:'forget',operation_id:'op'}];
  const records=[
    {action:'session',eventId:'logout',object:token},
    {action:'isolate',eventId:'hold',object:hold},
    {action:'deleted',eventId:'removed',object:removed},
    {action:'message_forget',eventId:'forget',object:'m',operationId:'op'}
  ];
  const log_issues={edge:{issue:'incomplete',retained:3,untrusted_from_ms:700},
    workspace:{issue:'corrupt',retained:1,untrusted_from_ms:700}};
  const req=run(f,records,{log_issues});
  for (const [wid,state] of [[hold,'unknown'],[removed,'confirmed']]) {
    const marker=join(ctx.candidate,'deleted-workspaces',ctx.accounts[wid]+'.json');
    assert.equal(JSON.parse(readFileSync(marker)).state,state);
  }
  inspect(f,s=>{
    assert.ok(s.get("SELECT revoked_at FROM user_sessions WHERE id='s'").revoked_at);
    assert.ok(s.get("SELECT 1 FROM deleted_subjects WHERE subject='gone'"));
    assert.ok(!s.get("SELECT 1 FROM agent_messages WHERE id='m' AND deleted_at IS NULL AND content='private'"));
    assert.ok(!s.get("SELECT 1 FROM assistant_memories WHERE id='memo' AND status='active'"));
    assert.ok(s.get("SELECT 1 FROM assistant_memories WHERE id='keep' AND status='active'"));
    if (!emergency) assert.ok(!s.get("SELECT 1 FROM assistant_memories WHERE id='mixed' UNION ALL SELECT 1 FROM assistant_memory_versions WHERE id='mixed'"));
  });
  for (const file of [ctx.report,verifyRequest(req).ctx.report]) {
    assert.deepEqual(JSON.parse(readFileSync(file)).log_issues,log_issues);
  }
  for (const update of [{retained:0},{issue:'corrupt'},{untrusted_from_ms:701}]) {
    const altered=structuredClone(log_issues);
    Object.assign(altered.edge,update);
    assert.throws(()=>verify({...verifyRequest(req),log_issues:altered}),/changed|mismatch/);
  }
  assert.throws(()=>verify({...verifyRequest(req),log_issues:{}}),/changed|mismatch/);
}));
test('P1-5 revoked identity quarantined, damaged logs identified in both reports',()=>fixture(f=>{
  const wid=randomUUID(), subject='isolated',key=digest([f.ctx.issuer,subject]);
  f.ctx.accounts={[wid]:key};
  f.snapshot.evidence.identity=[{issuer:f.ctx.issuer,subject,target_wid:wid,revoked_at:4}];
  const req=run(f,[],{log_issues:{edge:{issue:'incomplete',retained:0,untrusted_from_ms:0},
    workspace:{issue:'corrupt',retained:0,untrusted_from_ms:0}}});
  const marker=join(f.ctx.candidate,'deleted-workspaces',key+'.json');
  assert.equal(JSON.parse(readFileSync(marker)).state,'unknown');
  for(const path of [req.ctx.report,verifyRequest(req).ctx.report]){
    const data=JSON.parse(readFileSync(path));
    assert.deepEqual(data.log_issues,req.log_issues);
  }
}));
test('P1-6 unknown inventory and evidence values and missing domains fail closed',()=>fixture(f=>{
  f.close();
  const req={ctx:f.ctx,snapshot:f.snapshot,records:[]};
  for(const [where,table,field] of [['inventory','assistant_memories','status'],['evidence','cli_agent_ops','status'],['evidence','feishu_delivery_parts','state']]){
    f.snapshot[where][table]=[{id:'x',[field]:'purged'}];
    assert.throws(()=>sanitize(req),new RegExp(table+'.*purged'));
    delete f.snapshot[where][table];
  }
  f.snapshot.unavailable=['memory'];
  assert.throws(()=>sanitize(req),/memory/);
  assert.ok(!existsSync(join(f.ctx.candidate,'.sanitizing')));
}));
test('P1-6 retired memory cannot return to recall',()=>fixture(f=>{
  message(f.s);f.snapshot.inventory.assistant_memories=[{id:'memo',status:'retired'}];
  run(f);
  inspect(f,s=>assert.ok(!s.get("SELECT 1 FROM assistant_memories WHERE status='active'")));
}));
for(const completed of [false,true]) test('P2-1 deletion review completed='+completed,()=>fixture(f=>{
  message(f.s);f.snapshot.inventory.agent_messages=[];
  f.snapshot.evidence.message_deletion_jobs=[{id:'pg',bot_id:'b',group_id:null,message_ids:'["m"]',completed_at:completed?24:null}];
  const req=run(f);
  inspect(f,s=>assert.equal(s.get('SELECT completed_at FROM message_deletion_jobs').completed_at,completed?24:null));
  if(completed) corrupt(req,'UPDATE message_deletion_jobs SET completed_at=NULL');
}));
test('P2-2 ordinary deletion clears working memory',()=>fixture(f=>{
  message(f.s);f.snapshot.inventory.agent_messages=[];
  const req=run(f);
  inspect(f,s=>assert.ok(!s.get('SELECT 1 FROM assistant_working_notes')));
  corrupt(req,"INSERT INTO assistant_working_notes VALUES('b','private','j',1,1)");
}));
test('P2-3 remove revoked default model and deleted CLI account',()=>fixture(f=>{
  f.s.run("INSERT INTO model_connections(id,workspace_id,owner_user_id,display_name,provider_id,endpoint,credential_ref,default_model,status,created_at,is_default) VALUES('mc','personal','local-owner','test','test','url','model-key','m','active',1,1)");
  f.s.run("INSERT INTO cli_agent_accounts(device_id,account_id,engine,name,built_in,is_default,shared_home,continuation_key,dir_label,status,updated_at) VALUES('d','acct','x','cli',0,1,0,'k','dir','ok',1)");
  f.snapshot.inventory.model_connections=[];f.snapshot.inventory.cli_agent_accounts=[];f.snapshot.inventory.secrets=[];
  const req=run(f);
  inspect(f,s=>assert.ok(!s.get("SELECT 1 FROM model_connections WHERE enabled OR is_default OR status='active' UNION SELECT 1 FROM cli_agent_accounts")));
  corrupt(req,"UPDATE model_connections SET enabled=1,is_default=1");
}));
test('P2-4 protection evidence cannot increase synchronization clocks',()=>fixture(f=>{
  const req=run(f,[{action:'session',object:'missing',eventId:'e',cursorValue:777,privacyEpoch:999}]);
  const report=JSON.parse(readFileSync(req.ctx.report));
  assert.ok(report.cursor_base<777 && report.privacy_base<999);
}));

test('reviewed memories replace old words and citations, unfinished decisions remain pending',()=>fixture(f=>{
  message(f.s);
  f.snapshot.inventory.agent_messages=[];
  f.snapshot.evidence.message_deletion_jobs=[{bot_id:'b',group_id:null,message_ids:'["m"]',completed_at:24}];
  f.snapshot.evidence.reviewed_memories=[{id:'memo',bot_id:'b',status:'active',title:'revised',content:'public',
    version:2,refs_json:'[{"id":"survives"}]',updated_at:23}];
  run(f);
  inspect(f,s=>{
    assert.equal(s.get("SELECT content FROM assistant_memories WHERE id='memo' AND status='active'").content,'public');
    assert.ok(!s.get("SELECT 1 FROM assistant_memory_search WHERE body LIKE '%private%'"));
  });
}));
test('offline unknown task source retains private text outside runtime and clears stale links',()=>fixture(f=>{
  jobs(f.s);message(f.s);projection(f.s,f.runtime);
  f.s.run("UPDATE agent_messages SET task_id='j' WHERE id='m'");
  f.ctx.offline=true;
  const req=run(f,[{action:'message_forget',object:'m',operationId:'xx',eventId:'ee'}]);
  inspect(f,s=>{
    assert.ok(s.get("SELECT 1 FROM memory_forgotten_tasks WHERE task_id='j'"));
    assert.ok(!s.get("SELECT 1 FROM sqlite_schema WHERE name='return_isolation'"));
    const data=readFileSync(join(f.ctx.batch_root,'retained',f.ctx.input.attempt+'.enc'),'utf8');
    assert.equal(JSON.parse(s.decrypt(data)).tasks.find(t=>t.id==='j').objective,'done');
    assert.ok(!s.get("SELECT 1 FROM visible_agent_messages WHERE id='m'"));
    assert.ok(!s.get("SELECT 1 FROM chat_attachments WHERE id='file'"));
  });
  corrupt(req,"UPDATE agent_messages SET deleted_at=NULL WHERE id='m'");
}));
test('workspace supersession clears searchable text',()=>fixture(f=>{
  f.s.run(`INSERT INTO workspace_memories(id,workspace_id,owner_user_id,scope,kind,content,content_hash,created_at,updated_at)
    VALUES('wm','personal','local-owner','workspace','fact','private',lower(hex(randomblob(32))),1,1)`);
  f.s.run("INSERT INTO workspace_memory_search VALUES('wm','','','private','')");
  f.snapshot.inventory.workspace_memories=[{id:'wm',status:'superseded'}];
  run(f);
  inspect(f,s=>assert.ok(!s.get("SELECT 1 FROM workspace_memory_search WHERE memory_id='wm'")));
}));

for (const offline of [false,true]) test('PG-only revision after a closed deletion review, offline='+offline,()=>fixture(f=>{
  f.ctx.offline=offline;
  message(f.s);
  f.s.db.exec(`UPDATE assistant_memories SET version=2,content='kept',refs_json='[]';
    INSERT INTO assistant_memory_versions VALUES('memo',1,'old','[{"id":"m"}]',1);
    INSERT INTO assistant_memory_versions VALUES('memo',2,'kept','[]',2);
    INSERT INTO assistant_memory_search VALUES('memo','title'||char(10)||'kept');
    INSERT INTO memory_vectors VALUES('memory','memo','model',1,zeroblob(4),'hash',1);
    INSERT INTO message_deletion_jobs(id,bot_id,message_ids,created_at,completed_at) VALUES('closed','b','["m"]',1,2);
    UPDATE agent_messages SET deleted_at=1 WHERE id='m';`);
  f.snapshot.evidence.message_deletion_jobs=[{bot_id:'b',group_id:null,message_ids:'["m"]',completed_at:2}];
  f.snapshot.evidence.reviewed_memories=[{id:'memo',bot_id:'b',version:3,status:'active',refs_json:'[]',
    title:'newer',content:'PG only',updated_at:9}];
  const req=run(f);
  inspect(f,s=>{
    assert.equal(s.get("SELECT content FROM assistant_memories WHERE version=2 AND status='active'").content,'kept');
    assert.ok(s.get("SELECT 1 FROM memory_vectors WHERE ref_id='memo'"));
  });
  corrupt(req,"UPDATE assistant_memories SET content='unexpected' WHERE id='memo'");
}));

for(const action of ['message_forget','topic_forget']) test('unknown '+action+' follows jobs and A2A into separate conversations',()=>fixture(f=>{
  taskSources(f.s,f.runtime);
  f.ctx.offline=true;
  f.s.db.exec(`INSERT INTO conversations(id,workspace_id,owner_user_id,bot_id,title,status,created_at) VALUES
      ('origin','personal','local-owner','b','start','open',1),('delegate','personal','local-owner','b','delegate','open',1);
    UPDATE tasks SET conversation_id='origin' WHERE id='r';
    UPDATE tasks SET conversation_id='delegate' WHERE id='late';
    UPDATE agent_messages SET task_id='r',conversation_id='origin' WHERE id='m';
    UPDATE agent_messages SET task_id=NULL,conversation_id='origin',content='report private' WHERE id='report';
    INSERT INTO a2a_messages VALUES('a','tc','j','b','b','delegate','late','j',1,'succeeded','sent','reply',1,2);
    INSERT INTO transcript(id,conversation_id,task_id,role,content,source_key,created_at)
      VALUES('child','delegate','late','user','private child','child',1);`);
  const req=run(f,[{action,object:action==='message_forget'?'m':'origin',operationId:'hold',eventId:'e'}]);
  inspect(f,s=>{
    assert.deepEqual(s.all('SELECT task_id FROM memory_forgotten_tasks ORDER BY task_id').map(x=>x.task_id),['j','late','r']);
    assert.equal(s.get("SELECT content FROM transcript WHERE id='child'").content,'[已遗忘]');
    assert.equal(s.get("SELECT summary FROM agent_job_reports WHERE id='rep'").summary,'[已遗忘]');
    assert.equal(s.get("SELECT payload FROM a2a_messages WHERE id='a'").payload,'[已遗忘]');
    assert.ok(!s.get("SELECT 1 FROM visible_agent_messages WHERE id='report'"));
    const retained=JSON.parse(s.decrypt(readFileSync(join(f.ctx.batch_root,'retained',f.ctx.input.attempt+'.enc'),'utf8')));
    assert.ok(retained.bodies.some(row=>row.id==='report' && row.content==='report private'));
  });
  corrupt(req,action==='message_forget'?"UPDATE agent_messages SET deleted_at=NULL WHERE id='report'":
    "UPDATE transcript SET content='leak' WHERE id='child'");
}));

test('edited document remains linked to original task through its write receipt',()=>fixture(f=>{
  taskSources(f.s,f.runtime);
  f.ctx.offline=true;
  f.s.db.exec(`INSERT INTO memory_write_receipts VALUES('tc','personal','local-owner','b','memory','doc',0,1,
        lower(hex(randomblob(32))),'key',lower(hex(randomblob(32))),1);
    UPDATE memory_documents SET source_json='{"callId":"later"}',version=2 WHERE id='doc';`);
  const req=run(f,[{action:'message_forget',object:'m',operationId:'hold',eventId:'e'}]);
  inspect(f,s=>{
    assert.ok(s.get("SELECT 1 FROM memory_documents WHERE id='doc' AND status='deleted'"));
    assert.ok(!s.get("SELECT 1 FROM memory_content WHERE document_id='doc' AND content<>''"));
    for(const table of ['memory_document_versions','document_chunks','memory_search','document_chunk_search','document_chunk_vectors'])
      assert.ok(!s.get('SELECT 1 FROM '+table+" WHERE document_id='doc'"));
  });
  corrupt(req,"UPDATE memory_content SET content='leak' WHERE document_id='doc'");
}));
