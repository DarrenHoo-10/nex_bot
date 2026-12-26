import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import { cliRef, type CliSessionTelemetry } from "../../../shared/cli-agents.ts";
import { StreamObserver, bypassesProxy, readClaudeSettingsEnv, rotateMetricsFile } from "./stream-observer.ts";
import type { SystemPortRanges } from "./quiet-port.ts";

const cleanups: Array<() => Promise<void> | void> = [];
afterEach(async () => {
  vi.useRealTimers();
  vi.restoreAllMocks();
  for (const fn of cleanups.splice(0).reverse()) await fn();
});

it.each(["pi", "zcode"] as const)("clears live %s TPS on turn end and waits for fresh chunks in the next turn", engine => {
  const start = 10_000;
  const clock = vi.spyOn(Date, "now").mockReturnValue(start);
  const onTelemetry = vi.fn();
  const observer = new StreamObserver({ onTelemetry });
  const ref = cliRef(engine, "live-speed");
  const chunk = { engine, nativeId: "live-speed", text: "x".repeat(64), turnStartedAt: start - 100 } as const;
  for (const elapsed of [0, 300, 600]) {
    clock.mockReturnValue(start + elapsed);
    observer.noteExternalChunk(ref, chunk);
  }
  expect(observer.snapshot(ref)).toMatchObject({ streaming: true, liveTps: expect.any(Number) });

  observer.finishExternalStream(ref);
  expect(onTelemetry).toHaveBeenLastCalledWith(ref, expect.objectContaining({ streaming: false, sampleCount: 1 }));
  expect(observer.snapshot(ref)?.liveTps).toBeUndefined();

  clock.mockReturnValue(start + 1200);
  observer.noteExternalChunk(ref, { ...chunk, turnStartedAt: start + 1100 });
  expect(observer.snapshot(ref)).toMatchObject({ streaming: true, medianTps: expect.any(Number) });
  expect(observer.snapshot(ref)?.liveTps).toBeUndefined();
  observer.finishExternalStream(ref);
  expect(observer.snapshot(ref)).toMatchObject({ streaming: false, sampleCount: 1 });
});

it("tracks a change in decode speed and expires the reading during a stall", () => {
  vi.useFakeTimers();
  vi.setSystemTime(10_000);
  const observer = new StreamObserver();
  const ref = cliRef("zcode", "variable-speed");
  const emit = (chars: number) => {
    vi.advanceTimersByTime(500);
    observer.noteExternalChunk(ref, { engine: "zcode", nativeId: "variable-speed", text: "x".repeat(chars) });
  };
  for (let i = 0; i < 3; i++) emit(100);
  expect(observer.snapshot(ref)?.liveTps).toBe(54);
  for (let i = 0; i < 6; i++) emit(20);
  expect(observer.snapshot(ref)?.liveTps).toBe(10.8);
  vi.advanceTimersByTime(2500);
  expect(observer.snapshot(ref)?.liveTps).toBeUndefined();
  expect(observer.snapshot(ref)?.streaming).toBe(false);
  emit(100);
  expect(observer.snapshot(ref)?.liveTps).toBeUndefined();
  observer.finishExternalStream(ref);
});

function makeTempDir(prefix: string): string {
  const dir = mkdtempSync(path.join(os.tmpdir(), prefix));
  cleanups.push(() => rmSync(dir, { recursive: true, force: true }));
  return dir;
}

describe("readClaudeSettingsEnv", () => {
  it("resolves ANTHROPIC_BASE_URL and NO_PROXY with local > project > user precedence", () => {
    const home = makeTempDir("nex-so-home-");
    const cwd = makeTempDir("nex-so-cwd-");
    const userDir = path.join(home, ".claude");
    const projDir = path.join(cwd, ".claude");
    mkdirSync(userDir, { recursive: true });
    mkdirSync(projDir, { recursive: true });

    writeFileSync(
      path.join(userDir, "settings.json"),
      JSON.stringify({ env: { ANTHROPIC_BASE_URL: "http://127.0.0.1:3425", NO_PROXY: "*" } }),
    );
    expect(readClaudeSettingsEnv(userDir, cwd)).toEqual({
      anthropicBaseUrl: "http://127.0.0.1:3425",
      noProxy: "*",
    });

    writeFileSync(
      path.join(projDir, "settings.json"),
      JSON.stringify({ env: { ANTHROPIC_BASE_URL: "http://127.0.0.1:4000" } }),
    );
    expect(readClaudeSettingsEnv(userDir, cwd)).toEqual({
      anthropicBaseUrl: "http://127.0.0.1:4000",
      noProxy: "*",
    });

    writeFileSync(
      path.join(projDir, "settings.local.json"),
      JSON.stringify({ env: { ANTHROPIC_BASE_URL: "http://127.0.0.1:5000", NO_PROXY: "internal.local" } }),
    );
    expect(readClaudeSettingsEnv(userDir, cwd)).toEqual({
      anthropicBaseUrl: "http://127.0.0.1:5000",
      noProxy: "internal.local",
    });
  });
});

