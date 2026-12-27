// node --experimental-transform-types --test fixtures/D02/legacy-upgrade.test.mjs
// Exercise the private listener itself, with a disposable Core and no provider.
import assert from "node:assert/strict";
import { createHmac, randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { request } from "node:http";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import path from "node:path";
import test from "node:test";
import { setTimeout as delay } from "node:timers/promises";
import { ClientIdentity } from "../../../personal-os/clients.ts";
import { CoreIdentity } from "../../../personal-os/identity.ts";
import { NEX_USER_ORIGIN as issuer } from "../../../personal-os/identity-provider.ts";
import { CoreStore, hash } from "../../../personal-os/store.ts";
import { runLegacyService } from "../../../personal-os/workspaces.ts";

test("signed dictation upgrade returns session expiry and replacement status from N", async () => {
  const root = realpathSync(mkdtempSync(path.join(tmpdir(), "legacy-ws-")));
  const directory = path.join(root, "workspaces");
  const wid = randomUUID(), subject = "fixture", key = hash(JSON.stringify([issuer, subject]));
  const dir = path.join(directory, key), material = randomBytes(32), signing = randomBytes(32);
  const file = (name, data) => {
    const target = path.join(root, name);
    writeFileSync(target, data, { mode: 0o600, flag: "wx" });
    return target;
  };
  let service;
  try {
    mkdirSync(dir, { recursive: true });
    const store = new CoreStore(dir, Buffer.from(material), randomBytes(32).toString("base64url"));
    const identity = new CoreIdentity(store, new ClientIdentity(store, "public-core"));
    let sid;
    try {
      const login = identity.acceptVerified({
        subject, displayName: "Fixture", csrf: "test", expiresAt: Date.now() + 120000,
        cookie: "nexbot_" + "a".repeat(64),
      }, { name: "fixture", instanceHash: null });
      sid = login.sessionId;
      store.run("UPDATE user_sessions SET version=2 WHERE id=?", sid);
    } finally {
      await identity.close();
      store.close();
    }
    const listener = createServer().listen(0, "127.0.0.1");
    await once(listener, "listening");
    const { port } = listener.address();
    await new Promise(resolve => listener.close(resolve));
    const socket = path.join(root, "n.sock");
    const config = file("config.json", JSON.stringify({
      primaryWid: randomUUID(), primaryKey: hash("primary"), publicCoreId: "public-core",
      publicOrigin: "https://example.test", issuer, cutEpoch: 1, directory, port, socket,
      keyFile: file("sign", signing), accounts: [{ wid, key, keyFile: file("workspace", material) }],
    }));
    service = runLegacyService(config, () => () => {}, (dir, key) => ({
      dir, key, token: "", hostComputer: false, memoryRuntime: false,
    }));
    const upgrade = sessionId => new Promise((resolve, reject) => {
      const url = "/api/dictation/stream";
      const envelope = Buffer.from(JSON.stringify({
        version: 1, target: "N", wid, cutEpoch: 1, requestId: randomUUID(),
        sessionId, sessionVersion: 1, deadline: Date.now() + 10000, route: "GET " + url,
        nonce: randomBytes(32).toString("base64url") + "." + hash(url),
      }));
      const req = request({
        ...(process.platform === "win32" ? { host: "127.0.0.1", port } : { socketPath: socket }),
        path: url, agent: false, headers: {
          Host: "example.test", Authorization: "Bearer expired-fixture",
          Connection: "Upgrade", Upgrade: "websocket",
          "Sec-WebSocket-Key": randomBytes(16).toString("base64"), "Sec-WebSocket-Version": "13",
          "x-nex-route": envelope.toString("base64url"),
          "x-nex-signature": createHmac("sha256", signing).update(envelope).digest("base64url"),
        },
      }, res => { res.resume(); resolve(res.statusCode); });
      req.on("upgrade", (_, socket) => { socket.destroy(); reject(new Error("unexpected upgrade")); });
      req.on("error", reject).setTimeout(3000, () => req.destroy(new Error("upgrade stalled"))).end();
    });
    for (let tries = 0; ; tries++) {
      try {
        assert.equal(await Promise.race([service, upgrade(randomUUID())]), 401);
        break;
      } catch (error) {
        if (tries >= 100 || !["ENOENT", "ECONNREFUSED"].includes(error.code)) throw error;
        await delay(50);
      }
    }
    assert.equal(await upgrade(sid), 503);
  } finally {
    if (service) process.emit("message", "stop");
    try { await service; } finally { rmSync(root, { recursive: true, force: true }); }
  }
});
