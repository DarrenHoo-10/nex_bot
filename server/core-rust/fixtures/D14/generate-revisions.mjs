// Node 24 --experimental-transform-types. When the worktree has no node_modules,
// set NEX_FIXTURE_MODULES to the package.json of an installed checkout.
import { registerHooks } from 'node:module';
import { pathToFileURL } from 'node:url';
import { mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import assert from 'node:assert/strict';

if (process.env.NEX_FIXTURE_MODULES) {
  const parentURL = pathToFileURL(process.env.NEX_FIXTURE_MODULES).href;
  registerHooks({ resolve(specifier, context, next) {
    try { return next(specifier,context); }
    catch (error) {
      if (error.code !== 'ERR_MODULE_NOT_FOUND' || !/^[a-z@]/i.test(specifier)) throw error;
      return next(specifier,{ ...context,parentURL });
    }
  }});
}
const { filePreview } = await import('../../../personal-os/file-preview.ts');
const { hash } = await import('../../../personal-os/store.ts');
const { CLI_FILE_VIEW_BYTES: limit } = await import('../../../../shared/cli-files.ts');
const fixtures = [];
const parent = new URL('../../../../docs/local/notes/',import.meta.url);
mkdirSync(parent,{recursive:true});
const dir = mkdtempSync(new URL('preview-',parent));
function sample(name, head, repeat = 0, tail = '') {
  const data = Buffer.concat([Buffer.from(head),Buffer.alloc(repeat,0x61),Buffer.from(tail)]);
  const path = join(dir,name);
  writeFileSync(path, data);
  const view = filePreview({ all: () => [] }, dir, './' + name, 'bot', false);
  assert.equal(view.exists, true);
  const { fileKind, content, formatted, truncated } = view;
  // Replace only the machine-dependent temporary folder for the committed hash.
  const revisions = origin => ({
    revision: hash(JSON.stringify([origin,content,formatted])),
    prefixRevision: content.length > 24000 ? hash(JSON.stringify([origin,content.slice(0,24000),undefined])) : undefined,
  });
  const raw = revisions(realpathSync(path));
  assert.equal(raw.revision,view.revision);
  assert.equal(raw.prefixRevision,view.prefixRevision);
  const origin = 'C:\\samples\\' + name;
  fixtures.push({ name, origin, head:Buffer.from(head).toString('base64'), repeat, tail:Buffer.from(tail).toString('base64'),
    fileKind, truncated, units:content.length, contentHash:hash(content), formatted, ...revisions(origin) });
}
try {
  sample('odd.ps1',[255,254,65,0,66]);
  sample('odd.csv',[254,255,0,65,0]);
  sample('pair.reg',[255,254,65,0,0,216,0]);
  sample('partial.ps1',[255,254],limit-4,[61,216,0,222]);
  sample('partial.csv',[254,255],limit-4,[216,61,222,0]);
  sample('partial.txt',[97,255,98],limit-5,'🦀');
  sample('boundary.md','',23999,'🦀 and more');
  sample('bom.rs',[239,187,191,97,192,175,98]);
  for (const ext of ['.png','.zip','.pdf','.mp4','.svg']) sample(ext,'dotfile');
  sample('path.txt','shared\\path\n😀');
  ['{"b":1,"a":2}', '{"a":1.0}', '{"a":9007199254740993}', '{"10":1,"2":2}',
    '{"b":[1e+21,0.000001,1e-7,{},[]],"a":{"3":3,"a":true}}',
    '{"1":"[{}],: \\"hello\\"","a":"\\\\ \\t"}',
    '{"x":1,"x":2}', '{"zero":-0,"other":1.25}'].forEach((s,i)=>sample(i+'.json',s));
  writeFileSync(new URL('revisions.json',import.meta.url),JSON.stringify(fixtures,null,2)+'\n');
  console.log(fixtures.length,'verified against filePreview');
} finally {
  rmSync(dir,{recursive:true});
}
