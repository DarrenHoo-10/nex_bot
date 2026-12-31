import { existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { createServer, request as httpRequest } from "node:http";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { DeviceCliMessage } from "../../../shared/cli-agents.ts";
import { AGY_UNIFIED_MARKER_FILE, AGY_UNIFIED_TOKEN_FILE, readAgyTokenFile } from "./agy-profile.ts";
import {
  AGY_IDLE_MS,
  AGY_WORKER_IDLE_MS,
  AgyRuntime,
  type AgyHostMemorySample,
} from "./agy.ts";
import { AgyPoolProxy, type AgyPoolRegistration, type AgyPoolSessionProxy } from "./agy-pool.ts";
import { ProxiedProcess, StdioProxyClient, type ProxiedProcessHandlers } from "./stdio-proxy.ts";
import { StdioProxyHost } from "./stdio-proxy-host.ts";
import { ensureStdioProxyToken, resolveStdioProxyPaths } from "./stdio-proxy-protocol.ts";

const GIB = 1024 ** 3;
const SAMPLE_OK: AgyHostMemorySample = { memUsedBytes: 8 * GIB, memTotalBytes: 16 * GIB };
const SAMPLE_HIGH: AgyHostMemorySample = { memUsedBytes: Math.round(14.5 * GIB), memTotalBytes: 16 * GIB };
const SAMPLE_CRITICAL: AgyHostMemorySample = { memUsedBytes: Math.round(15.4 * GIB), memTotalBytes: 16 * GIB };

const cleanups: Array<() => Promise<void> | void> = [];

afterEach(async () => {
  for (const fn of cleanups.splice(0).reverse()) {
    try {
      await fn();
    } catch {
      /* ignore cleanup errors */
    }
  }
});

interface SpawnLogEntry {
  event: string;
  pid: number;
  sessionId?: string;
  profile?: string;
}

function createFakeAgyHarness(prefix: string) {
  const root = mkdtempSync(path.join(os.tmpdir(), prefix));
  cleanups.push(() => rmSync(root, { recursive: true, force: true }));
  const agyDir = path.join(root, "agy-home");
  const workDir = path.join(root, "work");
  mkdirSync(agyDir, { recursive: true });
  mkdirSync(workDir, { recursive: true });
  const eventsLog = path.join(root, "events.jsonl");
  const scriptPath = path.join(root, "fake-agy.mjs");

  writeFileSync(
    scriptPath,
    [
      'import { randomUUID } from "node:crypto";',
      'import { appendFileSync, existsSync, mkdirSync, readFileSync } from "node:fs";',
      'import path from "node:path";',
      'import readline from "node:readline";',
      `const eventsLog = ${JSON.stringify(eventsLog)};`,
      `const agyDir = process.env.ANTIGRAVITY_CLI_CONFIG_DIR || ${JSON.stringify(agyDir)};`,
      "const logEvent = (entry) => appendFileSync(eventsLog, JSON.stringify({ pid: process.pid, ...entry }) + '\\n');",
      "const send = (obj) => process.stdout.write(JSON.stringify({ jsonrpc: '2.0', ...obj }) + '\\n');",
      "const reply = (id, result = {}) => send({ id, result });",
      "const transcriptPath = (sid) => path.join(agyDir, 'brain', sid, '.system_generated', 'logs', 'transcript_full.jsonl');",
      "const recordStep = (sid, step) => {",
      "  const file = transcriptPath(sid);",
      "  mkdirSync(path.dirname(file), { recursive: true });",
      "  appendFileSync(file, JSON.stringify({ step_index: 0, created_at: new Date().toISOString(), ...step }) + '\\n');",
      "};",
      "const pendingPerms = new Map();",
      "const heldTurns = new Map();",
      "let permSeq = 1000;",
      "const configOptions = [",
      "  { id: 'mode', category: 'mode', currentValue: 'default' },",
      "  { id: 'model', category: 'model', currentValue: 'gemini-synthetic' },",
      "];",
      "const finishPrompt = (id, sid, text, reason = 'end_turn') => {",
      "  if (text) {",
      "    send({ method: 'session/update', params: { sessionId: sid, update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text } } } });",
      "    recordStep(sid, { type: 'PLANNER_RESPONSE', status: 'DONE', content: text });",
      "  }",
      "  reply(id, { stopReason: reason });",
      "};",
      "const rl = readline.createInterface({ input: process.stdin });",
      "rl.on('line', (raw) => {",
      "  if (!raw.trim()) return;",
      "  const msg = JSON.parse(raw);",
      "  if (!msg.method) {",
      "    const perm = pendingPerms.get(msg.id);",
      "    if (!perm) return;",
      "    pendingPerms.delete(msg.id);",
      "    const outcome = msg.result?.outcome?.optionId === 'permit' ? 'approved' : 'denied';",
      "    finishPrompt(perm.id, perm.sid, outcome);",
      "    return;",
      "  }",
      "  switch (msg.method) {",
      "    case 'initialize':",
      "      logEvent({ event: 'initialize', profile: agyDir });",
      "      reply(msg.id, { protocolVersion: 1, agentCapabilities: { loadSession: true, sessionCapabilities: { resume: {} } } });",
      "      break;",
      "    case 'session/new': {",
      "      const sid = randomUUID();",
      "      logEvent({ event: 'new', sessionId: sid });",
      "      recordStep(sid, { type: 'SESSION_INIT', content: 'init' });",
      "      reply(msg.id, { sessionId: sid, configOptions });",
      "      break;",
      "    }",
      "    case 'session/resume': {",
      "      const sid = msg.params.sessionId;",
      "      const gateFile = path.join(agyDir, `resume-gate-${sid}`);",
      "      const delayFile = path.join(agyDir, `resume-delay-${sid}`);",
      "      const delayMs = existsSync(delayFile) ? Number(readFileSync(delayFile, 'utf8')) || 0 : 0;",
      "      logEvent({ event: 'resume_begin', sessionId: sid });",
      "      const complete = () => {",
      "        logEvent({ event: 'resume', sessionId: sid });",
      "        reply(msg.id, { configOptions });",
      "      };",
      "      const waitGate = () => {",
      "        if (existsSync(gateFile)) { setTimeout(waitGate, 15); return; }",
      "        if (delayMs > 0) setTimeout(complete, delayMs);",
      "        else complete();",
      "      };",
      "      waitGate();",
      "      break;",
      "    }",
      "    case 'session/set_mode':",
      "    case 'session/set_config_option':",
      "      reply(msg.id, { configOptions });",
      "      break;",
      "    case 'session/prompt': {",
      "      const sid = msg.params.sessionId;",
      "      const text = msg.params.prompt?.[0]?.text ?? '';",
      "      logEvent({ event: 'prompt', sessionId: sid });",
      "      recordStep(sid, { type: 'USER_INPUT', content: text });",
      "      if (text === 'crash') {",
      "        process.exit(42);",
      "      } else if (text === 'hold-turn') {",
      "        heldTurns.set(sid, { id: msg.id, sid });",
      "        send({ method: 'session/update', params: { sessionId: sid, update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: 'working...' } } } });",
      "      } else if (text === 'ask-permission') {",
      "        const reqId = ++permSeq;",
      "        pendingPerms.set(reqId, { id: msg.id, sid });",
      "        send({",
      "          id: reqId,",
      "          method: 'session/request_permission',",
      "          params: {",
      "            sessionId: sid,",
      "            toolCall: { toolCallId: `call-${reqId}`, title: 'Run synthetic tool', rawInput: { cmd: 'echo ok' } },",
      "            options: [",
      "              { optionId: 'permit', kind: 'allow_once' },",
      "              { optionId: 'reject', kind: 'reject_once' },",
      "            ],",
      "          },",
      "        });",
      "      } else {",
      "        finishPrompt(msg.id, sid, `echo:${text}:pid:${process.pid}`);",
      "      }",
      "      break;",
      "    }",
      "    case 'session/cancel': {",
      "      const sid = msg.params.sessionId;",
      "      const held = heldTurns.get(sid);",
      "      if (held) {",
      "        heldTurns.delete(sid);",
      "        finishPrompt(held.id, sid, '', 'cancelled');",
      "      }",
      "      for (const [reqId, perm] of pendingPerms) {",
      "        if (perm.sid !== sid) continue;",
      "        pendingPerms.delete(reqId);",
      "        finishPrompt(perm.id, sid, '', 'cancelled');",
      "      }",
      "      break;",
      "    }",
      "    default:",
      "      if (msg.id !== undefined) send({ id: msg.id, error: { code: -32601, message: 'unsupported' } });",
      "  }",
      "});",
    ].join("\n"),
    "utf8",
  );

  const executable = process.platform === "win32" ? path.join(root, "agy.cmd") : path.join(root, "agy.sh");
  if (process.platform === "win32") {
    // Use an npm-style shim so spawnCli resolves the script without a shell.
    writeFileSync(executable, '@node "%~dp0fake-agy.mjs" %*\r\n', "utf8");
  } else {
    writeFileSync(executable, `#!/bin/sh\nexec "${process.execPath}" "${scriptPath}" "$@"\n`, { encoding: "utf8", mode: 0o700 });
  }

  const readEvents = (): SpawnLogEntry[] => {
    if (!existsSync(eventsLog)) return [];
    return readFileSync(eventsLog, "utf8")
      .trim()
      .split(/\r?\n/)
      .filter(Boolean)
      .map((line) => JSON.parse(line) as SpawnLogEntry);
  };

  return { root, agyDir, workDir, executable, readEvents };
}

async function startProxyHost(dir: string, scopeKey: string) {
  const paths = resolveStdioProxyPaths(dir, scopeKey, process.platform);
  ensureStdioProxyToken(paths);
  const host = new StdioProxyHost({
    endpoint: paths.endpoint,
    tokenPath: paths.tokenPath,
    statePath: paths.statePath,
    scopeKey,
    hostHash: "keepalive-test",
  });
  await host.start();
  cleanups.push(async () => {
    await host.shutdown().catch(() => {});
  });
  return { paths, host };
}

interface FakePoolGateway {
  registration: AgyPoolRegistration;
  heartbeatCount(): number;
  forwardCount(): number;
}

async function createFakePoolGateway(): Promise<FakePoolGateway> {
  let heartbeats = 0;
  let forwards = 0;
  const server = createServer((req, res) => {
    if (req.url === "/gateway/v1/heartbeat") heartbeats += 1;
    if (req.url === "/gateway/v1/forward") forwards += 1;
    req.resume();
    res.writeHead(200, { "content-type": "application/json" });
    res.end(JSON.stringify({ ok: true, machine_id: "test-machine" }));
  });
  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", resolve);
  });
  const address = server.address();
  if (!address || typeof address === "string") throw new Error("fake pool gateway did not bind");
  cleanups.push(() => new Promise<void>((resolve) => server.close(() => resolve())));
  return {
    registration: {
      gatewayUrl: `http://127.0.0.1:${address.port}`,
      machineId: "test-machine",
      machineToken: "test-machine-token",
    },
    heartbeatCount: () => heartbeats,
    forwardCount: () => forwards,
  };
}

