import { fork, type SpawnOptions } from "node:child_process";
import { once } from "node:events";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { NexComputerDriver } from "./computer-native.ts";
import { ComputerExecutor, nativeSdkLibraryName } from "./computer.ts";

// Keep the real pipes and Unix sockets. Only LaunchServices is simulated on Linux.
const launch = vi.hoisted(() => vi.fn());
vi.mock("node:child_process", async (importOriginal) => {
  const original = await importOriginal<typeof import("node:child_process")>();
  return {
    ...original,
    spawn(file: string, args: string[], options: SpawnOptions) {
      if (file !== "/usr/bin/open") return original.spawn(file, args, options);
      launch(file, args);
      return original.spawn(process.execPath, ["-e", "process.exit(0)"], options);
    },
  };
});

const fake = String.raw`#!/usr/bin/env node
const fs = require("node:fs");
const readline = require("node:readline");
const net = require("node:net");
function serve(input, output) {
  let held;
  output.on("error", () => {});
  readline.createInterface({ input }).on("line", line => {
    const { id, method, params } = JSON.parse(line);
    const send = response => output.write(JSON.stringify({ id, ...response }) + "\n");
    fs.appendFileSync(process.env.NEX_TEST_LOG, JSON.stringify({ id, method, name: params.name, params }) + "\n");
    if (method === "ping") return send({ result: { mode: process.argv[2] } });
    if (method === "tools/list") return send({ result: { tools: [
      { name: "list_windows", description: "windows", inputSchema: { type: "object" } },
      { name: "kill_app", inputSchema: {} }
    ] } });
    if (method === "cancel") return send({ result: { cancelled: !!held } });
    if (method === "frame/capture") {
      if (params.window_id === 999) { held = () => send({ result: { hash: "late", unchanged: false, width: 1, height: 1, frame: { x: 0, y: 0, width: 1, height: 1 }, captured_at: 1, jpeg: "YQ==" } }); return; }
      if (params.window_id === 404) return send({ error: { code: "window_not_found", message: "window gone" } });
      if (params.window_id === 403) return send({ error: { code: "permission_denied", message: "no screen recording" } });
      const hash = "hash-" + params.pid + "-" + params.window_id;
      const unchanged = params.previous_hash === hash;
      return send({ result: {
        hash,
        unchanged,
        width: 640,
        height: 480,
        frame: { x: 10, y: 20, width: 640, height: 480 },
        captured_at: 1700000000000,
        ...(unchanged ? {} : { mime_type: "image/jpeg", jpeg: "ZmFrZWpwZWc=" })
      } });
    }
    if (method !== "tools/call") throw Error("unexpected method");
    const { name, arguments: args } = params;
    if (name === "disconnect") return input === process.stdin ? process.exit(0) : output.destroy();
    if (name === "protocol_error") return send({ error: { code: "invalid_request", message: "bad request" } });
    const result = {
      text: args.text ?? name, structured: args.structured ?? null,
      images: args.image ? [{ mimeType: "image/jpeg", dataBase64: "cGl4ZWxz" }] : [],
      isError: !!args.error, errorCode: args.error ?? null, completion: args.completion ?? 1
    };
    if (name === "hold") { held = () => send({ result }); return; }
    if (name === "release") { held(); held = undefined; }
    if (args.delay) return setTimeout(() => send({ result }), args.delay);
    send({ result });
  });
}
if (process.argv[2] === "stdio") serve(process.stdin, process.stdout);
else if (process.argv[2] === "serve") {
  net.createServer(socket => serve(socket, socket)).listen(process.argv[3], () => process.send("ready"));
} else process.exit(1);
`;

const cleanup: Array<() => void | Promise<void>> = [];
beforeEach(() => {
  for (const key of ["NEXBOT_COMPUTER_PROVIDER", "NEX_COMPUTER_APP", "OPENMAUSBOT_CUA_SDK_LIBRARY",
    "CUA_DRIVER_RS_TELEMETRY_ENABLED", "CUA_DRIVER_EMBEDDED", "CUA_DRIVER_HOST_BUNDLE_ID"]) {
    vi.stubEnv(key, undefined);
  }
});
afterEach(async () => {
  for (const close of cleanup.splice(0).reverse()) await close();
  vi.unstubAllEnvs();
  vi.restoreAllMocks();
  launch.mockReset();
});

