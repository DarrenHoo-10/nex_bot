// A disposable old server for the Rust differential test. Do not execute a
// checkout entry point (it could read a real user's configuration).
import { registerHooks, stripTypeScriptTypes, syncBuiltinESMExports } from 'node:module';
import { randomBytes } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { pathToFileURL } from 'node:url';
import { basename, dirname, resolve } from 'node:path';
import { mkdirSync, writeFileSync, existsSync } from 'node:fs';
import { Socket } from 'node:net';

const [worktree, dependencies, revision] = process.argv.slice(2);
if (!/^[0-9a-f]{40}$/.test(revision)) throw Error('missing legacy revision');
const sourceRoot = pathToFileURL(resolve('fixture-source')).href + '/';
const manifest = pathToFileURL(resolve(dependencies, 'package.json')).href;
const source = (file) => execFileSync('git', ['show', revision + ':' + file], {
  cwd: worktree, encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'], maxBuffer: 8 << 20,
});
if (!/^(nex-compose|compose-legacy)-/.test(basename(process.cwd())) ||
    existsSync('synthetic-data') || existsSync('fixture-source')) throw Error('expected a fresh fixture directory');
// CoreStore and the bundled skills read assets with fs, outside the module loader.
const assets = execFileSync('git', ['ls-tree', '--full-tree', '-r', '--name-only', revision, '--', 'server/personal-os'], {
  cwd: worktree, encoding: 'utf8',
});
for (const file of assets.split(/\r?\n/)) {
  if (!/^server\/personal-os\/(?:[-\w]+\.sql|skills\/[-\w]+\/SKILL\.md)$/.test(file)) continue;
  const target = resolve('fixture-source', file);
  mkdirSync(dirname(target), {recursive:true});
  writeFileSync(target, source(file), {flag:'wx'});
}
registerHooks({
  resolve(name, context, next) {
    if (name.startsWith(sourceRoot)) return { url: name, shortCircuit: true };
    if (!context.parentURL?.startsWith(sourceRoot)) return next(name, context);
    if (!name.startsWith('.')) return next(name, { ...context, parentURL: manifest });
    const url = new URL(name, context.parentURL).href;
    if (!url.startsWith(sourceRoot)) throw Error('unexpected fixture import');
    return { url, shortCircuit: true };
  },
  load(url, context, next) {
    if (!url.startsWith(sourceRoot)) return next(url, context);
    const file = decodeURIComponent(url.slice(sourceRoot.length));
    const formats = 'apps/apple/Packages/NexClientKit/Sources/NexClientKit/Resources/file-formats.json';
    if ((!/^(server|shared|src)\/[-a-zA-Z0-9_./]+$/.test(file) && file !== formats) || file.split('/').includes('..')) {
      throw Error('invalid fixture path: ' + file);
    }
    if (file.endsWith('.json')) return {format:'json', shortCircuit:true, source:source(file)};
    const text = source(file);
    return { format: 'module', shortCircuit: true, source: file.endsWith('.ts')
      ? stripTypeScriptTypes(text, {mode: 'transform', sourceUrl: url}) : text };
  },
});

// The fixture only serves inbound localhost requests. It never needs a
// provider, a release mirror or any other outgoing network connection.
Socket.prototype.connect = function () { throw Error('fixture outbound disabled'); };
globalThis.fetch = async () => { throw Error('fixture outbound disabled'); };
syncBuiltinESMExports();
const { createPersonalApp } = await import(sourceRoot + 'server/personal-os/index.ts');
const app = await createPersonalApp({
  dir: resolve('synthetic-data'), key: randomBytes(32), token: 'synthetic-desktop-token',
  host: '127.0.0.1', port: 0, identity: false, memoryRuntime: false,
  hostDevice: false, hostComputer: false, dictationProvider: null,
});
if (process.argv[5] === 'routes') {
  app.store.run("INSERT OR IGNORE INTO client_sessions(session_id,name,last_seen_at) VALUES(?, 'Fixture', 1)", app.store.session);
  // A provider with no credential. Only local settings can be changed.
  app.store.run("INSERT INTO model_connections(id,workspace_id,owner_user_id,display_name,provider_id,endpoint,default_model,status,enabled,created_at) VALUES('compose',?,?,'Compose','openai','https://example.invalid/v1','demo','disabled',0,1)", app.store.workspace, app.store.owner);
  const botId = app.store.createBot("Team fixture", "");
  app.store.run("INSERT INTO native_groups(id,name,rules,version,archived,read_seq,updated_at) VALUES('room','Room','{}',1,0,0,1)");
  app.store.run("INSERT INTO group_members(group_id,bot_id,position,manager) VALUES('room',?,1,0)",botId);
  app.store.run("INSERT INTO personal_connectors(id,workspace_id,owner_user_id,name,kind,transport,url,created_at) VALUES('local-mcp',?,?,'Fixture','mcp','http','https://example.invalid/mcp',1)",app.store.workspace,app.store.owner);
  app.store.run("INSERT INTO agent_routines(id,bot_id,name,prompt,schedule_kind,local_time,time_zone,enabled,next_due_at,version,created_at,task_kind) VALUES('r',?,'Fixture','x','daily','10:00','Asia/Shanghai',0,NULL,1,1,'report')",botId);
  app.store.run("INSERT INTO routine_occurrences(id,routine_id,routine_version,scheduled_at,status,created_at,name,prompt,task_kind,trigger_source,attempt,max_attempts) VALUES('o','r',1,1792137600000,'skipped',1,'Fixture','x','report','schedule',0,5)");
  app.store.run("INSERT INTO personal_connectors(id,workspace_id,owner_user_id,name,kind,transport,url,created_at) VALUES('local-wecom',?,?,'Local','wecom','http','https://example.invalid',1)",app.store.workspace,app.store.owner);
  app.store.run("INSERT INTO personal_wecom_apps(connector_id,wecom_bot_id,bot_secret,name,bot_id,connection,created_at) VALUES('local-wecom','offline','unused','Local',?,'idle',1)",botId);
  for (const [id, state] of [["approve", "needs_user"], ["cancel", "running"]]) {
    app.store.run("INSERT INTO bot_cli_dispatches(id,bot_id,session_key,title,status,sent_at,created_at,updated_at) VALUES(?,?,?,'Offline',?,1,1,1)", id, botId, "dev:pi:" + id, state);
  }
  const { code } = app.externalBots.startPairing({ platform: 'dot' }, app.origin);
  const { token } = app.externalBots.pair({ code }, app.origin);
  writeFileSync('external.fixture', token, { mode: 0o600, flag: 'wx' });
}
app.todos.setDailyPanel('enable');
const pref = app.store.get("SELECT value_json,version,updated_at FROM user_preferences WHERE key='todo.dailyPanel'");
if (!pref || app.todos.list().length !== 0) throw Error('unexpected SQLite fixture');
process.stdout.write('READY ' + JSON.stringify({origin:app.origin, pref}) + '\n');
process.stdin.resume();
process.stdin.once('end', async () => {
  await app.close();
  process.exit(0);
});
