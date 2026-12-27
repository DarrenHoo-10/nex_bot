import { Episodes } from '../../../personal-os/episodes.ts';
import { deleteNotesForBot } from '../../../personal-os/note-items.ts';
import { deleteHandoversForBot } from '../../../personal-os/handover.ts';
import { dropVectors } from '../../../personal-os/retrieval-index.ts';
import { leaveContainers } from '../../../personal-os/topic-tree.ts';
import { withdrawShots } from '../../../personal-os/cli-agents/dispatch-shots.ts';
import { CoreMemory } from '../../../personal-os/core-memory.ts';
import { invalidateTaskRecalls } from '../../../personal-os/recall-schema.ts';

export function clearGroup(s,group,rows) {
  for (const row of rows) withdrawShots(s,'group_id=? AND group_message_id=?',group,row.id);
  s.run(`INSERT OR IGNORE INTO group_projection_cleanup
    SELECT r.id FROM runtime_sessions r JOIN group_conversations c ON c.conversation_id=r.conversation_id WHERE c.group_id=?`,group);
  s.run('UPDATE group_conversations SET through_seq=0 WHERE group_id=?',group);
}

export function retireMemory(s,id) {
  leaveContainers(s,[id]);
  s.run("UPDATE assistant_memories SET status='retired' WHERE id=?",id);
  s.run('DELETE FROM assistant_memory_search WHERE memory_id=?',id);
  dropVectors(s,'memory',id);
  new CoreMemory(s).dropRefs(new Set(['memory:'+id]));
  invalidateTaskRecalls(s,['memory:'+id]);
}

// The legacy worker consumes a whole batch per job. A completed PG review
// must cover every id in that batch, including jobs already in the backup.
export function reconcileJobs(s,rows) {
  const completed=new Map(), pending=new Set();
  const key=(row,id)=>JSON.stringify([row.bot_id,row.group_id,id]);
  for (const row of rows??[]) {
    for (const id of JSON.parse(row.message_ids)) {
      if (row.completed_at==null) pending.add(key(row,id));
      else completed.set(key(row,id),row.completed_at);
    }
  }
  const reviewed=new Set();
  for (const row of s.all('SELECT * FROM message_deletion_jobs WHERE completed_at IS NULL')) {
    const ids=JSON.parse(row.message_ids);
    if (!ids.length) continue;
    const remaining=ids.filter(id=>!completed.has(key(row,id)) || pending.has(key(row,id)));
    if (remaining.length===ids.length) continue;
    for (const id of ids) if (!remaining.includes(id)) reviewed.add(id);
    if (remaining.length) {
      s.run('UPDATE message_deletion_jobs SET message_ids=?,cursor=0,document_cursor=0,ledger_cursor=0 WHERE id=?',
        JSON.stringify(remaining),row.id);
    } else {
      const at=ids.reduce((value,id)=>Math.max(value,completed.get(key(row,id))),0);
      s.run('UPDATE message_deletion_jobs SET completed_at=? WHERE id=?',at,row.id);
    }
  }
  return reviewed;
}

