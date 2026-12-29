import { join } from 'node:path';
import { existsSync, readFileSync } from 'node:fs';
import { MemoryPrivacy } from '../../../personal-os/memory-privacy.ts';
import { withoutAttachmentReference } from '../../../personal-os/chat-files.ts';
import { CliAgentWorkbench } from '../../../personal-os/cli-agents/workbench.ts';
import { MessageActions } from '../../../personal-os/message-actions.ts';
import { AssistantLifecycle } from '../../../personal-os/assistant-lifecycle.ts';
import { CoreMemory } from '../../../personal-os/core-memory.ts';
import { CompactionFailures } from '../../../personal-os/compaction-failures.ts';
import { atomic, privateFile } from './files.mjs';
import { digest, increment, relation, tableExists } from './rows.mjs';
import { clearGroup, cleanDerived, reconcileJobs, retireMemory, revokeModels } from './redactions.mjs';
import { dropVectors } from '../../../personal-os/retrieval-index.ts';
import { invalidateTaskRecalls } from '../../../personal-os/recall-schema.ts';

import { isolateSources } from './isolate.mjs';
export const forgotten='[已遗忘]';
const parts=['documents','messages','tasks','bots','memories','workspaceMemories','kbBooks','matchedKbBooks'];
export function journal(s) {
  const path=join(s.dir,'forget-journal.json');
  if (!existsSync(path)) return [];
  privateFile(path);
  const entries=JSON.parse(s.decrypt(readFileSync(path,'utf8')));
  if (!Array.isArray(entries)) throw Error('journal');
  return entries;
}

function replay(s, privacy, state, pending, clear) {
  const entries = new Map();
  function add(id,plan) {
    if (!id || !plan.selectorHash || !plan.revision) throw Error('forget plan');
    for (const key of parts) {
      const values=plan[key] ?? [];
      if (!Array.isArray(values) || values.some(v=>typeof v!=='string'|| !v)) throw Error('forget selector');
    }
    if (entries.has(id) && entries.get(id).selectorHash!==plan.selectorHash) throw Error('journal collision');
    entries.set(id,plan);
  }
  for (const {id,plan} of journal(s)) add(id,plan);
  for (const row of [...s.all('SELECT * FROM memory_forget_rules'),...(state.memory_forget_rules??[])]) {
    const plan=JSON.parse(row.plan_json);
    if (plan.selectorHash!==row.selector_hash) throw Error('selector mismatch');
    add(row.id,plan);
  }
  if (parts.some(k=>pending[k].size)) {
    const selectors=Object.fromEntries(parts.map(k=>[k,[...pending[k]].sort()]));
    const id=digest(selectors);
    add(id,{...selectors,selectorHash:id,revision:id});
  }
  if (!entries.size) return;
  const path=join(s.dir,'forget-journal.json');
  atomic(path,s.encrypt(JSON.stringify([...entries].map(([id,plan])=>({id,plan})))));
  // replay handles a pre-cut journal that got ahead of SQLite, as well as
  // the newly appended, identity-only tombstones.
  privacy.replay(clear);
  for (const [id,plan] of entries) {
    if (s.get('SELECT status FROM memory_forget_rules WHERE id=?',id)?.status==='cleaning') {
      privacy.redact(plan,id);
      clear(plan);
    }
  }
}

function retire(s, projection, privacy, targets, clear) {
  const runtime = {
    memory:{ privacy,core:new CoreMemory(s),personal:{pause(){}} },
    failures:new CompactionFailures(s),projection,maintenance:new Map(),changed(){},forgetFence:clear,
  };
  const life = new AssistantLifecycle(s,runtime,()=>{});
  // Do not start the asynchronous drain, publish changes or contact storage.
  life.closing=true;
  for (const [botId,action] of targets) {
    const bot=s.get('SELECT status FROM bots WHERE id=?',botId);
    if (!bot || bot.status==='deleted') continue;
    if (action==='archive') {
      s.run("UPDATE bots SET status='archived',version=version+1 WHERE id=? AND status='active'",botId);
      continue;
    }
    // A formerly archived row must pass the old lifecycle scope check inside
    // the private transaction. It will never be exposed in this state.
    if (bot.status==='archived') s.run("UPDATE bots SET status='active' WHERE id=?",botId);
    const ticket=life.preview({botId,action});
    life.execute({previewId:ticket.previewId,requestId:digest([botId,action])});
  }
  for (;;) {
    const job=s.get("SELECT * FROM bot_lifecycle_operations WHERE phase!='done' ORDER BY created_at,id LIMIT 1");
    if (!job) break;
    life.cleanPage(job);
  }
  s.run('DELETE FROM bot_lifecycle_objects');
}

