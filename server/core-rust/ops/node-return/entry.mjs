// Standalone, privately installed bundle. Never import this in the live app.
// The only input is the anonymous pipe from core-admin.
import { readFileSync } from 'node:fs';
import { verify } from './verify.mjs';
import { sanitize } from './sanitize.mjs';
import { openCopy, probe } from './files.mjs';
import { SchemaError } from './schema.mjs';
import { atomic } from './files.mjs';
import { join } from 'node:path';

const progress=stage=>process.stderr.write(stage+'\n');
function run(request) {
  switch (request.action) {
    case 'sanitize': return sanitize(request,progress);
    case 'verify': return verify(request,progress);
    case 'decrypt-probe': {
      const copy=openCopy(request.ctx,'decrypt-probe');
      try { return probe(copy.s); } finally {copy.close();}
    }
    default: throw Error('unsupported action');
  }
}

let request;
try {
  request=JSON.parse(readFileSync(0,'utf8'));
  process.stderr.write('open\n');
  const ok=run(request);
  if (!ok) process.stderr.write('blocked\n');
  process.stdout.write(ok?'true\n':'false\n');
} catch (error) {
  if (error instanceof SchemaError) {
    try {atomic(join(request.ctx.candidate,'invalid-state.json'),JSON.stringify(error.issue));} catch {}
    process.stderr.write('invalid_state\n');
  }
  // SQLite and cipher exceptions may contain paths or business data.
  process.stderr.write('error\n');
  process.stdout.write('false\n');
  process.exitCode=1;
}