function fixture(platform: NodeJS.Platform = "darwin") {
  // Darwin's sockaddr_un path limit is short, especially under the default macOS TMPDIR.
  const root = mkdtempSync(path.join(process.platform === "darwin" ? "/tmp" : os.tmpdir(), "nxc-"));
  cleanup.push(() => rmSync(root, { recursive: true, force: true }));
  const applications = path.join(root, "system");
  const executor = new ComputerExecutor({ platform, executorRoot: root, home: root, applications });
  cleanup.push(() => executor.close());
  const binary = path.join(root, "computer-native/nex-computer");
  const socketPath = path.join(root, "Library/Caches/nex-computer/nex-computer.sock");
  const log = path.join(root, "calls.jsonl");
  vi.stubEnv("NEX_TEST_LOG", log);
  mkdirSync(path.dirname(socketPath), { recursive: true });
  function embedded(source = fake) {
    mkdirSync(path.dirname(binary), { recursive: true });
    writeFileSync(binary, source, { mode: 0o755 });
  }
  function cua() {
    const native = path.join(executor.resources, "native");
    mkdirSync(native, { recursive: true });
    writeFileSync(path.join(native, nativeSdkLibraryName(platform)!), "");
    writeFileSync(path.join(native, "cua_driver_node_runtime.node"), "");
    writeFileSync(path.join(executor.resources, "sdk.mjs"), `export const CuaDriver = { create: () => ({
      async listToolsJson() { return '{"tools":[]}'; }, async shutdown() {}
    }) };`);
  }
  function serve() {
    const script = path.join(root, "fake.cjs");
    writeFileSync(script, fake);
    const child = fork(script, ["serve", socketPath], { silent: true });
    cleanup.push(async () => {
      if (child.exitCode !== null || child.signalCode !== null) return;
      const exited = once(child, "exit");
      child.kill();
      await exited;
    });
    return child;
  }
  function calls() {
    return readFileSync(log, "utf8").trim().split("\n").map((line) =>
      JSON.parse(line) as { id: number; method: string; name?: string; params?: Record<string, unknown> });
  }
  return { executor, root, applications, binary, socketPath, embedded, cua, serve, calls };
}

async function driverFixture(mode: "stdio" | "socket") {
  const f = fixture();
  if (mode === "stdio") f.embedded();
  else await once(f.serve(), "message", { signal: AbortSignal.timeout(5_000) });
  const driver = new NexComputerDriver(mode === "stdio"
    ? { provider: "nex-computer:embedded", binary: f.binary }
    : { provider: "nex-computer:standalone", socketPath: f.socketPath });
  cleanup.push(() => driver.shutdown());
  const call = (name: string, args = {}, signal = AbortSignal.timeout(5_000)) =>
    driver.callTool(name, JSON.stringify(args), { signal });
  return { ...f, driver, call };
}