async function createLivePoolProxy(gateway: FakePoolGateway, sessionId: string): Promise<AgyPoolProxy & { endpoint: string }> {
  const proxy = new AgyPoolProxy(gateway.registration, sessionId, {
    env: {},
    platform: process.platform,
    proxyEnv: {},
    systemProxy: async () => ({}),
    heartbeatIntervalMs: 20,
    headersTimeoutMs: 1_000,
  });
  const endpoint = await proxy.listen();
  return Object.assign(proxy, { endpoint });
}

async function expectPoolEndpointClosed(endpoint: string): Promise<void> {
  await vi.waitFor(async () => {
    await expect(new Promise<void>((resolve, reject) => {
      const req = httpRequest(endpoint, { headers: { connection: "close" } }, (res) => {
        res.resume();
        res.on("end", () => reject(new Error(`pool endpoint still listening with ${res.statusCode}`)));
      });
      req.on("error", () => resolve());
      req.end();
    })).resolves.toBeUndefined();
  }, { timeout: 2_000 });
}

async function expectPoolEndpointOpen(endpoint: string): Promise<void> {
  const status = await new Promise<number>((resolve, reject) => {
    const req = httpRequest(endpoint, { headers: { connection: "close" } }, (res) => {
      res.resume();
      res.on("end", () => resolve(res.statusCode ?? 0));
    });
    req.on("error", reject);
    req.end();
  });
  expect(status).toBe(200);
}

const HANDOFF_AT = 10_000_000;
const RECLAIM_ID = "00000000-0000-4000-8000-000000000001";

// Use real ACP callbacks but control exactly when buffered output arrives relative to attach.
function syntheticReclaim(
  metadata: Record<string, unknown>,
  replay?: (handlers: ProxiedProcessHandlers) => Promise<void>,
  scopeEpoch?: () => number,
) {
  vi.useFakeTimers({ now: HANDOFF_AT });
  cleanups.push(() => { vi.useRealTimers(); });
  const dir = path.join(os.tmpdir(), "synthetic-agy-reclaim");
  const proxy = new StdioProxyClient({ dir, scopeKey: "test:agy-reclaim" });
  proxy.isConnected = () => true;
  proxy.list = async () => [{
    id: "proc", engine: "agy", pid: 12345, processCreateTime: null,
    exited: false, exitCode: null, signal: null, lastSeq: 0, lastAckSeq: 0, bufferedCount: 0,
    metadata: { sessionId: RECLAIM_ID, ...metadata },
  }];
  proxy.attach = async (summary, handlers) => {
    const proc = new ProxiedProcess(proxy, summary.id, summary.engine, summary.pid, null, summary.metadata, false, 0);
    handlers.onBound?.(proc);
    await replay?.(handlers);
    return proc;
  };
  proxy.ack = () => {};
  proxy.updateMetadata = async () => {};
  const kill = vi.fn<StdioProxyClient["killProc"]>().mockResolvedValue(true);
  proxy.killProc = kill;
  const executable = vi.fn(async (): Promise<string> => { throw new Error("unexpected second writer"); });
  const ended = vi.fn();
  const agy = new AgyRuntime({
    dir, platform: process.platform, env: {}, executable,
    origin: () => "https://core.test", changed: () => {}, emit: () => true, ended,
    stdioProxy: proxy, scopeEpoch, idleMs: 1_000,
    memoryPressure: { sampleMemory: () => SAMPLE_CRITICAL, criticalMinIdleMs: 30_000 },
  });
  cleanups.push(() => agy.close());
  return { agy, proxy, kill, executable, ended };
}

function gate() {
  let release!: () => void;
  const promise = new Promise<void>((resolve) => { release = resolve; });
  return { promise, release };
}

describe("AgyRuntime recovery during commands", () => {
  const row = { nativeId: RECLAIM_ID, cwd: ".", configDir: "" };
  const active = { count: 1, activeTurn: { startedAt: HANDOFF_AT - 1_000, waiting: 1, promptIds: [7] } };
  const response = JSON.stringify({ jsonrpc: "2.0", id: 7, result: { stopReason: "end_turn" } });

  it("retains the pending RPC and accepts the buffered final response once, without resending", async () => {
    const callbacks: ProxiedProcessHandlers[] = [];
    const { agy, proxy, ended, executable, kill } = syntheticReclaim(active, async (handlers) => { callbacks.push(handlers); });
    const writes = vi.spyOn(proxy, "writeLine");
    const attaches = vi.spyOn(proxy, "attach");
    await agy.reclaim();
    callbacks[0]!.onLine("{}", 1);
    callbacks[0]!.onTransportClosed();
    expect([...agy.ownedPids()]).toEqual([12345]);
    expect(ended).not.toHaveBeenCalled();
    await agy.resume(row, {});
    expect(attaches).toHaveBeenCalledTimes(2);
    expect(attaches.mock.calls[1]?.[2]).toBe(1);
    callbacks[0]!.onLine(response, 2);
    callbacks[1]!.onLine(response, 1);
    await Promise.resolve();
    expect(ended).not.toHaveBeenCalled();
    callbacks[1]!.onLine(response, 2);
    callbacks[1]!.onLine(response, 2);
    await Promise.resolve();
    expect(ended).toHaveBeenCalledExactlyOnceWith(RECLAIM_ID, 1, "end", undefined);
    expect(writes).not.toHaveBeenCalled();
    expect(kill).not.toHaveBeenCalled();
    expect(executable).not.toHaveBeenCalled();
  });

  it("coalesces discovery and checks the recovered turn before a non-forced stop", async () => {
    const listing = gate(), attaching = gate(), started = gate();
    const { agy, proxy, kill } = syntheticReclaim(active, async () => {
      started.release();
      await attaching.promise;
    });
    const list = proxy.list;
    proxy.list = vi.fn(async () => { await listing.promise; return list(); });
    const reclaim = agy.reclaim();
    const stopped = expect(agy.stopSession(RECLAIM_ID, false)).rejects.toMatchObject({ code: "busy" });
    listing.release();
    await started.promise;
    expect(kill).not.toHaveBeenCalled();
    attaching.release();
    await Promise.all([reclaim, stopped]);
    expect(proxy.list).toHaveBeenCalledTimes(1);
    expect(kill).not.toHaveBeenCalled();
    expect(await agy.stopSession(RECLAIM_ID, true)).toBe(true);
    expect(kill).toHaveBeenCalledTimes(1);
  });

  it("blocks send and resume on failed attach, then retries discovery on the next command", async () => {
    const attaching = gate(), started = gate();
    const { agy, proxy, executable, kill } = syntheticReclaim({});
    const attach = vi.spyOn(proxy, "attach").mockImplementationOnce(async () => {
      started.release();
      await attaching.promise;
      throw new Error("lost attach");
    });
    const reclaim = agy.reclaim();
    const send = expect(agy.send(RECLAIM_ID, "message")).rejects.toMatchObject({ code: "busy" });
    const resume = expect(agy.resume(row, {})).rejects.toMatchObject({ code: "busy" });
    await started.promise;
    attaching.release();
    await Promise.all([reclaim, send, resume]);
    expect(attach).toHaveBeenCalledTimes(1);
    expect(executable).not.toHaveBeenCalled();
    expect(kill).not.toHaveBeenCalled();
    await agy.resume(row, {});
    expect(attach).toHaveBeenCalledTimes(2);
    expect([...agy.ownedPids()]).toEqual([12345]);
  });

  it("does not wait for replay on another session", async () => {
    const other = gate(), started = gate();
    const { agy, proxy, kill } = syntheticReclaim({});
    const [first] = await proxy.list();
    proxy.list = async () => [first!, {
      ...first!, id: "other", pid: 54321, metadata: { sessionId: "00000000-0000-4000-8000-000000000002" },
    }];
    const attach = proxy.attach;
    proxy.attach = async (summary, ...args) => {
      if (summary.id === "other") {
        started.release();
        await other.promise;
      }
      return attach(summary, ...args);
    };
    const reclaim = agy.reclaim();
    await started.promise;
    try {
      expect(await agy.stopSession(RECLAIM_ID)).toBe(true);
      expect(kill).toHaveBeenCalledExactlyOnceWith("proc", 750);
    } finally {
      other.release();
      await reclaim;
    }
  });

  it("discards late replay and a waiting command after a scope change", async () => {
    let epoch = 1;
    const attaching = gate(), started = gate();
    const { agy, kill, ended, executable } = syntheticReclaim(active, async (handlers) => {
      started.release();
      await attaching.promise;
      handlers.onLine(response, 1);
    }, () => epoch);
    const reclaim = agy.reclaim();
    const stop = expect(agy.stopSession(RECLAIM_ID)).rejects.toMatchObject({ code: "paused" });
    await started.promise;
    agy.clearRequestsForScopeSwitch();
    epoch++;
    attaching.release();
    await Promise.all([reclaim, stop]);
    expect(agy.hasManagedSession(RECLAIM_ID)).toBe(false);
    expect(ended).not.toHaveBeenCalled();
    expect(kill).not.toHaveBeenCalled();
    expect(executable).not.toHaveBeenCalled();
  });

  it("terminates a legacy account-pool process instead of taking it over", async () => {
    const updates: Array<Record<string, unknown>> = [];
    const { agy, proxy, kill, executable } = syntheticReclaim({ accountId: "pool-account", usesPool: true, isWorker: true });
    proxy.updateMetadata = async (_procId, metadata) => { updates.push(metadata); };

    await agy.reclaim();

    expect(kill).toHaveBeenCalledExactlyOnceWith("proc", 500);
    expect(updates).toEqual([]);
    expect(agy.hasManagedSession(RECLAIM_ID)).toBe(false);
    expect(executable).not.toHaveBeenCalled();
  });
});

