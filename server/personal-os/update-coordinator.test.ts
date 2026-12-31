import { randomBytes, randomUUID } from "node:crypto";
import { EventEmitter } from "node:events";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { ProfileLockManager, isStopDesired } from "./daemon-locks.ts";
import type { PeerAuthPolicy } from "./daemon-ipc.ts";
import {
  buildRuntimeManifest,
  RUNTIME_MANIFEST_FILENAME,
} from "./runtime-manifest.ts";
import {
  createAesKeySafeStorage,
  NexBotDesktopDaemon,
  type CoreRequestFn,
} from "./desktop-daemon.ts";
import {
  completeSwappedUpdateHandoff,
  executeUpdateHandoff,
  HANDOFF_JOURNAL_FILENAME,
  inspectInstallProfilesForHandoff,
  readHandoffJournalStrict,
  writeHandoffJournalAtomic,
  type CoordinatorIpcHandle,
  type HandoffJournal,
  type HandoffStatusReply,
  type LaunchDaemonRequest,
} from "./update-coordinator.ts";
import {
  publicUpdateState,
  handoffIssue,
  buildInstallerAfterExitPlan,
  buildUpdateRelaunchArgs,
  finalizeWindowsUpdateHandoffAfterBoot,
  prepareWindowsUpdateHandoff,
  preservePreviousRuntimeSnapshot,
  resolveHandoffJournalPath,
  runInstallerAfterExit,
} from "../../electron/nex-client-update.mjs";
import {
  buildWindowsAutostartCommand,
  disableWindowsAutostart,
  enableWindowsAutostart,
  isNormalizedDefaultProfile,
  queryWindowsAutostart,
  WIN_AUTOSTART_REG_KEY,
  WIN_AUTOSTART_VALUE_NAME,
} from "../../electron/win-autostart.mjs";
import { registerInstallProfile } from "../../electron/nex-client-daemon.mjs";
import { requiredRuntimeFilesForPlatform } from "../../electron/runtime-manifest-verify.mjs";

const cleanups: Array<() => Promise<void> | void> = [];
afterEach(async () => {
  for (const fn of cleanups.splice(0).reverse()) {
    await fn();
  }
});

function makeTempDir(prefix: string): string {
  const dir = mkdtempSync(path.join(os.tmpdir(), prefix));
  cleanups.push(() => rmSync(dir, { recursive: true, force: true }));
  return dir;
}

function makeTestIpcEndpoint(dir: string, name: string): string {
  if (process.platform === "win32") {
    return `\\\\.\\pipe\\nexbot-s3-${process.pid}-${name}-${randomBytes(4).toString("hex")}`;
  }
  return path.join(dir, `${name}.sock`);
}

// Intercept only the OS process boundary. Keep the production launcher, paths, args and lock checks.
function mockDaemonSpawn(pid: number, ready: () => Promise<void>) {
  const child = Object.assign(new EventEmitter(), { pid });
  void ready().then(() => child.emit("spawn"), (error) => child.emit("error", error));
  return child;
}

function makeRuntimeFixture(
  rootDir: string,
  name: string,
  appVersion: string,
  // Use the full installer layout even on non-Windows runners. Runtime backups verify every entry.
  files: Record<string, string> = Object.fromEntries(
    requiredRuntimeFilesForPlatform("win32").map((file) => [file, `${appVersion}: ${file}\n`]),
  ),
): {
  runtimeDir: string;
  manifestPath: string;
  trustedManifestCopy: string;
  rootDigest: string;
} {
  const runtimeDir = path.join(rootDir, name);
  for (const [rel, content] of Object.entries(files)) {
    const abs = path.join(runtimeDir, rel);
    mkdirSync(path.dirname(abs), { recursive: true });
    writeFileSync(abs, content, "utf8");
  }
  const manifest = buildRuntimeManifest(runtimeDir, {
    appVersion,
    platform: process.platform,
    arch: process.arch,
  });
  const manifestPath = path.join(runtimeDir, RUNTIME_MANIFEST_FILENAME);
  writeFileSync(manifestPath, JSON.stringify(manifest, null, 2) + "\n", "utf8");
  const trustedManifestCopy = path.join(rootDir, `${name}-trusted-manifest.json`);
  writeFileSync(trustedManifestCopy, JSON.stringify(manifest, null, 2) + "\n", "utf8");
  return {
    runtimeDir,
    manifestPath,
    trustedManifestCopy,
    rootDigest: manifest.rootDigest,
  };
}

it("backs up only verified runtime files under Chinese Windows profile paths", () => {
  const root = makeTempDir("nexbot-更新-");
  const nested = "资源/工具 说明.txt";
  const fixture = makeRuntimeFixture(root, "旧版运行环境", "1.0.0", {
    ...Object.fromEntries(requiredRuntimeFilesForPlatform("win32").map((file) => [file, file])),
    [nested]: "中文内容",
  });
  writeFileSync(path.join(fixture.runtimeDir, "untracked.tmp"), "not in manifest");
  const options = {
    sourceRuntimeDir: fixture.runtimeDir,
    rootDigest: fixture.rootDigest,
    backupBaseDir: path.join(root, "用户", "张三", "运行时备份"),
    version: "1.0.0",
  };
  const snapshot = preservePreviousRuntimeSnapshot(options);
  expect(readFileSync(path.join(snapshot.previousVersionPath, nested), "utf8")).toBe("中文内容");
  expect(readFileSync(snapshot.previousManifestPath)).toEqual(readFileSync(fixture.manifestPath));
  expect(existsSync(path.join(snapshot.previousVersionPath, "untracked.tmp"))).toBe(false);
  expect(preservePreviousRuntimeSnapshot(options)).toEqual(snapshot);
  writeFileSync(path.join(fixture.runtimeDir, nested), "已更改");
  expect(() => preservePreviousRuntimeSnapshot(options)).toThrow(/无法保留旧版运行时备份/);
});

function makeTestIpcPolicy(): PeerAuthPolicy {
  return {
    platform: "linux",
    expectedUid: 1000,
    requireCodeSignature: false,
    fixtureMode: true,
    allowedFixturePids: [process.pid],
  };
}

function makeMockIpc(overrides: Partial<CoordinatorIpcHandle> = {}): CoordinatorIpcHandle {
  return {
    ping: async () => ({ ok: true, pid: process.pid, tier: "update_coordinator" }),
    handoffStatus: async (): Promise<HandoffStatusReply> => ({
      draining: false,
      desiredState: "active",
      localReady: true,
      runtimeLockHeld: true,
      dbReady: true,
      endpointsReclaimed: true,
      hasLiveHerdrTerminals: false,
      workload: { activeCommands: 0, activeCliSessions: 0, pendingApprovals: 0, activeTotal: 0 },
      daemonPid: process.pid,
      daemonCreateTime: "ct-mock",
      appVersion: "1.1.0",
    }),
    enterDraining: async () => ({ ok: true, daemonPid: process.pid, daemonCreateTime: "ct-old" }),
    cancelDraining: async () => ({ ok: true }),
    prepareHandoff: async () => ({ ok: true, handoffPrepared: true, daemonPid: process.pid, daemonCreateTime: "ct-old" }),
    close: () => {},
    ...overrides,
  };
}