describe.skipIf(process.platform === "win32").each(["stdio", "socket"] as const)("NexComputer %s", (mode) => {
  it("maps results, keeps screenshot bytes out of rawJson and distinguishes protocol errors", async () => {
    const { call, driver } = await driverFixture(mode);
    const structured = { snapshot_id: "s00000001", detail: "background_unavailable" };
    const result = await call("get_window_state", { text: "窗口\n内容", image: true, structured });
    expect(result).toMatchObject({
      text: "窗口\n内容", structuredJson: JSON.stringify(structured), isError: false,
      images: [{ mimeType: "image/jpeg", dataBase64: "cGl4ZWxz" }], action: { completion: 1 },
    });
    expect(result.errorCode).toBeUndefined();
    expect(result.rawJson).not.toContain("cGl4ZWxz");
    expect(JSON.parse(result.rawJson).structured).toEqual(structured);
    const failed = await call("click", { error: "background_unavailable", completion: 2 });
    expect(failed).toMatchObject({ isError: true, errorCode: "background_unavailable", action: { completion: 2 } });
    expect(failed.structuredJson).toBeUndefined();
    await expect(call("protocol_error")).rejects.toMatchObject({ code: "invalid_request", message: "bad request" });
    expect(JSON.parse(await driver.listToolsJson()).tools[0].name).toBe("list_windows");
  });

  it("shares startup, matches out-of-order replies by id, sends cancel on abort and discards late replies", async () => {
    const { call, calls } = await driverFixture(mode);
    const slow = call("hold", { text: "first" });
    expect((await call("second", { delay: 10 })).text).toBe("second");
    await call("release");
    expect((await slow).text).toBe("first");
    const controller = new AbortController();
    const aborted = call("hold", {}, controller.signal);
    await call("barrier");
    controller.abort("stop");
    await expect(aborted).rejects.toThrow(/aborted/);
    await expect(call("never_sent", {}, controller.signal)).rejects.toBeInstanceOf(Error);
    expect((await call("release")).text).toBe("release");
    expect(calls().map((entry) => entry.id)).toEqual([1, 2, 3, 4, 5, 6, 7, 8]);
    expect(calls().filter((entry) => entry.method === "ping")).toHaveLength(1);
    const cancels = calls().filter((entry) => entry.method === "cancel");
    expect(cancels).toHaveLength(1);
    expect(cancels[0].params).toEqual({ id: 5 });
  });

  it("captures preview frames over frame/capture, respects previous_hash and propagates error codes", async () => {
    const { driver, calls } = await driverFixture(mode);
    expect(driver.supportsPreview).toBe(true);
    const first = await driver.captureFrame({
      pid: 812,
      windowId: 3616,
      maxDimension: 960,
      quality: 0.55,
    });
    expect(first).toEqual({
      hash: "hash-812-3616",
      unchanged: false,
      width: 640,
      height: 480,
      frame: { x: 10, y: 20, width: 640, height: 480 },
      capturedAt: 1700000000000,
      mimeType: "image/jpeg",
      jpeg: "ZmFrZWpwZWc=",
    });

    const second = await driver.captureFrame({
      pid: 812,
      windowId: 3616,
      maxDimension: 960,
      quality: 0.55,
      previousHash: first.hash,
    });
    expect(second).toMatchObject({
      hash: "hash-812-3616",
      unchanged: true,
      width: 640,
      height: 480,
    });
    expect(second.jpeg).toBeUndefined();

    await expect(driver.captureFrame({ pid: 812, windowId: 404 })).rejects.toMatchObject({
      code: "window_not_found",
      message: "window gone",
    });
    await expect(driver.captureFrame({ pid: 812, windowId: 403 })).rejects.toMatchObject({
      code: "permission_denied",
    });
    await expect(driver.captureFrame({ pid: 812, windowId: 0 })).rejects.toMatchObject({
      code: "invalid_arguments",
    });
    await expect(driver.captureFrame({ pid: 0, windowId: 3616 })).rejects.toMatchObject({
      code: "invalid_arguments",
    });

    const frameCalls = calls().filter((entry) => entry.method === "frame/capture");
    expect(frameCalls).toHaveLength(4);
    expect(frameCalls[0].params).toEqual({
      pid: 812,
      window_id: 3616,
      max_dimension: 960,
      quality: 0.55,
    });
    expect(frameCalls[1].params).toEqual({
      pid: 812,
      window_id: 3616,
      max_dimension: 960,
      quality: 0.55,
      previous_hash: "hash-812-3616",
    });
    expect(calls().some((entry) => entry.method === "tools/call")).toBe(false);
  });

  it("drops a canceled input while the shared connection is starting", async () => {
    const { call, calls } = await driverFixture(mode);
    const controller = new AbortController();
    const input = call("click", {}, controller.signal);
    const observation = call("list_windows");
    controller.abort();
    await expect(input).rejects.toBeInstanceOf(Error);
    expect((await observation).text).toBe("list_windows");
    expect(calls().map((entry) => entry.name ?? entry.method)).toEqual(["ping", "list_windows"]);
  });

  it("rejects all in-flight calls on disconnect and opens one new connection without replay", async () => {
    const { call, calls, driver } = await driverFixture(mode);
    await driver.connect();
    const outcomes = await Promise.allSettled([call("hold"), call("disconnect")]);
    expect(outcomes.map((item) => item.status)).toEqual(["rejected", "rejected"]);
    const next = await Promise.all([call("fresh"), call("another")]);
    expect(next.map((item) => item.text)).toEqual(["fresh", "another"]);
    expect(calls().map((entry) => entry.name ?? entry.method))
      .toEqual(["ping", "hold", "disconnect", "ping", "fresh", "another"]);
  });

  it("rejects pending calls on shutdown and never opens another channel", async () => {
    const { driver, call } = await driverFixture(mode);
    const pending = call("hold");
    await call("barrier");
    const rejected = expect(pending).rejects.toThrow(/closed/);
    await driver.shutdown();
    await rejected;
    await expect(call("after_shutdown")).rejects.toThrow(/closed/);
  });

  it("sends Wire cancel when frame/capture is aborted or times out", async () => {
    const f = fixture();
    if (mode === "stdio") f.embedded();
    else await once(f.serve(), "message", { signal: AbortSignal.timeout(5_000) });
    const driver = new NexComputerDriver(
      mode === "stdio"
        ? { provider: "nex-computer:embedded", binary: f.binary }
        : { provider: "nex-computer:standalone", socketPath: f.socketPath },
      { frameCaptureTimeoutMs: 80 },
    );
    cleanup.push(() => driver.shutdown());

    // 1. Explicit AbortSignal cancel on frame/capture sends Wire cancel.
    const controller = new AbortController();
    const abortedCapture = driver.captureFrame({ pid: 812, windowId: 999, signal: controller.signal });
    await driver.callTool("barrier", "{}", { signal: AbortSignal.timeout(5_000) });
    controller.abort("preview-stopped");
    await expect(abortedCapture).rejects.toThrow(/aborted/);
    await driver.callTool("barrier", "{}", { signal: AbortSignal.timeout(5_000) });

    // 2. Internal timeout on frame/capture also sends Wire cancel.
    await expect(driver.captureFrame({ pid: 812, windowId: 999 })).rejects.toThrow(/aborted/);
    await driver.callTool("barrier", "{}", { signal: AbortSignal.timeout(5_000) });

    const logged = f.calls();
    const frameIds = logged.filter((entry) => entry.method === "frame/capture").map((entry) => entry.id);
    const cancelTargets = logged.filter((entry) => entry.method === "cancel").map((entry) => entry.params?.id);
    expect(frameIds).toHaveLength(2);
    expect(cancelTargets).toEqual(frameIds);
  });
});