describe("AgyRuntime idle retirement across proxy handoff", () => {
  it.each(["idle", "memory_pressure"])("keeps an empty session fenced after a failed %s close", async (reason) => {
    const { agy, kill, executable } = syntheticReclaim({
      idleSince: reason === "idle" ? HANDOFF_AT : HANDOFF_AT - 60_000,
    });
    kill.mockResolvedValue(false);
    await agy.reclaim();
    if (reason === "idle") await vi.advanceTimersByTimeAsync(1_000);
    else expect(await agy.checkMemoryPressure()).toEqual([]);

    expect(kill).toHaveBeenCalledTimes(1);
    expect(agy.hasManagedSession(RECLAIM_ID)).toBe(true);
    expect([...agy.ownedPids()]).toEqual([12345]);
    await expect(agy.send(RECLAIM_ID, "follow-up")).rejects.toThrow("仍在退出");
    await expect(agy.resume({ nativeId: RECLAIM_ID, cwd: ".", configDir: "" }, { permissions: "ask" }))
      .rejects.toThrow("仍在退出");
    expect(executable).not.toHaveBeenCalled();
  });

  it.each(["before", "after"])("counts idle time from a long turn ending %s attach resolves", async (order) => {
    let finish!: () => Promise<void>;
    const startedAt = HANDOFF_AT - 2 * AGY_IDLE_MS;
    const { agy, ended, kill } = syntheticReclaim({
      lastActivityAt: startedAt, count: 1, activeTurn: { startedAt, promptIds: [7] },
    }, async (handlers) => {
      finish = async () => {
        handlers.onLine(JSON.stringify({ jsonrpc: "2.0", id: 7, result: { stopReason: "end_turn" } }), 1);
        await Promise.resolve(); // Settle the prompt at HANDOFF_AT, then let 250 ms of idle time elapse.
        await vi.advanceTimersByTimeAsync(250);
      };
      if (order === "before") await finish();
    });
    await agy.reclaim();
    if (order === "after") {
      expect(ended).not.toHaveBeenCalled();
      await finish();
    }
    expect(ended).toHaveBeenCalledExactlyOnceWith(RECLAIM_ID, 1, "end", undefined);
    expect(agy.rows()[0]?.lastActivityAt).toBe(HANDOFF_AT);
    expect(await agy.checkMemoryPressure()).toEqual([]);
    await vi.advanceTimersByTimeAsync(749);
    expect(kill).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(1);
    expect(kill).toHaveBeenCalledTimes(1);
    expect(agy.ownedPids().size).toBe(0);
  });

  it.each([
    { idleSince: HANDOFF_AT - 600, lastActivityAt: HANDOFF_AT - 800 },
    { lastActivityAt: HANDOFF_AT - 600 },
  ])("preserves the remaining keepalive of an idle session with metadata %j", async (metadata) => {
    const { agy, kill } = syntheticReclaim(metadata);
    await agy.reclaim();
    await vi.advanceTimersByTimeAsync(399);
    expect(kill).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(1);
    expect(kill).toHaveBeenCalledTimes(1);
    expect(agy.hasManagedSession(RECLAIM_ID)).toBe(false);
  });
});

