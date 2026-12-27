import assert from 'node:assert/strict';
import { test } from 'node:test';
import { join } from 'node:path';
import { createHash, randomUUID } from 'node:crypto';
import { DatabaseSync } from 'node:sqlite';
import { readFileSync, writeFileSync, existsSync } from 'node:fs';
import { fixture, seedQueues } from './seed.mjs';
import { openCopy, probe } from '../../ops/node-return/files.mjs';
import { sanitize } from '../../ops/node-return/sanitize.mjs';
import { verify } from '../../ops/node-return/verify.mjs';
import { digest } from '../../ops/node-return/rows.mjs';

const sha = path=>createHash('sha256').update(readFileSync(path)).digest('hex');
const read = path=>JSON.parse(readFileSync(path,'utf8'));
for (const offline of [false,true]) for (const emergency of [false,true]) {
  test('two complete independent reports, offline='+offline+' emergency='+emergency,()=>fixture(f=>{
    const {ctx,s,snapshot,close}=f;
    seedQueues(s);
    Object.assign(ctx,{offline,emergency});
    close();
    const req={ctx,snapshot:emergency?null:snapshot,records:[]};
    assert.equal(sanitize(req),true);
    const first=read(ctx.report);
    assert.deepEqual(first.input,ctx.input);
    assert.equal(first.input.pg_system_id,'9223372036854775797');
    assert.equal(first.kind,'sanitize');
    assert.equal(first.ok,true);
    assert.equal(first.cursor,first.cursor_base+1_000_000_000);
    assert.equal(first.privacy,first.privacy_base+1_000_000);
    assert.deepEqual(first.files,{core:sha(join(ctx.candidate,'core.db')),runtime:sha(join(ctx.candidate,'runtime.db')),forget:null,intents:{}});
    assert.deepEqual(first.violations,Object.fromEntries(ctx.required_checks.map(k=>[k,0])));
    assert.throws(()=>sanitize(req));
    // The controller will reject a modified first report. The independent
    // verifier must neither need it nor copy any part of its results.
    writeFileSync(ctx.report,'{}');
    writeFileSync(join(ctx.candidate,'details.json'),'{}');
    const report=join(ctx.candidate,'verify.json');
    assert.equal(verify({...req,ctx:{...ctx,report}}),true);
    assert.deepEqual(read(report),{...first,kind:'verify'});
  }));
}
test('a failed attempt cannot be continued even without its final report',()=>fixture(({ctx,snapshot,close})=>{
  close();
  snapshot.evidence.sync_head=[{cursor_value:Number.MAX_SAFE_INTEGER,privacy_epoch:0}];
  const req={ctx,snapshot,records:[]};
  assert.throws(()=>sanitize(req),/unsafe clock/);
  assert.ok(!existsSync(ctx.report));
  snapshot.evidence.sync_head=[];
  assert.throws(()=>sanitize(req));
}));

test('different frozen bytes and incomplete check lists never start an attempt',()=>fixture(({ctx,snapshot,close})=>{
  close();
  const req={ctx,snapshot,records:[]};
  const partial={...ctx,required_checks:ctx.required_checks.slice(1)};
  assert.throws(()=>sanitize({...req,ctx:partial}),/contract/);
  assert.throws(()=>sanitize({...req,ctx:{...ctx,input:{...ctx.input,attempt:ctx.rollback_id}}}),/candidate/);
  assert.throws(()=>sanitize({...req,ctx:{...ctx,input:{...ctx.input,supplement_sha256:'b'.repeat(64)}}}),/selection/);
  writeFileSync(join(ctx.candidate,'runtime.db'),'partial');
  assert.throws(()=>sanitize(req),/fresh copy/);
  assert.ok(!existsSync(ctx.report));
}));

test('online emergency without seals keeps content hidden pending confirmation',()=>fixture(({ctx,snapshot,close})=>{
  ctx.emergency=true;
  ctx.offline=false;
  close();
  const req={ctx,snapshot:null,records:[{eventId:'event',action:'bot_delete',operationId:'op',object:'b'}]};
  assert.ok(sanitize(req));
  assert.equal(read(join(ctx.candidate,'details.json')).protections.unknown,1);
  const report=join(ctx.candidate,'verify.json');
  assert.ok(verify({...req,ctx:{...ctx,report}}));
  assert.equal(read(report).input.offline,false);
  assert.equal(read(report).input.emergency,true);
  assert.equal(read(report).input.supplement_sha256,null);
}));

