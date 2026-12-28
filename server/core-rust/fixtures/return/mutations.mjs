// Node 24 test-only imports. Alter one writer condition in memory; never
// patch repository files, verification modules or any running service.
import {registerHooks} from 'node:module';
import {readFileSync} from 'node:fs';
import {join} from 'node:path';
import {randomUUID} from 'node:crypto';
import {test} from 'node:test';
import assert from 'node:assert/strict';
import {fixture,seedQueues} from './seed.mjs';
import {jobs,projection,group,message,permissions,binding,taskSources} from './review-seed.mjs';
import {verify} from '../../ops/node-return/verify.mjs';
import {digest} from '../../ops/node-return/rows.mjs';

const writer=new URL('../../ops/node-return/sanitize.mjs',import.meta.url);
async function mutate(file,condition,substitute) {
  const rev='?mutation='+randomUUID();
  const target=new URL(file+'.mjs',writer).href;
  let changed=false;
  const hook=registerHooks({
    resolve(name,ctx,next) {
      const result=next(name,ctx);
      if (ctx.parentURL===writer.href+rev && result.url===target) return {...result,url:target+rev};
      return result;
    },
    load(url,ctx,next) {
      if (url!==target+rev) return next(url,ctx);
      const source=readFileSync(new URL(target),'utf8');
      assert.ok(source.includes(condition),condition);
      changed=true;
      return {format:'module',source:source.replace(condition,substitute),shortCircuit:true};
    },
  });
  try {
    const {sanitize}=await import(writer.href+rev);
    assert.ok(changed);
    return sanitize;
  } finally {hook.deregister();}
}
const mutations=[
  ['privacy','isolateSources(s,held,at);','',f=>{
    taskSources(f.s,f.runtime);f.ctx.offline=true;
    return [{action:'message_forget',object:'m',eventId:'m',operationId:'o'}];
  }],
  ['privacy',"s.run('DELETE FROM workspace_memory_search WHERE memory_id=?',old.id);",'',f=>{
    f.s.run("INSERT INTO workspace_memories(id,workspace_id,owner_user_id,scope,kind,content,content_hash,created_at,updated_at) VALUES('w','personal','local-owner','workspace','fact','private',lower(hex(randomblob(32))),1,1)");
    f.s.run("INSERT INTO workspace_memory_search VALUES('w','','','private','')");
    f.snapshot.inventory.workspace_memories=[{id:'w',status:'superseded'}];
  }],
  ['settle','const after = Math.max(at, seen.get(r.id) ?? 0);','const after = at;',f=>{
    seedQueues(f.s);
    f.snapshot.evidence.routine_occurrences=[{routine_id:'alarm',scheduled_at:Date.now()+600_000}];
  }],
  ['state','UPDATE feishu_account_bindings SET enabled=0','UPDATE feishu_account_bindings SET enabled=1',f=>{
    binding(f.s,f.ctx.issuer);f.ctx.emergency=true;
  }],
  ['state',"table==='external_identities' && row.status==='active'","false",f=>{f.ctx.emergency=true;}],
  ['state',"if (!rows) continue;","if (!rows || table==='agent_approval_rules') continue;",f=>{
    permissions(f.s);f.snapshot.state.agent_approval_rules=[];
  }],
  ['channels',"WHERE a.role IN ('assistant','system')","WHERE 0",f=>jobs(f.s)],
  ['settle','SET stopped=1 WHERE stopped=0','SET stopped=1 WHERE stopped=1',f=>jobs(f.s)],
  ['settle',"l.origin='job' AND t.ended_at","l.origin='missing' AND t.ended_at",f=>jobs(f.s)],
  ['directory','if (row.revoked_at!=null)','if (false)',f=>{
    const wid=randomUUID();
    f.ctx.accounts={[wid]:digest([f.ctx.issuer,'held'])};
    f.snapshot.evidence.identity=[{issuer:f.ctx.issuer,subject:'held',target_wid:wid,revoked_at:5}];
  }],
  ['privacy','(group,rows)=>clearGroup(s,group,rows)','()=>{}',f=>{
    group(f.s);projection(f.s,f.runtime);f.snapshot.inventory.group_messages=[];
  }],
  ['privacy','UPDATE agent_messages SET deleted_at=coalesce(deleted_at,?) WHERE id=?','UPDATE agent_messages SET deleted_at=coalesce(deleted_at,?) WHERE id=? AND 0',f=>{
    message(f.s);f.ctx.offline=true;return [{action:'message_forget',object:'m',eventId:'m',operationId:'o'}];
  }],
];
for (const [file,condition,substitute,prepare] of mutations) test('independent verification catches '+file+' '+condition,async()=>{
  const broken=await mutate(file,condition,substitute);
  fixture(f=>{
    const records=prepare(f)??[];
    f.close();
    const request={ctx:f.ctx,records,snapshot:f.ctx.emergency?null:f.snapshot};
    broken(request);
    const report=join(f.ctx.candidate,'verify.json');
    assert.equal(verify({...request,ctx:{...f.ctx,report}}),false);
    const result=JSON.parse(readFileSync(report,'utf8'));
    assert.ok(Object.values(result.violations).some(n=>n>0));
  });
});
