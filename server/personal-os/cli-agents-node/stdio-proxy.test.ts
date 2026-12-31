import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import { AgyRuntime } from "./agy.ts";
import { CliLocalStore } from "./local-store.ts";
import { PiRuntime } from "./pi.ts";
import { StdioProxyClient } from "./stdio-proxy.ts";
import { StdioProxyHost } from "./stdio-proxy-host.ts";
import {
  BoundedLineBuffer,
  ensureStdioProxyToken,
  isCriticalStdioLine,
  readStdioProxyToken,
  resolveStdioProxyPaths,
} from "./stdio-proxy-protocol.ts";
import { ZcodeRuntime } from "./zcode-runtime.ts";
import { DEFAULT_TEAM_DEVICE_CONFIG } from "../../../shared/cli-team.ts";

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

function makeTempDir(prefix: string): string {
  const dir = mkdtempSync(path.join(os.tmpdir(), prefix));
  cleanups.push(() => rmSync(dir, { recursive: true, force: true }));
  return dir;
}

describe("stdio-proxy protocol & bounded ring buffer", () => {
  it("classifies protocol-critical lines for agy, pi, and zcode", () => {
    // AGY JSON-RPC response & inbound request are critical; routine session/update chunks are not.
    expect(isCriticalStdioLine("agy", JSON.stringify({ jsonrpc: "2.0", id: 3, result: { stopReason: "end_turn" } }))).toBe(true);
    expect(isCriticalStdioLine("agy", JSON.stringify({ jsonrpc: "2.0", id: "req-1", method: "session/request_permission", params: {} }))).toBe(true);
    expect(isCriticalStdioLine("agy", JSON.stringify({ jsonrpc: "2.0", method: "session/update", params: { update: { sessionUpdate: "agent_message_chunk" } } }))).toBe(false);

    // Pi RPC responses, UI requests, and terminal turn events are critical; message_update deltas are not.
    expect(isCriticalStdioLine("pi", JSON.stringify({ type: "response", id: "req-1", success: true }))).toBe(true);
    expect(isCriticalStdioLine("pi", JSON.stringify({ type: "extension_ui_request", id: "ui-1", method: "input" }))).toBe(true);
    expect(isCriticalStdioLine("pi", JSON.stringify({ type: "agent_end" }))).toBe(true);
    expect(isCriticalStdioLine("pi", JSON.stringify({ type: "agent_settled" }))).toBe(true);
    expect(isCriticalStdioLine("pi", JSON.stringify({ type: "message_update", assistantMessageEvent: { type: "text_delta", delta: "hi" } }))).toBe(false);

    // ZCode responses, inbound permission requests, and session/event turn.completed/turn.failed are critical.
    expect(isCriticalStdioLine("zcode", JSON.stringify({ id: 2, result: { ok: true } }))).toBe(true);
    expect(isCriticalStdioLine("zcode", JSON.stringify({ id: "perm-1", method: "interaction/requestPermission", params: {} }))).toBe(true);
    expect(isCriticalStdioLine("zcode", JSON.stringify({ method: "session/event", params: { type: "turn.completed" } }))).toBe(true);
    expect(isCriticalStdioLine("zcode", JSON.stringify({ method: "session/event", params: { type: "turn.failed" } }))).toBe(true);
    expect(isCriticalStdioLine("zcode", JSON.stringify({ method: "session/event", params: { type: "model.streaming", payload: { delta: "x" } } }))).toBe(false);
  });

  it("evicts non-critical streaming chunks before critical responses and trims on ack", () => {
    const buf = new BoundedLineBuffer("agy", 4, 1024 * 1024);
    const crit = JSON.stringify({ jsonrpc: "2.0", id: 7, result: { stopReason: "end_turn" } });
    const chunk = (n: number) => JSON.stringify({ jsonrpc: "2.0", method: "session/update", params: { n } });

    const e1 = buf.push(chunk(1));
    const e2 = buf.push(crit);
    const e3 = buf.push(chunk(2));
    const e4 = buf.push(chunk(3));
    const e5 = buf.push(chunk(4));

    expect(e1.seq).toBe(1);
    expect(e5.seq).toBe(5);
    expect(buf.size).toBe(4);
    // Non-critical entry #1 should have been evicted while critical entry #2 survives.
    expect(buf.since(0).map((e) => e.seq)).toEqual([e2.seq, e3.seq, e4.seq, e5.seq]);
    expect(buf.since(e3.seq).map((e) => e.seq)).toEqual([e4.seq, e5.seq]);

    buf.ack(e4.seq);
    expect(buf.lastAckSeq).toBe(e4.seq);
    expect(buf.since(0).map((e) => e.seq)).toEqual([e5.seq]);
  });

  it("resolves per-scope endpoints and creates persistent 64-hex tokens", () => {
    const dir = makeTempDir("stdio-proxy-paths-");
    const win = resolveStdioProxyPaths(dir, "scope-a", "win32");
    expect(win.endpoint).toMatch(/^\\\\\.\\pipe\\nexbot-acp-[0-9a-f]{24}$/);

    const mac = resolveStdioProxyPaths(dir, "scope-a", "darwin");
    expect(mac.endpoint.endsWith(".sock")).toBe(true);
    expect(Buffer.byteLength(mac.endpoint, "utf8")).toBeLessThanOrEqual(103);

    const token1 = ensureStdioProxyToken(win);
    const token2 = ensureStdioProxyToken(win);
    expect(token1).toMatch(/^[0-9a-f]{64}$/);
    expect(token2).toBe(token1);
    expect(readStdioProxyToken(win.tokenPath)).toBe(token1);
  });
});

