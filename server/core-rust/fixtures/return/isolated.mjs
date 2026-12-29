// Included by the Windows-only integration fixture, never by the cleaner.
// Supply the source checkout location without installing or bundling Node.
import { registerHooks, stripTypeScriptTypes } from 'node:module';
import { pathToFileURL, fileURLToPath } from 'node:url';
import { join } from 'node:path';
import { copyFileSync, mkdirSync, readFileSync, existsSync } from 'node:fs';
import { randomBytes } from 'node:crypto';
import { Socket } from 'node:net';
import { DatabaseSync } from 'node:sqlite';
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
  const {fixture}=await load('core-rust/fixtures/return/seed.mjs');
  const {jobs,group,binding,projection,message,permissions}=await load('core-rust/fixtures/return/review-seed.mjs');
  const {hash}=await load('personal-os/store.ts');
  // This checkout stops at 141. Run the exact Node upgrades from
  // 7027ac4e9 and ad84e7587 on the synthetic source before backup.
  const upgrades=[
    [142,`
        UPDATE cli_team_settings SET settings_json=json_set(settings_json,'$.maxWorkers',20)
        WHERE json_valid(settings_json) AND json_extract(settings_json,'$.maxWorkers')=10;
        UPDATE cli_team_runs SET limits_json=json_set(limits_json,'$.maxWorkers',20)
        WHERE status IN ('active','paused') AND json_valid(limits_json) AND json_extract(limits_json,'$.maxWorkers')=10;`],
    [143,`
        CREATE INDEX IF NOT EXISTS cli_team_mail_run_time ON cli_team_mail(run_id, created_at);
        UPDATE cli_team_runs SET limits_json=json_set(limits_json,'$.mailPerHour',1000),
          limit_hit=CASE WHEN limit_hit='已达到每小时协作消息上限（60 条）' THEN NULL ELSE limit_hit END
        WHERE status IN ('active','paused') AND json_valid(limits_json)
          AND json_extract(limits_json,'$.mailPerHour')=60;`],
  ];
  fixture(({ctx,s,runtime,close})=>{
    for(const [version,sql] of upgrades) {
      if(s.get('SELECT 1 FROM schema_migrations WHERE version=?',version)) continue;
      assert.equal(s.get('SELECT max(version) v FROM schema_migrations').v,version-1);
      s.transaction(()=>{
        s.db.exec(sql);
        s.insert('schema_migrations',{version,checksum:hash(sql),applied_at:Date.now()});
      });
    }
    assert.ok(s.get("SELECT 1 FROM sqlite_schema WHERE type='index' AND name='cli_team_mail_run_time'"));
    jobs(s);group(s);binding(s,ctx.issuer);projection(s,runtime);message(s);permissions(s);
    // All seven restores share one frozen clock. Keep this alarm overdue
    // at the cut but its next interval beyond the multi-process rehearsal.
    s.run("UPDATE agent_routines SET interval_ms=3600000 WHERE id='alarm'");
    // Keep the uncertain forget independent of the WeCom report. The
    // forgotten task must be hidden; the other one needs its no-retry receipt.
    // Rounds in a job conversation share its full context. Give the
    // unrelated task its own conversation, just as a separate chat would.
    s.run("INSERT INTO conversations(id,workspace_id,owner_user_id,bot_id,title,status,created_at) VALUES('separate','personal','local-owner','b','separate','open',1)");
    s.run("UPDATE tasks SET conversation_id='separate' WHERE id='late'");
    s.run("UPDATE agent_messages SET task_id='late',conversation_id='separate' WHERE id='m'");
    s.run("INSERT INTO conversations(id,workspace_id,owner_user_id,bot_id,title,status,created_at) VALUES('topic','personal','local-owner','b','topic','open',1)");
    s.run("INSERT INTO agent_messages VALUES('tm','b','personal','local-owner',9,'user','message',NULL,NULL,'topic private','tm',1,'topic',NULL)");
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
  const db=new DatabaseSync(join(dir,'core.db'));
  const fixtureOrigin=db.prepare('SELECT base_url FROM identity_provider WHERE connected=1').get().base_url;
  assert.equal(fixtureOrigin,'http://127.0.0.1:48991');
  db.exec('CREATE TABLE return_effects(name TEXT)');
  for (const table of ['tasks','device_calls','cli_agent_ops','cli_team_dispatches','group_deliveries','agent_messages',
    'personal_wecom_outbound','personal_feishu_outbound','feishu_delivery_parts']) {
    db.exec(`CREATE TRIGGER start_${table} AFTER INSERT ON ${table} BEGIN INSERT INTO return_effects VALUES('${table}');END`);
  }
  db.close();
  let external=0;
  const original=globalThis.fetch;
  // Only the upstream identity provider is simulated. The real Core
  // transaction and session code must complete a password login.
  globalThis.fetch=async (url,init)=>{
    const u=new URL(url);
    if (u.origin===fixtureOrigin && ['/v1/nexbot/login','/v1/nexbot/session'].includes(u.pathname)) {
      const headers=u.pathname.endsWith('/login')?{'set-cookie':'nexbot_session=nexbot_'+randomBytes(32).toString('hex')+'; Max-Age=3600; HttpOnly'}:{};
      return Response.json({user:{userId:'boss',displayName:'Owner'},csrfToken:'fixture'}, {headers});
    }
    if(u.hostname==='127.0.0.1' && u.pathname==='/health') return original(url,init);
    external++;throw Error('unexpected output');
  };
  const outbound=async()=>{external++;throw Error('unexpected outbound');};
  const wecom={transport:async (_bot,_secret,handlers)=>({
    connect(){handlers.status('connected');},close(){},push:outbound,reply:outbound,update:outbound,download:outbound,
  })};
  const app=await createPersonalApp({dir,key:readFileSync(join(root,'vault-key.bin')),token:randomBytes(32).toString('hex'),wecom,
    identity:{fixtureOrigin},host:'127.0.0.1',port:0,hostComputer:false,hostDevice:false});
  try {
    const addr=app.server.address();
    assert.equal(addr.address,'127.0.0.1');
    const response=await fetch('http://127.0.0.1:'+addr.port+'/health');
    assert.equal(response.status,200);
    await response.arrayBuffer();
    const s=app.store;
    const challenge=app.identity.start({account:'owner@example.invalid',name:'isolated'});
    const login=await app.identity.respond({...challenge,password:randomBytes(24).toString('hex')});
    assert.equal(app.identity.locallyAllowed(login.token)?.id,login.sessionId);
    await new Promise(resolve=>setTimeout(resolve,5200));
    assert.deepEqual(s.all('SELECT * FROM return_effects'),[]);
    assert.equal(external,0);
    assert.ok(!s.get("SELECT 1 FROM agent_approval_rules UNION SELECT 1 FROM auto_approval_settings WHERE enabled=1"));
    assert.equal(s.get('SELECT stopped FROM cli_agent_abandoned_starts').stopped,1);
    assert.ok(!s.get("SELECT 1 FROM memory_forgotten_tasks WHERE task_id='j'"));
    assert.equal(s.get("SELECT state FROM personal_wecom_outbound WHERE answer_id='report'")?.state,'unknown');
    if (s.get("SELECT deleted_at FROM group_messages WHERE id='g'")?.deleted_at)
      assert.equal(s.get('SELECT through_seq FROM group_conversations')?.through_seq,0);
    if (s.get("SELECT deleted_at FROM agent_messages WHERE id='m'")?.deleted_at) {
      assert.ok(s.get("SELECT 1 FROM memory_forgotten_tasks WHERE task_id='late'"));
      assert.ok(!s.get("SELECT 1 FROM visible_agent_messages WHERE id='m'"));
    }
    assert.equal(s.get("SELECT status FROM tasks WHERE id='r'").status,'cancelled');
    assert.equal(s.get("SELECT count(*) n FROM agent_messages WHERE source_key='routine-report:r'").n,0);
    assert.equal(s.get("SELECT count(*) n FROM tasks WHERE ended_at IS NULL").n,0);
    assert.equal(s.get("SELECT count(*) n FROM apns_devices WHERE activity_token IS NOT NULL").n,0);
  } finally {await app.close();}
} else throw Error('invalid fixture action');
