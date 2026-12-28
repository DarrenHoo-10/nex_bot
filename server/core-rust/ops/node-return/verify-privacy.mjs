// Reconstruct the quarantine set from the stopped copy. In particular,
// missing task markers and detached attachments cannot hide the original IDs.
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { closedDatabase, privateFile } from './files.mjs';
import { increment, digest } from './rows.mjs';

const hidden='[已遗忘]';

export function verifyIsolation(s,ctx,events,result) {
  const pending=events.filter(e=>e.result==='unknown' && ['message_forget','topic_forget'].includes(e.action));
  if (!pending.length) return;
  const path=join(ctx.batch_root,'retained',ctx.input.attempt+'.enc');
  let saved;
  try {
    privateFile(path);
    saved=JSON.parse(s.decrypt(readFileSync(path,'utf8')));
  } catch {increment(result,'forgottenTasks');return;}
  if(saved?.version!==1 || saved.attempt!==ctx.input.attempt || saved.cut!==ctx.cut_id ||
     saved.rollback!==ctx.rollback_id) {increment(result,'forgottenTasks');return;}
  const db=closedDatabase(join(ctx.batch_root,'primary','core.db'));
  const bad=()=>increment(result,'forgottenTasks');
  const old=(sql,...args)=>db.prepare(sql).all(...args);
  const compare=(name,rows)=>{
    if(!Array.isArray(saved[name]) || digest(rows.map(digest).sort())!==digest(saved[name].map(digest).sort())) bad();
  };
  const tasks=new Set(),topics=new Set(),messages=new Set(),conversations=new Set();
  try {
    for (const event of pending) {
      if(event.action==='topic_forget') {
        topics.add(event.object);
        conversations.add(event.object);
        for(const task of old('SELECT id FROM tasks WHERE conversation_id=?',event.object)) tasks.add(task.id);
        for(const row of old('SELECT id FROM agent_messages WHERE conversation_id=?',event.object)) messages.add(row.id);
      } else messages.add(event.object);
    }
    for (const id of messages) {
      for (const row of old('SELECT task_id,conversation_id FROM agent_messages WHERE id=?',id)) {
        if(row.task_id) tasks.add(row.task_id);
        if(row.conversation_id) conversations.add(row.conversation_id);
      }
    }
    // Reconstruct the reachable tasks independently from the stopped copy.
    // Iteration over the Set also visits every newly discovered task.
    const links=new Map(),rounds=new Map();
    const link=(id,group)=>{
      if(!links.has(id)) links.set(id,[]);
      links.get(id).push(group);
    };
    for(const row of old(`SELECT j.id,j.origin_task_id,t.id AS task FROM agent_jobs j
        JOIN tasks t ON t.conversation_id=j.conversation_id`)) {
      if(!rounds.has(row.id)) {
        rounds.set(row.id,new Set());
        if(row.origin_task_id) link(row.origin_task_id,rounds.get(row.id));
      }
      const group=rounds.get(row.id);
      group.add(row.task);
      link(row.task,group);
    }
    for(const row of old('SELECT parent_task_id,child_task_id,root_task_id FROM a2a_messages')) {
      const group=new Set(Object.values(row));
      for(const id of group) link(id,group);
    }
    const visited=new Set();
    for(const task of tasks) for(const group of links.get(task)??[]) {
      if(visited.has(group)) continue;
      visited.add(group);
      for(const id of group) tasks.add(id);
    }
    const ids=JSON.stringify([...tasks]);
    const fromTasks=' IN (SELECT value FROM json_each(?))';
    const source=old('SELECT * FROM tasks WHERE id'+fromTasks,ids);
    compare('tasks',source);
    for(const row of source) {
      conversations.add(row.conversation_id);
      if(!s.get(`SELECT 1 FROM tasks t JOIN memory_forgotten_tasks f ON f.task_id=t.id
        WHERE t.id=? AND t.objective=? AND t.result_summary=?`,row.id,hidden,hidden)) bad();
    }
    for(const row of old('SELECT id FROM agent_messages WHERE task_id'+fromTasks,ids)) messages.add(row.id);
    const jobs=old(`SELECT * FROM agent_jobs WHERE origin_task_id${fromTasks}
      OR conversation_id IN (SELECT conversation_id FROM tasks WHERE id${fromTasks})`,ids,ids);
    compare('jobs',jobs);
    const reports=old(`SELECT * FROM agent_job_reports WHERE job_id${fromTasks} OR task_id${fromTasks}`,
      JSON.stringify(jobs.map(j=>j.id)),ids);
    compare('agent_job_reports',reports);
    for(const report of reports) {
      const live=s.get('SELECT summary,question,detail FROM agent_job_reports WHERE id=?',report.id);
      if(!live || live.summary!==hidden || (live.question!=null && live.question!==hidden) || live.detail!=null) bad();
      for(const m of old('SELECT id FROM agent_messages WHERE source_key=?','job-report:'+report.id)) messages.add(m.id);
    }
    const splits=new Set(jobs.map(j=>j.split_id).filter(Boolean));
    for(const job of jobs) {
      if(!s.get("SELECT 1 FROM agent_jobs WHERE id=? AND title=? AND brief_json='{}' AND progress IS NULL AND stopped_at IS NOT NULL",job.id,hidden)) bad();
      for(const m of old('SELECT id FROM agent_messages WHERE source_key=?','job-start:'+job.id)) messages.add(m.id);
    }
    for(const row of old('SELECT id FROM job_splits WHERE origin_task_id'+fromTasks,ids)) splits.add(row.id);
    compare('splits',old('SELECT * FROM job_splits WHERE id'+fromTasks,JSON.stringify([...splits])));
    compare('conversations',old('SELECT * FROM conversations WHERE id'+fromTasks,JSON.stringify([...conversations])));
    for(const id of splits) {
      if(!s.get('SELECT 1 FROM job_splits WHERE id=? AND title=? AND stopped_at IS NOT NULL',id,hidden)) bad();
      for(const m of old('SELECT id FROM agent_messages WHERE source_key=?','job-split:'+id)) messages.add(m.id);
    }
    const mids=JSON.stringify([...messages]);
    compare('bodies',old('SELECT * FROM agent_messages WHERE id'+fromTasks,mids));
    if(s.get('SELECT 1 FROM agent_messages WHERE deleted_at IS NULL AND id'+fromTasks,mids)) bad();
    for (const id of conversations) {
      if(s.get("SELECT 1 FROM conversations WHERE id=? AND (title NOT IN ('',?) OR (? AND status!='deleted'))",id,hidden,Number(topics.has(id)))) bad();
    }
    for(const [table,condition] of Object.entries({
      transcript:"content IS NOT '[已遗忘]' OR stream_progress IS NOT NULL",
      conversation_inputs:"content_json IS NOT '{\"text\":\"[已遗忘]\"}'",
      agent_journal:"objective IS NOT '[已遗忘]' OR result IS NOT '[已遗忘]'",
      tool_calls:"arguments_json!='{}' OR canonical_envelope!='{}' OR result_artifact_id IS NOT NULL OR result_json IS NOT '{\"forgotten\":true}'",
    })) {
      compare(table,old('SELECT * FROM '+table+' WHERE task_id'+fromTasks,ids));
      if(s.get(`SELECT 1 FROM ${table} WHERE task_id${fromTasks} AND (${condition})`,ids)) bad();
    }
    const calls=old('SELECT id FROM tool_calls WHERE task_id'+fromTasks,ids);
    const callIds=JSON.stringify(calls.map(row=>row.id));
    compare('reconciliations',old('SELECT * FROM call_reconciliations WHERE tool_call_id'+fromTasks,callIds));
    compare('audit',old('SELECT * FROM audit_records WHERE entity_id'+fromTasks+' OR entity_id'+fromTasks,callIds,ids));
    compare('delegations',old('SELECT * FROM a2a_messages WHERE parent_task_id'+fromTasks+' OR child_task_id'+fromTasks,ids,ids));
    if(s.get(`SELECT 1 FROM call_reconciliations WHERE tool_call_id${fromTasks} AND evidence_json IS NOT '{}'
        UNION ALL SELECT 1 FROM audit_records WHERE (entity_id${fromTasks} OR entity_id${fromTasks}) AND details_json IS NOT '{}'
        UNION ALL SELECT 1 FROM a2a_messages WHERE (parent_task_id${fromTasks} OR child_task_id${fromTasks})
          AND (payload IS NOT ? OR result IS NOT ?)`,callIds,callIds,ids,ids,ids,hidden,JSON.stringify({result:hidden}))) bad();
    for (const table of ['job_tool_receipts','routine_tool_receipts']) {
      compare(table,old('SELECT * FROM '+table+' WHERE call_id'+fromTasks,callIds));
      if (s.get(`SELECT 1 FROM ${table} r JOIN tool_calls c ON c.id=r.call_id
          WHERE c.task_id${fromTasks} AND r.result_json IS NOT '{"forgotten":true}'`,ids)) bad();
    }
    const shots=old(`SELECT * FROM bot_cli_dispatches WHERE delivery_task_id${fromTasks} OR
      id IN (SELECT d.id FROM bot_cli_dispatches d,json_each(d.shots_tasks_json) j WHERE j.value${fromTasks})`,ids,ids);
    compare('shots',shots);
    const pictures=new Set();
    for (const shot of shots) for (const pair of JSON.parse(shot.shots_json??'[]')) {
      for(const picture of [pair.before,pair.after]) {
        if(picture?.id) pictures.add(picture.id);
        if(picture?.id && s.get('SELECT 1 FROM cli_agent_images WHERE id=? AND published=1',picture.id)) bad();
      }
    }
    compare('pictures',old('SELECT * FROM cli_agent_images WHERE id'+fromTasks,JSON.stringify([...pictures])));
    for(const shot of shots) if(s.get('SELECT 1 FROM bot_cli_dispatches WHERE id=? AND (shots_off!=1 OR shots_json IS NOT NULL)',shot.id)) bad();
    const attachments=old(`SELECT * FROM chat_attachments WHERE message_id${fromTasks} OR
      (message_id IS NULL AND id IN (SELECT a.id FROM chat_attachments a JOIN tasks t ON t.bot_id=a.bot_id
        JOIN transcript x ON x.task_id=t.id WHERE x.role='assistant' AND (x.source_key LIKE 'image:%' OR x.source_key LIKE 'attachment:%')
        AND instr(x.content,'/api/attachments/'||a.id)>0 AND t.id${fromTasks}))`,mids,ids);
    compare('attachments',attachments);
    const files=JSON.stringify(attachments.map(row=>row.id));
    compare('objects',old('SELECT * FROM attachment_objects WHERE attachment_id'+fromTasks,files));
    compare('links',old('SELECT * FROM todo_attachments WHERE attachment_id'+fromTasks,files));
    for(const {id} of attachments) {
      for(const link of old('SELECT * FROM todo_attachments ta JOIN todos t ON t.id=ta.todo_id WHERE ta.attachment_id=?',id)) {
        if(s.get('SELECT 1 FROM todos WHERE id=? AND version<=?',link.todo_id,link.version)) bad();
      }
      if(s.get('SELECT 1 FROM chat_attachments WHERE id=? UNION ALL SELECT 1 FROM todo_attachments WHERE attachment_id=?',id,id)) bad();
    }
    const docs=old(`SELECT DISTINCT d.* FROM memory_documents d LEFT JOIN tool_calls t ON t.id=json_extract(d.source_json,'$.callId')
      WHERE t.task_id${fromTasks} OR json_extract(d.source_json,'$.taskId')${fromTasks}
        OR EXISTS (SELECT 1 FROM memory_write_receipts r WHERE r.memory_document_id=d.id
          AND r.tool_call_id${fromTasks})`,ids,ids,callIds);
    compare('documents',docs);
    const dids=JSON.stringify(docs.map(d=>d.id));
    for (const table of ['memory_content','memory_document_versions','document_chunks','matter_pages'])
      compare(table,old('SELECT * FROM '+table+' WHERE document_id'+fromTasks,dids));
    for(const {id} of docs) {
      if(!s.get(`SELECT 1 FROM memory_documents WHERE id=? AND title=? AND summary='' AND status='deleted'
          AND page_slug IS NULL AND source_json='{}'`,id,hidden)) bad();
      if(s.get(`SELECT 1 FROM memory_content WHERE document_id=? AND content<>'' UNION ALL
          SELECT 1 FROM memory_document_versions WHERE document_id=? UNION ALL
          SELECT 1 FROM document_chunks WHERE document_id=?`,id,id,id)) bad();
    }
    if(tasks.size && s.get('SELECT 1 FROM matter_lookups')) bad();
  } finally {db.close();}
}

