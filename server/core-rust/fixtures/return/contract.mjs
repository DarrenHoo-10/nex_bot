import assert from 'node:assert/strict';
import { test } from 'node:test';
import { join } from 'node:path';
import { createHash } from 'node:crypto';
import { readFileSync, writeFileSync, existsSync } from 'node:fs';
import { fixture, seedQueues } from './seed.mjs';
import { sanitize } from '../../ops/node-return/sanitize.mjs';
import { verify } from '../../ops/node-return/verify.mjs';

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

test('both reports hash the closed journal and every intent using file bytes',()=>fixture(({ctx,snapshot,close})=>{
  const subject='retired';
  const key=createHash('sha256').update(JSON.stringify([ctx.issuer,subject])).digest('hex');
  ctx.accounts={closed:key};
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