describe("StdioProxyHost + StdioProxyClient", () => {
  async function startHost(dir: string, scopeKey: string) {
    const paths = resolveStdioProxyPaths(dir, scopeKey, process.platform);
    const token = ensureStdioProxyToken(paths);
    const host = new StdioProxyHost({
      endpoint: paths.endpoint,
      tokenPath: paths.tokenPath,
      statePath: paths.statePath,
      scopeKey,
      hostHash: "test-hash",
    });
    await host.start();
    cleanups.push(async () => {
      await host.shutdown().catch(() => {});
    });
    return { paths, token, host };
  }

  it("buffers child output across controller detach/reconnect and replays without loss", async () => {
    const dir = makeTempDir("stdio-proxy-replay-");
    const scopeKey = "test:scope:replay";
    await startHost(dir, scopeKey);

    const workerScript = path.join(dir, "echo-child.mjs");
    writeFileSync(
      workerScript,
      [
        'import readline from "node:readline";',
        "const rl = readline.createInterface({ input: process.stdin });",
        "rl.on('line', (line) => {",
        "  const msg = JSON.parse(line);",
        "  if (msg.op === 'delayed') {",
        "    setTimeout(() => {",
        "      process.stdout.write(JSON.stringify({ jsonrpc: '2.0', method: 'session/update', params: { step: 1 } }) + '\\n');",
        "      process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { done: true } }) + '\\n');",
        "    }, 120);",
        "  }",
        "});",
      ].join("\n"),
      "utf8",
    );

    const client1 = new StdioProxyClient({ dir, scopeKey, platform: process.platform });
    cleanups.push(() => client1.detach());
    expect(await client1.connectIfRunning()).toBe(true);

    const seen1: string[] = [];
    const proc1 = await client1.spawn(
      {
        engine: "agy",
        command: process.execPath,
        args: [workerScript],
        cwd: dir,
        env: process.env,
        metadata: { sessionId: "sess-1" },
      },
      {
        onLine: (line, seq) => {
          seen1.push(line);
          proc1.ack(seq);
        },
        onExit: () => {},
        onTransportClosed: () => {},
      },
    );

    await expect(client1.spawn(
      { engine: "agy", command: process.execPath, args: [workerScript], cwd: dir,
        env: process.env, metadata: { sessionId: "sess-1" } },
      { onLine: () => {}, onExit: () => {}, onTransportClosed: () => {} },
    )).rejects.toThrow("session_busy");
    expect(await client1.list("agy")).toHaveLength(1);

    // Send a request whose reply will arrive AFTER client1 detaches.
    await proc1.writeLine(JSON.stringify({ op: "delayed", id: 42 }));
    await proc1.detach();
    client1.detach();

    // Wait for child to emit lines into StdioProxyHost's ring buffer while detached.
    await new Promise((resolve) => setTimeout(resolve, 260));
    expect(seen1).toEqual([]);

    // Second controller reconnects and reclaims the running child with full replay.
    const client2 = new StdioProxyClient({ dir, scopeKey, platform: process.platform });
    cleanups.push(() => client2.detach());
    expect(await client2.connectIfRunning()).toBe(true);
    const procs = await client2.list("agy");
    expect(procs).toHaveLength(1);
    expect(procs[0]!.metadata).toMatchObject({ sessionId: "sess-1" });

    const seen2: string[] = [];
    let attachedProc: Awaited<ReturnType<StdioProxyClient["attach"]>> | undefined;
    attachedProc = await client2.attach(procs[0]!, {
      onBound: (p) => { attachedProc = p; },
      onLine: (line, seq) => {
        seen2.push(line);
        attachedProc?.ack(seq);
      },
      onExit: () => {},
      onTransportClosed: () => {},
    });

    await vi.waitFor(() => expect(seen2).toHaveLength(2));
    expect(JSON.parse(seen2[0]!)).toMatchObject({ method: "session/update", params: { step: 1 } });
    expect(JSON.parse(seen2[1]!)).toMatchObject({ id: 42, result: { done: true } });

    expect(await attachedProc.kill(500)).toBe(true);
  });

  it("survives hot-update handoff for AgyRuntime while a prompt turn is active", async () => {
    const dir = makeTempDir("stdio-proxy-agy-");
    const scopeKey = "test:scope:agy";
    await startHost(dir, scopeKey);

    const sessionId = "11111111-2222-3333-4444-555555555555";
    const fakeAgy = path.join(dir, "fake-agy.mjs");
    writeFileSync(
      fakeAgy,
      [
        'import readline from "node:readline";',
        "const rl = readline.createInterface({ input: process.stdin });",
        `const sid = ${JSON.stringify(sessionId)};`,
        "rl.on('line', (raw) => {",
        "  if (!raw.trim()) return;",
        "  const msg = JSON.parse(raw);",
        "  const send = (obj) => process.stdout.write(JSON.stringify(obj) + '\\n');",
        "  if (msg.method === 'initialize') {",
        "    send({ jsonrpc: '2.0', id: msg.id, result: { protocolVersion: 1, agentCapabilities: { loadSession: true, promptCapabilities: {} } } });",
        "  } else if (msg.method === 'session/new') {",
        "    send({ jsonrpc: '2.0', id: msg.id, result: { sessionId: sid } });",
        "  } else if (msg.method === 'session/set_mode' || msg.method === 'session/set_config_option') {",
        "    send({ jsonrpc: '2.0', id: msg.id, result: {} });",
        "  } else if (msg.method === 'session/prompt') {",
        "    send({ jsonrpc: '2.0', method: 'session/update', params: { sessionId: sid, update: { sessionUpdate: 'agent_message_chunk', content: { text: 'part1-' } } } });",
        "    setTimeout(() => {",
        "      send({ jsonrpc: '2.0', method: 'session/update', params: { sessionId: sid, update: { sessionUpdate: 'agent_message_chunk', content: { text: 'part2' } } } });",
        "      send({ jsonrpc: '2.0', id: msg.id, result: { stopReason: 'end_turn' } });",
        "    }, 150);",
        "  }",
        "});",
      ].join("\n"),
      "utf8",
    );

    const client1 = new StdioProxyClient({ dir, scopeKey, platform: process.platform });
    cleanups.push(() => client1.detach());
    expect(await client1.connectIfRunning()).toBe(true);

    const ended1 = vi.fn();
    const wrapper = process.platform === "win32" ? path.join(dir, "agy.cmd") : path.join(dir, "agy.sh");
    if (process.platform === "win32") {
      writeFileSync(wrapper, `@echo off\r\n"${process.execPath}" "${fakeAgy}" %*\r\n`, "utf8");
    } else {
      writeFileSync(wrapper, `#!/bin/sh\nexec "${process.execPath}" "${fakeAgy}" "$@"\n`, { encoding: "utf8", mode: 0o700 });
    }
    const agy1 = new AgyRuntime({
      dir,
      platform: process.platform,
      env: process.env,
      writers: async () => ({ sessions: new Set(), unknown: false }),
      executable: async () => wrapper,
      origin: () => "",
      changed: vi.fn(),
      emit: vi.fn(),
      ended: ended1,
      stdioProxy: client1,
    });
    agy1.enable();
    cleanups.push(() => agy1.close());

    const startedId = await agy1.start(dir, { permissions: "full" });
    expect(startedId).toBe(sessionId);
    expect(agy1.canSurviveHandoff(sessionId)).toBe(true);

    await agy1.send(sessionId, "hello");
    await vi.waitFor(async () => {
      const page = await agy1.page(sessionId);
      expect(page.items.some((item) => item.kind === "assistant" && item.text.includes("part1-"))).toBe(true);
    });

    // Hot-update detach while the turn is mid-stream.
    await agy1.detachForHandoff();
    client1.detach();
    expect(ended1).not.toHaveBeenCalled();

    // Wait for the fake AGY process to finish streaming while detached.
    await new Promise((resolve) => setTimeout(resolve, 260));

    // New daemon boots, reconnects to proxy, and reclaims AGY with replay!
    const client2 = new StdioProxyClient({ dir, scopeKey, platform: process.platform });
    cleanups.push(() => client2.detach());
    expect(await client2.connectIfRunning()).toBe(true);

    const ended2 = vi.fn();
    const agy2 = new AgyRuntime({
      dir,
      platform: process.platform,
      env: process.env,
      writers: async () => ({ sessions: new Set(), unknown: false }),
      executable: async () => wrapper,
      origin: () => "",
      changed: vi.fn(),
      emit: vi.fn(),
      ended: ended2,
      stdioProxy: client2,
    });
    cleanups.push(() => agy2.close());

    await agy2.reclaim();
    await vi.waitFor(() => expect(ended2).toHaveBeenCalledWith(sessionId, 1, "end", undefined));
    const page2 = await agy2.page(sessionId);
    expect(page2.items.some((item) => item.kind === "assistant" && item.text === "part1-part2")).toBe(true);
    expect(agy2.canSurviveHandoff(sessionId)).toBe(true);
  });

  it("reclaims PiRuntime and ZcodeRuntime cleanly across handoff", async () => {
    const dir = makeTempDir("stdio-proxy-pi-zcode-");
    const scopeKey = "test:scope:pizcode";
    await startHost(dir, scopeKey);

    const fakePi = path.join(dir, "fake-pi.mjs");
    writeFileSync(
      fakePi,
      [
        'import readline from "node:readline";',
        'import path from "node:path";',
        "const rl = readline.createInterface({ input: process.stdin });",
        "let sessionId = 'pi-sess-1';",
        "const idx = process.argv.indexOf('--session-id');",
        "if (idx >= 0 && process.argv[idx + 1]) sessionId = process.argv[idx + 1];",
        `const sessionFile = path.join(${JSON.stringify(dir)}, sessionId + '.jsonl');`,
        "let streaming = false;",
        "rl.on('line', (raw) => {",
        "  if (!raw.trim()) return;",
        "  const msg = JSON.parse(raw);",
        "  const send = (obj) => process.stdout.write(JSON.stringify(obj) + '\\n');",
        "  if (msg.type === 'get_state') {",
        "    send({ type: 'response', id: msg.id, success: true, data: { sessionId, sessionFile, isStreaming: streaming, model: { provider: 'p', id: 'm' } } });",
        "  } else if (msg.type === 'get_commands' || msg.type === 'get_session_stats') {",
        "    send({ type: 'response', id: msg.id, success: true, data: {} });",
        "  } else if (msg.type === 'prompt') {",
        "    streaming = true;",
        "    send({ type: 'agent_start' });",
        "    send({ type: 'response', id: msg.id, success: true, data: {} });",
        "    setTimeout(() => {",
        "      streaming = false;",
        "      send({ type: 'message_update', assistantMessageEvent: { type: 'text_delta', delta: 'pi-done' } });",
        "      send({ type: 'agent_settled' });",
        "    }, 150);",
        "  }",
        "});",
      ].join("\n"),
      "utf8",
    );
    const piWrapper = process.platform === "win32" ? path.join(dir, "pi.cmd") : path.join(dir, "pi.sh");
    if (process.platform === "win32") {
      writeFileSync(piWrapper, `@echo off\r\n"${process.execPath}" "${fakePi}" %*\r\n`, "utf8");
    } else {
      writeFileSync(piWrapper, `#!/bin/sh\nexec "${process.execPath}" "${fakePi}" "$@"\n`, { encoding: "utf8", mode: 0o700 });
    }

    const client1 = new StdioProxyClient({ dir, scopeKey, platform: process.platform });
    cleanups.push(() => client1.detach());
    expect(await client1.connectIfRunning()).toBe(true);

    const store = new CliLocalStore(":memory:");
    cleanups.push(() => store.close());
    const piEnded1 = vi.fn();
    const pi1 = new PiRuntime({
      dir,
      dataDir: dir,
      store,
      platform: process.platform,
      env: process.env,
      executable: async () => piWrapper,
      proxy: async () => ({}),
      teamConfig: () => ({ ...DEFAULT_TEAM_DEVICE_CONFIG }),
      teamEnv: async () => ({}),
      origin: () => "",
      changed: vi.fn(),
      emit: vi.fn(),
      ended: piEnded1,
      onStreamChunk: vi.fn(),
      onStreamDone: vi.fn(),
      writers: async () => [],
      stdioProxy: client1,
    });
    pi1.setVersion("0.83.0");
    cleanups.push(() => pi1.close());

    const piId = await pi1.start(dir, { permissions: "full" });
    expect(pi1.canSurviveHandoff(piId)).toBe(true);
    await pi1.send(piId, "run");

    // Also spawn a proxied ZCode session on the same StdioProxyHost.
    const fakeZcode = path.join(dir, "fake-zcode.mjs");
    writeFileSync(
      fakeZcode,
      [
        'import readline from "node:readline";',
        "const rl = readline.createInterface({ input: process.stdin });",
        "rl.on('line', (raw) => {",
        "  if (!raw.trim()) return;",
        "  const msg = JSON.parse(raw);",
        "  const send = (obj) => process.stdout.write(JSON.stringify(obj) + '\\n');",
        "  if (msg.method === 'session/create') {",
        "    send({ id: msg.id, result: { session: { sessionId: 'zcode-sess-1', title: 'Z' }, settings: {} } });",
        "  } else if (msg.method === 'session/subscribe' || msg.method === 'session/setMode') {",
        "    send({ id: msg.id, result: {} });",
        "  } else if (msg.method === 'session/send') {",
        "    send({ id: msg.id, result: {} });",
        "    setTimeout(() => {",
        "      send({ method: 'session/event', params: { sessionId: 'zcode-sess-1', type: 'model.streaming', payload: { kind: 'text_delta', delta: 'z-ok' } } });",
        "      send({ method: 'session/event', params: { sessionId: 'zcode-sess-1', type: 'turn.completed', payload: { response: 'z-ok' } } });",
        "    }, 150);",
        "  }",
        "});",
      ].join("\n"),
      "utf8",
    );

    const zEnded1 = vi.fn();
    const z1 = new ZcodeRuntime({
      homes: [dir],
      platform: process.platform,
      env: process.env,
      resolveLaunch: async () => ({ command: process.execPath, argsPrefix: [fakeZcode], version: "1.0.0", env: {} }),
      origin: () => "",
      changed: vi.fn(),
      emit: vi.fn(),
      ended: zEnded1,
      stdioProxy: client1,
    });
    z1.enable(true);
    cleanups.push(() => z1.close());

    const zId = await z1.start(dir, { permissions: "full" });
    expect(z1.canSurviveHandoff(zId)).toBe(true);
    await z1.send(zId, "go");

    await Promise.all([pi1.detachForHandoff(), z1.detachForHandoff()]);
    client1.detach();
    expect(piEnded1).not.toHaveBeenCalled();
    expect(zEnded1).not.toHaveBeenCalled();

    await new Promise((resolve) => setTimeout(resolve, 260));

    const client2 = new StdioProxyClient({ dir, scopeKey, platform: process.platform });
    cleanups.push(() => client2.detach());
    expect(await client2.connectIfRunning()).toBe(true);

    const piEnded2 = vi.fn();
    const pi2 = new PiRuntime({
      dir,
      dataDir: dir,
      store,
      platform: process.platform,
      env: process.env,
      executable: async () => piWrapper,
      proxy: async () => ({}),
      teamConfig: () => ({ ...DEFAULT_TEAM_DEVICE_CONFIG }),
      teamEnv: async () => ({}),
      origin: () => "",
      changed: vi.fn(),
      emit: vi.fn(),
      ended: piEnded2,
      onStreamChunk: vi.fn(),
      onStreamDone: vi.fn(),
      writers: async () => [],
      stdioProxy: client2,
    });
    cleanups.push(() => pi2.close());

    const zEnded2 = vi.fn();
    const z2 = new ZcodeRuntime({
      homes: [dir],
      platform: process.platform,
      env: process.env,
      resolveLaunch: async () => ({ command: process.execPath, argsPrefix: [fakeZcode], version: "1.0.0", env: {} }),
      origin: () => "",
      changed: vi.fn(),
      emit: vi.fn(),
      ended: zEnded2,
      stdioProxy: client2,
    });
    cleanups.push(() => z2.close());

    await Promise.all([pi2.reclaim(), z2.reclaim()]);
    await vi.waitFor(() => {
      expect(piEnded2).toHaveBeenCalledWith(piId, 1, "end", undefined);
      expect(zEnded2).toHaveBeenCalledWith(zId, 1, "end", undefined);
    });
    expect(pi2.canSurviveHandoff(piId)).toBe(true);
    expect(z2.canSurviveHandoff(zId)).toBe(true);
  });
});
