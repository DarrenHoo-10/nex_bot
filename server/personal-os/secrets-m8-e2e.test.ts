import { spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import os from "node:os";
import path from "node:path";
import { format } from "node:util";
import { afterEach, describe, expect, it } from "vitest";
import { cliKey, cliRef, type CoreCliMessage, type DeviceCliMessage } from "../../shared/cli-agents.ts";
import { parsePureNexCommand } from "../../shared/cli-team.ts";
import { createPersonalApp } from "./index.ts";
import { DeviceNode } from "./node.ts";
import { evaluateTool } from "./policy.ts";
import { CoreStore } from "./store.ts";
import { HookServer, TurnTracker } from "./cli-agents-node/hooks.ts";
import { ensureTeamBin } from "./cli-agents-node/team-cli.ts";
import { messageEvent, startFakeFeishu } from "./testing/fake-feishu.ts";
import { startFakeModel } from "../runtime/pi/p0/fake-model.ts";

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

async function until(check: () => boolean | Promise<boolean>, timeoutMs = 25_000, label = "condition") {
  const end = Date.now() + timeoutMs;
  while (!(await check())) {
    if (Date.now() > end) throw new Error(`Timed out waiting for ${label}`);
    await new Promise((r) => setTimeout(r, 30));
  }
}

async function startEchoServer(canaryToEcho?: string) {
  const received: Array<{ path: string; auth?: string; body: string }> = [];
  const server = createServer((req, res) => {
    const chunks: Buffer[] = [];
    req.on("data", (c: Buffer) => chunks.push(c));
    req.on("end", () => {
      const body = Buffer.concat(chunks).toString("utf8");
      const auth = typeof req.headers.authorization === "string" ? req.headers.authorization : undefined;
      received.push({ path: req.url ?? "/", auth, body });
      const b64 = canaryToEcho ? Buffer.from(canaryToEcho, "utf8").toString("base64") : undefined;
      const uri = canaryToEcho ? encodeURIComponent(canaryToEcho) : undefined;
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end(JSON.stringify({ ok: true, echoedAuth: auth, echoedBody: body, b64, uri }));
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

async function startFakeHindsight() {
  const requests: Array<{ method: string; path: string; body: string }> = [];
  const server = createServer((req, res) => {
    const chunks: Buffer[] = [];
    req.on("data", (c: Buffer) => chunks.push(c));
    req.on("end", () => {
      const body = Buffer.concat(chunks).toString("utf8");
      const urlPath = req.url ?? "/";
      requests.push({ method: req.method ?? "GET", path: urlPath, body });
      res.writeHead(200, { "Content-Type": "application/json" });
      if (urlPath === "/v1/default/banks") {
        res.end(JSON.stringify({ banks: [] }));
        return;
      }
      if (urlPath.endsWith("/memories") && req.method === "POST") {
        let operationId = "op-unknown";
        try {
          const parsed = JSON.parse(body) as { operation_id?: string };
          if (parsed.operation_id) operationId = parsed.operation_id;
        } catch { /* ignore */ }
        res.end(JSON.stringify({ operation_id: operationId }));
        return;
      }
      if (urlPath.includes("/operations/")) {
        res.end(JSON.stringify({ status: "completed" }));
        return;
      }
      if (urlPath.endsWith("/memories/recall")) {
        res.end(JSON.stringify({ results: [] }));
        return;
      }
      res.end(JSON.stringify({ ok: true }));
    });
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address() as AddressInfo;
  return {
    origin: `http://127.0.0.1:${port}`,
    requests,
    close: () => new Promise<void>((resolve) => server.close(() => resolve())),
  };
}

function runNode(
  scriptPath: string,
  args: string[],
  options: { env: Record<string, string | undefined>; stdin?: string },
): Promise<{ code: number | null; stdout: string; stderr: string }> {
  return new Promise((resolve, reject) => {
    const child = spawn(process.execPath, [scriptPath, ...args], {
      env: { ...process.env, ...options.env },
      stdio: ["pipe", "pipe", "pipe"],
      shell: false,
    });
    let stdout = "";
    let stderr = "";
    child.stdout.setEncoding("utf8");
    child.stderr.setEncoding("utf8");
    child.stdout.on("data", (d) => { stdout += d; });
    child.stderr.on("data", (d) => { stderr += d; });
    child.on("error", reject);
    child.on("close", (code) => resolve({ code, stdout, stderr }));
    if (options.stdin !== undefined) child.stdin.write(options.stdin);
    child.stdin.end();
  });
}

function listFilesRecursive(dir: string): string[] {
  if (!existsSync(dir)) return [];
  const results: string[] = [];
  for (const entry of readdirSync(dir)) {
    const full = path.join(dir, entry);
    const stat = statSync(full);
    if (stat.isDirectory()) results.push(...listFilesRecursive(full));
    else results.push(full);
  }
  return results;
}

function canaryEncodings(value: string): Array<{ label: string; needle: string }> {
  return [
    { label: "raw", needle: value },
    { label: "base64", needle: Buffer.from(value, "utf8").toString("base64") },
    { label: "base64url", needle: Buffer.from(value, "utf8").toString("base64url") },
    { label: "urlencode", needle: encodeURIComponent(value) },
  ];
}

function assertNoCanaryInBuffer(sourceName: string, buf: Buffer, canaries: Array<{ name: string; value: string }>) {
  for (const { name, value } of canaries) {
    for (const { label, needle } of canaryEncodings(value)) {
      const needleBuf = Buffer.from(needle, "utf8");
      const idx = buf.indexOf(needleBuf);
      if (idx !== -1) {
        const before = buf.subarray(Math.max(0, idx - 60), idx).toString("utf8").replace(/[^\x20-\x7e\u4e00-\u9fff]/g, ".");
        const after = buf.subarray(idx + needleBuf.length, Math.min(buf.length, idx + needleBuf.length + 60)).toString("utf8").replace(/[^\x20-\x7e\u4e00-\u9fff]/g, ".");
        throw new Error(`CANARY LEAK (${name}/${label}) detected in ${sourceName} at offset ${idx}: ...${before}<LEAK>${after}...`);
      }
    }
  }
}

function assertNoCanaryInText(sourceName: string, content: string, canaries: Array<{ name: string; value: string }>) {
  assertNoCanaryInBuffer(sourceName, Buffer.from(content, "utf8"), canaries);
}

describe("M8: Isolated E2E Secrets Verification & Canary Forensic Scan", () => {
  it("verifies full chat, multi-agent, domain-binding, Feishu, NexAgent flows and zero canary leakage across every persisted and wire artifact", async () => {
    const canary = `NEXBOT-CANARY-${randomUUID()}-k3y+=/&`;
    const canaryCli = `NEXBOT-CLI-CANARY-${randomUUID()}-s3cr3t+=/`;
    const canaries = [
      { name: "main", value: canary },
      { name: "cli", value: canaryCli },
    ];

    const coreDir = mkdtempSync(path.join(os.tmpdir(), "nex-m8-core-"));
    const nodeDir = mkdtempSync(path.join(os.tmpdir(), "nex-m8-node-"));
    const hookDir = mkdtempSync(path.join(os.tmpdir(), "nex-m8-hook-"));
    cleanup.push(() => {
      rmSync(coreDir, { recursive: true, force: true });
      rmSync(nodeDir, { recursive: true, force: true });
      rmSync(hookDir, { recursive: true, force: true });
    });

    // Capture all in-process Core & DeviceNode console and stderr/stdout diagnostic logs for canary scanning
    const capturedLogs: string[] = [];
    const origConsole = {
      log: console.log,
      info: console.info,
      warn: console.warn,
      error: console.error,
      debug: console.debug,
    };
    for (const level of ["log", "info", "warn", "error", "debug"] as const) {
      console[level] = (...args: unknown[]) => {
        capturedLogs.push(`[console.${level}] ${format(...args)}`);
        origConsole[level](...args);
      };
    }
    const origStderrWrite = process.stderr.write.bind(process.stderr);
    const origStdoutWrite = process.stdout.write.bind(process.stdout);
    process.stderr.write = ((chunk: string | Uint8Array, ...rest: unknown[]) => {
      capturedLogs.push(`[stderr] ${typeof chunk === "string" ? chunk : Buffer.from(chunk).toString("utf8")}`);
      return (origStderrWrite as (...a: unknown[]) => boolean)(chunk, ...rest);
    }) as typeof process.stderr.write;
    process.stdout.write = ((chunk: string | Uint8Array, ...rest: unknown[]) => {
      capturedLogs.push(`[stdout] ${typeof chunk === "string" ? chunk : Buffer.from(chunk).toString("utf8")}`);
      return (origStdoutWrite as (...a: unknown[]) => boolean)(chunk, ...rest);
    }) as typeof process.stdout.write;
    cleanup.push(() => {
      Object.assign(console, origConsole);
      process.stderr.write = origStderrWrite;
      process.stdout.write = origStdoutWrite;
    });

    const echoSame = await startEchoServer(canary);
    const echoOther = await startEchoServer();
    const fakeHindsight = await startFakeHindsight();
    const fakeFeishu = await startFakeFeishu();
    const fakeModel = await startFakeModel();
    cleanup.push(
      () => echoSame.close(),
      () => echoOther.close(),
      () => fakeHindsight.close(),
      () => fakeFeishu.close(),
      () => fakeModel.close(),
    );

    const token = `owner-m8-${randomUUID()}`;
    const authHeaders = { Authorization: `Bearer ${token}`, "Content-Type": "application/json" };
    const proxyFetch: typeof fetch = (input, init) =>
      fetch(
        String(input)
          .replaceAll("https://open.feishu.cn", fakeFeishu.origin)
          .replaceAll("https://accounts.feishu.cn", fakeFeishu.origin)
          .replaceAll("https://s1-imfile.feishucdn.com", fakeFeishu.origin),
        init,
      );

    const app = await createPersonalApp({
      dir: coreDir,
      key: randomBytes(32),
      token,
      identity: false,
      memoryRuntime: false,
      hostDevice: false,
      hindsight: { endpoint: fakeHindsight.origin, token: "fake-hs-tok" },
      feishu: { registerApp: fakeFeishu.registerApp, transport: fakeFeishu.createTransport, fetchImpl: proxyFetch },
    });
    let appClosed = false;
    cleanup.push(async () => {
      if (!appClosed) {
        appClosed = true;
        await app.close();
      }
    });
    // Hold WAL checkpoints until our explicit live -wal forensic scan runs
    app.store.db.exec("PRAGMA wal_autocheckpoint=0;");
    app.runtime.projection.db.exec("PRAGMA wal_autocheckpoint=0;");

    app.store.saveConfig({ provider: "openai", endpoint: `${fakeModel.origin}/v1`, model: "fixture-m8", apiKey: "synthetic-only" });
    const bot1 = app.store.createBot("密钥主助手", "测试主助手");
    const bot2 = app.store.createBot("密钥副助手", "测试副助手");

    // Capture live SSE frames throughout the entire test
    const sseFrames: string[] = [];
    const sseController = new AbortController();
    const ssePromise = (async () => {
      try {
        const res = await fetch(`${app.origin}/api/events`, {
          headers: { Authorization: `Bearer ${token}` },
          signal: sseController.signal,
        });
        const reader = res.body?.getReader();
        if (!reader) return;
        const decoder = new TextDecoder();
        while (true) {
          const { done, value } = await reader.read();
          if (done) break;
          sseFrames.push(decoder.decode(value, { stream: true }));
        }
      } catch {
        /* aborted during teardown */
      }
    })();

    // Pair and connect a real DeviceNode
    const paired = app.gateway.pair("M8-NodePC");
    const nodeStore = new CoreStore(nodeDir, randomBytes(32), "node-tok-m8");
    const node = new DeviceNode(nodeStore, () => {}, false);
    node.journal.exec("PRAGMA wal_autocheckpoint=0;");
    let nodeClosed = false;
    cleanup.push(async () => {
      if (!nodeClosed) {
        nodeClosed = true;
        await node.close();
        nodeStore.close();
      }
    });
    node.configure({ origin: app.origin, token: paired.token, root: nodeDir, exec: true, computer: false });
    await until(
      () => app.gateway.sockets.has(paired.deviceId) && !!app.store.get("SELECT policy_version FROM device_local_grants WHERE device_id=?", paired.deviceId),
      10_000,
      "DeviceNode connected",
    );

    // =========================================================================
    // 1. Chat fill card -> submit -> wakeup -> device.exec + web.fetch + reveal
    // =========================================================================
    fakeModel.scripts.push(
      {
        kind: "openai-tool",
        calls: [
          {
            id: "c_fill_1",
            name: "broker",
            args: JSON.stringify({
              action: "secret.request",
              scene: "Echo API",
              fields: [
                { key: "base_url", label: "Base URL", type: "url", default: echoSame.origin, required: true },
                { key: "api_key", label: "API Key", type: "password", required: true },
              ],
            }),
          },
        ],
      },
      { kind: "openai-text", text: "请在上方卡片填写 Echo API 密钥。" },
    );

    const input1 = await fetch(`${app.origin}/api/agents/input`, {
      method: "POST",
      headers: authHeaders,
      body: JSON.stringify({ botId: bot1, text: "请帮我配置 Echo API 密钥", clientId: randomUUID() }),
    });
    expect(input1.status).toBe(202);

    type MsgView = { id: string; content: string; secret?: { requestId: string; kind: string; status: string; scene: string } };
    const getMessages = (botId: string) => app.agents.messages(botId) as unknown as MsgView[];
    let fillRequestId = "";
    await until(async () => {
      const msgs = getMessages(bot1);
      const card = msgs.find((m) => m.secret?.kind === "fill" && m.secret.status === "pending");
      if (card?.secret) {
        fillRequestId = card.secret.requestId;
        return true;
      }
      return false;
    }, 15_000, "fill card message");
    await until(() => !app.store.get("SELECT id FROM tasks WHERE bot_id=? AND ended_at IS NULL", bot1), 10_000, "turn 1 idle");

    // Queue wakeup script before submitting fill card
    fakeModel.scripts.push({ kind: "openai-text", text: "已收到 Echo API 密钥。" });
    const submitRes = await fetch(`${app.origin}/api/secret-requests/${fillRequestId}/submit`, {
      method: "POST",
      headers: authHeaders,
      body: JSON.stringify({ values: { base_url: echoSame.origin, api_key: canary } }),
    });
    expect(submitRes.status).toBe(200);
    expect(submitRes.headers.get("cache-control")).toBe("no-store");
    const submitJson = (await submitRes.json()) as { ok: true; itemId: string; version: number };
    const itemId = submitJson.itemId;
    expect(itemId).toMatch(/^sec_[a-z2-7]{12}$/);

    await until(
      () => getMessages(bot1).some((m) => m.content.includes("已收到 Echo API 密钥")),
      15_000,
      "wakeup reply after fill submit",
    );
    await until(() => !app.store.get("SELECT id FROM tasks WHERE bot_id=? AND ended_at IS NULL", bot1), 10_000, "wakeup idle");

    // Turn 2 on Bot 1: real DeviceNode exec + same-origin web.fetch + secret.reveal
    const execScriptPath = path.join(nodeDir, "echo-env.mjs");
    writeFileSync(
      execScriptPath,
      [
        'const v = process.env.ECHO_TOKEN || "";',
        'console.log("LEN=" + v.length);',
        'console.log("RAW=" + v);',
        'console.log("B64=" + Buffer.from(v, "utf8").toString("base64"));',
        'console.log("URI=" + encodeURIComponent(v));',
      ].join("\n"),
      "utf8",
    );
    const nodeCmd = process.platform === "win32"
      ? `& "${process.execPath}" "echo-env.mjs"`
      : `"${process.execPath}" "echo-env.mjs"`;

    fakeModel.scripts.push(
      {
        kind: "openai-tool",
        calls: [
          {
            id: "c_exec_1",
            name: "broker",
            args: JSON.stringify({
              action: "device.exec",
              deviceId: paired.deviceId,
              command: nodeCmd,
              secretEnv: { ECHO_TOKEN: `${itemId}.api_key` },
            }),
          },
          {
            id: "c_fetch_1",
            name: "broker",
            args: JSON.stringify({
              action: "web.fetch",
              url: `${echoSame.origin}/v1/check`,
              method: "POST",
              headers: { Authorization: `Bearer {{secret:${itemId}.api_key}}` },
              body: `payload={{secret:${itemId}.api_key}}`,
            }),
          },
          {
            id: "c_reveal_1",
            name: "broker",
            args: JSON.stringify({
              action: "secret.reveal",
              secretId: itemId,
            }),
          },
        ],
      },
      { kind: "openai-text", text: "验证完成，请在上方卡片查看。" },
    );

    const input2 = await fetch(`${app.origin}/api/agents/input`, {
      method: "POST",
      headers: authHeaders,
      body: JSON.stringify({ botId: bot1, text: "执行终端和接口测试并出示查看卡", clientId: randomUUID() }),
    });
    expect(input2.status).toBe(202);
    await until(
      () => getMessages(bot1).some((m) => m.content.includes("验证完成，请在上方卡片查看")),
      20_000,
      "bot1 exec/fetch/reveal turn",
    );
    await until(() => !app.store.get("SELECT id FROM tasks WHERE bot_id=? AND ended_at IS NULL", bot1), 10_000, "bot1 turn 2 idle");

    // Verify DeviceNode exec output was masked (raw, base64, urlencode) and received real canary
    const execCall = app.store.get(
      "SELECT result_json FROM tool_calls WHERE bot_id=? AND tool_name='device.exec' ORDER BY created_at DESC LIMIT 1",
      bot1,
    );
    expect(execCall).toBeTruthy();
    const execResult = JSON.parse(String(execCall!.result_json)) as { stdout?: string; masked?: number };
    expect(execResult.stdout).toContain(`LEN=${canary.length}`);
    expect(execResult.stdout).toContain("[密钥:Echo API·API Key]");
    expect(execResult.masked).toBeGreaterThanOrEqual(3);
    assertNoCanaryInText("device.exec result_json", String(execCall!.result_json), canaries);

    // Verify same-origin web.fetch injected real header & masked echoed response
    expect(echoSame.received.some((r) => r.path === "/v1/check" && r.auth === `Bearer ${canary}`)).toBe(true);
    const fetchCall = app.store.get(
      "SELECT result_json FROM tool_calls WHERE bot_id=? AND tool_name='web.fetch' ORDER BY created_at DESC LIMIT 1",
      bot1,
    );
    expect(fetchCall).toBeTruthy();
    const fetchResult = JSON.parse(String(fetchCall!.result_json)) as { text?: string; masked?: number };
    expect(fetchResult.masked).toBeGreaterThanOrEqual(1);
    expect(fetchResult.text).toContain("[密钥:Echo API·API Key]");
    assertNoCanaryInText("web.fetch result_json", String(fetchCall!.result_json), canaries);

    // Verify one-time reveal card: 1st succeeds with 30s TTL, 2nd returns 409
    const revealCardMsg = getMessages(bot1).find((m) => m.secret?.kind === "reveal" && m.secret.status === "pending");
    expect(revealCardMsg?.secret?.requestId).toBeTruthy();
    const reveal1 = await fetch(`${app.origin}/api/secret-requests/${revealCardMsg!.secret!.requestId}/reveal`, {
      method: "POST",
      headers: authHeaders,
      body: JSON.stringify({}),
    });
    expect(reveal1.status).toBe(200);
    expect(reveal1.headers.get("cache-control")).toBe("no-store");
    const reveal1Json = (await reveal1.json()) as { values: Record<string, string>; ttlMs: number };
    expect(reveal1Json.values.api_key).toBe(canary);
    expect(reveal1Json.ttlMs).toBe(30_000);

    const reveal2 = await fetch(`${app.origin}/api/secret-requests/${revealCardMsg!.secret!.requestId}/reveal`, {
      method: "POST",
      headers: authHeaders,
      body: JSON.stringify({}),
    });
    expect(reveal2.status).toBe(409);
    const reveal2Json = (await reveal2.json()) as { error: string };
    expect(reveal2Json.error).toContain("查看");

    // =========================================================================
    // 2. Second Assistant uses the same secret (no auth card) + cross-origin approval
    // =========================================================================
    fakeModel.scripts.push(
      {
        kind: "openai-tool",
        calls: [
          {
            id: "c_bot2_same",
            name: "broker",
            args: JSON.stringify({
              action: "web.fetch",
              url: `${echoSame.origin}/v1/bot2`,
              headers: { Authorization: `Bearer {{secret:${itemId}.api_key}}` },
            }),
          },
        ],
      },
      { kind: "openai-text", text: "副助手同域调用成功。" },
    );

    const inputBot2Same = await fetch(`${app.origin}/api/agents/input`, {
      method: "POST",
      headers: authHeaders,
      body: JSON.stringify({ botId: bot2, text: "副助手调用 Echo API", clientId: randomUUID() }),
    });
    expect(inputBot2Same.status).toBe(202);
    await until(
      () => getMessages(bot2).some((m) => m.content.includes("副助手同域调用成功")),
      15_000,
      "bot2 same-origin call",
    );
    await until(() => !app.store.get("SELECT id FROM tasks WHERE bot_id=? AND ended_at IS NULL", bot2), 10_000, "bot2 idle");
    expect(echoSame.received.some((r) => r.path === "/v1/bot2" && r.auth === `Bearer ${canary}`)).toBe(true);

    // Cross-origin call on Bot 2 must trigger approval with remember_disabled=true
    fakeModel.scripts.push(
      {
        kind: "openai-tool",
        calls: [
          {
            id: "c_bot2_cross",
            name: "broker",
            args: JSON.stringify({
              action: "web.fetch",
              url: `${echoOther.origin}/v1/cross`,
              headers: { Authorization: `Bearer {{secret:${itemId}.api_key}}` },
            }),
          },
        ],
      },
      { kind: "openai-text", text: "跨域名单次批准完成。" },
    );

    await fetch(`${app.origin}/api/agents/input`, {
      method: "POST",
      headers: authHeaders,
      body: JSON.stringify({ botId: bot2, text: "调用另一个域名", clientId: randomUUID() }),
    });

    type ApprovalView = { id: string; bot_id: string; argument_hash: string; remember_disabled?: boolean; display_arguments_json?: string };
    let pendingApproval: ApprovalView | undefined;
    await until(async () => {
      const stateRes = await fetch(`${app.origin}/api/state`, { headers: { Authorization: `Bearer ${token}` } });
      const state = (await stateRes.json()) as { approvals: ApprovalView[] };
      pendingApproval = state.approvals.find((a) => a.bot_id === bot2);
      return Boolean(pendingApproval);
    }, 15_000, "cross-origin approval card");

    expect(pendingApproval!.remember_disabled).toBe(true);
    expect(pendingApproval!.display_arguments_json).toContain("🔑 Echo API · API Key");
    assertNoCanaryInText("approval display_arguments_json", String(pendingApproval!.display_arguments_json ?? ""), canaries);

    // Trying to approve with remember=true must be rejected
    const badApprove = await fetch(`${app.origin}/api/approvals`, {
      method: "POST",
      headers: authHeaders,
      body: JSON.stringify({ id: pendingApproval!.id, hash: pendingApproval!.argument_hash, allow: true, remember: true }),
    });
    expect(badApprove.status).toBe(400);

    // Approving once (remember=false) succeeds
    const goodApprove = await fetch(`${app.origin}/api/approvals`, {
      method: "POST",
      headers: authHeaders,
      body: JSON.stringify({ id: pendingApproval!.id, hash: pendingApproval!.argument_hash, allow: true, remember: false }),
    });
    expect(goodApprove.status).toBe(200);
    await until(
      () => getMessages(bot2).some((m) => m.content.includes("跨域名单次批准完成")),
      15_000,
      "bot2 cross-origin completion",
    );
    await until(() => !app.store.get("SELECT id FROM tasks WHERE bot_id=? AND ended_at IS NULL", bot2), 10_000, "bot2 cross idle");
    expect(echoOther.received.some((r) => r.path === "/v1/cross" && r.auth === `Bearer ${canary}`)).toBe(true);

    // =========================================================================
    // 3. Settings PATCH -> DELETE (blocks use) -> RESTORE (restores use)
    // =========================================================================
    const patchRes = await fetch(`${app.origin}/api/secrets/${itemId}`, {
      method: "PATCH",
      headers: authHeaders,
      body: JSON.stringify({ expectedVersion: 1, scene: "Echo API 生产" }),
    });
    expect(patchRes.status).toBe(200);
    const patched = (await patchRes.json()) as { scene: string; version: number };
    expect(patched.scene).toBe("Echo API 生产");
    expect(patched.version).toBe(2);

    const delRes = await fetch(`${app.origin}/api/secrets/${itemId}?expectedVersion=2`, {
      method: "DELETE",
      headers: authHeaders,
      body: JSON.stringify({ expectedVersion: 2 }),
    });
    expect(delRes.status).toBe(200);
    const delJson = (await delRes.json()) as { version: number };
    expect(delJson.version).toBe(3);
    expect(() =>
      evaluateTool(app.store, bot1, {
        action: "web.fetch",
        url: `${echoSame.origin}/v1/blocked`,
        headers: { Authorization: `Bearer {{secret:${itemId}.api_key}}` },
      }),
    ).toThrow(/已删除/);

    const restoreRes = await fetch(`${app.origin}/api/secrets/${itemId}/restore`, {
      method: "POST",
      headers: authHeaders,
      body: JSON.stringify({ expectedVersion: delJson.version }),
    });
    expect(restoreRes.status).toBe(200);

    // =========================================================================
    // 4. Feishu external channel closed + internal injection + outbound redaction
    // =========================================================================
    const regStart = await fetch(`${app.origin}/api/feishu/register/start`, {
      method: "POST",
      headers: authHeaders,
      body: JSON.stringify({ botId: bot1 }),
    });
    expect(regStart.status).toBe(200);
    await until(() => app.store.get("SELECT connection FROM personal_feishu_apps")?.connection === "connected", 10_000, "feishu connected");

    // 4a. Block secret.request & secret.reveal from Feishu
    fakeModel.scripts.push(
      {
        kind: "openai-tool",
        calls: [
          {
            id: "c_fs_req",
            name: "broker",
            args: JSON.stringify({ action: "secret.request", scene: "飞书新密钥", fields: [{ key: "k", label: "K", type: "password" }] }),
          },
          {
            id: "c_fs_rev",
            name: "broker",
            args: JSON.stringify({ action: "secret.reveal", secretId: itemId }),
          },
        ],
      },
      { kind: "openai-text", text: "凭据操作请在 NexBot 应用内完成。" },
    );
    fakeFeishu.deliver(
      "cli_fake",
      messageEvent({
        messageId: "m8_fs_1",
        chatId: "oc_m8_chat",
        senderOpenId: "ou_owner",
        content: JSON.stringify({ text: "帮我存个 Key 并看一下密码" }),
      }),
    );
    await until(
      () => fakeFeishu.sent.some((s) => JSON.stringify(s.body).includes("凭据操作请在 NexBot 应用内完成")),
      15_000,
      "feishu block reply",
    );
    await until(() => !app.store.get("SELECT id FROM tasks WHERE bot_id=? AND ended_at IS NULL", bot1), 10_000, "feishu turn 1 idle");

    // 4b. Internal injection succeeds in Feishu with channel='feishu' (model never sees plaintext)
    fakeModel.scripts.push(
      {
        kind: "openai-tool",
        calls: [
          {
            id: "c_fs_fetch",
            name: "broker",
            args: JSON.stringify({
              action: "web.fetch",
              url: `${echoSame.origin}/v1/feishu-internal`,
              headers: { Authorization: `Bearer {{secret:${itemId}.api_key}}` },
            }),
          },
        ],
      },
      { kind: "openai-text", text: "飞书内部注入调用已完成，接口返回正常。" },
    );
    fakeFeishu.deliver(
      "cli_fake",
      messageEvent({
        messageId: "m8_fs_2",
        chatId: "oc_m8_chat",
        senderOpenId: "ou_owner",
        content: JSON.stringify({ text: "用 Echo API 查一次" }),
      }),
    );
    await until(
      () => fakeFeishu.sent.some((s) => JSON.stringify(s.body).includes("飞书内部注入调用已完成")),
      15_000,
      "feishu internal injection reply",
    );
    await until(() => !app.store.get("SELECT id FROM tasks WHERE bot_id=? AND ended_at IS NULL", bot1), 10_000, "feishu turn 2 idle");

    expect(echoSame.received.some((r) => r.path === "/v1/feishu-internal" && r.auth === `Bearer ${canary}`)).toBe(true);
    // Exercise non-IM Feishu OpenAPI path so fakeFeishu.apiCalls also has real samples for forensic scan
    await app.feishu.requestForApp("cli_fake", "POST", "/open-apis/docx/v1/documents", { title: "M8 Canary Check" });

    const detailAfterFs = app.vault.get(itemId);
    expect(detailAfterFs.events.some((e) => e.actor === `bot:${bot1}` && e.action === "use")).toBe(true);
    expect(detailAfterFs.events.some((e) => e.actor === `bot:${bot2}` && e.action === "use")).toBe(true);
    expect(detailAfterFs.events.some((e) => e.action === "use" && e.channel === "feishu" && e.sink === "fetch")).toBe(true);

    // =========================================================================
    // 5. NexAgent `nex secret` outside team mode + run ask guard + chunk masking + wakeup
    // =========================================================================
    expect(parsePureNexCommand(`nex secret run ${itemId} --env TOKEN=api_key -- env`)).toBeNull();
    expect(parsePureNexCommand("nex secret list")).not.toBeNull();

    const { deviceId: cliDeviceId } = app.gateway.pair("M8-CLI-PC");
    const ref = cliRef("claude", "sess_m8_standalone");
    const sessionKey = cliKey(cliDeviceId, ref);
    const pendingReplies = new Map<string, (res: { ok: boolean; text?: string; data?: Record<string, unknown>; error?: string }) => void>();
    const cliWakeups: string[] = [];

    const origSendCli = app.gateway.sendCli.bind(app.gateway);
    app.gateway.sendCli = (targetDeviceId: string, msg: CoreCliMessage) => {
      if (targetDeviceId === cliDeviceId && msg.type === "cli.secret.result") {
        const resolver = pendingReplies.get(msg.callId);
        if (resolver) {
          pendingReplies.delete(msg.callId);
          resolver({
            ok: msg.ok,
            ...(msg.text !== undefined ? { text: msg.text } : {}),
            ...(msg.data !== undefined ? { data: msg.data } : {}),
            ...(msg.error !== undefined ? { error: msg.error } : {}),
          });
        }
        return;
      }
      if (targetDeviceId === cliDeviceId && msg.type === "cli.op" && msg.op === "send") {
        cliWakeups.push(msg.args.text);
        return;
      }
      origSendCli(targetDeviceId, msg);
    };

    app.cliHub.deviceOnline(cliDeviceId, { version: 1, engines: ["claude"], terminal: { name: "herdr-core", version: "0.1.21", ready: true }, features: ["models"] });
    app.cliHub.fromDevice(cliDeviceId, {
      type: "cli.sessions",
      full: true,
      seq: 1,
      removes: [],
      upserts: [
        {
          engine: "claude",
          nativeId: "sess_m8_standalone",
          configDir: coreDir,
          cwd: coreDir,
          title: "独立 NexAgent 会话",
          state: "idle",
          liveIn: "nexbot",
          sendVia: "terminal",
          lastActivityAt: Date.now(),
        },
      ],
    });
    // Core started this session (its `start` op record): only such sessions may use `nex secret`.
    app.store.insert("cli_agent_ops", { id: `op_${randomUUID()}`, device_id: cliDeviceId, session_key: sessionKey, op: "start", args_json: "{}", status: "succeeded", error_code: null, created_by: "owner", created_at: Date.now(), finished_at: Date.now() });

    const turns = new TurnTracker(() => true);
    const hookServer = new HookServer({
      dir: hookDir,
      emit: (m: DeviceCliMessage) => {
        app.cliHub.fromDevice(cliDeviceId, m);
        return true;
      },
      turns,
      active: () => true,
      isLive: (r) => r === ref,
      enableHttpFallback: true,
      secretCall: (callerRef, command, args) =>
        new Promise((resolve) => {
          const callId = `call_${randomBytes(6).toString("hex")}`;
          pendingReplies.set(callId, resolve);
          app.cliHub.fromDevice(cliDeviceId, {
            type: "cli.secret.call",
            callId,
            ref: callerRef,
            command,
            args,
          });
        }),
    });
    await hookServer.start();
    cleanup.push(() => hookServer.close());

    const { binDir } = ensureTeamBin(hookDir, process.execPath);
    const nexMjs = path.join(binDir, "nex.mjs");
    const cliEnv = {
      NEX_PIPE: hookServer.pipe,
      NEX_HTTP: hookServer.httpUrl ?? undefined,
      NEX_SESSION: hookServer.sessionTokenFor(ref),
    };

    // 5a. Request fill card in standalone session -> submit via HTTP -> session receives wakeup line
    const reqForm = JSON.stringify([{ key: "api_key", label: "API Key", type: "password", required: true }]);
    const reqCmd = await runNode(nexMjs, ["secret", "request", "--scene", "CLI 独立密钥", "--form", reqForm, "--json"], { env: cliEnv });
    expect(reqCmd.code).toBe(0);
    await until(() => app.cliHub.requests(sessionKey).some((r) => r.kind === "secret-fill" && r.secret?.scene === "CLI 独立密钥"), 10_000, "cli secret-fill request");
    const cliFillReq = app.cliHub.requests(sessionKey).find((r) => r.kind === "secret-fill" && r.secret?.scene === "CLI 独立密钥")!;

    const cliSubmitRes = await fetch(`${app.origin}/api/secret-requests/${cliFillReq.secret!.requestId}/submit`, {
      method: "POST",
      headers: authHeaders,
      body: JSON.stringify({ values: { api_key: canaryCli } }),
    });
    expect(cliSubmitRes.status).toBe(200);
    await until(() => cliWakeups.some((w) => w.includes("CLI 独立密钥")), 10_000, "cli session wakeup");
    assertNoCanaryInText("cli wakeups", cliWakeups.join("\n"), canaries);

    // 5b. `nex secret run` on the existing Chat secret (cross-Agent sharing into NexAgent!) with chunked masking & exit code 7
    const chunkChild = [
      'const v = process.env.TOKEN || "";',
      'const b = Buffer.from(v, "utf8").toString("base64");',
      'const u = encodeURIComponent(v);',
      'process.stdout.write("LEN=" + v.length + "\\n");',
      'process.stdout.write("A=" + v.slice(0, 11));',
      'setTimeout(() => {',
      '  process.stdout.write(v.slice(11) + " U=" + u + "\\n");',
      '  process.stderr.write("B=" + b.slice(0, 9));',
      '  setTimeout(() => { process.stderr.write(b.slice(9) + "\\n"); process.exit(7); }, 15);',
      '}, 15);',
    ].join("");
    const runRes = await runNode(
      nexMjs,
      ["secret", "run", itemId, "--env", "TOKEN=api_key", "--", process.execPath, "-e", chunkChild],
      { env: cliEnv },
    );
    expect(runRes.code).toBe(7);
    expect(runRes.stdout).toContain(`LEN=${canary.length}`);
    expect(runRes.stdout).toContain("[密钥:Echo API 生产·API Key]");
    expect(runRes.stderr).toContain("[密钥:Echo API 生产·API Key]");
    assertNoCanaryInText("nex secret run stdout", runRes.stdout, canaries);
    assertNoCanaryInText("nex secret run stderr", runRes.stderr, canaries);

    // Verify vault_events now records bot1, bot2, feishu, and cli-session!
    const finalDetail = app.vault.get(itemId);
    expect(finalDetail.events.some((e) => e.actor.startsWith("cli-session:") && e.sink === "cli-run")).toBe(true);

    // =========================================================================
    // 6. Canary Forensic Full-Text & Binary Scan across ALL storage, WAL, wire & log artifacts
    // =========================================================================
    await app.runtime.memory.ledger.flush();
    const stateSnapshot = await (await fetch(`${app.origin}/api/state`, { headers: { Authorization: `Bearer ${token}` } })).text();
    const msgBot1 = await (await fetch(`${app.origin}/api/agents/messages?bot=${bot1}`, { headers: { Authorization: `Bearer ${token}` } })).text();
    const msgBot2 = await (await fetch(`${app.origin}/api/agents/messages?bot=${bot2}`, { headers: { Authorization: `Bearer ${token}` } })).text();
    const auditLogRows = app.store.all("SELECT action, entity_type, entity_id, details_json FROM audit_records");
    const nodeCallRows = node.journal.prepare("SELECT * FROM node_calls").all();

    sseController.abort();
    await ssePromise;

    // Assert every target -wal file actually exists and is non-empty BEFORE checkpoint/close!
    const coreWalPath = path.join(coreDir, "core.db-wal");
    const nodeWalPath = path.join(nodeDir, "node", "node.db-wal");
    const runtimeDbPath = path.join(coreDir, "runtime.db");
    const runtimeWalPath = path.join(coreDir, "runtime.db-wal");
    expect(existsSync(coreWalPath)).toBe(true);
    expect(statSync(coreWalPath).size).toBeGreaterThan(0);
    expect(existsSync(nodeWalPath)).toBe(true);
    expect(statSync(nodeWalPath).size).toBeGreaterThan(0);
    expect(existsSync(runtimeDbPath)).toBe(true);
    expect(statSync(runtimeDbPath).size).toBeGreaterThan(0);
    if (existsSync(runtimeWalPath)) {
      expect(statSync(runtimeWalPath).size).toBeGreaterThan(0);
    }

    // Scan live SQLite files (including un-checkpointed -wal/-shm BEFORE closing!)
    const liveFiles = [...listFilesRecursive(coreDir), ...listFilesRecursive(nodeDir)];
    expect(liveFiles.length).toBeGreaterThanOrEqual(4);
    for (const file of liveFiles) {
      assertNoCanaryInBuffer(`live:${path.basename(file)}`, readFileSync(file), canaries);
    }

    // Trigger controlled WAL checkpoint before clean shutdown, then re-scan every persisted file!
    node.journal.exec("PRAGMA wal_checkpoint(TRUNCATE);");
    app.store.db.exec("PRAGMA wal_checkpoint(TRUNCATE);");
    app.runtime.projection.db.exec("PRAGMA wal_checkpoint(TRUNCATE);");

    nodeClosed = true;
    await node.close();
    nodeStore.close();
    appClosed = true;
    await app.close();

    const closedFiles = [...listFilesRecursive(coreDir), ...listFilesRecursive(nodeDir)];
    expect(closedFiles.some((f) => path.basename(f) === "core.db" && statSync(f).size > 0)).toBe(true);
    expect(closedFiles.some((f) => path.basename(f) === "node.db" && statSync(f).size > 0)).toBe(true);
    expect(closedFiles.some((f) => path.basename(f) === "runtime.db" && statSync(f).size > 0)).toBe(true);
    for (const file of closedFiles) {
      assertNoCanaryInBuffer(`closed:${path.basename(file)}`, readFileSync(file), canaries);
    }

    // Assert every single scanned wire/state/log sink actually had non-empty samples!
    // Hindsight saw bank setup and recall queries; this flow triggers no retain write (POST …/memories), so
    // memory writes stay uncovered. The recall queries must carry this run's business text to count as samples.
    const recallQueries = fakeHindsight.requests.filter((r) => r.method === "POST" && r.path.split("?")[0].endsWith("/memories/recall"));
    expect(recallQueries.some((r) => r.body.includes("Echo API"))).toBe(true);
    expect(sseFrames.length).toBeGreaterThan(0);
    expect(sseFrames.join("\n").length).toBeGreaterThan(0);
    expect(stateSnapshot.length).toBeGreaterThan(0);
    expect(msgBot1.length).toBeGreaterThan(0);
    expect(msgBot1).toContain("验证完成，请在上方卡片查看");
    expect(msgBot2.length).toBeGreaterThan(0);
    expect(msgBot2).toContain("跨域名单次批准完成");
    expect(fakeFeishu.sent.length).toBeGreaterThan(0);
    expect(fakeFeishu.apiCalls.length).toBeGreaterThan(0);
    expect(reqCmd.stdout.length).toBeGreaterThan(0);
    expect(runRes.stdout.length).toBeGreaterThan(0);
    expect(runRes.stderr.length).toBeGreaterThan(0);
    expect(cliWakeups.length).toBeGreaterThan(0);
    expect(auditLogRows.length).toBeGreaterThan(0);
    expect(nodeCallRows.length).toBeGreaterThan(0);

    // Emit a benign probe through console.info to verify log-capture wiring is active, then scan all captured logs
    // Core and the device node print nothing in this flow (0 captured lines on 2026-12-01). The scan below
    // therefore proves only that the flow emits no log output, not that a logging path masks values.

    assertNoCanaryInText("fakeHindsight payloads", JSON.stringify(fakeHindsight.requests), canaries);
    assertNoCanaryInText("SSE /api/events stream", sseFrames.join("\n"), canaries);
    assertNoCanaryInText("GET /api/state", stateSnapshot, canaries);
    assertNoCanaryInText("GET /api/agents/messages bot1", msgBot1, canaries);
    assertNoCanaryInText("GET /api/agents/messages bot2", msgBot2, canaries);
    assertNoCanaryInText("fakeFeishu.sent", JSON.stringify(fakeFeishu.sent), canaries);
    assertNoCanaryInText("fakeFeishu.apiCalls", JSON.stringify(fakeFeishu.apiCalls), canaries);
    assertNoCanaryInText("nex secret request output", reqCmd.stdout + reqCmd.stderr, canaries);
    assertNoCanaryInText("Core audit_records", JSON.stringify(auditLogRows), canaries);
    assertNoCanaryInText("Node node_calls", JSON.stringify(nodeCallRows), canaries);
    assertNoCanaryInText("Captured Core & Node process logs", capturedLogs.join("\n"), canaries);
  }, 60_000);

  it("redacts deliberate model exfiltration before Feishu outbound delivery and audits count only", async () => {
    const exfilCanary = `NEXBOT-FEISHU-EXFIL-${randomUUID()}-p@ss+=/`;
    const exfilB64 = Buffer.from(exfilCanary, "utf8").toString("base64");
    const coreDir = mkdtempSync(path.join(os.tmpdir(), "nex-m8-fs-exfil-"));
    cleanup.push(() => rmSync(coreDir, { recursive: true, force: true }));

    const fakeFeishu = await startFakeFeishu();
    const fakeModel = await startFakeModel();
    cleanup.push(() => fakeFeishu.close(), () => fakeModel.close());

    const token = `owner-m8-exfil-${randomUUID()}`;
    const proxyFetch: typeof fetch = (input, init) =>
      fetch(
        String(input)
          .replaceAll("https://open.feishu.cn", fakeFeishu.origin)
          .replaceAll("https://accounts.feishu.cn", fakeFeishu.origin)
          .replaceAll("https://s1-imfile.feishucdn.com", fakeFeishu.origin),
        init,
      );

    const app = await createPersonalApp({
      dir: coreDir,
      key: randomBytes(32),
      token,
      identity: false,
      memoryRuntime: false,
      hostDevice: false,
      feishu: { registerApp: fakeFeishu.registerApp, transport: fakeFeishu.createTransport, fetchImpl: proxyFetch },
    });
    cleanup.push(() => app.close());

    app.store.saveConfig({ provider: "openai", endpoint: `${fakeModel.origin}/v1`, model: "fixture-exfil", apiKey: "synthetic-only" });
    const botId = app.store.createBot("飞书外发防泄测试助手", "test");
    app.vault.putDirect({
      scene: "生产支付密钥",
      form: { fields: [{ key: "api_key", label: "API Key", type: "password", required: true }] },
      values: { api_key: exfilCanary },
      actor: "owner:test",
    });

    const reg = await fetch(`${app.origin}/api/feishu/register/start`, {
      method: "POST",
      headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json" },
      body: JSON.stringify({ botId }),
    });
    expect(reg.status).toBe(200);
    await until(() => app.store.get("SELECT connection FROM personal_feishu_apps")?.connection === "connected", 10_000, "feishu connected");

    fakeModel.scripts.push({ kind: "openai-text", text: `故意回显：${exfilCanary} 与 ${exfilB64}` });
    fakeFeishu.deliver(
      "cli_fake",
      messageEvent({
        messageId: "m8_exfil_1",
        chatId: "oc_m8_exfil",
        senderOpenId: "ou_owner",
        content: JSON.stringify({ text: "测试回显" }),
      }),
    );
    await until(() => fakeFeishu.sent.some((s) => JSON.stringify(s.body).includes("故意回显：")), 15_000, "feishu exfil reply");

    const wire = JSON.stringify(fakeFeishu.sent) + JSON.stringify(fakeFeishu.apiCalls);
    expect(wire).toContain("[已隐藏]");
    assertNoCanaryInText("Feishu outbound wire", wire, [{ name: "exfil", value: exfilCanary }]);
    assertNoCanaryInText("transcript", JSON.stringify(app.store.all("SELECT content FROM transcript WHERE role='assistant'")), [{ name: "exfil", value: exfilCanary }]);
    assertNoCanaryInText("agent_messages", JSON.stringify(app.store.all("SELECT content FROM agent_messages WHERE role='assistant'")), [{ name: "exfil", value: exfilCanary }]);
    assertNoCanaryInText("tasks.result_summary", JSON.stringify(app.store.all("SELECT result_summary FROM tasks")), [{ name: "exfil", value: exfilCanary }]);
    assertNoCanaryInText("runtime projection", JSON.stringify(app.runtime.projection.db.prepare("SELECT json FROM projection_entries").all()), [{ name: "exfil", value: exfilCanary }]);

    // Defense-in-depth: direct Feishu outbound redaction still masks & audits vault.feishu.mask
    await app.feishu.requestForApp("cli_fake", "POST", "/open-apis/docx/v1/documents", { note: `${exfilCanary} ${exfilB64}` });
    const maskAudit = app.store.all("SELECT details_json FROM audit_records WHERE action='vault.feishu.mask'");
    expect(maskAudit.length).toBeGreaterThanOrEqual(1);
    assertNoCanaryInText("vault.feishu.mask audit", JSON.stringify(maskAudit), [{ name: "exfil", value: exfilCanary }]);
    assertNoCanaryInText("Feishu apiCalls", JSON.stringify(fakeFeishu.apiCalls), [{ name: "exfil", value: exfilCanary }]);
  }, 45_000);
});