describe.skipIf(process.platform === "win32")("embedded child cleanup and close race", () => {
  const wait = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
  function isAlive(pid: number): boolean {
    try {
      process.kill(pid, 0);
      return true;
    } catch {
      return false;
    }
  }
  async function waitDead(pid: number, timeoutMs = 3_000) {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      if (!isAlive(pid)) return;
      await wait(15);
    }
    throw new Error(`Process ${pid} did not exit within ${timeoutMs}ms`);
  }

  it("terminates a stuck embedded child on disconnect (SIGTERM then SIGKILL fallback) and faster on shutdown", async () => {
    // 1. Stuck child ignores stdin EOF -> killed with SIGTERM after embeddedGraceMs on disconnect.
    const f1 = fixture();
    const pidFile1 = path.join(f1.root, "stuck1.pid");
    const sigFile1 = path.join(f1.root, "stuck1.sig");
    f1.embedded(`#!/usr/bin/env node
const fs = require("node:fs");
const readline = require("node:readline");
fs.writeFileSync(${JSON.stringify(pidFile1)}, String(process.pid));
process.on("SIGTERM", () => { fs.writeFileSync(${JSON.stringify(sigFile1)}, "SIGTERM"); process.exit(0); });
setInterval(() => {}, 60000);
readline.createInterface({ input: process.stdin }).on("line", (line) => {
  const { id, method } = JSON.parse(line);
  if (method === "ping") process.stdout.write(JSON.stringify({ id, result: { mode: "stdio" } }) + "\\n");
  else process.stdout.write("not-valid-json\\n");
});`);
    const d1 = new NexComputerDriver(
      { provider: "nex-computer:embedded", binary: f1.binary },
      { embeddedGraceMs: 120, embeddedKillGraceMs: 120, shutdownGraceMs: 40 },
    );
    cleanup.push(() => d1.shutdown());
    await d1.connect();
    const pid1 = Number(readFileSync(pidFile1, "utf8").trim());
    expect(isAlive(pid1)).toBe(true);
    // Trigger protocol error -> disconnect() closes stdin, destroys stdout, arms grace timer -> SIGTERM.
    await expect(d1.callTool("bad", "{}", { signal: AbortSignal.timeout(2_000) })).rejects.toThrow(/disconnected/);
    await waitDead(pid1);
    expect(readFileSync(sigFile1, "utf8")).toBe("SIGTERM");

    // 2. Stuck child ignoring BOTH stdin EOF and SIGTERM is forcefully killed by SIGKILL.
    const f2 = fixture();
    const pidFile2 = path.join(f2.root, "stuck2.pid");
    f2.embedded(`#!/usr/bin/env node
const fs = require("node:fs");
const readline = require("node:readline");
fs.writeFileSync(${JSON.stringify(pidFile2)}, String(process.pid));
process.on("SIGTERM", () => {});
setInterval(() => {}, 60000);
readline.createInterface({ input: process.stdin }).on("line", (line) => {
  const { id, method } = JSON.parse(line);
  if (method === "ping") process.stdout.write(JSON.stringify({ id, result: { mode: "stdio" } }) + "\\n");
  else process.stdout.write("not-valid-json\\n");
});`);
    const d2 = new NexComputerDriver(
      { provider: "nex-computer:embedded", binary: f2.binary },
      { embeddedGraceMs: 80, embeddedKillGraceMs: 80, shutdownGraceMs: 40 },
    );
    cleanup.push(() => d2.shutdown());
    await d2.connect();
    const pid2 = Number(readFileSync(pidFile2, "utf8").trim());
    await expect(d2.callTool("bad", "{}", { signal: AbortSignal.timeout(2_000) })).rejects.toThrow(/disconnected/);
    await waitDead(pid2);

    // 3. shutdown() accelerates termination well before embeddedGraceMs.
    const f3 = fixture();
    const pidFile3 = path.join(f3.root, "stuck3.pid");
    f3.embedded(`#!/usr/bin/env node
const fs = require("node:fs");
const readline = require("node:readline");
fs.writeFileSync(${JSON.stringify(pidFile3)}, String(process.pid));
process.on("SIGTERM", () => {});
setInterval(() => {}, 60000);
readline.createInterface({ input: process.stdin }).on("line", (line) => {
  const { id, method } = JSON.parse(line);
  if (method === "ping") process.stdout.write(JSON.stringify({ id, result: { mode: "stdio" } }) + "\\n");
});`);
    const d3 = new NexComputerDriver(
      { provider: "nex-computer:embedded", binary: f3.binary },
      { embeddedGraceMs: 5_000, embeddedKillGraceMs: 60, shutdownGraceMs: 40 },
    );
    await d3.connect();
    const pid3 = Number(readFileSync(pidFile3, "utf8").trim());
    const start = Date.now();
    await d3.shutdown();
    expect(Date.now() - start).toBeLessThan(1_500);
    expect(isAlive(pid3)).toBe(false);
  });

  it("aborts in-flight driver connect on ComputerExecutor.close() without waiting 8s or falling back to cua", async () => {
    const f = fixture();
    f.cua();
    const startedFile = path.join(f.root, "hung.started");
    // Hang forever without answering ping.
    f.embedded(`#!/usr/bin/env node
const fs = require("node:fs");
fs.writeFileSync(${JSON.stringify(startedFile)}, String(process.pid));
process.stdin.resume();
setInterval(() => {}, 60000);`);
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});

    const loading = f.executor.load();
    // Wait until the embedded child has spawned and entered the ping wait.
    const deadline = Date.now() + 3_000;
    let pid = 0;
    while (Date.now() < deadline) {
      try {
        pid = Number(readFileSync(startedFile, "utf8").trim());
        if (pid > 0) break;
      } catch { /* not written yet */ }
      await wait(15);
    }
    expect(pid).toBeGreaterThan(0);

    const closeStart = Date.now();
    await f.executor.close();
    const closeElapsed = Date.now() - closeStart;
    await expect(loading).rejects.toThrow();
    expect(closeElapsed).toBeLessThan(3_000);
    expect(warn).not.toHaveBeenCalled();
    expect(f.executor.provider).not.toBe("cua");
    await waitDead(pid);
    await expect(f.executor.load()).rejects.toThrow(/已关闭/);
  });
});

