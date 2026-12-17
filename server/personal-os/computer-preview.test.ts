import { randomBytes } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { createServer } from "node:http";
import os from "node:os";
import path from "node:path";
import { WebSocket } from "ws";
import { afterEach, describe, expect, it } from "vitest";
import {
  COMPUTER_STREAM_PATH,
  PREVIEW_MAX_BUFFERED_BYTES,
  PREVIEW_STEP_HISTORY,
  decodeViewerFrame,
  type ViewerMessage,
} from "../../shared/computer-preview.ts";
import { summarizeComputerCall } from "./agents.ts";
import { createPersonalApp, type AppOptions } from "./index.ts";
import { canonical, hash, id, now } from "./store.ts";
import { startFakeIdentity } from "./testing/fake-identity.ts";
import { createWorkspaceService } from "./workspaces.ts";

const OWNER = "synthetic-preview-owner";
const cleanups: Array<() => Promise<void> | void> = [];
afterEach(async () => {
  for (const fn of cleanups.splice(0).reverse()) await fn();
});

const wait = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
async function until<T>(read: () => T | undefined | null | false, what = "condition", ms = 5_000): Promise<T> {
  const end = Date.now() + ms;
  for (;;) {
    const value = read();
    if (value) return value;
    if (Date.now() > end) throw new Error("Timed out waiting for " + what);
    await wait(10);
  }
}

function tempDir(prefix: string) {
  const root = mkdtempSync(path.join(os.tmpdir(), prefix));
  cleanups.push(() => rmSync(root, { recursive: true, force: true }));
  return root;
}

async function createFixture(previewOpts?: AppOptions["computerPreview"]) {
  const root = tempDir("nex-comp-preview-");
  const app = await createPersonalApp({
    dir: root,
    key: randomBytes(32),
    token: OWNER,
    identity: false,
    memoryRuntime: false,
    hostDevice: false,
    computerPreview: previewOpts,
  });
  cleanups.push(() => app.close());
  const api = async (route: string, data?: unknown, token = OWNER) => {
    const res = await fetch(app.origin + "/api/" + route, {
      headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" },
      ...(data ? { method: "POST", body: JSON.stringify(data) } : {}),
    });
    return { status: res.status, data: await res.json() as Record<string, unknown> };
  };
  const login = async (name: string) => {
    const invite = (await api("clients/invite", { name })).data as { code: string };
    const res = await fetch(app.origin + "/api/client/login", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ code: invite.code, name }),
    });
    return await res.json() as { token: string; sessionId: string };
  };
  return { app, api, login, origin: app.origin };
}

interface FakeDevice {
  id: string;
  ws: WebSocket;
  msgs: Array<Record<string, unknown>>;
  send(msg: unknown): void;
  previewControls(): Array<{ type: "computer.preview"; streamId: string; active: boolean }>;
  close(): void;
}

async function connectDevice(
  origin: string,
  api: (route: string, data?: unknown, token?: string) => Promise<{ data: Record<string, unknown> }>,
  opts: { name: string; token?: string; computer?: boolean; computerPreview?: boolean },
): Promise<FakeDevice> {
  const pair = (await api("devices", { name: opts.name, platform: "macos" }, opts.token)).data as { deviceId: string; token: string };
  const ws = new WebSocket(origin.replace("http:", "ws:") + "/dcp/v1/connect", {
    headers: { Authorization: "Bearer " + pair.token },
  });
  cleanups.push(() => ws.terminate());
  const msgs: Array<Record<string, unknown>> = [];
  ws.on("message", (raw, isBinary) => {
    if (!isBinary) msgs.push(JSON.parse(raw.toString()) as Record<string, unknown>);
  });
  const failed = new Promise<never>((_, reject) => ws.on("error", reject));
  ws.on("open", () => {
    ws.send(JSON.stringify({
      type: "hello",
      policyVersion: 1,
      read: true,
      exec: true,
      computer: opts.computer ?? true,
      ...(opts.computerPreview !== undefined ? { computerPreview: opts.computerPreview } : {}),
      platform: "macos",
      identity: {
        hostname: opts.name,
        supported: ["device.info", "device.read", "device.list", "device.exec", "device.computer"],
      },
    }));
  });
  await Promise.race([until(() => msgs.find((m) => m.type === "bound"), "bound"), failed]);
  return {
    id: String(pair.deviceId),
    ws,
    msgs,
    send: (msg) => ws.send(JSON.stringify(msg)),
    previewControls: () => msgs.filter((m) => m.type === "computer.preview") as Array<{ type: "computer.preview"; streamId: string; active: boolean }>,
    close: () => ws.close(),
  };
}

interface ViewerClient {
  ws: WebSocket;
  msgs: ViewerMessage[];
  bins: Uint8Array[];
  closed: Promise<{ code: number; reason: string }>;
  send(msg: unknown): void;
  sendRaw(data: string | Buffer): void;
  close(): void;
}

interface ViewerConnectOptions {
  taskId?: string;
  bearer?: string;
  cookie?: string;
  origin?: string | null;
  host?: string;
  autoPong?: boolean;
}

function viewerHeaders(origin: string, opts: ViewerConnectOptions) {
  const headers: Record<string, string> = {};
  if (opts.bearer !== undefined) headers.Authorization = "Bearer " + opts.bearer;
  if (opts.cookie !== undefined) headers.Cookie = "nex=" + opts.cookie;
  if (opts.origin !== null && opts.origin !== undefined) headers.Origin = opts.origin;
  if (opts.cookie !== undefined && opts.origin === undefined) headers.Origin = origin;
  if (opts.host !== undefined) headers.Host = opts.host;
  return headers;
}

function viewerUrl(origin: string, taskId?: string) {
  const base = origin.replace("http:", "ws:") + COMPUTER_STREAM_PATH;
  return taskId !== undefined ? `${base}?taskId=${encodeURIComponent(taskId)}` : base;
}

function expectRefused(origin: string, opts: ViewerConnectOptions): Promise<number> {
  const ws = new WebSocket(viewerUrl(origin, opts.taskId), { headers: viewerHeaders(origin, opts) });
  cleanups.push(() => ws.terminate());
  return new Promise((resolve, reject) => {
    ws.on("unexpected-response", (_req, res) => resolve(res.statusCode ?? 0));
    ws.on("open", () => reject(new Error("upgrade should have been refused")));
    ws.on("error", () => undefined);
  });
}

async function connectViewer(origin: string, opts: ViewerConnectOptions): Promise<ViewerClient> {
  const ws = new WebSocket(viewerUrl(origin, opts.taskId), {
    headers: viewerHeaders(origin, opts),
    ...(opts.autoPong === false ? { autoPong: false } : {}),
  });
  cleanups.push(() => ws.terminate());
  const msgs: ViewerMessage[] = [];
  const bins: Uint8Array[] = [];
  const closed = new Promise<{ code: number; reason: string }>((resolve) => {
    ws.on("close", (code, reason) => resolve({ code, reason: reason.toString() }));
  });
  ws.on("message", (raw, isBinary) => {
    if (isBinary) bins.push(new Uint8Array(raw as Buffer));
    else msgs.push(JSON.parse(raw.toString()) as ViewerMessage);
  });
  await new Promise<void>((resolve, reject) => {
    ws.on("open", () => resolve());
    ws.on("error", reject);
    ws.on("unexpected-response", (_req, res) => reject(new Error("refused " + res.statusCode)));
  });
  return {
    ws,
    msgs,
    bins,
    closed,
    send: (msg) => ws.send(JSON.stringify(msg)),
    sendRaw: (data) => ws.send(data),
    close: () => ws.close(),
  };
}