test('online accepts only frozen evidence and reports both damaged logs',()=>fixture(({ctx,snapshot,close})=>{
  snapshot.frozen=false;
  snapshot.inventory.bots=[{id:'b',status:'archived'}];
  close();
  const req={ctx,snapshot,records:[],log_issues:{edge:{issue:'incomplete',retained:0,untrusted_from_ms:0},
    workspace:{issue:'corrupt',retained:0,untrusted_from_ms:0}}};
  // Even a newer timestamp does not turn a periodic export into a frozen one.
  assert.throws(()=>sanitize(req),/selection/);
  ctx.export.meta.frozen=true;
  assert.throws(()=>sanitize(req),/selection/);
  assert.ok(!existsSync(join(ctx.candidate,'.sanitizing')));
  snapshot.frozen=true;
  ctx.input.frozen_ms=ctx.exported_ms+3000;
  assert.ok(sanitize(req));
  const details=read(join(ctx.candidate,'details.json'));
  assert.deepEqual(details.logIssues,req.log_issues);
  assert.equal(details.missingLogs,2);
  assert.equal(details.logFallback,'frozen_export');
  assert.ok(details.warnings.includes('protection_log_unavailable'));
  const view=openCopy(ctx,'verify');
  try {assert.equal(view.s.get("SELECT status FROM bots WHERE id='b'").status,'archived');}
  finally {view.close();}
  const report=join(ctx.candidate,'verify.json');
  assert.ok(verify({...req,ctx:{...ctx,report}}));
  assert.deepEqual(read(report).input,ctx.input);
}));

test('offline accepts a periodic export only with complete logs',()=>fixture(({ctx,snapshot,close})=>{
  ctx.offline=true;
  snapshot.frozen=false;
  close();
  const req={ctx,snapshot,records:[]};
  const issues={workspace:{issue:'incomplete',retained:0,untrusted_from_ms:0}};
  assert.throws(()=>sanitize({...req,log_issues:issues}),/offline protection logs/);
  assert.ok(sanitize(req));
  const check={...req,ctx:{...ctx,report:join(ctx.candidate,'verify.json')}};
  assert.throws(()=>verify({...check,log_issues:issues}),/offline protection logs/);
  assert.ok(verify(check));
}));

test('both reports hash the closed journal and every intent using file bytes',()=>fixture(({ctx,snapshot,close})=>{
  const subject='retired';
  const key=createHash('sha256').update(JSON.stringify([ctx.issuer,subject])).digest('hex');
  ctx.accounts={[randomUUID()]:key};
  snapshot.state.deleted_subjects=[{issuer:ctx.issuer,subject,deleted_at:42}];
  snapshot.state.memory_forget_rules=[{id:'rule',selector_hash:'test',plan_json:JSON.stringify({
    documents:[],messages:[],tasks:[],bots:[],selectorHash:'test',revision:'r'
  })}];
  close();
  const req={ctx,snapshot,records:[]};
  assert.ok(sanitize(req));
  const report=join(ctx.candidate,'verify.json');
  assert.ok(verify({...req,ctx:{...ctx,report}}));
  const name=key+'.json';
  for (const path of [ctx.report,report]) {
    const data=read(path);
    assert.equal(data.files.forget,sha(join(ctx.candidate,'forget-journal.json')));
    assert.deepEqual(data.files.intents,{[name]:sha(join(ctx.candidate,'deleted-workspaces',name))});
    assert.ok(!readFileSync(path,'utf8').includes(subject));
  }
}));

test('the removed legacy_config cannot override the stopped account map',()=>fixture(({ctx,close,snapshot})=>{
  ctx.legacy_config=join(ctx.batch_root,'unused-legacy-config.json');
  ctx.accounts={};
  close();
  const req={ctx,snapshot,records:[]};
  assert.ok(sanitize(req));
  assert.ok(verify({...req,ctx:{...ctx,report:join(ctx.candidate,'verify.json')}}));
}));

