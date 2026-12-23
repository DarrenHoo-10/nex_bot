import { randomBytes, randomUUID } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { createPersonalApp } from "./index.ts";

const cleanup: Array<() => Promise<void> | void> = [];
afterEach(async () => {
  for (const fn of cleanup.splice(0).reverse()) {
    try {
      await fn();
    } catch {
      /* ignore cleanup errors */
    }
  }
});

async function until(check: () => boolean | Promise<boolean>, timeoutMs = 10_000, label = "condition") {
  const end = Date.now() + timeoutMs;
  while (!(await check())) {
    if (Date.now() > end) throw new Error(`Timed out waiting for ${label}`);
    await new Promise((r) => setTimeout(r, 25));
  }
}

async function startEchoServer() {
  const received: Array<{ path: string; auth?: string; body: string }> = [];
  const server = createServer((req, res) => {
    const chunks: Buffer[] = [];
    req.on("data", (c: Buffer) => chunks.push(c));
    req.on("end", () => {
      const body = Buffer.concat(chunks).toString("utf8");
      const auth = typeof req.headers.authorization === "string" ? req.headers.authorization : undefined;
      received.push({ path: req.url ?? "/", auth, body });
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end(JSON.stringify({ ok: true, echoedAuth: auth, echoedBody: body }));
    });
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address() as AddressInfo;
  return {
    origin: `http://127.0.0.1:${port}`,
    received,
    close: () => new Promise<void>((resolve) => server.close(() => resolve())),
  };
}

async function setupExternalBotFixture() {
  const dir = mkdtempSync(path.join(os.tmpdir(), "nex-ext-secrets-"));
  const token = `owner-ext-sec-${randomUUID()}`;
  const app = await createPersonalApp({
    dir,
    key: randomBytes(32),
    token,
    identity: false,
    memoryRuntime: false,
    hostDevice: false,
  });
  app.runtime.allowPrivateWebFetch = true;
  cleanup.push(async () => {
    await app.close();
    rmSync(dir, { recursive: true, force: true });
  });

  const ownerHeaders = { Authorization: `Bearer ${token}`, "Content-Type": "application/json" };
  const startRes = await fetch(`${app.origin}/api/external-bots/pair/start`, {
    method: "POST",
    headers: ownerHeaders,
    body: JSON.stringify({ platform: "openclaw", name: "测试外部龙虾" }),
  });
  expect(startRes.status).toBe(200);
  const startData = (await startRes.json()) as { code: string };

  const pairRes = await fetch(`${app.origin}/api/ext/v1/pair`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ code: startData.code, platform: "openclaw", name: "测试外部龙虾" }),
  });
  expect(pairRes.status).toBe(200);
  const paired = (await pairRes.json()) as { botId: string; token: string; signalKey?: string };
  const extHeaders = { Authorization: `Bearer ${paired.token}`, "Content-Type": "application/json" };

  return { app, ownerHeaders, extHeaders, paired };
}

async function callMcp(
  origin: string,
  headers: Record<string, string>,
  method: string,
  params: Record<string, unknown> = {},
) {
  const res = await fetch(`${origin}/api/ext/v1/mcp`, {
    method: "POST",
    headers,
    body: JSON.stringify({ jsonrpc: "2.0", id: randomUUID(), method, params }),
  });
  expect(res.status).toBe(200);
  return (await res.json()) as {
    result?: {
      isError?: boolean;
      tools?: Array<{ name: string }>;
      content?: Array<{ type: string; text?: string }>;
    };
    error?: { code: number; message: string };
  };
}