describe("AGY team worker storage", () => {
  const team = { runId: "run-1", workerName: "agy-1", role: "worker" } as const;

  it("separates pool and direct workers sharing a single AGY login directory", async () => {
    const h = createFakeAgyHarness("agy-worker-shared-login-");
    const gateway = await createFakePoolGateway();
    const agy = new AgyRuntime({
      dir: h.agyDir, dataDir: h.root, platform: process.platform,
      env: { ...process.env, ANTIGRAVITY_CLI_CONFIG_DIR: h.agyDir },
      workerProfiles: () => ["direct", "pooled"].map(accountId => ({ dir: h.agyDir, accountId, identity: accountId })),
      poolProxy: async () => createLivePoolProxy(gateway, "isolated-pool-worker"),
      writers: async () => ({ sessions: new Set(), unknown: false }),
      executable: async () => h.executable, memoryPressure: false,
      origin: () => "", changed: () => {}, emit: () => true, ended: () => {},
    });
    agy.enable();
    cleanups.push(() => agy.close());
    const direct = { dir: h.agyDir, builtIn: true, accountId: "direct" };
    const pooled = { dir: h.agyDir, builtIn: false, accountId: "pooled", usesPool: true };
    const first = await agy.start(h.workDir, {}, team, direct);
    const second = await agy.start(h.workDir, {}, team, pooled);
    const directDir = agy.rows().find(r => r.nativeId === first)!.configDir;
    const pooledRow = agy.rows().find(r => r.nativeId === second)!;
    expect(agy.workerAccountId(directDir)).toBe("direct");
    expect(agy.workerAccountId(pooledRow.configDir)).toBe("pooled");
    expect(pooledRow.configDir).not.toBe(directDir);
    expect(pooledRow.workerSpace).toBe(true);
    await agy.stopSession(second);
    await expect(agy.resume(pooledRow, {}, direct)).rejects.toMatchObject({ code: "conflict" });
  });

  it("uses the verified account for login and a disposable ACP profile for persistent worker history", async () => {
    const h = createFakeAgyHarness("agy-worker-history-");
    const account = path.join(h.root, "account", "antigravity-cli");
    const target = { dir: account, builtIn: false, accountId: "account" };
    mkdirSync(account, { recursive: true });
    const settings = path.join(account, "settings.json");
    writeFileSync(settings, '{"model":"fixture"}', { mode: 0o600 });
    writeFileSync(path.join(account, AGY_UNIFIED_TOKEN_FILE), '{"fixture":1}');
    writeFileSync(path.join(account, AGY_UNIFIED_MARKER_FILE), "");
    const verified = vi.fn(async (_dir: string, _id?: string) => {});
    const canConnect = vi.fn(), ended = vi.fn();
    const teamEnv = vi.fn(async (_id: string, _worker?: boolean) => ({}));
    const open = (identity = "account-v1") => {
      const agy = new AgyRuntime({
        dir: h.agyDir, dataDir: h.root, platform: process.platform,
        env: { ...process.env, ANTIGRAVITY_CLI_CONFIG_DIR: h.agyDir, AGY_UNIFIED_LOGIN: "1" },
        workerProfiles: () => [{ dir: account, accountId: "account", identity }],
        verifyIsolatedDir: verified, assertCanConnectDir: canConnect, teamEnv,
        writers: async () => ({ sessions: new Set(), unknown: false }),
        executable: async () => h.executable, memoryPressure: false,
        origin: () => "", changed: () => {}, emit: () => true, ended,
      });
      agy.setExtraDirs([account]);
      agy.enable();
      cleanups.push(() => agy.close());
      return agy;
    };
    const agy = open();
    const id = await agy.start(h.workDir, {}, team, target);
    const row = agy.rows()[0];
    expect(row.workerSpace).toBe(true);
    expect(row.configDir.startsWith(path.join(h.root, "workers", "agy") + path.sep)).toBe(true);
    expect(agy.workerAccountDir(row.configDir)).toBe(account);
    expect(agy.workerAccountDir(account)).toBeUndefined();
    expect(agy.hasActiveSessionForDir(account)).toBe(true);
    expect(canConnect).toHaveBeenCalledWith(account);
    expect(verified.mock.calls.every(([dir, ref]) => dir === account && ref === "account")).toBe(true);
    expect(verified).toHaveBeenCalled();
    const profile = h.readEvents().find(e => e.event === "initialize")!.profile!;
    expect(realpathSync(path.join(profile, "brain"))).toBe(realpathSync(path.join(row.configDir, "brain")));
    expect((await readAgyTokenFile(profile, { AGY_UNIFIED_LOGIN: "1" }))?.unified).toBe(true);
    expect(existsSync(path.join(row.configDir, AGY_UNIFIED_TOKEN_FILE))).toBe(false);
    expect(existsSync(path.join(row.configDir, AGY_UNIFIED_MARKER_FILE))).toBe(false);
    expect(readFileSync(path.join(profile, "settings.json"), "utf8")).toBe(readFileSync(settings, "utf8"));
    writeFileSync(path.join(profile, "settings.json"), "{}");
    await agy.send(id, "worker task");
    await vi.waitFor(() => expect(ended).toHaveBeenCalledTimes(1));
    await agy.close();
    expect(existsSync(profile)).toBe(false);
    expect(existsSync(path.join(account, "brain"))).toBe(false);
    expect(readFileSync(settings, "utf8")).toBe('{"model":"fixture"}');

    const replaced = open("account-v2");
    await replaced.scan();
    expect(replaced.rows()).toHaveLength(0);
    await expect(replaced.resume(row, {}, target)).rejects.toMatchObject({ code: "conflict" });
    const next = open();
    await next.scan();
    expect(next.rows()[0]).toMatchObject({ nativeId: id, workerSpace: true, configDir: row.configDir });
    expect(next.rows()[0].transcript).toContain(id);
    await expect(next.resume(row, {}, { dir: h.agyDir, builtIn: true })).rejects.toMatchObject({ code: "conflict" });
    teamEnv.mockClear();
    await next.resume(row, {}, target);
    expect(teamEnv).toHaveBeenCalledWith(id, true);
    await next.archiveSession(id, row.configDir, true);
    expect(next.rows()[0]).toMatchObject({ workerSpace: true, archived: true });
    expect(existsSync(path.join(account, "annotations"))).toBe(false);
    await next.deleteSession(id, row.configDir);
    expect(next.rows()).toHaveLength(0);
    expect(existsSync(path.join(row.configDir, "brain", id))).toBe(false);
  });

  it("keeps ordinary and existing sessions in place and refuses a redirected worker root", async () => {
    const h = createFakeAgyHarness("agy-worker-legacy-");
    const agy = new AgyRuntime({
      dir: h.agyDir, dataDir: h.root, platform: process.platform,
      env: { ...process.env, ANTIGRAVITY_CLI_CONFIG_DIR: h.agyDir },
      writers: async () => ({ sessions: new Set(), unknown: false }), isWorker: () => true,
      executable: async () => h.executable, memoryPressure: false,
      origin: () => "", changed: () => {}, emit: () => true, ended: () => {},
    });
    agy.enable();
    cleanups.push(() => agy.close());
    const original = await agy.start(h.workDir, {});
    const row = agy.rows()[0];
    await agy.stopSession(original);
    await agy.resume(row, {});
    expect(agy.rows()[0].workerSpace).toBeUndefined();
    expect(agy.rows()[0].configDir).toBe(h.agyDir);
    expect(existsSync(path.join(h.root, "workers"))).toBe(false);
    const worker = await agy.start(h.workDir, {}, team);
    const workerRow = agy.rows().find(r => r.nativeId === worker)!;
    expect(workerRow.workerSpace).toBe(true);
    expect(agy.workerAccountDir(workerRow.configDir)).toBe(h.agyDir);
    await agy.stopSession(worker);
    const child = path.join(workerRow.configDir, "annotations");
    rmSync(child, { recursive: true });
    symlinkSync(h.agyDir, child, process.platform === "win32" ? "junction" : "dir");
    await expect(agy.start(h.workDir, {}, team)).rejects.toMatchObject({ code: "conflict" });
    await expect(agy.archiveSession(worker, workerRow.configDir, true)).rejects.toMatchObject({ code: "conflict" });
  });
});

