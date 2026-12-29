import {test} from 'node:test';
import assert from 'node:assert/strict';
import {readFileSync,readdirSync,writeFileSync,statSync} from 'node:fs';
import {fixture,seedPrivacy} from './seed.mjs';
import {jobs,taskSources,message} from './review-seed.mjs';
import {join} from 'node:path';
import * as schema from '../../ops/node-return/schema.mjs';
import {sanitize} from '../../ops/node-return/sanitize.mjs';
import {verify} from '../../ops/node-return/verify.mjs';
import {openCopy,probe,closedDatabase} from '../../ops/node-return/files.mjs';
import {DatabaseSync} from 'node:sqlite';
import {ChatFiles} from '../../../personal-os/chat-files.ts';

function checks(sql) {
  const values=new Map();
  // Restrict this to actual closed sets. A conditional such as
  // CHECK ((state IN (...)) = (finished_at IS NOT NULL)) is not an enum.
  const pattern=/\bCHECK\s*\(\s*(?:"?(\w+)"?\s+IS\s+NULL\s+OR\s+)?\s*"?(\w+)"?\s+IN\s*\(\s*((?:'[^']+'\s*,\s*)*'[^']+')\s*\)\s*\)/gi;
  for (const [,nullable,name,items] of sql.matchAll(pattern)) {
    if (!nullable || nullable===name) values.set(name,items.match(/[^',\s]+/g));
  }
  return values;
}

function pgChecks() {
  const dir=new URL('../../migrations/',import.meta.url);
  const pg=new Map();
  for (const file of readdirSync(dir).filter(n=>n.endsWith('.sql')).sort()) {
    const sql=readFileSync(new URL(file,dir),'utf8').replace(/--[^\n]*/g,'');
    for (const [,table,ddl] of sql.matchAll(/\b(?:create|alter)\s+table\s+(?:if\s+(?:not\s+)?exists\s+)?(?:app|control)\."?(\w+)"?([^;]*);/gi)) {
      for (const [field,options] of checks(ddl)) pg.set(table+'.'+field,options);
    }
  }
  return pg;
}

function legacyChecks(db) {
  const legacy=new Map();
  for(const {name,sql} of db.prepare("SELECT name,sql FROM sqlite_schema WHERE type='table' AND sql IS NOT NULL").all())
    for(const [field,options] of checks(sql)) legacy.set(name+'.'+field,options);
  return legacy;
}

function schema143(run) {
  const db=new DatabaseSync(':memory:');
  try {
    db.exec(readFileSync(new URL('../legacy/schema-143.sql',import.meta.url),'utf8'));
    return run(db);
  } finally {db.close();}
}

test('the Node fixture matches shared schema 143 before sanitizing',()=>fixture(({s})=>schema143(reference=>{
  const columns=db=>db.prepare(`SELECT t.name AS tbl, c.cid, c.name, c.type, c.pk, c."notnull", c.hidden
    FROM pragma_table_list t JOIN pragma_table_xinfo(t.name) c
    WHERE t.schema='main' AND t.type IN ('table','virtual') AND t.name NOT GLOB 'sqlite_*'
    ORDER BY t.name,c.cid`).all();
  assert.deepEqual(columns(s.db),columns(reference));
  assert.deepEqual(legacyChecks(s.db),legacyChecks(reference));
})));

test('migration CHECK values round-trip into the legacy SQLite constraints',()=>schema143(reference=>{
  const pg=pgChecks();
  const legacy=legacyChecks(reference);
  const key='personal_wecom_outbound.state';
  assert.ok(pg.get(key).includes('closed'));
  assert.ok(!legacy.get(key).includes('closed'));
  const gaps=[];
  for (const [column,values] of pg) {
    const [table,field]=column.split('.');
    const old=legacy.get(column)??schema.legacyStates[field]?.[table]?.split(' ');
    if(!old) continue;
    for(const value of values) {
      const mapped=schema.legacyValue(table,field,value);
      if(!old.includes(mapped)) gaps.push(column+'='+value);
      if(schema.legacyStates[field]?.[table])
        schema.validateSchema({state:{[table]:[{[field]:value}]},inventory:{},evidence:{}},false);
    }
  }
  assert.deepEqual(gaps,[]);
}));

test('closed WAL databases never gain root sidecars and uncheckpointed inputs stop',()=>fixture(f=>{
  f.close();
  const path=join(f.ctx.batch_root,'primary','core.db');
  const before=readdirSync(join(f.ctx.batch_root,'primary'));
  const db=closedDatabase(path);
  try {
    assert.ok(db.prepare('SELECT 1 FROM schema_migrations').get());
    assert.throws(()=>db.exec('CREATE TABLE must_not_write(id)'));
  } finally {db.close();}
  assert.deepEqual(readdirSync(join(f.ctx.batch_root,'primary')),before);
  for(const [file,suffix] of [[path,'-wal'],[f.ctx.legacy_directory,'-journal'],[join(f.ctx.candidate,'core.db'),'-shm']]) {
    writeFileSync(file+suffix,'pending',{flag:'wx'});
    assert.throws(()=>closedDatabase(file),/sidecar/);
    assert.equal(readFileSync(file+suffix,'utf8'),'pending');
  }
}));

test('verify rejects a restored historical citation even when the current version has none',()=>fixture(f=>{
  message(f.s);
  f.s.run("UPDATE assistant_memories SET version=2,refs_json='[]'");
  f.ctx.offline=true;
  const check=finish(f,[{action:'message_forget',object:'m',operationId:'op',eventId:'e'}]);
  broken(check,`INSERT INTO assistant_memory_versions VALUES('memo',1,'old','[{"id":"m"}]',1)`);
}));

function finish(f,records=[]) {
  f.close();
  const req={ctx:f.ctx,records,snapshot:f.ctx.emergency?null:f.snapshot};
  assert.equal(sanitize(req),true);
  const check={...req,ctx:{...req.ctx,report:join(req.ctx.candidate,'verify.json')}};
  assert.equal(verify(check),true);
  return check;
}
function inspect(f,fn) {
  const view=openCopy(f.ctx,'verify');
  try {fn(view.s);} finally {view.close();}
}
function broken(check,sql) {
  const db=new DatabaseSync(join(check.ctx.candidate,'core.db'));
  try {db.exec(sql);}finally {db.close();}
  assert.equal(verify(check),false,sql);
}

for (const status of ['sending','unknown']) test('new channel states cannot replay, profile='+status,()=>fixture(f=>{
  const {s,snapshot}=f;
  jobs(s);seedPrivacy(s);
  s.run("INSERT INTO feishu_delivery_parts(id,source_key,app_id,chat_id,conversation_id,content,part,uuid,state,created_at) VALUES('p','source','app','chat','c','text',0,'uuid','pending',1)");
  snapshot.state.personal_wecom_outbound=[{source_key:'answer:report',answer_id:'report',wecom_bot_id:'wc',chat_id:'chat',state:'closed',created_at:1,retry_at:2,actionable:1}];
  snapshot.state.personal_feishu_apps=[{...s.get("SELECT * FROM personal_feishu_apps WHERE app_id='app'"),profile_status:status}];
  snapshot.evidence.personal_feishu_messages=[{app_id:'app',message_id:'f',chat_id:'chat',sender_open_id:'user',chat_type:'p2p',created_at:1,state:'parked',payload:'private'}];
  snapshot.evidence.feishu_delivery_parts=[{...s.get('SELECT * FROM feishu_delivery_parts'),state:'unknown'}];
  const check=finish(f);
  inspect(f,s=>{
    assert.ok(s.get("SELECT 1 FROM personal_wecom_outbound WHERE answer_id='report' AND state='unknown' AND retry_at IS NULL AND actionable=0"));
    assert.ok(s.get("SELECT 1 FROM personal_feishu_messages WHERE state='ignored' AND payload='{}'"));
    assert.ok(s.get("SELECT 1 FROM feishu_delivery_parts WHERE state='needs_reconciliation'"));
    assert.ok(s.get("SELECT 1 FROM personal_feishu_apps WHERE profile_status='error'"));
  });
  broken(check,"UPDATE personal_feishu_apps SET profile_status='unknown'");
  broken(check,"UPDATE personal_feishu_apps SET profile_status='error';UPDATE feishu_delivery_parts SET state='cancelled'");
}));
test('monitor ci_mode is closed and automatic script decryption is checked',()=>fixture(f=>{
  f.snapshot.state.personal_connector_monitors=[{ci_mode:'mystery'}];
  assert.throws(()=>schema.validateSchema(f.snapshot,false),/ci_mode/);
  f.s.run("INSERT INTO auto_approval_settings VALUES(1,0,NULL,NULL,?,1)",f.s.encrypt('script'));
  assert.equal(probe(f.s,true),true);
  f.s.run("UPDATE auto_approval_settings SET script='bad'");
  assert.equal(probe(f.s,true),false);
}));

for (const action of ['topic_forget','message_forget']) test('unknown '+action+' preserves sources off database and denies todo downloads',()=>fixture(f=>{
  taskSources(f.s,f.runtime);
  const ddl="SELECT type,name,sql FROM sqlite_schema ORDER BY type,name";
  const original=f.s.all(ddl);
  const version=f.s.get("SELECT version FROM todos WHERE id='todo'").version;
  f.ctx.emergency=true;f.ctx.offline=true;
  const check=finish(f,[{action,object:action==='topic_forget'?'c':'m',operationId:'op',eventId:'e'}]);
  const path=join(f.ctx.batch_root,'retained',f.ctx.input.attempt+'.enc');
  inspect(f,s=>{
    assert.deepEqual(s.all(ddl),original);
    if(process.platform!=='win32') assert.equal(statSync(path).mode & 0o777,0o600);
    const raw=readFileSync(path,'utf8');
    assert.ok(!raw.includes('job private'));
    const kept=JSON.parse(s.decrypt(raw));
    assert.equal(kept.jobs[0].title,'job private');
    assert.equal(kept.attachments[0].id,'file');
    assert.equal(kept.memory_content[0].content,'private');
    assert.equal(kept.shots[0].shots_dir,'private');
    assert.ok(s.get("SELECT version FROM todos WHERE id='todo'").version>version);
    const files=Object.assign(Object.create(ChatFiles.prototype),{store:s});
    assert.throws(()=>files.authorize('file'),/附件/);
    assert.ok(!s.get("SELECT 1 FROM todo_attachments UNION SELECT 1 FROM chat_attachments"));
    assert.ok(s.get("SELECT 1 FROM memory_forgotten_tasks WHERE task_id='j'"));
    assert.ok(!s.get("SELECT 1 FROM cli_agent_images WHERE published=1"));
    assert.ok(s.get("SELECT 1 FROM bot_cli_dispatches WHERE shots_off=1 AND shots_json IS NULL"));
    assert.ok(s.get("SELECT 1 FROM tool_calls WHERE arguments_json='{}' AND canonical_envelope='{}' AND json_extract(result_json,'$.forgotten')=1"));
    for(const table of ['memory_document_versions','document_chunks','matter_lookups','matter_pages','memory_search','document_chunk_search','memory_vectors','document_chunk_vectors','matter_vectors'])
      assert.ok(!s.get('SELECT 1 FROM '+table),table);
    assert.ok(!s.get("SELECT 1 FROM memory_content WHERE content<>''"));
    assert.ok(s.get("SELECT 1 FROM memory_documents WHERE status='deleted' AND summary='' AND source_json='{}'"));
  });
  const raw=readFileSync(path,'utf8');
  writeFileSync(path,raw.slice(4));
  assert.equal(verify(check),false);
  writeFileSync(path,raw);
  assert.equal(verify(check),true);
  broken(check,"UPDATE agent_job_reports SET summary='private'");
}));
for(const reason of ['unknown','reviewed']) test('historical memory citations '+reason,()=>fixture(f=>{
  message(f.s);
  f.s.run("INSERT INTO assistant_memory_versions VALUES('memo',1,'old',?,1)",JSON.stringify([{id:'m'}]));
  f.s.run("UPDATE assistant_memories SET version=2,refs_json='[]'");
  const records=[];
  if(reason==='unknown'){
    f.ctx.offline=true;
    records.push({action:'message_forget',object:'m',operationId:'op',eventId:'e'});
  } else {
    f.snapshot.inventory.agent_messages=[];
    f.snapshot.evidence.message_deletion_jobs=[{bot_id:'b',group_id:null,message_ids:'["m"]',completed_at:12}];
    f.snapshot.evidence.reviewed_memories=[{id:'memo',bot_id:'b',status:'active',title:'reviewed',content:'clean',version:3,refs_json:'[]',updated_at:11}];
  }
  const check=finish(f,records);
  inspect(f,s=>{
    assert.ok(!s.get("SELECT 1 FROM assistant_memory_versions WHERE content='old'"));
    if(reason==='reviewed') assert.equal(s.get("SELECT content FROM assistant_memories WHERE status='active'").content,'clean');
  });
  if(reason==='reviewed') broken(check,"UPDATE assistant_memory_search SET body='private'");
  else broken(check,"INSERT INTO memory_vectors VALUES('memory','memo','m',1,zeroblob(4),'hash',1)");
}));

test('emergency also handles old snapshots without optional approval and Feishu tables',()=>fixture(f=>{
  f.s.db.exec('DROP TABLE feishu_group_members;DROP TABLE feishu_account_bindings;DROP TABLE agent_approval_rules');
  f.ctx.emergency=true;
  finish(f);
}));
test('reviews already closed before the cut keep their valid vectors',()=>fixture(f=>{
  message(f.s);
  f.s.db.exec(`UPDATE assistant_memories SET version=2,refs_json='[]';
    INSERT INTO assistant_memory_versions VALUES('memo',1,'old','[{"id":"m"}]',1);
    INSERT INTO assistant_memory_search VALUES('memo','title'||char(10)||'private');
    INSERT INTO memory_vectors VALUES('memory','memo','model',1,zeroblob(4),'hash',1);`);
  f.snapshot.evidence.reviewed_memories=[f.s.get("SELECT * FROM assistant_memories WHERE id='memo'")];
  finish(f);
}));

test('matter vectors can belong to active workspace notes',()=>fixture(f=>{
  f.s.db.exec(`INSERT INTO workspace_memories(id,workspace_id,owner_user_id,scope,kind,content,content_hash,created_at,updated_at)
    VALUES('note','personal','local-owner','workspace','fact','text',lower(hex(randomblob(32))),1,1);
    INSERT INTO matter_vectors VALUES('note',0,'model',1,zeroblob(4),'hash');`);
  const check=finish(f);
  broken(check,"UPDATE matter_vectors SET document_id='lost'");
}));

test('the verifier rejects orphaned search rows and vectors independently',()=>fixture(f=>{
  seedPrivacy(f.s);
  f.snapshot.inventory.memory_documents=[];
  const check=finish(f);
  for (const [table,values] of [
    ['workspace_memory_search',"'gone','','old','old',''"],
    ['assistant_memory_search',"'gone','old'"],
    ['conversation_episode_search',"'gone','old'"],
    ['memory_search',"'doc','old','old'"],
    ['document_chunk_search',"'doc',42,'old','old'"],
    ['document_chunk_vectors',"'doc',42,1,'model',1,zeroblob(4),'hash',1"],
    ['matter_vectors',"'doc',0,'model',1,zeroblob(4),'hash'"],
    ['memory_vectors',"'document','doc','model',1,zeroblob(4),'hash',1"]
  ]) {
    broken(check,'INSERT INTO '+table+' VALUES('+values+')');
    const db=new DatabaseSync(join(check.ctx.candidate,'core.db'));
    try {db.exec('DELETE FROM '+table);}finally{db.close();}
    assert.equal(verify(check),true,table);
  }
}));
test('future executed routine slots advance even on a slow return host',()=>fixture(f=>{
  jobs(f.s);
  const future=Date.now()+900_000;
  f.snapshot.evidence.routine_occurrences=[{routine_id:'alarm',scheduled_at:future},{routine_id:'alarm',scheduled_at:future-10}];
  const check=finish(f);
  inspect(f,s=>assert.ok(s.get("SELECT next_due_at FROM agent_routines WHERE id='alarm'").next_due_at>future));
  broken(check,"UPDATE agent_routines SET next_due_at="+future);
}));
