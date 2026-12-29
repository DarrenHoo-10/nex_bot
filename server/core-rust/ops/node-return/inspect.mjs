// Read-side reconstruction. Never consume the writer's report, inferred
// decisions, or queue selection logic.
import { existsSync,readFileSync } from 'node:fs';
import { join } from 'node:path';
import { digest,increment } from './rows.mjs';
import { closedDatabase, privateFile } from './files.mjs';

export function baseline(ctx,snapshot) {
  const path=join(ctx.batch_root,'primary','core.db');
  const db=closedDatabase(path);
  try {
    const head=snapshot.evidence.sync_head?.[0];
    const base=Math.max(head?.cursor_value??0,db.prepare(`SELECT coalesce(max(n),0) n FROM
      (SELECT max(seq) n FROM sync_events UNION ALL SELECT seq FROM sqlite_sequence WHERE name='sync_events')`).get().n);
    const privacyBase=Math.max(head?.privacy_epoch??0,db.prepare('SELECT privacy_epoch FROM sync_state WHERE id=1').get().privacy_epoch);
    const ddl="SELECT type,name,sql FROM sqlite_schema ORDER BY type,name";
    const priorMemories=new Map(),closedReviews=new Set();
    if(snapshot.evidence.message_deletion_jobs?.length) {
      for(const row of db.prepare(`SELECT j.bot_id,j.group_id,m.value AS id FROM message_deletion_jobs j,
        json_each(j.message_ids) m WHERE j.completed_at IS NOT NULL`).iterate())
        closedReviews.add(JSON.stringify([row.bot_id,row.group_id,row.id]));
    }
    if (snapshot.evidence.reviewed_memories?.length) {
      const memory=db.prepare('SELECT version,content,title,refs_json,bot_id FROM assistant_memories WHERE id=?');
      for(const {id} of snapshot.evidence.reviewed_memories) priorMemories.set(id,memory.get(id));
    }
    const deletedSubjects=db.prepare('SELECT issuer,subject FROM deleted_subjects').all();
    return {schema:digest(db.prepare(ddl).all()),deletedSubjects,priorMemories,closedReviews,reset:{base,privacyBase,seq:base+1_000_000_000,privacy:privacyBase+1_000_000},
      tokens:new Map(db.prepare('SELECT bot_id,token_hash FROM external_bots').all().map(r=>[r.bot_id,r.token_hash])),
      matters:db.prepare('SELECT document_id FROM matter_pages').all().map(r=>r.document_id)};
  } finally {db.close();}
}

export function readJournal(s) {
  const path=join(s.dir,'forget-journal.json');
  if (!existsSync(path)) return [];
  privateFile(path);
  const entries=JSON.parse(s.decrypt(readFileSync(path,'utf8')));
  if (!Array.isArray(entries)) throw Error('invalid journal');
  return entries;
}

export function decisions(ctx,snapshot,records) {
  const accepted=new Map();
  for (const key of ['app.protection_commit','control.protection_commit']) {
    for(const row of snapshot.evidence[key]??[]) accepted.set(row.event_id,row.operation_id);
  }
  return records.map(event=>{
    const commit=accepted.has(event.eventId);
    if (commit && accepted.get(event.eventId)!==event.operationId) throw Error('wrong seal');
    const legacyDeny=event.operationId==null && ['isolate','deleted'].includes(event.action);
    const known=commit || event.action==='session' || legacyDeny;
    return {...event,result:known?'confirmed':ctx.emergency||ctx.offline?'unknown':'uncommitted'};
  });
}

export function expectedMarkers(ctx,snapshot,events,original) {
  const lookup=new Map(Object.entries(ctx.accounts).map(([wid,key])=>[wid,{key}]));
  const pending=new Set(), cancelled=new Set(), confirmed=new Set();
  function add(wid,subject,key) {
    if (lookup.has(wid) && lookup.get(wid).key!==key || key!==digest([ctx.issuer,subject])) throw Error('account conflict');
    lookup.set(wid,{subject,key});
  }
  if (ctx.legacy_directory && existsSync(ctx.legacy_directory)) {
    const db=closedDatabase(ctx.legacy_directory);
    try {
      for(const row of db.prepare('SELECT * FROM enrollment').iterate()) add(row.wid,row.subject,row.key);
      for(const row of db.prepare('SELECT * FROM quarantine').iterate()) {
        if(row.held) pending.add(row.wid);
        else cancelled.add(row.id);
      }
    } finally {db.close();}
  }
  for(const r of snapshot.evidence.identity??[]) {
    if (r.issuer!==ctx.issuer || r.target_wid===ctx.wid) continue;
    add(r.target_wid,r.subject,digest([ctx.issuer,r.subject]));
    if (r.revoked_at!=null) pending.add(r.target_wid);
  }
  for(const event of events) {
    if(event.result==='uncommitted') continue;
    if(event.action==='deleted') (event.result==='confirmed'?confirmed:pending).add(event.object);
    if(event.action==='isolate'&&!cancelled.has(event.operationId)) pending.add(event.object);
  }
  // Reconstruct the union independently. Reading the candidate here could
  // make an injected deletion (or an omitted one) validate itself.
  const gone=new Map();
  for(const row of [...original,...snapshot.state.deleted_subjects??[]]) {
    gone.set(digest([row.issuer,row.subject]),row.subject);
  }
  for(const subject of ctx.retired_subjects) gone.set(digest([ctx.issuer,subject]),subject);
  const results=[];
  for(const wid of [...confirmed,...pending]) if(!lookup.has(wid)) throw Error('missing account');
  for(const [wid,row] of lookup) {
    const closed=gone.has(row.key)||confirmed.has(wid);
    if(!closed && !pending.has(wid)) continue;
    const subject=row.subject??gone.get(row.key);
    if(closed) {
      if(!subject || row.key!==digest([ctx.issuer,subject])) throw Error('missing confirmed subject');
      gone.set(row.key,subject);
    }
    results.push({key:row.key,subject,state:closed?'confirmed':'unknown'});
  }
  return {markers:results,gone};
}

