// Separate release artifact. Never imported by the old server or UI.
import { build } from 'esbuild';
import { fileURLToPath } from 'node:url';
import { join, resolve } from 'node:path';
import { createHash } from 'node:crypto';
import { writeFileSync } from 'node:fs';

const [dir,...extra]=process.argv.slice(2);
if (!dir || extra.length) throw Error('Expected an empty output directory');
const outfile=join(resolve(dir),'return-cleaner.mjs');
const result=await build({
  entryPoints:[fileURLToPath(new URL('./entry.mjs',import.meta.url))],
  outfile,bundle:true,platform:'node',target:'node24',format:'esm',write:false,
  legalComments:'inline',define:{PI_BUNDLED_NODE:'true',RETURN_PRODUCTION:'true'},
  banner:{js:"import { createRequire as nexCreateRequire } from 'node:module'; const require=nexCreateRequire(import.meta.url);"},
  external:['pdfjs-dist/legacy/build/pdf.mjs','@larksuiteoapi/node-sdk','@google-cloud/speech'],
});
if (result.outputFiles.length!==1) throw Error('Expected a single offline bundle');
const bytes=result.outputFiles[0].contents;
writeFileSync(outfile,bytes,{flag:'wx',mode:0o600});
console.log(createHash('sha256').update(bytes).digest('hex'));