function seedTask(
  app: Awaited<ReturnType<typeof createPersonalApp>>,
  opts: { status?: string; endedAt?: number | null; botName?: string } = {},
) {
  const existingConn = app.store.get("SELECT id FROM model_connections LIMIT 1");
  const connId = existingConn
    ? String(existingConn.id)
    : app.store.saveConnection({
        name: "Test Provider",
        provider: "openai",
        endpoint: "http://127.0.0.1:9999/v1",
        defaultModel: "test-model",
        apiKey: "synthetic-key",
      });
  const botId = app.store.createBot(opts.botName ?? "预览助手");
  const convId = app.store.createConversation(botId, "预览会话");
  const taskId = app.store.accept(convId, "操作电脑", id(), app.store.session);
  const runtimeId = String(app.store.get("SELECT id FROM runtime_sessions WHERE conversation_id=? AND status='active'", convId)!.id);
  const runId = id();
  app.store.insert("task_runs", {
    id: runId,
    task_id: taskId,
    ...app.store.scope(),
    conversation_id: convId,
    bot_id: botId,
    runtime_session_id: runtimeId,
    run_no: 1,
    worker_instance_id: "worker-preview",
    model_connection_id: connId,
    model_connection_version: 1,
    model_id: "test-model",
    status: "active",
    started_at: now(),
  });
  const status = opts.status ?? "running";
  const endedAt = opts.endedAt ?? (["succeeded", "failed", "cancelled"].includes(status) ? now() : null);
  app.store.run("UPDATE tasks SET status=?, ended_at=? WHERE id=?", status, endedAt, taskId);
  return { botId, convId, taskId, runtimeId, runId };
}

function addComputerCall(
  app: Awaited<ReturnType<typeof createPersonalApp>>,
  ctx: { botId: string; convId: string; taskId: string; runtimeId: string; runId: string },
  opts: { deviceId: string; operation?: string; parameters?: Record<string, unknown>; status?: string; createdAt?: number },
) {
  const callId = id();
  const args: Record<string, unknown> = {
    action: "device.computer",
    deviceId: opts.deviceId,
    operation: opts.operation ?? "get_window_state",
    ...(opts.parameters ? { parameters: opts.parameters } : {}),
  };
  const envelope = canonical({
    version: 1,
    callId,
    botId: ctx.botId,
    taskId: ctx.taskId,
    capability: "device.computer",
    targetId: opts.deviceId,
    arguments: args,
  });
  const status = opts.status ?? "executing";
  const resultJson = status === "succeeded" || status === "failed" ? JSON.stringify({ ok: status === "succeeded" }) : null;
  app.store.insert("tool_calls", {
    id: callId,
    task_id: ctx.taskId,
    run_id: ctx.runId,
    ...app.store.scope(),
    conversation_id: ctx.convId,
    bot_id: ctx.botId,
    runtime_session_id: ctx.runtimeId,
    assistant_entry_id: "entry-" + callId,
    provider_tool_call_id: "prov-" + callId,
    tool_name: "device.computer",
    tool_version: "1",
    target_kind: "device",
    target_id: opts.deviceId,
    arguments_json: canonical(args),
    canonical_envelope: envelope,
    argument_hash: hash(envelope),
    status,
    authorization_snapshot_json: JSON.stringify({ policyVersion: 1, localPolicyVersion: 1 }),
    result_json: resultJson,
    result_hash: resultJson ? hash(resultJson) : null,
    created_at: opts.createdAt ?? now(),
  });
  return { callId, args, row: app.store.get("SELECT * FROM tool_calls WHERE id=?", callId)! };
}