export function checkHistory(s,projection,snapshot,events,result,closedReviews) {
  const dirty=new Set(), hidden=new Set();
  const msg=new Map(snapshot.inventory.agent_messages?.map(row=>[row.id,row]));
  const groups=new Map(snapshot.inventory.group_messages?.map(row=>[row.id,row]));
  const isolatedTopics=new Set();
  for(const event of events) {
    if(event.result==='uncommitted') continue;
    if(event.action==='message_forget') hidden.add(event.object);
    if(event.action==='topic_forget') isolatedTopics.add(event.object);
  }
  for(const row of snapshot.evidence.redacted_messages??[]) if(row.forgotten) hidden.add(row.id);
  for(const topic of isolatedTopics) {
    const bot=s.get('SELECT bot_id FROM conversations WHERE id=?',topic);
    if(bot) dirty.add(bot.bot_id);
    for(const m of s.all('SELECT id FROM agent_messages WHERE conversation_id=?',topic)) hidden.add(m.id);
  }
  if(snapshot.inventory.agent_messages) for (const row of s.db.prepare('SELECT id,bot_id FROM agent_messages').iterate()) {
    if(!msg.has(row.id) || msg.get(row.id).deleted_at!=null) dirty.add(row.bot_id);
  }
  if(snapshot.inventory.group_messages) for(const row of s.db.prepare('SELECT id,group_id FROM group_messages').iterate()){
    if(groups.has(row.id) && groups.get(row.id).deleted_at==null) continue;
    if(s.get(`SELECT 1 FROM bot_cli_dispatches WHERE group_id=? AND group_message_id=? AND shots_dir IS NOT NULL AND
      (shots_off<>1 OR shots_json IS NOT NULL)`,row.group_id,row.id)) increment(result,'projection');
    for(const link of s.all('SELECT * FROM group_conversations WHERE group_id=?',row.group_id)) {
      if(link.through_seq!==0) increment(result,'projection');
      dirty.add(link.bot_id);
    }
  }
  for(const id of hidden) {
    const row=s.get('SELECT bot_id,deleted_at,content FROM agent_messages WHERE id=?',id);
    if(!row) continue;
    dirty.add(row.bot_id);
    if(row.deleted_at==null && row.content!=='[已遗忘]') increment(result,'message');
    if(s.get('SELECT 1 FROM chat_attachments WHERE message_id=?',id)) increment(result,'message');
  }
  for(const bot of dirty) {
    for(const table of ['context_checkpoints','assistant_working_notes','conversation_handovers','task_recall','conversation_episodes',
      'conversation_note_items','conversation_note_item_history']) {
      if(s.get('SELECT 1 FROM '+table+' WHERE bot_id=? LIMIT 1',bot)) increment(result,'projection');
    }
    for(const {id} of s.all('SELECT id FROM runtime_sessions WHERE bot_id=?',bot)) {
      if(projection.db.prepare('SELECT 1 FROM projection_entries WHERE runtime_id=? UNION ALL SELECT 1 FROM projections WHERE id=? LIMIT 1').get(id,id))
        increment(result,'projection');
    }
  }
  const unfinished=new Set(),alreadyClosed=new Set();
  for(const row of snapshot.evidence.message_deletion_jobs??[]) if(row.completed_at==null)
    for(const id of JSON.parse(row.message_ids)) unfinished.add(JSON.stringify([row.bot_id,row.group_id,id]));
  for(const row of snapshot.evidence.message_deletion_jobs??[]) if(row.completed_at!=null) {
    for(const id of JSON.parse(row.message_ids)) {
      if(unfinished.has(JSON.stringify([row.bot_id,row.group_id,id]))) continue;
      if(s.get(`SELECT 1 FROM message_deletion_jobs j,json_each(j.message_ids) m WHERE j.completed_at IS NULL
        AND j.bot_id IS ? AND j.group_id IS ? AND m.value=?`,row.bot_id,row.group_id,id)) increment(result,'deleted.reviews');
      // A version predating an already completed review can still cite
      // the removed source. Its active revision must not cite it.
      if(row.bot_id) {
        const closed=closedReviews.has(JSON.stringify([row.bot_id,row.group_id,id]));
        (closed?alreadyClosed:hidden).add(id);
      }
    }
  }
  if(alreadyClosed.size && s.get(`SELECT 1 FROM assistant_memories a,json_each(a.refs_json) r
       WHERE a.status='active' AND json_extract(r.value,'$.id') IN (SELECT value FROM json_each(?))
       LIMIT 1`,JSON.stringify([...alreadyClosed]))) increment(result,'message');
  if(hidden.size && s.get(`SELECT 1 FROM (
       SELECT refs_json FROM assistant_memories WHERE status='active'
       UNION ALL SELECT refs_json FROM assistant_memory_versions
     ) a,json_each(a.refs_json) r WHERE json_extract(r.value,'$.id')
        IN (SELECT value FROM json_each(?)) LIMIT 1`,JSON.stringify([...hidden]))) increment(result,'message');
}
