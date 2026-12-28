import { existsSync } from 'node:fs';
import { join } from 'node:path';
import { digest, increment, tableExists } from './rows.mjs';
import { closedDatabase, atomic } from './files.mjs';
import { revokeSession } from './state.mjs';

// A negative result in a stale export is not proof of non-commit. Preserve
// the old content and isolate its owner until the record can be reconciled.
export function protections(ctx, snapshot, records) {
  const sealed = new Map();
  for (const schema of ['control','app']) {
    for (const row of snapshot.evidence[schema+'.protection_commit'] ?? []) sealed.set(row.event_id, row.operation_id);
  }
  return Array.from(new Map(records.map(r=>[r.eventId,r])).values()).map(r=>{
    if (sealed.has(r.eventId) && sealed.get(r.eventId)!==r.operationId) throw Error('operation mismatch');
    const committed=sealed.has(r.eventId);
    // Legacy holds have no operation ID to look up in a frozen export.
    // They require an isolation marker, never a permanent deletion.
    const explicit=r.action==='session' || (!r.operationId && (r.action==='deleted' || r.action==='isolate'));
    return {...r, result: committed || explicit ? 'confirmed' : (ctx.offline || ctx.emergency) ? 'unknown' : 'uncommitted'};
  });
}

function subjects(s, ctx, snapshot) {
  const byWid=new Map(), byKey=new Map(), holds=new Set(), released=new Set();
  function add(wid, subject, key) {
    if (typeof wid!=='string' || !wid || wid===ctx.wid || wid===ctx.edge || !/^[a-f0-9]{64}$/.test(key)
        || (subject && key!==digest([ctx.issuer,subject]))) throw Error('directory identity');
    if ((byWid.has(wid) && byWid.get(wid).key!==key) || (byKey.has(key) && byKey.get(key).wid!==wid)) throw Error('directory collision');
    const row={wid,key,subject:subject ?? byWid.get(wid)?.subject};
    byKey.set(key,row);
    byWid.set(wid,row);
  }
  // Start at the stopped cut. A later registration can add an identity,
  // but cannot silently replace an account from that cut.
  for (const [wid,key] of Object.entries(ctx.accounts)) add(wid,undefined,key);
  for (const row of snapshot.evidence.identity ?? []) {
    if (row.issuer!==ctx.issuer || row.target_wid===ctx.wid) continue;
    add(row.target_wid,row.subject,digest([ctx.issuer,row.subject]));
    if (row.revoked_at!=null) holds.add(row.target_wid);
  }
  if (ctx.legacy_directory && existsSync(ctx.legacy_directory)) {
    const db=closedDatabase(ctx.legacy_directory);
    try {
      for (const a of db.prepare('SELECT wid,key,subject FROM enrollment').all()) add(a.wid,a.subject,a.key);
      for (const a of db.prepare('SELECT wid,id,held FROM quarantine').all()) {
        if (a.held===1) holds.add(a.wid);
        else if (a.held===0) released.add(a.id);
        else throw Error('invalid hold');
      }
    } finally { db.close(); }
  }
  return {byWid,byKey,holds,released};
}

export function intents(s, ctx, snapshot, records, at) {
  const {byWid,byKey,holds,released}=subjects(s,ctx,snapshot);
  const result = new Map();
  for (const row of s.all('SELECT issuer,subject FROM deleted_subjects')) {
    const account=byKey.get(digest([row.issuer,row.subject]));
    if (account) account.subject=row.subject;
  }
  function mark(wid, confirmed) {
    const row=byWid.get(wid);
    if (!row || (confirmed && !row.subject)) throw Error('unmapped legacy account');
    const {key,subject}=row;
    if (result.get(key)?.state==='confirmed') return;
    result.set(key,{key,subject,state:confirmed?'confirmed':'unknown',at,objects:[]});
  }
  for (const wid of holds) mark(wid,false);
  for (const r of records) {
    if (r.result==='uncommitted') continue;
    if (r.action==='deleted') mark(r.object,r.result==='confirmed');
    if (r.action==='isolate' && (holds.has(r.object) || !released.has(r.operationId))) mark(r.object,false);
  }
  for (const row of [...(snapshot.state.deleted_subjects??[]),...s.all('SELECT issuer,subject FROM deleted_subjects')]) {
    if (row.issuer!==ctx.issuer) continue;
    const key=digest([row.issuer,row.subject]);
    const account=byKey.get(key);
    if (account) {
      account.subject=row.subject;
      mark(account.wid,true);
    }
  }
  return [...result.values()];
}

export function applyDirectory(s,ctx,snapshot,records,report) {
  // A prior publication may have moved the account before it replaced
  // core.db. Restore that confirmed fact before resolving any pending holds.
  for (const subject of ctx.retired_subjects) {
    s.run('INSERT INTO deleted_subjects(issuer,subject,deleted_at) VALUES(?,?,?) ON CONFLICT(issuer,subject) DO NOTHING',
      ctx.issuer,subject,report.at);
  }
  for (const r of records) {
    increment(report.protections,r.result);
    if (r.result==='uncommitted') continue;
    if (r.action==='session' || r.action==='session_replacement') revokeSession(s,r.object,report.at);
  }
  for (const mark of intents(s,ctx,snapshot,records,report.at)) {
    if (mark.state==='confirmed') {
      s.run('INSERT OR IGNORE INTO deleted_subjects VALUES(?,?,?)',ctx.issuer,mark.subject,report.at);
    }
    if (mark.subject) {
      for (const table of ['feishu_account_bindings','feishu_group_claims']) {
        if(tableExists(s,table)) s.run('UPDATE '+table+' SET enabled=0 WHERE issuer=? AND subject=?',ctx.issuer,mark.subject);
      }
      s.run("UPDATE feishu_account_codes SET consumed_at=coalesce(consumed_at,?) WHERE issuer=? AND subject=?",report.at,ctx.issuer,mark.subject);
    }
    atomic(join(ctx.candidate,'deleted-workspaces',mark.key+'.json'),JSON.stringify(mark));
    increment(report.accounts,mark.state);
  }
  for (const {issuer,subject} of s.all('SELECT issuer,subject FROM deleted_subjects')) {
    s.run("UPDATE external_identities SET status='revoked',revoked_at=coalesce(revoked_at,?) WHERE issuer=? AND subject=?",report.at,issuer,subject);
    for (const table of ['feishu_account_bindings','feishu_group_claims']) {
      if(tableExists(s,table)) s.run('UPDATE '+table+' SET enabled=0 WHERE issuer=? AND subject=?',issuer,subject);
    }
    s.run('UPDATE feishu_account_codes SET consumed_at=coalesce(consumed_at,?) WHERE issuer=? AND subject=?',report.at,issuer,subject);
  }
}