describe("StreamObserver", () => {
  it("forwards Claude SSE traffic to settings.json upstream via --settings override and emits live + final TPS", async () => {
    const home = makeTempDir("nex-so-e2e-home-");
    const metricsDir = path.join(home, "metrics");
    const settingsDir = path.join(home, "observer-settings");
    const claudeDir = path.join(home, ".claude");
    mkdirSync(claudeDir, { recursive: true });

    let upstreamPath = "";
    const upstream = http.createServer((req, res) => {
      upstreamPath = req.url ?? "";
      res.writeHead(200, { "Content-Type": "text/event-stream; charset=utf-8" });
      res.write(`data: ${JSON.stringify({ type: "message_start", message: { model: "musicbuddy/claude-opus-5-5" } })}\n\n`);
      const chunks = [
        "First streaming chunk of text from upstream router. ",
        "Second streaming chunk with additional tokens to exceed minimum. ",
        "Third streaming chunk finishing the decode segment cleanly. ",
        "Fourth streaming chunk ensuring reliable decode window duration.",
      ];
      let i = 0;
      const timer = setInterval(() => {
        if (i < chunks.length) {
          res.write(`data: ${JSON.stringify({ type: "content_block_delta", delta: { text: chunks[i] } })}\n\n`);
          i += 1;
        } else {
          clearInterval(timer);
          res.write(`data: ${JSON.stringify({ type: "message_delta", usage: { output_tokens: 48 } })}\n\n`);
          res.end();
        }
      }, 150);
    });
    await new Promise<void>((resolve) => upstream.listen(0, "127.0.0.1", resolve));
    cleanups.push(() => new Promise<void>((resolve) => upstream.close(() => resolve())));
    const addr = upstream.address();
    if (!addr || typeof addr === "string") throw new Error("unexpected upstream address");

    writeFileSync(
      path.join(claudeDir, "settings.json"),
      JSON.stringify({ env: { ANTHROPIC_BASE_URL: `http://127.0.0.1:${addr.port}`, NO_PROXY: "*" } }),
    );

    const seen: CliSessionTelemetry[] = [];
    const observer = new StreamObserver({
      platform: "linux",
      env: {},
      homedir: home,
      metricsDir,
      settingsDir,
      onTelemetry: (_ref, telemetry) => seen.push(telemetry),
    });
    cleanups.push(() => observer.close());

    const launch = await observer.sessionLaunchFor("claude", "00000000-0000-4000-8000-000000000042", {}, { claudeConfigDir: claudeDir });
    expect(launch.env.ANTHROPIC_BASE_URL).toMatch(/^http:\/\/127\.0\.0\.1:\d+\/s\/[a-f0-9]+\/anthropic$/);
    expect(launch.env.NO_PROXY).toBe("*");
    expect(launch.argv[0]).toBe("--settings");
    const overrideJson = JSON.parse(readFileSync(launch.argv[1]!, "utf8")) as { env: Record<string, string> };
    expect(overrideJson.env.ANTHROPIC_BASE_URL).toBe(launch.env.ANTHROPIC_BASE_URL);

    const response = await fetch(`${launch.env.ANTHROPIC_BASE_URL}/v1/messages?beta=true`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ model: "claude-opus-5-5", stream: true }),
    });
    expect(response.status).toBe(200);
    await response.text();
    expect(upstreamPath).toBe("/v1/messages?beta=true");

    const finalSnap = observer.snapshot("claude:00000000-0000-4000-8000-000000000042");
    expect(finalSnap?.medianTps).toBeGreaterThan(0);
    expect(finalSnap?.sampleCount).toBe(1);
    expect(seen.length).toBeGreaterThanOrEqual(1);
  });
});

