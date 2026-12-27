import { readFileSync } from 'node:fs';
import { audit } from './audit.mjs';
import { privateFile, openCopy } from './files.mjs';
import { binding } from './sanitize.mjs';

export function verify({ctx,snapshot,records}) {
  privateFile(ctx.report);
  const report=JSON.parse(readFileSync(ctx.report,'utf8'));
  if (report.version!==1 || report.binding!==binding(ctx) || !Number.isSafeInteger(report.at) ||
      (ctx.emergency ? !ctx.offline || snapshot : !snapshot?.public_ready)) throw Error('report scope');
  const view=openCopy(ctx,'verify');
  try {
    const result=audit(view.s,view.projection,ctx,snapshot??{state:{},inventory:{},evidence:{},unavailable:[]},records,report);
    if (JSON.stringify(result)!==JSON.stringify(report.checks)) throw Error('incomplete verification');
    return true;
  } finally {view.close();}
}