for (const size of [0,1,13,17]) {
  test('stopped accounts and a later enrollment, size='+size,()=>fixture(({ctx,close,snapshot})=>{
    const stopped=Array.from({length:size},(_,i)=>[randomUUID(),digest([ctx.issuer,'stopped-'+i])]);
    ctx.accounts=Object.fromEntries(stopped);
    const later=randomUUID(), key=digest([ctx.issuer,'later']);
    const db=new DatabaseSync(ctx.legacy_directory);
    try {
      db.prepare('INSERT INTO enrollment VALUES(?,?,?,?)').run(later,key,'later',Buffer.alloc(32,1));
      const hold=db.prepare('INSERT INTO quarantine VALUES(?,?,1,NULL)');
      for (const wid of [...Object.keys(ctx.accounts),later]) hold.run(randomUUID(),wid);
    } finally {db.close();}
    if (size) snapshot.state.deleted_subjects=[{issuer:ctx.issuer,subject:'stopped-0',deleted_at:11}];
    close();
    const req={ctx,snapshot,records:[]};
    assert.ok(sanitize(req));
    const markers=read(ctx.report).files.intents;
    assert.deepEqual(Object.keys(markers).sort(),[...Object.values(ctx.accounts),key].map(k=>k+'.json').sort());
    const state=k=>read(join(ctx.candidate,'deleted-workspaces',k+'.json')).state;
    assert.equal(state(key),'unknown');
    stopped.forEach(([,k],i)=>assert.equal(state(k),i===0?'confirmed':'unknown'));
    const report=join(ctx.candidate,'verify.json');
    const accounts=Object.fromEntries(stopped.reverse());
    assert.ok(verify({...req,ctx:{...ctx,report,accounts}}));
  }));
}

test('missing roster and same-size substitutions cannot pass as the stopped cut',()=>fixture(({ctx,close,snapshot})=>{
  close();
  const req={ctx,snapshot,records:[]};
  const key=digest([ctx.issuer,'one']);
  for (const accounts of [undefined,null,[],{[randomUUID()]:key,[randomUUID()]:key}]) {
    assert.throws(()=>sanitize({...req,ctx:{...ctx,accounts}}),/account/);
    assert.ok(!existsSync(join(ctx.candidate,'.sanitizing')));
  }
  const wid=randomUUID();
  ctx.accounts={[wid]:key};
  assert.ok(sanitize(req));
  const report=join(ctx.candidate,'verify.json');
  for (const accounts of [{},{[randomUUID()]:key},{[wid]:digest([ctx.issuer,'two'])}]) {
    assert.throws(()=>verify({...req,ctx:{...ctx,report,accounts}}),/account/);
    assert.ok(!existsSync(report));
  }
}));

test('the retired grants table cannot block or change the connector projection',()=>fixture(({s,ctx,close,snapshot})=>{
  s.db.exec(`INSERT INTO personal_connectors(id,workspace_id,owner_user_id,name,url,transport,kind,created_at)
      VALUES('c','personal','local-owner','demo','','http','mcp',1);
    CREATE TABLE personal_connector_grants(
      connector_id TEXT NOT NULL REFERENCES personal_connectors(id) ON DELETE CASCADE,
      bot_id TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
      tools_json TEXT NOT NULL, PRIMARY KEY(connector_id,bot_id)) STRICT;
    INSERT INTO personal_connector_grants VALUES('c','b','["old"]');`);
  snapshot.state.personal_connectors=[{...s.get("SELECT * FROM personal_connectors WHERE id='c'"),
    credential:s.encrypt('synthetic'),tools_json:'["new"]',version:2}];
  close();
  const req={ctx,snapshot,records:[]};
  assert.ok(sanitize(req));
  assert.ok(verify({...req,ctx:{...ctx,report:join(ctx.candidate,'verify.json')}}));
  const view=openCopy(ctx,'verify');
  try {
    const row=view.s.get("SELECT * FROM personal_connectors WHERE id='c'");
    assert.equal(row.tools_json,'["new"]');
    assert.equal(view.s.decrypt(row.credential),'synthetic');
    assert.equal(view.s.get("SELECT tools_json FROM personal_connector_grants").tools_json,'["old"]');
  } finally {view.close();}
}));

test('wrong vault key is a negative decryption probe',()=>fixture(({ctx,close})=>{
  close();
  writeFileSync(ctx.vault,Buffer.alloc(32,22));
  const view=openCopy(ctx,'decrypt-probe');
  try {assert.equal(probe(view.s),false);} finally {view.close();}
}));