function clearProjection(s, projection, plan) {
  for (const row of s.all(`SELECT id FROM runtime_sessions WHERE bot_id IN (SELECT value FROM json_each(?))
    OR conversation_id IN (SELECT conversation_id FROM tasks WHERE id IN (SELECT value FROM json_each(?))
    UNION SELECT conversation_id FROM agent_messages WHERE id IN (SELECT value FROM json_each(?)))`,
    JSON.stringify(plan.bots),JSON.stringify(plan.tasks),JSON.stringify(plan.messages))) projection.clear(row.id);
}

function attachments(s, at) {
  // The old attachment authorizer treats a live todo as an independent
  // reference. Removing its chat message must not remove that todo's file.
  s.run(`UPDATE chat_attachments SET message_id=NULL WHERE message_id IN (SELECT id FROM agent_messages WHERE deleted_at IS NOT NULL)
     AND EXISTS(SELECT 1 FROM todo_attachments ta JOIN todos t ON t.id=ta.todo_id
       WHERE ta.attachment_id=chat_attachments.id AND t.deleted_at IS NULL)`);
  s.run(`UPDATE todos SET version=version+1,updated_at=? WHERE id IN
    (SELECT todo_id FROM todo_attachments WHERE attachment_id IN
      (SELECT id FROM chat_attachments WHERE message_id IN (SELECT id FROM agent_messages WHERE content=? OR deleted_at IS NOT NULL)))`,at,forgotten);
  s.run(`DELETE FROM todo_attachments WHERE todo_id IN (SELECT id FROM todos WHERE deleted_at IS NOT NULL)
    OR attachment_id IN (SELECT id FROM chat_attachments WHERE message_id IN
      (SELECT id FROM agent_messages WHERE content=? OR deleted_at IS NOT NULL))`,forgotten);
  s.run("DELETE FROM chat_attachments WHERE message_id IN (SELECT id FROM agent_messages WHERE content=? OR deleted_at IS NOT NULL)",forgotten);
  s.run("DELETE FROM group_files WHERE message_id IN (SELECT id FROM group_messages WHERE deleted_at IS NOT NULL)");
  s.run("DELETE FROM pending_attachment_uploads WHERE attachment_id NOT IN (SELECT id FROM chat_attachments)");
  s.run("DELETE FROM pending_attachment_deletions");
}

function scrubMatters(s, affected, report) {
  // Lookups are caches and can contain free-form copies of the original
  // text even when no document identifier appears in results_json.
  if (affected || s.get("SELECT 1 FROM matter_pages p JOIN memory_documents d ON p.document_id=d.id WHERE d.status='deleted'")) {
    report.matterCacheCleared=true;
    s.run("DELETE FROM matter_lookups");
  }
  s.run("DELETE FROM matter_pages WHERE document_id IN (SELECT id FROM memory_documents WHERE status='deleted')");
  s.run("DELETE FROM matter_vectors WHERE document_id IN (SELECT id FROM memory_documents WHERE status='deleted')");
  s.run("UPDATE memory_documents SET source_json='{}' WHERE status='deleted' AND source_json<>'{}'");
}

