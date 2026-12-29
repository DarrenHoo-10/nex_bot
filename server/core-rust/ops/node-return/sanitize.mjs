import { existsSync } from 'node:fs';
import { join } from 'node:path';
import { beginAttempt, validateRequest, original, measured, finish } from './report.mjs';
import { postconditions } from './self-check.mjs';
import { validateSchema } from './schema.mjs';
import { openCopy, atomic } from './files.mjs';

import { applyDirectory, protections } from './directory.mjs';
import { restore, emergency } from './state.mjs';
import { settle } from './settle.mjs';
import { channels } from './channels.mjs';
import { retain } from './isolate.mjs';
import { privacyCleanup } from './privacy.mjs';

function reset(s,report) {
  s.transaction(()=>{
    s.run('UPDATE sync_state SET privacy_epoch=? WHERE id=1',report.reset.privacy);
    s.run('DELETE FROM sync_events');
    s.run("INSERT INTO sync_events(seq,kind,created_at) VALUES(?,'state',?)",report.reset.seq,report.at);
    s.run("UPDATE sqlite_sequence SET seq=? WHERE name='sync_events'",report.reset.seq);
  });
}

export function sanitize({ctx,snapshot,records,log_issues={},test_only=false},progress=()=>{}) {
  validateRequest(ctx,'sanitize',snapshot,log_issues);
  validateSchema(snapshot,test_only);
  const missingLogs=Object.keys(log_issues).length;
  beginAttempt(ctx,log_issues);
  snapshot??={state:{},inventory:{},evidence:{},unavailable:['emergency']};
  const source=original(ctx,snapshot);
  const report={version:2,at:Date.now(),reset:source.reset,accounts:{},skipped:{},removed:{},protections:{},
    missingLogs,logIssues:log_issues,unavailable:snapshot.unavailable,
    inputs:Object.fromEntries(['state','inventory','evidence'].map(k=>[k,
      Object.fromEntries(Object.entries(snapshot[k]).map(([name,rows])=>[name,rows.length]))])),
    warnings:['internal_summary_retry','matter_extraction','memory_vectors','book_composition',
      'organizer_wakeup','memory_health_notice','display_cache']};
  if (missingLogs) {
    report.logFallback=ctx.emergency?'emergency':'frozen_export';
    report.warnings.push('protection_log_unavailable');
  }
  if (!ctx.legacy_directory || !existsSync(ctx.legacy_directory)) report.warnings.push('legacy_directory_unavailable');
  if (ctx.offline) {
    report.reviewWindow={from:snapshot.captured_ms??null,to:report.at};
    report.warnings.push('review_unbindings','possible_duplicate_reports_or_reminders');
  }
  if (ctx.emergency) report.warnings.push('login_again_and_reconnect');
  if (!snapshot.primary_ready) report.warnings.push('primary_not_covered');
  let actual;
  const {s,projection,close}=openCopy(ctx,'sanitize');
  try {
    progress('restore');
    const events=protections(ctx,snapshot,records);
    const held=retain(s,ctx,events);
    s.transaction(()=>{
      if (ctx.emergency) emergency(s,report.at);
      else restore(s,snapshot,report.at,report);
      applyDirectory(s,ctx,snapshot,events,report);
      settle(s,report.at,snapshot.evidence);
    });
    // MemoryPrivacy owns its own SQLite transactions. The private candidate
    // is disposable until the controller publishes the entire staging tree.
    progress('privacy');
    privacyCleanup(s,projection,snapshot,events,report,held);
    s.transaction(()=>{
      channels(s,report.at);
      // A redaction may itself have cancelled a routine instance.
      settle(s,report.at,snapshot.evidence);
    });
    progress('reset');
    reset(s,report);
    progress('checks');
    report.checks=postconditions(s,projection,ctx,snapshot,events,report);
    actual=measured(s);
  } finally {close();}
  atomic(join(ctx.candidate,'details.json'),JSON.stringify(report));
  progress('hash');
  return finish(ctx,'sanitize',report.checks,source.reset,actual,log_issues);
}
