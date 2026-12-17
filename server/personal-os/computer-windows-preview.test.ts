import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { ComputerExecutor, nativeSdkLibraryName } from "./computer.ts";
import { WindowsComputerPreviewDriver } from "./computer-windows-preview.ts";

const JPEG_320_240 = Buffer.from([
  0xff, 0xd8, 0xff, 0xc0, 0x00, 0x0b, 0x08,
  0x00, 0xf0, // height 240
  0x01, 0x40, // width 320
  0x01, 0x01, 0x11, 0x00, 0xff, 0xd9,
]).toString("base64");

const cleanups: Array<() => Promise<void> | void> = [];
afterEach(async () => {
  for (const fn of cleanups.splice(0).reverse()) await fn();
});

function createFakeHelperFixture(opts: { supported?: boolean; hangWindowId?: number; hangRelease?: boolean; releaseResult?: unknown; ignoreCancel?: boolean } = {}) {
  const root = realpathSync(mkdtempSync(path.join(os.tmpdir(), "nex-win-preview-")));
  cleanups.push(() => rmSync(root, { recursive: true, force: true }));
  const script = path.join(root, "fake-helper.cjs");
  const binary = path.join(root, "nex-computer-preview.exe");
  const logFile = path.join(root, "helper.jsonl");
  const envFile = path.join(root, "helper.env.json");
  writeFileSync(binary, "stub");
  const sha256 = createHash("sha256").update(readFileSync(binary)).digest("hex");
  writeFileSync(script, `
const fs = require("node:fs");
const readline = require("node:readline");
fs.writeFileSync(${JSON.stringify(envFile)}, JSON.stringify(process.env));
const JPEG = ${JSON.stringify(JPEG_320_240)};
const SUPPORTED = ${JSON.stringify(opts.supported ?? true)};
const HANG_WID = ${JSON.stringify(opts.hangWindowId ?? -1)};
const HANG_RELEASE = ${JSON.stringify(opts.hangRelease ?? false)};
const RELEASE_RESULT = ${JSON.stringify("releaseResult" in opts ? opts.releaseResult : { released: true, invalidated: false })};
const IGNORE_CANCEL = ${JSON.stringify(opts.ignoreCancel ?? false)};
let activeId = null;
const rl = readline.createInterface({ input: process.stdin });
rl.on("line", (line) => {
  const { id, method, params } = JSON.parse(line);
  fs.appendFileSync(${JSON.stringify(logFile)}, JSON.stringify({ id, method, params }) + "\\n");
  const send = (payload) => process.stdout.write(JSON.stringify({ id, ...payload }) + "\\n");
  if (method === "ping") {
    return send({ result: {
      protocol_version: 1,
      version: "0.1.0",
      pid: process.pid,
      platform: "windows",
      backend: "wgc",
      capabilities: SUPPORTED ? ["frame/capture", "release", "cancel", "shutdown"] : ["release", "cancel", "shutdown"],
    } });
  }
  if (method === "release") {
    if (HANG_RELEASE) return;
    activeId = null;
    return send({ result: RELEASE_RESULT });
  }
  if (method === "cancel") {
    const cancelled = activeId === params.id;
    send({ result: { cancelled } });
    if (cancelled && !IGNORE_CANCEL) {
      const cid = activeId;
      activeId = null;
      process.stdout.write(JSON.stringify({ id: cid, error: { code: "user_aborted", message: "cancelled" } }) + "\\n");
    }
    return;
  }
  if (method === "shutdown") {
    send({ result: { ok: true } });
    process.exit(0);
  }
  if (method === "frame/capture") {
    if (params.window_id === HANG_WID) { activeId = id; return; }
    if (params.window_id === 404) return send({ error: { code: "window_not_found", message: "gone" } });
    if (params.window_id === 423) return send({ error: { code: "screen_locked", message: "locked" } });
    const h = "win-" + params.pid + "-" + params.window_id;
    const unchanged = params.previous_hash === h;
    return send({ result: {
      hash: h,
      unchanged,
      width: 320,
      height: 240,
      frame: { x: 0, y: 0, width: 320, height: 240 },
      captured_at: 1700000000000,
      ...(unchanged ? {} : { mime_type: "image/jpeg", jpeg: JPEG }),
    } });
  }
});
`);
  let spawnCount = 0;
  let lastSpawnHide: boolean | undefined;
  const spawnImpl = (_file: string, _args: readonly string[], options: Parameters<typeof spawn>[2]) => {
    spawnCount++;
    lastSpawnHide = (options as { windowsHide?: boolean })?.windowsHide;
    return spawn(process.execPath, [script], options as Parameters<typeof spawn>[2]) as ReturnType<
      NonNullable<ConstructorParameters<typeof WindowsComputerPreviewDriver>[1]>["spawnImpl"] & ((...a: never[]) => never)
    >;
  };
  return {
    root,
    binary,
    sha256,
    spawnImpl: spawnImpl as NonNullable<NonNullable<ConstructorParameters<typeof WindowsComputerPreviewDriver>[1]>["spawnImpl"]>,
    spawnCount: () => spawnCount,
    lastSpawnHide: () => lastSpawnHide,
    readEnv: () => JSON.parse(readFileSync(envFile, "utf8")) as Record<string, string>,
    readLog: () => readFileSync(logFile, "utf8").trim().split("\n").map((l) => JSON.parse(l) as { id: number; method: string; params?: Record<string, unknown> }),
  };
}

