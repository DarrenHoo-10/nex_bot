// Only pending forget operations are reversible. Keep their source rows
// outside the legacy database, before any queue or privacy mutation.
import { existsSync } from 'node:fs';
import { join } from 'node:path';
import { atomic, privateFile } from './files.mjs';
import { withdrawShots } from '../../../personal-os/cli-agents/dispatch-shots.ts';
import { dropVectors } from '../../../personal-os/retrieval-index.ts';
import { invalidateTaskRecalls } from '../../../personal-os/recall-schema.ts';
import { CoreMemory } from '../../../personal-os/core-memory.ts';

const hidden='[已遗忘]';
const list='(SELECT value FROM json_each(?))';
const keys=rows=>JSON.stringify(rows.map(r=>r.id));

export function retain(s,ctx,events) {
  const unknown=events.filter(e=>e.result==='unknown');
  const ids=action=>JSON.stringify(unknown.filter(e=>e.action===action).map(e=>e.object));
  const topics=ids('topic_forget'),messages=ids('message_forget');
  if (topics==='[]' && messages==='[]') return null;
  // Each job shares one context across rounds. Follow dispatches forward
  // and delegations in all directions. UNION terminates even on cycles.
  const tasks=s.all(`WITH RECURSIVE affected(id) AS (
    SELECT id FROM tasks WHERE conversation_id IN ${list}
      OR id IN (SELECT task_id FROM agent_messages WHERE id IN ${list})
    UNION SELECT t.id FROM affected a JOIN tasks seed ON seed.id=a.id
      JOIN agent_jobs j ON j.origin_task_id=a.id OR j.conversation_id=seed.conversation_id
      JOIN tasks t ON t.conversation_id=j.conversation_id
    UNION SELECT t.id FROM affected a JOIN a2a_messages d
      ON a.id IN (d.parent_task_id,d.child_task_id,d.root_task_id)
      JOIN tasks t ON t.id IN (d.parent_task_id,d.child_task_id,d.root_task_id)
    ) SELECT * FROM tasks WHERE id IN affected`,topics,messages);
  const taskIds=keys(tasks);
  const conversations=s.all(`SELECT * FROM conversations WHERE id IN ${list}
    OR id IN (SELECT conversation_id FROM tasks WHERE id IN ${list})
    OR id IN (SELECT conversation_id FROM agent_messages WHERE id IN ${list})`,topics,taskIds,messages);
  const jobs=s.all(`SELECT * FROM agent_jobs WHERE origin_task_id IN ${list} OR
    conversation_id IN (SELECT conversation_id FROM tasks WHERE id IN ${list})`,taskIds,taskIds);
  const splits=s.all(`SELECT * FROM job_splits WHERE origin_task_id IN ${list} OR
    id IN (SELECT split_id FROM agent_jobs WHERE id IN ${list})`,taskIds,keys(jobs));
  const reports=s.all(`SELECT * FROM agent_job_reports WHERE task_id IN ${list} OR job_id IN ${list}`,taskIds,keys(jobs));
  const jobSources=JSON.stringify([...jobs.map(j=>'job-start:'+j.id),...splits.map(j=>'job-split:'+j.id),
    ...reports.map(r=>'job-report:'+r.id)]);
  const bodies=s.all(`SELECT * FROM agent_messages WHERE id IN ${list} OR conversation_id IN ${list}
    OR task_id IN ${list} OR source_key IN ${list}`,messages,topics,taskIds,jobSources);
  const attachments=s.all(`SELECT * FROM chat_attachments a WHERE message_id IN ${list}
    OR (message_id IS NULL AND EXISTS(SELECT 1 FROM transcript t JOIN tasks k ON k.id=t.task_id
      WHERE k.id IN ${list} AND k.bot_id=a.bot_id AND t.role='assistant'
      AND (t.source_key LIKE 'image:%' OR t.source_key LIKE 'attachment:%')
      AND instr(t.content,'/api/attachments/'||a.id)>0))`,keys(bodies),taskIds);
  const documents=s.all(`SELECT * FROM memory_documents WHERE json_extract(source_json,'$.taskId') IN ${list}
    OR json_extract(source_json,'$.callId') IN (SELECT id FROM tool_calls WHERE task_id IN ${list})
    OR id IN (SELECT r.memory_document_id FROM memory_write_receipts r
      JOIN tool_calls c ON c.id=r.tool_call_id WHERE c.task_id IN ${list})`,taskIds,taskIds,taskIds);
  const docIds=keys(documents);
  const saved={version:1,cut:ctx.cut_id,rollback:ctx.rollback_id,attempt:ctx.input.attempt,
    tasks,conversations,jobs,splits,bodies,attachments,documents,agent_job_reports:reports,
    objects:s.all(`SELECT * FROM attachment_objects WHERE attachment_id IN ${list}`,keys(attachments)),
    links:s.all(`SELECT * FROM todo_attachments WHERE attachment_id IN ${list}`,keys(attachments)),
    shots:s.all(`SELECT * FROM bot_cli_dispatches WHERE delivery_task_id IN ${list}
      OR EXISTS(SELECT 1 FROM json_each(shots_tasks_json) WHERE value IN ${list})`,taskIds,taskIds)};
  for (const table of ['transcript','conversation_inputs','agent_journal','tool_calls'])
    saved[table]=s.all(`SELECT * FROM ${table} WHERE task_id IN ${list}`,taskIds);
  for (const table of ['memory_content','memory_document_versions','document_chunks','matter_pages'])
    saved[table]=s.all(`SELECT * FROM ${table} WHERE document_id IN ${list}`,docIds);
  for(const table of ['assistant_memories','assistant_memory_versions'])
    saved[table]=s.all(`SELECT m.* FROM ${table} m WHERE EXISTS(SELECT 1 FROM json_each(m.refs_json)
      WHERE json_extract(value,'$.id') IN ${list})`,keys(bodies));
  const calls=keys(saved.tool_calls);
  for(const table of ['routine_tool_receipts','job_tool_receipts'])
    saved[table]=s.all(`SELECT * FROM ${table} WHERE call_id IN ${list}`,calls);
  saved.reconciliations=s.all(`SELECT * FROM call_reconciliations WHERE tool_call_id IN ${list}`,calls);
  saved.audit=s.all(`SELECT * FROM audit_records WHERE entity_id IN ${list} OR entity_id IN ${list}`,taskIds,calls);
  saved.delegations=s.all(`SELECT * FROM a2a_messages WHERE parent_task_id IN ${list} OR child_task_id IN ${list}`,taskIds,taskIds);
  const pictureIds=saved.shots.flatMap(row=>JSON.parse(row.shots_json??'[]')
    .flatMap(pair=>[pair.before?.id,pair.after?.id]).filter(Boolean));
  saved.pictures=s.all(`SELECT * FROM cli_agent_images WHERE id IN ${list}`,JSON.stringify(pictureIds));
  const path=join(ctx.batch_root,'retained',ctx.input.attempt+'.enc');
  if (existsSync(path)) throw Error('existing isolation file');
  atomic(path,s.encrypt(JSON.stringify(saved)));
  privateFile(path);
  return saved;
}