describe("computer preview viewer stream", () => {
  it("enforces owner authentication, host/origin checks, stock_ rejection, and per-session limit of 4", async () => {
    const f = await createFixture();
    const client = await f.login("iPhone");
    const ctx = seedTask(f.app);

    // Missing token / bad token / bad origin / bad host
    expect(await expectRefused(f.origin, { taskId: ctx.taskId, origin: f.origin })).toBe(401);
    expect(await expectRefused(f.origin, { taskId: ctx.taskId, bearer: "wrong-token" })).toBe(401);
    expect(await expectRefused(f.origin, { taskId: ctx.taskId, cookie: client.token, origin: "https://evil.example" })).toBe(403);
    expect(await expectRefused(f.origin, { taskId: ctx.taskId, bearer: client.token, host: "evil.example:80" })).toBe(403);
    expect(await expectRefused(f.origin, { taskId: ctx.taskId, cookie: client.token, origin: null })).toBe(403);

    // Native Bearer (no Origin) and browser Cookie (same Origin) both succeed, up to 4 per session
    const v1 = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: client.token });
    const v2 = await connectViewer(f.origin, { taskId: ctx.taskId, cookie: client.token, origin: f.origin });
    const v3 = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: client.token });
    const v4 = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: client.token });
    await until(() => f.app.computerPreview.size === 4, "4 sockets open");

    // 5th socket for the same session is refused with 429
    expect(await expectRefused(f.origin, { taskId: ctx.taskId, bearer: client.token })).toBe(429);

    // Another owner session still has its own quota
    const otherSession = await f.login("iPad");
    const vOther = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: otherSession.token });
    expect(vOther.ws.readyState).toBe(WebSocket.OPEN);

    // Closing one frees a slot for the first session
    v1.close();
    await v1.closed;
    const v5 = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: client.token });
    expect(v5.ws.readyState).toBe(WebSocket.OPEN);

    v2.close(); v3.close(); v4.close(); v5.close(); vOther.close();
  });

  it("rejects stock_ delegated finance sessions at COMPUTER_STREAM_PATH", async () => {
    const provider = await startFakeIdentity();
    cleanups.push(() => provider.close());
    const serviceKey = randomBytes(32).toString("hex");
    const scope = { issuer: provider.origin, subject: "synthetic-other-uid", coreId: "fixture-core", instanceId: "fixture-stock", delegationId: "fixture-binding" };
    const financeServer = createServer((request, response) => {
      void (async () => {
        const url = new URL(request.url!, "http://localhost");
        let raw = "";
        for await (const chunk of request) raw += chunk;
        const data = raw ? JSON.parse(raw) as Record<string, unknown> : {};
        const route = url.pathname.replace("/api/v1/finance/", "");
        const grant = { ...scope, delegationToken: "lease-1", refreshToken: "refresh-1", expiresAt: Date.now() + 900_000 };
        response.writeHead(200, { "Content-Type": "application/json" });
        if (route === "session-exchanges/redeem" && data.code === "verified") response.end(JSON.stringify(grant));
        else if (route === "delegations/verify") response.end(JSON.stringify(grant));
        else if (route === "tools") response.end(JSON.stringify({ tools: [{ name: "call_api", description: "fixture", inputSchema: { type: "object" } }] }));
        else if (route === "history") response.end(JSON.stringify({ messages: [], nextCursor: 0, hasMore: false }));
        else response.end(JSON.stringify({ events: [], nextCursor: 0 }));
      })();
    });
    await new Promise<void>((resolve) => financeServer.listen(0, "127.0.0.1", resolve));
    cleanups.push(() => new Promise<void>((resolve) => { financeServer.close(() => resolve()); financeServer.closeAllConnections(); }));
    const remote = `http://127.0.0.1:${(financeServer.address() as { port: number }).port}`;
    const dir = tempDir("nex-preview-stock-");
    const service = await createWorkspaceService({
      dir,
      key: randomBytes(32),
      token: "synthetic-bootstrap",
      identity: { fixtureOrigin: provider.origin },
      memoryRuntime: false,
      stock: { url: remote, token: serviceKey, coreId: scope.coreId, instanceId: scope.instanceId },
    });
    cleanups.push(() => service.close());

    const res = await fetch(service.origin + "/api/finance/exchange", {
      method: "POST",
      headers: { Authorization: "Bearer " + serviceKey, "Content-Type": "application/json" },
      body: JSON.stringify({ instanceId: scope.instanceId, code: "verified" }),
    });
    expect(res.status).toBe(200);
    const exchanged = await res.json() as { token: string };
    expect(exchanged.token.startsWith("stock_")).toBe(true);
    expect(await expectRefused(service.origin, { taskId: "any-task", bearer: exchanged.token })).toBe(403);
  });

  it("handles not_found, device_offline, and unsupported devices properly", async () => {
    const f = await createFixture();

    // 1. Non-existent task -> state ended not_found & close 1000
    const vMissing = await connectViewer(f.origin, { taskId: "no-such-task", bearer: OWNER });
    const missingClose = await vMissing.closed;
    expect(missingClose.code).toBe(1000);
    expect(vMissing.msgs).toEqual([{ type: "state", taskId: "no-such-task", status: "ended", reason: "not_found" }]);

    // 2. Empty taskId -> not_found
    const vEmpty = await connectViewer(f.origin, { bearer: OWNER });
    expect((await vEmpty.closed).code).toBe(1000);
    expect(vEmpty.msgs[0]).toMatchObject({ type: "state", status: "ended", reason: "not_found" });

    // 3. Offline device -> state ended device_offline & close 1000
    const pairOffline = (await f.api("devices", { name: "OfflineMac", platform: "macos" })).data as { deviceId: string };
    const ctxOffline = seedTask(f.app);
    addComputerCall(f.app, ctxOffline, { deviceId: pairOffline.deviceId });
    const vOffline = await connectViewer(f.origin, { taskId: ctxOffline.taskId, bearer: OWNER });
    const offlineClose = await vOffline.closed;
    expect(offlineClose.code).toBe(1000);
    expect(vOffline.msgs).toEqual([
      { type: "state", taskId: ctxOffline.taskId, status: "ended", reason: "device_offline", deviceId: pairOffline.deviceId, deviceName: "OfflineMac" },
    ]);

    // 4. Online device without computerPreview -> state unsupported, stays open until task ends, never sends active:true
    const legacyDev = await connectDevice(f.origin, f.api, { name: "CuaMac", computer: true, computerPreview: false });
    const ctxUnsup = seedTask(f.app);
    const callUnsup = addComputerCall(f.app, ctxUnsup, { deviceId: legacyDev.id, operation: "launch_app", parameters: { name: "Calculator" } });
    const vUnsup = await connectViewer(f.origin, { taskId: ctxUnsup.taskId, bearer: OWNER });
    await until(() => vUnsup.msgs.length >= 2, "unsupported state and replayed step");
    expect(vUnsup.msgs[0]).toEqual({
      type: "state",
      taskId: ctxUnsup.taskId,
      status: "unsupported",
      deviceId: legacyDev.id,
      deviceName: "CuaMac",
    });
    expect(vUnsup.msgs[1]).toMatchObject({
      type: "step",
      callId: callUnsup.callId,
      text: summarizeComputerCall(callUnsup.args),
      status: "running",
    });
    expect(legacyDev.previewControls()).toHaveLength(0);
    expect(vUnsup.ws.readyState).toBe(WebSocket.OPEN);

    // Finishes when task settles
    f.app.runtime.finishTask(ctxUnsup.taskId, "succeeded", "done");
    expect((await vUnsup.closed).code).toBe(1000);
    expect(vUnsup.msgs.at(-1)).toMatchObject({ type: "state", taskId: ctxUnsup.taskId, status: "ended", reason: "finished" });
  });

  it("manages single stream start, keepalive renewal, and stop across multiple viewers and eligibility states", async () => {
    const f = await createFixture({ keepaliveMs: 60, recheckMs: 50 });
    const dev = await connectDevice(f.origin, f.api, { name: "LiveMac", computer: true, computerPreview: true });
    const ctx = seedTask(f.app, { status: "running" });
    addComputerCall(f.app, ctx, { deviceId: dev.id });

    // Viewer 1 starts stream
    const v1 = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: OWNER });
    const firstStart = await until(() => dev.previewControls().find((c) => c.active === true), "initial active:true");
    const streamId = firstStart.streamId;
    expect(streamId.length).toBeGreaterThan(8);

    // Viewer 2 joins the same task: reuses the SAME stream without opening a second streamId
    const v2 = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: OWNER });
    await until(() => v2.msgs.some((m) => m.type === "state" && m.status === "waiting"), "v2 waiting");
    expect(f.app.computerPreview.activeStreams).toBe(1);

    // Keepalive re-sends active:true with the same streamId
    await until(() => dev.previewControls().filter((c) => c.active === true && c.streamId === streamId).length >= 2, "keepalive renewal");

    // Closing viewer 1 leaves stream running for viewer 2
    v1.close();
    await v1.closed;
    await wait(80);
    expect(dev.previewControls().some((c) => c.active === false)).toBe(false);
    expect(f.app.computerPreview.activeStreams).toBe(1);

    // Closing last viewer stops stream with active:false
    v2.close();
    await v2.closed;
    await until(() => dev.previewControls().some((c) => c.active === false && c.streamId === streamId), "stop active:false");
    expect(f.app.computerPreview.activeStreams).toBe(0);

    // awaiting_approval is eligible to stream; paused is NOT
    f.app.store.run("UPDATE tasks SET status='awaiting_approval' WHERE id=?", ctx.taskId);
    const v3 = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: OWNER });
    const approvalStart = await until(
      () => dev.previewControls().find((c) => c.active === true && c.streamId !== streamId),
      "awaiting_approval start",
    );
    f.app.store.run("UPDATE tasks SET status='paused' WHERE id=?", ctx.taskId);
    await until(() => dev.previewControls().some((c) => c.active === false && c.streamId === approvalStart.streamId), "stop on paused");
    v3.close();
    await v3.closed;
  });

  it("filters frames by callId, encodes binary frames, forwards ticks and paused states, and enforces latest-frame-wins backpressure", async () => {
    const f = await createFixture();
    const dev = await connectDevice(f.origin, f.api, { name: "StreamMac", computer: true, computerPreview: true });
    const ctx1 = seedTask(f.app);
    const ctx2 = seedTask(f.app);
    const call1 = addComputerCall(f.app, ctx1, { deviceId: dev.id });
    const call2 = addComputerCall(f.app, ctx2, { deviceId: dev.id });

    const vFast = await connectViewer(f.origin, { taskId: ctx1.taskId, bearer: OWNER });
    const vSlow = await connectViewer(f.origin, { taskId: ctx1.taskId, bearer: OWNER });
    const start = await until(() => dev.previewControls().find((c) => c.active === true), "stream start");
    const streamId = start.streamId;

    // 1. Frame with foreign task's callId or unknown callId MUST be filtered out
    const foreignBytes = Buffer.from("foreign-frame-data");
    dev.send({
      type: "computer.frame",
      streamId,
      seq: 1,
      callId: call2.callId,
      capturedAt: 1000,
      window: { pid: 1, windowId: 1, app: "SecretApp", title: "Private" },
      width: 320,
      height: 240,
      jpeg: foreignBytes.toString("base64"),
    });
    dev.send({
      type: "computer.frame",
      streamId,
      seq: 2,
      callId: "unknown-call-id",
      capturedAt: 1001,
      window: { pid: 1, windowId: 1, app: "Ghost", title: "None" },
      width: 320,
      height: 240,
      jpeg: foreignBytes.toString("base64"),
    });
    await wait(60);
    expect(vFast.bins).toHaveLength(0);
    expect(vFast.msgs.some((m) => m.type === "state" && m.status === "live")).toBe(false);

    // 2. Valid frame for ctx1 -> state live + binary frame decoded by decodeViewerFrame
    const jpeg1 = Buffer.from([0xff, 0xd8, 0x11, 0x22, 0x33, 0xff, 0xd9]);
    dev.send({
      type: "computer.frame",
      streamId,
      seq: 10,
      callId: call1.callId,
      capturedAt: 1700000001000,
      window: { pid: 77, windowId: 88, app: "Safari", title: "NexBot" },
      width: 960,
      height: 600,
      jpeg: jpeg1.toString("base64"),
    });
    await until(() => vFast.bins.length === 1 && vSlow.bins.length === 1, "first live frame");
    expect(vFast.msgs.find((m) => m.type === "state" && m.status === "live")).toEqual({
      type: "state",
      taskId: ctx1.taskId,
      status: "live",
      deviceId: dev.id,
      deviceName: "StreamMac",
      app: "Safari",
      title: "NexBot",
    });
    const decoded1 = decodeViewerFrame(vFast.bins[0]);
    expect(decoded1).not.toBeNull();
    expect(decoded1!.seq).toBe(10);
    expect(decoded1!.width).toBe(960);
    expect(decoded1!.height).toBe(600);
    expect(decoded1!.capturedAt).toBe(1700000001000);
    expect(Buffer.from(decoded1!.jpeg).equals(jpeg1)).toBe(true);

    // 3. Tick (frame without jpeg) -> { type: "tick", capturedAt }
    dev.send({
      type: "computer.frame",
      streamId,
      seq: 11,
      callId: call1.callId,
      capturedAt: 1700000003000,
      window: { pid: 77, windowId: 88, app: "Safari", title: "NexBot" },
      width: 960,
      height: 600,
    });
    await until(() => vFast.msgs.some((m) => m.type === "tick" && m.capturedAt === 1700000003000), "tick");

    // 4. Backpressure on vSlow only: drop frames while bufferedAmount > PREVIEW_MAX_BUFFERED_BYTES, never queue
    const serverSockets = Array.from(f.app.computerPreview.wss.clients);
    expect(serverSockets).toHaveLength(2);
    // Identify which server socket belongs to vSlow by sending a unique ping/pong or inspecting order (vSlow connected 2nd)
    const slowServerWs = serverSockets[1];
    let fakeBuffered = PREVIEW_MAX_BUFFERED_BYTES + 1;
    Object.defineProperty(slowServerWs, "bufferedAmount", {
      configurable: true,
      get: () => fakeBuffered,
    });

    for (const seq of [12, 13, 14]) {
      dev.send({
        type: "computer.frame",
        streamId,
        seq,
        callId: call1.callId,
        capturedAt: 1700000000000 + seq * 1000,
        window: { pid: 77, windowId: 88, app: "Safari", title: "NexBot" },
        width: 960,
        height: 600,
        jpeg: Buffer.from(`frame-${seq}`).toString("base64"),
      });
    }
    await until(() => vFast.bins.length === 4, "fast viewer got seq 12,13,14");
    expect(vSlow.bins.length).toBe(1); // still only seq 10
    expect(f.app.computerPreview.droppedBackpressureFrames).toBeGreaterThanOrEqual(3);

    // Drain vSlow and send seq 15: vSlow gets ONLY seq 15 (12, 13, 14 were never queued)
    fakeBuffered = 0;
    dev.send({
      type: "computer.frame",
      streamId,
      seq: 15,
      callId: call1.callId,
      capturedAt: 1700000015000,
      window: { pid: 77, windowId: 88, app: "Safari", title: "NexBot" },
      width: 960,
      height: 600,
      jpeg: Buffer.from("frame-15").toString("base64"),
    });
    await until(() => vSlow.bins.length === 2, "slow viewer gets latest seq 15");
    expect(decodeViewerFrame(vSlow.bins[1])?.seq).toBe(15);

    // 5. Paused state (and foreign callId paused ignored)
    dev.send({ type: "computer.preview.paused", streamId, callId: call2.callId, reason: "window_gone" });
    await wait(40);
    expect(vFast.msgs.some((m) => m.type === "state" && m.status === "paused")).toBe(false);

    dev.send({ type: "computer.preview.paused", streamId, callId: call1.callId, reason: "screen_locked" });
    await until(() => vFast.msgs.some((m) => m.type === "state" && m.status === "paused" && m.reason === "screen_locked"), "paused");

    // Late joiner immediately receives current paused state
    const vLate = await connectViewer(f.origin, { taskId: ctx1.taskId, bearer: OWNER });
    await until(() => vLate.msgs.some((m) => m.type === "state" && m.status === "paused" && m.reason === "screen_locked"), "late paused");

    vFast.close(); vSlow.close(); vLate.close();
  });

  it("replays latest PREVIEW_STEP_HISTORY steps on connect and pushes live steps including transition from waiting", async () => {
    const f = await createFixture();
    const dev = await connectDevice(f.origin, f.api, { name: "StepHost", computer: true, computerPreview: true });

    // Part A: replay last 5 of 7 historical steps in chronological order
    const ctxHist = seedTask(f.app);
    const createdCalls = [];
    for (let i = 1; i <= 7; i++) {
      createdCalls.push(addComputerCall(f.app, ctxHist, {
        deviceId: dev.id,
        operation: "click",
        parameters: { x: i * 10, y: i * 20 },
        status: i === 7 ? "executing" : "succeeded",
        createdAt: 10_000 + i * 100,
      }));
    }
    const vHist = await connectViewer(f.origin, { taskId: ctxHist.taskId, bearer: OWNER });
    await until(() => vHist.msgs.filter((m) => m.type === "step").length === PREVIEW_STEP_HISTORY, "5 replayed steps");
    const replayed = vHist.msgs.filter((m): m is Extract<ViewerMessage, { type: "step" }> => m.type === "step");
    expect(replayed.map((s) => s.callId)).toEqual(createdCalls.slice(2).map((c) => c.callId));
    expect(replayed[0]).toMatchObject({ text: summarizeComputerCall(createdCalls[2].args), status: "done" });
    expect(replayed[4]).toMatchObject({ text: summarizeComputerCall(createdCalls[6].args), status: "running" });
    vHist.close();
    await vHist.closed;

    // Part B: viewer connects BEFORE any device.computer call -> starts waiting -> live step arrives & opens stream
    const ctxLive = seedTask(f.app);
    const vLive = await connectViewer(f.origin, { taskId: ctxLive.taskId, bearer: OWNER });
    await until(() => vLive.msgs.some((m) => m.type === "state" && m.status === "waiting"), "initial waiting");
    expect(dev.previewControls().filter((c) => c.active)).toHaveLength(1); // only from ctxHist earlier

    const liveCall = addComputerCall(f.app, ctxLive, {
      deviceId: dev.id,
      operation: "hotkey",
      parameters: { keys: ["cmd", "l"] },
      status: "executing",
    });
    const execPromise = f.app.gateway.execute(liveCall.row, liveCall.args);
    const wire = await until(() => dev.msgs.find((m) => m.type === "call" && m.callId === liveCall.callId), "call sent");
    await until(
      () => vLive.msgs.some((m) => m.type === "step" && m.callId === liveCall.callId && m.status === "running"),
      "live running step",
    );
    await until(() => f.app.computerPreview.activeStreams === 1, "stream started on first computer step");

    const okResult = { text: "pid-events unverifiable", structured: { via: "pid-events", pointer: { x: 0.25, y: 0.5 } }, isError: false };
    dev.send({
      type: "result",
      callId: liveCall.callId,
      argumentHash: wire.argumentHash,
      resultHash: hash(JSON.stringify(okResult)),
      result: okResult,
      failed: false,
    });
    await execPromise;
    await until(
      () => vLive.msgs.some((m) => m.type === "step" && m.callId === liveCall.callId && m.status === "done" && m.text === summarizeComputerCall(liveCall.args)),
      "live done step",
    );
    const liveSteps = vLive.msgs.filter((m): m is Extract<ViewerMessage, { type: "step" }> => m.type === "step" && m.callId === liveCall.callId);
    expect(liveSteps.find((m) => m.status === "running")?.pointer).toBeUndefined();
    expect(liveSteps.find((m) => m.status === "done")?.pointer).toEqual({ x: 0.25, y: 0.5 });
    // A replay rebuilds steps from tool_calls and never carries a pointer.
    const vAgain = await connectViewer(f.origin, { taskId: ctxLive.taskId, bearer: OWNER });
    await until(() => vAgain.msgs.some((m) => m.type === "step" && m.callId === liveCall.callId), "replayed live step");
    expect(vAgain.msgs.some((m) => m.type === "step" && "pointer" in m)).toBe(false);
    vAgain.close();
    await vAgain.closed;
    vLive.close();
    await vLive.closed;
  });

  it("immediately ends stream and sends active:false on cancel, settlement, session revocation, and device disconnect", async () => {
    const f = await createFixture();
    const dev = await connectDevice(f.origin, f.api, { name: "CancelMac", computer: true, computerPreview: true });

    // 1. Task cancel via POST /api/cancel
    const ctxCancel = seedTask(f.app);
    addComputerCall(f.app, ctxCancel, { deviceId: dev.id });
    const vCancel = await connectViewer(f.origin, { taskId: ctxCancel.taskId, bearer: OWNER });
    const start1 = await until(() => dev.previewControls().find((c) => c.active === true), "start 1");
    expect((await f.api("cancel", { taskId: ctxCancel.taskId })).status).toBe(200);
    const cancelClosed = await vCancel.closed;
    expect(cancelClosed.code).toBe(1000);
    expect(vCancel.msgs.at(-1)).toMatchObject({ type: "state", taskId: ctxCancel.taskId, status: "ended", reason: "cancelled" });
    await until(() => dev.previewControls().some((c) => c.active === false && c.streamId === start1.streamId), "active:false on cancel");

    // 2. Task failure
    const ctxFail = seedTask(f.app);
    addComputerCall(f.app, ctxFail, { deviceId: dev.id });
    const vFail = await connectViewer(f.origin, { taskId: ctxFail.taskId, bearer: OWNER });
    const start2 = await until(() => dev.previewControls().find((c) => c.active === true && c.streamId !== start1.streamId), "start 2");
    f.app.runtime.finishTask(ctxFail.taskId, "failed", "boom");
    expect((await vFail.closed).code).toBe(1000);
    expect(vFail.msgs.at(-1)).toMatchObject({ type: "state", taskId: ctxFail.taskId, status: "ended", reason: "failed" });
    await until(() => dev.previewControls().some((c) => c.active === false && c.streamId === start2.streamId), "active:false on fail");

    // 3. Session revocation
    const client = await f.login("RevokedPhone");
    const ctxRevoke = seedTask(f.app);
    addComputerCall(f.app, ctxRevoke, { deviceId: dev.id });
    const vRevoke = await connectViewer(f.origin, { taskId: ctxRevoke.taskId, bearer: client.token });
    const start3 = await until(() => dev.previewControls().find((c) => c.active === true && ![start1.streamId, start2.streamId].includes(c.streamId)), "start 3");
    expect((await f.api("clients/revoke", { sessionId: client.sessionId })).status).toBe(200);
    const revokeClosed = await vRevoke.closed;
    expect(revokeClosed.code).toBe(4401);
    expect(vRevoke.msgs.at(-1)).toMatchObject({ type: "state", taskId: ctxRevoke.taskId, status: "ended", reason: "session_lost" });
    await until(() => dev.previewControls().some((c) => c.active === false && c.streamId === start3.streamId), "active:false on revoke");

    // 4. Device disconnect -> device_offline
    const ctxDrop = seedTask(f.app);
    addComputerCall(f.app, ctxDrop, { deviceId: dev.id });
    const vDrop = await connectViewer(f.origin, { taskId: ctxDrop.taskId, bearer: OWNER });
    await until(() => f.app.computerPreview.activeStreams === 1, "stream active before drop");
    dev.close();
    expect((await vDrop.closed).code).toBe(1000);
    expect(vDrop.msgs.at(-1)).toMatchObject({ type: "state", taskId: ctxDrop.taskId, status: "ended", reason: "device_offline" });
    expect(f.app.computerPreview.activeStreams).toBe(0);
  });

  it("answers ping with pong, closes with 1008 on any other viewer message or binary frame, and enforces WS ping/pong liveness", async () => {
    const f = await createFixture({ pingMs: 40, pongTimeoutMs: 110 });
    const dev = await connectDevice(f.origin, f.api, { name: "RoMac", computer: true, computerPreview: true });
    const ctx = seedTask(f.app);
    addComputerCall(f.app, ctx, { deviceId: dev.id });

    // Valid ping -> pong
    const vPing = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: OWNER });
    vPing.send({ type: "ping" });
    await until(() => vPing.msgs.some((m) => m.type === "pong"), "pong");

    // Illegal JSON command -> 1008, nothing sent to device
    const beforeDeviceMsgs = dev.msgs.length;
    vPing.send({ type: "click", x: 1, y: 2 });
    expect((await vPing.closed).code).toBe(1008);

    // Extra key on ping -> 1008
    const vExtra = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: OWNER });
    vExtra.send({ type: "ping", extra: true });
    expect((await vExtra.closed).code).toBe(1008);

    // Malformed text -> 1008
    const vBadJson = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: OWNER });
    vBadJson.sendRaw("not-json");
    expect((await vBadJson.closed).code).toBe(1008);

    // Binary frame from viewer -> 1008
    const vBin = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: OWNER });
    vBin.sendRaw(Buffer.from([1, 2, 3, 4]));
    expect((await vBin.closed).code).toBe(1008);

    // Device only ever saw computer.preview controls, never viewer input
    expect(dev.msgs.slice(beforeDeviceMsgs).every((m) => m.type === "computer.preview")).toBe(true);

    // Unresponsive viewer is terminated after pongTimeoutMs
    const vSilent = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: OWNER, autoPong: false });
    const silentClosed = await vSilent.closed;
    expect(silentClosed.code).toBe(1006);
  });

  it("routes /api/computer/stream by session token across workspaces and isolates tasks", async () => {
    const root = tempDir("nex-preview-ws-");
    const provider = await startFakeIdentity();
    cleanups.push(() => provider.close());
    const options = {
      dir: root,
      key: randomBytes(32),
      token: "synthetic-bootstrap",
      identity: { fixtureOrigin: provider.origin },
      memoryRuntime: false as const,
    };
    const legacy = await createPersonalApp(options);
    const operator = legacy.store.get("SELECT * FROM user_sessions WHERE id=?", legacy.store.session)!;
    const ownerChallenge = legacy.identity!.start({ account: "owner@example.test", name: "Owner" }, operator);
    const ownerLogin = await legacy.identity!.respond({ ...ownerChallenge, password: " synthetic password " }, operator);
    await legacy.close();

    const service = await createWorkspaceService(options);
    cleanups.push(() => service.close());

    const api = async (route: string, token: string, data?: unknown) => {
      const res = await fetch(service.origin + "/api/" + route, {
        headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" },
        ...(data ? { method: "POST", body: JSON.stringify(data) } : {}),
      });
      return { status: res.status, data: await res.json() as Record<string, unknown> };
    };
    const startOther = await api("auth/start", "", { account: "other@example.test", name: "OtherClient" });
    const otherLogin = (await api("auth/respond", "", { ...startOther.data, password: " synthetic password " })).data as { token: string };
    const tenant = Array.from(service.workspaces.values())[0];

    const devOther = await connectDevice(service.origin, (r, d, t) => api(r, t ?? otherLogin.token, d), {
      name: "OtherMac",
      token: otherLogin.token,
      computer: true,
      computerPreview: true,
    });
    const ctxOther = seedTask(tenant);
    const callOther = addComputerCall(tenant, ctxOther, { deviceId: devOther.id });

    // Primary owner cannot watch tenant's task -> not_found
    const vCross = await connectViewer(service.origin, { taskId: ctxOther.taskId, bearer: ownerLogin.token });
    expect((await vCross.closed).code).toBe(1000);
    expect(vCross.msgs).toEqual([{ type: "state", taskId: ctxOther.taskId, status: "ended", reason: "not_found" }]);

    // Tenant owner routes to tenant workspace and receives live frames
    const vOwn = await connectViewer(service.origin, { taskId: ctxOther.taskId, bearer: otherLogin.token });
    const ctrl = await until(() => devOther.previewControls().find((c) => c.active === true), "tenant stream start");
    const img = Buffer.from([0xff, 0xd8, 0xaa, 0xbb, 0xff, 0xd9]);
    devOther.send({
      type: "computer.frame",
      streamId: ctrl.streamId,
      seq: 1,
      callId: callOther.callId,
      capturedAt: 1700000099000,
      window: { pid: 5, windowId: 6, app: "Notes", title: "Tenant" },
      width: 640,
      height: 480,
      jpeg: img.toString("base64"),
    });
    await until(() => vOwn.bins.length === 1, "tenant live frame");
    expect(decodeViewerFrame(vOwn.bins[0])?.seq).toBe(1);
    vOwn.close();
    await vOwn.closed;
  });

  it("periodic recheck ends viewers when session expires in DB without explicit hook", async () => {
    const f = await createFixture({ recheckMs: 50, reauthMs: 50 });
    const dev = await connectDevice(f.origin, f.api, { name: "RecheckMac", computer: true, computerPreview: true });
    const client = await f.login("ExpiringPhone");
    const ctx = seedTask(f.app);
    addComputerCall(f.app, ctx, { deviceId: dev.id });

    const viewer = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: client.token });
    const ctrl = await until(() => dev.previewControls().find((c) => c.active === true), "stream start");

    // Revoke session directly in DB (bypassing HTTP endpoint hooks) to verify periodic recheck catches it.
    f.app.store.run("UPDATE user_sessions SET revoked_at=? WHERE id=?", now(), client.sessionId);
    const closed = await viewer.closed;
    expect(closed.code).toBe(4401);
    expect(viewer.msgs.at(-1)).toMatchObject({ type: "state", taskId: ctx.taskId, status: "ended", reason: "session_lost" });
    await until(() => dev.previewControls().some((c) => c.active === false && c.streamId === ctrl.streamId), "stop on recheck");
  });

  it("shares one per-device stream across two watched tasks on the same device and keeps streaming until all viewers leave", async () => {
    const f = await createFixture({ keepaliveMs: 60, recheckMs: 50 });
    const dev = await connectDevice(f.origin, f.api, { name: "SharedMac", computer: true, computerPreview: true });
    const taskA = seedTask(f.app, { status: "awaiting_approval", botName: "助手A" });
    const taskB = seedTask(f.app, { status: "running", botName: "助手B" });
    const callA = addComputerCall(f.app, taskA, { deviceId: dev.id });
    const callB = addComputerCall(f.app, taskB, { deviceId: dev.id });

    const vA = await connectViewer(f.origin, { taskId: taskA.taskId, bearer: OWNER });
    const start = await until(() => dev.previewControls().find((c) => c.active === true), "single stream start");
    const streamId = start.streamId;
    await until(() => vA.msgs.some((m) => m.type === "state" && m.status === "waiting"), "vA waiting");

    // Second viewer opens task B on the SAME device: reuses the single device streamId.
    const vB = await connectViewer(f.origin, { taskId: taskB.taskId, bearer: OWNER });
    await until(() => vB.msgs.some((m) => m.type === "state" && m.status === "waiting"), "vB waiting");
    await until(() => dev.previewControls().filter((c) => c.active === true).length >= 2, "keepalive renewal");
    const allStreamIds = new Set(dev.previewControls().map((c) => c.streamId));
    expect(Array.from(allStreamIds)).toEqual([streamId]);
    expect(f.app.computerPreview.activeStreams).toBe(1);
    expect(dev.previewControls().some((c) => c.active === false)).toBe(false);

    // Frame belonging to task B routes only to vB, never to vA.
    const frameB = Buffer.from([0xff, 0xd8, 0x22, 0x33, 0xff, 0xd9]);
    dev.send({
      type: "computer.frame",
      streamId,
      seq: 1,
      callId: callB.callId,
      capturedAt: 1700000010000,
      window: { pid: 10, windowId: 20, app: "Terminal", title: "TaskB" },
      width: 800,
      height: 600,
      jpeg: frameB.toString("base64"),
    });
    await until(() => vB.bins.length === 1, "vB got frame");
    await wait(40);
    expect(vA.bins).toHaveLength(0);
    expect(vA.msgs.some((m) => m.type === "state" && m.status === "live")).toBe(false);

    // Late joiner for task B immediately gets task B's cached frame; late joiner for task A stays waiting.
    const vB2 = await connectViewer(f.origin, { taskId: taskB.taskId, bearer: OWNER });
    await until(() => vB2.bins.length === 1, "vB2 cached frame");
    expect(decodeViewerFrame(vB2.bins[0])?.seq).toBe(1);
    vB2.close();
    await vB2.closed;

    // Unscoped paused (no callId) notifies still-waiting task A without disturbing live task B.
    dev.send({ type: "computer.preview.paused", streamId, reason: "no_window" });
    await until(() => vA.msgs.some((m) => m.type === "state" && m.status === "paused" && m.reason === "no_window"), "vA paused");
    await wait(30);
    expect(vB.msgs.some((m) => m.type === "state" && m.status === "paused")).toBe(false);

    // Scoped paused for task A does not disturb task B either.
    dev.send({ type: "computer.preview.paused", streamId, callId: callA.callId, reason: "window_hidden" });
    await until(() => vA.msgs.some((m) => m.type === "state" && m.status === "paused" && m.reason === "window_hidden"), "vA window_hidden");
    expect(vB.msgs.some((m) => m.type === "state" && m.status === "paused")).toBe(false);

    // Closing task A viewer (and cancelling task A) must NOT stop the shared device stream while task B is watched.
    vA.close();
    await vA.closed;
    f.app.computerPreview.onTaskCancelled(taskA.taskId);
    await wait(80);
    expect(dev.previewControls().some((c) => c.active === false)).toBe(false);
    expect(f.app.computerPreview.activeStreams).toBe(1);

    // Task B keeps receiving frames on the same streamId uninterrupted.
    const frameB2 = Buffer.from([0xff, 0xd8, 0x44, 0x55, 0xff, 0xd9]);
    dev.send({
      type: "computer.frame",
      streamId,
      seq: 2,
      callId: callB.callId,
      capturedAt: 1700000020000,
      window: { pid: 10, windowId: 20, app: "Terminal", title: "TaskB-2" },
      width: 800,
      height: 600,
      jpeg: frameB2.toString("base64"),
    });
    await until(() => vB.bins.length === 2, "vB keeps receiving frames after task A closed");
    expect(decodeViewerFrame(vB.bins[1])?.seq).toBe(2);

    // Closing the final viewer on the device sends active:false once for the shared streamId.
    vB.close();
    await vB.closed;
    await until(() => dev.previewControls().some((c) => c.active === false && c.streamId === streamId), "final active:false");
    expect(f.app.computerPreview.activeStreams).toBe(0);
  });

  it("catches up a backpressured viewer with the cached lastFrame once a subsequent tick arrives", async () => {
    const f = await createFixture();
    const dev = await connectDevice(f.origin, f.api, { name: "CatchupMac", computer: true, computerPreview: true });
    const ctx = seedTask(f.app);
    const call = addComputerCall(f.app, ctx, { deviceId: dev.id });

    const vFast = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: OWNER });
    const vSlow = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: OWNER });
    const start = await until(() => dev.previewControls().find((c) => c.active === true), "stream start");
    const streamId = start.streamId;
    await until(() => vFast.msgs.some((m) => m.type === "state") && vSlow.msgs.some((m) => m.type === "state"), "viewers ready");

    // Put both viewers into paused state first so recovery-after-backpressure is also verified.
    dev.send({ type: "computer.preview.paused", streamId, callId: call.callId, reason: "screen_locked" });
    await until(
      () =>
        vFast.msgs.some((m) => m.type === "state" && m.status === "paused") &&
        vSlow.msgs.some((m) => m.type === "state" && m.status === "paused"),
      "both paused",
    );

    const serverSockets = Array.from(f.app.computerPreview.wss.clients);
    expect(serverSockets).toHaveLength(2);
    const slowServerWs = serverSockets[1];
    let fakeBuffered = PREVIEW_MAX_BUFFERED_BYTES + 1;
    Object.defineProperty(slowServerWs, "bufferedAmount", {
      configurable: true,
      get: () => fakeBuffered,
    });

    // Screen unlocks and emits seq 12; vFast gets it, vSlow drops it due to backpressure.
    const jpeg12 = Buffer.from([0xff, 0xd8, 0x12, 0x34, 0xff, 0xd9]);
    dev.send({
      type: "computer.frame",
      streamId,
      seq: 12,
      callId: call.callId,
      capturedAt: 1700000012000,
      window: { pid: 55, windowId: 66, app: "Safari", title: "Unlocked" },
      width: 960,
      height: 600,
      jpeg: jpeg12.toString("base64"),
    });
    await until(() => vFast.bins.length === 1, "vFast got seq 12");
    await wait(30);
    expect(vSlow.bins).toHaveLength(0);
    expect(vSlow.msgs.some((m) => m.type === "state" && m.status === "live")).toBe(false);

    // Picture becomes idle; backpressure clears on vSlow; device sends an unchanged tick for the same callId.
    fakeBuffered = 0;
    dev.send({
      type: "computer.frame",
      streamId,
      seq: 13,
      callId: call.callId,
      capturedAt: 1700000014000,
      window: { pid: 55, windowId: 66, app: "Safari", title: "Unlocked" },
      width: 960,
      height: 600,
    });
    await until(() => vSlow.bins.length === 1, "vSlow caught up with seq 12 on tick");
    expect(decodeViewerFrame(vSlow.bins[0])?.seq).toBe(12);
    expect(Buffer.from(decodeViewerFrame(vSlow.bins[0])!.jpeg).equals(jpeg12)).toBe(true);
    expect(vSlow.msgs.some((m) => m.type === "state" && m.status === "live" && m.title === "Unlocked")).toBe(true);
    await until(() => vSlow.msgs.some((m) => m.type === "tick" && m.capturedAt === 1700000014000), "vSlow tick");
    await until(() => vFast.msgs.some((m) => m.type === "tick" && m.capturedAt === 1700000014000), "vFast tick");
    // vFast already received seq 12 and must not receive a duplicate binary frame.
    expect(vFast.bins).toHaveLength(1);

    // Another tick does not re-send seq 12 to vSlow either.
    dev.send({
      type: "computer.frame",
      streamId,
      seq: 14,
      callId: call.callId,
      capturedAt: 1700000016000,
      window: { pid: 55, windowId: 66, app: "Safari", title: "Unlocked" },
      width: 960,
      height: 600,
    });
    await until(() => vSlow.msgs.some((m) => m.type === "tick" && m.capturedAt === 1700000016000), "vSlow second tick");
    expect(vSlow.bins).toHaveLength(1);

    vFast.close();
    vSlow.close();
  });

  it("ignores rejected device.computer calls when resolving latestComputerDeviceId", async () => {
    const f = await createFixture();
    const pairOffline = (await f.api("devices", { name: "RejectedMac", platform: "macos" })).data as { deviceId: string };
    const ctx = seedTask(f.app);
    addComputerCall(f.app, ctx, { deviceId: pairOffline.deviceId, status: "rejected" });

    // Rejected call must not bind viewer to RejectedMac (would end with device_offline otherwise).
    const viewer = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: OWNER });
    await until(() => viewer.msgs.some((m) => m.type === "state" && m.status === "waiting"), "viewer stays waiting");
    expect(viewer.msgs[0]).toEqual({ type: "state", taskId: ctx.taskId, status: "waiting" });
    expect(viewer.ws.readyState).toBe(WebSocket.OPEN);
    viewer.close();
    await viewer.closed;
  });

  it("unbinds viewer, stops stream, clears cache and returns to waiting when a task's sole computer call is rejected", async () => {
    const f = await createFixture({ keepaliveMs: 60, recheckMs: 50 });
    const dev = await connectDevice(f.origin, f.api, { name: "RejectStreamMac", computer: true, computerPreview: true });

    // Case 1: Single watched task whose sole awaiting_approval computer call is rejected.
    const ctx = seedTask(f.app, { status: "awaiting_approval" });
    const call = addComputerCall(f.app, ctx, { deviceId: dev.id, status: "awaiting_approval" });

    const viewer = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: OWNER });
    const start = await until(() => dev.previewControls().find((c) => c.active === true), "stream starts on awaiting_approval");
    await until(
      () => viewer.msgs.some((m) => m.type === "state" && m.status === "waiting" && m.deviceId === dev.id),
      "viewer initially bound to device",
    );

    // Send a frame so the task also has cached state and lastSentSeq on the viewer.
    dev.send({
      type: "computer.frame",
      streamId: start.streamId,
      seq: 1,
      callId: call.callId,
      capturedAt: 1700000010000,
      window: { pid: 10, windowId: 20, app: "Safari", title: "BeforeReject" },
      width: 800,
      height: 600,
      jpeg: Buffer.from([0xff, 0xd8, 0x11, 0x22, 0xff, 0xd9]).toString("base64"),
    });
    await until(() => viewer.bins.length === 1, "viewer received frame before rejection");

    // User rejects the sole computer call while the task continues running other tools.
    f.app.store.run("UPDATE tool_calls SET status='rejected' WHERE id=?", call.callId);
    f.app.store.run("UPDATE tasks SET status='running' WHERE id=?", ctx.taskId);

    // Recheck unbinds viewer, stops device stream, and returns viewer to device-less waiting state.
    await until(
      () => dev.previewControls().some((c) => c.active === false && c.streamId === start.streamId),
      "device stream stops after sole computer call is rejected",
    );
    expect(f.app.computerPreview.activeStreams).toBe(0);
    await until(
      () => viewer.msgs.some((m) => m.type === "state" && m.status === "waiting" && m.deviceId === undefined),
      "viewer transitions to unbound waiting",
    );
    const unboundStates = viewer.msgs.filter((m) => m.type === "state" && m.status === "waiting" && m.deviceId === undefined);
    expect(unboundStates).toHaveLength(1);
    expect(unboundStates[0]).toEqual({ type: "state", taskId: ctx.taskId, status: "waiting" });
    expect(viewer.ws.readyState).toBe(WebSocket.OPEN);

    // Subsequent recheck ticks do not spam waiting messages or restart the stream.
    await wait(130);
    expect(viewer.msgs.filter((m) => m.type === "state" && m.status === "waiting" && m.deviceId === undefined)).toHaveLength(1);
    expect(f.app.computerPreview.activeStreams).toBe(0);

    // Case 2: Shared device with task B still running — rejecting task A's sole call unbinds task A without stopping task B's stream.
    const ctxB = seedTask(f.app, { status: "running", botName: "助手B" });
    const callB = addComputerCall(f.app, ctxB, { deviceId: dev.id, status: "executing" });
    const callA2 = addComputerCall(f.app, ctx, { deviceId: dev.id, status: "awaiting_approval" });

    const viewerB = await connectViewer(f.origin, { taskId: ctxB.taskId, bearer: OWNER });
    const sharedStart = await until(
      () => dev.previewControls().find((c) => c.active === true && c.streamId !== start.streamId),
      "shared stream started",
    );
    await until(
      () => viewer.msgs.filter((m) => m.type === "state" && m.deviceId === dev.id).length >= 2,
      "viewer re-binds to device on new call",
    );
    dev.send({
      type: "computer.frame",
      streamId: sharedStart.streamId,
      seq: 1,
      callId: callA2.callId,
      capturedAt: 1700000020000,
      window: { pid: 10, windowId: 20, app: "Safari", title: "TaskA2" },
      width: 800,
      height: 600,
      jpeg: Buffer.from([0xff, 0xd8, 0x33, 0x44, 0xff, 0xd9]).toString("base64"),
    });
    await until(() => viewer.bins.length === 2, "viewer got frame for callA2");

    // Reject callA2: viewer A unbinds to waiting, task A cache is cleared, while shared stream stays active for task B.
    f.app.store.run("UPDATE tool_calls SET status='rejected' WHERE id=?", callA2.callId);
    await until(
      () => viewer.msgs.filter((m) => m.type === "state" && m.status === "waiting" && m.deviceId === undefined).length === 2,
      "viewer A unbound again",
    );
    await wait(80);
    expect(f.app.computerPreview.activeStreams).toBe(1);
    expect(dev.previewControls().some((c) => c.active === false && c.streamId === sharedStart.streamId)).toBe(false);

    // Task B keeps receiving live frames on the shared stream.
    dev.send({
      type: "computer.frame",
      streamId: sharedStart.streamId,
      seq: 2,
      callId: callB.callId,
      capturedAt: 1700000030000,
      window: { pid: 11, windowId: 21, app: "Terminal", title: "TaskB" },
      width: 800,
      height: 600,
      jpeg: Buffer.from([0xff, 0xd8, 0x55, 0x66, 0xff, 0xd9]).toString("base64"),
    });
    await until(() => viewerB.bins.length === 1, "viewer B keeps receiving frames");

    viewer.close();
    viewerB.close();
    await Promise.all([viewer.closed, viewerB.closed]);
  });
});
