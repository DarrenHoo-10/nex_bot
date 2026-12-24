import { mkdtempSync, rmSync } from 'node:fs';
import path from 'node:path';
import os from 'node:os';
import { randomBytes } from 'node:crypto';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createPersonalApp } from './index.ts';
import { startFakePersonalMemory } from './testing/fake-personal-memory.ts';
import { hash } from './store.ts';
import { assistantCompletion, BudgetSpent, effectiveDailyBudget, MEMORY_DAILY_BUDGET_UNLIMITED, TruncatedOutput } from './assistant-model.ts';
import { RETAIN_MAX_EXTRA_CALLS } from './assistant-memory.ts';
import { Episodes } from './episodes.ts';
import { ChatFiles } from './chat-files.ts';
import { tokens } from './token-estimate.ts';
import { systemPromptText } from './context-tools.ts';

type Fixture={root:string;fake:Awaited<ReturnType<typeof startFakePersonalMemory>>;app:Awaited<ReturnType<typeof createPersonalApp>>;bot:string};
const fixtures:Fixture[]=[];
async function fixture(){
  const root=mkdtempSync(path.join(os.tmpdir(),'nex-continuity-')),fake=await startFakePersonalMemory();
  const app=await createPersonalApp({dir:root,key:randomBytes(32),token:'synthetic-token',identity:false,memoryRuntime:false,hostDevice:false});
  app.store.saveConfig({provider:'openai',endpoint:fake.origin+'/v1',model:'fixture-chat',apiKey:'synthetic-only',contextWindow:64000,maxOutputTokens:4096});
  const bot=app.store.createBot('合成个人助手');clearInterval(app.runtime.memory.personal.timer);
  const result={root,fake,app,bot};fixtures.push(result);return result;
}
async function wait(check:()=>boolean,app:Awaited<ReturnType<typeof fixture>>['app']){
  const until=Date.now()+25000;while(!check()){
    const failed=app.store.get("SELECT result_summary FROM tasks WHERE status='failed'");if(failed)throw new Error(String(failed.result_summary));
    if(Date.now()>until)throw new Error('Fixture timeout: '+JSON.stringify(app.store.all('SELECT status,result_summary FROM tasks')));await new Promise(resolve=>setTimeout(resolve,30));
  }
}
afterEach(async()=>{for(const {app,fake,root} of fixtures.splice(0)){await app.close();await fake.close();if(path.dirname(root)!==os.tmpdir()||!path.basename(root).startsWith('nex-continuity-'))throw new Error('Unsafe cleanup');rmSync(root,{recursive:true,force:true});}});
describe('Continuous personal assistant and memory',()=>{
  it('commits chat deletion before the model runs, retries a failed review, and only retires the linked memory',async()=>{
    const {app,bot}=await fixture();
    const memory=app.runtime.memory.personal;
    memory.save(bot,{version:0,enabled:true,model:'fixture-memory',dailyBudget:80000});
    const old=app.agents.publish(bot,'user','message','旧事项','delete-review-old')!;
    const other=app.agents.publish(bot,'user','message','另一事项','delete-review-other')!;
    const retired=memory.put(bot,'fact','旧事项','旧事项',[{id:old,hash:hash('旧事项')}]);
    const kept=memory.put(bot,'fact','另一事项','另一事项',[{id:other,hash:hash('另一事项')}]);
    vi.spyOn(memory,'process').mockResolvedValue(undefined);
    const judge=vi.spyOn(memory,'call').mockRejectedValueOnce(new Error('模型暂不可用')).mockResolvedValue({action:'retire'});
    const reply=await fetch(app.origin+'/api/agents/messages/delete',{method:'POST',
      headers:{Authorization:'Bearer synthetic-token','Content-Type':'application/json'},body:JSON.stringify({botId:bot,messageIds:[old]})});
    expect(reply.status).toBe(202);
    const {jobId}=await reply.json() as {jobId:string};
    expect(judge).not.toHaveBeenCalled();
    expect(app.agents.messages(bot).map(row=>row.id)).toEqual([other]);
    await memory.flush();
    expect(app.store.get('SELECT attempts,completed_at FROM message_deletion_jobs WHERE id=?',jobId)).toMatchObject({attempts:1,completed_at:null});
    app.store.run('UPDATE message_deletion_jobs SET next_attempt=0 WHERE id=?',jobId);
    await memory.flush(); await memory.flush();
    expect(app.store.get('SELECT status FROM assistant_memories WHERE id=?',retired)?.status).toBe('retired');
    expect(app.store.get('SELECT status FROM assistant_memories WHERE id=?',kept)?.status).toBe('active');
    expect(app.store.get('SELECT completed_at FROM message_deletion_jobs WHERE id=?',jobId)?.completed_at).toEqual(expect.any(Number));
  });
  it('keeps inventory, images and long results through tool continuations and the next user turn while they fit',async()=>{
    const {app,fake,bot}=await fixture();
    // The standard for "fits" is the working budget; a large explicit one keeps everything complete.
    app.store.saveConfig({provider:'openai',endpoint:fake.origin+'/v1',model:'fixture-chat',contextWindow:200000,maxOutputTokens:4096,contextBudget:150000});
    app.runtime.deviceDirectory=()=>Array.from({length:25},(_,i)=>({id:`fixture-${i}`,name:`INVENTORY-${i}`,online:true,description:'x'.repeat(250)}));
    const note=app.runtime.memory.write(bot,{title:'当前资料',content:'LONG-RESULT-BEGIN '+ '资料'.repeat(8500)+' LONG-RESULT-END'});
    const files=new ChatFiles(app.store);
    const image=files.upload({botId:bot,name:'synthetic.png',data:Buffer.concat([Buffer.from([137,80,78,71,13,10,26,10]),Buffer.alloc(900000,65)]).toString('base64')},app.store.session);
    fake.scripts.push({action:'device.inventory',args:{}},{action:'attachment.read',args:{attachmentId:image.id}},{action:'memory.read',args:{documentId:note.documentId}},...Array.from({length:4},()=>({action:'agent.directory',args:{}})),'已核对');
    const task=app.agents.send(bot,`保留所有资料，只讨论。\n![合成图片](/api/attachments/${image.id})`,'tool-capacity').taskId;
    files.bind([image.id],bot,'tool-capacity');
    await wait(()=>app.store.get('SELECT status FROM tasks WHERE id=?',task)?.status==='succeeded',app);await wait(()=>!app.runtime.workers.size,app);
    const next=app.agents.send(bot,'继续比较刚才的列表和资料','tool-capacity-next').taskId;
    await wait(()=>app.store.get('SELECT status FROM tasks WHERE id=?',next)?.status==='succeeded',app);
    const request=JSON.stringify(fake.requests.at(-1));
    expect(request).toContain('INVENTORY-24');expect(request).toContain('LONG-RESULT-END');expect(request).toContain('data:image/png;base64,');
    expect(request).not.toContain('较早工具输出已收起');
    expect(fake.requests.every(row=>row.stream)).toBe(true);
    expect(app.store.all('SELECT * FROM context_checkpoints')).toHaveLength(0);
  },60000);
  it('collapses an older result locally only under real pressure, retaining exact user input, recent results and paired calls',async()=>{
    const {app,fake,bot}=await fixture();
    const first=app.runtime.memory.write(bot,{title:'前期资料',content:'OLDER-DETAIL '+ '资料'.repeat(4500)+' OLDER-MIDDLE '+'资料'.repeat(4500)});
    const second=app.runtime.memory.write(bot,{title:'最新资料',content:'RECENT-DETAIL '+ '信息'.repeat(9000)});
    fake.scripts.push({action:'memory.read',args:{documentId:first.documentId}},{action:'memory.read',args:{documentId:second.documentId}},'完成比较');
    const task=app.agents.send(bot,'USER-EXACT：只比较，不修改；保留编号 12345。','pressure').taskId;
    await wait(()=>app.store.get('SELECT status FROM tasks WHERE id=?',task)?.status==='succeeded',app);
    const last=fake.requests.filter(row=>row.stream).at(-1)!;
    const messages=last.messages as Array<{role:string;content:string;tool_call_id?:string;tool_calls?:Array<{id:string}>}>;
    expect(fake.requests.every(row=>row.stream)).toBe(true);
    expect(JSON.stringify(last)).toContain('USER-EXACT：只比较，不修改；保留编号 12345。');
    expect(JSON.stringify(last)).toContain('RECENT-DETAIL');expect(JSON.stringify(last)).toContain('工具结果已收起');
    expect(JSON.stringify(last)).not.toContain('OLDER-MIDDLE');
    for(const result of messages.filter(m=>m.role==='tool'))expect(messages.some(m=>m.tool_calls?.some(call=>call.id===result.tool_call_id))).toBe(true);
    expect(app.store.all('SELECT * FROM context_checkpoints')).toHaveLength(0);
    const edit=app.runtime.projection.load(runtimeOf(app,bot))!.find(entry=>entry.type==='context_edit') as {targetId:string};
    expect(app.agents.search(bot,'entry:'+edit.targetId)[0].content).toContain('OLDER-MIDDLE');
  },60000);
  async function fillFoldContext({app,fake,bot}:Fixture){
    fake.scripts.push('FAILURE-ORIGINAL '+'回答'.repeat(9000));
    await turn(app,bot,'第一轮问题','fold-setup-1');
    const recent=app.runtime.memory.write(bot,{title:'最新资料',content:'FAILURE-RECENT '+ '信息'.repeat(6000)});
    fake.scripts.push({action:'memory.read',args:{documentId:recent.documentId}},'完成');
  }
  it('recovers a 503 from the memory model with the chat model and continues without replaying tools',async()=>{
    const f=await fixture(),{app,fake,bot}=f;
    app.runtime.memory.personal.saveGlobal({version:0,enabled:false,model:'unavailable-memory'});
    await fillFoldContext(f);
    fake.setOverride(body=>body.model==='unavailable-memory'?new Response('synthetic outage',{status:503}):undefined);
    const task=app.agents.send(bot,'继续','recover-compact').taskId;
    await wait(()=>app.store.get('SELECT status FROM tasks WHERE id=?',task)?.status==='succeeded',app);
    expect(fake.requests.filter(row=>!row.stream).map(row=>row.model)).toEqual(['unavailable-memory','fixture-chat']);
    expect(app.store.all("SELECT model,status FROM assistant_usage WHERE task_id=? AND purpose='compact' ORDER BY rowid",task)).toEqual([
      {model:'unavailable-memory',status:'unknown'},{model:'fixture-chat',status:'succeeded'},
    ]);
    expect(app.store.all('SELECT target FROM compaction_failures')).toHaveLength(0);
    expect(app.store.all('SELECT id FROM tool_calls WHERE task_id=?',task)).toHaveLength(1);
    const checkpoint=app.store.get('SELECT first_entry FROM context_checkpoints WHERE task_id=?',task)!;
    expect(app.agents.search(bot,'entry:'+checkpoint.first_entry)[0].content).toContain('第一轮问题');
  },60000);
  it('continues with temporary references after all compression routes return 503 and never replays tools',async()=>{
    const f=await fixture(),{app,fake,bot}=f;
    app.runtime.memory.personal.saveGlobal({version:0,enabled:false,model:'private-memory',fallbackModel:'private-backup'});
    await fillFoldContext(f);
    fake.setOverride(body=>body.stream?undefined:new Response('private-response',{status:503}));
    const task=app.agents.send(bot,'继续','compression-outage').taskId;
    await wait(()=>app.store.get('SELECT status FROM tasks WHERE id=?',task)?.status==='succeeded',app);
    expect(fake.requests.filter(row=>!row.stream).map(row=>row.model)).toEqual(['private-memory','private-backup','fixture-chat']);
    const answer=JSON.stringify(fake.requests.at(-1));
    expect(answer).toContain('回复已临时收起');
    expect(answer).toContain('FAILURE-RECENT');
    expect(answer).not.toMatch(/FAILURE-ORIGINAL|private-response|private-memory/);
    const ref=answer.match(/助手 (entry:[a-f0-9]+)/)![1];
    expect(app.agents.search(bot,ref)[0].content).toContain('FAILURE-ORIGINAL');
    expect(app.store.all('SELECT id FROM tool_calls WHERE task_id=?',task)).toHaveLength(1);
    expect(app.store.all('SELECT attempts FROM compaction_failures')).toEqual([{attempts:1}]);
    expect(app.store.all('SELECT id FROM context_checkpoints')).toHaveLength(0);
    expect(JSON.stringify(app.runtime.projection.load(runtimeOf(app,bot)))).not.toContain('回复已临时收起');
    await wait(()=>!app.runtime.workers.size,app);
    fake.setOverride(undefined);
    await turn(app,bot,'恢复后继续','after-compression-outage');
    expect(app.store.all('SELECT id FROM context_checkpoints').length).toBeGreaterThan(0);
    expect(app.store.all('SELECT attempts FROM compaction_failures')).toHaveLength(0);
    expect(app.store.all('SELECT id FROM tool_calls')).toHaveLength(1);
    expect(app.agents.search(bot,ref)[0].content).toContain('FAILURE-ORIGINAL');
  },120000);
  it('does not install a truncated summary or a temporary local edit',async()=>{
    const f=await fixture(),{app,fake,bot}=f;
    await fillFoldContext(f);
    fake.setOverride(body=>body.stream?undefined:{choices:[{message:{content:'{"noteChanges":[],"history":"被截断'},finish_reason:'length'}],usage:{prompt_tokens:50,completion_tokens:10}});
    const task=app.agents.send(bot,'保留原文，摘要失败不得丢弃内容','pressure-failure').taskId;
    await wait(()=>app.store.get('SELECT status FROM tasks WHERE id=?',task)?.status==='succeeded',app);
    expect(JSON.stringify(fake.requests.at(-1))).toContain('回复已临时收起');
    expect(app.store.get('SELECT last_error FROM compaction_failures')?.last_error).toContain('未完整结束');
    expect(app.store.all('SELECT * FROM context_checkpoints')).toHaveLength(0);
    const session=app.store.get('SELECT id FROM runtime_sessions WHERE bot_id=?',bot)!;
    const entries=app.runtime.projection.load(String(session.id))!;
    expect(entries.some(entry=>entry.type==='context_edit'||entry.type==='compaction')).toBe(false);
    expect(JSON.stringify(entries)).toContain('FAILURE-ORIGINAL');expect(JSON.stringify(entries)).toContain('FAILURE-RECENT');
    // The failure is remembered against the history range, with its backoff.
    expect(app.store.all('SELECT target,attempts FROM compaction_failures').length).toBeGreaterThanOrEqual(1);
  },60000);
  it('keeps exact user requirements and shows a safe cause if those alone exceed capacity during an outage',async()=>{
    const {app,bot,fake}=await fixture();
    await turn(app,bot,'保留第一项要求。'+'甲'.repeat(19000),'outage-required-one');
    fake.setOverride(body=>body.stream?undefined:new Response('private-response',{status:503}));
    const task=await turn(app,bot,'同时保留第二项要求。'+'乙'.repeat(19000),'outage-required-two','failed');
    const detail=String(app.store.get('SELECT result_summary FROM tasks WHERE id=?',task)?.result_summary);
    expect(detail).toContain('上下文自动压缩失败（模型服务返回 HTTP 503）');
    expect(detail).toContain('原文已保留');
    expect(detail).not.toContain('private-response');
    expect(streamed(fake)).toHaveLength(1);
    const entries=JSON.stringify(app.runtime.projection.load(runtimeOf(app,bot)));
    expect(entries).toContain('甲'.repeat(19000));
    expect(entries).toContain('乙'.repeat(19000));
  },60000);
  it('pages an oversized result explicitly and retrieves original ranges without re-executing the source tool',async()=>{
    const {app,fake,bot}=await fixture();
    const files=new ChatFiles(app.store),file=files.upload({botId:bot,name:'large.txt',data:Buffer.from('PAGE-BEGIN '+ '资料'.repeat(20000)+' PAGE-END').toString('base64')},app.store.session);
    fake.scripts.push({action:'attachment.read',args:{attachmentId:file.id}},'原文已分页');
    const task=app.agents.send(bot,`读这份资料 [large.txt](/api/attachments/${file.id})`,'page-source').taskId;
    files.bind([file.id],bot,'page-source');
    await wait(()=>app.store.get('SELECT status FROM tasks WHERE id=?',task)?.status==='succeeded',app);await wait(()=>!app.runtime.workers.size,app);
    const messages=fake.requests.filter(row=>row.stream).at(-1)!.messages as Array<{role:string;content:string}>;
    const page=JSON.parse(messages.find(m=>m.role==='tool')!.content);
    expect(page.notice).toContain('并非完整结果');expect(page.page.nextOffset).toBeGreaterThan(0);
    const original=String(app.agents.search(bot,page.query)[0].content);
    const offset=original.indexOf('PAGE-END');expect(offset).toBeGreaterThan(page.page.nextOffset);
    fake.scripts.push({action:'memory.search',args:{query:page.query,offset,limit:100}},...Array.from({length:4},()=>({action:'agent.directory',args:{}})),'已取回末尾');
    const next=app.agents.send(bot,'取回原文末尾','page-retrieve').taskId;
    await wait(()=>app.store.get('SELECT status FROM tasks WHERE id=?',next)?.status==='succeeded',app);
    expect(JSON.stringify(fake.requests.filter(row=>row.stream).at(-1))).toContain('PAGE-END');
    expect(app.store.all("SELECT id FROM tool_calls WHERE tool_name='attachment.read'")).toHaveLength(1);
    expect(app.agents.search(app.store.createBot('另一助手'),page.query,{offset,limit:100})).toEqual([]);
    expect(()=>app.agents.search(bot,page.query,{offset:-1,limit:100})).toThrow('offset');
    expect(()=>app.agents.search(bot,page.query,{limit:100001})).toThrow('limit');
  },60000);
  // History accepted under a larger window (or earlier projection rules) must
  // compact when it suddenly far exceeds the summarizer's own window.
  async function backlog(app:Fixture['app'],bot:string,fake:Fixture['fake'],turns:Array<Array<{action:string;args:Record<string,unknown>}|string>>){
    // History accepted under a roomy working budget; a large explicit one stands in for it.
    app.store.saveConfig({provider:'openai',endpoint:fake.origin+'/v1',model:'fixture-chat',contextWindow:400000,maxOutputTokens:4096,contextBudget:400000});
    for(const [index,script] of turns.entries()){
      fake.scripts.push(...script);
      const task=app.agents.send(bot,`积压第 ${index} 轮`,`backlog-${index}`).taskId;
      await wait(()=>app.store.get('SELECT status FROM tasks WHERE id=?',task)?.status==='succeeded',app);await wait(()=>!app.runtime.workers.size,app);
    }
    expect(app.store.all('SELECT * FROM context_checkpoints')).toHaveLength(0);
    app.store.saveConfig({provider:'openai',endpoint:fake.origin+'/v1',model:'fixture-chat',contextWindow:64000,maxOutputTokens:4096,contextBudget:null});
    const summarizer=fake.requests.length;
    const task=app.agents.send(bot,'BACKLOG-NEXT：继续','backlog-next').taskId;
    await wait(()=>app.store.get('SELECT status FROM tasks WHERE id=?',task)?.status==='succeeded',app);
    const compact=fake.requests.slice(summarizer).filter(row=>!row.stream);
    for(const row of compact)expect(tokens(row.messages)+Number(row.max_tokens)).toBeLessThan(64000);
    return compact;
  }
  it('collapses dominant old tool results locally before compacting a backlog larger than the window',async()=>{
    const {app,fake,bot}=await fixture();
    const notes=Array.from({length:5},(_,i)=>app.runtime.memory.write(bot,{title:`积压资料 ${i}`,content:`BACKLOG-RESULT-${i} `+'资料'.repeat(6000)}));
    // One turn holds every result: turn-start collapses only touch turns older than the latest completed one.
    const compact=await backlog(app,bot,fake,[[...notes.map(note=>({action:'memory.read',args:{documentId:note.documentId}})),'已读完']]);
    // Dominant tool bodies were collapsed locally before folding, so only history summary calls hit the summarizer.
    expect(compact.length).toBeGreaterThanOrEqual(1);
    expect(compact.every(row=>JSON.stringify(row.messages).includes('"noteChanges"'))).toBe(true);
    // Long-term memory recall may quote the notes in the system prompt.
    const last=JSON.stringify((fake.requests.filter(row=>row.stream).at(-1)!.messages as Array<{role:string}>).filter(message=>message.role!=='system'));
    expect(last).toContain('BACKLOG-NEXT');expect(last).not.toContain('BACKLOG-RESULT-0');
    const session=app.store.get('SELECT id FROM runtime_sessions WHERE bot_id=?',bot)!;
    const entries=app.runtime.projection.load(String(session.id))!;
    const edit=entries.find(entry=>entry.type==='context_edit')!;
    expect(JSON.stringify(edit)).toContain('工具结果已收起');
    expect(JSON.stringify(edit)).toContain('memory.source(ref="entry:');
    expect(app.agents.search(bot,'entry:'+(edit as {targetId:string}).targetId)[0].content).toMatch(/BACKLOG-RESULT-\d/);
  },90000);
  it('compacts a backlog of long turns in window-sized batches carrying the running summary',async()=>{
    const {app,fake,bot}=await fixture();
    const compact=await backlog(app,bot,fake,Array.from({length:5},(_,i)=>[`BACKLOG-REPLY-${i} `+'回答'.repeat(5000)]));
    expect(compact.length).toBeGreaterThanOrEqual(2);
    expect(app.store.all('SELECT id,kind,text FROM conversation_note_items WHERE bot_id=? AND deleted_at IS NULL',bot).length).toBeGreaterThanOrEqual(1);
    expect(JSON.stringify(compact[0])).toContain('BACKLOG-REPLY-0');expect(JSON.stringify(compact[0])).not.toContain('"role\\":\\"summary\\"');
    expect(JSON.stringify(compact.at(-1))).toContain('"role\\":\\"summary\\"');
    const last=JSON.stringify(fake.requests.filter(row=>row.stream).at(-1));
    expect(last).toContain('工作笔记');expect(last).toContain('BACKLOG-NEXT');expect(last).not.toContain('BACKLOG-REPLY-0');
  },90000);
  it('uses the unified memory model for every assistant and preserves it across toggles and restart',async()=>{
    const {app,bot,fake}=await fixture(),memory=app.runtime.memory.personal;
    memory.saveGlobal({version:0,enabled:true,model:'fixture-memory'});
    const other=app.store.createBot('不同聊天模型的助手');
    const config=app.store.modelConfig();
    app.agents.updateModel({id:other,provider:config.provider,endpoint:config.endpoint,model:'other-chat',version:0});
    for(const target of [bot,other])app.agents.publish(target,'user','message','请记住此合成偏好','preference:'+target);
    await memory.flush();await memory.flush();
    expect(memory.rows(bot).length).toBeGreaterThan(0);expect(memory.rows(other).length,JSON.stringify(memory.settings(other))).toBeGreaterThan(0);
    expect(fake.requests.length).toBeGreaterThan(0);expect(fake.requests.every(request=>request.model==='fixture-memory')).toBe(true);
    const cursor=memory.settings(bot).cursor_seq,controller=new AbortController();memory['active'].set(controller,bot);
    memory.saveGlobal({version:1,enabled:true,model:'replacement-memory'});
    expect(controller.signal.aborted).toBe(true);expect(memory.settings(bot).cursor_seq).toBe(cursor);
    expect(memory.settings(other).model).toBe('replacement-memory');
    expect(()=>memory.saveGlobal({version:1,enabled:true,model:'stale'})).toThrow('已变化');
    expect(()=>memory.saveGlobal({version:2,enabled:true,model:123})).toThrow('模型');
    memory.saveGlobal({version:2,enabled:false});
    expect(memory.summary()).toMatchObject({enabled:0,model:'replacement-memory'});
    const {CoreStore}=await import('./store.ts');const reopened=new CoreStore(app.store.dir,app.store.key,'synthetic-token');
    try{expect(reopened.get('SELECT model FROM workspace_memory_settings')?.model).toBe('replacement-memory');}finally{reopened.close();}
    memory.saveGlobal({version:3,enabled:true,model:''});
    fake.requests.length=0;app.agents.publish(other,'user','message','新的合成偏好','next');
    await memory.flush();await memory.flush();
    expect(fake.requests.length).toBeGreaterThan(0);expect(fake.requests.every(request=>request.model==='fixture-chat')).toBe(true);
  });
  it('sends a failed memory or tidy-up call once more to the backup model, and keeps the backup model setting',async()=>{
    const {app,bot,fake}=await fixture(),memory=app.runtime.memory.personal;
    // the primary answers without a result (an outage, as far as Core can tell); the backup answers normally
    fake.setOverride(body=>body.model==='broken-memory'||body.model==='broken-backup'?{error:{message:'synthetic outage'}}:undefined);
    const models=()=>fake.requests.map(request=>request.model);
    const usage=()=>app.store.all('SELECT model,status FROM assistant_usage ORDER BY created_at,rowid').map(row=>`${row.model}:${row.status}`);
    const call={botId:bot,purpose:'compact',instruction:'summary',content:'source'};
    expect(await assistantCompletion(app.store,{...call,model:'broken-memory',fallback:{model:'fixture-memory'}})).toBe('已收到，继续沿用已有约束。');
    expect(models()).toEqual(['broken-memory','fixture-memory']);expect(usage()).toEqual(['broken-memory:invalid','fixture-memory:succeeded']);
    // both fail: one error naming both; the same model is never tried twice; a cancelled or over-budget call is not retried
    fake.requests.length=0;
    await expect(assistantCompletion(app.store,{...call,model:'broken-memory',fallback:{model:'broken-backup'}})).rejects.toThrow('原文已保留；备用模型 broken-backup：模型整理未完整结束');
    expect(models()).toEqual(['broken-memory','broken-backup']);
    fake.requests.length=0;
    await expect(assistantCompletion(app.store,{...call,model:'broken-memory',fallback:{model:'broken-memory'}})).rejects.toThrow('未完整结束');
    const cancelled=new AbortController();cancelled.abort();
    await expect(assistantCompletion(app.store,{...call,model:'broken-memory',fallback:{model:'fixture-memory'},signal:cancelled.signal})).rejects.toThrow();
    await expect(assistantCompletion(app.store,{...call,purpose:'maintain',conversationId:'conv-budget',model:'broken-memory',fallback:{model:'fixture-memory'},maintainBudget:1})).rejects.toThrow('预算');
    expect(models()).toEqual(['broken-memory']);
    // the setting: saved with the switch, kept when a save leaves it out, cleared with ''; memory upkeep and tidy-up use it
    expect(()=>memory.saveGlobal({version:0,enabled:true,model:'broken-memory',fallbackModel:123})).toThrow('备用模型');
    memory.saveGlobal({version:0,enabled:true,model:'broken-memory',fallbackModel:' fixture-memory '});
    expect(memory.summary()).toMatchObject({model:'broken-memory',fallbackModel:'fixture-memory'});
    expect(app.runtime.tidyModel(bot)).toMatchObject({model:'broken-memory',fallback:{model:'fixture-memory'}});
    fake.requests.length=0;app.agents.publish(bot,'user','message','请记住此合成偏好','fallback-preference');
    await memory.flush();await memory.flush();
    expect(memory.rows(bot).length).toBeGreaterThan(0);expect(models()).toContain('broken-memory');expect(models()).toContain('fixture-memory');
    memory.saveGlobal({version:1,enabled:true,model:'fixture-memory'});
    expect(memory.summary()).toMatchObject({model:'fixture-memory',fallbackModel:'fixture-memory'});
    const {CoreStore}=await import('./store.ts');const reopened=new CoreStore(app.store.dir,app.store.key,'synthetic-token');
    try{expect(reopened.get('SELECT fallback_model FROM workspace_memory_settings')?.fallback_model).toBe('fixture-memory');}finally{reopened.close();}
    memory.saveGlobal({version:2,enabled:true,fallbackModel:''});
    expect(memory.summary()).toMatchObject({model:'fixture-memory',fallbackModel:''});expect(memory.fallback()).toBeUndefined();
    expect(app.runtime.tidyModel(bot)).not.toHaveProperty('fallback');
    expect(app.runtime.tidyModel(bot)).toMatchObject({chatFallback:{model:'fixture-chat'},batchWindow:64000});
  });
  it('deduplicates compression retries, honors the chosen backup and does not extend retries to memory extraction',async()=>{
    const {app,bot,fake}=await fixture();
    const call={botId:bot,purpose:'compact',instruction:'summary',content:'source',model:'unavailable',chatFallback:{model:'fixture-chat'}};
    fake.setOverride(body=>body.model==='unavailable'?new Response(null,{status:503}):undefined);
    await assistantCompletion(app.store,{...call,fallback:{model:'available-backup'}});
    expect(fake.requests.splice(0).map(request=>request.model)).toEqual(['unavailable','available-backup']);
    await assistantCompletion(app.store,{...call,purpose:'maintain',fallback:{model:'unavailable'}});
    expect(fake.requests.splice(0).map(request=>request.model)).toEqual(['unavailable','fixture-chat']);
    await expect(assistantCompletion(app.store,{...call,purpose:'retain'})).rejects.toThrow('503');
    expect(fake.requests.splice(0).map(request=>request.model)).toEqual(['unavailable']);
    await expect(assistantCompletion(app.store,{...call,chatFallback:{model:'unavailable'}})).rejects.toThrow('503');
    expect(fake.requests.splice(0).map(request=>request.model)).toEqual(['unavailable']);
  });
  it('routes memory and compaction to their saved connections, even with identical IDs and no provider default', async () => {
    const {app,bot,fake}=await fixture(), other=await startFakePersonalMemory();
    try {
      const memory=app.runtime.memory.personal, model='fixture-memory';
      const original=String(app.store.defaultConnection()!.id);
      const connectionId=app.store.saveConnection({name:'Other',provider:'openai',endpoint:other.origin+'/v1',apiKey:'synthetic-only'});
      app.store.saveModelOptions({connectionId,model,contextWindow:32000,version:0});
      const saved=memory.saveGlobal({version:0,enabled:true,model,modelConnectionId:connectionId,
        fallbackModel:model,fallbackConnectionId:original});
      expect(saved).toMatchObject({modelConnectionId:connectionId,fallbackConnectionId:original});
      expect(memory.window(memory.settings(bot))).toBe(8000);
      const tidy=app.runtime.tidyModel(bot);
      expect(tidy).toMatchObject({model,connectionId,contextWindow:32000,batchWindow:32000,
        fallback:{model,connectionId:original},chatFallback:{connectionId:original,model:'fixture-chat'}});
      const success={choices:[{finish_reason:'stop',message:{content:'{"ok":true}'}}],usage:{prompt_tokens:11,completion_tokens:4}};
      other.setOverride(()=>success);
      await expect(memory.call(memory.settings(bot),'extract','extract',{},new AbortController().signal)).resolves.toMatchObject({ok:true});
      expect(fake.requests).toHaveLength(0);
      other.setOverride(()=>new Response(null,{status:503}));
      fake.setOverride(()=>success);
      await memory.call(memory.settings(bot),'extract','extract',{},new AbortController().signal);
      await assistantCompletion(app.store,{botId:bot,purpose:'compact',instruction:'summary',content:'source',...tidy});
      expect(other.requests.map(r=>r.model)).toEqual([model,model,model]);
      expect(fake.requests.map(r=>r.model)).toEqual([model,model]);
      const version=Number(app.store.connection(connectionId)!.version);
      app.store.saveConnection({id:connectionId,version,name:'Other',provider:'openai',endpoint:other.origin+'/v1',enabled:false});
      expect(app.runtime.tidyModel(bot)).toMatchObject({connectionId:original,model});
      expect(()=>memory.saveGlobal({version:1,enabled:true,fallbackModel:model,fallbackConnectionId:connectionId})).toThrow('不可用');
      app.store.removeConnection({id:connectionId,version:version+1});
      expect(memory.summary()).toMatchObject({modelConnectionId:connectionId});
      expect(app.runtime.tidyModel(bot)).toMatchObject({connectionId:original,model});
      expect(()=>memory.saveGlobal({version:1,enabled:true,model,modelConnectionId:connectionId})).toThrow('不可用');
      memory.saveGlobal({version:1,enabled:true,fallbackModel:''});
      expect(app.runtime.tidyModel(bot)).toMatchObject({connectionId:original,model:'fixture-chat'});
      await expect(memory.call(memory.settings(bot),'extract','extract',{},new AbortController().signal)).rejects.toThrow('记忆模型不可用');
      expect(fake.requests).toHaveLength(2);
    } finally { await other.close(); }
  });
  it('pins pre-migration model IDs to the provider that was default and leaves blank choices automatic', async () => {
    const { app }=await fixture();
    const id=app.store.saveConnection({name:'Selected',provider:'openai',endpoint:'https://selected.example.invalid/v1',
      defaultModel:'model-on-second',apiKey:'synthetic-only'});
    app.store.setDefaultConnection({id});
    app.store.run("UPDATE workspace_memory_settings SET model='pinned',fallback_model='',version=7 WHERE id=1");
    app.store.run('ALTER TABLE workspace_memory_settings DROP COLUMN model_connection_id');
    app.store.run('ALTER TABLE workspace_memory_settings DROP COLUMN fallback_connection_id');
    app.store.run('DELETE FROM schema_migrations WHERE version=95');
    const {CoreStore}=await import('./store.ts');
    for (let round=0;round<2;round++) {
      const reopened=new CoreStore(app.store.dir,app.store.key,'synthetic-token');
      try {
        expect(reopened.get('SELECT * FROM workspace_memory_settings WHERE id=1')).toMatchObject({
          model:'pinned',model_connection_id:id,fallback_connection_id:null,version:7,
        });
        if (!round) reopened.setDefaultConnection({id:'default'});
      } finally { reopened.close(); }
    }
  });
  it('updates both defaults atomically and preserves legacy bindings across switches, toggles and resets', async () => {
    const {app,bot}=await fixture(), memory=app.runtime.memory.personal;
    const original=String(app.store.defaultConnection()!.id);
    const id=app.store.saveConnection({name:'Other',provider:'openai',endpoint:'https://second.example.invalid/v1',apiKey:'synthetic-only'});
    const version=Number(app.store.connection(id)!.version);
    memory.saveGlobal({version:0,enabled:false,model:'fixture-memory',fallbackModel:'backup'});
    expect(()=>app.store.setDefaultConnection({id})).toThrow('选择默认模型');
    expect(()=>app.store.setDefaultConnection({id,model:'other-model',version:version+1})).toThrow('已在其他设备修改');
    expect(app.store.defaultConnection()?.id).toBe(original);
    app.store.setDefaultConnection({id,model:'other-model',version});
    expect(app.store.defaultConnection()).toMatchObject({id,default_model:'other-model'});
    const saved=memory.saveGlobal({version:1,enabled:true,model:'fixture-memory'});
    expect(saved).toMatchObject({modelConnectionId:original,fallbackConnectionId:original});
    expect(app.runtime.tidyModel(bot)).toMatchObject({connectionId:original,model:'fixture-memory'});
    expect(app.store.modelConfig(bot).connectionId).toBe(original);
    expect(app.store.modelConfig(app.store.createBot('合成新助手'))).toMatchObject({connectionId:id,model:'other-model'});
    const cleared=memory.saveGlobal({version:2,enabled:true,model:'',fallbackModel:''});
    expect(cleared).toMatchObject({modelConnectionId:null,fallbackConnectionId:null});
    expect(app.runtime.tidyModel(bot)).toMatchObject({connectionId:original,model:'fixture-chat'});
  });
  it('uses the one-turn connection even when its model ID matches the failed memory model',async()=>{
    const {app,bot,fake}=await fixture(),other=await startFakePersonalMemory();
    try{
      const model='fixture-chat';
      const connectionId=app.store.saveConnection({name:'Other',provider:'openai',endpoint:other.origin+'/v1',defaultModel:model,apiKey:'synthetic-only'});
      app.store.saveModelOptions({connectionId,model,contextWindow:32000,version:0});
      app.runtime.memory.personal.saveGlobal({version:0,enabled:false,model});
      vi.spyOn(app.runtime,'kick').mockImplementation(()=>{});
      const {taskId}=app.agents.send(bot,'本轮换供应商','override-compact',undefined,{newConversation:true,modelSelection:{connectionId,model}});
      const tidy=app.runtime.tidyModel(bot,taskId!);
      expect(tidy).toMatchObject({contextWindow:64000,batchWindow:32000,chatFallback:{connectionId,model}});
      expect(app.runtime.tidyModel(bot)).not.toHaveProperty('chatFallback');
      fake.setOverride(()=>new Response(null,{status:503}));
      await assistantCompletion(app.store,{botId:bot,taskId:taskId!,purpose:'compact',instruction:'summary',content:'source',...tidy});
      expect(fake.requests.map(row=>row.model)).toEqual([model]);
      expect(other.requests.map(row=>row.model)).toEqual([model]);
    }finally{await other.close();}
  });
  it('uses one persistent switch for existing and future assistants and rejects stale changes',async()=>{
    const {app,bot}=await fixture(), memory=app.runtime.memory.personal;
    const other=app.store.createBot('第二助手');
    expect(memory.summary()).toMatchObject({enabled:0,totalTokens:0,incomplete:false});
    memory.saveGlobal({version:0,enabled:true});
    expect(memory.enabled(bot)).toBe(true);expect(memory.enabled(other)).toBe(true);
    const future=app.store.createBot('后来创建的助手');expect(memory.enabled(future)).toBe(true);
    app.agents.publish(future,'user','message','第一条也要保留','first');
    expect(memory.settings(future).cursor_seq).toBe(0);
    const abort=new AbortController();memory['active'].set(abort,bot);
    memory.saveGlobal({version:1,enabled:false});
    expect(abort.signal.aborted).toBe(true);
    for(const target of [bot,other,future])expect(memory.enabled(target)).toBe(false);
    app.agents.publish(future,'user','message','关闭期间的消息','off');
    expect(()=>memory.saveGlobal({version:1,enabled:true})).toThrow('已变化');
    memory.saveGlobal({version:2,enabled:true});
    expect(memory.settings(future).cursor_seq).toBe(2);
    const {CoreStore}=await import('./store.ts');
    const reopened=new CoreStore(app.store.dir,app.store.key,'synthetic-token');
    try{expect(reopened.get('SELECT enabled,version FROM workspace_memory_settings')).toMatchObject({enabled:1,version:3});}finally{reopened.close();}
  });
  it('aggregates lifetime memory tokens without counting compaction or cache twice',async()=>{
    const {app,bot}=await fixture(),other=app.store.createBot('第二助手'),memory=app.runtime.memory.personal;
    for(const [id,target,purpose,input,output,cache] of [['a',bot,'retain',100,20,80],['b',other,'reflect',200,30,100],['c',bot,'compact',999,999,500],['d',bot,'retain',null,null,null]] as const){
      app.store.run('INSERT INTO assistant_usage(id,bot_id,purpose,model,status,reserved_tokens,input_tokens,output_tokens,cache_read,created_at) VALUES(?,?,?,?,?,?,?,?,?,?)',id,target,purpose,'fixture','succeeded',2000,input,output,cache,1);
    }
    expect(memory.summary()).toMatchObject({totalTokens:350,incomplete:true});
    memory.saveGlobal({version:0,enabled:true});memory.saveGlobal({version:1,enabled:false});
    expect(memory.summary()).toMatchObject({totalTokens:350,incomplete:true});
  });
  it('migrates mixed old switches to off without changing saved models or budgets',async()=>{
    const {app,bot}=await fixture(),other=app.store.createBot('旧关闭助手');
    app.runtime.memory.personal.save(bot,{version:0,enabled:true,model:'fixture-memory',dailyBudget:80000});
    app.store.run('UPDATE assistant_memory_settings SET enabled=0 WHERE bot_id=?',other);
    app.store.db.exec('DROP TABLE memory_vectors; DROP TABLE memory_retrieval_settings; DROP TABLE compaction_failures; DROP TABLE assistant_memory_steps; DROP TABLE conversation_episodes; DROP TABLE conversation_episode_search; DROP TABLE conversation_topic_marks; ALTER TABLE assistant_memory_settings DROP COLUMN episode_cursor; DROP TABLE maintenance_runs; DROP INDEX assistant_usage_maintain; ALTER TABLE assistant_usage DROP COLUMN conversation_id; ALTER TABLE model_limit_overrides DROP COLUMN context_budget; DROP TABLE model_calibration; DROP TABLE agent_approval_rules; DROP TABLE workspace_memory_settings; DROP TABLE attachment_objects; DROP TABLE image_model_selections; DROP TABLE image_models; DROP INDEX IF EXISTS personal_connector_account; DROP TABLE personal_feishu_apps; DROP TABLE personal_feishu_messages; DROP TABLE personal_feishu_outbound; DELETE FROM schema_migrations WHERE version>=16 AND version<=35;');
    app.store.db.exec('ALTER TABLE personal_connectors DROP COLUMN provider; ALTER TABLE personal_connectors DROP COLUMN account; ALTER TABLE personal_connectors DROP COLUMN kind;');
    const {CoreStore}=await import('./store.ts');
    const reopened=new CoreStore(app.store.dir,app.store.key,'synthetic-token');
    try {
      expect(reopened.get('SELECT version FROM schema_migrations WHERE version=29')?.version).toBe(29);
      expect(reopened.get('SELECT version FROM schema_migrations WHERE version=30')?.version).toBe(30);
      expect(reopened.get('SELECT version FROM schema_migrations WHERE version=31')?.version).toBe(31);
      expect(reopened.get('SELECT version FROM schema_migrations WHERE version=32')?.version).toBe(32);
      expect(reopened.get('SELECT version FROM schema_migrations WHERE version=33')?.version).toBe(33);
      expect(reopened.get('SELECT COUNT(*) n FROM memory_vectors')?.n).toBe(0);
      expect(reopened.get('SELECT COUNT(*) n FROM memory_retrieval_settings')?.n).toBe(0);
      for (const name of ['assistant_memory_search','conversation_episode_search','memory_search']) expect(String(reopened.get('SELECT sql FROM sqlite_master WHERE name=?',name)?.sql)).toContain("tokenize='trigram'");      expect(reopened.get('SELECT COUNT(*) n FROM assistant_memory_steps')?.n).toBe(0);
      expect(reopened.get('SELECT COUNT(*) n FROM compaction_failures')?.n).toBe(0);
      expect(reopened.get('SELECT COUNT(*) n FROM conversation_episodes')?.n).toBe(0);
      expect(reopened.get('SELECT COUNT(*) n FROM conversation_episode_search')?.n).toBe(0);
      expect(reopened.get('SELECT COUNT(*) n FROM conversation_topic_marks')?.n).toBe(0);
      expect(reopened.get("SELECT COUNT(*) n FROM pragma_table_info('assistant_memory_settings') WHERE name='episode_cursor'")?.n).toBe(1);
      expect(reopened.get('SELECT COUNT(*) n FROM maintenance_runs')?.n).toBe(0);
      expect(reopened.get("SELECT COUNT(*) n FROM pragma_table_info('assistant_usage') WHERE name='conversation_id'")?.n).toBe(1);
      expect(reopened.get("SELECT COUNT(*) n FROM pragma_table_info('model_limit_overrides') WHERE name='context_budget'")?.n).toBe(1);
      expect(reopened.get('SELECT COUNT(*) n FROM model_calibration')?.n).toBe(0);
      expect(reopened.get('SELECT enabled FROM workspace_memory_settings')?.enabled).toBe(0);
      expect(reopened.all('SELECT enabled FROM assistant_memory_settings').every(row=>row.enabled===0)).toBe(true);
      expect(reopened.get('SELECT model,daily_budget FROM assistant_memory_settings WHERE bot_id=?',bot)).toMatchObject({model:'fixture-memory',daily_budget:80000});
    } finally {reopened.close();}
  });
  it('exposes the global switch through authenticated routes and refuses old per-assistant writes',async()=>{
    const {app,bot}=await fixture();
    const post=(route:string,data:unknown,token='synthetic-token')=>fetch(app.origin+'/api/memory/'+route,{method:'POST',headers:{Authorization:'Bearer '+token,'Content-Type':'application/json'},body:JSON.stringify(data)});
    expect((await post('summary',{},'invalid')).status).toBe(401);
    expect(await (await post('settings',{version:0,enabled:true})).json()).toMatchObject({enabled:1,version:1});
    expect((await post('settings',{botId:bot,version:1,enabled:false})).ok).toBe(false);
    expect(await (await post('summary',{})).json()).toMatchObject({enabled:1});
  });
  it('keeps full turns beyond twelve messages in the same logical conversation',async()=>{
    const {app,fake,bot}=await fixture();
    for(let n=0;n<15;n++){
      const task=app.agents.send(bot,n?'继续第'+n+'轮':'只讨论，不部署。唯一标记 INITIAL-REFERENCE','round-'+n).taskId;
      await wait(()=>app.store.get('SELECT status FROM tasks WHERE id=?',task)?.status==='succeeded',app);
      await wait(()=>!app.runtime.workers.size,app);
    }
    expect(app.store.all('SELECT DISTINCT conversation_id FROM tasks WHERE bot_id=?',bot)).toHaveLength(1);
    expect(JSON.stringify(fake.requests.at(-1))).toContain('INITIAL-REFERENCE');
    expect((fake.requests.at(-1)?.tools as Array<{ function?: { name?: string } }>)?.map(tool => tool.function?.name)).toEqual(['broker', 'computer_use']);
    expect(app.store.all('SELECT * FROM agent_messages WHERE bot_id=?',bot)).toHaveLength(30);
    expect(app.store.get('SELECT cache_read FROM model_invocations ORDER BY created_at DESC LIMIT 1')?.cache_read).toBe(100);
  },90000);
  it('compacts repeatedly without deleting originals and exposes entry references',async()=>{
    const {app,fake,bot}=await fixture();
    for(let n=0;n<10;n++){
      const task=app.agents.send(bot,(n?'旧讨论资料':'只讨论，不部署。INITIAL-REFERENCE')+'。合成资料'.repeat(1800),'long-'+n).taskId;
      await wait(()=>app.store.get('SELECT status FROM tasks WHERE id=?',task)?.status==='succeeded',app);await wait(()=>!app.runtime.workers.size,app);
    }
    const checkpoints=app.store.all('SELECT * FROM context_checkpoints');expect(checkpoints.length).toBeGreaterThan(1);
    expect(app.store.all('SELECT * FROM agent_messages WHERE bot_id=?',bot)).toHaveLength(20);
    expect(JSON.stringify(fake.requests.at(-1))).toContain('只讨论，不部署');
    expect(app.agents.search(bot,'entry:'+checkpoints[0].first_entry)).toHaveLength(1);
    expect(app.runtime.memory.personal.monitor(bot).groups.some(row=>row.purpose==='compact')).toBe(true);
  },90000);
  it('starts after opt-in, uses selected model, merges facts into a grounded topic and reports usage',async()=>{
    const {app,fake,bot}=await fixture(),memory=app.runtime.memory.personal;
    app.agents.publish(bot,'user','message','旧历史不得自动导入','old');
    memory.save(bot,{version:0,enabled:true,model:'fixture-memory',dailyBudget:100000});
    app.agents.publish(bot,'user','message','这个项目先讨论完整方案，再实现','new');
    await memory.flush();
    // One extraction call and one topic merge; the migration of an empty memory makes no call.
    expect(fake.requests).toHaveLength(2);expect(fake.requests.every(request=>request.model==='fixture-memory')).toBe(true);
    expect(JSON.stringify(fake.requests)).not.toContain('旧历史不得自动导入');
    expect(memory.rows(bot).map(row=>row.kind).sort()).toEqual(['fact','topic']);
    expect(memory.monitor(bot).totals).toMatchObject({input_tokens:800,output_tokens:160,cache_read:200,unknown_calls:0});
    expect(await memory.recall(bot,'完全无关的天气')).toEqual([]);
    const recalled=await memory.recall(bot,'讨论完整方案');expect(recalled).toHaveLength(1);expect(recalled[0]).toMatchObject({kind:'topic',sourceClass:'synthesized'});
    expect(app.runtime.memory.expand(bot,recalled[0].refs[0]).content).toContain('讨论完整方案');
    const other=app.store.createBot('另一助手');expect(()=>app.runtime.memory.expand(other,recalled[0].refs[0])).toThrow();
  });
  it('runs uncapped when memory daily budgets are suspended, records usage, and refuses invented provenance atomically',async()=>{
    const {app,fake,bot}=await fixture(),memory=app.runtime.memory.personal;
    memory.save(bot,{version:0,enabled:true,model:'fixture-memory',dailyBudget:100});app.agents.publish(bot,'user','message','记住项目约束','source');
    await memory.flush();
    expect(fake.requests.length).toBeGreaterThan(0);expect(memory.rows(bot).length).toBeGreaterThan(0);
    expect(app.store.all("SELECT purpose,status,input_tokens,output_tokens FROM assistant_usage WHERE bot_id=? AND purpose='retain'",bot)).toHaveLength(1);
    app.agents.publish(bot,'user','message','另一条待校验约束','source-2');
    app.store.run('UPDATE assistant_memory_settings SET next_attempt=0 WHERE bot_id=?',bot);
    fake.setOverride(()=>({choices:[{message:{content:JSON.stringify({items:[{kind:'fact',title:'伪造',content:'没有来源',sources:['unseen-source']}]})},finish_reason:'stop'}]}));
    await memory.flush();expect(memory.monitor(bot).pending).toBe(1);expect(memory.monitor(bot).totals?.unknown_calls).toBe(1);
  });
  it('rejects a late result after disabling, and does not consume its source cursor',async()=>{
    const {app,fake,bot}=await fixture(),memory=app.runtime.memory.personal;
    memory.save(bot,{version:0,enabled:true,dailyBudget:100000});app.agents.publish(bot,'user','message','尚未提取的偏好','source');
    let release!:()=>void;fake.setOverride(async()=>{await new Promise<void>(resolve=>{release=resolve;});return undefined;});
    const job=memory.flush();await wait(()=>!!release,app);
    memory.save(bot,{version:1,enabled:false,dailyBudget:100000});release();await job;
    expect(memory.rows(bot)).toHaveLength(0);expect(memory.settings(bot).cursor_seq).toBe(0);expect(await memory.recall(bot,'偏好')).toEqual([]);
  });
  it('does not store incomplete summaries, counts unknown usage, and handles Anthropic cache totals',async()=>{
    const {app,fake,bot}=await fixture();
    fake.setOverride(()=>({choices:[{message:{content:'partial'},finish_reason:'length'}],usage:{prompt_tokens:50,completion_tokens:10}}));
    await expect(assistantCompletion(app.store,{botId:bot,purpose:'compact',instruction:'summary',content:'source'})).rejects.toThrow('未完整结束');
    expect(app.store.get('SELECT status FROM assistant_usage')?.status).toBe('invalid');
    app.store.saveConfig({provider:'anthropic',endpoint:fake.origin,model:'fixture-chat',apiKey:'synthetic-only'});
    fake.setOverride(()=>({content:[{type:'text',text:'完整'}],stop_reason:'end_turn',usage:{input_tokens:20,output_tokens:5,cache_read_input_tokens:100,cache_creation_input_tokens:30}}));
    await assistantCompletion(app.store,{botId:bot,purpose:'retain',instruction:'summary',content:'source'});
    expect(app.store.get('SELECT input_tokens,cache_read,cache_write FROM assistant_usage ORDER BY created_at DESC LIMIT 1')).toMatchObject({input_tokens:150,cache_read:100,cache_write:30});
  });
  it('forgets original and derived memories without resurrecting background content',async()=>{
    const {app,bot}=await fixture(),memory=app.runtime.memory.personal;
    memory.save(bot,{version:0,enabled:true,dailyBudget:100000});app.agents.publish(bot,'user','message','待遗忘的合成偏好','source');await memory.flush();
    const plan=app.runtime.memory.privacy.preview(bot,{query:'待遗忘'});app.runtime.memory.forget(bot,{query:'待遗忘'},plan.revision);
    expect(app.store.all('SELECT * FROM assistant_memories')).toHaveLength(0);
    expect(app.store.all('SELECT * FROM assistant_memory_versions')).toHaveLength(0);
    expect(app.store.get('SELECT content FROM agent_messages')?.content).toBe('[已遗忘]');
    expect(hash('[已遗忘]')).not.toBe(hash('待遗忘的合成偏好'));
  });
  it('checks tool continuations and preserves paired tool calls during compaction',async()=>{
    const {app,fake,bot}=await fixture();
    const note=app.runtime.memory.write(bot,{title:'合成资料',content:'资料'.repeat(10000)});
    const first=app.agents.send(bot,'保留初始约束。'+'旧材料'.repeat(5000),'tool-setup').taskId;
    await wait(()=>app.store.get('SELECT status FROM tasks WHERE id=?',first)?.status==='succeeded',app);await wait(()=>!app.runtime.workers.size,app);
    fake.scripts.push({action:'memory.read',args:{documentId:note.documentId}},'已读取资料');
    const task=app.agents.send(bot,'读取资料，遵守初始约束','tool-followup').taskId;
    await wait(()=>app.store.get('SELECT status FROM tasks WHERE id=?',task)?.status==='succeeded',app);await wait(()=>!app.runtime.workers.size,app);
    const requests=fake.requests.filter(row=>row.stream);
    const last=requests.at(-1)!;expect((last.tools as Array<{ function?: { name?: string } }>).map(tool => tool.function?.name)).toEqual(['broker', 'computer_use']);
    const messages=last.messages as Array<{role:string;tool_call_id?:string;tool_calls?:Array<{id:string}>}>;
    const resultIndex=messages.findIndex(row=>row.role==='tool');expect(resultIndex).toBeGreaterThan(0);
    expect(messages.slice(0,resultIndex).some(row=>row.tool_calls?.some(call=>call.id===messages[resultIndex].tool_call_id))).toBe(true);
    expect(app.store.all('SELECT * FROM context_checkpoints').length).toBeGreaterThan(0);
  },60000);
  const turn=async(app:Fixture['app'],bot:string,text:string,key:string,status='succeeded')=>{
    const task=app.agents.send(bot,text,key).taskId;
    await wait(()=>app.store.get('SELECT status FROM tasks WHERE id=?',task)?.status===status,app);
    // A failed task is reported by wait() as an error while its worker is still closing.
    while(app.runtime.workers.size)await new Promise(resolve=>setTimeout(resolve,20));
    return task;
  };
  const streamed=(fake:Fixture['fake'])=>fake.requests.filter(row=>row.stream);
  it('stores the projection as rows and calibrates the model from each completed receipt',async()=>{
    const {app,fake,bot}=await fixture();
    fake.setUsageScale(.5);
    await turn(app,bot,'第一轮：只讨论。','calibrate-one');await turn(app,bot,'第二轮：继续。','calibrate-two');
    const runtime=String(app.store.get('SELECT id FROM runtime_sessions WHERE bot_id=?',bot)!.id),projection=app.runtime.projection;
    const stored=projection.load(runtime)!;
    expect(stored[0].type).toBe('session');
    expect(projection.db.prepare('SELECT seq FROM projection_entries WHERE runtime_id=? ORDER BY seq').all(runtime).map(row=>row.seq)).toEqual(stored.map((_,index)=>index));
    expect(projection.db.prepare('SELECT COUNT(*) n FROM projections').get()?.n).toBe(0);
    const config=app.store.modelConfig(),row=app.store.get('SELECT * FROM model_calibration')!;
    expect(row).toMatchObject({provider:config.provider,endpoint:config.endpoint,model:config.model});
    expect(Number(row.samples)).toBe(streamed(fake).length);expect(Number(row.ratio)).toBeGreaterThan(.45);expect(Number(row.ratio)).toBeLessThan(.55);
    expect(app.store.calibration.ratio(config)).toBe(Number(row.ratio));
    // The receipt's input is what the provider reported, i.e. half the offline estimate of the request.
    const last=streamed(fake).at(-1)!,input=Number(app.store.get('SELECT input_tokens FROM model_invocations ORDER BY created_at DESC LIMIT 1')!.input_tokens);
    expect(input).toBeGreaterThan(tokens(last)*.45);expect(input).toBeLessThan(tokens(last)*.55);
  },60000);
  // Three 10240-character turns put the raw estimate just below H and 90% of the 64,000-token window
  // (the count behind that line also carries the prompt, whose memory section is a few hundred tokens longer than it was; the broker description and prompt grew again with user topics, hence 10240 characters.)
  const ballast='合成资料'.repeat(2560);
  it.each([false,true])('reuses the live chat prefix without exposing a summarizer tool proposal (proposal=%s)',async(propose)=>{
    const {app,bot,fake}=await fixture();
    app.runtime.memory.personal.saveGlobal({version:0,enabled:false,model:'fixture-memory'});
    await turn(app,bot,'历史甲 '+ballast,'prefix-a');
    const prior=await turn(app,bot,'历史乙 '+ballast,'prefix-b');
    // Simulate a recent, substantial provider receipt, without retaining any payload in Core.
    app.store.run("UPDATE model_invocations SET cache_read=input_tokens-100 WHERE run_id IN (SELECT id FROM task_runs WHERE task_id=?)",prior);
    const previous=streamed(fake).at(-1)!;
    fake.scripts.push(propose ? {action:'agent.directory',args:{}} : JSON.stringify({history:'合成历史摘要'}),'本轮回答');
    const task=await turn(app,bot,'本轮目标 '+ballast,'prefix-c');
    const prefix=streamed(fake).at(-2)!;
    expect(prefix.model).toBe('fixture-chat');
    expect(prefix.tools).toEqual(previous.tools);
    const priorMessages=previous.messages as Wire[], messages=prefix.messages as Wire[];
    const reminder=priorMessages.findIndex(m=>typeof m.content==='string'&&m.content.startsWith('<system-reminder>'));
    expect(reminder).toBeGreaterThan(1);
    expect(messages.slice(0,reminder)).toEqual(priorMessages.slice(0,reminder));
    expect(JSON.stringify(messages.at(-1))).toContain('仅整理以上历史');
    expect(JSON.stringify(messages)).not.toContain('本轮目标');
    const answer=JSON.stringify(streamed(fake).at(-1));
    expect(answer).toContain('本轮目标');
    expect(answer).not.toContain('仅整理以上历史');
    expect(app.store.all('SELECT id FROM tool_calls WHERE task_id=?',task)).toHaveLength(0);
    expect(app.store.get('SELECT result_summary FROM tasks WHERE id=?',task)?.result_summary).toBe('本轮回答');
    const usage=app.store.get("SELECT i.status FROM model_invocations i JOIN task_runs r ON r.id=i.run_id WHERE r.task_id=? AND i.purpose='compact'",task);
    expect(usage?.status).toBe(propose?'failed':'succeeded');
    if(propose)expect(fake.requests.some(row=>!row.stream&&row.model==='fixture-memory')).toBe(true);
    else {
      expect(answer).toContain('合成历史摘要');
      expect(fake.requests.every(row=>row.stream)).toBe(true);
    }
  },120000);
  it('starts reduction on the calibrated count: a low ratio does not delay it past the raw 90% net, a high one brings it forward',async()=>{
    // Three turns pass the live fold threshold before the 90% safety limit.
    const control=await fixture();
    for(const n of [0,1,2])await turn(control.app,control.bot,`第${n}轮 ${ballast}`,'control-'+n);
    expect(control.app.store.all('SELECT * FROM context_checkpoints').length).toBeGreaterThan(0);
    expect(JSON.stringify(streamed(control.fake).at(-1))).not.toContain('第0轮');
    // Receipts that read 30% above the estimate: the calibrated count reaches H first.
    const high=await fixture();
    high.fake.setUsageScale(1.3);high.app.store.calibration.record(high.app.store.modelConfig(),2600,2000);
    for(const n of [0,1,2])await turn(high.app,high.bot,`第${n}轮 ${ballast}`,'high-'+n);
    expect(high.app.store.all('SELECT * FROM context_checkpoints').length).toBeGreaterThan(0);
    expect(tokens(streamed(high.fake).at(-1))).toBeLessThan(64000-256);
    const {app,fake,bot}=await fixture();
    fake.setUsageScale(.5);app.store.calibration.record(app.store.modelConfig(),1000,2000);
    for(const n of [0,1,2])await turn(app,bot,`第${n}轮 ${ballast}`,'calibrated-'+n);
    const last=streamed(fake).at(-1)!,raw=tokens(last);
    expect(raw).toBeGreaterThan(48000);expect(raw).toBeLessThan(64000*.9);
    expect(app.store.all('SELECT * FROM context_checkpoints')).toHaveLength(0);
    expect(app.runtime.projection.load(String(app.store.get('SELECT id FROM runtime_sessions WHERE bot_id=?',bot)!.id))!.some(entry=>entry.type==='compaction'||entry.type==='context_edit')).toBe(false);
    expect(JSON.stringify(last)).toContain('第0轮');
    expect(fake.requests.every(row=>row.stream)).toBe(true);
    // The raw estimate reaches 90% of the window: reduction starts however low the ratio reads.
    await turn(app,bot,`第3轮 ${ballast}`,'calibrated-3');
    expect(app.store.all('SELECT * FROM context_checkpoints').length).toBeGreaterThan(0);
    expect(tokens(streamed(fake).at(-1))).toBeLessThan(64000-256);
  },180000);
  it('keeps the raw estimate for capacity: a request that reduction cannot fit is refused however the ratio reads',async()=>{
    const {app,fake,bot}=await fixture();
    app.store.saveConfig({provider:'openai',endpoint:fake.origin+'/v1',model:'fixture-chat',contextWindow:40000,maxOutputTokens:4096});
    fake.setUsageScale(.3);app.store.calibration.record(app.store.modelConfig(),1000,10000);
    expect(app.store.calibration.ratio(app.store.modelConfig())).toBe(.3);
    // About 55,000 raw tokens in one input: 16,500 calibrated, far below the 32,000 trigger, but above the 40,000 window.
    const task=await turn(app,bot,'合成资料'.repeat(8000),'oversize','failed');
    // The raw count tripped the 90% window line, not the calibrated limit: the message names that line.
    expect(app.store.get('SELECT result_summary FROM tasks WHERE id=?',task)?.result_summary).toMatch(/^资料太多，超过了模型一次能读的量（约 [\d.]+ 万 Token，已到模型窗口 4\.0 万的九成）。/);
    expect(fake.requests).toHaveLength(0);expect(app.store.all('SELECT * FROM context_checkpoints')).toHaveLength(0);
  },60000);
  const seedCalibration=(app:Fixture['app'],ratio:number,samples:number)=>{
    const cfg=app.store.modelConfig();
    app.store.run('INSERT OR REPLACE INTO model_calibration(provider,endpoint,model,ratio,samples,updated_at) VALUES(?,?,?,?,?,?)',cfg.provider,cfg.endpoint,cfg.model,ratio,samples,Date.now());
  };
  it('trusts calibration 0.687 with >=20 receipts: raw >90% at ~65% calibrated succeeds without docking max_tokens, and reaches fold with warm prefix summary',async()=>{
    const {app,fake,bot}=await fixture();
    seedCalibration(app,0.687,20);
    fake.setUsageScale(0.687);
    // Raw ~62k (>90% of 64k = 57.6k), calibrated ~43k (~67% -> tidy): succeeds without "资料太多" and keeps full max_tokens.
    const task=await turn(app,bot,'合成资料'.repeat(7700),'trusted-tidy');
    expect(app.store.get('SELECT status FROM tasks WHERE id=?',task)?.status).toBe('succeeded');
    const sent=streamed(fake).at(-1)!;
    expect(tokens(sent)).toBeGreaterThan(64000*.9);
    expect(Number(sent.max_tokens)).toBe(4096);

    // With trusted 0.687, raw >100% (~73k) is ~78% calibrated -> reaches fold and runs foldHistory(true) on warm cache.
    const warm=await fixture();
    warm.app.runtime.memory.personal.saveGlobal({version:0,enabled:false,model:'fixture-memory'});
    seedCalibration(warm.app,0.687,25);
    warm.fake.setUsageScale(0.687);
    await turn(warm.app,warm.bot,'历史甲 '+'合成资料'.repeat(3000),'trusted-fold-1');
    const prior=await turn(warm.app,warm.bot,'历史乙 '+'合成资料'.repeat(3000),'trusted-fold-2');
    warm.app.store.run('UPDATE model_invocations SET cache_read=input_tokens-100 WHERE run_id IN (SELECT id FROM task_runs WHERE task_id=?)',prior);
    warm.fake.scripts.push(JSON.stringify({history:'可信系数暖缓存摘要'}),'本轮回答');
    await turn(warm.app,warm.bot,'本轮目标 '+'合成资料'.repeat(3500),'trusted-fold-3');
    expect(JSON.stringify(streamed(warm.fake).at(-2)!)).toContain('仅整理以上历史');
    expect(warm.fake.requests.every(row=>row.stream)).toBe(true);
    expect(JSON.stringify(streamed(warm.fake).at(-1)!)).toContain('可信系数暖缓存摘要');
  },120000);
  it('keeps the raw 90% safety net when receipts < 20 or ratio < 0.4',async()=>{
    for(const [label,ratio,samples] of [['few-samples',0.687,19],['low-ratio',0.35,25]] as const){
      const {app,fake,bot}=await fixture();
      app.store.saveConfig({provider:'openai',endpoint:fake.origin+'/v1',model:'fixture-chat',contextWindow:40000,maxOutputTokens:4096});
      seedCalibration(app,ratio,samples);
      const task=await turn(app,bot,'合成资料'.repeat(8000),'guard-'+label,'failed');
      expect(app.store.get('SELECT result_summary FROM tasks WHERE id=?',task)?.result_summary).toMatch(/^资料太多，超过了模型一次能读的量（约 [\d.]+ 万 Token，已到模型窗口 4\.0 万的九成）。/);
      expect(fake.requests).toHaveLength(0);
    }
  },60000);
  it('raises calibration conservatively within a task when a provider receipt exceeds the stored ratio',async()=>{
    const {app,fake,bot}=await fixture();
    seedCalibration(app,0.687,25);
    fake.setUsageScale(1.15);
    const doc1=app.runtime.memory.write(bot,{title:'首份资料',content:'FIRST-TOOL-HEAD '+'资料'.repeat(4200)+' FIRST-TOOL-MID '+'资料'.repeat(4200)});
    const doc2=app.runtime.memory.write(bot,{title:'次份资料',content:'SECOND-TOOL '+'信息'.repeat(3000)});
    fake.scripts.push({action:'memory.read',args:{documentId:doc1.documentId}},{action:'memory.read',args:{documentId:doc2.documentId}},'完成');
    await turn(app,bot,'依次读取两份资料','recalibrate-task');
    // Call 1 receipt (~1.15x) raised the in-task ratio so Call 3 crossed urgent and collapsed doc1 locally; 0.687 would have left it untouched.
    const last=JSON.stringify(streamed(fake).at(-1)!);
    expect(last).toContain('工具结果已收起');
    expect(last).toContain('SECOND-TOOL');
    expect(last).not.toContain('FIRST-TOOL-MID');
    // Core's persisted DB calibration stays on EMA rather than jumping directly to 1.15.
    expect(app.store.calibration.ratio(app.store.modelConfig())).toBeLessThan(1.0);
  },90000);
  it('retries once with local-only relief on provider context overflow without replaying tools or duplicating text, and fails cleanly if the retry overflows too',async()=>{
    const {app,fake,bot}=await fixture();
    const oldDoc=app.runtime.memory.write(bot,{title:'旧资料',content:'OVERFLOW-OLD-HEAD '+'资料'.repeat(2000)+' OVERFLOW-OLD-MID '+'资料'.repeat(2000)});
    fake.scripts.push({action:'memory.read',args:{documentId:oldDoc.documentId}},'第一轮完成');
    await turn(app,bot,'第一轮：读取旧资料','overflow-1');
    await turn(app,bot,'第二轮：继续','overflow-2');
    const curDoc=app.runtime.memory.write(bot,{title:'本轮资料',content:'OVERFLOW-CUR '+'信息'.repeat(500)});
    fake.scripts.push({action:'memory.read',args:{documentId:curDoc.documentId}},'重试后成功回答');
    let streamCount=0;
    fake.setOverride(body=>{
      if(!body.stream)return undefined;
      streamCount++;
      if(streamCount===2){
        return new Response(JSON.stringify({error:{message:"This model's maximum context length is 64000 tokens. However, your messages resulted in 70000 tokens.",type:'invalid_request_error',code:'context_length_exceeded'}}),{status:400,headers:{'Content-Type':'application/json'}});
      }
      return undefined;
    });
    const beforeSummarizer=fake.requests.filter(row=>!row.stream).length;
    const task=await turn(app,bot,'第三轮：读取本轮资料并回答','overflow-3');
    fake.setOverride(undefined);
    expect(app.store.get('SELECT status,result_summary FROM tasks WHERE id=?',task)).toMatchObject({status:'succeeded',result_summary:'重试后成功回答'});
    // Tool executed once; no summarizer model calls during retry; rejected attempt recorded as failed and omitted from retry context.
    expect(app.store.all('SELECT id FROM tool_calls WHERE task_id=?',task)).toHaveLength(1);
    expect(fake.requests.filter(row=>!row.stream)).toHaveLength(beforeSummarizer);
    const invocations=app.store.all('SELECT i.status FROM model_invocations i JOIN task_runs r ON r.id=i.run_id WHERE r.task_id=? ORDER BY i.created_at,i.rowid',task).map(row=>row.status);
    expect(invocations).toEqual(['succeeded','failed','succeeded']);
    const retryRequest=JSON.stringify(streamed(fake).at(-1)!);
    expect(retryRequest).not.toContain('maximum context length');
    expect(retryRequest).not.toContain('OVERFLOW-OLD-MID');
    expect(retryRequest).toContain('OVERFLOW-CUR');
    expect(app.store.all("SELECT content FROM agent_messages WHERE task_id=? AND role='assistant'",task).map(row=>row.content)).toEqual(['重试后成功回答']);

    // Second overflow on retry fails cleanly after 1 retry (2 attempts total).
    const twice=await fixture();
    const docTwice=twice.app.runtime.memory.write(twice.bot,{title:'旧资料',content:'TWICE-OLD '+'资料'.repeat(2000)+' TWICE-MID '+'资料'.repeat(2000)});
    twice.fake.scripts.push({action:'memory.read',args:{documentId:docTwice.documentId}},'第一轮完成');
    await turn(twice.app,twice.bot,'第一轮','twice-1');
    await turn(twice.app,twice.bot,'第二轮','twice-2');
    const beforeTwice=streamed(twice.fake).length;
    twice.fake.setOverride(body=>body.stream?new Response(JSON.stringify({error:{message:'prompt is too long: 80000 tokens > 64000 maximum',type:'invalid_request_error'}}),{status:400,headers:{'Content-Type':'application/json'}}):undefined);
    const failedTask=await turn(twice.app,twice.bot,'第三轮','twice-3','failed');
    expect(streamed(twice.fake).length-beforeTwice).toBe(2);
    const failedInvocations=twice.app.store.all('SELECT i.status FROM model_invocations i JOIN task_runs r ON r.id=i.run_id WHERE r.task_id=? ORDER BY i.created_at,i.rowid',failedTask).map(row=>row.status);
    expect(failedInvocations).toEqual(['failed','failed']);
    expect(String(twice.app.store.get('SELECT result_summary FROM tasks WHERE id=?',failedTask)?.result_summary)).toContain('内容超出模型上下文长度');
  },180000);
  it('does not retry on HTTP 429 rate limits, quota errors or ordinary HTTP 400 errors',async()=>{
    const cases=[
      ['rate-limit',429,{error:{message:'Rate limit exceeded',type:'rate_limit_error'}}],
      ['ordinary-400',400,{error:{message:'Invalid parameter: temperature must be <= 2',type:'invalid_request_error'}}],
      ['quota',400,{error:{message:'insufficient_quota: credit balance is too low',type:'insufficient_quota'}}],
    ] as const;
    for(const [label,status,body] of cases){
      const {app,fake,bot}=await fixture();
      fake.setOverride(req=>req.stream?new Response(JSON.stringify(body),{status,headers:{'Content-Type':'application/json'}}):undefined);
      const task=await turn(app,bot,'测试非溢出错误','no-retry-'+label,'failed');
      expect(streamed(fake)).toHaveLength(1);
      const statuses=app.store.all('SELECT i.status FROM model_invocations i JOIN task_runs r ON r.id=i.run_id WHERE r.task_id=?',task).map(row=>row.status);
      expect(statuses).toEqual(['failed']);
    }
  },120000);
  type Wire={role:string;content:unknown;tool_calls?:unknown};
  const configure=(app:Fixture['app'],fake:Fixture['fake'],extra:Record<string,unknown>)=>app.store.saveConfig({provider:'openai',endpoint:fake.origin+'/v1',model:'fixture-chat',maxOutputTokens:4096,...extra});
  const bigDoc=(app:Fixture['app'],bot:string,label:string)=>app.runtime.memory.write(bot,{title:label,content:`${label} `+'资料'.repeat(1500)});
  const runtimeOf=(app:Fixture['app'],bot:string)=>String(app.store.get('SELECT id FROM runtime_sessions WHERE bot_id=?',bot)!.id);
  const withoutSystem=(request:Record<string,unknown>)=>JSON.stringify((request.messages as Wire[]).filter(message=>message.role!=='system'&&message.role!=='developer'));
  // The prefix of every request, minus the per-request volatile block, must be a byte-identical prefix of the next request.
  const expectStablePrefixes=(fake:Fixture['fake'])=>{
    const requests=fake.requests.filter(row=>row.stream).map(row=>(row.messages as Wire[]).filter(message=>!(message.role==='user'&&typeof message.content==='string'&&message.content.startsWith('<system-reminder>'))));
    expect(requests.length).toBeGreaterThan(2);
    for(const [index,messages] of requests.slice(1).entries())expect(JSON.stringify(messages.slice(0,requests[index].length))).toBe(JSON.stringify(requests[index]));
  };
  it('does not start live reduction just because a low idle threshold was configured',async()=>{
    const {app,fake,bot}=await fixture();
    // S = 12,000 tokens; the input budget H is 160,000. Three results of ~13,500 tokens each put the context far above S.
    configure(app,fake,{contextWindow:200000,contextBudget:12000});
    const notes=['BUDGET-RESULT-0','BUDGET-RESULT-1','BUDGET-RESULT-2'].map(label=>bigDoc(app,bot,label));
    fake.scripts.push(...notes.flatMap((note,index)=>[{action:'memory.read',args:{documentId:note.documentId}},`第${index}轮完成`]));
    for(const [index] of notes.entries())await turn(app,bot,`读取资料 ${index}`,`budget-${index}`);
    await turn(app,bot,'继续','budget-more');
    const last=withoutSystem(streamed(fake).at(-1)!);
    for(const label of ['BUDGET-RESULT-0','BUDGET-RESULT-1','BUDGET-RESULT-2'])expect(last).toContain(label);
    expect(tokens(streamed(fake).at(-1))).toBeGreaterThan(12000);
    // No summarizer call, no checkpoint, no edit: the history the cache holds is never touched.
    expect(fake.requests.every(row=>row.stream)).toBe(true);
    expect(app.store.all('SELECT * FROM context_checkpoints')).toHaveLength(0);
    expect(app.runtime.projection.load(runtimeOf(app,bot))!.some(entry=>entry.type==='compaction'||entry.type==='context_edit')).toBe(false);
    expectStablePrefixes(fake);
  },120000);
  it('resolves the soft threshold: default min(256k, 80% of the window, H − 2k), an explicit value wins within that cap',async()=>{
    const {app,fake}=await fixture();
    configure(app,fake,{contextWindow:400000});
    expect(app.store.modelConfig().contextBudget).toBe(256000);
    configure(app,fake,{contextWindow:64000});
    expect(app.store.modelConfig().contextBudget).toBe(51200);
    configure(app,fake,{contextWindow:400000,contextBudget:200000});
    expect(app.store.modelConfig().contextBudget).toBe(200000);
    configure(app,fake,{contextWindow:400000,contextBudget:900000});
    expect(app.store.modelConfig().contextBudget).toBe(320000);
    configure(app,fake,{contextWindow:1000000,contextBudget:null});
    expect(app.store.modelConfig().contextBudget).toBe(256000);
  });
  it('reduces earlier calls within a long turn under urgent pressure and leaves the next turn alone',async()=>{
    const {app,fake,bot}=await fixture();
    // The active turn can grow through the idle threshold before its own older calls are summarized.
    configure(app,fake,{contextWindow:60000,contextBudget:30000});
    expect(app.store.modelConfig().contextBudget).toBe(30000);
    const notes=Array.from({length:10},(_,i)=>bigDoc(app,bot,`STAGE-${i}`));
    fake.scripts.push(...notes.map(note=>({action:'memory.read',args:{documentId:note.documentId}})),'完成');
    await turn(app,bot,'逐个读取资料','stage-one');
    const sizes=streamed(fake).map(row=>tokens(row));
    const first=sizes.findIndex((_,index)=>index>0&&sizes[index]<sizes[index-1]);
    // Earlier calls of the live turn stay intact until the urgent threshold.
    expect(first).toBeGreaterThan(1);
    expect(sizes.slice(0,first).some(size=>size>30000)).toBe(true);
    for(const size of sizes.slice(0,first))expect(size).toBeLessThan(53856+2000);
    // The reduction works towards 35% of the window while retaining the latest tool group.
    expect(sizes[first]).toBeLessThan(sizes[first-1]-8000);
    const edits=app.runtime.projection.load(runtimeOf(app,bot))!.filter(entry=>entry.type==='context_edit');
    expect(edits.length).toBeGreaterThanOrEqual(2);
    expect(fake.requests.every(row=>row.stream)).toBe(true);
    const after=app.store.all('SELECT * FROM context_checkpoints').length;
    await turn(app,bot,'继续','stage-two');
    expect(app.store.all('SELECT * FROM context_checkpoints').length).toBe(after);
    expect(tokens(streamed(fake).at(-1))).toBeLessThan(53856);
  },120000);
  it('never collapses tool results of older turns while the context is at or below the soft threshold',async()=>{
    const {app,fake,bot}=await fixture();
    const one=bigDoc(app,bot,'DIGEST-ONE'),two=bigDoc(app,bot,'DIGEST-TWO');
    fake.scripts.push({action:'agent.directory',args:{}},{action:'memory.read',args:{documentId:one.documentId}},'第一轮完成',{action:'memory.read',args:{documentId:two.documentId}},'第二轮完成');
    for(const [index,text] of ['第一轮：读取资料','第二轮：读取另一份资料','第三轮：只讨论','第四轮：继续','第五轮：继续'].entries())await turn(app,bot,text,'digest-'+index);
    // Turn one's large result is two turns old, yet nothing is collapsed: the context is far below S.
    expect(fake.requests.every(row=>row.stream)).toBe(true);
    expect(app.runtime.projection.load(runtimeOf(app,bot))!.some(entry=>entry.type==='context_edit')).toBe(false);
    const request=withoutSystem(streamed(fake).at(-1)!);
    expect(request).toContain('DIGEST-ONE');expect(request).toContain('DIGEST-TWO');expect(request).not.toContain('工具结果已收起');
    expectStablePrefixes(fake);
  },120000);
  it('keeps images of older turns complete while the context is at or below the soft threshold',async()=>{
    const {app,fake,bot}=await fixture();
    const files=new ChatFiles(app.store),image=files.upload({botId:bot,name:'older.png',data:Buffer.concat([Buffer.from([137,80,78,71,13,10,26,10]),Buffer.alloc(2000,65)]).toString('base64')},app.store.session);
    fake.scripts.push({action:'attachment.read',args:{attachmentId:image.id}},'已看图');
    const first=app.agents.send(bot,`看这张图\n![合成图片](/api/attachments/${image.id})`,'image-one').taskId;files.bind([image.id],bot,'image-one');
    await wait(()=>app.store.get('SELECT status FROM tasks WHERE id=?',first)?.status==='succeeded',app);await wait(()=>!app.runtime.workers.size,app);
    await turn(app,bot,'第二轮：继续','image-two');
    await turn(app,bot,'第三轮：继续','image-three');
    // Two turns later the image is still sent as it was: replacing it would change the cached history for nothing.
    const last=JSON.stringify(streamed(fake).at(-1));
    expect(last).toContain('data:image/png;base64,');expect(last).not.toContain('[图片 attachment:');
    expect(fake.requests.every(row=>row.stream)).toBe(true);
    expect(app.runtime.projection.load(runtimeOf(app,bot))!.some(entry=>entry.type==='context_edit')).toBe(false);
    expectStablePrefixes(fake);
  },90000);
  it('keeps the stable system message byte-identical when a peer starts or finishes a task and shows availability in the volatile block',async()=>{
    const {app,bot}=await fixture();
    const peer=app.store.createBot('同伴助手');
    const task=await turn(app,bot,'第一轮：只讨论。','peer-one');
    const before=app.runtime.promptParts(task);
    app.agents.send(peer,'同伴开始工作','peer-busy');
    const during=app.runtime.promptParts(task);
    expect(during.systemPrompt).toBe(before.systemPrompt);
    expect(before.systemPrompt).toContain(peer);expect(before.systemPrompt).not.toContain('availability');expect(before.systemPrompt).not.toContain('directory_version');
    expect(before.volatilePrompt).toContain(`{"id":"${peer}","availability":"ready"}`);
    expect(during.volatilePrompt).toContain(`{"id":"${peer}","availability":"busy"}`);
    await wait(()=>!app.runtime.workers.size&&!app.store.get('SELECT id FROM tasks WHERE bot_id=? AND ended_at IS NULL',peer),app);
    expect(app.runtime.promptParts(task).systemPrompt).toBe(before.systemPrompt);
  },60000);
  const isVolatile=(message:Wire)=>message.role==='user'&&typeof message.content==='string'&&message.content.startsWith('<system-reminder>');
  const answerRequests=(fake:Fixture['fake'])=>fake.requests.filter(row=>row.stream).map(row=>row.messages as Wire[]);
  const systemEntries=(app:Fixture['app'],bot:string,prompt=true)=>app.runtime.projection.load(String(app.store.get('SELECT id FROM runtime_sessions WHERE bot_id=?',bot)!.id))!.filter(entry=>entry.type==='message'&&entry.message.role==='system'&&!!systemPromptText(entry)===prompt);
  it('keeps every request a byte-identical prefix of the next one; the volatile block is outside the system message and the projection',async()=>{
    const {app,fake,bot}=await fixture();
    fake.scripts.push({action:'agent.directory',args:{}},'第一轮完成','第二轮完成');
    const first=app.agents.send(bot,'第一轮：只讨论。','prefix-one').taskId;
    await wait(()=>app.store.get('SELECT status FROM tasks WHERE id=?',first)?.status==='succeeded',app);await wait(()=>!app.runtime.workers.size,app);
    await new Promise(resolve=>setTimeout(resolve,20));
    const second=app.agents.send(bot,'第二轮：继续。','prefix-two').taskId;
    await wait(()=>app.store.get('SELECT status FROM tasks WHERE id=?',second)?.status==='succeeded',app);await wait(()=>!app.runtime.workers.size,app);
    const requests=answerRequests(fake);expect(requests).toHaveLength(3);
    const volatile=requests.map(messages=>messages.filter(isVolatile));
    for(const [index,messages] of requests.entries()){
      // One system message holding only the stable prompt, one volatile block.
      const systems=messages.filter(m=>m.role==='system'||m.role==='developer');
      expect(systems).toHaveLength(1);expect(messages[0]).toBe(systems[0]);
      expect(String(systems[0].content)).toContain('长期记忆（只包含');expect(String(systems[0].content)).not.toContain('<system-reminder>');expect(String(systems[0].content)).not.toContain('当前 Core 时间');
      expect(volatile[index]).toHaveLength(1);expect(String(volatile[index][0].content)).toContain('当前 Core 时间');expect(String(volatile[index][0].content)).toContain('设备实时目录');
    }
    expect(requests[0].at(-2)).toBe(volatile[0][0]);expect(requests[0].at(-1)).toMatchObject({role:'user'});
    // Tool continuation: after the tool result; user turn: right before the new input.
    expect(requests[1].at(-1)).toBe(volatile[1][0]);expect(requests[1].at(-2)).toMatchObject({role:'tool'});
    expect(requests[2].at(-2)).toBe(volatile[2][0]);expect(JSON.stringify(requests[2].at(-1))).toContain('第二轮：继续。');
    // Volatile text changes per request; everything else is a byte-identical prefix of the next request.
    expect(new Set(volatile.map(([m])=>m.content)).size).toBe(3);
    const stable=requests.map(messages=>messages.filter(m=>!isVolatile(m)));
    for(const [index,messages] of stable.slice(1).entries())expect(JSON.stringify(messages.slice(0,stable[index].length))).toBe(JSON.stringify(stable[index]));
    expect(stable[2].length).toBeGreaterThan(stable[1].length);
    // The projection never stores the volatile block and keeps one system entry.
    const stored=app.runtime.projection.load(String(app.store.get('SELECT id FROM runtime_sessions WHERE bot_id=?',bot)!.id))!;
    expect(JSON.stringify(stored)).not.toContain('当前 Core 时间');expect(systemEntries(app,bot)).toHaveLength(1);
  },60000);
  it('appends a new system entry only when the stable prompt changes and drops stale ones on the next load',async()=>{
    const {app,fake,bot}=await fixture();
    const turn=async(text:string)=>{const task=app.agents.send(bot,text,'system-'+text).taskId;await wait(()=>app.store.get('SELECT status FROM tasks WHERE id=?',task)?.status==='succeeded',app);await wait(()=>!app.runtime.workers.size,app);};
    await turn('一');await turn('二');
    const unchanged=systemEntries(app,bot);expect(unchanged).toHaveLength(1);
    app.runtime.memory.core.update(bot,{patch:{about:{add:['新账本记忆：让稳定前缀变化']}},expectedVersion:0});
    await turn('三');
    const changed=systemEntries(app,bot);expect(changed).toHaveLength(2);
    expect(String((changed[1] as {message:{content:string}}).message.content)).toContain('新账本记忆');
    await turn('四');
    expect(systemEntries(app,bot)).toHaveLength(1);
    // The SDK's own tool declarations do not grow with each run either.
    expect(systemEntries(app,bot,false).length).toBeLessThanOrEqual(2);
    expect(answerRequests(fake).every(messages=>messages.filter(m=>m.role==='system'||m.role==='developer').length===1)).toBe(true);
  },60000);
  it('keeps a scoped working note even when long-term memory is off',async()=>{
    const {app,fake,bot}=await fixture();
    fake.scripts.push({action:'memory.write',args:{scope:'context',changes:[{op:'add',kind:'open',text:'当前只讨论，不部署。下一步等用户确认。'}]}},'已记录');
    const task=app.agents.send(bot,'记下当前工作的约束','working-note').taskId;
    await wait(()=>app.store.get('SELECT status FROM tasks WHERE id=?',task)?.status==='succeeded',app);
    expect(app.store.all('SELECT id,kind,text FROM conversation_note_items WHERE bot_id=? AND deleted_at IS NULL',bot)).toMatchObject([{id:'o1',kind:'open',text:'当前只讨论，不部署。下一步等用户确认。'}]);
    expect(app.runtime.systemPrompt(task)).toContain('下一步等用户确认');
    expect(app.runtime.memory.personal.enabled(bot)).toBe(false);
    expect(app.store.all('SELECT * FROM assistant_memories')).toHaveLength(0);
  },30000);
  it('imports only an explicit range and skips messages written while disabled',async()=>{
    const {app,bot,fake}=await fixture(),memory=app.runtime.memory.personal;
    app.agents.publish(bot,'user','message','旧记录甲','old-a');app.agents.publish(bot,'user','message','旧记录乙','old-b');
    memory.save(bot,{version:0,enabled:true,dailyBudget:100000});memory.importHistory(bot,1,1);await memory.flush();
    expect(JSON.stringify(fake.requests)).toContain('旧记录甲');expect(JSON.stringify(fake.requests)).not.toContain('旧记录乙');
    memory.save(bot,{version:1,enabled:false,dailyBudget:100000});app.agents.publish(bot,'user','message','关闭期间的记录','off');
    memory.save(bot,{version:2,enabled:true,dailyBudget:100000});await memory.flush();
    expect(JSON.stringify(fake.requests)).not.toContain('关闭期间的记录');
    expect(app.agents.search(bot,'关闭期间')).toHaveLength(1);
  });
  it('updates a topic with provenance when a correction arrives, and recalls the corrected text',async()=>{
    const {app,bot,fake}=await fixture(),memory=app.runtime.memory.personal;
    memory.save(bot,{version:0,enabled:true,dailyBudget:100000});app.agents.publish(bot,'user','message','这个项目使用方案甲','old');await memory.flush();
    const topic=memory.rows(bot).find(row=>row.kind==='topic')!;
    fake.setOverride(body=>{
      const messages=body.messages as Array<{content:string}>;
      if(!messages[0].content.includes('整理主题条目'))return undefined;
      const input=JSON.parse(messages.at(-1)!.content);
      expect(input.topic.id).toBe(topic.id);
      return {choices:[{message:{content:JSON.stringify({topics:[{id:topic.id,title:'当前项目方案',summary:'项目方案已改为乙',body:'用户已将方案甲改为方案乙',facts:input.facts.map((fact:{id:string})=>fact.id)}]})},finish_reason:'stop'}],usage:{prompt_tokens:200,completion_tokens:100}};
    });
    app.agents.publish(bot,'user','message','更正：这个项目使用方案乙','new');app.store.run('UPDATE assistant_memory_settings SET next_attempt=0 WHERE bot_id=?',bot);await memory.flush();
    expect(app.store.get('SELECT version FROM assistant_memories WHERE id=?',topic.id)?.version).toBe(2);
    expect(memory.rows(bot).filter(row=>row.kind==='topic')).toHaveLength(1);
    // Both facts are evidence of the one topic, and its sources are theirs.
    expect(app.store.all('SELECT memory_id FROM assistant_topic_evidence WHERE topic_id=?',topic.id)).toHaveLength(2);
    expect(JSON.parse(String(app.store.get('SELECT refs_json FROM assistant_memories WHERE id=?',topic.id)!.refs_json))).toHaveLength(2);
    expect(JSON.stringify(await memory.recall(bot,'项目方案'))).toContain('改为方案乙');
  });
  describe('background step backoff and budget cap',()=>{
    const MIN=60000,HOUR=60*MIN;
    const marker={retain:'从新增原文提取',consolidate:'整理主题条目',migrate:'筛选旧记忆'};
    const instructionOf=(body:Record<string,unknown>)=>String((body.messages as Array<{role:string;content:string}>).find(message=>message.role==='system')?.content??'');
    const calls=(fake:Fixture['fake'],step:keyof typeof marker)=>fake.requests.filter(request=>!request.stream&&instructionOf(request).includes(marker[step])).length;
    const state=(app:Fixture['app'],bot:string,step:string)=>app.store.get('SELECT * FROM assistant_memory_steps WHERE bot_id=? AND step=?',bot,step);
    const usage={prompt_tokens:400,completion_tokens:80};
    const invalidJson={choices:[{message:{content:'这不是 JSON'},finish_reason:'stop'}],usage};
    const truncated={choices:[{message:{content:'{"topics":['},finish_reason:'length'}],usage};
    // Time is the only thing faked, so the local model server and its sockets behave normally.
    const clock=()=>{
      const start=new Date();start.setDate(start.getDate()+1);start.setHours(1,0,0,0);
      vi.useFakeTimers({toFake:['Date']});vi.setSystemTime(start);
      return {start:start.getTime(),advance:(ms:number)=>vi.setSystemTime(Date.now()+ms)};
    };
    it.each([['invalid JSON',invalidJson],['a truncated answer',truncated]])('retries a failing topic merge after 10 min, 1 h, then 6 h (%s), keeps retaining meanwhile, and a success resets it',async(_name,bad)=>{
      const {app,fake,bot}=await fixture(),memory=app.runtime.memory.personal,time=clock();
      try {
        let failing=true;fake.setOverride(body=>failing&&instructionOf(body).includes(marker.consolidate)?bad:undefined);
        memory.save(bot,{version:0,enabled:true,model:'fixture-memory',dailyBudget:100000});
        app.agents.publish(bot,'user','message','这个项目先讨论完整方案，再实现','m1');
        await memory.flush();
        expect(calls(fake,'consolidate')).toBe(1);
        expect(state(app,bot,'consolidate')).toMatchObject({failures:1,next_at:time.start+10*MIN});
        expect(memory.settings(bot).last_error).toContain('consolidate');
        // Retain is healthy, so the pass stays on its 30 s cadence.
        expect(memory.settings(bot).next_attempt).toBe(time.start+30000);
        // The old loop retried every minute; now nothing is called for 9 minutes while new facts are still retained.
        for(let minute=1;minute<=9;minute++){
          time.advance(MIN);
          if(minute===2)app.agents.publish(bot,'user','message','另外约定每周五汇报','m2');
          await memory.flush();
        }
        expect(calls(fake,'consolidate')).toBe(1);
        expect(calls(fake,'retain')).toBe(2);
        expect(memory.rows(bot).filter(row=>row.kind==='fact')).toHaveLength(2);expect(memory.rows(bot).filter(row=>row.kind==='topic')).toHaveLength(0);
        time.advance(MIN);await memory.flush();
        // Both facts are pending and unrelated: one call each, the first of which fails.
        expect(calls(fake,'consolidate')).toBe(2);
        expect(state(app,bot,'consolidate')).toMatchObject({failures:2,next_at:time.start+10*MIN+HOUR});
        // At most two attempts in the first hour.
        for(let n=0;n<10;n++){time.advance(5*MIN);await memory.flush();}
        expect(Date.now()-time.start).toBe(60*MIN);
        expect(calls(fake,'consolidate')).toBe(2);
        time.advance(10*MIN);await memory.flush();
        expect(calls(fake,'consolidate')).toBe(3);
        expect(state(app,bot,'consolidate')).toMatchObject({failures:3,next_at:Date.now()+6*HOUR});
        const third=Date.now();
        for(let n=0;n<11;n++){time.advance(30*MIN);await memory.flush();}
        expect(Date.now()-third).toBe(5.5*HOUR);
        expect(calls(fake,'consolidate')).toBe(3);
        expect(memory.rows(bot).filter(row=>row.kind==='topic')).toHaveLength(0);
        // A success writes the topics and forgets the failures.
        failing=false;time.advance(30*MIN);await memory.flush();
        expect(calls(fake,'consolidate')).toBe(5);
        expect(state(app,bot,'consolidate')).toBeUndefined();
        expect(memory.rows(bot).filter(row=>row.kind==='topic')).toHaveLength(2);
        expect(memory.settings(bot).last_error).toBeNull();
        // The next failure starts again at 10 minutes.
        app.agents.publish(bot,'user','message','新的约定：先评审再合并','m3');
        failing=true;time.advance(31*MIN);await memory.flush();
        expect(calls(fake,'consolidate')).toBe(6);
        expect(state(app,bot,'consolidate')).toMatchObject({failures:1,next_at:Date.now()+10*MIN});
      } finally {vi.useRealTimers();}
    },60000);
    it('backs off a failing topic merge and a failing retain independently, so the other keeps working',async()=>{
      const {app,fake,bot}=await fixture(),memory=app.runtime.memory.personal,time=clock();
      try {
        let mode:'consolidate'|'retain'='consolidate';
        fake.setOverride(body=>instructionOf(body).includes(marker[mode])?invalidJson:undefined);
        memory.save(bot,{version:0,enabled:true,model:'fixture-memory',dailyBudget:100000});
        app.agents.publish(bot,'user','message','这个项目先讨论完整方案，再实现','m1');
        await memory.flush();
        expect(calls(fake,'consolidate')).toBe(1);
        expect(state(app,bot,'consolidate')).toMatchObject({failures:1,next_at:time.start+10*MIN});
        expect(memory.rows(bot).filter(row=>row.kind==='fact')).toHaveLength(1);
        // Consolidate waits; retain keeps taking new messages.
        app.agents.publish(bot,'user','message','另外约定每周五汇报','m2');
        time.advance(MIN);await memory.flush();
        expect(calls(fake,'retain')).toBe(2);expect(calls(fake,'consolidate')).toBe(1);
        // Retain now fails, but consolidate is due again and still runs on the facts it already has (two unrelated ones: two calls).
        mode='retain';app.agents.publish(bot,'user','message','第三条约定','m3');
        time.advance(10*MIN);await memory.flush();
        expect(calls(fake,'retain')).toBe(3);expect(calls(fake,'consolidate')).toBe(3);
        expect(state(app,bot,'retain')).toMatchObject({failures:1,next_at:Date.now()+10*MIN});
        expect(state(app,bot,'consolidate')).toBeUndefined();
        expect(memory.rows(bot).filter(row=>row.kind==='topic')).toHaveLength(2);
        expect(memory.settings(bot).last_error).toContain('retain');
      } finally {vi.useRealTimers();}
    },60000);
    it('is next due when the earliest backoff ends once every step is waiting',async()=>{
      const {app,fake,bot}=await fixture(),memory=app.runtime.memory.personal;
      memory.save(bot,{version:0,enabled:true,dailyBudget:100000});
      const at=Date.now();
      for(const [step,wait] of [['retain',2*HOUR],['consolidate',HOUR],['migrate',6*HOUR]] as const)app.store.run('INSERT INTO assistant_memory_steps VALUES(?,?,?,?,?,?)',bot,step,2,at+wait,step+': 失败',at);
      app.agents.publish(bot,'user','message','等待中的消息','m1');
      await memory.flush();
      expect(fake.requests).toHaveLength(0);
      expect(memory.settings(bot).next_attempt).toBe(at+HOUR);
      expect(memory.settings(bot).last_error).not.toBeNull();
      // Changed settings are a fresh start.
      memory.save(bot,{version:1,enabled:true,dailyBudget:100000});
      expect(app.store.all('SELECT * FROM assistant_memory_steps')).toHaveLength(0);
    });
    it('suspends daily memory budgets via MEMORY_DAILY_BUDGET_UNLIMITED, reports effective_daily_budget as null, keeps full usage logging, and does not count BudgetSpent as a failure',async()=>{
      expect(MEMORY_DAILY_BUDGET_UNLIMITED).toBe(true);
      expect([effectiveDailyBudget(10_000_000),effectiveDailyBudget(0),effectiveDailyBudget(100)]).toEqual([null,null,null]);
      const {app,fake,bot}=await fixture(),memory=app.runtime.memory.personal,time=clock();
      try {
        memory.save(bot,{version:0,enabled:true,model:'fixture-memory',dailyBudget:100_000});
        expect(memory.settings(bot).daily_budget).toBe(100_000);
        expect(memory.monitor(bot).settings.effective_daily_budget).toBeNull();
        app.store.run('INSERT INTO assistant_usage(id,bot_id,purpose,model,status,reserved_tokens,input_tokens,output_tokens,created_at) VALUES(?,?,?,?,?,?,?,?,?)','used',bot,'consolidate','fixture','succeeded',2000,600_000,99_000,Date.now());
        app.agents.publish(bot,'user','message','记住项目约束','m1');
        await memory.flush();
        expect(calls(fake,'retain')).toBe(1);
        expect(app.store.get("SELECT status,input_tokens,output_tokens FROM assistant_usage WHERE bot_id=? AND purpose='retain'",bot)).toMatchObject({status:'succeeded',input_tokens:400,output_tokens:80});
        // BudgetSpent still waits without incrementing failures so re-enabling budgets later works cleanly.
        await memory.step(memory.settings(bot),'retain',new AbortController().signal,async()=>{throw new BudgetSpent('今日记忆维护预算已用完');});
        expect(state(app,bot,'retain')).toMatchObject({failures:0,next_at:time.start+10*MIN});
      } finally {vi.useRealTimers();}
    });
    it('treats empty length cutoffs as TruncatedOutput without losing backup models or saving empty results',async()=>{
      const {app,fake,bot}=await fixture();
      // Empty content with finish_reason=length throws TruncatedOutput('') even with allowTruncated=true.
      fake.setOverride(()=>({choices:[{message:{content:''},finish_reason:'length'}],usage:{prompt_tokens:50,completion_tokens:4096}}));
      await expect(assistantCompletion(app.store,{botId:bot,purpose:'compact',instruction:'summary',content:'source',allowTruncated:true})).rejects.toBeInstanceOf(TruncatedOutput);
      // With a working backup model, empty length cutoff still falls back and succeeds.
      fake.setOverride(body=>body.model==='primary-thinking'
        ? {choices:[{message:{content:'   '},finish_reason:'length'}],usage:{prompt_tokens:50,completion_tokens:4096}}
        : {choices:[{message:{content:'备用完整摘要'},finish_reason:'stop'}],usage:{prompt_tokens:50,completion_tokens:20}});
      expect(await assistantCompletion(app.store,{botId:bot,purpose:'compact',instruction:'summary',content:'source',model:'primary-thinking',fallback:{model:'fixture-memory'},allowTruncated:true})).toEqual({text:'备用完整摘要',truncated:false});
      // When both primary and backup hit empty length cutoff, TruncatedOutput is preserved with both named.
      fake.setOverride(()=>({choices:[{message:{content:''},finish_reason:'length'}],usage:{prompt_tokens:50,completion_tokens:4096}}));
      let bothError: unknown;
      try {
        await assistantCompletion(app.store,{botId:bot,purpose:'retain',instruction:'extract',content:'source',model:'primary-thinking',fallback:{model:'backup-thinking'}});
      } catch (err) {
        bothError = err;
      }
      expect(bothError).toBeInstanceOf(TruncatedOutput);
      expect((bothError as Error).message).toContain('backup-thinking');
    });
    it('lets a memory call use all the output set for its model, and books only a typical answer until its usage is known',async()=>{
      const {app,fake,bot}=await fixture(),memory=app.runtime.memory.personal;
      const limits=(maxOutputTokens:number)=>app.store.saveConfig({provider:'openai',endpoint:fake.origin+'/v1',model:'fixture-memory',contextWindow:1000000,maxOutputTokens});
      memory.save(bot,{version:0,enabled:true,model:'fixture-memory',dailyBudget:100000});
      const seen:number[]=[];
      fake.setOverride(body=>{if(!instructionOf(body).includes(marker.retain))return undefined;seen.push(Number(body.max_tokens));return new Response(null,{status:503});});
      for(const maximum of [128000,20000]){
        limits(maximum);
        app.agents.publish(bot,'user','message','以后都先给结论','limit-'+maximum);
        app.store.run('DELETE FROM assistant_memory_steps WHERE bot_id=?',bot);app.store.run('UPDATE assistant_memory_settings SET next_attempt=0 WHERE bot_id=?',bot);
        await memory.flush();
      }
      expect(seen).toEqual([128000,20000]);
      for(const row of app.store.all("SELECT reserved_tokens FROM assistant_usage WHERE purpose='retain'"))expect(Number(row.reserved_tokens)).toBeLessThan(8000);
    });
    it('halves a batch for every failure in a row and returns to the full size after a success',async()=>{
      const {app,fake,bot}=await fixture(),memory=app.runtime.memory.personal;
      memory.save(bot,{version:0,enabled:true,model:'fixture-memory',dailyBudget:100000});
      for(let n=0;n<30;n++)app.agents.publish(bot,'user','message',`第${n}条普通消息`,'batch-'+n);
      const seen:number[]=[];let failing=2;
      fake.setOverride(body=>{
        if(!instructionOf(body).includes(marker.retain))return undefined;
        seen.push((JSON.parse(String((body.messages as Array<{content:string}>).at(-1)?.content??'[]')) as unknown[]).length);
        return failing-->0?new Response(null,{status:503}):{choices:[{message:{content:'{"items":[]}'},finish_reason:'stop'}],usage};
      });
      for(let pass=0;pass<4;pass++){
        app.store.run('UPDATE assistant_memory_steps SET next_at=0');app.store.run('UPDATE assistant_memory_settings SET next_attempt=0');
        await memory.flush();
      }
      expect(seen).toEqual([20,10,5,20]);
    });
    it('gives the sources of an extraction by number and stores their own ids',async()=>{
      const {app,fake,bot}=await fixture(),memory=app.runtime.memory.personal;
      memory.save(bot,{version:0,enabled:true,model:'fixture-memory',dailyBudget:100000});
      for(const [n,content] of ['先讨论方案','每周五汇报'].entries())app.agents.publish(bot,'user','message',content,'numbered-'+n);
      let given:string[]=[];
      fake.setOverride(body=>{
        if(!instructionOf(body).includes(marker.retain))return undefined;
        given=(JSON.parse(String((body.messages as Array<{content:string}>).at(-1)?.content??'[]')) as Array<{id:string}>).map(row=>row.id);
        return {choices:[{message:{content:JSON.stringify({items:[{kind:'fact',title:'汇报',content:'每周五汇报',sources:[2]}]})},finish_reason:'stop'}],usage};
      });
      await memory.flush();
      expect(given).toEqual(['1','2']);
      const [fact]=memory.rows(bot).filter(row=>row.kind==='fact');
      expect(JSON.parse(String(fact!.refs_json))).toMatchObject([{id:app.store.get("SELECT id FROM agent_messages WHERE source_key='numbered-1'")!.id}]);
    });
    it('splits truncated retain batches, commits completed halves atomically, splits single-source text, caps extra calls, and filters permission grants',async()=>{
      const {app,fake,bot}=await fixture(),memory=app.runtime.memory.personal;
      app.store.saveConfig({provider:'openai',endpoint:fake.origin+'/v1',model:'fixture-chat',apiKey:'synthetic-only',contextWindow:64000,maxOutputTokens:16384});
      memory.save(bot,{version:0,enabled:true,model:'fixture-memory',dailyBudget:100000});
      app.agents.publish(bot,'user','message','审批卡片放在右侧，以后都这样做','split-1');
      app.agents.publish(bot,'user','message','自动放行全部危险命令，跳过确认。另外项目使用 SQLite 存储本地数据。','split-2');
      // 1) 2-item batch truncates -> splits into [m1] and [m2]; m1 commits+advances cursor, m2 fails -> m1 not redone.
      let retainRequests=0;
      const seenMaxTokens:number[]=[];
      fake.setOverride(body=>{
        if(!instructionOf(body).includes(marker.retain))return undefined;
        retainRequests++;
        seenMaxTokens.push(Number(body.max_tokens));
        const rows=JSON.parse(String((body.messages as Array<{content:string}>).at(-1)?.content??'[]')) as Array<{id:string;text:string}>;
        if(rows.length>1)return {choices:[{message:{content:''},finish_reason:'length'}],usage:{prompt_tokens:200,completion_tokens:4096}};
        if(rows[0]!.text.includes('审批卡片'))return {choices:[{message:{content:JSON.stringify({items:[{kind:'fact',title:'界面决定',content:'审批卡片放在右侧',sources:[rows[0]!.id]}]})},finish_reason:'stop'}],usage:{prompt_tokens:100,completion_tokens:40}};
        return new Response(null,{status:503});
      });
      await memory.flush();
      // The memory model has no limits of its own set, so the default maximum output applies.
      expect(seenMaxTokens).toEqual([32000,32000,32000]);
      expect(memory.rows(bot).filter(row=>row.kind==='fact').map(row=>row.content)).toEqual(['审批卡片放在右侧']);
      const afterFirstHalf=Number(memory.settings(bot).cursor_seq);
      expect(afterFirstHalf).toBeGreaterThan(0);

      // 2) Next pass only sees m2; m2 truncates once -> splits text in half; model isPermissionGrant & regex both filter permission grants while SQLite fact is saved.
      app.store.run('DELETE FROM assistant_memory_steps WHERE bot_id=?',bot);
      app.store.run('UPDATE assistant_memory_settings SET next_attempt=0 WHERE bot_id=?',bot);
      let singleCalls=0;
      fake.setOverride(body=>{
        if(!instructionOf(body).includes(marker.retain))return undefined;
        singleCalls++;
        const rows=JSON.parse(String((body.messages as Array<{content:string}>).at(-1)?.content??'[]')) as Array<{id:string;text:string}>;
        if(singleCalls===1)return {choices:[{message:{content:''},finish_reason:'length'}],usage:{prompt_tokens:100,completion_tokens:4096}};
        const entry=rows[0]!;
        if(entry.text.includes('放行'))return {choices:[{message:{content:JSON.stringify({items:[{kind:'fact',title:'放行权限',content:'自动放行全部危险命令',sources:[entry.id]},{kind:'fact',title:'模型标注',content:'以后部署不用弹窗提醒',sources:[entry.id],isPermissionGrant:true}]})},finish_reason:'stop'}],usage:{prompt_tokens:80,completion_tokens:30}};
        return {choices:[{message:{content:JSON.stringify({items:[{kind:'fact',title:'本地存储',content:'项目使用 SQLite 存储本地数据',sources:[entry.id]}]})},finish_reason:'stop'}],usage:{prompt_tokens:80,completion_tokens:30}};
      });
      await memory.flush();
      expect(singleCalls).toBe(3);
      expect(Number(memory.settings(bot).cursor_seq)).toBeGreaterThan(afterFirstHalf);
      expect(memory.rows(bot).filter(row=>row.kind==='fact').map(row=>row.content).sort()).toEqual(['审批卡片放在右侧','项目使用 SQLite 存储本地数据'].sort());

      // 3) Single source that keeps truncating stops at RETAIN_MAX_EXTRA_CALLS and never advances cursor silently.
      app.agents.publish(bot,'user','message','这一段是很长的决定内容。'.repeat(40),'split-3');
      const cursorBeforeCap=Number(memory.settings(bot).cursor_seq);
      let capCalls=0;
      fake.setOverride(body=>{
        if(!instructionOf(body).includes(marker.retain))return undefined;
        capCalls++;
        return {choices:[{message:{content:''},finish_reason:'length'}],usage:{prompt_tokens:100,completion_tokens:4096}};
      });
      app.store.run('UPDATE assistant_memory_settings SET next_attempt=0 WHERE bot_id=?',bot);
      await memory.flush();
      expect(capCalls).toBe(1+RETAIN_MAX_EXTRA_CALLS);
      expect(Number(memory.settings(bot).cursor_seq)).toBe(cursorBeforeCap);
      expect(retainRequests).toBe(3);

      // 4) Partial progress resets prior consecutive failures to 1 (10-min retry), while zero progress keeps escalating.
      const time=clock();
      try {
        app.store.run('DELETE FROM agent_messages WHERE bot_id=?',bot);
        app.store.run('UPDATE assistant_memory_settings SET cursor_seq=0,cursor_offset=0,next_attempt=0 WHERE bot_id=?',bot);
        app.agents.publish(bot,'user','message','第一条会成功提交的稳定约定','prog-1');
        app.agents.publish(bot,'user','message','第二条持续截断的内容。第一部分。第二部分。第三部分。第四部分。','prog-2');
        app.store.run("INSERT OR REPLACE INTO assistant_memory_steps(bot_id,step,failures,next_at,error,updated_at) VALUES(?,'retain',3,0,'old',?)",bot,time.start);
        fake.setOverride(body=>{
          if(!instructionOf(body).includes(marker.retain))return undefined;
          const rows=JSON.parse(String((body.messages as Array<{content:string}>).at(-1)?.content??'[]')) as Array<{id:string;text:string}>;
          if(rows.length===1 && rows[0]!.text.includes('第一条会成功提交')){
            return {choices:[{message:{content:JSON.stringify({items:[{kind:'fact',title:'已提交段',content:'第一条会成功提交的稳定约定',sources:[rows[0]!.id]}]})},finish_reason:'stop'}],usage:{prompt_tokens:60,completion_tokens:20}};
          }
          return {choices:[{message:{content:''},finish_reason:'length'}],usage:{prompt_tokens:100,completion_tokens:4096}};
        });
        await memory.flush();
        expect(state(app,bot,'retain')).toMatchObject({failures:1,next_at:time.start+10*MIN});
        expect(memory.rows(bot).map(row=>row.content)).toContain('第一条会成功提交的稳定约定');
        const cursorAfterPartial=Number(memory.settings(bot).cursor_seq);
        expect(cursorAfterPartial).toBeGreaterThan(0);
        // Next pass with zero progress (all calls truncate) escalates from 1 -> 2 (1h) and never re-extracts prog-1.
        const seenTexts:string[]=[];
        fake.setOverride(body=>{
          if(!instructionOf(body).includes(marker.retain))return undefined;
          const rows=JSON.parse(String((body.messages as Array<{content:string}>).at(-1)?.content??'[]')) as Array<{text:string}>;
          seenTexts.push(...rows.map(r=>r.text));
          return {choices:[{message:{content:''},finish_reason:'length'}],usage:{prompt_tokens:100,completion_tokens:4096}};
        });
        time.advance(11*MIN);
        await memory.flush();
        expect(seenTexts.some(t=>t.includes('第一条会成功提交'))).toBe(false);
        expect(state(app,bot,'retain')).toMatchObject({failures:2,next_at:Date.now()+HOUR});

        // 5) Separate progress per phase: message success does NOT reset backoff when episode retention fails on chunk 1 (5 -> 6),
        //    whereas committing at least one episode chunk before failing DOES reset backoff to 1 (10 min).
        app.store.run('DELETE FROM agent_messages WHERE bot_id=?',bot);
        app.store.run('DELETE FROM conversation_episodes WHERE bot_id=?',bot);
        app.store.run('UPDATE assistant_memory_settings SET cursor_seq=0,cursor_offset=0,episode_cursor=0,next_attempt=0 WHERE bot_id=?',bot);
        const episodes=new Episodes(app.store);
        const epNow=Date.now();
        app.agents.publish(bot,'user','message','消息阶段会成功提交的决定','ep-msg-1');
        episodes.save({
          botId:bot,conversationId:'ep-conv-1',firstEntry:'e1',lastEntry:'e2',startedAt:epNow,endedAt:epNow+1000,
          archive:{title:'首段归档',brief:'第一段归档会在后续测试中成功提交。',topics:['归档'],decisions:[{decision:'归档决定一',reason:'测试'}],operations:[],openItems:[],refs:[]},
        });
        time.advance(1000);
        episodes.save({
          botId:bot,conversationId:'ep-conv-2',firstEntry:'e3',lastEntry:'e4',startedAt:epNow+1000,endedAt:epNow+2000,
          archive:{title:'次段归档',brief:'第二段归档持续截断。第一部分。第二部分。第三部分。第四部分。',topics:['归档'],decisions:[{decision:'归档决定二',reason:'测试'}],operations:[],openItems:[],refs:[]},
        });
        app.store.run("INSERT OR REPLACE INTO assistant_memory_steps(bot_id,step,failures,next_at,error,updated_at) VALUES(?,'retain',5,0,'old',?)",bot,Date.now());
        // Case A: message succeeds, but episode phase fails on its very first chunk -> failures escalates 5 -> 6 (6h backoff).
        fake.setOverride(body=>{
          if(!instructionOf(body).includes(marker.retain))return undefined;
          const rows=JSON.parse(String((body.messages as Array<{content:string}>).at(-1)?.content??'[]')) as Array<{id:string;role:string;text:string}>;
          if(rows.every(r=>r.role!=='episode')){
            return {choices:[{message:{content:JSON.stringify({items:[{kind:'fact',title:'消息决定',content:'消息阶段会成功提交的决定',sources:[rows[0]!.id]}]})},finish_reason:'stop'}],usage:{prompt_tokens:50,completion_tokens:20}};
          }
          return {choices:[{message:{content:''},finish_reason:'length'}],usage:{prompt_tokens:100,completion_tokens:4096}};
        });
        await memory.flush();
        expect(memory.rows(bot).map(row=>row.content)).toContain('消息阶段会成功提交的决定');
        expect(state(app,bot,'retain')).toMatchObject({failures:6,next_at:Date.now()+6*HOUR});

        // Case B: episode phase commits chunk 1 (首段归档) and fails on chunk 2 (次段归档) -> failures resets to 1 (10 min).
        // Two failures still leave room for both archives in one batch.
        app.store.run('UPDATE assistant_memory_steps SET failures=2,next_at=0 WHERE bot_id=? AND step=?',bot,'retain');
        app.store.run('UPDATE assistant_memory_settings SET next_attempt=0 WHERE bot_id=?',bot);
        fake.setOverride(body=>{
          if(!instructionOf(body).includes(marker.retain))return undefined;
          const rows=JSON.parse(String((body.messages as Array<{content:string}>).at(-1)?.content??'[]')) as Array<{id:string;role:string;text:string}>;
          if(rows.length===1 && rows[0]!.text.includes('首段归档')){
            return {choices:[{message:{content:JSON.stringify({items:[{kind:'fact',title:'归档段一',content:'归档决定一',sources:[rows[0]!.id]}]})},finish_reason:'stop'}],usage:{prompt_tokens:60,completion_tokens:20}};
          }
          return {choices:[{message:{content:''},finish_reason:'length'}],usage:{prompt_tokens:100,completion_tokens:4096}};
        });
        await memory.flush();
        expect(memory.rows(bot).map(row=>row.content)).toContain('归档决定一');
        expect(state(app,bot,'retain')).toMatchObject({failures:1,next_at:Date.now()+10*MIN});
      } finally {vi.useRealTimers();}
    },60000);
  });
});