describe("computer provider discovery", () => {
  it("checks resources synchronously and honors both overrides", async () => {
    const { executor, socketPath, binary, cua, embedded } = fixture();
    expect(executor.available()).toBe(false);
    expect(executor.provider).toBe("none");
    expect(executor.supportsPreview()).toBe(false);
    await expect(executor.load()).rejects.toThrow("运行时");
    embedded();
    vi.stubEnv("NEXBOT_COMPUTER_PROVIDER", "cua");
    expect(executor.available()).toBe(false);
    expect(executor.supportsPreview()).toBe(false);
    rmSync(binary);
    vi.stubEnv("NEXBOT_COMPUTER_PROVIDER", undefined);
    cua();
    expect(executor.provider).toBe("cua");
    expect(executor.supportsPreview()).toBe(false);
    vi.stubEnv("NEXBOT_COMPUTER_PROVIDER", "native");
    expect(executor.available()).toBe(false);
    expect(executor.supportsPreview()).toBe(false);
    vi.stubEnv("NEXBOT_COMPUTER_PROVIDER", undefined);
    writeFileSync(socketPath, "");
    expect(executor.provider).toBe("nex-computer:standalone");
    expect(executor.supportsPreview()).toBe(true);
    embedded();
    expect(executor.available()).toBe(true);
    expect(executor.provider).toBe("nex-computer:embedded");
    expect(executor.supportsPreview()).toBe(true);
    vi.stubEnv("NEXBOT_COMPUTER_PROVIDER", "cua");
    expect(executor.provider).toBe("cua");
    expect(executor.supportsPreview()).toBe(false);
    expect(await executor.execute("tools", {}, 1000)).toMatchObject({ provider: "cua", tools: [] });
    expect(executor.supportsPreview()).toBe(false);
    expect(launch).not.toHaveBeenCalled();
  });

  it.each(["win32", "linux"] as const)("keeps %s on cua even with bundled and standalone files", (platform) => {
    const { executor, embedded, socketPath, cua } = fixture(platform);
    embedded();
    writeFileSync(socketPath, "");
    expect(executor.available()).toBe(false);
    cua();
    expect(executor.provider).toBe("cua");
    expect(executor.available()).toBe(true);
    expect(executor.supportsPreview()).toBe(false);
  });

  it.skipIf(process.platform === "win32")("launches the first installed app via LaunchServices only when needed", async () => {
    const f = fixture();
    mkdirSync(path.join(f.applications, "NexComputer.app"), { recursive: true });
    expect(f.executor.provider).toBe("nex-computer:standalone");
    const userApp = path.join(f.root, "Applications/NexComputer.app");
    mkdirSync(userApp, { recursive: true });
    const custom = path.join(f.root, "Custom App.app");
    mkdirSync(custom);
    vi.stubEnv("NEX_COMPUTER_APP", custom);
    launch.mockImplementationOnce(() => f.serve());
    expect(f.executor.available()).toBe(true);
    expect(launch).not.toHaveBeenCalled();
    expect(await f.executor.execute("tools", {}, 1000)).toMatchObject({ provider: "nex-computer:standalone" });
    expect(launch).toHaveBeenCalledExactlyOnceWith("/usr/bin/open", ["-n", "-g", "-a", custom, "--args", "serve"]);
    const second = new ComputerExecutor({ platform: "darwin", home: f.root, executorRoot: f.root, applications: f.applications });
    cleanup.push(() => second.close());
    await second.load();
    expect(launch).toHaveBeenCalledTimes(1);
  });

  it.skipIf(process.platform === "win32")("reports the embedded provider, filters tools and preserves unknown input", async () => {
    const f = fixture();
    f.embedded();
    f.cua();
    const tools = await f.executor.execute("tools", {}, 1000);
    expect(tools).toMatchObject({
      provider: "nex-computer:embedded",
      tools: [{ name: "list_windows", description: "windows", inputSchema: { type: "object" } }],
    });
    const target = { pid: 100111, window_id: 42 };
    await f.executor.execute("get_window_state", target, 1000);
    expect(await f.executor.execute("click", { ...target, completion: 2 }, 1000)).toMatchObject({ unknown: true });
    await expect(f.executor.execute("click", target, 1000)).rejects.toThrow("重新观察");
    expect(f.calls().filter((entry) => entry.name === "click")).toHaveLength(1);
  });

  it.skipIf(process.platform === "win32")("falls back once on failed startup without logging peer data", async () => {
    const f = fixture();
    f.cua();
    f.embedded(`#!/usr/bin/env node
process.stdin.once("data", () => {
  console.error("private stderr");
  console.log(JSON.stringify({ id: 1, error: { code: "private code", message: "private message" } }));
});`);
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    vi.stubEnv("NEXBOT_COMPUTER_PROVIDER", "native");
    await expect(f.executor.load()).rejects.toThrow(/connection failed/);
    expect(warn).not.toHaveBeenCalled();
    vi.stubEnv("NEXBOT_COMPUTER_PROVIDER", undefined);
    const [a, b] = await Promise.all([f.executor.load(), f.executor.load()]);
    expect(a).toBe(b);
    expect(f.executor.provider).toBe("cua");
    expect(f.executor.supportsPreview()).toBe(false);
    expect(await f.executor.execute("tools", {}, 1000)).toMatchObject({ provider: "cua" });
    expect(warn).toHaveBeenCalledExactlyOnceWith("NexComputer connection failed, falling back to cua");
  });
});
