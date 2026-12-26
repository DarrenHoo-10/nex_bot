import { mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import { cliRef, type CliSessionTelemetry } from "../../../shared/cli-agents.ts";
import { StreamObserver, readClaudeSettingsEnv, rotateMetricsFile } from "./stream-observer.ts";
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

  function make(home: string, extra: { rebindDelaysMs?: number[]; portRanges?: () => Promise<SystemPortRanges> } = {}): StreamObserver {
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
