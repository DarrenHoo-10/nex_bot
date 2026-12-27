import { existsSync } from 'node:fs';
import { randomUUID } from 'node:crypto';
import { audit } from './audit.mjs';
import { openCopy, atomic } from './files.mjs';
import { digest } from './rows.mjs';
import { applyDirectory, protections } from './directory.mjs';
import { restore, emergency } from './state.mjs';
import { settle } from './settle.mjs';
import { channels } from './channels.mjs';
import { privacyCleanup } from './privacy.mjs';

export function binding(ctx) {
  return digest([ctx.cut_id,ctx.cut_epoch,ctx.edge,ctx.wid,ctx.rollback_id,ctx.epoch,ctx.offline,
    ctx.emergency,ctx.export?.meta.sha256,ctx.release,ctx.snapshot,ctx.pg_system_id]);
}

function clock(s) {
  const sequence=s.get("SELECT seq FROM sqlite_sequence WHERE name='sync_events'")?.seq ?? 0;
  return {seq:Math.max(sequence,s.get('SELECT coalesce(max(seq),0) n FROM sync_events').n),
    privacy:s.get('SELECT privacy_epoch FROM sync_state WHERE id=1').privacy_epoch};
}
function advance(base, delta) {
  if (!Number.isSafeInteger(base) || base<0 || !Number.isSafeInteger(base+delta)) throw Error('unsafe clock');
  return base+delta;
}
function reset(s, initial, head, records, report) {
  // Trigger writes during sanitization were never served to clients. Only
  // the original snapshot and observed remote watermarks set the base.
  let seq=Math.max(initial.seq,head?.cursor_value??0);
  let privacy=Math.max(initial.privacy,head?.privacy_epoch??0);
  for (const r of records) {
    seq=Math.max(seq,r.cursorValue??0);
    privacy=Math.max(privacy,r.privacyEpoch??0);
  }
  report.reset={base:seq,privacyBase:privacy,seq:advance(seq,1_000_000_000),
    privacy:advance(privacy,1_000_000),boot:randomUUID()};
  s.transaction(()=>{
    s.run('UPDATE sync_state SET privacy_epoch=? WHERE id=1',report.reset.privacy);
    s.run('DELETE FROM sync_events');
    s.run("INSERT INTO sync_events(seq,kind,created_at) VALUES(?,'state',?)",report.reset.seq,report.at);
    s.run("UPDATE sqlite_sequence SET seq=? WHERE name='sync_events'",report.reset.seq);
  });
}

export function sanitize({ctx,snapshot,records,missing_logs=0}) {
  if (existsSync(ctx.report) || (ctx.emergency ? !ctx.offline || snapshot : !snapshot?.public_ready)) throw Error('selection');
  snapshot??={state:{},inventory:{},evidence:{},unavailable:['emergency']};
  const report={version:1,binding:binding(ctx),at:Date.now(),accounts:{},skipped:{},removed:{},protections:{},
    missingLogs:missing_logs,unavailable:snapshot.unavailable,
    inputs:Object.fromEntries(['state','inventory','evidence'].map(k=>[k,
      Object.fromEntries(Object.entries(snapshot[k]).map(([name,rows])=>[name,rows.length]))])),
    warnings:['internal_summary_retry','matter_extraction','memory_vectors','book_composition',
      'organizer_wakeup','memory_health_notice','display_cache']};
  if (!ctx.legacy_directory || !existsSync(ctx.legacy_directory)) report.warnings.push('legacy_directory_unavailable');
  if (ctx.offline) {
    report.reviewWindow={from:snapshot.captured_ms??null,to:report.at};
    report.warnings.push('review_unbindings','possible_duplicate_reports_or_reminders');
  }
  if (ctx.emergency) report.warnings.push('login_again_and_reconnect');
  if (!snapshot.primary_ready) report.warnings.push('primary_not_covered');
  const {s,projection,close}=openCopy(ctx,'sanitize');
  try {
    const initial=clock(s);
    const events=protections(ctx,snapshot,records);
    s.transaction(()=>{
      if (ctx.emergency) emergency(s,report.at);
      else restore(s,snapshot,report.at,report);
      applyDirectory(s,ctx,snapshot,events,report);
      settle(s,report.at,snapshot.evidence);
    });
    // MemoryPrivacy owns its own SQLite transactions. The private candidate
    // is disposable until the controller publishes the entire staging tree.
    privacyCleanup(s,projection,snapshot,events,report);
    s.transaction(()=>{
      channels(s,report.at);
      // A redaction may itself have cancelled a routine instance.
      settle(s,report.at,snapshot.evidence);
    });
    report.disabledTokens=s.all("SELECT bot_id,token_hash FROM external_bots WHERE wake_status='disabled'").map(r=>digest([r.bot_id,r.token_hash]));
    reset(s,initial,snapshot.evidence.sync_head?.[0],events,report);
    report.checks=audit(s,projection,ctx,snapshot,records,report);
  } finally {close();}
  atomic(ctx.report,JSON.stringify(report));
  return true;
}