describe("StreamObserver across a client restart", () => {
  const ID = "00000000-0000-4000-8000-000000000077";
  const REF = cliRef("claude", ID);

  async function upstreamServer(): Promise<{ port: number; paths: string[] }> {
    const paths: string[] = [];
    const server = http.createServer((req, res) => {
      paths.push(req.url ?? "");
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end("{}");
    });
    await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
    cleanups.push(() => new Promise<void>((resolve) => server.close(() => resolve())));
    const address = server.address();
    if (!address || typeof address === "string") throw new Error("unexpected upstream address");
    return { port: address.port, paths };
  }

  function make(home: string, extra: { rebindDelaysMs?: number[]; portRanges?: () => Promise<SystemPortRanges>; scopeKey?: string } = {}): StreamObserver {
    const observer = new StreamObserver({
      platform: "linux",
      env: {},
      homedir: home,
      metricsDir: path.join(home, "metrics"),
      settingsDir: path.join(home, "observer"),
      stateFile: path.join(home, "observer", "relay.json"),
      ...extra,
    });
    cleanups.push(() => observer.close());
    return observer;
  }

  async function launched(home: string, observer: StreamObserver) {
    const claudeDir = path.join(home, ".claude");
    const upstream = await upstreamServer();
    mkdirSync(claudeDir, { recursive: true });
    writeFileSync(path.join(claudeDir, "settings.json"), JSON.stringify({ env: { ANTHROPIC_BASE_URL: `http://127.0.0.1:${upstream.port}` } }));
    const launch = await observer.sessionLaunchFor("claude", ID, {}, { claudeConfigDir: claudeDir });
    expect(launch.port).toEqual(expect.any(Number));
    return { launch, upstream };
  }

  it("serves the same address after a restart, so a session launched before it still reaches its upstream", async () => {
    const home = makeTempDir("nex-so-restart-");
    const first = make(home);
    const { launch, upstream } = await launched(home, first);
    await first.close();
    // the CLI keeps its --settings file: the session runs on in its terminal
    expect(readFileSync(launch.argv[1]!, "utf8")).toContain(launch.env.ANTHROPIC_BASE_URL);

    const second = make(home);
    expect(await second.listen()).toBe(launch.port);
    expect(second.routeState(REF, launch.port!)).toBe("ok");
    const response = await fetch(`${launch.env.ANTHROPIC_BASE_URL}/v1/messages`, { method: "POST", body: "{}" });
    expect(response.status).toBe(200);
    await response.text();
    expect(upstream.paths).toEqual(["/v1/messages"]);
  });

  it("takes another port when the saved one stays taken, and reports sessions launched on it as stale", async () => {
    const home = makeTempDir("nex-so-taken-");
    const first = make(home);
    const { launch } = await launched(home, first);
    await first.close();
    const squatter = http.createServer((_req, res) => res.end());
    await new Promise<void>((resolve) => squatter.listen(launch.port, "127.0.0.1", resolve));
    cleanups.push(() => new Promise<void>((resolve) => squatter.close(() => resolve())));

    const second = make(home, { rebindDelaysMs: [0, 20] });
    const port = await second.listen();
    expect(port).toEqual(expect.any(Number));
    expect(port).not.toBe(launch.port);
    expect(second.routeState(REF, launch.port!)).toBe("stale");
    // launched again, the session gets the new address, which a later restart keeps
    const again = await second.sessionLaunchFor("claude", ID, {}, { claudeConfigDir: path.join(home, ".claude") });
    expect(again.port).toBe(port);
    expect(second.routeState(REF, port!)).toBe("ok");
    await second.close();
    expect(JSON.parse(readFileSync(path.join(home, "observer", "relay.json"), "utf8"))).toMatchObject({ version: 1, port });
  });

  it("takes its first port outside the system's dynamic range and reserved blocks", async () => {
    const home = makeTempDir("nex-so-quiet-");
    const observer = make(home, { portRanges: async () => ({ dynamic: { start: 1024, end: 60_000 }, excluded: [{ start: 60_001, end: 60_010 }] }) });
    const port = await observer.listen();
    expect(port).toBeGreaterThan(60_010);
    await observer.close();
    expect(JSON.parse(readFileSync(path.join(home, "observer", "relay.json"), "utf8"))).toMatchObject({ port });
  });

  it("forgets routes not launched for a month", async () => {
    const home = makeTempDir("nex-so-ttl-");
    mkdirSync(path.join(home, "observer"), { recursive: true });
    const route = { ref: REF, engine: "claude", nativeId: ID, anthropicUpstream: "https://api.anthropic.com", openaiUpstream: "https://api.openai.com/v1" };
    writeFileSync(path.join(home, "observer", "relay.json"), JSON.stringify({
      version: 1,
      routes: { abc123: { ...route, port: 1, at: Date.now() - 40 * 24 * 3_600_000 } },
    }));
    const observer = make(home);
    const port = await observer.listen();
    expect(observer.routeState(REF, port!)).toBe("stale");
  });

  it("ignores relay.json belonging to a different or unverified scopeKey (P1.07)", async () => {
    const home = makeTempDir("nex-so-scope-");
    mkdirSync(path.join(home, "observer"), { recursive: true });
    const route = { ref: REF, engine: "claude", nativeId: ID, anthropicUpstream: "https://api.anthropic.com", openaiUpstream: "https://api.openai.com/v1" };
    writeFileSync(path.join(home, "observer", "relay.json"), JSON.stringify({
      version: 1,
      scopeKey: "scope-old-device",
      port: 49991,
      routes: { abc123: { ...route, port: 49991, at: Date.now() } },
    }));
    const observer = make(home, { scopeKey: "scope-new-device" });
    const port = await observer.listen();
    expect(observer.routeState(REF, 49991)).toBe("stale");
    expect(observer.routeState(REF, port!)).toBe("stale");
  });

  it("reports endpointStatus reclaimed=true on exact relay.json port recovery and reclaimed=false when squatter takes saved port (R09)", async () => {
    const home = makeTempDir("nex-so-reclaim-status-");
    const first = make(home);
    const { launch } = await launched(home, first);
    const savedPort = launch.port!;
    expect(first.endpointStatus()).toMatchObject({
      enabled: true,
      listening: true,
      actualPort: savedPort,
      reclaimed: true,
    });
    await first.close();

    // Free savedPort -> second instance reclaims exact port
    const second = make(home);
    expect(await second.listen()).toBe(savedPort);
    expect(second.endpointStatus()).toMatchObject({
      enabled: true,
      listening: true,
      expectedPort: savedPort,
      actualPort: savedPort,
      reclaimed: true,
    });
    await second.close();

    // Occupied savedPort -> third instance falls back and reports reclaimed=false!
    const squatter = http.createServer((_req, res) => res.end());
    await new Promise<void>((resolve) => squatter.listen(savedPort, "127.0.0.1", resolve));
    cleanups.push(() => new Promise<void>((resolve) => squatter.close(() => resolve())));

    const third = make(home, { rebindDelaysMs: [0, 15] });
    const fallbackPort = await third.listen();
    expect(fallbackPort).not.toBe(savedPort);
    expect(third.endpointStatus()).toMatchObject({
      enabled: true,
      listening: true,
      expectedPort: savedPort,
      actualPort: fallbackPort,
      reclaimed: false,
    });
  });

  it("refreshes Windows system proxy cache on network change and upstream timeout for new requests without mutating in-flight streams (R09 / S2.38)", async () => {
    const home = makeTempDir("nex-so-proxy-");
    const claudeDir = path.join(home, ".claude");
    mkdirSync(claudeDir, { recursive: true });

    const proxy1Hits: string[] = [];
    const proxy2Hits: string[] = [];
    const slowHolder: { release: (() => void) | null } = { release: null };
    const hungResponses: http.ServerResponse[] = [];

    const makeProxyStub = (hits: string[], mode: "proxy1" | "proxy2") =>
      http.createServer((req, res) => {
        const urlStr = req.url ?? "";
        hits.push(urlStr);
        if (urlStr.endsWith("/v1/slow")) {
          res.writeHead(200, { "Content-Type": "text/plain" });
          res.write("part1-");
          slowHolder.release = () => {
            if (!res.writableEnded) res.end("part2");
          };
          return;
        }
        if (mode === "proxy2" && urlStr.endsWith("/v1/hang")) {
          // Intentionally hang until upstreamTimeoutMs triggers proxy cache invalidation.
          hungResponses.push(res);
          return;
        }
        res.writeHead(200, { "Content-Type": "application/json" });
        res.end(JSON.stringify({ ok: true, proxy: mode }));
      });

    const proxy1 = makeProxyStub(proxy1Hits, "proxy1");
    const proxy2 = makeProxyStub(proxy2Hits, "proxy2");
    await new Promise<void>((resolve) => proxy1.listen(0, "127.0.0.1", resolve));
    await new Promise<void>((resolve) => proxy2.listen(0, "127.0.0.1", resolve));
    cleanups.push(() => {
      for (const r of hungResponses) {
        try { r.destroy(); } catch { /* ignore */ }
      }
      return Promise.all([
        new Promise<void>((resolve) => proxy1.close(() => resolve())),
        new Promise<void>((resolve) => proxy2.close(() => resolve())),
      ]).then(() => {});
    });
    const addr1 = proxy1.address();
    const addr2 = proxy2.address();
    if (!addr1 || typeof addr1 === "string" || !addr2 || typeof addr2 === "string") {
      throw new Error("unexpected proxy stub address");
    }

    // Use a non-loopback synthetic target host so `resolveUpstreamProxy` actually queries and caches the system proxy!
    writeFileSync(
      path.join(claudeDir, "settings.json"),
      JSON.stringify({ env: { ANTHROPIC_BASE_URL: "http://upstream.nexbot-test.invalid", NO_PROXY: "" } }),
    );

    let proxyResolveCalls = 0;
    let activeProxyUrl = `http://127.0.0.1:${addr1.port}`;
    const observer = new StreamObserver({
      platform: "win32",
      env: {},
      homedir: home,
      metricsDir: path.join(home, "metrics"),
      settingsDir: path.join(home, "observer"),
      upstreamTimeoutMs: 120,
      resolveSystemProxy: async () => {
        proxyResolveCalls += 1;
        return { HTTP_PROXY: activeProxyUrl };
      },
    });
    cleanups.push(() => observer.close());

    const launch = await observer.sessionLaunchFor("claude", ID, {}, { claudeConfigDir: claudeDir });

    try {
      // 1. In-flight slow request triggers the initial proxy lookup (proxyResolveCalls === 1) through proxy1.
      const slowReq = fetch(`${launch.env.ANTHROPIC_BASE_URL}/v1/slow`, { method: "POST", body: "{}" });
      const waitDeadline = Date.now() + 2_000;
      while (!slowHolder.release && Date.now() < waitDeadline) {
        await new Promise((r) => setTimeout(r, 10));
      }
      expect(slowHolder.release).not.toBeNull();
      expect(proxyResolveCalls).toBe(1);

      // 2. Subsequent request hits the cached proxy without calling resolveSystemProxy again!
      const cachedRes = await fetch(`${launch.env.ANTHROPIC_BASE_URL}/v1/cached`, { method: "POST", body: "{}" });
      expect(cachedRes.status).toBe(200);
      expect(await cachedRes.json()).toEqual({ ok: true, proxy: "proxy1" });
      expect(proxyResolveCalls).toBe(1);

      // 3. Network change invalidates proxy cache for NEW requests only — in-flight stream on proxy1 stays intact!
      activeProxyUrl = `http://127.0.0.1:${addr2.port}`;
      observer.invalidateProxyCache();
      const afterNetRes = await fetch(`${launch.env.ANTHROPIC_BASE_URL}/v1/after-net-change`, { method: "POST", body: "{}" });
      expect(afterNetRes.status).toBe(200);
      expect(await afterNetRes.json()).toEqual({ ok: true, proxy: "proxy2" });
      expect(proxyResolveCalls).toBe(2);

      // 4. Upstream response-header timeout invalidates proxy cache so the next request re-reads system proxy!
      const timedOutRes = await fetch(`${launch.env.ANTHROPIC_BASE_URL}/v1/hang`, { method: "POST", body: "{}" });
      expect(timedOutRes.status).toBe(502);
      const afterTimeoutRes = await fetch(`${launch.env.ANTHROPIC_BASE_URL}/v1/after-timeout`, { method: "POST", body: "{}" });
      expect(afterTimeoutRes.status).toBe(200);
      expect(proxyResolveCalls).toBe(3);

      // 5. Release the original slow stream opened on proxy1 BEFORE both invalidations and assert complete payload.
      const finishSlow = slowHolder.release;
      slowHolder.release = null;
      finishSlow?.();
      const slowRes = await slowReq;
      expect(slowRes.status).toBe(200);
      expect(await slowRes.text()).toBe("part1-part2");
      expect(proxy1Hits.some((u) => u.endsWith("/v1/slow"))).toBe(true);
      expect(proxy2Hits.some((u) => u.endsWith("/v1/after-net-change"))).toBe(true);
    } finally {
      slowHolder.release?.();
    }
  });
});

