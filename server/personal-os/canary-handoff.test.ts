import { createHash, createHmac } from "node:crypto";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { createCanaryHandoffClient, loadCanaryHandoffConfig } from "./canary-handoff.ts";

describe("canary-handoff", () => {
  const dirs: string[] = [];
  const servers: http.Server[] = [];

  afterEach(async () => {
    for (const srv of servers.splice(0)) {
      await new Promise<void>((resolve) => srv.close(() => resolve()));
    }
    for (const dir of dirs.splice(0)) {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  function makeDir() {
    const dir = mkdtempSync(path.join(os.tmpdir(), "canary-handoff-"));
    dirs.push(dir);
    return dir;
  }

  it("rejects non-loopback handoff URLs and returns undefined when unset", () => {
    expect(loadCanaryHandoffConfig({})).toBeUndefined();
    expect(() => loadCanaryHandoffConfig({
      NEX_RUST_CANARY_HANDOFF_URL: "https://example.com/handoff",
      NEX_RUST_CANARY_HANDOFF_KEY_FILE: "/tmp/key",
    })).toThrow(/loopback/);
  });

  it("signs loopback handoff requests and returns Rust login on handled=true", async () => {
    const dir = makeDir();
    const keyHex = "a".repeat(64);
    const keyFile = path.join(dir, "handoff.key");
    const routesFile = path.join(dir, "signup-routes.json");
    const invitedEmail = "isoldemerrick376@gmail.com";
    const invitedSha = createHash("sha256").update(invitedEmail).digest("hex");
    writeFileSync(keyFile, keyHex + "\n");
    writeFileSync(routesFile, JSON.stringify({ version: 1, routes: [{ slot: "0002", emailSha256: invitedSha }] }));

    const expectedToken = "nxc2_0002_" + "x".repeat(43);
    const received: { sig?: string; ts?: string; body?: string } = {};
    const srv = http.createServer((req, res) => {
      const chunks: Buffer[] = [];
      req.on("data", (c: Buffer) => chunks.push(c));
      req.on("end", () => {
        const raw = Buffer.concat(chunks).toString("utf8");
        received.ts = String(req.headers["x-canary-handoff-ts"] ?? "");
        received.sig = String(req.headers["x-canary-handoff-sig"] ?? "");
        received.body = raw;
        const expectedSig = createHmac("sha256", Buffer.from(keyHex, "hex")).update(`${received.ts}\n${raw}`).digest("hex");
        expect(received.sig).toBe(expectedSig);
        res.writeHead(200, { "Content-Type": "application/json" });
        res.end(JSON.stringify({
          handled: true,
          login: {
            token: expectedToken,
            sessionId: "11111111-1111-4111-8111-111111111111",
            expiresAt: Date.now() + 60_000,
            coreId: "core-1",
            protocol: "native-v1",
            version: 1,
            needsNickname: true,
          },
        }));
      });
    });
    servers.push(srv);
    await new Promise<void>((resolve) => srv.listen(0, "127.0.0.1", () => resolve()));
    const addr = srv.address();
    if (!addr || typeof addr === "string") throw new Error("no addr");

    const client = createCanaryHandoffClient(
      loadCanaryHandoffConfig({
        NEX_RUST_CANARY_HANDOFF_URL: `http://127.0.0.1:${addr.port}/internal/canary/handoff`,
        NEX_RUST_CANARY_HANDOFF_KEY_FILE: keyFile,
        NEX_RUST_CANARY_HANDOFF_ROUTES_FILE: routesFile,
      }),
      "core-1",
    )!;

    const result = await client({
      issuer: "https://user.nexorai.com.cn",
      upstream: {
        cookie: "nb_sess=abc",
        csrf: "csrf-1",
        subject: "sub-1",
        displayName: "Isolde",
        email: invitedEmail,
        expiresAt: Date.now() + 300_000,
      },
      client: { name: "Chrome" },
      loginOptions: { isNewAccount: true, suggestedNickname: "Isolde" },
      hasExistingNodeWorkspace: false,
    });
    expect(result.handled).toBe(true);
    if (result.handled) {
      expect(result.login.token).toBe(expectedToken);
      expect(result.login.needsNickname).toBe(true);
    }
  });

  it("fails closed for invited emails when handoff is unreachable and fails open for existing Node users", async () => {
    const dir = makeDir();
    const keyFile = path.join(dir, "handoff.key");
    const routesFile = path.join(dir, "signup-routes.json");
    const invitedEmail = "isoldemerrick376@gmail.com";
    const invitedSha = createHash("sha256").update(invitedEmail).digest("hex");
    writeFileSync(keyFile, "b".repeat(64) + "\n");
    writeFileSync(routesFile, JSON.stringify({ version: 1, routes: [{ slot: "0002", emailSha256: invitedSha }] }));

    const client = createCanaryHandoffClient(
      loadCanaryHandoffConfig({
        NEX_RUST_CANARY_HANDOFF_URL: "http://127.0.0.1:1/internal/canary/handoff",
        NEX_RUST_CANARY_HANDOFF_KEY_FILE: keyFile,
        NEX_RUST_CANARY_HANDOFF_ROUTES_FILE: routesFile,
      }),
      "core-1",
    )!;

    await expect(client({
      issuer: "https://user.nexorai.com.cn",
      upstream: { cookie: "c", csrf: "csrf-2", subject: "sub-new", displayName: "New", email: invitedEmail, expiresAt: Date.now() + 60_000 },
      client: { name: "Chrome" },
      hasExistingNodeWorkspace: false,
    })).rejects.toThrow(/内测服务暂时不可用/);

    const fallback = await client({
      issuer: "https://user.nexorai.com.cn",
      upstream: { cookie: "c", csrf: "csrf-3", subject: "sub-old", displayName: "Old", email: "old@example.com", expiresAt: Date.now() + 60_000 },
      client: { name: "Chrome" },
      hasExistingNodeWorkspace: true,
    });
    expect(fallback).toEqual({ handled: false });
  });
});
