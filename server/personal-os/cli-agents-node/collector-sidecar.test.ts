import { EventEmitter } from "node:events";
import type { ChildProcess, SpawnOptions } from "node:child_process";
import { existsSync, mkdtempSync, mkdirSync, rmSync, unlinkSync, utimesSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import {
  classifyCollectorStderr,
  CollectorSidecarManager,
  resolveCollectorBinary,
  type CollectorSidecarOptions,
} from "./collector-sidecar.ts";

const tempDirs: string[] = [];

function makeTempDir(prefix: string): string {
  const dir = mkdtempSync(path.join(os.tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

afterEach(() => {
  while (tempDirs.length) {
    const dir = tempDirs.pop();
    if (dir) rmSync(dir, { recursive: true, force: true });
  }
});

describe("resolveCollectorBinary", () => {
  it("resolves packaged tokendance-collector next to client-node on Windows, macOS and Linux", () => {
    const root = makeTempDir("nexbot-collector-pkg-");
    const clientNodeDir = path.join(root, "client-executor", "client-node");
    const collectorDir = path.join(root, "client-executor", "tokendance-collector");
    mkdirSync(clientNodeDir, { recursive: true });
    mkdirSync(collectorDir, { recursive: true });

    const winExe = path.join(collectorDir, "tokendance-collector.exe");
    const macBin = path.join(collectorDir, "tokendance-collector");
    writeFileSync(winExe, "");
    writeFileSync(macBin, "");
    const moduleUrl = pathToFileURL(path.join(clientNodeDir, "client-node.js")).href;

    expect(resolveCollectorBinary({ env: {}, platform: "win32", arch: "x64", moduleUrl })).toBe(winExe);
    expect(resolveCollectorBinary({ env: {}, platform: "darwin", arch: "arm64", moduleUrl })).toBe(macBin);
    // The Linux node ships the same layout.
    expect(resolveCollectorBinary({ env: {}, platform: "linux", arch: "x64", moduleUrl })).toBe(macBin);
    // Mobile and other platforms never bundle it.
    expect(resolveCollectorBinary({ env: {}, platform: "android", arch: "arm64", moduleUrl })).toBeUndefined();
  });

  it("honors explicit env override even when packaged binary is absent", () => {
    const dir = makeTempDir("nexbot-collector-env-");
    const customBin = path.join(dir, "custom-collector");
    writeFileSync(customBin, "");
    expect(
      resolveCollectorBinary({
        env: { NEX_TOKENDANCE_COLLECTOR_BIN: customBin },
        platform: "darwin",
        arch: "arm64",
      }),
    ).toBe(customBin);
  });
});

describe("CollectorSidecarManager", () => {
  it("isolates data roots & metrics per workspace owner, requires consumed bootstrap before commit, and never touches standalone TokenDance sessions (R10 / P0.03)", async () => {
    const dir = makeTempDir("nexbot-collector-mgr-");
    const fakeBin = path.join(dir, "tokendance-collector");
    writeFileSync(fakeBin, "");
    const metricsDir = path.join(dir, "stream-metrics");
    mkdirSync(metricsDir, { recursive: true });

    const ownerA = { origin: "https://core.test", workspaceCoreId: "ws-a", deviceId: "dev-a" };
    const ownerB = { origin: "https://core.test", workspaceCoreId: "ws-b", deviceId: "dev-b" };
    const sameApiUrl = "https://shared-api.example";

    const managerA = new CollectorSidecarManager({ binaryPath: fakeBin, collectorDir: dir, metricsDir });
    expect(managerA.available()).toBe(true);
    expect(managerA.needsBootstrap(ownerA)).toBe(true);
    // Distinct owners receive strictly isolated collector & metrics subdirectories (P0.03 / P1.11).
    expect(managerA.getCollectorDir(ownerA)).not.toBe(managerA.getCollectorDir(ownerB));
    expect(managerA.getMetricsDir(ownerA)).not.toBe(managerA.getMetricsDir(ownerB));

    // Standalone TokenDance session in the shared base dir must NOT satisfy NexBot ownership AND must NEVER be deleted by NexBot (P0.03).
    const sharedSessionPath = path.join(dir, "collector-session.json");
    writeFileSync(
      sharedSessionPath,
      JSON.stringify({ apiBaseUrl: sameApiUrl, sessionBearer: "tok-standalone", registeredInstallationId: "ins_standalone" }),
    );
    expect(managerA.hasProvenSession(ownerA)).toBe(false);
    expect(managerA.needsBootstrap(ownerA)).toBe(true);

    // Calling applyBootstrap for A writes pending state + nonce bootstrap inside A's isolated owner dir.
    expect(
      await managerA.applyBootstrap(
        { apiBaseUrl: sameApiUrl, sessionBearer: "tok-a", bindingStatusVersion: 1, expiresAt: "" },
        ownerA,
      ),
    ).toBe(true);
    expect(existsSync(sharedSessionPath)).toBe(true);
    expect(managerA.readWorkspaceOwner(ownerA)?.status).toBe("pending");
    const ownerADir = managerA.getCollectorDir(ownerA);
    const ownerASessionPath = path.join(ownerADir, "collector-session.json");
    const ownerABootstrapPath = path.join(ownerADir, "nexbot-bootstrap.json");

    // While nexbot-bootstrap.json is STILL unconsumed on disk, even a fresh session on the same API cannot falsely promote to committed (P0.03)!
    writeFileSync(
      ownerASessionPath,
      JSON.stringify({ apiBaseUrl: sameApiUrl, sessionBearer: "tok-other-writer", registeredInstallationId: "ins_unconsumed" }),
    );
    expect(managerA.hasProvenSession(ownerA)).toBe(false);
    expect(managerA.readWorkspaceOwner(ownerA)?.status).toBe("pending");

    // Stopping managerA while another writer's collector-session.json is STILL on disk MUST mark pending as "cancelled"
    // BEFORE removing bootstrap, so a cold restart can NEVER promote that unconsumed file to committed (P0.03)!
    await managerA.stop();
    expect(existsSync(ownerABootstrapPath)).toBe(false);
    expect(existsSync(ownerASessionPath)).toBe(true);
    const coldAfterCancel = new CollectorSidecarManager({ binaryPath: fakeBin, collectorDir: dir, metricsDir });
    expect(coldAfterCancel.readWorkspaceOwner(ownerA)?.status).toBe("cancelled");
    expect(coldAfterCancel.hasProvenSession(ownerA)).toBe(false);
    expect(coldAfterCancel.needsBootstrap(ownerA)).toBe(true);

    // Start fresh bootstrap for A, then simulate the sidecar genuinely consuming bootstrap (removing nexbot-bootstrap.json)
    // and writing A's fresh registered collector-session.json AFTER bootstrap mtime.
    unlinkSync(ownerASessionPath);
    const managerA2 = new CollectorSidecarManager({ binaryPath: fakeBin, collectorDir: dir, metricsDir });
    await managerA2.applyBootstrap(
      { apiBaseUrl: sameApiUrl, sessionBearer: "tok-a", bindingStatusVersion: 1, expiresAt: "" },
      ownerA,
    );
    const futureTime = new Date(Date.now() + 2000);
    unlinkSync(ownerABootstrapPath);
    writeFileSync(
      ownerASessionPath,
      JSON.stringify({ apiBaseUrl: sameApiUrl, sessionBearer: "tok-a", registeredInstallationId: "ins_owner_a" }),
    );
    utimesSync(ownerASessionPath, futureTime, futureTime);
    await managerA2.stop();
    const restartedA = new CollectorSidecarManager({ binaryPath: fakeBin, collectorDir: dir, metricsDir });
    expect(restartedA.hasProvenSession(ownerA)).toBe(true);
    expect(restartedA.readWorkspaceOwner(ownerA)?.status).toBe("committed");
    expect(restartedA.needsBootstrap(ownerA)).toBe(false);

    // Switching the SAME manager from ownerA (sameApiUrl) to pre-committed ownerB (api-b.example) never leaks A's apiBaseUrl (R3.01).
    const ownerBDir = restartedA.getCollectorDir(ownerB);
    const ownerBSessionPath = path.join(ownerBDir, "collector-session.json");
    const ownerBBootstrapPath = path.join(ownerBDir, "nexbot-bootstrap.json");
    const bootstrapB = new CollectorSidecarManager({ binaryPath: fakeBin, collectorDir: dir, metricsDir });
    await bootstrapB.applyBootstrap(
      { apiBaseUrl: "https://api-b.example", sessionBearer: "tok-b-ok", bindingStatusVersion: 1, expiresAt: "" },
      ownerB,
    );
    unlinkSync(ownerBBootstrapPath);
    writeFileSync(
      ownerBSessionPath,
      JSON.stringify({ apiBaseUrl: "https://api-b.example", sessionBearer: "tok-b-ok", registeredInstallationId: "ins_owner_b" }),
    );
    utimesSync(ownerBSessionPath, new Date(Date.now() + 2000), new Date(Date.now() + 2000));
    await bootstrapB.stop();
    expect(restartedA.hasProvenSession(ownerB)).toBe(true);
    await restartedA.ensureRunning(ownerB);
    // Still isolated: A's committed session and standalone TokenDance's shared session remain completely intact!
    expect(restartedA.hasProvenSession(ownerA)).toBe(true);
    expect(existsSync(sharedSessionPath)).toBe(true);
    await restartedA.stop();

    // Same-API account C starts cold: isolated directory has zero access to A's session or A's metrics!
    const ownerC = { origin: "https://core.test", workspaceCoreId: "ws-c", deviceId: "dev-c" };
    writeFileSync(path.join(restartedA.getMetricsDir(ownerA)!, "claude.jsonl"), '{"id":"sample-a"}\n');
    const restartedC = new CollectorSidecarManager({ binaryPath: fakeBin, collectorDir: dir, metricsDir });
    expect(restartedC.hasSavedSession(ownerC)).toBe(false);
    expect(restartedC.hasProvenSession(ownerC)).toBe(false);
    expect(restartedC.needsBootstrap(ownerC)).toBe(true);

    // Session older than 6h or externally modified requires fresh bootstrap
    const staleDate = new Date(Date.now() - 7 * 60 * 60 * 1000);
    utimesSync(ownerASessionPath, staleDate, staleDate);
    expect(restartedC.needsBootstrap(ownerA)).toBe(true);

    writeFileSync(
      ownerASessionPath,
      JSON.stringify({ apiBaseUrl: sameApiUrl, sessionBearer: "tok-tampered", registeredInstallationId: "ins_tampered" }),
    );
    expect(restartedC.hasProvenSession(ownerA)).toBe(false);
    expect(restartedC.needsBootstrap(ownerA)).toBe(true);

    // Even when standalone TokenDance owns base dir, owner() reports "tokendance"
    writeFileSync(path.join(dir, "collector-owner.json"), JSON.stringify({ owner: "tokendance", pid: 1234 }));
    expect(restartedC.owner()).toBe("tokendance");
  });

  it("stays completely inert in disabled fixture mode and aligns custom metricsDir", async () => {
    const dir = makeTempDir("nexbot-collector-fixture-");
    const fakeBin = path.join(dir, "tokendance-collector");
    writeFileSync(fakeBin, "");
    const metricsDir = path.join(dir, "stream-metrics");

    const disabled = new CollectorSidecarManager({
      binaryPath: fakeBin,
      collectorDir: path.join(dir, "isolated"),
      metricsDir,
      disabled: true,
    });
    expect(disabled.available()).toBe(false);
    expect(disabled.owner()).toBe("none");
    expect(disabled.installationId()).toBeUndefined();
    expect(disabled.needsBootstrap("any")).toBe(false);
    expect(disabled.getMetricsDir()).toBe(metricsDir);
    expect(
      await disabled.applyBootstrap(
        { apiBaseUrl: "https://example.com", sessionBearer: "tok", bindingStatusVersion: 1, expiresAt: "" },
        "any",
      ),
    ).toBe(false);
    expect(disabled.hasSavedSession("any")).toBe(false);
    expect(disabled.readWorkspaceOwner("any")).toBeNull();
  });

  it("uses owner-specific --api-base on switch and never spawns after concurrent stop() during exit wait (R3.01)", async () => {
    const dir = makeTempDir("nexbot-collector-r301-");
    const fakeBin = path.join(dir, "tokendance-collector");
    writeFileSync(fakeBin, "");
    const metricsDir = path.join(dir, "stream-metrics");
    mkdirSync(metricsDir, { recursive: true });

    const ownerA = { origin: "https://core.test", workspaceCoreId: "ws-a", deviceId: "dev-a" };
    const ownerB = { origin: "https://core.test", workspaceCoreId: "ws-b", deviceId: "dev-b" };

    interface MockChild extends EventEmitter {
      pid: number;
      killed: boolean;
      exitCode: number | null;
      signalCode: NodeJS.Signals | null;
      kill: (signal?: NodeJS.Signals | number) => boolean;
      unref: () => void;
      releaseExit: () => void;
      killCalls: Array<NodeJS.Signals | number | undefined>;
    }

    const spawned: Array<{ args: string[]; child: MockChild }> = [];
    let holdExitForNext = false;
    let nextPid = 41000;
    const mockSpawn = ((_cmd: string, args: readonly string[] = [], _opts?: SpawnOptions) => {
      const ee = new EventEmitter() as MockChild;
      ee.pid = nextPid++;
      ee.killed = false;
      ee.exitCode = null;
      ee.signalCode = null;
      ee.killCalls = [];
      ee.unref = () => {};
      const finish = () => {
        if (ee.exitCode !== null || ee.signalCode !== null) return;
        ee.exitCode = 0;
        ee.emit("exit", 0, null);
      };
      ee.releaseExit = finish;
      ee.kill = (sig?: NodeJS.Signals | number) => {
        ee.killed = true;
        ee.killCalls.push(sig);
        if (!holdExitForNext) finish();
        return true;
      };
      spawned.push({ args: [...args], child: ee });
      return ee as unknown as ChildProcess;
    }) as unknown as NonNullable<CollectorSidecarOptions["spawnProcess"]>;

    const mgr = new CollectorSidecarManager({ binaryPath: fakeBin, collectorDir: dir, metricsDir, spawnProcess: mockSpawn });

    // Pre-commit ownerB in its isolated dir with api-b.example (different from ownerA's api-a.example).
    const ownerBDir = mgr.getCollectorDir(ownerB);
    const bootstrapB = new CollectorSidecarManager({ binaryPath: fakeBin, collectorDir: dir, metricsDir, spawnProcess: mockSpawn });
    await bootstrapB.applyBootstrap(
      { apiBaseUrl: "https://api-b.example", sessionBearer: "tok-b", bindingStatusVersion: 1, expiresAt: "" },
      ownerB,
    );
    unlinkSync(path.join(ownerBDir, "nexbot-bootstrap.json"));
    const sessionBPath = path.join(ownerBDir, "collector-session.json");
    writeFileSync(
      sessionBPath,
      JSON.stringify({ apiBaseUrl: "https://api-b.example", sessionBearer: "tok-b", registeredInstallationId: "ins_b" }),
    );
    utimesSync(sessionBPath, new Date(Date.now() + 2000), new Date(Date.now() + 2000));
    await bootstrapB.stop();
    spawned.length = 0;

    // 1. Bootstrap ownerA in `mgr` with api-a.example, then switch the SAME `mgr` to ownerB.
    await mgr.applyBootstrap(
      { apiBaseUrl: "https://api-a.example", sessionBearer: "tok-a", bindingStatusVersion: 1, expiresAt: "" },
      ownerA,
    );
    expect(spawned).toHaveLength(1);
    expect(spawned[0]!.args).toContain("--api-base=https://api-a.example");
    expect(spawned[0]!.args).toContain(`--data-root=${mgr.getCollectorDir(ownerA)}`);

    await mgr.ensureRunning(ownerB);
    expect(spawned).toHaveLength(2);
    expect(spawned[1]!.args).toContain("--api-base=https://api-b.example");
    expect(spawned[1]!.args).not.toContain("--api-base=https://api-a.example");
    expect(spawned[1]!.args).toContain(`--data-root=${ownerBDir}`);

    // 2. Now hold child exit on B, start a concurrent switch back to A AND call stop() while B is still exiting.
    //    After B exits, `mgr` MUST NOT spawn A!
    const ownerADir = mgr.getCollectorDir(ownerA);
    unlinkSync(path.join(ownerADir, "nexbot-bootstrap.json"));
    const sessionAPath = path.join(ownerADir, "collector-session.json");
    writeFileSync(
      sessionAPath,
      JSON.stringify({ apiBaseUrl: "https://api-a.example", sessionBearer: "tok-a", registeredInstallationId: "ins_a" }),
    );
    utimesSync(sessionAPath, new Date(Date.now() + 2000), new Date(Date.now() + 2000));
    const childB = spawned[1]!.child;
    holdExitForNext = true;
    const switchPromise = mgr.ensureRunning(ownerA);
    // Let ensureRunning enter stopChildAndWait() and signal childB
    await new Promise((resolve) => setTimeout(resolve, 15));
    expect(childB.killed).toBe(true);
    const stopPromise = mgr.stop();
    // Release childB exit -> both switchPromise and stopPromise settle, with ZERO new spawns!
    childB.releaseExit();
    await Promise.all([switchPromise, stopPromise]);
    expect(spawned).toHaveLength(2);
  });

  it("classifies collector stderr lines and tracks bootstrap failure state", () => {
    expect(classifyCollectorStderr("HTTP 409 Conflict: device.userMismatch")).toBe("register_conflict");
    expect(classifyCollectorStderr("v3 sidecar device registration deferred: 409 DEVICE_PUBLIC_KEY_CONFLICT")).toBe("register_conflict");
    expect(classifyCollectorStderr("device.publicKeyConflict: device public key conflict")).toBe("register_conflict");
    expect(classifyCollectorStderr("error: installation already registered to another user")).toBe("register_conflict");
    expect(classifyCollectorStderr("HTTP 401 Unauthorized: invalid_grant")).toBe("register_unauthorized");
    expect(classifyCollectorStderr("AUTH_INVALID_GRANT: auth.grantSessionExpired")).toBe("register_unauthorized");
    expect(classifyCollectorStderr("failed to acquire collector.lock: resource busy")).toBe("lock_held");
    expect(classifyCollectorStderr("tokendance-collector: collector already running")).toBe("lock_held");
    expect(classifyCollectorStderr("another collector is already running")).toBe("lock_held");
    expect(classifyCollectorStderr("info: flushed 12 usage events")).toBeUndefined();

    const dir = makeTempDir("nexbot-collector-err-");
    const fakeBin = path.join(dir, "tokendance-collector");
    writeFileSync(fakeBin, "");
    let changes = 0;
    const manager = new CollectorSidecarManager({
      binaryPath: fakeBin,
      collectorDir: dir,
      onChange: () => { changes += 1; },
    });
    expect(manager.error()).toBeUndefined();
    manager.noteBootstrapFailure();
    expect(manager.error()).toBe("bootstrap_failed");
    expect(changes).toBe(1);
    manager.clearBootstrapFailure();
    expect(manager.error()).toBeUndefined();
    expect(changes).toBe(2);
  });

  it("forwards local system proxy to CLI quota env vars without overriding collector HTTP_PROXY", async () => {
    const dir = makeTempDir("nexbot-collector-proxy-");
    const fakeBin = path.join(dir, "tokendance-collector");
    writeFileSync(fakeBin, "");
    const metricsDir = path.join(dir, "stream-metrics");
    mkdirSync(metricsDir, { recursive: true });

    const seenEnvs: Array<NodeJS.ProcessEnv | undefined> = [];
    const mockSpawn = ((_bin: string, _args: readonly string[], opts?: SpawnOptions) => {
      seenEnvs.push(opts?.env);
      const ee = new EventEmitter() as EventEmitter & {
        pid: number;
        killed: boolean;
        exitCode: number | null;
        signalCode: NodeJS.Signals | null;
        stderr: EventEmitter;
        kill(sig?: NodeJS.Signals | number): boolean;
        unref(): void;
      };
      ee.pid = 70001;
      ee.killed = false;
      ee.exitCode = null;
      ee.signalCode = null;
      ee.stderr = new EventEmitter();
      ee.unref = () => {};
      ee.kill = () => {
        ee.killed = true;
        if (ee.exitCode === null) {
          ee.exitCode = 0;
          ee.emit("exit", 0, null);
        }
        return true;
      };
      return ee as unknown as ChildProcess;
    }) as unknown as NonNullable<CollectorSidecarOptions["spawnProcess"]>;

    const owner = { origin: "https://core.test", workspaceCoreId: "ws-proxy", deviceId: "dev-proxy" };
    const mgr = new CollectorSidecarManager({
      binaryPath: fakeBin,
      collectorDir: dir,
      metricsDir,
      platform: "darwin",
      spawnProcess: mockSpawn,
      systemProxy: async () => ({
        HTTP_PROXY: "http://127.0.0.1:12001",
        http_proxy: "http://127.0.0.1:12001",
        HTTPS_PROXY: "http://127.0.0.1:12001",
        https_proxy: "http://127.0.0.1:12001",
        NO_PROXY: "localhost,127.0.0.1,::1",
        no_proxy: "localhost,127.0.0.1,::1",
      }),
    });

    await mgr.applyBootstrap(
      { apiBaseUrl: "https://www.nexorai.com.cn/token-dance", sessionBearer: "tok-p", bindingStatusVersion: 1, expiresAt: "" },
      owner,
    );
    expect(seenEnvs).toHaveLength(1);
    expect(seenEnvs[0]?.NEXBOT_CLI_HTTP_PROXY).toBe("http://127.0.0.1:12001");
    expect(seenEnvs[0]?.NEXBOT_CLI_HTTPS_PROXY).toBe("http://127.0.0.1:12001");
    expect(seenEnvs[0]?.NEXBOT_CLI_NO_PROXY).toBe("localhost,127.0.0.1,::1");
    expect(seenEnvs[0]?.HTTP_PROXY).toBe(process.env.HTTP_PROXY);
    expect(seenEnvs[0]?.HTTPS_PROXY).toBe(process.env.HTTPS_PROXY);
    await mgr.stop();
  });
});