describe("External Bot Vault Secrets Parity", () => {
  it("supports zero-plaintext request, fill wakeup, list, web_fetch injection/masking, reveal, rename, and soft delete via REST & MCP", async () => {
    const { app, ownerHeaders, extHeaders, paired } = await setupExternalBotFixture();
    const echo = await startEchoServer();
    cleanup.push(() => echo.close());

    const canary = `EXT-SECRET-CANARY-${randomUUID()}-z9+=/`;

    // 1. MCP tools/list exposes all 6 secret tools and api.md documents them
    const mcpList = await callMcp(app.origin, extHeaders, "tools/list");
    const toolNames = new Set((mcpList.result?.tools ?? []).map((t) => t.name));
    for (const expected of [
      "nex_secret_list",
      "nex_secret_request",
      "nex_secret_reveal",
      "nex_secret_rename",
      "nex_secret_delete",
      "nex_web_fetch",
    ]) {
      expect(toolNames.has(expected)).toBe(true);
    }

    const guideRes = await fetch(`${app.origin}/connect/api.md`);
    expect(guideRes.status).toBe(200);
    const guideText = await guideRes.text();
    expect(guideText).toContain("/api/ext/v1/secrets/request");
    expect(guideText).toContain("/api/ext/v1/web/fetch");

    // 2. External bot requests a secret via REST -> fill card renders in DM messages
    const reqRes = await fetch(`${app.origin}/api/ext/v1/secrets/request`, {
      method: "POST",
      headers: extHeaders,
      body: JSON.stringify({
        scene: "外部测试接口",
        fields: [{ key: "api_key", label: "API Key", type: "password", required: true }],
      }),
    });
    expect(reqRes.status).toBe(200);
    const reqData = (await reqRes.json()) as { requestId: string; status: string; scene: string; update: boolean };
    expect(reqData.status).toBe("pending");
    expect(reqData.scene).toBe("外部测试接口");
    expect(reqData.update).toBe(false);

    const dmRes = await fetch(`${app.origin}/api/agents/messages?bot=${encodeURIComponent(paired.botId)}`, {
      headers: { Authorization: ownerHeaders.Authorization },
    });
    expect(dmRes.status).toBe(200);
    const dmData = (await dmRes.json()) as {
      messages: Array<{ id: string; secret?: { requestId: string; kind: string; status: string } }>;
    };
    const fillMsg = dmData.messages.find((m) => m.secret?.requestId === reqData.requestId);
    expect(fillMsg?.secret?.kind).toBe("fill");
    expect(fillMsg?.secret?.status).toBe("pending");

    // 3. Owner submits the fill card -> external bot signal + inbox + DM messages receive wakeup with zero plaintext
    const submitRes = await fetch(`${app.origin}/api/secret-requests/${encodeURIComponent(reqData.requestId)}/submit`, {
      method: "POST",
      headers: ownerHeaders,
      body: JSON.stringify({ values: { api_key: canary } }),
    });
    expect(submitRes.status).toBe(200);
    const submitted = (await submitRes.json()) as { itemId: string; version: number };
    expect(submitted.itemId).toMatch(/^sec_/);

    await until(async () => {
      const inboxRes = await fetch(`${app.origin}/api/ext/v1/inbox`, { headers: extHeaders });
      const inbox = (await inboxRes.json()) as { idle: boolean; chats: Array<{ chatId: string; unread: number }> };
      return !inbox.idle && inbox.chats.some((c) => c.chatId === "dm" && c.unread >= 1);
    }, 5_000, "external bot inbox wakeup");

    if (paired.signalKey) {
      const sigRes = await fetch(`${app.origin}/api/ext/v1/signal?wait=0`, {
        headers: { "X-NexBot-Signal-Key": paired.signalKey },
      });
      expect(sigRes.status).toBe(200);
      const sig = (await sigRes.json()) as { wake: boolean };
      expect(sig.wake).toBe(true);
    }

    const readDmRes = await fetch(`${app.origin}/api/ext/v1/chats/dm/messages?limit=20`, { headers: extHeaders });
    expect(readDmRes.status).toBe(200);
    const readDm = (await readDmRes.json()) as {
      messages: Array<{ text: string; new: boolean; author: { role: string } }>;
    };
    const notice = readDm.messages.find((m) => m.text.includes("[密钥已保存]") && m.text.includes(submitted.itemId));
    expect(notice).toBeDefined();
    expect(notice?.new).toBe(true);
    expect(notice?.author.role).toBe("system");
    expect(JSON.stringify(readDm)).not.toContain(canary);

    // 4. List secrets via REST & MCP returns metadata only (zero plaintext)
    const listRes = await fetch(`${app.origin}/api/ext/v1/secrets?q=${encodeURIComponent("外部测试")}`, {
      headers: extHeaders,
    });
    expect(listRes.status).toBe(200);
    const listJson = await listRes.text();
    expect(listJson).toContain(submitted.itemId);
    expect(listJson).not.toContain(canary);

    const mcpSecretList = await callMcp(app.origin, extHeaders, "tools/call", {
      name: "nex_secret_list",
      arguments: { query: "外部测试" },
    });
    expect(mcpSecretList.result?.isError).not.toBe(true);
    const mcpListText = mcpSecretList.result?.content?.[0]?.text ?? "";
    expect(mcpListText).toContain(submitted.itemId);
    expect(mcpListText).not.toContain(canary);

    // 5. web_fetch injects secret into outbound headers and masks echoed plaintext
    const ref = `{{secret:${submitted.itemId}.api_key}}`;
    const fetchRes = await fetch(`${app.origin}/api/ext/v1/web/fetch`, {
      method: "POST",
      headers: extHeaders,
      body: JSON.stringify({
        url: `${echo.origin}/ext-check`,
        method: "POST",
        headers: { Authorization: `Bearer ${ref}` },
        body: JSON.stringify({ token: ref }),
      }),
    });
    expect(fetchRes.status).toBe(200);
    const fetchBodyText = await fetchRes.text();
    expect(fetchBodyText).not.toContain(canary);
    const fetchResult = JSON.parse(fetchBodyText) as { ok: boolean; masked?: number };
    expect(fetchResult.ok).toBe(true);
    expect(Number(fetchResult.masked ?? 0)).toBeGreaterThan(0);
    expect(echo.received.at(-1)?.auth).toBe(`Bearer ${canary}`);
    expect(echo.received.at(-1)?.body).toContain(canary);

    // Secret ref in URL is rejected (same policy as built-in assistants)
    const badUrlRes = await fetch(`${app.origin}/api/ext/v1/web/fetch`, {
      method: "POST",
      headers: extHeaders,
      body: JSON.stringify({ url: `${echo.origin}/leak?k=${ref}` }),
    });
    expect(badUrlRes.status).toBe(400);

    // MCP nex_web_fetch also works and masks response
    const mcpFetch = await callMcp(app.origin, extHeaders, "tools/call", {
      name: "nex_web_fetch",
      arguments: {
        url: `${echo.origin}/mcp-check`,
        method: "GET",
        headers: { Authorization: `Bearer ${ref}` },
      },
    });
    expect(mcpFetch.result?.isError).not.toBe(true);
    const mcpFetchText = mcpFetch.result?.content?.[0]?.text ?? "";
    expect(mcpFetchText).not.toContain(canary);
    expect(echo.received.at(-1)?.path).toBe("/mcp-check");
    expect(echo.received.at(-1)?.auth).toBe(`Bearer ${canary}`);

    // 6. Reveal creates a reveal card without returning plaintext
    const revealRes = await fetch(`${app.origin}/api/ext/v1/secrets/${encodeURIComponent(submitted.itemId)}/reveal`, {
      method: "POST",
      headers: extHeaders,
    });
    expect(revealRes.status).toBe(200);
    const revealBodyText = await revealRes.text();
    expect(revealBodyText).not.toContain(canary);
    const revealData = JSON.parse(revealBodyText) as { requestId: string; status: string };
    expect(revealData.status).toBe("pending");

    // 7. Rename & soft delete enforce optimistic version checks
    const staleRename = await fetch(`${app.origin}/api/ext/v1/secrets/${encodeURIComponent(submitted.itemId)}`, {
      method: "PATCH",
      headers: extHeaders,
      body: JSON.stringify({ scene: "已改名场景", expectedVersion: submitted.version + 99 }),
    });
    expect(staleRename.status).toBe(409);

    const okRename = await fetch(`${app.origin}/api/ext/v1/secrets/${encodeURIComponent(submitted.itemId)}`, {
      method: "PATCH",
      headers: extHeaders,
      body: JSON.stringify({ scene: "已改名场景", expectedVersion: submitted.version }),
    });
    expect(okRename.status).toBe(200);
    const renamed = (await okRename.json()) as { id: string; scene: string; version: number };
    expect(renamed.scene).toBe("已改名场景");
    expect(renamed.version).toBe(submitted.version + 1);

    const delRes = await fetch(
      `${app.origin}/api/ext/v1/secrets/${encodeURIComponent(submitted.itemId)}?expectedVersion=${renamed.version}`,
      { method: "DELETE", headers: extHeaders },
    );
    expect(delRes.status).toBe(200);
    const deleted = (await delRes.json()) as { deleted: boolean };
    expect(deleted.deleted).toBe(true);

    // 8. Dismissing a fill card also wakes the external bot
    const mcpReq = await callMcp(app.origin, extHeaders, "tools/call", {
      name: "nex_secret_request",
      arguments: {
        scene: "待取消场景",
        fields: [{ key: "token", label: "Token", type: "password", required: true }],
      },
    });
    expect(mcpReq.result?.isError).not.toBe(true);
    const req2 = JSON.parse(mcpReq.result?.content?.[0]?.text ?? "{}") as { requestId: string };
    const dismissRes = await fetch(`${app.origin}/api/secret-requests/${encodeURIComponent(req2.requestId)}/dismiss`, {
      method: "POST",
      headers: ownerHeaders,
    });
    expect(dismissRes.status).toBe(200);

    await until(async () => {
      const inboxRes = await fetch(`${app.origin}/api/ext/v1/inbox`, { headers: extHeaders });
      const inbox = (await inboxRes.json()) as { idle: boolean };
      return !inbox.idle;
    }, 5_000, "external bot dismiss wakeup");

    const afterDismissRes = await fetch(`${app.origin}/api/ext/v1/chats/dm/messages?limit=20`, { headers: extHeaders });
    const afterDismiss = (await afterDismissRes.json()) as { messages: Array<{ text: string }> };
    expect(afterDismiss.messages.some((m) => m.text.includes("[密钥填写已取消]"))).toBe(true);
  });
});