describe("upstream proxy", () => {
  /** A proxy that records what it is asked for and answers plain requests; a CONNECT tunnel closes at its first bytes. */
  async function startProxy(): Promise<{ url: string; hits: string[] }> {
    const hits: string[] = [];
    const server = http.createServer((req, res) => { hits.push(String(req.url)); res.end("{}"); });
    server.on("connect", (req, socket) => {
      hits.push(`CONNECT ${req.url}`);
      socket.on("error", () => undefined);
      socket.write("HTTP/1.1 200 Connection established\r\n\r\n");
      socket.once("data", () => socket.destroy());
    });
    await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
    cleanups.push(() => new Promise<void>((resolve) => server.close(() => resolve())));
    return { url: `http://127.0.0.1:${(server.address() as { port: number }).port}`, hits };
  }

  async function relayFor(settingsEnv: Record<string, string>, systemProxy: Record<string, string> = {}) {
    const home = makeTempDir("nex-so-upstream-");
    mkdirSync(path.join(home, ".claude"), { recursive: true });
    writeFileSync(path.join(home, ".claude", "settings.json"), JSON.stringify({ env: settingsEnv }));
    const logs: string[] = [];
    const observer = new StreamObserver({
      platform: "darwin", env: {}, homedir: home, metricsDir: path.join(home, "metrics"),
      resolveSystemProxy: async () => systemProxy, log: (_level, message) => logs.push(message),
    });
    cleanups.push(() => observer.close());
    const { env } = await observer.sessionLaunchFor("claude", "sess-proxy", {});
    return { logs, get: async () => (await fetch(`${env.ANTHROPIC_BASE_URL}/v1/models`)).status };
  }

  it("uses the proxy in Claude's settings.json, and the system proxy before it", async () => {
    const own = await startProxy();
    const system = await startProxy();
    const upstream = "http://upstream.nexbot-test.invalid";
    expect(await (await relayFor({ ANTHROPIC_BASE_URL: upstream, HTTP_PROXY: own.url })).get()).toBe(200);
    expect(own.hits).toEqual([`${upstream}/v1/models`]);
    expect(await (await relayFor({ ANTHROPIC_BASE_URL: upstream, HTTP_PROXY: own.url }, { HTTP_PROXY: system.url })).get()).toBe(200);
    expect(own.hits).toHaveLength(1);
    expect(system.hits).toEqual([`${upstream}/v1/models`]);
  });

  it("sends an https request through the tunnel instead of connecting directly", async () => {
    const proxy = await startProxy();
    const relay = await relayFor({ ANTHROPIC_BASE_URL: "https://upstream.nexbot-test.invalid", HTTPS_PROXY: proxy.url });
    expect(await relay.get()).toBe(502);
    expect(proxy.hits).toEqual(["CONNECT upstream.nexbot-test.invalid:443"]);
    // A direct connection would fail at the name lookup.
    expect(relay.logs.join("\n")).toMatch(/upstream connect error/);
    expect(relay.logs.join("\n")).not.toMatch(/ENOTFOUND|EAI_AGAIN/);
  });

  it("reads NO_PROXY as CLIs do", () => {
    const bypasses = (url: string, noProxy: string) => bypassesProxy(new URL(url), noProxy);
    expect(bypasses("https://api.anthropic.com", "*")).toBe(true);
    expect(bypasses("https://api.corp.example", "localhost, corp.example")).toBe(true);
    expect(bypasses("https://notcorp.example", "corp.example")).toBe(false);
    expect(bypasses("http://192.168.1.9:3000", "192.168.0.0/16")).toBe(true);
    expect(bypasses("https://gateway.example:8443", "gateway.example:443")).toBe(false);
    expect(bypasses("https://api.anthropic.com", "")).toBe(false);
  });
});

