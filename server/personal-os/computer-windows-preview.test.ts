import { spawn } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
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

function createFakeHelperFixture(opts: { supported?: boolean; hangWindowId?: number } = {}) {
  const root = mkdtempSync(path.join(os.tmpdir(), "nex-win-preview-"));
  cleanups.push(() => rmSync(root, { recursive: true, force: true }));
  const script = path.join(root, "fake-helper.cjs");
  const binary = path.join(root, "nex-computer-preview.exe");
  const logFile = path.join(root, "helper.jsonl");
  const envFile = path.join(root, "helper.env.json");
  writeFileSync(binary, "stub");
  writeFileSync(script, `
const fs = require("node:fs");
const readline = require("node:readline");
fs.writeFileSync(${JSON.stringify(envFile)}, JSON.stringify(process.env));
const JPEG = ${JSON.stringify(JPEG_320_240)};
const SUPPORTED = ${JSON.stringify(opts.supported ?? true)};
const HANG_WID = ${JSON.stringify(opts.hangWindowId ?? -1)};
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
      capabilities: SUPPORTED ? ["frame/capture", "cancel", "shutdown"] : ["cancel", "shutdown"],
    } });
  }
  if (method === "cancel") return send({ result: { cancelled: true } });
  if (method === "shutdown") {
    send({ result: { ok: true } });
    process.exit(0);
  }
  if (method === "frame/capture") {
    if (params.window_id === HANG_WID) return; // stay silent to trigger timeout + cancel + recycle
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
      { spawnImpl: f.spawnImpl, onCapabilityChange: (s) => { changes.push(s); } },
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
  });

  it("reports supportsPreview=false when helper lacks frame/capture capability", async () => {
    const f = createFakeHelperFixture({ supported: false });
    const driver = new WindowsComputerPreviewDriver({ binary: f.binary }, { spawnImpl: f.spawnImpl });
    cleanups.push(() => driver.shutdown());
    expect(await driver.probe()).toBe(false);
    expect(driver.supportsPreview).toBe(false);
  });

  it("cancels and recycles a hung helper on capture timeout without losing future captures", async () => {
    const f = createFakeHelperFixture({ hangWindowId: 999 });
    const driver = new WindowsComputerPreviewDriver(
      { binary: f.binary },
      { spawnImpl: f.spawnImpl, frameCaptureTimeoutMs: 60, shutdownGraceMs: 50 },
    );
    cleanups.push(() => driver.shutdown());
    expect(await driver.probe()).toBe(true);
    expect(f.spawnCount()).toBe(1);

    await expect(driver.captureFrame({ pid: 100, windowId: 999 })).rejects.toMatchObject({ code: "timeout" });
    // Next capture respawns a fresh helper cleanly.
    const ok = await driver.captureFrame({ pid: 100, windowId: 200 });
    expect(ok.unchanged).toBe(false);
    expect(f.spawnCount()).toBe(2);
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
      createWindowsPreview: (bin, opts) => new WindowsComputerPreviewDriver({ binary: bin }, { ...opts, spawnImpl: f.spawnImpl }),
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
