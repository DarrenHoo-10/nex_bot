// Standalone, privately installed bundle. Never import this in the live app.
// The only input is the anonymous pipe from core-admin.
import { readFileSync } from 'node:fs';
import { verify } from './verify.mjs';
import { sanitize } from './sanitize.mjs';
import { openCopy, probe } from './files.mjs';

function run(request) {
  switch (request.action) {
    case 'sanitize': return sanitize(request);
    case 'verify': return verify(request);
    case 'decrypt-probe': {
      const copy=openCopy(request.ctx,'decrypt-probe');
      try { return probe(copy.s); } finally {copy.close();}
    }
    default: throw Error('unsupported action');
  }
}

try {
  const request=JSON.parse(readFileSync(0,'utf8'));
  if (!run(request)) throw Error('incomplete');
  process.stdout.write('true\n');
} catch {
  // SQLite and cipher exceptions may contain paths or business data.
  process.stdout.write('false\n');
  process.exitCode=1;
}