export function isolateSources(s,held,at) {
  const calls=keys(held.tool_calls), taskIds=keys(held.tasks), attachments=keys(held.attachments);
  s.run(`UPDATE todos SET version=version+1,updated_at=? WHERE id IN
    (SELECT todo_id FROM todo_attachments WHERE attachment_id IN ${list})`,at,attachments);
  s.run(`DELETE FROM todo_attachments WHERE attachment_id IN ${list}`,attachments);
  s.run(`DELETE FROM chat_attachments WHERE id IN ${list}`,attachments);
  s.run(`UPDATE conversations SET title=?,version=version+1 WHERE id IN ${list}`,hidden,keys(held.conversations));
  for (const {id} of held.tasks) s.run('INSERT OR IGNORE INTO memory_forgotten_tasks(task_id) VALUES(?)',id);
  s.run(`UPDATE tasks SET objective=?,result_summary=? WHERE id IN ${list}`,hidden,hidden,taskIds);
  s.run(`UPDATE transcript SET content=?,stream_progress=NULL WHERE task_id IN ${list}`,hidden,taskIds);
  s.run(`UPDATE conversation_inputs SET content_json=? WHERE task_id IN ${list}`,JSON.stringify({text:hidden}),taskIds);
  s.run(`UPDATE agent_journal SET objective=?,result=? WHERE task_id IN ${list}`,hidden,hidden,taskIds);
  s.run(`UPDATE agent_jobs SET title=?,brief_json='{}',progress=NULL,stopped_at=coalesce(stopped_at,?) WHERE id IN ${list}`,hidden,at,keys(held.jobs));
  s.run(`UPDATE job_splits SET title=?,stopped_at=coalesce(stopped_at,?) WHERE id IN ${list}`,hidden,at,keys(held.splits));
  s.run(`UPDATE agent_job_reports SET summary=?,question=CASE WHEN question IS NOT NULL THEN ? END,detail=NULL WHERE id IN ${list}`,hidden,hidden,keys(held.agent_job_reports));
  const result=JSON.stringify({forgotten:true});
  s.run(`UPDATE tool_calls SET arguments_json='{}',canonical_envelope='{}',result_artifact_id=NULL,result_json=? WHERE task_id IN ${list}`,result,taskIds);
  for(const table of ['routine_tool_receipts','job_tool_receipts']) s.run(`UPDATE ${table} SET result_json=? WHERE call_id IN ${list}`,result,calls);
  s.run(`UPDATE call_reconciliations SET evidence_json='{}' WHERE tool_call_id IN ${list}`,calls);
  s.run(`UPDATE audit_records SET details_json='{}' WHERE entity_id IN ${list} OR entity_id IN ${list}`,taskIds,calls);
  s.run(`UPDATE a2a_messages SET payload=?,result=? WHERE parent_task_id IN ${list} OR child_task_id IN ${list}`,hidden,JSON.stringify({result:hidden}),taskIds,taskIds);
  withdrawShots(s,'id IN '+list,keys(held.shots));
  s.run(`UPDATE bot_cli_dispatches SET shots_off=1,shots_json=NULL WHERE id IN ${list}`,keys(held.shots));
  // Unpublished images are normally swept remotely. Keep their object
  // references in the private retention file until the intent is resolved.
  s.run(`DELETE FROM cli_agent_images WHERE published=0 AND id IN ${list}`,keys(held.pictures));
  for (const {id} of held.documents) {
    s.run("UPDATE memory_documents SET status='deleted',title=?,summary='',page_slug=NULL,source_json='{}',updated_at=?,version=version+1 WHERE id=?",hidden,at,id);
    s.run("UPDATE memory_content SET content='' WHERE document_id=?",id);
    for (const table of ['memory_document_versions','document_chunks','memory_search','document_chunk_search',
      'document_chunk_vectors','matter_pages','matter_vectors']) s.run('DELETE FROM '+table+' WHERE document_id=?',id);
    s.run('DELETE FROM kb_links WHERE from_document_id=? OR to_document_id=?',id,id);
    for(const table of ['assistant_topic_members','assistant_topic_member_scan'])
      s.run("DELETE FROM "+table+" WHERE kind='document' AND ref_id=?",id);
    dropVectors(s,'document',id);
    new CoreMemory(s).dropRefs(new Set(['memory:'+id]));
    invalidateTaskRecalls(s,['memory:'+id]);
  }
}
