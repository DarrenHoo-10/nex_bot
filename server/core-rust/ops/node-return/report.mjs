import { createHash } from 'node:crypto';
import { closeSync, existsSync, openSync, readSync, readFileSync, readdirSync, fsyncSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { closedDatabase, privateFile, privatePath, atomic } from './files.mjs';
import { digest } from './rows.mjs';

const required = ['deletions','revocations','forgotten','tasks','tools','outbox','dispatch','delegations',
  'wakeups','routines','jobs','foreign_keys','integrity','login','decryption','sync','privacy'];
const uuid=/^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/;
const hash=/^[a-f0-9]{64}$/;

export function fileHash(path) {
  privateFile(path);
  const fd=openSync(path,'r');
  try {
    const sum=createHash('sha256'), data=Buffer.allocUnsafe(65536);
    for (;;) {
      const n=readSync(fd,data,0,data.length,null);
      if (!n) return sum.digest('hex');
      sum.update(data.subarray(0,n));
    }
  } finally {closeSync(fd);}
}

function measure(dir) {
  const files={core:fileHash(join(dir,'core.db')),runtime:fileHash(join(dir,'runtime.db')),forget:null,intents:{}};
  const forget=join(dir,'forget-journal.json');
  if (existsSync(forget)) files.forget=fileHash(forget);
  const markers=join(dir,'deleted-workspaces');
  if (existsSync(markers)) {
    privatePath(markers,true);
    for (const name of readdirSync(markers).sort()) {
      if (!/^[a-f0-9]{64}\.json$/.test(name)) throw Error('marker name');
      files.intents[name]=fileHash(join(markers,name));
    }
  }
  return files;
}

// The controller supplies the cut's stopped inventory on both calls. Pin
// the exact pairs, not a count, without persisting account identifiers.
function attemptDigest(ctx,issues) {
  const {accounts}=ctx;
  if (!accounts || typeof accounts!=='object' || Array.isArray(accounts)) throw Error('missing accounts');
  const keys=new Set();
  const pairs=Object.keys(accounts).sort().map(wid=>{
    const key=accounts[wid];
    if (!uuid.test(wid) || wid==='00000000-0000-0000-0000-000000000000' || wid===ctx.wid || wid===ctx.edge ||
        typeof key!=='string' || !hash.test(key) || keys.has(key)) throw Error('invalid account');
    keys.add(key);
    return [wid,key];
  });
  // Rust BTreeSet<String> orders by UTF-8 bytes. JS Array.sort() orders
  // UTF-16 code units, so supplementary characters must not use that order.
  const retired=ctx.retired_subjects;
  if (!Array.isArray(retired)) throw Error('missing retired subjects');
  let previous=Buffer.alloc(0);
  for (const subject of retired) {
    if (typeof subject!=='string' || !subject.isWellFormed()) throw Error('invalid retired subject');
    const bytes=Buffer.from(subject);
    if (Buffer.compare(previous,bytes)>=0) throw Error('invalid retired subject order');
    previous=bytes;
  }
  const gaps=Object.keys(issues).sort().map(area=>{
    const item=issues[area];
    if (!['edge','workspace'].includes(area) || !item || Object.keys(item).length!==3 ||
        !['corrupt','incomplete','missing','unreadable'].includes(item.issue) ||
        !Number.isSafeInteger(item.retained) || item.retained<0 || (item.issue==='missing' && item.retained!==0) ||
        !Number.isSafeInteger(item.untrusted_from_ms) || item.untrusted_from_ms<0) throw Error('invalid log issue');
    return [area,item.issue,item.retained,item.untrusted_from_ms];
  });
  return digest([ctx.cut_id,ctx.cut_epoch,ctx.input.attempt,ctx.issuer,pairs,retired,gaps]);
}

export function validateRequest(ctx, kind, snapshot, logIssues) {
  const input=ctx.input;
  if (!input || !uuid.test(input.cut_id) || !uuid.test(input.rollback_id) || !uuid.test(input.attempt) ||
      !Number.isSafeInteger(input.cut_epoch) || input.cut_epoch<=0 || input.epoch!==input.cut_epoch+1 ||
      typeof input.offline!=='boolean' || typeof input.emergency!=='boolean' ||
      typeof input.pg_system_id!=='string' || !/^[1-9][0-9]*$/.test(input.pg_system_id) ||
      (input.offline ? input.frozen_ms!==null : !Number.isSafeInteger(input.frozen_ms)) ||
      !Array.isArray(input.protection) || input.protection.length!==2 ||
      input.protection.some(v=>v!==null && !hash.test(v)) ||
      required.length!==ctx.required_checks?.length || required.some(k=>!ctx.required_checks.includes(k))) throw Error('contract');
  for (const key of ['cut_id','cut_epoch','rollback_id','epoch','offline','emergency','pg_system_id']) {
    if (ctx[key]!==input[key]) throw Error('report scope');
  }
  if (input.offline && !input.emergency && Object.keys(logIssues).length) throw Error('offline protection logs');
  if (input.emergency) {
    if (input.supplement_sha256!==null || snapshot || ctx.export || ctx.supplement || ctx.exported_ms!=null) throw Error('emergency evidence');
  } else if (!snapshot?.public_ready || ctx.exported_ms!==snapshot.captured_ms ||
      !hash.test(input.supplement_sha256) || input.supplement_sha256!==ctx.export?.meta?.sha256 ||
      typeof snapshot.frozen!=='boolean' || (ctx.export.meta.frozen??false)!==snapshot.frozen ||
      (!input.offline && !snapshot.frozen)) throw Error('selection');
  privatePath(ctx.batch_root,true);
  privatePath(ctx.candidate,true);
  if (ctx.candidate!==join(ctx.batch_root,input.attempt) ||
      ctx.report!==join(ctx.candidate,kind==='sanitize'?'report.json':'verify.json')) throw Error('not a candidate');
  if (kind==='verify') {
    const marker=join(ctx.candidate,'.sanitizing');
    privateFile(marker);
    if (readFileSync(marker,'utf8')!==attemptDigest(ctx,logIssues)) throw Error('changed accounts, retired subjects or log issues');
  }
}

export function beginAttempt(ctx,issues) {
  const binding=attemptDigest(ctx,issues);
  const source=join(ctx.batch_root,'primary');
  privatePath(source,true);
  // Create once before any database write. An interrupted process leaves
  // this marker behind, even if the first report was never written.
  const names=readdirSync(ctx.candidate);
  if (names.some(k=>!['core.db','runtime.db','forget-journal.json'].includes(k))) throw Error('used candidate');
  const fd=openSync(join(ctx.candidate,'.sanitizing'),'wx',0o600);
  try {writeFileSync(fd,binding);fsyncSync(fd);} finally {closeSync(fd);}
  if (process.platform!=='win32') {
    const parent=openSync(ctx.candidate,'r');
    try {fsyncSync(parent);} finally {closeSync(parent);}
  }
  for (const name of ['core.db','runtime.db','forget-journal.json']) {
    const from=join(source,name), to=join(ctx.candidate,name);
    if (name==='forget-journal.json' && !existsSync(from) && !existsSync(to)) continue;
    if (fileHash(from)!==fileHash(to)) throw Error('not a fresh copy');
  }
}

function clock(db) {
  const seq=db.prepare("SELECT max(coalesce(max(seq),0),coalesce((SELECT seq FROM sqlite_sequence WHERE name='sync_events'),0)) n FROM sync_events").get().n;
  const privacy=db.prepare('SELECT privacy_epoch FROM sync_state WHERE id=1').get().privacy_epoch;
  return {seq,privacy};
}

function advance(value,delta) {
  if (!Number.isSafeInteger(value) || value<0 || !Number.isSafeInteger(value+delta)) throw Error('unsafe clock');
  return value+delta;
}

export function original(ctx,snapshot) {
  const src=join(ctx.batch_root,'primary','core.db');
  const db=closedDatabase(src);
  try {
    let {seq,privacy}=clock(db);
    const head=snapshot.evidence.sync_head?.[0];
    seq=Math.max(seq,head?.cursor_value??0);
    privacy=Math.max(privacy,head?.privacy_epoch??0);
    const reset={base:seq,privacyBase:privacy,seq:advance(seq,1_000_000_000),privacy:advance(privacy,1_000_000)};
    const tokens=new Map(db.prepare('SELECT bot_id,token_hash FROM external_bots').all().map(r=>[r.bot_id,r.token_hash]));
    const matters=db.prepare('SELECT document_id FROM matter_pages').all().map(r=>r.document_id);
    return {reset,tokens,matters};
  } finally {db.close();}
}

function groupOf(name) {
  if (name.endsWith('.foreignKeys')) return 'foreign_keys';
  if (name.endsWith('.integrity')) return 'integrity';
  if (/^(login|decryption|sync|privacy)$/.test(name)) return name;
  if (/^(deleted\.|deleted_subjects|markers|retired|removedSecret|topic|startup\.bot_lifecycle)/.test(name)) return 'deletions';
  if (/^(forgottenTasks|forgottenIndex|documentText|journal|message|projection|matter|feishuHistory|deletedInputs|startup\.(memory_|group_projection_cleanup))/.test(name)) return 'forgotten';
  if (/^(routineReports|schedule|startup\.routine_)/.test(name)) return 'routines';
  if (/^(jobReports|blockedJobs|startup\.job_)/.test(name)) return 'jobs';
  if (/^startup\.(tasks|task_runs|agent_inboxes|agent_topic_inputs|runtime_sessions|maintenance_runs|model_invocations)/.test(name)) return 'tasks';
  if (/^(receipts|startup\.(tool_calls|approvals|device_calls|cli_agent_requests))/.test(name)) return 'tools';
  if (/^(reminders|startup\.(vault_|cli_agent_supervision))/.test(name)) return 'wakeups';
  if (/^(groupRuns|dispatchResults|readMail|startup\.(bot_cli_|cli_team_|cli_agent_|group_))/.test(name)) return 'dispatch';
  if (/^startup\.(external_bot_delegations|a2a_messages)/.test(name)) return 'delegations';
  if (/^(activity|pushSession|wecomAnswers|feishuCursor|disabledDelivery|startup\.(personal_|feishu_|runtime_|pending_attachment))/.test(name)) return 'outbox';
  return 'revocations';
}

// Called after the last SQLite handle closes, once per action. The two
// reports share no computed results or intermediate JSON.
export function finish(ctx,kind,checks,reset,actual,issues={}) {
  if (!Number.isSafeInteger(actual.seq) || !Number.isSafeInteger(actual.privacy)) throw Error('invalid clock');
  const violations=Object.fromEntries(required.map(k=>[k,0]));
  for (const [name,n] of Object.entries(checks)) {
    if (!Number.isSafeInteger(n) || n<0) throw Error('invalid count');
    violations[groupOf(name)]+=n;
  }
  const ok=Object.values(violations).every(n=>n===0);
  const files=measure(ctx.candidate);
  const warning=Object.keys(issues).length ? {log_issues:issues} : {};
  atomic(ctx.report,JSON.stringify({kind,ok,input:ctx.input,files,violations,...warning,
    cursor_base:reset.base,privacy_base:reset.privacyBase,cursor:actual.seq,privacy:actual.privacy}));
  return ok;
}

export function measured(s) {
  return {seq:s.get('SELECT coalesce(max(seq),0) n FROM sync_events').n,
    privacy:s.get('SELECT privacy_epoch FROM sync_state WHERE id=1').privacy_epoch};
}