describe("WindowsComputerPreviewDriver and ComputerExecutor integration", () => {
  it("probes WGC capability with windowsHide and minimal env, captures frames, respects previous_hash, and forwards generation", async () => {
    const f = createFakeHelperFixture();
    const prevSecret = process.env.NEX_TEST_SECRET_TOKEN;
    process.env.NEX_TEST_SECRET_TOKEN = "must-not-leak";
    cleanups.push(() => {
      if (prevSecret === undefined) delete process.env.NEX_TEST_SECRET_TOKEN;
      else process.env.NEX_TEST_SECRET_TOKEN = prevSecret;
    });
    const changes: boolean[] = [];
    const driver = new WindowsComputerPreviewDriver(
      { binary: f.binary },
      { expectedSha256: f.sha256, spawnImpl: f.spawnImpl, onCapabilityChange: (s) => { changes.push(s); }, reprobeBaseDelayMs: 0 },
    );
    cleanups.push(() => driver.shutdown());

    expect(driver.supportsPreview).toBe(false);
    expect(await driver.probe()).toBe(true);
    expect(driver.supportsPreview).toBe(true);
    expect(changes).toEqual([true]);
    expect(f.lastSpawnHide()).toBe(true);
    expect(f.readEnv().NEX_TEST_SECRET_TOKEN).toBeUndefined();

    const first = await driver.captureFrame({ pid: 100, windowId: 200, maxDimension: 960, quality: 0.55, generation: 3 });
    expect(first).toMatchObject({ hash: "win-100-200", unchanged: false, width: 320, height: 240, mimeType: "image/jpeg", jpeg: JPEG_320_240 });

    const second = await driver.captureFrame({ pid: 100, windowId: 200, previousHash: first.hash, generation: 3 });
    expect(second).toMatchObject({ hash: "win-100-200", unchanged: true });
    expect(second.jpeg).toBeUndefined();

    await expect(driver.captureFrame({ pid: 100, windowId: 404 })).rejects.toMatchObject({ code: "window_not_found" });
    await expect(driver.captureFrame({ pid: 100, windowId: 423 })).rejects.toMatchObject({ code: "screen_locked" });
    await expect(driver.captureFrame({ pid: 0, windowId: 200 })).rejects.toMatchObject({ code: "invalid_arguments" });

    const frameLog = f.readLog().find((e) => e.method === "frame/capture");
    expect(frameLog?.params).toEqual({ pid: 100, window_id: 200, max_dimension: 960, quality: 0.55, generation: 3 });

    // Explicit release drops WGC session even when idle and keeps helper alive.
    expect(await driver.release()).toEqual({ released: true, invalidated: false });
    expect(f.readLog().some((e) => e.method === "release")).toBe(true);
    expect(driver.supportsPreview).toBe(true);
  });

  it("refuses to launch helper when SHA-256 digest is missing or mismatched, and accepts preview-helper-manifest.json", async () => {
    const f = createFakeHelperFixture();
    const manifestPath = path.join(f.root, "preview-helper-manifest.json");
    const missing = new WindowsComputerPreviewDriver({ binary: f.binary }, { manifestPath, spawnImpl: f.spawnImpl, reprobeBaseDelayMs: 0 });
    cleanups.push(() => missing.shutdown());
    expect(await missing.probe()).toBe(false);
    expect(f.spawnCount()).toBe(0);

    const wrong = new WindowsComputerPreviewDriver(
      { binary: f.binary },
      { expectedSha256: "0".repeat(64), spawnImpl: f.spawnImpl, reprobeBaseDelayMs: 0 },
    );
    cleanups.push(() => wrong.shutdown());
    expect(await wrong.probe()).toBe(false);
    expect(f.spawnCount()).toBe(0);

    writeFileSync(manifestPath, JSON.stringify({ file: "computer-native/nex-computer-preview.exe", sha256: f.sha256 }));
    const fromManifest = new WindowsComputerPreviewDriver({ binary: f.binary }, { manifestPath, spawnImpl: f.spawnImpl, reprobeBaseDelayMs: 0 });
    cleanups.push(() => fromManifest.shutdown());
    expect(await fromManifest.probe()).toBe(true);
    expect(f.spawnCount()).toBe(1);
  });

  it("reports supportsPreview=false when helper lacks frame/capture capability", async () => {
    const f = createFakeHelperFixture({ supported: false });
    const driver = new WindowsComputerPreviewDriver(
      { binary: f.binary },
      { expectedSha256: f.sha256, spawnImpl: f.spawnImpl, reprobeBaseDelayMs: 0 },
    );
    cleanups.push(() => driver.shutdown());
    expect(await driver.probe()).toBe(false);
    expect(driver.supportsPreview).toBe(false);
  });

  it("cancels and recycles a hung helper on capture timeout, flips supportsPreview=false, and supports reprobe", async () => {
    const f = createFakeHelperFixture({ hangWindowId: 999 });
    const changes: boolean[] = [];
    const driver = new WindowsComputerPreviewDriver(
      { binary: f.binary },
      {
        expectedSha256: f.sha256,
        spawnImpl: f.spawnImpl,
        frameCaptureTimeoutMs: 60,
        shutdownGraceMs: 50,
        reprobeBaseDelayMs: 0,
        onCapabilityChange: (s) => { changes.push(s); },
      },
    );
    cleanups.push(() => driver.shutdown());
    expect(await driver.probe()).toBe(true);
    expect(f.spawnCount()).toBe(1);

    await expect(driver.captureFrame({ pid: 100, windowId: 999 })).rejects.toMatchObject({ code: "timeout" });
    expect(driver.supportsPreview).toBe(false);
    expect(changes).toEqual([true, false]);
    // Reprobe/next capture respawns a fresh helper cleanly.
    const ok = await driver.captureFrame({ pid: 100, windowId: 200 });
    expect(ok.unchanged).toBe(false);
    expect(f.spawnCount()).toBe(2);
    expect(driver.supportsPreview).toBe(true);
  });

  it("terminates helper if release times out or cancel hangs past watchdog", async () => {
    const fRel = createFakeHelperFixture({ hangRelease: true });
    const dRel = new WindowsComputerPreviewDriver(
      { binary: fRel.binary },
      { expectedSha256: fRel.sha256, spawnImpl: fRel.spawnImpl, releaseTimeoutMs: 40, shutdownGraceMs: 20, reprobeBaseDelayMs: 0 },
    );
    cleanups.push(() => dRel.shutdown());
    expect(await dRel.probe()).toBe(true);
    expect(await dRel.release()).toEqual({ released: false, invalidated: true });
    expect(dRel.supportsPreview).toBe(false);

    const fInv = createFakeHelperFixture({ releaseResult: { released: true, invalidated: true } });
    const dInv = new WindowsComputerPreviewDriver(
      { binary: fInv.binary },
      { expectedSha256: fInv.sha256, spawnImpl: fInv.spawnImpl, releaseTimeoutMs: 200, shutdownGraceMs: 20, reprobeBaseDelayMs: 0 },
    );
    cleanups.push(() => dInv.shutdown());
    expect(await dInv.probe()).toBe(true);
    expect(await dInv.release()).toEqual({ released: true, invalidated: true });
    expect(dInv.supportsPreview).toBe(true);

    for (const badResult of [null, { released: false }, {}, { released: true, invalidated: "yes" }]) {
      const fBad = createFakeHelperFixture({ releaseResult: badResult });
      const dBad = new WindowsComputerPreviewDriver(
        { binary: fBad.binary },
        { expectedSha256: fBad.sha256, spawnImpl: fBad.spawnImpl, releaseTimeoutMs: 200, shutdownGraceMs: 20, reprobeBaseDelayMs: 0 },
      );
      cleanups.push(() => dBad.shutdown());
      expect(await dBad.probe()).toBe(true);
      expect(await dBad.release()).toEqual({ released: false, invalidated: true });
      expect(dBad.supportsPreview).toBe(false);
    }

    const fCan = createFakeHelperFixture({ hangWindowId: 999, ignoreCancel: true });
    const dCan = new WindowsComputerPreviewDriver(
      { binary: fCan.binary },
      { expectedSha256: fCan.sha256, spawnImpl: fCan.spawnImpl, cancelWatchdogMs: 50, frameCaptureTimeoutMs: 5_000, shutdownGraceMs: 20, reprobeBaseDelayMs: 0 },
    );
    cleanups.push(() => dCan.shutdown());
    expect(await dCan.probe()).toBe(true);
    const ac = new AbortController();
    const p = dCan.captureFrame({ pid: 100, windowId: 999, signal: ac.signal });
    setTimeout(() => ac.abort(), 15);
    await expect(p).rejects.toMatchObject({ code: "user_aborted" });
    await new Promise((r) => setTimeout(r, 100));
    expect(dCan.supportsPreview).toBe(false);
  });

  it("combines CUA control with separate Windows preview helper on win32 without loading CUA for preview", async () => {
    const f = createFakeHelperFixture();
    const nativeDir = path.join(f.root, "computer-runtime", "native");
    mkdirSync(nativeDir, { recursive: true });
    writeFileSync(path.join(nativeDir, nativeSdkLibraryName("win32")!), "");
    writeFileSync(path.join(nativeDir, "cua_driver_node_runtime.node"), "");
    writeFileSync(path.join(f.root, "computer-runtime", "sdk.mjs"), "export const CuaDriver = { create() { throw new Error('must not load cua for probe'); } };");

    let capChanges = 0;
    const executor = new ComputerExecutor({
      platform: "win32",
      executorRoot: f.root,
      windowsPreviewBinary: f.binary,
      windowsPreviewExpectedSha256: f.sha256,
      createWindowsPreview: (bin, opts) => new WindowsComputerPreviewDriver({ binary: bin }, { ...opts, spawnImpl: f.spawnImpl, reprobeBaseDelayMs: 0 }),
    });
    executor.onCapabilityChange = () => { capChanges++; };
    cleanups.push(() => executor.close());

    expect(executor.provider).toBe("cua");
    expect(executor.supportsPreview()).toBe(false); // stays false until probed
    expect(await executor.probePreview()).toBe(true);
    expect(executor.supportsPreview()).toBe(true);
    expect(capChanges).toBe(1);

    // Confirm a target via mock driver load and verify preview capture routes to the Windows helper, not CUA.
    executor.load = async () => ({
      async callTool() {
        return { text: "ok", images: [], rawJson: "{}", isError: false, structuredJson: JSON.stringify({ snapshot_id: "s00000001" }) };
      },
      async listToolsJson() { return '{"tools":[]}'; },
      async shutdown() {},
    });
    await executor.execute("get_window_state", { pid: 100, window_id: 200 }, 1000, undefined, "call-win-1");
    const frame = await executor.capturePreviewFrame();
    expect(frame).toMatchObject({ hash: "win-100-200", width: 320, height: 240 });
  });
});
