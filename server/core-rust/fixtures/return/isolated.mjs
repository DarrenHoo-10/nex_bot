// Included by the Windows-only integration fixture, never by the cleaner.
// Supply the source checkout location without installing or bundling Node.
import { registerHooks, stripTypeScriptTypes } from 'node:module';
import { pathToFileURL, fileURLToPath } from 'node:url';
import { join } from 'node:path';
import { copyFileSync, mkdirSync, readFileSync, existsSync } from 'node:fs';
import { randomBytes } from 'node:crypto';
import { Socket } from 'node:net';
import assert from 'node:assert/strict';
const {source,packages}=__ISOLATED_PATHS__;
const root=fileURLToPath(new URL('.',import.meta.url));
assert.equal(readFileSync(join(root,'.synthetic'),'utf8'),'isolated');
process.env.HOME=process.env.USERPROFILE=process.env.TMP=process.env.TEMP=root;
const connect=Socket.prototype.connect;
Socket.prototype.connect=function(...args) {
  const opts=Array.isArray(args[0]) ? args[0][0] : args[0];
  if (!['127.0.0.1','::1'].includes(opts?.host)) throw Error('not loopback');
  return connect.apply(this,args);
};
registerHooks({
  resolve(specifier,ctx,next){
    try {return next(specifier,ctx);}
    catch(e) {
      if (e.code!=='ERR_MODULE_NOT_FOUND' || specifier.startsWith('.') || specifier.includes(':')) throw e;
      return next(specifier,{...ctx,parentURL:pathToFileURL(join(packages,'package.json')).href});
    }
  },
  load(url,ctx,next){
    if (url.startsWith('file:') && url.endsWith('.ts')) {
      return {format:'module',shortCircuit:true,source:stripTypeScriptTypes(readFileSync(new URL(url),'utf8'),{mode:'transform'})};
    }
    return next(url,ctx);
  },
});
const load=file=>import(pathToFileURL(join(source,file)).href);
const action=process.argv[2];
if (!action) {
  // Simulate a lost process after an actual committed SQLite transaction.
  if (existsSync(join(root,'.interrupt'))) {
    const write=process.stderr.write.bind(process.stderr);
    process.stderr.write=(chunk,...args)=>{
      if (chunk==='privacy\n') process.exit(91);
      return write(chunk,...args);
    };
  }
  await load('core-rust/ops/node-return/entry.mjs');
} else if (action==='seed') {
  const {fixture,seedQueues}=await load('core-rust/fixtures/return/seed.mjs');
  fixture(({ctx,s,close})=>{
    seedQueues(s);
    close();
    for (const name of ['core.db','runtime.db']) copyFileSync(join(ctx.candidate,name),join(root,name));
    copyFileSync(ctx.legacy_directory,join(root,'legacy-directory.db'));
    copyFileSync(ctx.vault,join(root,'vault-key.bin'));
  });
} else if (action==='start') {
  const dir=join(root,'old-node-'+randomBytes(8).toString('hex'));
  mkdirSync(dir);
  const candidate=join(root,process.argv[3]);
  for(const file of ['core.db','runtime.db','forget-journal.json']) {
    if (existsSync(join(candidate,file))) copyFileSync(join(candidate,file),join(dir,file));
  }
  const {createPersonalApp}=await load('personal-os/index.ts');
  const app=await createPersonalApp({dir,key:readFileSync(join(root,'vault-key.bin')),token:randomBytes(32).toString('hex'),
    identity:false,host:'127.0.0.1',port:0,hostComputer:false,hostDevice:false});
  try {
    const addr=app.server.address();
    assert.equal(addr.address,'127.0.0.1');
    const response=await fetch('http://127.0.0.1:'+addr.port+'/health');
    assert.equal(response.status,200);
    await response.arrayBuffer();
    const s=app.store;
    assert.equal(s.get("SELECT status FROM tasks WHERE id='r'").status,'cancelled');
    assert.equal(s.get("SELECT count(*) n FROM agent_messages WHERE source_key='routine-report:r'").n,0);
    assert.equal(s.get("SELECT count(*) n FROM tasks WHERE ended_at IS NULL").n,0);
    assert.equal(s.get("SELECT count(*) n FROM apns_devices WHERE activity_token IS NOT NULL").n,0);
  } finally {await app.close();}
} else throw Error('invalid fixture action');