export function verifySearch(s,evidence,priorMemories,result) {
  const invalid=()=>increment(result,'forgottenIndex');
  const references=[
    ['workspace_memory_search','memory_id','workspace_memories'],
    ['assistant_memory_search','memory_id','assistant_memories'],
    ['memory_search','document_id','memory_documents'],
    ['conversation_episode_search','episode_id','conversation_episodes']
  ];
  for (const [table,key,parent] of references) {
    const status=parent==='conversation_episodes'?'':" AND r.status='active'";
    if(s.get(`SELECT 1 FROM ${table} x WHERE NOT EXISTS (SELECT 1 FROM ${parent} r WHERE r.id=x.${key}${status})`)) invalid();
  }
  // Legacy notes and knowledge documents share the matter embedding table.
  if(s.get(`SELECT 1 FROM matter_vectors v WHERE
    NOT EXISTS(SELECT 1 FROM memory_documents d WHERE d.id=v.document_id AND d.status='active') AND
    NOT EXISTS(SELECT 1 FROM workspace_memories w WHERE w.id=v.document_id AND w.status='active')`)) invalid();
  for(const table of ['document_chunk_search','document_chunk_vectors']) {
    if(s.get(`SELECT 1 FROM ${table} x WHERE NOT EXISTS(SELECT 1 FROM document_chunks c
        JOIN memory_documents d ON d.id=c.document_id AND d.status='active'
        WHERE c.document_id=x.document_id AND c.chunk_index=x.chunk_index)`)) invalid();
  }
  for(const [kind,parent] of Object.entries({memory:'assistant_memories',workspace_memory:'workspace_memories',
    document:'memory_documents',episode:'conversation_episodes'})) {
    const status=kind==='episode'?'':" AND r.status='active'";
    if(s.get(`SELECT 1 FROM memory_vectors x WHERE x.kind=? AND NOT EXISTS(
      SELECT 1 FROM ${parent} r WHERE r.id=x.ref_id${status})`,kind)) invalid();
  }
  for(const row of evidence.reviewed_memories??[]) {
    const current=s.get("SELECT * FROM assistant_memories WHERE id=? AND status='active'",row.id);
    if (!current) continue;
    // A later PG edit alone does not replace the memory in the stopped
    // copy. Only an applied review must exactly match PG and drop vectors.
    const prior=priorMemories.get(row.id);
    const carried=current.version===prior?.version;
    const expected=carried?prior:row;
    if(!prior || current.version<prior.version ||
        ['version','content','title','refs_json','bot_id'].some(k=>expected[k]!==current[k])) invalid();
    const index=s.all('SELECT body FROM assistant_memory_search WHERE memory_id=?',row.id);
    if(index.length!==1 || index[0].body!==expected.title+'\n'+expected.content) invalid();
    if(carried) continue;
    if(s.get("SELECT 1 FROM memory_vectors WHERE kind='memory' AND ref_id=?",row.id)) invalid();
    const versions=s.all('SELECT version,content,refs_json FROM assistant_memory_versions WHERE id=?',row.id);
    if(versions.length!==1 || Object.keys(versions[0]).some(k=>versions[0][k]!==row[k])) invalid();
  }
}