describe("rotateMetricsFile", () => {
  const roots: string[] = [];
  afterEach(() => { for (const root of roots.splice(0)) rmSync(root, { recursive: true, force: true }); });

  it("rotates a file past the limit and keeps a single old generation", async () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "nex-metrics-")); roots.push(dir);
    const file = path.join(dir, "claude.jsonl");
    writeFileSync(file, "old\n");
    writeFileSync(`${file}.1`, "older\n");
    expect(await rotateMetricsFile(file, 3)).toBe(true);
    expect(readdirSync(dir).sort()).toEqual(["claude.jsonl.1"]);
    expect(readFileSync(`${file}.1`, "utf8")).toBe("old\n");
  });

  it("leaves small or missing files alone", async () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "nex-metrics-")); roots.push(dir);
    const file = path.join(dir, "codex.jsonl");
    expect(await rotateMetricsFile(file, 3)).toBe(false);
    writeFileSync(file, "ab");
    expect(await rotateMetricsFile(file, 3)).toBe(false);
    expect(readFileSync(file, "utf8")).toBe("ab");
  });
});

describe("StreamObserver API settingsFile cleanup", () => {
  it("removes old API settingsFile when switching accounts and evicts real settingsFile paths on loadState", async () => {
    const home = mkdtempSync(path.join(os.tmpdir(), "nex-observer-api-"));
    cleanups.push(() => rmSync(home, { recursive: true, force: true }));
    const settingsDir = path.join(home, "default-settings");
    const apiDir = path.join(home, "api-account");
    const stateFile = path.join(home, "relay.json");
    const observer = new StreamObserver({
      env: {},
      homedir: home,
      metricsDir: path.join(home, "metrics"),
      settingsDir,
      stateFile,
    });
    cleanups.push(() => observer.close());

    const apiLaunch = await observer.sessionLaunchFor("claude", "sess-switch", {}, {
      anthropicBaseUrl: "https://api.example.com",
      settingsDir: apiDir,
      extraSettingsEnv: { ANTHROPIC_AUTH_TOKEN: "sk-secret" },
    });
    const apiSettingsFile = apiLaunch.argv[1]!;
    expect(apiSettingsFile.startsWith(apiDir)).toBe(true);
    expect(existsSync(apiSettingsFile)).toBe(true);
    expect(observer.settingsFileFor(cliRef("claude", "sess-switch"))).toBe(apiSettingsFile);

    // Switching the same session back to the default signed-in account cleans the old API settings file.
    const defaultLaunch = await observer.sessionLaunchFor("claude", "sess-switch", {});
    const defaultSettingsFile = defaultLaunch.argv[1]!;
    expect(defaultSettingsFile.startsWith(settingsDir)).toBe(true);
    expect(existsSync(defaultSettingsFile)).toBe(true);
    expect(existsSync(apiSettingsFile)).toBe(false);

    // Persisting an expired route in an API account dir and reloading evicts its real settingsFile.
    const expiredApiLaunch = await observer.sessionLaunchFor("claude", "sess-expired", {}, {
      anthropicBaseUrl: "https://api.example.com",
      settingsDir: apiDir,
      extraSettingsEnv: { ANTHROPIC_AUTH_TOKEN: "sk-expired" },
    });
    const expiredFile = expiredApiLaunch.argv[1]!;
    expect(existsSync(expiredFile)).toBe(true);
    await observer.close();

    const persisted = JSON.parse(readFileSync(stateFile, "utf8")) as {
      version: 1;
      port?: number;
      routes: Record<string, { ref: string; at: number; settingsFile?: string }>;
    };
    const expiredEntry = Object.values(persisted.routes).find((route) => route.ref === "claude:sess-expired");
    expect(expiredEntry?.settingsFile).toBe(expiredFile);
    expiredEntry!.at = Date.now() - 31 * 24 * 3_600_000;
    writeFileSync(stateFile, JSON.stringify(persisted));

    const reloaded = new StreamObserver({
      env: {},
      homedir: home,
      metricsDir: path.join(home, "metrics"),
      settingsDir,
      stateFile,
    });
    await reloaded.close();
    expect(existsSync(expiredFile)).toBe(false);
  });
});