describe("Stage 3 Update Coordinator & Handoff Journal (P0-04 / R08 / F03)", () => {
  it("limits Windows update IPC to public state even on cross-profile failures", () => {
    const secret = "C:\\Users\\other-account\\token?signature=private";
    expect(publicUpdateState({ status: "ready", version: secret, notes: secret, error: secret, issue: secret,
      current: "0.9.122", progress: 2, canCancel: true })).toEqual({ status: "ready", current: "0.9.122", progress: 1, issue: "network" });
    expect(handoffIssue("profile_cleanup_pending")).toBe("cleanup");
    expect(handoffIssue("profile_scope_unverified")).toBe("scope");
    expect(handoffIssue("profile_ledger_corrupt")).toBe("profile");
    expect(handoffIssue(secret)).toBe("handoff");
  });

  it.each(["finish", "race", "stop", "login", "package", "profiles", "unreachable", "cancel-drain", "release-failed", "quit", "prepare-failed"] as const)(
    "waits for Windows work outside draining and revalidates the original handoff: %s", async (scenario) => {
      const root = makeTempDir("nex-win-idle-");
      const profileDir = path.join(root, "working");
      const locks = new ProfileLockManager(profileDir);
      const lock = await locks.acquireRuntimeLock();
      cleanups.push(() => { lock.release(); });
      const profiles = [profileDir];
      const events: string[] = [];
      let busy = scenario !== "race";
      let draining = false;
      let current = true;
      const ipc = makeMockIpc({
        handoffStatus: async () => {
          if (scenario === "unreachable") throw new Error("IPC closed");
          const status = await makeMockIpc().handoffStatus();
          return { ...status, draining, workload: { ...status.workload, activeCliSessions: +busy, activeTotal: +busy } };
        },
        enterDraining: async () => {
          expect(busy).toBe(false);
          events.push("drain");
          draining = true;
          if (scenario === "cancel-drain" || scenario === "release-failed") current = false;
          return { ok: true, daemonPid: process.pid };
        },
        cancelDraining: async () => {
          events.push("cancel");
          if (scenario === "release-failed") return { ok: false };
          draining = false;
          return { ok: true };
        },
        prepareHandoff: async () => {
          events.push("prepare");
          if (scenario === "prepare-failed") return { ok: false, reason: "busy" };
          if (scenario === "race" && !events.includes("wait")) return { ok: false, reason: "workload_not_drained" };
          lock.release();
          return { ok: true, handoffPrepared: true };
        },
      });
      const result = await prepareWindowsUpdateHandoff({
        daemonModule: { ProfileLockManager, isStopDesired, inspectInstallProfilesForHandoff, writeHandoffJournalAtomic },
        installDir: root, localAppData: root, fallbackProfileDir: profileDir,
        listProfilesStrict: () => ({ ok: true, profiles }),
        connectIpc: async () => ipc,
        launchInstaller: async () => { events.push("swap"); },
        drainTimeoutMs: 0,
        idleWait: {
          pollIntervalMs: 1,
          stillCurrent: () => current,
          beforeCommit: async () => { if (scenario === "quit") current = false; },
          onWaiting: async () => {
            expect(draining).toBe(false);
            expect(events).not.toContain("wait");
            events.push("wait");
            busy = false;
            if (scenario === "stop") await locks.submitStopIntent({ targetState: "stopped_by_user" });
            if (scenario === "login") current = false;
            if (scenario === "profiles") profiles.push(path.join(root, "new-profile"));
          },
          verifyInstaller: async () => { events.push("verify"); return scenario !== "package"; },
        },
      });
      if (scenario === "finish" || scenario === "race") {
        expect(result.ok).toBe(true);
        expect(events).toEqual([
          ...(scenario === "race" ? ["drain", "prepare", "cancel"] : []),
          "wait", "verify", "drain", "prepare", "swap",
        ]);
      } else {
        expect(result).toMatchObject({ ok: false, reason: {
          stop: "stop_intent_preempted", package: "installer_changed", login: "handoff_changed",
          profiles: "handoff_changed", unreachable: "handoff_status_unverified",
          "cancel-drain": "handoff_changed", "release-failed": "drain_release_unverified", quit: "handoff_changed", "prepare-failed": "busy",
        }[scenario] });
        if (scenario === "release-failed") {
          expect(result.status).toBe("blocked_unverified");
          expect(events).not.toContain("prepare");
        } else if (["cancel-drain", "quit", "prepare-failed"].includes(scenario)) {
          expect(events.at(-1)).toBe("cancel");
          expect(draining).toBe(false);
          if (scenario !== "prepare-failed") expect(events).not.toContain("prepare");
        } else expect(events).not.toContain("drain");
        expect(events).not.toContain("swap");
        expect(lock.isHeld()).toBe(true);
      }
    },
  );

  it("validates handoff-journal.json strictly and rejects symlinks, corrupt JSON, and invalid digests", () => {
    const dir = makeTempDir("nex-s3-journal-");
    const journalPath = path.join(dir, HANDOFF_JOURNAL_FILENAME);
    expect(readHandoffJournalStrict(journalPath)).toBeNull();

    const valid: HandoffJournal = {
      version: 1,
      handoffId: randomUUID(),
      targetVersion: "0.3.0",
      authorizedCandidatePath: path.join(dir, "cand"),
      candidateManifestPath: path.join(dir, "cand-manifest.json"),
      candidateAnchorRootDigest: "a".repeat(64),
      previousVersionPath: path.join(dir, "prev"),
      previousManifestPath: path.join(dir, "prev-manifest.json"),
      previousAnchorRootDigest: "b".repeat(64),
      installDir: path.join(dir, "install"),
      profiles: [],
      stopIntent: false,
      phase: "inspecting",
      startedAt: Date.now(),
      updatedAt: Date.now(),
      error: null,
    };
    writeHandoffJournalAtomic(journalPath, valid);
    expect(readHandoffJournalStrict(journalPath)).toEqual(valid);

    // The rollback cause is a stage code, never a raw exception or profile path.
    writeHandoffJournalAtomic(journalPath, { ...valid, rollbackReason: "failed: /profile" });
    expect(() => readHandoffJournalStrict(journalPath)).toThrow();

    // Corrupt JSON -> fail closed
    writeFileSync(journalPath, "{not-valid-json", "utf8");
    expect(() => readHandoffJournalStrict(journalPath)).toThrow();

    // Invalid anchor digest -> fail closed
    writeFileSync(journalPath, JSON.stringify({ ...valid, candidateAnchorRootDigest: "short" }), "utf8");
    expect(() => readHandoffJournalStrict(journalPath)).toThrow();

    // Symlink target -> fail closed
    if (process.platform !== "win32") {
      const target = path.join(dir, "other.json");
      writeFileSync(target, JSON.stringify(valid), "utf8");
      const linkPath = path.join(dir, "link-journal.json");
      symlinkSync(target, linkPath);
      expect(() => readHandoffJournalStrict(linkPath)).toThrow();
    }
  });

  it("performs direct swap ONLY when all registered profiles are idle, and drains closed-GUI active Profile A when Profile B initiates update (F03)", async () => {
    const root = makeTempDir("nex-s3-cross-profile-");
    const profileA = path.join(root, "profile-a");
    const profileB = path.join(root, "profile-b");
    mkdirSync(profileA, { recursive: true });
    mkdirSync(profileB, { recursive: true });
    const prev = makeRuntimeFixture(root, "prev", "0.2.83");
    const cand = makeRuntimeFixture(root, "cand", "0.2.84");

    // 1. All profiles idle -> direct swap with zero draining calls.
    const directJournal = path.join(root, "handoff-direct.json");
    let directSwapped = false;
    let directConnects = 0;
    const directRes = await executeUpdateHandoff({
      journalPath: directJournal,
      installDir: path.join(root, "app"),
      targetVersion: "0.2.84",
      authorizedCandidatePath: cand.runtimeDir,
      candidateManifestPath: cand.trustedManifestCopy,
      candidateAnchorRootDigest: cand.rootDigest,
      previousVersionPath: prev.runtimeDir,
      previousManifestPath: prev.trustedManifestCopy,
      previousAnchorRootDigest: prev.rootDigest,
      listProfilesStrict: () => ({ ok: true, profiles: [profileA, profileB] }),
      connectIpc: async () => {
        directConnects += 1;
        return makeMockIpc();
      },
      swapPackage: async ({ allIdle }) => {
        expect(allIdle).toBe(true);
        directSwapped = true;
      },
      launchDaemon: async () => ({ pid: 99999, processCreateTime: "ct-none" }),
      pollIntervalMs: 10,
    });
    expect(directRes.ok).toBe(true);
    expect(directRes.status).toBe("committed");
    expect(directRes.directSwap).toBe(true);
    expect(directSwapped).toBe(true);
    expect(directConnects).toBe(0);

    // A Windows direct swap has no active daemon to expose a failed install.
    const stale = await completeSwappedUpdateHandoff({
      journalPath: directJournal,
      journal: { ...directRes.journal, phase: "swapping" },
      installedVersion: "0.2.83",
      connectIpc: async () => { throw new Error("unexpected IPC"); },
      launchDaemon: async () => { throw new Error("unexpected launch"); },
    });
    expect(stale).toMatchObject({ ok: false, status: "failed", reason: "installed_version_mismatch" });
    expect(readHandoffJournalStrict(directJournal)?.phase).toBe("failed");

    // 2. Profile A has NO GUI open, holds `runtime.lock` with an in-flight command; Profile B is idle and triggers update!
    const locksA = new ProfileLockManager(profileA);
    const runtimeLockA = await locksA.acquireRuntimeLock();
    cleanups.push(() => { runtimeLockA.release(); });

    let workloadA = 1;
    let enteredDrainingOnA = false;
    let preparedOnA = false;
    let swappedAfterDrain = false;
    const launchedProfiles: LaunchDaemonRequest[] = [];
    let candidateLockA: Awaited<ReturnType<ProfileLockManager["acquireRuntimeLock"]>> | null = null;
    cleanups.push(() => { candidateLockA?.release(); });

    const activeJournal = path.join(root, "handoff-active.json");
    const activeRes = await executeUpdateHandoff({
      journalPath: activeJournal,
      installDir: path.join(root, "app"),
      targetVersion: "0.2.84",
      authorizedCandidatePath: cand.runtimeDir,
      candidateManifestPath: cand.trustedManifestCopy,
      candidateAnchorRootDigest: cand.rootDigest,
      previousVersionPath: prev.runtimeDir,
      previousManifestPath: prev.trustedManifestCopy,
      previousAnchorRootDigest: prev.rootDigest,
      listProfilesStrict: () => ({ ok: true, profiles: [profileA, profileB] }),
      connectIpc: async (dir) => {
        expect(dir).toBe(profileA);
        if (!swappedAfterDrain) {
          return makeMockIpc({
            enterDraining: async () => {
              enteredDrainingOnA = true;
              return { ok: true, daemonPid: 11111, daemonCreateTime: "ct-old-a" };
            },
            handoffStatus: async () => {
              const current = workloadA;
              if (workloadA > 0) workloadA -= 1;
              return {
                draining: true,
                desiredState: "draining",
                localReady: true,
                runtimeLockHeld: true,
                dbReady: true,
                endpointsReclaimed: true,
                hasLiveHerdrTerminals: false,
                workload: { activeCommands: current, activeCliSessions: 0, pendingApprovals: 0, activeTotal: current },
                daemonPid: 11111,
                daemonCreateTime: "ct-old-a",
              };
            },
            prepareHandoff: async () => {
              preparedOnA = true;
              runtimeLockA.release();
              return { ok: true, handoffPrepared: true, daemonPid: 11111, daemonCreateTime: "ct-old-a" };
            },
          });
        }
        return makeMockIpc({
          handoffStatus: async () => ({
            draining: false,
            desiredState: "active",
            localReady: true,
            runtimeLockHeld: true,
            dbReady: true,
            endpointsReclaimed: true,
            hasLiveHerdrTerminals: true,
            endpoints: {
              streamObserver: { enabled: true, listening: true, expectedPort: 45123, actualPort: 45123, reclaimed: true },
              hookServer: { listening: true, reclaimed: true },
              hasLiveHerdrTerminals: true,
              allReclaimed: true,
            },
            workload: { activeCommands: 0, activeCliSessions: 0, pendingApprovals: 0, activeTotal: 0 },
            daemonPid: 22222,
            daemonCreateTime: "ct-cand-a",
            appVersion: "0.2.84",
          }),
        });
      },
      swapPackage: async ({ allIdle }) => {
        expect(allIdle).toBe(false);
        expect(enteredDrainingOnA).toBe(true);
        expect(preparedOnA).toBe(true);
        swappedAfterDrain = true;
      },
      launchDaemon: async (req) => {
        launchedProfiles.push(req);
        candidateLockA = await locksA.acquireRuntimeLock();
        return { pid: 22222, processCreateTime: "ct-cand-a" };
      },
      verifyProcessExited: async () => "alive_or_unverified",
      pollIntervalMs: 10,
    });

    expect(activeRes.ok).toBe(true);
    expect(activeRes.status).toBe("committed");
    expect(activeRes.directSwap).toBe(false);
    expect(enteredDrainingOnA).toBe(true);
    expect(preparedOnA).toBe(true);
    expect(launchedProfiles).toHaveLength(1);
    expect(launchedProfiles[0]?.profileDir).toBe(profileA);
    expect(launchedProfiles[0]?.kind).toBe("candidate");
    expect(readHandoffJournalStrict(activeJournal)?.phase).toBe("committed");

    // 3. Registry enumeration failure -> fail-closed defer, zero swap!
    const inspFail = await inspectInstallProfilesForHandoff({
      listProfilesStrict: () => ({ ok: false, profiles: [], error: "registry_corrupt" }),
    });
    expect(inspFail.canProceed).toBe(false);
    expect(inspFail.reason).toBe("profile_registry_unverified");
  });

  it("cancels draining and keeps previous Daemon active when pre-lock safepoint wait times out", async () => {
    const root = makeTempDir("nex-s3-drain-timeout-");
    const profileDir = path.join(root, "profile");
    mkdirSync(profileDir, { recursive: true });
    const prev = makeRuntimeFixture(root, "prev", "0.2.83");
    const cand = makeRuntimeFixture(root, "cand", "0.2.84");

    const locks = new ProfileLockManager(profileDir);
    const lock = await locks.acquireRuntimeLock();
    cleanups.push(() => { lock.release(); });

    let cancelCalled = false;
    let swapCalled = false;
    const res = await executeUpdateHandoff({
      journalPath: path.join(root, HANDOFF_JOURNAL_FILENAME),
      installDir: path.join(root, "app"),
      targetVersion: "0.2.84",
      authorizedCandidatePath: cand.runtimeDir,
      candidateManifestPath: cand.trustedManifestCopy,
      candidateAnchorRootDigest: cand.rootDigest,
      previousVersionPath: prev.runtimeDir,
      previousManifestPath: prev.trustedManifestCopy,
      previousAnchorRootDigest: prev.rootDigest,
      listProfilesStrict: () => ({ ok: true, profiles: [profileDir] }),
      connectIpc: async () =>
        makeMockIpc({
          handoffStatus: async () => ({
            draining: true,
            desiredState: "draining",
            localReady: true,
            runtimeLockHeld: true,
            dbReady: true,
            workload: { activeCommands: 1, activeCliSessions: 1, pendingApprovals: 0, activeTotal: 2 },
            daemonPid: 11111,
          }),
          cancelDraining: async () => {
            cancelCalled = true;
            return { ok: true };
          },
        }),
      swapPackage: async () => {
        swapCalled = true;
      },
      launchDaemon: async () => ({ pid: 22222, processCreateTime: "ct-cand" }),
      drainTimeoutMs: 60,
      pollIntervalMs: 10,
    });

    expect(res.ok).toBe(false);
    expect(res.status).toBe("deferred");
    expect(res.reason).toBe("drain_timeout");
    expect(cancelCalled).toBe(true);
    expect(swapCalled).toBe(false);
    expect(res.journal.phase).toBe("deferred");
  });

  it("rolls back cleanly on candidate crash AND on candidate stuck-holding-runtime.lock timeout using verified (pid, createTime) kill and preserved previous manifest (F03)", async () => {
    // Subcase A: candidate crashes before local ready
    const rootA = makeTempDir("nex-s3-cand-crash-");
    const profileA = path.join(rootA, "profile");
    mkdirSync(profileA, { recursive: true });
    const prevA = makeRuntimeFixture(rootA, "prev", "0.2.83");
    const candA = makeRuntimeFixture(rootA, "cand", "0.2.84");
    const locksA = new ProfileLockManager(profileA);
    const oldLockA = await locksA.acquireRuntimeLock();
    cleanups.push(() => { oldLockA.release(); });

    let restoredPkgA = false;
    let rolledBackLockA: Awaited<ReturnType<ProfileLockManager["acquireRuntimeLock"]>> | null = null;
    cleanups.push(() => { rolledBackLockA?.release(); });
    const launchesA: LaunchDaemonRequest[] = [];

    const resA = await executeUpdateHandoff({
      journalPath: path.join(rootA, HANDOFF_JOURNAL_FILENAME),
      installDir: path.join(rootA, "app"),
      targetVersion: "0.2.84",
      authorizedCandidatePath: candA.runtimeDir,
      candidateManifestPath: candA.trustedManifestCopy,
      candidateAnchorRootDigest: candA.rootDigest,
      previousVersionPath: prevA.runtimeDir,
      previousManifestPath: prevA.trustedManifestCopy,
      previousAnchorRootDigest: prevA.rootDigest,
      listProfilesStrict: () => ({ ok: true, profiles: [profileA] }),
      connectIpc: async () =>
        makeMockIpc({
          prepareHandoff: async () => {
            oldLockA.release();
            return { ok: true, handoffPrepared: true, daemonPid: 1001, daemonCreateTime: "ct-old-a" };
          },
        }),
      swapPackage: async () => {},
      restorePreviousPackage: async () => {
        restoredPkgA = true;
      },
      launchDaemon: async (req) => {
        launchesA.push(req);
        if (req.kind === "candidate") {
          return { pid: 2001, processCreateTime: "ct-cand-crash" };
        }
        rolledBackLockA = await locksA.acquireRuntimeLock();
        return { pid: 3001, processCreateTime: "ct-prev-restored" };
      },
      terminateProcessVerified: async () => "stopped",
      verifyProcessExited: async (pid) => (pid === 2001 ? "exited" : "alive_or_unverified"),
      pollIntervalMs: 10,
    });
    expect(resA.ok).toBe(false);
    expect(resA.status).toBe("rolled_back");
    expect(resA.reason).toBe("candidate_crashed");
    expect(restoredPkgA).toBe(true);
    expect(launchesA.map((l) => l.kind)).toEqual(["candidate", "previous"]);
    expect(launchesA[1]?.manifestPath).toBe(prevA.trustedManifestCopy);
    expect(launchesA[1]?.expectedRootDigest).toBe(prevA.rootDigest);

    // Subcase B: candidate hangs holding `runtime.lock` past `candidateReadyTimeoutMs` -> verified (pid, createTime) kill -> lock released -> rollback!
    const rootB = makeTempDir("nex-s3-cand-hang-");
    const profileB = path.join(rootB, "profile");
    mkdirSync(profileB, { recursive: true });
    const prevB = makeRuntimeFixture(rootB, "prev", "0.2.83");
    const candB = makeRuntimeFixture(rootB, "cand", "0.2.84");
    const locksB = new ProfileLockManager(profileB);
    const oldLockB = await locksB.acquireRuntimeLock();
    cleanups.push(() => { oldLockB.release(); });

    let stuckCandLock: Awaited<ReturnType<ProfileLockManager["acquireRuntimeLock"]>> | null = null;
    let restoredLockB: Awaited<ReturnType<ProfileLockManager["acquireRuntimeLock"]>> | null = null;
    cleanups.push(() => { stuckCandLock?.release(); });
    cleanups.push(() => { restoredLockB?.release(); });
    let candAlive = true;
    const terminatedCalls: Array<{ pid: number; createTime: string | null }> = [];
    let rollbackPhase = false;

    const resB = await executeUpdateHandoff({
      journalPath: path.join(rootB, HANDOFF_JOURNAL_FILENAME),
      installDir: path.join(rootB, "app"),
      targetVersion: "0.2.84",
      authorizedCandidatePath: candB.runtimeDir,
      candidateManifestPath: candB.trustedManifestCopy,
      candidateAnchorRootDigest: candB.rootDigest,
      previousVersionPath: prevB.runtimeDir,
      previousManifestPath: prevB.trustedManifestCopy,
      previousAnchorRootDigest: prevB.rootDigest,
      listProfilesStrict: () => ({ ok: true, profiles: [profileB] }),
      connectIpc: async () => {
        if (!rollbackPhase && stuckCandLock) {
          throw new Error("candidate IPC hung");
        }
        return makeMockIpc({
          prepareHandoff: async () => {
            oldLockB.release();
            return { ok: true, handoffPrepared: true, daemonPid: 1002, daemonCreateTime: "ct-old-b" };
          },
        });
      },
      swapPackage: async () => {},
      launchDaemon: async (req) => {
        if (req.kind === "candidate") {
          stuckCandLock = await locksB.acquireRuntimeLock();
          return { pid: 2002, processCreateTime: "ct-cand-hang" };
        }
        rollbackPhase = true;
        restoredLockB = await locksB.acquireRuntimeLock();
        return { pid: 3002, processCreateTime: "ct-prev-b" };
      },
      terminateProcessVerified: async (pid, createTime) => {
        terminatedCalls.push({ pid, createTime });
        candAlive = false;
        stuckCandLock?.release();
        stuckCandLock = null;
        return "stopped";
      },
      verifyProcessExited: async (pid) => (pid === 2002 && !candAlive ? "exited" : "alive_or_unverified"),
      candidateReadyTimeoutMs: 70,
      pollIntervalMs: 10,
    });

    expect(resB.ok).toBe(false);
    expect(resB.status).toBe("rolled_back");
    expect(resB.reason).toBe("candidate_ready_timeout");
    expect(terminatedCalls).toEqual([{ pid: 2002, createTime: "ct-cand-hang" }]);
  });

  it("blocks rollback (NEVER starts a second writer) when candidate exit or runtime.lock release cannot be verified (F03)", async () => {
    // Subcase A: termination cannot be verified
    const rootA = makeTempDir("nex-s3-block-term-");
    const profileA = path.join(rootA, "profile");
    mkdirSync(profileA, { recursive: true });
    const prevA = makeRuntimeFixture(rootA, "prev", "0.2.83");
    const candA = makeRuntimeFixture(rootA, "cand", "0.2.84");
    const locksA = new ProfileLockManager(profileA);
    const oldLockA = await locksA.acquireRuntimeLock();
    cleanups.push(() => { oldLockA.release(); });

    let previousLaunchCallsA = 0;
    const resA = await executeUpdateHandoff({
      journalPath: path.join(rootA, HANDOFF_JOURNAL_FILENAME),
      installDir: path.join(rootA, "app"),
      targetVersion: "0.2.84",
      authorizedCandidatePath: candA.runtimeDir,
      candidateManifestPath: candA.trustedManifestCopy,
      candidateAnchorRootDigest: candA.rootDigest,
      previousVersionPath: prevA.runtimeDir,
      previousManifestPath: prevA.trustedManifestCopy,
      previousAnchorRootDigest: prevA.rootDigest,
      listProfilesStrict: () => ({ ok: true, profiles: [profileA] }),
      connectIpc: async () =>
        makeMockIpc({
          prepareHandoff: async () => {
            oldLockA.release();
            return { ok: true, handoffPrepared: true };
          },
        }),
      swapPackage: async () => {},
      launchDaemon: async (req) => {
        if (req.kind === "previous") previousLaunchCallsA += 1;
        return { pid: 4001, processCreateTime: "ct-unverifiable" };
      },
      terminateProcessVerified: async () => "unverified",
      verifyProcessExited: async () => "alive_or_unverified",
      candidateReadyTimeoutMs: 50,
      pollIntervalMs: 10,
    });
    expect(resA.ok).toBe(false);
    expect(resA.status).toBe("blocked_unverified");
    expect(resA.reason).toBe("candidate_termination_unverified");
    expect(previousLaunchCallsA).toBe(0);

    // Subcase B: candidate appears exited, but `runtime.lock` stays held -> MUST stay blocked_unverified!
    const rootB = makeTempDir("nex-s3-block-lock-");
    const profileB = path.join(rootB, "profile");
    mkdirSync(profileB, { recursive: true });
    const prevB = makeRuntimeFixture(rootB, "prev", "0.2.83");
    const candB = makeRuntimeFixture(rootB, "cand", "0.2.84");
    const locksB = new ProfileLockManager(profileB);
    const oldLockB = await locksB.acquireRuntimeLock();
    cleanups.push(() => { oldLockB.release(); });

    let stubbornLock: Awaited<ReturnType<ProfileLockManager["acquireRuntimeLock"]>> | null = null;
    cleanups.push(() => { stubbornLock?.release(); });
    let previousLaunchCallsB = 0;

    const resB = await executeUpdateHandoff({
      journalPath: path.join(rootB, HANDOFF_JOURNAL_FILENAME),
      installDir: path.join(rootB, "app"),
      targetVersion: "0.2.84",
      authorizedCandidatePath: candB.runtimeDir,
      candidateManifestPath: candB.trustedManifestCopy,
      candidateAnchorRootDigest: candB.rootDigest,
      previousVersionPath: prevB.runtimeDir,
      previousManifestPath: prevB.trustedManifestCopy,
      previousAnchorRootDigest: prevB.rootDigest,
      listProfilesStrict: () => ({ ok: true, profiles: [profileB] }),
      connectIpc: async () => {
        if (stubbornLock) throw new Error("not ready");
        return makeMockIpc({
          prepareHandoff: async () => {
            oldLockB.release();
            return { ok: true, handoffPrepared: true };
          },
        });
      },
      swapPackage: async () => {},
      launchDaemon: async (req) => {
        if (req.kind === "previous") previousLaunchCallsB += 1;
        stubbornLock = await locksB.acquireRuntimeLock();
        return { pid: 4002, processCreateTime: "ct-stubborn" };
      },
      terminateProcessVerified: async () => "stopped",
      verifyProcessExited: async () => "exited",
      candidateReadyTimeoutMs: 50,
      rollbackExitTimeoutMs: 60,
      pollIntervalMs: 10,
    });
    expect(resB.ok).toBe(false);
    expect(resB.status).toBe("blocked_unverified");
    expect(resB.reason).toBe("candidate_exit_or_lock_unverified");
    expect(previousLaunchCallsB).toBe(0);
  });

  it("aborts handoff and forbids rollback when user issues stopAll or logout during handoff (F01 / F03)", async () => {
    // Subcase A: stopAll during draining -> immediate stop_preempted, zero swap!
    const rootA = makeTempDir("nex-s3-stop-drain-");
    const profileA = path.join(rootA, "profile");
    mkdirSync(profileA, { recursive: true });
    const prevA = makeRuntimeFixture(rootA, "prev", "0.2.83");
    const candA = makeRuntimeFixture(rootA, "cand", "0.2.84");
    const locksA = new ProfileLockManager(profileA);
    const lockA = await locksA.acquireRuntimeLock();
    cleanups.push(() => { lockA.release(); });

    let polls = 0;
    let swapped = false;
    const resA = await executeUpdateHandoff({
      journalPath: path.join(rootA, HANDOFF_JOURNAL_FILENAME),
      installDir: path.join(rootA, "app"),
      targetVersion: "0.2.84",
      authorizedCandidatePath: candA.runtimeDir,
      candidateManifestPath: candA.trustedManifestCopy,
      candidateAnchorRootDigest: candA.rootDigest,
      previousVersionPath: prevA.runtimeDir,
      previousManifestPath: prevA.trustedManifestCopy,
      previousAnchorRootDigest: prevA.rootDigest,
      listProfilesStrict: () => ({ ok: true, profiles: [profileA] }),
      connectIpc: async () =>
        makeMockIpc({
          handoffStatus: async () => {
            polls += 1;
            if (polls === 1) {
              await locksA.submitStopIntent({ targetState: "stopped_by_user", reason: "user_stop_all" });
            }
            return {
              draining: true,
              desiredState: "draining",
              localReady: true,
              runtimeLockHeld: true,
              dbReady: true,
              workload: { activeCommands: 1, activeCliSessions: 0, pendingApprovals: 0, activeTotal: 1 },
              daemonPid: 1111,
            };
          },
        }),
      swapPackage: async () => {
        swapped = true;
      },
      launchDaemon: async () => ({ pid: 2222, processCreateTime: "ct-none" }),
      pollIntervalMs: 10,
    });
    expect(resA.ok).toBe(false);
    expect(resA.status).toBe("stop_preempted");
    expect(swapped).toBe(false);
    expect(isStopDesired(locksA.readDesiredState())).toBe(true);

    // Subcase B: logout arrives while candidate fails -> rollback MUST be forbidden (zero previous launch)!
    const rootB = makeTempDir("nex-s3-stop-rollback-");
    const profileB = path.join(rootB, "profile");
    mkdirSync(profileB, { recursive: true });
    const prevB = makeRuntimeFixture(rootB, "prev", "0.2.83");
    const candB = makeRuntimeFixture(rootB, "cand", "0.2.84");
    const locksB = new ProfileLockManager(profileB);
    const lockB = await locksB.acquireRuntimeLock();
    cleanups.push(() => { lockB.release(); });

    let previousLaunches = 0;
    const resB = await executeUpdateHandoff({
      journalPath: path.join(rootB, HANDOFF_JOURNAL_FILENAME),
      installDir: path.join(rootB, "app"),
      targetVersion: "0.2.84",
      authorizedCandidatePath: candB.runtimeDir,
      candidateManifestPath: candB.trustedManifestCopy,
      candidateAnchorRootDigest: candB.rootDigest,
      previousVersionPath: prevB.runtimeDir,
      previousManifestPath: prevB.trustedManifestCopy,
      previousAnchorRootDigest: prevB.rootDigest,
      listProfilesStrict: () => ({ ok: true, profiles: [profileB] }),
      connectIpc: async () =>
        makeMockIpc({
          prepareHandoff: async () => {
            lockB.release();
            return { ok: true, handoffPrepared: true };
          },
        }),
      swapPackage: async () => {},
      launchDaemon: async (req) => {
        if (req.kind === "previous") previousLaunches += 1;
        // User logs out right as candidate crashes!
        await locksB.submitStopIntent({ targetState: "logged_out", reason: "user_logout" });
        return { pid: 5001, processCreateTime: "ct-cand-b" };
      },
      terminateProcessVerified: async () => "stopped",
      verifyProcessExited: async () => "exited",
      pollIntervalMs: 10,
    });
    expect(resB.ok).toBe(false);
    expect(resB.status).toBe("stop_preempted");
    expect(previousLaunches).toBe(0);
  });

  it("commits offline upgrade with zero rollback loops when candidate reaches local readiness while Core is unreachable (F03)", async () => {
    const root = makeTempDir("nex-s3-offline-upgrade-");
    const profileDir = path.join(root, "profile");
    mkdirSync(path.join(profileDir, "daemon"), { recursive: true });
    const prev = makeRuntimeFixture(root, "prev", "0.2.83");
    const cand = makeRuntimeFixture(root, "cand", "0.2.84");

    const key = randomBytes(32);
    const safeStorage = createAesKeySafeStorage(key);
    const origin = "http://127.0.0.1:19999";
    const sessionRecord = {
      version: 1,
      loginGeneration: 1,
      tokenVersion: 1,
      sessionId: "sess-offline-1",
      coreId: "core-offline-1",
      origin,
      name: "Offline Host",
      token: "tok-offline-1",
      expiresAt: Date.now() + 3_600_000,
      refreshCeiling: Date.now() + 86_400_000,
      updatedAt: Date.now(),
    };
    writeFileSync(
      path.join(profileDir, "daemon", "session.bin"),
      safeStorage.encryptString(JSON.stringify(sessionRecord)),
    );

    // Offline Core stub: EVERY HTTP call fails with ECONNREFUSED!
    let offlineRequests = 0;
    const offlineRequest: CoreRequestFn = async () => {
      offlineRequests += 1;
      const err = new Error("connect ECONNREFUSED 127.0.0.1:19999") as NodeJS.ErrnoException;
      err.code = "ECONNREFUSED";
      throw err;
    };

    const locks = new ProfileLockManager(profileDir);
    const oldLock = await locks.acquireRuntimeLock();
    cleanups.push(() => { oldLock.release(); });

    let candidateDaemon: NexBotDesktopDaemon | null = null;
    cleanups.push(async () => {
      if (candidateDaemon) await candidateDaemon.releaseAndClose();
    });

    const candEndpoint = makeTestIpcEndpoint(root, "cand-offline");
    let rollbackCount = 0;

    const res = await executeUpdateHandoff({
      journalPath: path.join(root, HANDOFF_JOURNAL_FILENAME),
      installDir: path.join(root, "app"),
      targetVersion: "0.2.84",
      authorizedCandidatePath: cand.runtimeDir,
      candidateManifestPath: cand.trustedManifestCopy,
      candidateAnchorRootDigest: cand.rootDigest,
      previousVersionPath: prev.runtimeDir,
      previousManifestPath: prev.trustedManifestCopy,
      previousAnchorRootDigest: prev.rootDigest,
      listProfilesStrict: () => ({ ok: true, profiles: [profileDir] }),
      connectIpc: async () => {
        if (!candidateDaemon) {
          return makeMockIpc({
            prepareHandoff: async () => {
              oldLock.release();
              return { ok: true, handoffPrepared: true };
            },
          });
        }
        return {
          ping: async () => ({ ok: true, pid: process.pid, tier: "update_coordinator" }),
          handoffStatus: async () => candidateDaemon!.getHandoffStatus(),
          enterDraining: async () => ({ ok: true }),
          cancelDraining: async () => ({ ok: true }),
          prepareHandoff: async () => ({ ok: true }),
          close: () => {},
        };
      },
      swapPackage: async () => {},
      restorePreviousPackage: async () => {
        rollbackCount += 1;
      },
      launchDaemon: async (req) => {
        expect(req.kind).toBe("candidate");
        candidateDaemon = new NexBotDesktopDaemon({
          profileDir,
          safeStorage,
          ipcEndpoint: candEndpoint,
          ipcPolicy: makeTestIpcPolicy(),
          inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
          appVersion: "0.2.84",
          autoRelaunch: true,
          request: offlineRequest,
          tickIntervalMs: 60_000,
          desiredStatePollMs: 60_000,
        });
        await candidateDaemon.start();
        return { pid: process.pid, processCreateTime: "ct-offline-cand" };
      },
      verifyProcessExited: async () => "alive_or_unverified",
      candidateReadyTimeoutMs: 5_000,
      pollIntervalMs: 25,
    });

    expect(res.ok).toBe(true);
    expect(res.status).toBe("committed");
    expect(rollbackCount).toBe(0);
    expect(candidateDaemon).not.toBeNull();
    expect(candidateDaemon!.getHandoffStatus()).toMatchObject({
      localReady: true,
      dbReady: true,
      runtimeLockHeld: true,
    });
    expect(offlineRequests).toBeGreaterThanOrEqual(0);
  });

  it("allows draining active-turn follow-ups while blocking new external work, and rejects silent cutover when live endpoints fail reclamation (R09)", async () => {
    const root = makeTempDir("nex-s3-draining-");
    const profileDir = path.join(root, "profile");
    mkdirSync(profileDir, { recursive: true });
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    const daemon = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      ipcEndpoint: makeTestIpcEndpoint(root, "drain-daemon"),
      ipcPolicy: makeTestIpcPolicy(),
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      appVersion: "0.2.83",
      request: async () => ({ ok: true }),
      tickIntervalMs: 60_000,
      desiredStatePollMs: 60_000,
    });
    cleanups.push(() => daemon.releaseAndClose());
    await daemon.start();

    // Enter draining via real IPC handler: new external work is refused while active-turn continuation (`isDrainingOnly`) stays allowed!
    const internal = daemon as unknown as {
      draining: boolean;
      isDrainingOnly: () => boolean;
      handleIpcRequest: (
        conn: { id: string; tier: "update_coordinator" },
        op: "enter_draining" | "cancel_draining",
        params: Record<string, unknown>,
      ) => Promise<{ ok: boolean }>;
    };
    const enterRes = await internal.handleIpcRequest({ id: "coord-1", tier: "update_coordinator" }, "enter_draining", {});
    expect(enterRes.ok).toBe(true);
    expect(internal.draining).toBe(true);
    expect(internal.isDrainingOnly()).toBe(true);
    expect(daemon.getHandoffStatus().desiredState).toBe("draining");

    // Cancelling draining restores active accepting state.
    const cancelRes = await internal.handleIpcRequest({ id: "coord-1", tier: "update_coordinator" }, "cancel_draining", {});
    expect(cancelRes.ok).toBe(true);
    expect(internal.draining).toBe(false);
    expect(internal.isDrainingOnly()).toBe(false);
    expect(daemon.getHandoffStatus().desiredState).toBe("active");

    // Coordinator refuses silent cutover when live `herdr-core` terminals exist AND candidate failed to reclaim StreamObserver port!
    const epRoot = makeTempDir("nex-s3-endpoints-");
    const epProfile = path.join(epRoot, "profile");
    mkdirSync(epProfile, { recursive: true });
    const prev = makeRuntimeFixture(epRoot, "prev", "0.2.83");
    const cand = makeRuntimeFixture(epRoot, "cand", "0.2.84");
    const epLocks = new ProfileLockManager(epProfile);
    const oldEpLock = await epLocks.acquireRuntimeLock();
    cleanups.push(() => { oldEpLock.release(); });

    let candEpLock: Awaited<ReturnType<ProfileLockManager["acquireRuntimeLock"]>> | null = null;
    let prevEpLock: Awaited<ReturnType<ProfileLockManager["acquireRuntimeLock"]>> | null = null;
    cleanups.push(() => { candEpLock?.release(); });
    cleanups.push(() => { prevEpLock?.release(); });
    let candStage: "old" | "cand" | "prev" = "old";
    let candKilled = false;

    const epRes = await executeUpdateHandoff({
      journalPath: path.join(epRoot, HANDOFF_JOURNAL_FILENAME),
      installDir: path.join(epRoot, "app"),
      targetVersion: "0.2.84",
      authorizedCandidatePath: cand.runtimeDir,
      candidateManifestPath: cand.trustedManifestCopy,
      candidateAnchorRootDigest: cand.rootDigest,
      previousVersionPath: prev.runtimeDir,
      previousManifestPath: prev.trustedManifestCopy,
      previousAnchorRootDigest: prev.rootDigest,
      listProfilesStrict: () => ({ ok: true, profiles: [epProfile] }),
      connectIpc: async () => {
        if (candStage === "old") {
          return makeMockIpc({
            prepareHandoff: async () => {
              oldEpLock.release();
              return { ok: true, handoffPrepared: true };
            },
          });
        }
        if (candStage === "cand") {
          return makeMockIpc({
            handoffStatus: async () => ({
              draining: false,
              desiredState: "active",
              localReady: true,
              runtimeLockHeld: true,
              dbReady: true,
              hasLiveHerdrTerminals: true,
              endpointsReclaimed: false,
              endpoints: {
                streamObserver: { enabled: true, listening: true, expectedPort: 45123, actualPort: 45999, reclaimed: false },
                hookServer: { listening: true, reclaimed: true },
                hasLiveHerdrTerminals: true,
                allReclaimed: false,
              },
              workload: { activeCommands: 0, activeCliSessions: 0, pendingApprovals: 0, activeTotal: 0 },
              daemonPid: 6001,
              daemonCreateTime: "ct-cand-ep",
            }),
          });
        }
        return makeMockIpc();
      },
      swapPackage: async () => {},
      launchDaemon: async (req) => {
        if (req.kind === "candidate") {
          candStage = "cand";
          candEpLock = await epLocks.acquireRuntimeLock();
          return { pid: 6001, processCreateTime: "ct-cand-ep" };
        }
        candStage = "prev";
        prevEpLock = await epLocks.acquireRuntimeLock();
        return { pid: 6002, processCreateTime: "ct-prev-ep" };
      },
      terminateProcessVerified: async () => {
        candKilled = true;
        candEpLock?.release();
        candEpLock = null;
        return "stopped";
      },
      verifyProcessExited: async (pid) => (pid === 6001 && candKilled ? "exited" : "alive_or_unverified"),
      pollIntervalMs: 10,
    });
    expect(epRes.ok).toBe(false);
    expect(epRes.status).toBe("rolled_back");
    expect(epRes.reason).toBe("endpoints_not_reclaimed");
  });

  it.each(["0.2.84", "0.2.83"])("restores Windows profiles after Setup and commits only the target GUI (booted %s)", async (appVersion) => {
    // 1. Relaunch arg preservation
    expect(
      buildUpdateRelaunchArgs([
        "C:\\NexBot\\NexBot.exe",
        "--profile=work",
        "--origin=https://core.example.local",
        "--auto-relaunch",
        "--other-flag",
      ]),
    ).toEqual(["--profile=work", "--origin=https://core.example.local", "--auto-relaunch"]);

    // 2. Full prepareWindowsUpdateHandoff -> finalizeWindowsUpdateHandoffAfterBoot flow
    const root = makeTempDir("nex-s3-win-handoff-");
    const installDir = path.join(root, "install");
    const localAppData = path.join(root, "local-appdata");
    const profileDir = path.join(root, "profile-work");
    mkdirSync(installDir, { recursive: true });
    mkdirSync(localAppData, { recursive: true });
    mkdirSync(profileDir, { recursive: true });

    const prev = makeRuntimeFixture(root, "runtime-v1", "0.2.83");
    const cand = makeRuntimeFixture(root, "runtime-v2", "0.2.84");
    registerInstallProfile({ installDir, profileDir, localAppData });

    const locks = new ProfileLockManager(profileDir);
    const oldLock = await locks.acquireRuntimeLock();
    cleanups.push(() => { oldLock.release(); });

    const daemonMod = {
      ProfileLockManager,
      isStopDesired,
      inspectInstallProfilesForHandoff,
      readHandoffJournalStrict,
      writeHandoffJournalAtomic,
      completeSwappedUpdateHandoff,
    };

    const installerPath = path.join(root, "NexBot-0.2.84-x64-Client-Setup.exe");
    writeFileSync(installerPath, "fake-installer-binary", "utf8");
    const currentExe = path.join(installDir, "NexBot.exe");

    // Wire `prepareWindowsUpdateHandoff` to the REAL `runInstallerAfterExit` with an injected mock `launch`
    // (NO real installer execution, NO real PowerShell spawn, NO registry mutation, S3.06)!
    const capturedLaunches: Array<{ command: string; args: string[]; options: Record<string, unknown> }> = [];
    const prep = await prepareWindowsUpdateHandoff({
      daemonModule: daemonMod,
      installDir,
      fallbackProfileDir: profileDir,
      localAppData,
      targetVersion: "0.2.84",
      currentVersion: "0.2.83",
      runtime: { runtimeDir: prev.runtimeDir, rootDigest: prev.rootDigest },
      downloadedInstaller: installerPath,
      currentExe,
      pid: process.pid,
      argv: ["NexBot.exe", "--profile=work", "--origin=https://core.local"],
      connectIpc: async () =>
        makeMockIpc({
          prepareHandoff: async () => {
            oldLock.release();
            return { ok: true, handoffPrepared: true, daemonPid: 7001, daemonCreateTime: "ct-win-old" };
          },
        }),
      launchInstaller: async (opts: { downloaded: string; currentExe: string; pid: number; args: string[] }) =>
        runInstallerAfterExit({
          ...opts,
          installerTimeoutMs: 45_000,
          launch: (command, args, spawnOpts) => {
            capturedLaunches.push({ command, args, options: spawnOpts });
            const listeners: Record<string, Array<(...a: unknown[]) => void>> = {};
            queueMicrotask(() => {
              for (const fn of listeners.exit ?? []) fn(0, null);
            });
            return {
              once(event, listener) {
                (listeners[event] ??= []).push(listener as (...a: unknown[]) => void);
                return this;
              },
              kill() {},
            };
          },
        }),
      pollIntervalMs: 10,
    });

    expect(prep.ok).toBe(true);
    expect(prep.status).toBe("swapping");
    expect(prep.relaunchArgs).toEqual(["--profile=work", "--origin=https://core.local", "--auto-relaunch"]);

    // Decode BOTH independent PowerShell `-EncodedCommand` payloads (`script` + `watchdog`) from the real launcher command (S3.06)!
    expect(capturedLaunches).toHaveLength(1);
    expect(capturedLaunches[0]!.command).toBe("powershell.exe");
    const cmdFlagIdx = capturedLaunches[0]!.args.indexOf("-Command");
    expect(cmdFlagIdx).toBeGreaterThanOrEqual(0);
    const launcherCmd = capturedLaunches[0]!.args[cmdFlagIdx + 1] ?? "";
    const encodedMatches = [...launcherCmd.matchAll(/'-EncodedCommand','([A-Za-z0-9+/=]+)'/g)];
    expect(encodedMatches).toHaveLength(2);
    const updaterScript = Buffer.from(encodedMatches[0]![1]!, "base64").toString("utf16le");
    const watchdogScript = Buffer.from(encodedMatches[1]![1]!, "base64").toString("utf16le");

    // Standalone updater script: waits for parent Electron exit, handles installer timeout, bounded 5-attempt relaunch with preserved args!
    expect(updaterScript).toContain(`while (Get-Process -Id ${process.pid}`);
    expect(updaterScript).toContain("WaitForExit(45000)");
    expect(updaterScript).toContain("taskkill.exe");
    expect(updaterScript).toContain("for ($attempt = 1; $attempt -le 5 -and -not (Test-Running $clientExe); $attempt++)");
    expect(updaterScript).toContain("--profile=work");
    expect(updaterScript).toContain("--origin=https://core.local");
    expect(updaterScript).toContain("--auto-relaunch");

    // Independent watchdog survives parent Electron & updater script exit, checks unique handoff `$done`, and relaunches client!
    expect(watchdogScript).toContain("Select-String -LiteralPath $logFile -SimpleMatch -Pattern $done -Quiet");
    expect(watchdogScript).toContain('Start-Client "watchdog"');
    expect(watchdogScript).toContain("--profile=work");
    expect(watchdogScript).toContain("--origin=https://core.local");
    expect(watchdogScript).toContain("--auto-relaunch");

    // Verify pure `buildInstallerAfterExitPlan` exposes matching script & watchdog structures deterministically.
    const plan = buildInstallerAfterExitPlan({
      downloaded: installerPath,
      currentExe,
      pid: process.pid,
      args: ["--profile=work", "--origin=https://core.local", "--auto-relaunch"],
      installerTimeoutMs: 45_000,
    });
    expect(plan.scriptLines.join("\n")).toContain("WaitForExit(45000)");
    expect(plan.watchdogLines.join("\n")).toContain('Start-Client "watchdog"');

    const jPath = resolveHandoffJournalPath({ installDir, localAppData });
    const persisted = readHandoffJournalStrict(jPath);
    expect(persisted?.phase).toBe("swapping");
    expect(persisted?.previousVersionPath).toContain("runtime-backup");
    expect(existsSync(persisted!.previousVersionPath)).toBe(true);
    expect(existsSync(persisted!.previousManifestPath)).toBe(true);

    // Even failed Setup can relaunch a healthy old GUI with the same executable path.
    const booted = appVersion === "0.2.84" ? cand : prev;
    let candLock: Awaited<ReturnType<ProfileLockManager["acquireRuntimeLock"]>> | null = null;
    cleanups.push(() => { candLock?.release(); });
    writeFileSync(path.join(profileDir, "client-instance-id"), "work-device\n");
    const launches: Array<{ command: string; args: string[]; cwd: string }> = [];
    const finalized = await finalizeWindowsUpdateHandoffAfterBoot({
      daemonModule: daemonMod,
      installDir,
      localAppData,
      profileDir,
      defaultProfileDir: path.join(root, "default"),
      requireCodeSignature: true,
      guiExecutable: currentExe,
      appVersion,
      candidateRuntime: booted,
      candidateManifestPath: booted.trustedManifestCopy,
      candidateAnchorRootDigest: booted.rootDigest,
      connectIpc: async () => makeMockIpc(),
      spawnImpl: (command: string, args: string[], opts: { cwd: string }) => {
        launches.push({ command, args, cwd: opts.cwd });
        return mockDaemonSpawn(7002, async () => { candLock = await locks.acquireRuntimeLock(); });
      },
      verifyProcessExited: async () => "alive_or_unverified",
      pollIntervalMs: 10,
    });
    expect(launches).toHaveLength(1);
    if (booted === prev) {
      expect(finalized).toMatchObject({ ok: false, status: "failed", reason: "installed_version_mismatch" });
      expect(readHandoffJournalStrict(jPath)?.phase).toBe("failed");
      expect(existsSync(persisted!.previousVersionPath)).toBe(true);
      expect(existsSync(persisted!.previousManifestPath)).toBe(true);
      return;
    }
    expect(finalized.ok).toBe(true);
    expect(finalized.status).toBe("committed");
    expect(launches[0]?.command).toBe(path.join(cand.runtimeDir, "node.exe"));
    expect(launches[0]?.cwd).toBe(os.tmpdir());
    expect(launches[0]?.args[0]).toBe(path.join(cand.runtimeDir, "client-node", "desktop-daemon.js"));
    expect(launches[0]?.args).toEqual(expect.arrayContaining([
      `--profile-dir=${profileDir}`, `--profile=${profileDir}`, "--machine-id=work-device",
      `--win-ipc-helper=${path.join(cand.runtimeDir, "win-helper", "nexbot-win-ipc.exe")}`,
      `--gui-exe=${currentExe}`, "--auto-relaunch", "--require-signature",
    ]));
    expect(finalized.rollbackRuntime).toBeUndefined();
    expect(readHandoffJournalStrict(jPath)?.phase).toBe("committed");
    expect(existsSync(persisted!.previousVersionPath)).toBe(false);
  });

  it.each([true, false])("keeps the original Windows failure when rollback readiness is %s (S3.06)", async (rollbackReady) => {
    const root = makeTempDir("nex-s3-win-post-exit-rb-");
    const installDir = path.join(root, "install");
    const localAppData = path.join(root, "local-appdata");
    const profileDir = path.join(root, "profile-default");
    mkdirSync(installDir, { recursive: true });
    mkdirSync(localAppData, { recursive: true });
    mkdirSync(profileDir, { recursive: true });

    const prev = makeRuntimeFixture(root, "runtime-prev", "0.2.83");
    const cand = makeRuntimeFixture(root, "runtime-cand", "0.2.84");
    const installerPath = path.join(root, "NexBot-0.2.84-x64-Client-Setup.exe");
    writeFileSync(installerPath, "fake-installer", "utf8");
    registerInstallProfile({ installDir, profileDir, localAppData });

    const locks = new ProfileLockManager(profileDir);
    const oldLock = await locks.acquireRuntimeLock();
    cleanups.push(() => { oldLock.release(); });

    const daemonMod = {
      ProfileLockManager,
      isStopDesired,
      inspectInstallProfilesForHandoff,
      readHandoffJournalStrict,
      writeHandoffJournalAtomic,
      completeSwappedUpdateHandoff,
    };

    // Phase A: Old main process writes `"swapping"` handoff journal and exits.
    const prep = await prepareWindowsUpdateHandoff({
      daemonModule: daemonMod,
      installDir,
      fallbackProfileDir: profileDir,
      localAppData,
      targetVersion: "0.2.84",
      currentVersion: "0.2.83",
      runtime: { runtimeDir: prev.runtimeDir, rootDigest: prev.rootDigest },
      downloadedInstaller: installerPath,
      currentExe: path.join(installDir, "NexBot.exe"),
      pid: process.pid,
      argv: ["NexBot.exe"],
      connectIpc: async () =>
        makeMockIpc({
          prepareHandoff: async () => {
            oldLock.release();
            return { ok: true, handoffPrepared: true, daemonPid: 8001, daemonCreateTime: "ct-old-8001" };
          },
        }),
      launchInstaller: async () => {},
      pollIntervalMs: 10,
    });
    expect(prep.ok).toBe(true);
    expect(prep.status).toBe("swapping");

    // Phase B: Fresh post-exit entry reads ONLY disk `"swapping"` journal -> candidate hangs holding real `runtime.lock`
    // -> MUST terminate candidate by verified (pid, createTime), confirm exit & lock release, re-verify preserved
    //    `runtime-backup` against its trusted manifest, restore previous Daemon, and persist `phase: "rolled_back"`!
    let hungCandLock: Awaited<ReturnType<ProfileLockManager["acquireRuntimeLock"]>> | null = null;
    let restoredPrevLock: Awaited<ReturnType<ProfileLockManager["acquireRuntimeLock"]>> | null = null;
    cleanups.push(() => { hungCandLock?.release(); });
    cleanups.push(() => { restoredPrevLock?.release(); });

    const launches: Array<{ command: string; args: string[] }> = [];
    const terminated: Array<{ pid: number; createTime: string | null }> = [];
    let candAlive = true;
    let rolledBack = false;

    const finalized = await finalizeWindowsUpdateHandoffAfterBoot({
      daemonModule: { ...daemonMod, readProcessCreateTime: async (pid: number) =>
        pid === 8002 ? "ct-8002" : (await locks.inspectRuntimeLock()).owner?.processCreateTime },
      installDir,
      localAppData,
      profileDir,
      defaultProfileDir: profileDir,
      appVersion: "0.2.84",
      candidateRuntime: { runtimeDir: cand.runtimeDir, rootDigest: cand.rootDigest },
      candidateManifestPath: cand.trustedManifestCopy,
      candidateAnchorRootDigest: cand.rootDigest,
      connectIpc: async () => {
        if (!rolledBack) throw new Error("candidate IPC unresponsive");
        if (!rollbackReady) throw new Error("previous IPC unresponsive");
        return makeMockIpc();
      },
      spawnImpl: (command: string, args: string[]) => {
        launches.push({ command, args });
        if (launches.length === 1) {
          return mockDaemonSpawn(8002, async () => { hungCandLock = await locks.acquireRuntimeLock(); });
        }
        rolledBack = true;
        return mockDaemonSpawn(process.pid, async () => { restoredPrevLock = await locks.acquireRuntimeLock(); });
      },
      terminateProcessVerified: async (pid: number, createTime: string | null) => {
        terminated.push({ pid, createTime });
        candAlive = false;
        hungCandLock?.release();
        hungCandLock = null;
        return "stopped";
      },
      verifyProcessExited: async (pid: number) => (pid === 8002 && !candAlive ? "exited" : "alive_or_unverified"),
      candidateReadyTimeoutMs: 70,
      rollbackReadyTimeoutMs: rollbackReady ? 20_000 : 70,
      pollIntervalMs: 10,
    });

    expect(finalized.ok).toBe(false);
    const jPath = resolveHandoffJournalPath({ installDir, localAppData });
    expect(readHandoffJournalStrict(jPath)?.rollbackReason).toBe("candidate_ready_timeout");
    if (!rollbackReady) {
      expect(finalized).toMatchObject({ status: "failed", reason: "rollback_ready_timeout" });
      expect(finalized.rollbackRuntime).toBeUndefined();
      expect(readHandoffJournalStrict(jPath)?.phase).toBe("failed");
      return;
    }
    expect(finalized.status).toBe("rolled_back");
    expect(finalized.reason).toBe("candidate_ready_timeout");
    expect(terminated).toEqual([{ pid: 8002, createTime: "ct-8002" }]);
    const previous = prep.journal.previousVersionPath as string;
    expect(previous).toContain("runtime-backup");
    expect(launches.map((item) => item.command)).toEqual([cand.runtimeDir, previous].map((dir) => path.join(dir, "node.exe")));
    expect(launches[1]?.args[0]).toBe(path.join(previous, "client-node", "desktop-daemon.js"));
    expect(launches[1]?.args).toContain("--profile=default");
    expect(finalized.rollbackRuntime?.nodePath).toBe(launches[1]?.command);
    expect(readHandoffJournalStrict(jPath)?.phase).toBe("rolled_back");

    // Closing the window leaves a live rollback daemon. A stale journal must not revive it.
    const reopen = () => finalizeWindowsUpdateHandoffAfterBoot({
      daemonModule: daemonMod, installDir, localAppData, profileDir, candidateRuntime: cand,
    });
    expect((await reopen()).rollbackRuntime?.nodePath).toBe(launches[1]?.command);
    (restoredPrevLock as Awaited<ReturnType<ProfileLockManager["acquireRuntimeLock"]>> | null)?.release();
    expect((await reopen()).rollbackRuntime).toBeUndefined();
  });

  it("refuses to revive stopped_by_user, logged_out, or revoked on --auto-relaunch, and enforces Windows HKCU Run autostart isolation", async () => {
    // 1. `--auto-relaunch` NEVER revives stopped_by_user / logged_out / revoked even when session.bin exists on disk!
    for (const stoppedState of ["stopped_by_user", "logged_out", "revoked"] as const) {
      const root = makeTempDir(`nex-s3-autorelaunch-${stoppedState}-`);
      const profileDir = path.join(root, "profile");
      mkdirSync(path.join(profileDir, "daemon"), { recursive: true });
      const safeStorage = createAesKeySafeStorage(randomBytes(32));
      writeFileSync(
        path.join(profileDir, "daemon", "session.bin"),
        safeStorage.encryptString(
          JSON.stringify({
            version: 1,
            loginGeneration: 1,
            tokenVersion: 1,
            sessionId: "sess-1",
            coreId: "core-1",
            origin: "http://127.0.0.1:19998",
            name: "Host",
            token: "tok-1",
            expiresAt: Date.now() + 3_600_000,
            refreshCeiling: Date.now() + 86_400_000,
            updatedAt: Date.now(),
          }),
        ),
      );
      const locks = new ProfileLockManager(profileDir);
      const stopRes = await locks.submitStopIntent({ targetState: stoppedState, reason: "test_stop" });
      const rtLock = await locks.acquireRuntimeLock();
      try {
        await locks.recordCleanupProgress(rtLock, stopRes.ledger.commandSeq, {
          phase: "verified",
          unverifiedTargets: [],
        });
      } finally {
        rtLock.release();
      }

      const daemon = new NexBotDesktopDaemon({
        profileDir,
        safeStorage,
        ipcEndpoint: makeTestIpcEndpoint(root, stoppedState),
        ipcPolicy: makeTestIpcPolicy(),
        inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
        autoRelaunch: true,
        request: async () => ({ ok: true }),
      });
      cleanups.push(() => daemon.releaseAndClose());
      const started = await daemon.start();
      expect(started.mode).toBe("stopped");
    }

    // 2. Windows HKCU\...\Run autostart manager (100% isolated mock execReg — ZERO real registry writes!)
    expect(isNormalizedDefaultProfile(undefined)).toBe(true);
    expect(isNormalizedDefaultProfile("")).toBe(true);
    expect(isNormalizedDefaultProfile("   ")).toBe(true);
    expect(isNormalizedDefaultProfile("default")).toBe(true);
    expect(isNormalizedDefaultProfile("DEFAULT")).toBe(true);
    expect(isNormalizedDefaultProfile("work")).toBe(false);
    expect(isNormalizedDefaultProfile("default", { fixtureMode: true })).toBe(false);

    const regStore = new Map<string, string>();
    const regCalls: Array<{ file: string; args: string[] }> = [];
    const mockExecReg = (file: string, args: string[]): string => {
      regCalls.push({ file, args });
      const op = args[0];
      if (op === "add") {
        const valIdx = args.indexOf("/d");
        regStore.set(`${args[1]}::${args[args.indexOf("/v") + 1]}`, args[valIdx + 1] ?? "");
        return "The operation completed successfully.";
      }
      if (op === "query") {
        const key = `${args[1]}::${args[args.indexOf("/v") + 1]}`;
        const val = regStore.get(key);
        if (!val) throw new Error("ERROR: The system was unable to find the specified registry key or value.");
        return `\r\n${args[1]}\r\n    ${WIN_AUTOSTART_VALUE_NAME}    REG_SZ    ${val}\r\n`;
      }
      if (op === "delete") {
        const key = `${args[1]}::${args[args.indexOf("/v") + 1]}`;
        if (!regStore.has(key)) throw new Error("ERROR: The system was unable to find the specified registry key or value.");
        regStore.delete(key);
        return "The operation completed successfully.";
      }
      return "";
    };

    // Fixture mode, unpackaged dev, and custom profile MUST NEVER touch registry (S3.04 / S3.05)!
    expect(
      enableWindowsAutostart({
        exePath: "C:\\Program Files\\NexBot\\NexBot.exe",
        fixtureMode: true,
        isPackaged: true,
        platform: "win32",
        execReg: mockExecReg,
      }),
    ).toMatchObject({ ok: false, skipped: true, reason: "fixture_mode_forbidden" });
    expect(
      enableWindowsAutostart({
        exePath: "C:\\dev\\electron.exe",
        fixtureMode: false,
        isPackaged: false,
        platform: "win32",
        execReg: mockExecReg,
      }),
    ).toMatchObject({ ok: false, skipped: true, reason: "unpackaged_dev_forbidden" });
    expect(
      enableWindowsAutostart({
        exePath: "C:\\Program Files\\NexBot\\NexBot.exe",
        profileArg: "work",
        fixtureMode: false,
        isPackaged: true,
        platform: "win32",
        execReg: mockExecReg,
      }),
    ).toMatchObject({ ok: false, skipped: true, reason: "non_default_profile" });
    expect(regCalls).toHaveLength(0);

    // Packaged default profile enables HKCU Run with `--auto-relaunch`.
    const exePath = "C:\\Users\\Alice\\AppData\\Local\\Programs\\NexBot\\NexBot.exe";
    const enabled = enableWindowsAutostart({
      exePath,
      profileArg: " DEFAULT ",
      fixtureMode: false,
      isPackaged: true,
      platform: "win32",
      execReg: mockExecReg,
    });
    expect(enabled).toEqual({
      ok: true,
      skipped: false,
      key: WIN_AUTOSTART_REG_KEY,
      valueName: WIN_AUTOSTART_VALUE_NAME,
      command: buildWindowsAutostartCommand(exePath),
    });
    expect(enabled.command).toBe(`"${exePath}" --auto-relaunch`);

    const queried = queryWindowsAutostart({
      profileArg: undefined,
      fixtureMode: false,
      isPackaged: true,
      platform: "win32",
      execReg: mockExecReg,
    });
    expect(queried).toEqual({ ok: true, skipped: false, enabled: true, command: `"${exePath}" --auto-relaunch` });

    // S3.04: Custom `--profile=work` uninstall, fixture mode, and unpackaged dev MUST NOT delete or query default HKCU Run!
    const callsBeforeCustomUninstall = regCalls.length;
    expect(
      disableWindowsAutostart({
        profileArg: "work",
        fixtureMode: false,
        isPackaged: true,
        platform: "win32",
        execReg: mockExecReg,
      }),
    ).toEqual({ ok: false, skipped: true, removed: false, reason: "non_default_profile" });
    expect(
      disableWindowsAutostart({
        profileArg: undefined,
        fixtureMode: true,
        isPackaged: true,
        platform: "win32",
        execReg: mockExecReg,
      }),
    ).toEqual({ ok: false, skipped: true, removed: false, reason: "fixture_mode_forbidden" });
    expect(
      disableWindowsAutostart({
        profileArg: undefined,
        fixtureMode: false,
        isPackaged: false,
        platform: "win32",
        execReg: mockExecReg,
      }),
    ).toEqual({ ok: false, skipped: true, removed: false, reason: "unpackaged_dev_forbidden" });
    expect(
      queryWindowsAutostart({
        profileArg: "work",
        fixtureMode: false,
        isPackaged: true,
        platform: "win32",
        execReg: mockExecReg,
      }),
    ).toEqual({ ok: false, skipped: true, enabled: false, command: null, reason: "non_default_profile" });
    // ZERO reg.exe calls issued and default autostart entry remains completely intact!
    expect(regCalls).toHaveLength(callsBeforeCustomUninstall);
    expect(regStore.get(`${WIN_AUTOSTART_REG_KEY}::${WIN_AUTOSTART_VALUE_NAME}`)).toBe(`"${exePath}" --auto-relaunch`);

    // Real default-profile uninstall removes HKCU Run value cleanly and is idempotent when already absent.
    const disabled1 = disableWindowsAutostart({
      profileArg: undefined,
      fixtureMode: false,
      isPackaged: true,
      platform: "win32",
      execReg: mockExecReg,
    });
    expect(disabled1).toEqual({ ok: true, skipped: false, removed: true });
    const disabled2 = disableWindowsAutostart({
      profileArg: "default",
      fixtureMode: false,
      isPackaged: true,
      platform: "win32",
      execReg: mockExecReg,
    });
    expect(disabled2).toEqual({ ok: true, skipped: false, removed: false });
    expect(
      queryWindowsAutostart({
        profileArg: undefined,
        fixtureMode: false,
        isPackaged: true,
        platform: "win32",
        execReg: mockExecReg,
      }).enabled,
    ).toBe(false);
  });
});