export function privacyCleanup(s, projection, snapshot, records, report, held) {
  const {state,inventory,evidence}=snapshot;
  const privacy=new MemoryPrivacy(s);
  const actions=new MessageActions(s,null,(group,rows)=>clearGroup(s,group,rows));
  const pending=Object.fromEntries(parts.map(k=>[k,new Set()]));
  const targets=new Map();
  const isolated=new Set(),dirty=new Set(),isolatedTasks=new Set();
  const at=report.at;
  if (held) {
    for (const {id} of held.tasks) isolatedTasks.add(id);
    for (const {id} of held.bodies) isolated.add(id);
    for (const {bot_id} of held.conversations) dirty.add(bot_id);
    // Use the same bounded maintenance transaction as legacy MemoryPrivacy.
    s.transaction(()=>{
      s.run("UPDATE memory_privacy_maintenance SET active=1 WHERE id=1");
      isolateSources(s,held,at);
      s.run("UPDATE memory_privacy_maintenance SET active=0 WHERE id=1");
    });
  }
  const clear=plan=>clearProjection(s,projection,plan);
  function topic(id) {
    const bot=s.get('SELECT bot_id FROM conversations WHERE id=?',id);
    if (bot) dirty.add(bot.bot_id);
    s.run("UPDATE conversations SET status='deleted',title='',version=version+1 WHERE id=? AND status!='deleted'",id);
    for (const row of s.all("SELECT id FROM tasks WHERE conversation_id=?",id)) pending.tasks.add(row.id);
    for (const row of s.all("SELECT id FROM agent_messages WHERE conversation_id=?",id)) pending.messages.add(row.id);
    for (const row of s.all("SELECT id FROM runtime_sessions WHERE conversation_id=?",id)) projection.clear(row.id);
  }
  for (const row of state.memory_forgotten_tasks??[]) pending.tasks.add(row.task_id);
  for (const row of evidence.redacted_messages??[]) {
    if (row.forgotten) pending.messages.add(row.id);
    else s.run("UPDATE agent_messages SET content='[已替换]' WHERE id=? AND content<>?",row.id,forgotten);
  }
  function removed(table, apply) {
    if (!inventory[table] || !tableExists(s,table)) return;
    const rel=relation(s,table,inventory[table]);
    // Keep attachment ciphertext and message bodies out of the inventory pass.
    const fields = new Set([...rel.pk,...({
      agent_messages:['id','source_key','bot_id','deleted_at'], chat_attachments:['message_id'],
      stock_history_aliases:['conversation_id'],stock_history_messages:['message_id'],
      group_messages:['id','group_id','deleted_at'],vault_items:['secret_ref']
    }[table] ?? [])]);
    for (const old of s.all('SELECT '+[...fields].map(k=>'"'+k+'"').join(',')+' FROM '+rel.name)) {
      const row=rel.find(old);
      if (!row || row.deleted_at!=null || ['deleted','retired','superseded'].includes(row.status) || (table==='native_groups' && row.archived===1) ||
          (table==='chat_attachments' && old.message_id && row.message_id===null) ||
          (table==='agent_routines' && row.enabled===0) || (table==='bots' && row.status==='archived') ||
          (['job_splits','agent_jobs'].includes(table) && row.stopped_at!=null)) {
        apply(old,row,rel);
        increment(report.removed,table);
      }
    }
  }
  removed('bots',(old,row)=>targets.set(old.id,row?.status==='archived'?'archive':'delete'));
  removed('conversations',old=>topic(old.id));
  removed('agent_topics',old=>topic(old.conversation_id));
  for (const r of records) {
    if (r.result==='uncommitted') continue;
    if (r.action.startsWith('bot_')) {
      if (r.result==='unknown') {
        if (!targets.has(r.object)) targets.set(r.object,'archive');
      } else if (r.action==='bot_memory_reset') targets.set(r.object,'reset_memory');
      else if (r.action==='bot_delete') targets.set(r.object,'delete');
      else if (!targets.has(r.object)) targets.set(r.object,'archive');
    }
    if (r.action==='message_forget') {
      if (r.result==='confirmed') pending.messages.add(r.object);
      else isolated.add(r.object);
    }
    if (r.action==='topic_forget') {
      if (r.result==='confirmed') topic(r.object);
      else {
        const topic=s.get('SELECT bot_id FROM conversations WHERE id=?',r.object);
        if (topic) dirty.add(topic.bot_id);
        s.run("UPDATE conversations SET status='deleted' WHERE id=?",r.object);
        for (const {id} of s.all('SELECT id FROM tasks WHERE conversation_id=?',r.object)) isolatedTasks.add(id);
        for (const {id} of s.all('SELECT id FROM agent_messages WHERE conversation_id=?',r.object)) isolated.add(id);
      }
    }
  }
  for (const table of ['agent_messages','group_messages']) {
    removed(table,old=>{
      const group=table==='group_messages';
      actions.remove(group?{groupId:old.group_id}:{botId:old.bot_id},[old]);
      if (group) {
        if (old.deleted_at!=null) clearGroup(s,old.group_id,[old]);
        for (const row of s.all('SELECT bot_id FROM group_conversations WHERE group_id=?',old.group_id)) dirty.add(row.bot_id);
      } else dirty.add(old.bot_id);
    });
  }
  removed('stock_history_aliases',old=>{
    if (old.conversation_id) topic(old.conversation_id);
    s.run('UPDATE stock_history_aliases SET deleted_at=coalesce(deleted_at,?) WHERE scope_id=? AND session_id=?',at,old.scope_id,old.session_id);
  });
  removed('stock_history_messages',old=>{
    if (old.message_id) pending.messages.add(old.message_id);
    s.run('UPDATE stock_history_messages SET deleted_at=coalesce(deleted_at,?) WHERE scope_id=? AND external_id=?',at,old.scope_id,old.external_id);
  });
  removed('document_chunks',(old,row,rel)=>{
    for (const table of ['document_chunk_search','document_chunk_vectors']) {
      s.run('DELETE FROM '+table+' WHERE document_id=? AND chunk_index=?',old.document_id,old.chunk_index);
    }
    rel.remove(old);
  });
  removed('assistant_topics',old=>pending.memories.add(old.topic_id));
  removed('memory_documents',old=>pending.documents.add(old.id));
  removed('assistant_memories',(old,row)=>row?.status==='retired'?retireMemory(s,old.id):pending.memories.add(old.id));
  removed('workspace_memories',(old,row)=>{
    if (row?.status!=='superseded') return pending.workspaceMemories.add(old.id);
    s.run("UPDATE workspace_memories SET status='superseded' WHERE id=? AND status='active'",old.id);
    s.run('DELETE FROM workspace_memory_search WHERE memory_id=?',old.id);
    dropVectors(s,'workspace_memory',old.id);
    invalidateTaskRecalls(s,['memory:'+old.id]);
  });
  removed('kb_books',old=>{
    pending.kbBooks.add(old.id);
    pending.matchedKbBooks.add(old.id);
    for (const doc of s.all("SELECT id FROM memory_documents WHERE book_id=?",old.id)) pending.documents.add(doc.id);
    s.run("UPDATE kb_books SET status='deleted',version=version+1 WHERE id=? AND status!='deleted'",old.id);
  });
  removed('vault_items',(old,row)=>{
    // A soft delete is still recoverable in the legacy trash. A purge has
    // removed the item itself and its dependent requests before the secret.
    if (row) {
      s.run('UPDATE vault_items SET deleted_at=?,updated_at=?,version=version+1 WHERE id=? AND deleted_at IS NULL',row.deleted_at,at,old.id);
    } else {
      s.run('DELETE FROM vault_wakeups WHERE request_id IN (SELECT id FROM vault_requests WHERE item_id=?)',old.id);
      s.run('DELETE FROM vault_requests WHERE item_id=?',old.id);
      s.run('DELETE FROM vault_items WHERE id=?',old.id);
      s.run('DELETE FROM secrets WHERE id=?',old.secret_ref);
    }
  });
  removed('todos',old=>s.run('UPDATE todos SET deleted_at=?,version=version+1 WHERE id=? AND deleted_at IS NULL',at,old.id));
  removed('agent_routines',(old,row)=>{
    s.run(`UPDATE agent_routines SET enabled=0,next_due_at=NULL,deleted_at=coalesce(deleted_at,?),
      version=version+1 WHERE id=?`,row?row.deleted_at:at,old.id);
  });
  for (const table of ['agent_jobs','job_splits']) removed(table,old=>s.run('UPDATE '+table+' SET stopped_at=coalesce(stopped_at,?) WHERE id=?',at,old.id));
  removed('native_groups',old=>{
    s.run('UPDATE native_groups SET archived=1,version=version+1 WHERE id=? AND archived=0',old.id);
    s.run('DELETE FROM group_members WHERE group_id=?',old.id);
  });
  const workbench=Object.assign(Object.create(CliAgentWorkbench.prototype),{store:s,pushWorkbench(){}});
  removed('cli_agent_workbench',old=>{
    const row=s.get('SELECT version FROM cli_agent_workbench WHERE id=? AND deleted_at IS NULL',old.id);
    if (row) workbench.remove(old.id,row.version);
  });
  for (const table of ['group_members','group_files','cli_agent_notes','cli_agent_pastes','cli_agent_images','cli_agent_accounts',
    'conversation_note_items','kb_links','library_drafts','matter_pages','matter_lookups','assistant_core_memory','assistant_working_notes']) {
    removed(table,(old,row,rel)=>rel.remove(old));
  }
  removed('secrets',(old,row,rel)=>{
    if (!/^(identity-(session|login):|node-config$|host-node-pair$)/.test(old.id)) rel.remove(old);
  });
  revokeModels(s,inventory);
  for(const row of inventory.cli_agent_accounts??[]) {
    if (row.status!=='ok') s.run('UPDATE cli_agent_accounts SET status=?,is_default=0 WHERE device_id=? AND account_id=?',
      row.status,row.device_id,row.account_id);
  }
  for (const id of isolated) {
    const row=s.get('SELECT bot_id FROM agent_messages WHERE id=?',id);
    if (!row) continue;
    dirty.add(row.bot_id);
    s.run('UPDATE agent_messages SET deleted_at=coalesce(deleted_at,?) WHERE id=?',at,id);
  }
  removed('todo_attachments',(old,row,rel)=>{
    s.run('UPDATE todos SET version=version+1,updated_at=? WHERE id=?',at,old.todo_id);
    rel.remove(old);
  });
  removed('chat_attachments',(old,row,rel)=>{
    const message=old.message_id && s.get('SELECT * FROM agent_messages WHERE id=? AND deleted_at IS NULL',old.message_id);
    if (message && message.content.includes('/api/attachments/'+old.id)) {
      const rest=withoutAttachmentReference(message.content,old.id);
      if (!rest) actions.remove({botId:message.bot_id},[message]);
      s.run('UPDATE agent_messages SET content=? WHERE id=?',rest,message.id);
      dirty.add(message.bot_id);
    }
    if (row) {
      s.run('UPDATE chat_attachments SET message_id=NULL WHERE id=?',old.id);
      return;
    }
    s.run('UPDATE todos SET version=version+1,updated_at=? WHERE id IN (SELECT todo_id FROM todo_attachments WHERE attachment_id=?)',at,old.id);
    s.run('DELETE FROM todo_attachments WHERE attachment_id=?',old.id);
    rel.remove(old);
  });
  for (const id of pending.messages) {
    const row=s.get('SELECT bot_id FROM agent_messages WHERE id=?',id);
    if (row) dirty.add(row.bot_id);
  }
  // A confirmed message-only intent lacks the original privacy preview's
  // derived selectors. Include citations from current and prior versions
  // without selecting the whole bot and revoking unrelated access.
  if (pending.messages.size) {
    for (const {id} of s.all(`SELECT DISTINCT m.id FROM (
        SELECT id,refs_json FROM assistant_memories UNION ALL SELECT id,refs_json FROM assistant_memory_versions
      ) m JOIN json_each(m.refs_json) ref
      WHERE json_extract(ref.value,'$.id') IN (SELECT value FROM json_each(?))`,
      JSON.stringify([...pending.messages]))) pending.memories.add(id);
  }
  const reviewed=reconcileJobs(s,evidence.message_deletion_jobs);
  cleanDerived(s,projection,dirty,isolated,reviewed,evidence,at,isolatedTasks);
  replay(s,privacy,state,pending,clear);
  for (const key of s.all('SELECT runtime_id FROM group_projection_cleanup')) projection.clear(key.runtime_id);
  s.run('DELETE FROM group_projection_cleanup');
  retire(s,projection,privacy,targets,clear);
  attachments(s,at);
  scrubMatters(s,isolatedTasks.size>0 || pending.documents.size>0 || targets.size>0 || (state.memory_forget_rules??[]).some(r=>JSON.parse(r.plan_json).documents.length),report);
}
