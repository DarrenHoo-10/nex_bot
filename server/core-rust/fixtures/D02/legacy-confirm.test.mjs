// Run with node --test on a Node version supporting stripTypeScriptTypes.
// Exercise the legacy handler without opening sockets or starting any agents.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { stripTypeScriptTypes } from "node:module";
import { runInNewContext } from "node:vm";
import { DatabaseSync } from "node:sqlite";

const source = (file) => readFileSync(new URL("../../../personal-os/" + file, import.meta.url), "utf8").replace(/\r\n?/g, "\n");
const ws = source("workspaces.ts");
const id = source("identity.ts");
const block = (s, from, to) => {
  const a = s.indexOf(from), b = s.indexOf(to, a);
  assert.ok(a >= 0 && b > a);
  return s.slice(a,b);
};

test("confirmed refresh survives upstream outage without extending a replay", async () => {
  const db = new DatabaseSync(":memory:");
  try {
    db.exec(`CREATE TABLE user_sessions(id,version,token_hash,expires_at,status_checked_at,revoked_at);
      CREATE TABLE client_sessions(session_id,last_seen_at);
      CREATE TABLE legacy_refresh(sid,version,replacement,previous,expires);
      INSERT INTO user_sessions VALUES('s',2,'old',0,0,NULL);`);
    const replacement = "a".repeat(64);
    db.prepare("INSERT INTO legacy_refresh VALUES('s',2,?,'old',?)").run(replacement,Date.now()+60000);
    const store = {
      get: (sql,...args) => db.prepare(sql).get(...args),
      run: (sql,...args) => db.prepare(sql).run(...args),
      transaction(fn) { db.exec("BEGIN"); const result = fn(); db.exec("COMMIT"); return result; },
      audit() {},
    };
    const context = { performance, now: Date.now, keyPattern: /^[a-f0-9]{64}$/, requireLegacy: assert.ok,
      legacyPayload: async () => ({replacement}), legacyJson: (_,status) => status };
    const { identity, legacyCommand } = runInNewContext(stripTypeScriptTypes(`
      class Fixture {
        checked = new Map();
        ${block(id,"  rememberLegacyRefresh(","  private sessionLost(")}
        ${block(id,"  private async verify(","  private revokeLocal(")}
      }
      ${block(ws,"async function legacyCommand(","\n}\n")}}
      ({identity:new Fixture(),legacyCommand})
    `),context);
    const entry = {app:{store,identity,changed(){}}};
    const confirm = () => legacyCommand({entry,pathname:"/internal/legacy/confirm",env:{sessionId:"s",sessionVersion:2}});
    assert.equal(await confirm(),200);
    const saved = identity.checked.get("s");
    assert.equal(saved.version,3);
    assert.equal(await confirm(),200);
    assert.equal(identity.checked.get("s"),saved);
    const current = store.get("SELECT * FROM user_sessions");
    assert.equal(await identity.verify(current),current);
  } finally { db.close(); }
});

test("stale requests preserve public IdentityError details only", () => {
  const handler = block(ws,"      if (res.headersSent) res.destroy();\n      else if (error instanceof IdentityError)", "\n    });");
  class IdentityError extends Error { constructor(status, message) {super(message); this.status=status;} }
  for (const error of [new IdentityError(503,"登录凭据更新中，请稍后重试"),new IdentityError(401,"登录已失效，请重新登录"),new Error("secret")]) {
    let got;
    runInNewContext(handler,{error,IdentityError,res:{},legacyJson(_,status,body){got=[status,body.error];}});
    assert.deepEqual(got,[error.status ?? 503,error.status ? error.message : "旧区服务暂不可用"]);
  }
});

test("a live session with an older envelope is retriable", () => {
  class IdentityError extends Error { constructor(status,message){super(message);this.status=status;} }
  const verify = runInNewContext(stripTypeScriptTypes(
    block(ws,"function verifyLegacySession(","function legacyJson(") + "\nverifyLegacySession"
  ),{IdentityError});
  const app = {identity:{locallyAllowed:()=>({id:"s",version:3})}, store:{get:()=>undefined}};
  const proof = {env:{sessionId:"s",sessionVersion:2},entry:{app},pathname:"/api/clients"};
  const request = {headers:{authorization:"Bearer test"}};
  assert.throws(()=>verify(proof,request),{status:503,message:"登录凭据更新中，请稍后重试"});
  app.identity.locallyAllowed=()=>undefined;
  assert.throws(()=>verify(proof,request),{status:401,message:"登录已失效，请重新登录"});
});
