// Synthetic SQLite rows for the two legacy mobile eligibility checks.
// D25 owns the workbench, queue and creator filters, so those tables are empty.
import { DatabaseSync } from 'node:sqlite'
import { stripTypeScriptTypes } from 'node:module'
import { runInNewContext } from 'node:vm'

export function mobileSamples(read, part) {
  const roots = read('server/personal-os/cli-agents/mobile-notify.ts')
  const attention = read('server/personal-os/cli-agents/attention.ts')
  const code = [
    roots.slice(roots.indexOf('export function markMobileRoots')).replace('export ', ''),
    'class Routing { constructor(store){this.store=store}',
    part(attention, 'private turnRouting(', 'private cachedTurnReply('),
    '}',
    'function child(mobileRoute, dispatch){',
    part(attention, 'const mobileChild =', 'const mobileHandling ='),
    'return mobileChild}',
    '({ markMobileRoots, Routing, child })'
  ].join('\n')
  const legacy = runInNewContext(stripTypeScriptTypes(code), {}, {timeout: 1000})
  const db = new DatabaseSync(':memory:')
  try {
    db.exec(`
      CREATE TABLE cli_team_workers(run_id,session_key,created_at);
      CREATE TABLE cli_team_runs(id,lead_key,status,created_at,finished_at,updated_at);
      CREATE TABLE cli_agent_workbench(id,session_key,kind,parent_id,archived,deleted_at);
      CREATE TABLE cli_agent_workbench_segments(workbench_id,session_key);
      CREATE TABLE cli_agent_ops(session_key,op,status,created_by,args_json,created_at);
      CREATE TABLE bot_cli_dispatches(session_key,bot_id,status,created_at,updated_at);
      CREATE TABLE bots(id,workspace_id,owner_user_id);
      CREATE TABLE cli_agent_supervision_actions(session_key,ended_at,status);
      CREATE TABLE cli_session_attention(session_key,workspace_id,owner_user_id,turn_ended_at,turn_device_ended_at,turn_reason);
      INSERT INTO bots VALUES('b','fixture','local-owner');
    `)
    const store = {workspace:'fixture', owner:'local-owner', all:(sql,...args)=>db.prepare(sql).all(...args)}
    const runs = ['active','paused','finished','cancelled']
    const workers = runs.map((status,i)=>({run:status,key:'dev:pi:'+status,state:['active','active','stopped','failed'][i]}))
    for(const w of workers) {
      db.prepare('INSERT INTO cli_team_runs VALUES(?,?,?,1,50,50)').run(w.run,'dev:pi:lead-'+w.run,w.run)
      db.prepare('INSERT INTO cli_team_workers VALUES(?,?,2)').run(w.run,w.key)
    }
    const dispatches = ['running','reviewing','needs_user','accepted','cancelled'].map(status=>({key:'dev:pi:bot-'+status,status}))
    for(const d of dispatches) db.prepare('INSERT INTO bot_cli_dispatches VALUES(?,?,?,?,?)').run(d.key,'b',d.status,50,100)
    const sessions = [...workers,...dispatches,{key:'dev:pi:lead-finished'},{key:'other:pi:active'},{key:'dev:pi:private'}].map(({key})=>({key}))
    const allowed = new Set(legacy.markMobileRoots(store, sessions).filter(s=>s.mobileNotify).map(s=>s.key))
    const turns = [49,50,75,100,101].map(since=>{
      db.exec('DELETE FROM cli_session_attention')
      const items = sessions.map(({key},i)=>({key,phase:i%2?'error':'done',since,rank:i%2?0:20,counted:!!(i%2)}))
      for(const item of items) db.prepare('INSERT INTO cli_session_attention VALUES(?,?,?,?,?,?)').run(item.key,store.workspace,store.owner,since,1,item.phase==='error'?'error':'end')
      const routing = new legacy.Routing(store).turnRouting(items.map(v=>v.key))
      const expected = items.filter(({key})=>allowed.has(key)&&!legacy.child(routing.get(key))).map(v=>v.key)
      return {since,expected}
    })
    return {workers,dispatches,keys:sessions.map(v=>v.key),turns}
  } finally {
    db.close()
  }
}