describe("AgyRuntime 60-minute keepalive & low-overhead memory pressure reclamation", () => {
  it("defaults normal and worker keepalive to 60 minutes, keeps follow-up sends warm, and resumes seamlessly after idle expiry", async () => {
    expect(AGY_IDLE_MS).toBe(60 * 60_000);
    expect(AGY_WORKER_IDLE_MS).toBe(60 * 60_000);

    const h = createFakeAgyHarness("agy-keepalive-basic-");
    const ended: Array<{ id: string; turn: number; reason: string }> = [];
    const agy = new AgyRuntime({
      dir: h.agyDir,
      platform: process.platform,
      env: { ...process.env, ANTIGRAVITY_CLI_CONFIG_DIR: h.agyDir },
      writers: async () => ({ sessions: new Set(), unknown: false }),
      executable: async () => h.executable,
      origin: () => "https://core.test",
      changed: () => {},
      emit: () => true,
      ended: (id, turn, reason) => ended.push({ id, turn, reason }),
      idleMs: 250,
      memoryPressure: false,
    });
    agy.enable();
    cleanups.push(() => agy.close());

    const sid = await agy.start(h.workDir, { permissions: "full" });
    await agy.send(sid, "first");
    await vi.waitFor(() => expect(ended).toHaveLength(1));
    const pidAfterFirst = [...agy.ownedPids()][0];
    expect(pidAfterFirst).toBeTypeOf("number");

    // Second send before idle expiry reuses the exact same warm ACP child process (no cold resume).
    await agy.send(sid, "second");
    await vi.waitFor(() => expect(ended).toHaveLength(2));
    expect([...agy.ownedPids()]).toEqual([pidAfterFirst]);
    expect(h.readEvents().filter((e) => e.event === "resume" && e.sessionId === sid)).toHaveLength(0);

    // After idle timeout elapses, the idle process is retired cleanly while the session remains continuable.
    await vi.waitFor(() => expect(agy.ownedPids().size).toBe(0), { timeout: 4_000 });
    expect(agy.hasManagedSession(sid)).toBe(true);

    // Follow-up send transparently respawns and resumes via ACP.
    await agy.send(sid, "after-retire");
    await vi.waitFor(() => expect(ended).toHaveLength(3));
    expect(h.readEvents().filter((e) => e.event === "resume" && e.sessionId === sid)).toHaveLength(1);
    expect([...agy.ownedPids()][0]).not.toBe(pidAfterFirst);
  });

  it("does not retain a direct ACP when the child fails before initialization", async () => {
    const h = createFakeAgyHarness("agy-keepalive-spawn-error-");
    const agy = new AgyRuntime({
      dir: h.agyDir,
      platform: process.platform,
      env: { ...process.env, ANTIGRAVITY_CLI_CONFIG_DIR: h.agyDir },
      writers: async () => ({ sessions: new Set(), unknown: false }),
      executable: async () => path.join(h.root, "missing-agy-executable"),
      origin: () => "https://core.test",
      changed: () => {},
      emit: () => true,
      ended: () => {},
      memoryPressure: false,
    });
    agy.enable();
    cleanups.push(() => agy.close());

    await expect(agy.start(h.workDir, { permissions: "full" })).rejects.toThrow();
    expect(agy.ownedPids().size).toBe(0);
  });

  it("keeps pool ACP local, closes its proxy at idle expiry, and cold-resumes on the next send", async () => {
    const h = createFakeAgyHarness("agy-keepalive-pool-");
    const gateway = await createFakePoolGateway();
    const scopeKey = "test:scope:agy-keepalive-pool";
    await startProxyHost(h.root, scopeKey);
    const client = new StdioProxyClient({ dir: h.root, scopeKey, platform: process.platform });
    cleanups.push(() => client.detach());
    expect(await client.connectIfRunning()).toBe(true);

    const proxies: Array<AgyPoolProxy & { endpoint: string }> = [];
    const poolProxy = vi.fn(async (): Promise<AgyPoolSessionProxy> => {
      const proxy = await createLivePoolProxy(gateway, `pool-session-${proxies.length}`);
      proxies.push(proxy);
      return proxy;
    });
    const ended: string[] = [];
    const agy = new AgyRuntime({
      dir: h.agyDir,
      platform: process.platform,
      env: { ...process.env, ANTIGRAVITY_CLI_CONFIG_DIR: h.agyDir },
      writers: async () => ({ sessions: new Set(), unknown: false }),
      executable: async () => h.executable,
      origin: () => "https://core.test",
      changed: () => {},
      emit: () => true,
      ended: (id) => ended.push(id),
      stdioProxy: client,
      poolProxy,
      idleMs: 250,
      memoryPressure: false,
    });
    agy.enable();
    cleanups.push(() => agy.close());

    const target = { dir: h.agyDir, builtIn: false, accountId: "pool-account", usesPool: true };
    const sid = await agy.start(h.workDir, { permissions: "full" }, undefined, target);
    expect(await client.list("agy")).toEqual([]);
    await agy.send(sid, "first");
    await vi.waitFor(() => expect(ended).toEqual([sid]));
    expect(proxies).toHaveLength(1);
    await vi.waitFor(() => expect(gateway.heartbeatCount()).toBeGreaterThan(0));
    await expectPoolEndpointOpen(proxies[0]!.endpoint);
    expect(agy.canSurviveHandoff(sid)).toBe(false);

    await vi.waitFor(() => expect(agy.ownedPids().size).toBe(0), { timeout: 4_000 });
    const heartbeatsAfterIdle = gateway.heartbeatCount();
    await expectPoolEndpointClosed(proxies[0]!.endpoint);
    await new Promise((resolve) => setTimeout(resolve, 60));
    expect(gateway.heartbeatCount()).toBe(heartbeatsAfterIdle);
    await agy.send(sid, "after-idle");
    await vi.waitFor(() => expect(ended).toEqual([sid, sid]));
    expect(proxies).toHaveLength(2);
    await expectPoolEndpointClosed(proxies[0]!.endpoint);
    await expectPoolEndpointOpen(proxies[1]!.endpoint);
    await agy.close();
    await expectPoolEndpointClosed(proxies[1]!.endpoint);
  });

  it("closes the pool proxy after an unexpected ACP exit and cold-resumes on the next send", async () => {
    const h = createFakeAgyHarness("agy-keepalive-pool-crash-");
    const gateway = await createFakePoolGateway();
    const proxies: Array<AgyPoolProxy & { endpoint: string }> = [];
    const poolProxy = vi.fn(async (): Promise<AgyPoolSessionProxy> => {
      const proxy = await createLivePoolProxy(gateway, `pool-session-${proxies.length}`);
      proxies.push(proxy);
      return proxy;
    });
    const ended: string[] = [];
    const agy = new AgyRuntime({
      dir: h.agyDir,
      platform: process.platform,
      env: { ...process.env, ANTIGRAVITY_CLI_CONFIG_DIR: h.agyDir },
      writers: async () => ({ sessions: new Set(), unknown: false }),
      executable: async () => h.executable,
      origin: () => "https://core.test",
      changed: () => {},
      emit: () => true,
      ended: (id) => ended.push(id),
      poolProxy,
      idleMs: 10_000,
      memoryPressure: false,
    });
    agy.enable();
    cleanups.push(() => agy.close());

    const sid = await agy.start(
      h.workDir,
      { permissions: "full" },
      undefined,
      { dir: h.agyDir, builtIn: false, accountId: "pool-account", usesPool: true },
    );
    await agy.send(sid, "crash");
    await vi.waitFor(() => expect(ended).toEqual([sid]));
    await vi.waitFor(() => expect(proxies).toHaveLength(1));
    expect(agy.ownedPids().size).toBe(0);
    await expectPoolEndpointClosed(proxies[0]!.endpoint);

    await agy.send(sid, "after-crash");
    await vi.waitFor(() => expect(ended).toEqual([sid, sid]));
    expect(proxies).toHaveLength(2);
    await expectPoolEndpointOpen(proxies[1]!.endpoint);
  });

  it("closes a pool proxy when scope changes during startup", async () => {
    const h = createFakeAgyHarness("agy-keepalive-pool-scope-");
    const gateway = await createFakePoolGateway();
    let epoch = 1;
    const gateState = gate();
    const proxies: Array<AgyPoolProxy & { endpoint: string }> = [];
    const poolProxy = vi.fn(async (): Promise<AgyPoolSessionProxy> => {
      const proxy = await createLivePoolProxy(gateway, `pool-session-${proxies.length}`);
      proxies.push(proxy);
      await gateState.promise;
      return proxy;
    });
    const agy = new AgyRuntime({
      dir: h.agyDir,
      platform: process.platform,
      env: { ...process.env, ANTIGRAVITY_CLI_CONFIG_DIR: h.agyDir },
      writers: async () => ({ sessions: new Set(), unknown: false }),
      executable: async () => h.executable,
      origin: () => "https://core.test",
      changed: () => {},
      emit: () => true,
      ended: () => {},
      poolProxy,
      scopeEpoch: () => epoch,
      memoryPressure: false,
    });
    agy.enable();
    cleanups.push(() => agy.close());

    const starting = agy.start(
      h.workDir,
      { permissions: "full" },
      undefined,
      { dir: h.agyDir, builtIn: false, accountId: "pool-account", usesPool: true },
    );
    await vi.waitFor(() => expect(poolProxy).toHaveBeenCalledOnce());
    agy.clearRequestsForScopeSwitch();
    epoch += 1;
    gateState.release();

    await expect(starting).rejects.toMatchObject({ code: "paused" });
    await expectPoolEndpointClosed(proxies[0]!.endpoint);
    expect(agy.ownedPids().size).toBe(0);

    const sid = await agy.start(
      h.workDir,
      { permissions: "full" },
      undefined,
      { dir: h.agyDir, builtIn: false, accountId: "pool-account", usesPool: true },
    );
    agy.clearRequestsForScopeSwitch();
    epoch += 1;
    await vi.waitFor(() => expect(proxies).toHaveLength(2));
    await expectPoolEndpointClosed(proxies[1]!.endpoint);
    expect(agy.hasManagedSession(sid)).toBe(false);
  });

  it("closes the real pool port during memory eviction and cold-resumes on a fresh port", async () => {
    const h = createFakeAgyHarness("agy-keepalive-pool-memory-");
    const gateway = await createFakePoolGateway();
    let clock = 100_000;
    const proxies: Array<AgyPoolProxy & { endpoint: string }> = [];
    const poolProxy = vi.fn(async (): Promise<AgyPoolSessionProxy> => {
      const proxy = await createLivePoolProxy(gateway, `pool-session-${proxies.length}`);
      proxies.push(proxy);
      return proxy;
    });
    const ended: string[] = [];
    const agy = new AgyRuntime({
      dir: h.agyDir,
      platform: process.platform,
      env: { ...process.env, ANTIGRAVITY_CLI_CONFIG_DIR: h.agyDir },
      writers: async () => ({ sessions: new Set(), unknown: false }),
      executable: async () => h.executable,
      origin: () => "https://core.test",
      changed: () => {},
      emit: () => true,
      now: () => clock,
      ended: (id) => ended.push(id),
      poolProxy,
      memoryPressure: {
        sampleMemory: () => ({ ...SAMPLE_CRITICAL, sampledAt: clock }),
        evictCooldownMs: 0,
        criticalMinIdleMs: 1,
      },
    });
    agy.enable();
    cleanups.push(() => agy.close());

    const target = { dir: h.agyDir, builtIn: false, accountId: "pool-account", usesPool: true };
    const sid = await agy.start(h.workDir, { permissions: "full" }, undefined, target);
    await agy.send(sid, "first");
    await vi.waitFor(() => expect(ended).toEqual([sid]));
    await expectPoolEndpointOpen(proxies[0]!.endpoint);

    clock += 100;
    expect(await agy.checkMemoryPressure()).toEqual([sid]);
    await vi.waitFor(() => expect(agy.ownedPids().size).toBe(0));
    await expectPoolEndpointClosed(proxies[0]!.endpoint);

    await agy.send(sid, "after-memory-pressure");
    await vi.waitFor(() => expect(ended).toEqual([sid, sid]));
    expect(proxies).toHaveLength(2);
    await expectPoolEndpointOpen(proxies[1]!.endpoint);
    await expectPoolEndpointClosed(proxies[0]!.endpoint);
  });

  it("detaches a pool ACP during hot update and resumes through a new port", async () => {
    const h = createFakeAgyHarness("agy-keepalive-pool-handoff-");
    const gateway = await createFakePoolGateway();
    const proxies: Array<AgyPoolProxy & { endpoint: string }> = [];
    const poolProxy = vi.fn(async (): Promise<AgyPoolSessionProxy> => {
      const proxy = await createLivePoolProxy(gateway, `pool-session-${proxies.length}`);
      proxies.push(proxy);
      return proxy;
    });
    const ended: string[] = [];
    const makeRuntime = () => {
      const agy = new AgyRuntime({
        dir: h.agyDir,
        platform: process.platform,
        env: { ...process.env, ANTIGRAVITY_CLI_CONFIG_DIR: h.agyDir },
        writers: async () => ({ sessions: new Set(), unknown: false }),
        executable: async () => h.executable,
        origin: () => "https://core.test",
        changed: () => {},
        emit: () => true,
        ended: (id) => ended.push(id),
        poolProxy,
        memoryPressure: false,
      });
      agy.enable();
      cleanups.push(() => agy.close());
      return agy;
    };

    const first = makeRuntime();
    const target = { dir: h.agyDir, builtIn: false, accountId: "pool-account", usesPool: true };
    const sid = await first.start(h.workDir, { permissions: "full" }, undefined, target);
    await first.send(sid, "before-handoff");
    await vi.waitFor(() => expect(ended).toEqual([sid]));
    const oldEndpoint = proxies[0]!.endpoint;
    await first.detachForHandoff();
    await expectPoolEndpointClosed(oldEndpoint);

    const second = makeRuntime();
    await second.resume({ nativeId: sid, cwd: h.workDir, configDir: h.agyDir }, {}, target);
    expect(proxies).toHaveLength(2);
    await expectPoolEndpointOpen(proxies[1]!.endpoint);
    await second.send(sid, "after-handoff");
    await vi.waitFor(() => expect(ended).toEqual([sid, sid]));
    await expectPoolEndpointClosed(oldEndpoint);
  });

  it("closes a real pool port when startup is cancelled and when resume changes scope", async () => {
    const h = createFakeAgyHarness("agy-keepalive-pool-cancel-");
    const gateway = await createFakePoolGateway();
    const startupGate = gate();
    const proxies: Array<AgyPoolProxy & { endpoint: string }> = [];
    const poolProxy = vi.fn(async (): Promise<AgyPoolSessionProxy> => {
      const proxy = await createLivePoolProxy(gateway, `pool-session-${proxies.length}`);
      proxies.push(proxy);
      if (proxies.length === 1) await startupGate.promise;
      return proxy;
    });
    const agy = new AgyRuntime({
      dir: h.agyDir,
      platform: process.platform,
      env: { ...process.env, ANTIGRAVITY_CLI_CONFIG_DIR: h.agyDir },
      writers: async () => ({ sessions: new Set(), unknown: false }),
      executable: async () => h.executable,
      origin: () => "https://core.test",
      changed: () => {},
      emit: () => true,
      ended: () => {},
      poolProxy,
      idleMs: 25,
      memoryPressure: false,
    });
    agy.enable();
    cleanups.push(() => agy.close());

    const starting = agy.start(
      h.workDir,
      { permissions: "full" },
      undefined,
      { dir: h.agyDir, builtIn: false, accountId: "pool-account", usesPool: true },
    );
    await vi.waitFor(() => expect(proxies).toHaveLength(1));
    await agy.close();
    startupGate.release();
    await expect(starting).rejects.toMatchObject({ code: "paused" });
    await expectPoolEndpointClosed(proxies[0]!.endpoint);

    let epoch = 1;
    const resumeGate = gate();
    let blockResume = false;
    const resumedEnded: string[] = [];
    const resumeProxy = vi.fn(async (): Promise<AgyPoolSessionProxy> => {
      const proxy = await createLivePoolProxy(gateway, `resume-session-${proxies.length}`);
      proxies.push(proxy);
      if (blockResume) await resumeGate.promise;
      return proxy;
    });
    const resumedRuntime = new AgyRuntime({
      dir: h.agyDir,
      platform: process.platform,
      env: { ...process.env, ANTIGRAVITY_CLI_CONFIG_DIR: h.agyDir },
      writers: async () => ({ sessions: new Set(), unknown: false }),
      executable: async () => h.executable,
      origin: () => "https://core.test",
      changed: () => {},
      emit: () => true,
      ended: (id) => resumedEnded.push(id),
      poolProxy: resumeProxy,
      scopeEpoch: () => epoch,
      memoryPressure: {
        sampleMemory: () => ({ ...SAMPLE_CRITICAL, sampledAt: Date.now() }),
        evictCooldownMs: 0,
        criticalMinIdleMs: 0,
      },
    });
    resumedRuntime.enable();
    cleanups.push(() => resumedRuntime.close());
    const target = { dir: h.agyDir, builtIn: false, accountId: "pool-account", usesPool: true };
    const sid = await resumedRuntime.start(h.workDir, { permissions: "full" }, undefined, target);
    await vi.waitFor(() => expect(resumedRuntime.ownedPids().size).toBe(1));
    await resumedRuntime.send(sid, "prime-before-resume");
    await vi.waitFor(() => expect(resumedEnded).toEqual([sid]));
    expect(await resumedRuntime.checkMemoryPressure()).toEqual([sid]);
    await vi.waitFor(() => expect(resumedRuntime.ownedPids().size).toBe(0));
    blockResume = true;
    const resuming = resumedRuntime.resume(
      { nativeId: sid, cwd: h.workDir, configDir: h.agyDir },
      { model: "gemini-synthetic" },
      target,
    );
    await vi.waitFor(() => expect(resumeProxy).toHaveBeenCalledTimes(2));
    await expectPoolEndpointOpen(proxies[2]!.endpoint);
    resumedRuntime.clearRequestsForScopeSwitch();
    epoch += 1;
    resumeGate.release();
    await expect(resuming).rejects.toMatchObject({ code: "paused" });
    await expectPoolEndpointClosed(proxies[2]!.endpoint);
  });

  it("keeps two recent conversations under high pressure, releases idle sessions under critical pressure and resumes on send", async () => {
    const h = createFakeAgyHarness("agy-keepalive-lru-");
    let clock = 100_000;
    let currentSample: AgyHostMemorySample = SAMPLE_OK;
    const sampleMemory = vi.fn(() => ({ ...currentSample, sampledAt: clock }));
    const evictedEvents: Array<{ sessionId: string; level: string }> = [];
    const ended: string[] = [];

    const agy = new AgyRuntime({
      dir: h.agyDir,
      platform: process.platform,
      env: { ...process.env, ANTIGRAVITY_CLI_CONFIG_DIR: h.agyDir },
      writers: async () => ({ sessions: new Set(), unknown: false }),
      executable: async () => h.executable,
      origin: () => "https://core.test",
      changed: () => {},
      emit: () => true,
      now: () => clock,
      ended: (id) => ended.push(id),
      memoryPressure: {
        sampleMemory,
        evictCooldownMs: 15_000,
        highMinIdleMs: 5 * 60_000,
        criticalMinIdleMs: 30_000,
        highMaxEvictPerSweep: 1,
        criticalMaxEvictPerSweep: 2,
        onEvicted: ({ sessionId, level }) => evictedEvents.push({ sessionId, level }),
      },
    });
    agy.enable();
    cleanups.push(() => agy.close());

    // Start 3 sessions with staggered completion timestamps: S1 (oldest), S2 (middle), S3 (newest).
    const s1 = await agy.start(h.workDir, { permissions: "full" });
    await agy.send(s1, "turn-s1");
    await vi.waitFor(() => expect(ended.filter((id) => id === s1)).toHaveLength(1));

    clock += 10 * 60_000;
    const s2 = await agy.start(h.workDir, { permissions: "full" });
    await agy.send(s2, "turn-s2");
    await vi.waitFor(() => expect(ended.filter((id) => id === s2)).toHaveLength(1));

    clock += 8 * 60_000;
    const s3 = await agy.start(h.workDir, { permissions: "full" });
    await agy.send(s3, "turn-s3");
    await vi.waitFor(() => expect(ended.filter((id) => id === s3)).toHaveLength(1));

    // Now: S1 idle 20m, S2 idle 10m, S3 idle 2m.
    clock += 2 * 60_000;
    expect(agy.ownedPids().size).toBe(3);

    // Under "none", nothing is evicted.
    currentSample = SAMPLE_OK;
    expect(await agy.checkMemoryPressure()).toEqual([]);
    expect(agy.ownedPids().size).toBe(3);

    // Under "high" pressure, evicts ONLY the oldest eligible (>=5m) session: S1.
    currentSample = SAMPLE_HIGH;
    expect(await agy.checkMemoryPressure()).toEqual([s1]);
    await vi.waitFor(() => expect(agy.ownedPids().size).toBe(2));

    // Cooldown prevents immediate burst eviction of S2.
    clock += 5_000;
    expect(await agy.checkMemoryPressure()).toEqual([]);
    expect(agy.ownedPids().size).toBe(2);

    // Both remaining sessions are protected even beyond the five-minute floor.
    clock += 6 * 60_000;
    expect(await agy.checkMemoryPressure()).toEqual([]);
    expect(agy.ownedPids().size).toBe(2);

    currentSample = SAMPLE_CRITICAL;
    expect(await agy.checkMemoryPressure()).toEqual([s2, s3]);
    await vi.waitFor(() => expect(agy.ownedPids().size).toBe(0));
    expect(evictedEvents).toEqual([
      { sessionId: s1, level: "high" },
      { sessionId: s2, level: "critical" },
      { sessionId: s3, level: "critical" },
    ]);

    // Sending again to evicted S1 transparently resumes on a fresh ACP process.
    await agy.send(s1, "resume-after-evict");
    await vi.waitFor(() => expect(ended.filter((id) => id === s1)).toHaveLength(2));
    expect(h.readEvents().filter((e) => e.event === "resume" && e.sessionId === s1)).toHaveLength(1);
  });

  it("reclaims a completed idle worker and resumes the same worker on its next assignment", async () => {
    const h = createFakeAgyHarness("agy-keepalive-worker-");
    let clock = 1_000_000;
    const completed: string[] = [];
    const diagnostics: string[] = [];
    const agy = new AgyRuntime({
      dataDir: h.root,
      dir: h.agyDir, platform: process.platform,
      env: { ...process.env, ANTIGRAVITY_CLI_CONFIG_DIR: h.agyDir },
      writers: async () => ({ sessions: new Set(), unknown: false }),
      executable: async () => h.executable, origin: () => "https://core.test",
      changed: () => {}, emit: () => true, now: () => clock,
      ended: id => completed.push(id),
      onLifecycle: event => diagnostics.push(event),
      memoryPressure: { sampleMemory: () => ({ ...SAMPLE_HIGH, sampledAt: clock }) },
    });
    agy.enable();
    cleanups.push(() => agy.close());
    const worker = await agy.start(h.workDir, { permissions: "full" }, { runId: "run-2", workerName: "agy-2", role: "worker" });
    await agy.send(worker, "first-assignment");
    await vi.waitFor(() => expect(completed).toEqual([worker]));
    clock += 6 * 60_000;
    expect(await agy.checkMemoryPressure()).toEqual([worker]);
    expect(agy.ownedPids().size).toBe(0);
    expect(agy.hasManagedSession(worker)).toBe(true);
    await agy.send(worker, "followup-assignment");
    await vi.waitFor(() => expect(completed).toEqual([worker, worker]));
    expect(h.readEvents().filter(e => e.event === "resume" && e.sessionId === worker)).toHaveLength(1);
    expect(diagnostics.some(e => e.includes("retire reason=memory_pressure worker=true"))).toBe(true);
    expect(diagnostics.some(e => e.includes("resume worker=true"))).toBe(true);
    expect(diagnostics.join(" ")).not.toContain(worker);
    expect(diagnostics.join(" ")).not.toContain("assignment");
  });

  it("never evicts active turns, pending approvals, starting/resuming sessions, or workers waiting for their first task", async () => {
    const h = createFakeAgyHarness("agy-keepalive-protect-");
    let clock = 1_000_000;
    const dynamicWorkers = new Set<string>();
    const emitted: DeviceCliMessage[] = [];
    const ended: string[] = [];

    const agy = new AgyRuntime({
      dataDir: h.root,
      dir: h.agyDir,
      platform: process.platform,
      env: { ...process.env, ANTIGRAVITY_CLI_CONFIG_DIR: h.agyDir },
      writers: async () => ({ sessions: new Set(), unknown: false }),
      executable: async () => h.executable,
      origin: () => "https://core.test",
      changed: () => {},
      emit: (m) => {
        emitted.push(m);
        return true;
      },
      linked: () => false, // Also verifies offline-deferred pending approvals remain protected.
      now: () => clock,
      isWorker: (id) => dynamicWorkers.has(id),
      ended: (id) => ended.push(id),
      memoryPressure: {
        sampleMemory: () => ({ ...SAMPLE_CRITICAL, sampledAt: clock }),
        evictCooldownMs: 0,
        highMinIdleMs: 5 * 60_000,
        criticalMinIdleMs: 30_000,
      },
    });
    agy.enable();
    cleanups.push(() => agy.close());

    // 1. Explicit worker (started with team meta).
    const teamWorker = await agy.start(h.workDir, { permissions: "full" }, { runId: "run-1", workerName: "agy-1", role: "worker" });
    // 2. Dynamically promoted worker (via options.isWorker).
    const dynamicWorker = await agy.start(h.workDir, { permissions: "full" });
    dynamicWorkers.add(dynamicWorker);
    // 3. Active running turn promoted to a worker.
    const activeSid = await agy.start(h.workDir, { permissions: "full" });
    dynamicWorkers.add(activeSid);
    await agy.send(activeSid, "hold-turn");
    // 4. Pending approval card (offline-deferred).
    const pendingSid = await agy.start(h.workDir, { permissions: "ask" });
    await agy.send(pendingSid, "ask-permission");
    await vi.waitFor(() => expect(agy.pendingRequestCount).toBe(1));
    // 5. Session that is mid-resume (delayed session/resume response).
    const resumingSid = await agy.start(h.workDir, { permissions: "full" });
    await agy.send(resumingSid, "prime");
    await vi.waitFor(() => expect(ended.filter((id) => id === resumingSid)).toHaveLength(1));

    await expect(agy.stopSession(activeSid, false)).rejects.toMatchObject({ code: "busy" });
    await expect(agy.stopSession(pendingSid, false)).rejects.toMatchObject({ code: "busy" });
    // Retire resumingSid first so we can trigger a slow resume on it.
    clock += 45 * 60_000;
    expect(await agy.checkMemoryPressure()).toEqual([resumingSid]);
    await vi.waitFor(() => expect(agy.ownedPids().size).toBe(4));

    // Hold resumingSid's session/resume behind a deterministic gate file while checking memory pressure.
    const gateFile = path.join(h.agyDir, `resume-gate-${resumingSid}`);
    writeFileSync(gateFile, "hold", "utf8");
    const resumingPromise = agy.resume(
      { nativeId: resumingSid, cwd: h.workDir, configDir: h.agyDir },
      { model: "gemini-synthetic" },
    );
    await vi.waitFor(() =>
      expect(h.readEvents().some((e) => e.event === "resume_begin" && e.sessionId === resumingSid)).toBe(true),
    );

    // Even if clock advances while resume is in flight, ALL FIVE protected sessions survive!
    clock += 10 * 60_000;
    expect(await agy.checkMemoryPressure()).toEqual([]);
    rmSync(gateFile, { force: true });
    await resumingPromise;
    expect(agy.ownedPids().size).toBe(5);
    expect(agy.hasManagedSession(teamWorker)).toBe(true);
    expect(agy.hasManagedSession(dynamicWorker)).toBe(true);
    expect(agy.pendingRequestCount).toBe(1);
    expect(emitted).toHaveLength(0);
  });

  it("aborts eviction cleanly if a session becomes active while async memory sampling is in flight", async () => {
    const h = createFakeAgyHarness("agy-keepalive-race-");
    let clock = 500_000;
    let resolveSample: ((sample: AgyHostMemorySample) => void) | undefined;
    const ended: string[] = [];

    const agy = new AgyRuntime({
      dir: h.agyDir,
      platform: process.platform,
      env: { ...process.env, ANTIGRAVITY_CLI_CONFIG_DIR: h.agyDir },
      writers: async () => ({ sessions: new Set(), unknown: false }),
      executable: async () => h.executable,
      origin: () => "https://core.test",
      changed: () => {},
      emit: () => true,
      now: () => clock,
      ended: (id) => ended.push(id),
      memoryPressure: {
        sampleMemory: () => new Promise<AgyHostMemorySample>((resolve) => {
          resolveSample = resolve;
        }),
        evictCooldownMs: 0,
        criticalMinIdleMs: 30_000,
      },
    });
    agy.enable();
    cleanups.push(() => agy.close());

    const sid = await agy.start(h.workDir, { permissions: "full" });
    await agy.send(sid, "prime");
    await vi.waitFor(() => expect(ended).toEqual([sid]));
    const originalPid = [...agy.ownedPids()][0];

    clock += 10 * 60_000;
    const checkPromise = agy.checkMemoryPressure();
    await vi.waitFor(() => expect(resolveSample).toBeDefined());

    // User sends a new message BEFORE the async memory sample resolves!
    await agy.send(sid, "hold-turn");

    // Now the async sample resolves as critical -> must NOT kill the now-active session.
    resolveSample!({ ...SAMPLE_CRITICAL, sampledAt: clock });
    expect(await checkPromise).toEqual([]);
    expect([...agy.ownedPids()]).toEqual([originalPid]);

    await agy.interrupt(sid);
    await vi.waitFor(() => expect(ended).toHaveLength(2));
  });

  it("reuses pushed host telemetry without spawning fallback probes, ignores stale pre-eviction samples, and stops probing when no idle sessions remain", async () => {
    const h = createFakeAgyHarness("agy-keepalive-telemetry-");
    let clock = 2_000_000;
    const fallbackSampler = vi.fn(() => ({ ...SAMPLE_CRITICAL, sampledAt: clock }));
    const ended: string[] = [];

    const agy = new AgyRuntime({
      dir: h.agyDir,
      platform: process.platform,
      env: { ...process.env, ANTIGRAVITY_CLI_CONFIG_DIR: h.agyDir },
      writers: async () => ({ sessions: new Set(), unknown: false }),
      executable: async () => h.executable,
      origin: () => "https://core.test",
      changed: () => {},
      emit: () => true,
      now: () => clock,
      ended: (id) => ended.push(id),
      memoryPressure: {
        sampleMemory: fallbackSampler,
        criticalMaxEvictPerSweep: 1,
        evictCooldownMs: 10_000,
        highMinIdleMs: 5 * 60_000,
        criticalMinIdleMs: 30_000,
      },
    });
    agy.enable();
    cleanups.push(() => agy.close());

    // With 0 sessions, checkMemoryPressure performs zero fallback probes.
    expect(await agy.checkMemoryPressure()).toEqual([]);
    expect(fallbackSampler).not.toHaveBeenCalled();

    // Report fresh "none" telemetry before spawning s2 so even the spawn check reuses it without fallback probes.
    const s1 = await agy.start(h.workDir, { permissions: "full" });
    clock += 60_000;
    agy.reportHostMemory({ ...SAMPLE_OK, sampledAt: clock });
    const s2 = await agy.start(h.workDir, { permissions: "full" });
    clock += 6 * 60_000;

    // Fresh "none" telemetry from DeviceNode is reused with zero fallback probes.
    agy.reportHostMemory({ ...SAMPLE_OK, sampledAt: clock });
    expect(await agy.checkMemoryPressure()).toEqual([]);
    expect(fallbackSampler).not.toHaveBeenCalled();
    expect(agy.ownedPids().size).toBe(2);

    // Critical pressure allows reclaiming the oldest of the two warm sessions.
    const criticalAt = clock + 1000;
    clock = criticalAt;
    agy.reportHostMemory({ ...SAMPLE_CRITICAL, sampledAt: criticalAt });
    await vi.waitFor(() => {
      expect(agy.ownedPids().size).toBe(1);
      expect(agy.hasManagedSession(s1)).toBe(false);
    });
    expect(fallbackSampler).not.toHaveBeenCalled();

    // Re-reporting the same pre-eviction timestamp must NOT evict S2.
    clock += 20_000;
    agy.reportHostMemory({ ...SAMPLE_CRITICAL, sampledAt: criticalAt });
    expect(agy.ownedPids().size).toBe(1);
    expect(agy.hasManagedSession(s2)).toBe(true);

    // Stopping S2 leaves 0 idle sessions -> checkMemoryPressure does zero probes.
    await agy.stopSession(s2);
    expect(await agy.checkMemoryPressure()).toEqual([]);
    expect(fallbackSampler).not.toHaveBeenCalled();
  });

  it("cancels in-flight memory checks and timers safely on close() and detachForHandoff()", async () => {
    const h = createFakeAgyHarness("agy-keepalive-dispose-");
    let clock = 3_000_000;
    let resolveSample: ((sample: AgyHostMemorySample) => void) | undefined;

    const agy = new AgyRuntime({
      dir: h.agyDir,
      platform: process.platform,
      env: { ...process.env, ANTIGRAVITY_CLI_CONFIG_DIR: h.agyDir },
      writers: async () => ({ sessions: new Set(), unknown: false }),
      executable: async () => h.executable,
      origin: () => "https://core.test",
      changed: () => {},
      emit: () => true,
      now: () => clock,
      ended: () => {},
      memoryPressure: {
        sampleMemory: () => new Promise<AgyHostMemorySample>((resolve) => {
          resolveSample = resolve;
        }),
        evictCooldownMs: 0,
        criticalMinIdleMs: 30_000,
      },
    });
    agy.enable();

    await agy.start(h.workDir, { permissions: "full" });
    clock += 10 * 60_000;
    const pendingCheck = agy.checkMemoryPressure();
    await vi.waitFor(() => expect(resolveSample).toBeDefined());

    await agy.close();
    resolveSample!({ ...SAMPLE_CRITICAL, sampledAt: clock });
    expect(await pendingCheck).toEqual([]);
    expect(agy.ownedPids().size).toBe(0);

    // Post-dispose calls are clean no-ops.
    agy.reportHostMemory({ ...SAMPLE_CRITICAL, sampledAt: clock + 1000 });
    expect(await agy.checkMemoryPressure()).toEqual([]);
  });

  it("preserves LRU order across hot-update handoff/reclaim and recovers cleanly from stdio-proxy disconnect/reconnect", async () => {
    const h = createFakeAgyHarness("agy-keepalive-proxy-");
    const scopeKey = "test:scope:agy-keepalive-proxy";
    await startProxyHost(h.root, scopeKey);

    let clock = 4_000_000;
    const ended1: string[] = [];
    const client1 = new StdioProxyClient({ dir: h.root, scopeKey, platform: process.platform });
    cleanups.push(() => client1.detach());
    expect(await client1.connectIfRunning()).toBe(true);

    const agy1 = new AgyRuntime({
      dir: h.agyDir,
      platform: process.platform,
      env: { ...process.env, ANTIGRAVITY_CLI_CONFIG_DIR: h.agyDir },
      writers: async () => ({ sessions: new Set(), unknown: false }),
      executable: async () => h.executable,
      origin: () => "https://core.test",
      changed: () => {},
      emit: () => true,
      now: () => clock,
      ended: (id) => ended1.push(id),
      stdioProxy: client1,
      memoryPressure: {
        sampleMemory: () => ({ ...SAMPLE_OK, sampledAt: clock }),
        evictCooldownMs: 0,
        highMinIdleMs: 5 * 60_000,
        criticalMinIdleMs: 30_000,
      },
    });
    agy1.enable();
    cleanups.push(() => agy1.close());

    const older = await agy1.start(h.workDir, { permissions: "full" });
    await agy1.send(older, "older-msg");
    await vi.waitFor(() => expect(ended1).toEqual([older]));

    clock += 10 * 60_000;
    const newer = await agy1.start(h.workDir, { permissions: "full" });
    await agy1.send(newer, "newer-msg");
    await vi.waitFor(() => expect(ended1).toEqual([older, newer]));

    // Wait for async proxy metadata sync to flush idle state before dropping the controller socket.
    await vi.waitFor(async () => {
      const list = await client1.list("agy");
      expect(list).toHaveLength(2);
      expect(list.every((entry) => entry.metadata?.activeTurn === null)).toBe(true);
    });

    // Simulate an unexpected proxy socket drop by letting a second client supersede client1 without killing children.
    const superseder = new StdioProxyClient({ dir: h.root, scopeKey, platform: process.platform });
    cleanups.push(() => superseder.detach());
    expect(await superseder.connectIfRunning()).toBe(true);
    await vi.waitFor(() => expect(client1.isConnected()).toBe(false));
    expect(agy1.ownedPids().size).toBe(2); // A lost controller socket does not prove child exit.
    superseder.detach();

    // Reconnect client1 and reclaim on the same AgyRuntime: re-attaches both live proxied sessions without respawning.
    const initCountBeforeReconnect = h.readEvents().filter((e) => e.event === "initialize").length;
    expect(await client1.connectIfRunning()).toBe(true);
    await agy1.reclaim();
    expect(agy1.ownedPids().size).toBe(2);
    expect(h.readEvents().filter((e) => e.event === "initialize")).toHaveLength(initCountBeforeReconnect);

    // Hot-update handoff: detach agy1 without killing proxied sessions, then reclaim on agy2.
    clock += 6 * 60_000; // older idle 16m, newer idle 6m
    await agy1.detachForHandoff();
    client1.detach();

    const client2 = new StdioProxyClient({ dir: h.root, scopeKey, platform: process.platform });
    cleanups.push(() => client2.detach());
    expect(await client2.connectIfRunning()).toBe(true);

    const agy2 = new AgyRuntime({
      dir: h.agyDir,
      platform: process.platform,
      env: { ...process.env, ANTIGRAVITY_CLI_CONFIG_DIR: h.agyDir },
      writers: async () => ({ sessions: new Set(), unknown: false }),
      executable: async () => h.executable,
      origin: () => "https://core.test",
      changed: () => {},
      emit: () => true,
      now: () => clock,
      ended: () => {},
      stdioProxy: client2,
      memoryPressure: {
        sampleMemory: () => ({ ...SAMPLE_CRITICAL, sampledAt: clock }),
        criticalMaxEvictPerSweep: 1,
        evictCooldownMs: 0,
        highMinIdleMs: 5 * 60_000,
        criticalMinIdleMs: 30_000,
      },
    });
    cleanups.push(() => agy2.close());

    await agy2.reclaim();
    expect(agy2.ownedPids().size).toBe(2);
    expect(agy2.canSurviveHandoff(older)).toBe(true);
    expect(agy2.canSurviveHandoff(newer)).toBe(true);

    // Preserved idleSince/lastActivityAt ensures memory pressure evicts `older` first, keeping `newer` warm.
    expect(await agy2.checkMemoryPressure()).toEqual([older]);
    await vi.waitFor(() => expect(agy2.ownedPids().size).toBe(1));
    expect(agy2.canSurviveHandoff(newer)).toBe(true);
  });
});