export function cleanDerived(s,projection,bots,isolated,reviewed,evidence,at,isolatedTasks) {
  const gone=new Set(isolated);
  for (const bot of bots) {
    for (const {id} of s.all('SELECT id FROM runtime_sessions WHERE bot_id=?',bot)) {
      projection.clear(id);
      s.run('DELETE FROM compaction_failures WHERE runtime_id=?',id);
    }
    s.run('DELETE FROM context_checkpoints WHERE bot_id=?',bot);
    s.run('DELETE FROM assistant_working_notes WHERE bot_id=?',bot);
    s.run('DELETE FROM task_recall WHERE bot_id=?',bot);
    deleteNotesForBot(s,bot);
    deleteHandoversForBot(s,bot);
    for (const ref of new Episodes(s).forgetBot(bot)) gone.add(ref);
  }
  if (!gone.size && !reviewed.size && !isolatedTasks.size) return;
  const changes=new Map((evidence.reviewed_memories??[]).map(row=>[row.id,row]));
  const affected=new Set([...gone,...reviewed]);
  const references=JSON.stringify([...affected]);
  const ids=s.all(`SELECT DISTINCT m.id FROM (SELECT id,refs_json FROM assistant_memories
      UNION ALL SELECT id,refs_json FROM assistant_memory_versions) m JOIN json_each(m.refs_json) r
    WHERE json_extract(r.value,'$.id') IN (SELECT value FROM json_each(?))`,references);
  for (const {id} of ids) {
    const mem=s.get("SELECT * FROM assistant_memories WHERE id=? AND status='active'",id);
    if (!mem) continue;
    const refs=JSON.parse(mem.refs_json);
    const row=changes.get(id);
    if (refs.some(r=>gone.has(r.id))) {retireMemory(s,id); continue;}
    if (!refs.some(r=>reviewed.has(r.id))) continue;
    // Keep/revise only an existing memory after PG has removed all
    // affected citations. A revision cannot bring a lost source back.
    if (!row || row.bot_id!==mem.bot_id || row.status!=='active' || row.version<=mem.version ||
        JSON.parse(row.refs_json).some(r=>affected.has(r.id))) {retireMemory(s,id); continue;}
    s.run(`UPDATE assistant_memories SET title=?,content=?,refs_json=?,version=?,updated_at=?,sensitivity=?
      WHERE id=?`,row.title,row.content,row.refs_json,row.version,row.updated_at,row.sensitivity??mem.sensitivity,id);
    s.run('DELETE FROM assistant_memory_versions WHERE id=?',id);
    s.run('INSERT INTO assistant_memory_versions VALUES(?,?,?,?,?)',id,row.version,row.content,row.refs_json,row.updated_at);
    s.run('DELETE FROM assistant_memory_search WHERE memory_id=?',id);
    s.run('INSERT INTO assistant_memory_search(memory_id,body) VALUES(?,?)',id,row.title+' '+row.content);
    dropVectors(s,'memory',id);
    new CoreMemory(s).dropRefs(new Set(['memory:'+id]));
  }
  if (!isolated.size && !isolatedTasks.size) return;
  const selection=JSON.stringify([...isolated]);
  // Keep original messages behind the old deletion filter. Prevent a
  // background review of uncertain content and hide offline attachments.
  for (const job of s.all('SELECT id,message_ids FROM message_deletion_jobs WHERE completed_at IS NULL')) {
    const ids=JSON.parse(job.message_ids), keep=ids.filter(id=>!isolated.has(id));
    if (keep.length===ids.length) continue;
    if (!keep.length) s.run('UPDATE message_deletion_jobs SET completed_at=? WHERE id=?',at,job.id);
    else s.run('UPDATE message_deletion_jobs SET message_ids=? WHERE id=?',JSON.stringify(keep),job.id);
  }
  for(const {id} of s.all('SELECT DISTINCT task_id id FROM agent_messages WHERE task_id IS NOT NULL AND id IN (SELECT value FROM json_each(?))',selection)) isolatedTasks.add(id);
  for (const id of isolatedTasks) {
    s.run('INSERT OR IGNORE INTO memory_forgotten_tasks(task_id) VALUES(?)',id);
    // Isolate task copies from model input while retaining the original
    // text in the private database, outside all searchable legacy tables.
    s.run(`CREATE TABLE IF NOT EXISTS return_isolation(task_id TEXT PRIMARY KEY,body TEXT NOT NULL) STRICT`);
    const task=s.get('SELECT objective,result_summary FROM tasks WHERE id=?',id);
    const transcript=s.all('SELECT rowid,content FROM transcript WHERE task_id=?',id);
    const inputs=s.all('SELECT rowid,content_json FROM conversation_inputs WHERE task_id=?',id);
    const journal=s.all('SELECT rowid,objective,result FROM agent_journal WHERE task_id=?',id);
    s.run('INSERT OR IGNORE INTO return_isolation VALUES(?,?)',id,s.encrypt(JSON.stringify({task,transcript,inputs,journal})));
    s.run("UPDATE tasks SET objective='[已遗忘]',result_summary='[已遗忘]' WHERE id=?",id);
    s.run("UPDATE transcript SET content='[已遗忘]' WHERE task_id=?",id);
    s.run("UPDATE conversation_inputs SET content_json=? WHERE task_id=?",JSON.stringify({text:'[已遗忘]'}),id);
    s.run("UPDATE agent_journal SET objective='[已遗忘]',result='[已遗忘]' WHERE task_id=?",id);
    for (const d of s.all(`SELECT d.id FROM memory_documents d JOIN tool_calls c ON c.id=json_extract(d.source_json,'$.callId')
        WHERE c.task_id=? AND d.status='active'`,id)) {
      s.run("UPDATE memory_documents SET status='deleted',updated_at=?,version=version+1 WHERE id=?",at,d.id);
      s.run("DELETE FROM memory_search WHERE document_id=?",d.id);
      s.run("DELETE FROM document_chunk_search WHERE document_id=?",d.id);
      s.run("DELETE FROM document_chunk_vectors WHERE document_id=?",d.id);
      dropVectors(s,'document',d.id);
    }
  }
}

export function revokeModels(s,inventory) {
  if (!inventory.model_connections && !inventory.secrets) return;
  const models=new Map(inventory.model_connections?.map(row=>[row.id,row]));
  for (const old of s.all("SELECT * FROM model_connections WHERE status!='revoked' OR enabled=1 OR is_default=1")) {
    const row=models.get(old.id);
    const removed=(inventory.model_connections && (!row || row.status==='revoked' ||
      ('credential_ref' in row && row.credential_ref!==old.credential_ref))) ||
      (old.credential_ref && !s.get('SELECT 1 FROM secrets WHERE id=?',old.credential_ref));
    if (removed || row?.enabled===0 || row?.status==='disabled') {
      s.run('UPDATE model_connections SET status=?,enabled=0,is_default=0,version=version+1 WHERE id=?',removed?'revoked':'disabled',old.id);
      if(removed) s.run('DELETE FROM model_options WHERE connection_id=?',old.id);
    } else if (old.is_default && row?.is_default===0) s.run('UPDATE model_connections SET is_default=0 WHERE id=?',old.id);
  }
  if (!s.get("SELECT 1 FROM model_connections WHERE status='active' AND enabled=1 AND is_default=1")) {
    const usable=s.all("SELECT id FROM model_connections WHERE status='active' AND enabled=1 ORDER BY sort_order,id");
    const next=usable.find(r=>models.get(r.id)?.is_default===1)??usable[0];
    if (next) s.run('UPDATE model_connections SET is_default=1 WHERE id=?',next.id);
  }
}
